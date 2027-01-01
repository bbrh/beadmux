//! The monitor tick and the monitor loop (ARCHITECTURE 8.6).
//!
//! A tick runs one `list-panes`, reads the session store and the hook
//! records, captures the panes that the status rules need, and publishes the
//! session list when it changed. The loop runs a tick on a timer, and also
//! when a hook record changes, so that a hook status shows in milliseconds
//! and not only at the next timer tick.
//!
//! The worktree checks (ARCHITECTURE 8.9) run in a second loop, because git
//! can be slow. A check does not take the state lock. It keeps its results
//! in `Inner::checks`, and a tick copies them into its views. The same loop
//! reads the git state of the project root, and compares it with the start
//! state of each live project session (8.12). The commit count of a
//! round uses the heads of the merged pull requests ([`crate::merged`]),
//! from a `gh` call at most once each minute.
//!
//! The file I/O of a tick (the session store and the hook records) runs on
//! blocking threads, not on the async worker threads.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use beadmux_tmux::{CaptureOpts, FIELD_SEPARATOR, PaneInfo};
use chrono::{DateTime, TimeZone, Utc};
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use tokio::sync::mpsc;
use tokio::time::MissedTickBehavior;

use super::{
    OPTION_AGENT_SESSION, OPTION_BRANCH, OPTION_WORKDIR, OPTION_WORKTREE, Runtime, SessionView,
    State, WORKTREE_INTERVAL,
};
use crate::agent::def::AgentRegistry;
use crate::agent::hook::{read_hook_record, session_of_record_path};
use crate::agent::status::{Observation, PaneSample, StatusTracker};
use crate::agent::title::session_title;
use crate::expected::SessionPaths;
use crate::fsutil::blocking;
use crate::root_changes::{self, RootChanges, RootScan};
use crate::session::model::{
    AgentSession, AgentStatus, TmuxState, Worktree, is_valid_agent_session_id,
    is_valid_session_name,
};
use crate::session::reconcile::{LiveRow, ReconciledSession, reconcile};
use crate::terminal::{TerminalView, TmuxTerminal};
use crate::worktree::WorktreeState;
use crate::{HookRecord, Result};

/// The wait after a hook record event, so that a burst of hook events gives
/// one tick.
const HOOK_DEBOUNCE: Duration = Duration::from_millis(20);
/// The shortest monitor interval. `tokio::time::interval` refuses zero.
const MIN_INTERVAL: Duration = Duration::from_millis(10);

/// The result of the worktree check of one session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct CheckedWorktree {
    /// The worktree directory at the check. A new session with the same name
    /// and another worktree does not get this result.
    path: PathBuf,
    state: WorktreeState,
}

/// The inputs of the worktree check of one session.
struct CheckTarget {
    name: String,
    tree: Worktree,
    points: Vec<PathBuf>,
    /// The base in the record.
    base: Option<String>,
    /// The expected paths in the record.
    paths: Option<SessionPaths>,
}

/// The results of the last git checks, by session name.
#[derive(Debug, Default)]
pub(super) struct Checks {
    worktrees: HashMap<String, CheckedWorktree>,
    /// The changes of the project root, with the start time of the run. A
    /// new run with the same name does not get the result of the old run.
    root: HashMap<String, (DateTime<Utc>, RootChanges)>,
}

impl Checks {
    /// Sets the results of the checks in `view`.
    fn apply(&self, view: &mut SessionView) {
        view.worktree_state = state_of(&self.worktrees, &view.session);
        view.root_changes = self
            .root
            .get(&view.session.name)
            .filter(|(run, _)| view.is_live() && *run == view.session.run_started_at())
            .map(|(_, changes)| changes.clone());
    }
}

impl Runtime {
    /// Runs one tick. With `capture`, the tick captures the panes that the
    /// status rules need. The caller holds the state lock.
    pub(super) async fn tick(&self, state: &mut State, capture: bool) -> Result<()> {
        let inner = &self.inner;
        let mut panes = inner.tmux.list_panes().await?;
        let now = Utc::now();
        let records = inner.store.load_async().await?;
        let has_record = |name: &str| records.iter().any(|record| record.name == name);
        if panes
            .iter()
            .filter_map(|p| self.live_row(p))
            .any(|row| !has_record(&row.name))
        {
            // A forget in a second process kills the tmux session, then
            // removes the record. A list after the load cannot show a session
            // whose record the load did not see because of a forget (risk 11).
            panes = inner.tmux.list_panes().await?;
        }
        let mut rows: Vec<LiveRow> = panes.iter().filter_map(|p| self.live_row(p)).collect();
        for row in &mut rows {
            if !has_record(&row.name) {
                self.read_adoption_data(row).await;
            }
        }

        let ws = &inner.options.workspace;
        let root = &inner.options.project_root;
        let mut reconciled = reconcile(&records, &rows, ws, root, now);
        if inner.only_reads {
            // A new end gets the time of this tick. Without a write, each look
            // would give another time.
            for item in &mut reconciled.sessions {
                let name = &item.session.name;
                let record = records.iter().find(|record| record.name == *name);
                if record.is_some_and(|record| record.ended_at.is_none()) {
                    item.session.ended_at = None;
                }
            }
        } else if reconciled.changed {
            // Reconcile again under the store lock: a second process can
            // have changed the records since the load.
            let (ws, root) = (ws.clone(), root.clone());
            reconciled = inner
                .store
                .update_async(move |fresh| {
                    let rows = rows_without_forgotten(&rows, &records, fresh);
                    let out = reconcile(fresh, &rows, &ws, &root, now);
                    *fresh = out.records();
                    out
                })
                .await?;
        }

        let alive = reconciled
            .sessions
            .iter()
            .filter(|item| item.tmux == TmuxState::Alive)
            .map(|item| item.session.name.clone())
            .collect();
        let mut hooks = self.read_hook_records(alive).await;
        let mut views = Vec::with_capacity(reconciled.sessions.len());
        for item in reconciled.sessions {
            let pane = panes
                .iter()
                .find(|pane| pane.session_name == item.session.name)
                .filter(|_| item.tmux != TmuxState::Missing);
            let attached = pane.is_some_and(|pane| pane.attached);
            let pane_title = pane
                .and_then(|pane| pane.title.as_deref())
                .and_then(|title| self.pane_title(&item.session, title));
            let hook = hooks.remove(&item.session.name);
            let (status, last_activity) = self.observe(state, &item, hook, capture, now).await;
            views.push(SessionView {
                session: item.session,
                status,
                attached,
                last_activity,
                worktree_state: None,
                root_changes: None,
                pane_title,
            });
        }
        state
            .trackers
            .retain(|name, _| views.iter().any(|view| &view.session.name == name));
        self.publish_terminals(&panes);
        state.panes = panes;
        self.publish(views);
        Ok(())
    }

    /// Publishes the terminals of this workspace in `panes` when the list
    /// differs from the current list. The first pane of a session is the
    /// pane of its shell.
    fn publish_terminals(&self, panes: &[PaneInfo]) {
        let key = self.inner.terminal_key.as_str();
        let mut seen = HashSet::new();
        let mut list: Vec<TerminalView> = panes
            .iter()
            .filter(|pane| pane.terminal.as_deref() == Some(key))
            .filter(|pane| seen.insert(pane.session_name.as_str()))
            .map(|pane| {
                TerminalView::from_tmux(TmuxTerminal {
                    name: &pane.session_name,
                    dir: pane.workdir.as_deref().unwrap_or_default(),
                    bead: pane.bead.as_deref(),
                    created: pane.created,
                    command: pane.command.as_deref(),
                    title: pane.title.as_deref(),
                    custom_name: pane.custom_name.as_deref(),
                    attached: pane.attached,
                })
            })
            .collect();
        list.sort_by(|a, b| (a.created_at, &a.name).cmp(&(b.created_at, &b.name)));
        self.inner.terminals.send_if_modified(|current| {
            if **current == list {
                false
            } else {
                *current = Arc::new(list);
                true
            }
        });
    }

    /// Calculates the status of one session with its tracker, and the time
    /// of its last activity. `hook` is the hook record of a live session.
    async fn observe(
        &self,
        state: &mut State,
        item: &ReconciledSession,
        hook: Option<HookRecord>,
        capture: bool,
        now: DateTime<Utc>,
    ) -> (AgentStatus, DateTime<Utc>) {
        let session = &item.session;
        let run_started_at = session.run_started_at();
        let new_tracker = || {
            let def = self.inner.agents.get(&session.agent);
            let start_screen = def.is_some_and(|def| def.start_screen.is_some());
            StatusTracker::new(run_started_at)
                .with_start_prompt(session.start_prompt && start_screen)
        };
        let tracker = state
            .trackers
            .entry(session.name.clone())
            .or_insert_with(new_tracker);
        if tracker.run_started_at() != run_started_at {
            *tracker = new_tracker();
        }
        let pane = if capture && tracker.needs_pane(item.tmux, hook.as_ref()) {
            self.pane_sample(session).await
        } else {
            PaneSample::NotCaptured
        };
        tracker.observe(Observation {
            tmux: item.tmux,
            hook: hook.as_ref(),
            pane,
            now,
        });
        let status = match tracker.status() {
            Some(AgentStatus::Exited { code: None }) => AgentStatus::Exited {
                code: session.exit_code,
            },
            Some(status) => status,
            None => AgentStatus::Unknown,
        };
        (status, last_activity(session, hook.as_ref()))
    }

    /// The label from the pane title `raw` of a session. A title that is
    /// only the name of the agent or of its program gives `None`.
    fn pane_title(&self, session: &AgentSession, raw: &str) -> Option<String> {
        let inner = &self.inner;
        let def = inner.agents.get(&session.agent);
        let configured = inner
            .config
            .agents
            .get(&session.agent)
            .and_then(|config| config.command.as_deref());
        let program = configured.or(def.map(|def| def.command.as_str()));
        let program = program.map(|program| program.rsplit('/').next().unwrap_or(program));
        let names: Vec<&str> = [
            Some(session.agent.as_str()),
            def.map(|def| def.name.as_str()),
            program,
        ]
        .into_iter()
        .flatten()
        .collect();
        session_title(raw, &names)
    }

    /// Reads the hook records of these sessions on a blocking thread. A
    /// missing or bad record gives no entry.
    async fn read_hook_records(&self, names: Vec<String>) -> HashMap<String, HookRecord> {
        if names.is_empty() {
            return HashMap::new();
        }
        let paths = self.inner.paths.clone();
        let read = blocking(move || {
            let mut out = HashMap::new();
            for name in names {
                match read_hook_record(&paths, &name) {
                    Ok(Some(record)) => {
                        out.insert(name, record);
                    }
                    Ok(None) => {}
                    Err(err) => tracing::debug!(session = %name, %err, "ignore a bad hook record"),
                }
            }
            Ok(out)
        });
        read.await.unwrap_or_else(|err| {
            tracing::warn!(%err, "cannot read the hook records");
            HashMap::new()
        })
    }

    /// Captures the visible screen without ANSI codes. The pane rules look at
    /// the last lines that are not empty (15 for Claude Code).
    async fn pane_sample(&self, session: &AgentSession) -> PaneSample {
        let Some(def) = self.inner.agents.get(&session.agent) else {
            return PaneSample::NotCaptured;
        };
        match self
            .inner
            .tmux
            .capture(&session.name, &CaptureOpts::default())
            .await
        {
            Ok(text) => PaneSample::of(def, &text),
            Err(err) => {
                tracing::debug!(session = %session.name, %err, "pane capture failed");
                PaneSample::NotCaptured
            }
        }
    }

    /// Converts a pane of this workspace into a reconcile row.
    fn live_row(&self, pane: &PaneInfo) -> Option<LiveRow> {
        // Session names become file names, so other names are not adopted.
        if pane.project.as_deref() != Some(self.inner.project_key.as_str())
            || !is_valid_session_name(&pane.session_name)
        {
            return None;
        }
        Some(LiveRow {
            name: pane.session_name.clone(),
            bead_id: pane.bead.clone().unwrap_or_default(),
            project: self.inner.options.workspace.clone(),
            agent: pane
                .agent
                .clone()
                .unwrap_or_else(|| self.inner.config.agent.default.clone()),
            pane_dead: pane.pane_dead,
            dead_status: pane.dead_status,
            agent_session_id: None,
            created: None,
            workdir: None,
            worktree: None,
        })
    }

    /// Reads the agent session id, the start time, the working directory and
    /// the worktree of a session without a record. This costs one tmux call,
    /// so it runs only for such sessions.
    async fn read_adoption_data(&self, row: &mut LiveRow) {
        // The paths come last: the last field keeps the separator in a path.
        let sep = FIELD_SEPARATOR;
        let format = format!(
            "#{{{OPTION_AGENT_SESSION}}}{sep}#{{session_created}}{sep}#{{{OPTION_BRANCH}}}{sep}\
             #{{{OPTION_WORKTREE}}}{sep}#{{{OPTION_WORKDIR}}}"
        );
        match self.inner.tmux.display(&row.name, &format).await {
            Ok(value) => apply_adoption_data(row, &value),
            Err(err) => tracing::debug!(session = %row.name, %err, "cannot read session data"),
        }
    }

    /// Adds the results of the git checks and publishes the list when it differs
    /// from the current list. Wakes the worktree checks when a session with
    /// a worktree is new, or when a session changed to `Idle` or `Exited`.
    fn publish(&self, mut views: Vec<SessionView>) {
        // The lock orders this publish and the publish of a worktree check.
        let checks = self.inner.checks();
        for view in &mut views {
            checks.apply(view);
        }
        let current = self.current();
        let wake = views.iter().any(|view| {
            let old = current
                .iter()
                .find(|old| old.session.name == view.session.name);
            needs_check(old, view)
        });
        self.inner.sessions.send_if_modified(|current| {
            if **current == views {
                false
            } else {
                *current = Arc::new(views);
                true
            }
        });
        drop(checks);
        if wake {
            self.inner.worktree_wake.notify_one();
        }
    }

    /// Reads the git state of the worktree of each session and of the
    /// project root, stores the results and publishes them. git runs
    /// without a lock.
    pub(super) async fn check_worktrees(&self) {
        self.check_root().await;
        let targets: Vec<CheckTarget> = self
            .current()
            .iter()
            .filter_map(|view| {
                let session = &view.session;
                Some(CheckTarget {
                    name: session.name.clone(),
                    tree: session.worktree.clone()?,
                    points: mount_points(&self.inner.agents, session),
                    base: session.base().map(str::to_owned),
                    paths: session.paths.clone(),
                })
            })
            .collect();
        let mut results = Vec::with_capacity(targets.len());
        let config = &self.inner.config;
        // One check for each base branch. The base in the record comes before
        // the setting.
        let mut checks = HashMap::new();
        for target in targets {
            let CheckTarget {
                name,
                tree,
                points,
                base,
                paths,
            } = target;
            let base = base.or_else(|| config.agent.base_branch.clone());
            let check = match checks.entry(base) {
                Entry::Occupied(entry) => entry.into_mut(),
                Entry::Vacant(entry) => {
                    let check = self
                        .inner
                        .merged
                        .state_check(
                            &self.inner.gh,
                            &self.inner.options.project_root,
                            entry.key().as_deref(),
                            config.ui.pull_requests,
                        )
                        .await
                        .map_err(|err| err.to_string());
                    entry.insert(check)
                }
            };
            let result = match check {
                Ok(check) => check
                    .run(&tree, &points, self.permitted(paths.as_ref()))
                    .await
                    .map_err(|err| err.to_string()),
                Err(err) => Err(err.clone()),
            };
            results.push((name, tree.path, result));
        }

        let mut checks = self.inner.checks();
        let fresh = results
            .into_iter()
            .map(|(name, path, result)| {
                let state = match result {
                    Ok(counts) => WorktreeState::Known(counts),
                    Err(err) => {
                        // One log entry when the state becomes unknown, not
                        // one at each check.
                        let old = checks.worktrees.get(&name).filter(|old| old.path == path);
                        if old.is_none_or(|old| old.state != WorktreeState::Unknown) {
                            tracing::warn!(session = %name, %err, "worktree state unknown");
                        }
                        WorktreeState::Unknown
                    }
                };
                (name, CheckedWorktree { path, state })
            })
            .collect();
        checks.worktrees = fresh;
        self.publish_checks(&checks);
    }

    /// Publishes the session list with the results of `checks` when it
    /// differs from the current list.
    fn publish_checks(&self, checks: &Checks) {
        self.inner.sessions.send_if_modified(|current| {
            let mut views: Vec<SessionView> = current.to_vec();
            for view in &mut views {
                checks.apply(view);
            }
            let changed = **current != views;
            if changed {
                *current = Arc::new(views);
            }
            changed
        });
    }

    /// The mount points ([`mount_points`]) of the sessions that have no
    /// worktree. They run in the project root.
    pub(super) fn root_mount_points(&self) -> Vec<PathBuf> {
        let mut points: Vec<PathBuf> = self
            .current()
            .iter()
            .filter(|view| view.session.worktree.is_none())
            .flat_map(|view| mount_points(&self.inner.agents, &view.session))
            .collect();
        points.sort();
        points.dedup();
        points
    }

    /// Reads the git state of the project root and publishes it, with the
    /// changes since the start of each live project session.
    async fn check_root(&self) {
        let (root, points) = (&self.inner.options.project_root, self.root_mount_points());
        let scan = match root_changes::scan(root, &points).await {
            Ok(scan) => Some(scan),
            Err(err) => {
                tracing::debug!(%err, "git state of the project root unknown");
                None
            }
        };
        let root = scan.as_ref().map(|scan| scan.state.clone());
        self.inner.root_state.send_if_modified(|current| {
            let changed = *current != root;
            *current = root;
            changed
        });
        // Without a git state, the sessions keep the result of the last
        // check, so a short git error does not remove a mark.
        if let Some(scan) = scan {
            self.check_root_changes(scan).await;
        }
    }

    /// Compares `scan` with the start state of each live project session,
    /// stores the results and publishes them.
    async fn check_root_changes(&self, scan: RootScan) {
        let (runs, starts): (Vec<_>, Vec<_>) = self
            .current()
            .iter()
            .filter(|view| view.is_live())
            .filter_map(|view| {
                let start = view.session.root_start.clone()?;
                let run = (view.session.name.clone(), view.session.run_started_at());
                Some((run, start))
            })
            .unzip();
        let root = &self.inner.options.project_root;
        let changes = match root_changes::compare(root, scan, starts).await {
            Ok(changes) => changes,
            Err(err) => {
                tracing::debug!(%err, "cannot compare the project root with its start state");
                return;
            }
        };
        let mut checks = self.inner.checks();
        checks.root = runs
            .into_iter()
            .zip(changes)
            .filter_map(|((name, run), changes)| Some((name, (run, changes?))))
            .collect();
        self.publish_checks(&checks);
    }

    /// The worktree check loop. It runs until the task is aborted.
    pub(super) async fn worktree_loop(self) {
        let mut timer = tokio::time::interval(WORKTREE_INTERVAL);
        timer.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = timer.tick() => {}
                () = self.inner.worktree_wake.notified() => {}
            }
            self.check_worktrees().await;
            timer.reset();
        }
    }

    /// The monitor loop. It runs until the task is aborted.
    pub(super) async fn monitor_loop(self) {
        let interval = self.inner.options.monitor_interval.max(MIN_INTERVAL);
        let (events_tx, mut events) = mpsc::channel(1);
        // The loop keeps one sender, so the channel stays open also when the
        // watcher cannot start.
        let _sender = events_tx.clone();
        let dir = self.inner.paths.hooks_dir();
        let _watcher = blocking(move || Ok(watch_hooks(dir, events_tx)))
            .await
            .unwrap_or_else(|err| {
                tracing::warn!(%err, "cannot start the hook watcher");
                None
            });
        let mut timer = tokio::time::interval(interval);
        timer.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            let capture = tokio::select! {
                _ = timer.tick() => true,
                Some(()) = events.recv() => {
                    tokio::time::sleep(HOOK_DEBOUNCE).await;
                    while events.try_recv().is_ok() {}
                    false
                }
            };
            let mut state = self.inner.state.lock().await;
            if let Err(err) = self.tick(&mut state, capture).await {
                tracing::warn!(%err, "monitor tick failed");
            }
        }
    }
}

/// The stored worktree state of a session. A result for another worktree
/// directory does not count.
fn state_of(
    states: &HashMap<String, CheckedWorktree>,
    session: &AgentSession,
) -> Option<WorktreeState> {
    let path: &Path = &session.worktree.as_ref()?.path;
    states
        .get(&session.name)
        .filter(|checked| checked.path == path)
        .map(|checked| checked.state.clone())
}

/// A worktree check is due when a session with a worktree is new or has a
/// new worktree, or when a session changed to `Idle` or `Exited`: then the
/// agent can have left work that is not committed, in its worktree or in
/// the project root.
fn needs_check(old: Option<&SessionView>, new: &SessionView) -> bool {
    let has_worktree = new.session.worktree.is_some();
    let Some(old) = old else { return has_worktree };
    let stopped = matches!(new.status, AgentStatus::Idle | AgentStatus::Exited { .. });
    (has_worktree && old.session.worktree != new.session.worktree)
        || (stopped && old.status != new.status)
}

/// The time of the last activity of a session: the newest of the run start,
/// the end, and the hook record. A record of an old run is older than the run
/// start, so it does not count.
fn last_activity(session: &AgentSession, hook: Option<&HookRecord>) -> DateTime<Utc> {
    let run_started_at = session.run_started_at();
    [session.ended_at, hook.map(|h| h.at)]
        .into_iter()
        .flatten()
        .fold(run_started_at, DateTime::max)
}

/// The rows without the sessions whose record was in `loaded` but is not in
/// `fresh`: a forget removed the record after the load, so the row must not
/// bring the session back as an adopted session.
fn rows_without_forgotten(
    rows: &[LiveRow],
    loaded: &[AgentSession],
    fresh: &[AgentSession],
) -> Vec<LiveRow> {
    let had = |name: &str| loaded.iter().any(|record| record.name == name);
    let has = |name: &str| fresh.iter().any(|record| record.name == name);
    rows.iter()
        .filter(|row| !had(&row.name) || has(&row.name))
        .cloned()
        .collect()
}

/// Fills a row from the expanded adoption format of `read_adoption_data`.
fn apply_adoption_data(row: &mut LiveRow, value: &str) {
    let mut fields = value.splitn(5, FIELD_SEPARATOR);
    let mut next = || fields.next().unwrap_or_default().trim_end_matches('\n');
    let (id, created, branch, worktree, workdir) = (next(), next(), next(), next(), next());
    let id = id.trim();
    row.agent_session_id = is_valid_agent_session_id(id).then(|| id.to_owned());
    row.created = created
        .trim()
        .parse::<i64>()
        .ok()
        .and_then(|secs| Utc.timestamp_opt(secs, 0).single());
    row.workdir = (!workdir.is_empty()).then(|| PathBuf::from(workdir));
    // The tmux options do not tell that the operator chose the branch.
    row.worktree = (!worktree.is_empty() && !branch.is_empty()).then(|| Worktree {
        path: PathBuf::from(worktree),
        branch: branch.to_owned(),
        chosen: false,
    });
}

/// Watches the hooks directory and sends a signal when a hook record
/// changes. Returns `None` when the watcher cannot start: then the timer
/// alone drives the monitor. It blocks the thread.
fn watch_hooks(dir: PathBuf, events: mpsc::Sender<()>) -> Option<RecommendedWatcher> {
    if let Err(err) = std::fs::create_dir_all(&dir) {
        tracing::warn!(dir = %dir.display(), %err, "cannot create the hooks directory");
        return None;
    }
    let handler = move |result: notify::Result<notify::Event>| {
        let Ok(event) = result else { return };
        // Access events come from reads, also from the reads of the monitor.
        let relevant = matches!(
            event.kind,
            EventKind::Any | EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_)
        ) && event
            .paths
            .iter()
            .any(|path| session_of_record_path(path).is_some());
        if relevant {
            // A full channel already holds a signal.
            let _ = events.try_send(());
        }
    };
    let mut watcher = match notify::recommended_watcher(handler) {
        Ok(watcher) => watcher,
        Err(err) => {
            tracing::warn!(%err, "cannot start the hook watcher");
            return None;
        }
    };
    if let Err(err) = watcher.watch(&dir, RecursiveMode::NonRecursive) {
        tracing::warn!(dir = %dir.display(), %err, "cannot watch the hooks directory");
        return None;
    }
    Some(watcher)
}

/// The paths where the sandbox of `session` can make a mount point file
/// ([`crate::worktree::mount_point_files`]): the names of `sandbox.mount_points`
/// of its agent definition, in its working directory. A session that
/// started without a sandbox has none. A record that does not know the
/// sandbox counts as sandboxed.
pub(super) fn mount_points(agents: &AgentRegistry, session: &AgentSession) -> Vec<PathBuf> {
    if session.sandbox == Some(false) {
        return Vec::new();
    }
    let sandbox = agents
        .get(&session.agent)
        .and_then(|def| def.sandbox.as_ref());
    sandbox
        .iter()
        .flat_map(|sandbox| &sandbox.mount_points)
        .map(|name| session.workdir.join(name))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::hook::HookStatus;

    fn row() -> LiveRow {
        LiveRow {
            name: "bdm-x".to_owned(),
            bead_id: "x".to_owned(),
            project: PathBuf::from("/repo/.beads"),
            agent: "claude".to_owned(),
            pane_dead: false,
            dead_status: None,
            agent_session_id: None,
            created: None,
            workdir: None,
            worktree: None,
        }
    }

    fn record(name: &str) -> AgentSession {
        AgentSession {
            name: name.to_owned(),
            bead_id: "x".to_owned(),
            agent: "claude".to_owned(),
            workdir: PathBuf::from("/repo"),
            agent_session_id: None,
            created_at: Utc::now(),
            resumed_at: None,
            start_prompt: false,
            ended_at: None,
            exit_code: None,
            review: None,
            branch_review: None,
            validation: None,
            reading: None,
            worktree: None,
            wrapper: Some(Vec::new()),
            sandbox: None,
            model: None,
            effort: None,
            custom_name: None,
            owner: None,
            promotion: None,
            paths: None,
            start_commit: None,
            root_start: None,
            root_lock: None,
            run: None,
        }
    }

    #[test]
    fn only_a_session_with_a_sandbox_has_mount_points() {
        let agents = AgentRegistry::builtin().unwrap();
        let session = |agent: &str, sandbox: Option<bool>| AgentSession {
            agent: agent.to_owned(),
            workdir: PathBuf::from("/repo/sub"),
            sandbox,
            ..record("bdm-x")
        };
        // The names are in the working directory of the session. An old
        // record does not know the sandbox.
        for sandbox in [Some(true), None] {
            let points = mount_points(&agents, &session("claude", sandbox));
            assert_eq!(points.len(), 23);
            for name in [".mcp.json", ".claude/skills"] {
                let path = Path::new("/repo/sub").join(name);
                assert!(points.contains(&path), "{name}");
            }
        }
        assert_eq!(
            mount_points(&agents, &session("claude", Some(false))),
            Vec::<PathBuf>::new()
        );
        // The sandbox of Codex has no mount point names, and OpenCode has
        // no sandbox. An unknown agent has no definition.
        for agent in ["codex", "opencode", "other"] {
            let points = mount_points(&agents, &session(agent, Some(true)));
            assert_eq!(points, Vec::<PathBuf>::new(), "{agent}");
        }
    }

    #[test]
    fn only_the_live_run_of_a_check_gets_the_changes_of_the_project_root() {
        let mut view = SessionView {
            session: record("bdm-root-app"),
            status: AgentStatus::Idle,
            attached: false,
            last_activity: Utc::now(),
            worktree_state: None,
            root_changes: None,
            pane_title: None,
        };
        let changes = RootChanges {
            head: None,
            files: 2,
        };
        let run = view.session.run_started_at();
        let mut checks = Checks::default();
        checks.apply(&mut view);
        assert_eq!(view.root_changes, None);
        let name = view.session.name.clone();
        checks.root.insert(name, (run, changes.clone()));
        checks.apply(&mut view);
        assert_eq!(view.root_changes, Some(changes.clone()));
        view.status = AgentStatus::Exited { code: Some(0) };
        checks.apply(&mut view);
        assert_eq!(view.root_changes, None);
        // A resume is a new run.
        view.status = AgentStatus::Starting;
        view.session.resumed_at = Some(run + chrono::TimeDelta::minutes(1));
        checks.apply(&mut view);
        assert_eq!(view.root_changes, None);
    }

    #[test]
    fn a_record_that_a_forget_removed_does_not_come_back() {
        let named = |name: &str| LiveRow {
            name: name.to_owned(),
            ..row()
        };
        let rows = [named("bdm-kept"), named("bdm-forgotten"), named("bdm-new")];
        let loaded = [record("bdm-kept"), record("bdm-forgotten")];
        let fresh = [record("bdm-kept")];
        let names: Vec<String> = rows_without_forgotten(&rows, &loaded, &fresh)
            .into_iter()
            .map(|row| row.name)
            .collect();
        assert_eq!(names, vec!["bdm-kept", "bdm-new"]);
    }

    #[test]
    fn last_activity_is_the_newest_time_of_the_current_run() {
        let at = |minute| Utc.with_ymd_and_hms(2026, 12, 4, 10, minute, 0).unwrap();
        let hook = |minute| HookRecord {
            status: HookStatus::Running,
            event: "PreToolUse".to_owned(),
            at: at(minute),
            agent_session_id: None,
            background: false,
        };
        let mut session = record("bdm-x");
        session.created_at = at(0);
        assert_eq!(last_activity(&session, None), at(0));
        assert_eq!(last_activity(&session, Some(&hook(7))), at(7));
        // The record of the old run is older than the resume.
        session.resumed_at = Some(at(10));
        assert_eq!(last_activity(&session, Some(&hook(7))), at(10));
        session.ended_at = Some(at(12));
        assert_eq!(last_activity(&session, None), at(12));
    }

    #[test]
    fn adoption_data_fills_the_row() {
        let id = "5f0c3c1e-4b7a-4b8e-9d3a-0e6f2f1d9a10";
        let mut full = row();
        let value =
            format!("{id}|~|1764849600|~|bead/x-2|~|/r/.bdm/worktrees/bdm-x-2|~|/r/a|~|b\n");
        apply_adoption_data(&mut full, &value);
        assert_eq!(full.agent_session_id.as_deref(), Some(id));
        assert_eq!(full.created.map(|t| t.timestamp()), Some(1_764_849_600));
        assert_eq!(full.workdir, Some(PathBuf::from("/r/a|~|b")));
        assert_eq!(
            full.worktree,
            Some(Worktree {
                path: PathBuf::from("/r/.bdm/worktrees/bdm-x-2"),
                branch: "bead/x-2".to_owned(),
                chosen: false,
            })
        );

        let mut empty = row();
        apply_adoption_data(&mut empty, "|~||~||~||~|\n");
        assert_eq!(empty, row());
        let mut short = row();
        apply_adoption_data(&mut short, "-x");
        assert_eq!(short, row());
        apply_adoption_data(&mut short, "ses_dbcbbc96cffe909Gt17990mrAk");
        assert_eq!(
            short.agent_session_id.as_deref(),
            Some("ses_dbcbbc96cffe909Gt17990mrAk")
        );
    }
}

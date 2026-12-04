//! The monitor tick and the monitor loop (ARCHITECTURE 8.6).
//!
//! A tick runs one `list-panes`, reads the session store and the hook
//! records, captures the panes that the status rules need, and publishes the
//! session list when it changed. The loop runs a tick on a timer, and also
//! when a hook record changes, so that a hook status shows in milliseconds
//! and not only at the next timer tick.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use bdd_tmux::{CaptureOpts, PaneInfo};
use chrono::{DateTime, TimeZone, Utc};
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use tokio::sync::mpsc;
use tokio::time::MissedTickBehavior;
use uuid::Uuid;

use super::{
    OPTION_AGENT_SESSION, OPTION_BRANCH, OPTION_WORKDIR, OPTION_WORKTREE, Runtime, SessionView,
    State,
};
use crate::agent::hook::{read_hook_record, session_of_record_path};
use crate::agent::status::{Observation, PaneSample, StatusTracker, detect_pane_status};
use crate::session::model::{
    AgentSession, AgentStatus, TmuxState, Worktree, is_valid_session_name,
};
use crate::session::reconcile::{LiveRow, ReconciledSession, reconcile};
use crate::{HookRecord, Result};

/// The wait after a hook record event, so that a burst of hook events gives
/// one tick.
const HOOK_DEBOUNCE: Duration = Duration::from_millis(20);
/// The shortest monitor interval. `tokio::time::interval` refuses zero.
const MIN_INTERVAL: Duration = Duration::from_millis(10);

impl Runtime {
    /// Runs one tick. With `capture`, the tick captures the panes that the
    /// status rules need. The caller holds the state lock.
    pub(super) async fn tick(&self, state: &mut State, capture: bool) -> Result<()> {
        let inner = &self.inner;
        let mut panes = inner.tmux.list_panes().await?;
        let now = Utc::now();
        let records = inner.store.load()?;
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
        if reconciled.changed {
            // Reconcile again under the store lock: a second process can
            // have changed the records since the load.
            reconciled = inner.store.update(|fresh| {
                let rows = rows_without_forgotten(&rows, &records, fresh);
                let out = reconcile(fresh, &rows, ws, root, now);
                *fresh = out.records();
                out
            })?;
        }

        let mut views = Vec::with_capacity(reconciled.sessions.len());
        for item in reconciled.sessions {
            let attached = panes
                .iter()
                .find(|pane| pane.session_name == item.session.name)
                .is_some_and(|pane| pane.attached && item.tmux != TmuxState::Missing);
            let (status, last_activity) = self.observe(state, &item, capture, now).await;
            views.push(SessionView {
                session: item.session,
                status,
                attached,
                last_activity,
            });
        }
        state
            .trackers
            .retain(|name, _| views.iter().any(|view| &view.session.name == name));
        state.panes = panes;
        self.publish(views);
        Ok(())
    }

    /// Calculates the status of one session with its tracker, and the time
    /// of its last activity.
    async fn observe(
        &self,
        state: &mut State,
        item: &ReconciledSession,
        capture: bool,
        now: DateTime<Utc>,
    ) -> (AgentStatus, DateTime<Utc>) {
        let session = &item.session;
        let run_started_at = session.run_started_at();
        let tracker = state
            .trackers
            .entry(session.name.clone())
            .or_insert_with(|| StatusTracker::new(run_started_at));
        if tracker.run_started_at() != run_started_at {
            *tracker = StatusTracker::new(run_started_at);
        }
        let hook = match item.tmux {
            TmuxState::Alive => self.hook_record(&session.name),
            TmuxState::Dead { .. } | TmuxState::Missing => None,
        };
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

    fn hook_record(&self, name: &str) -> Option<HookRecord> {
        match read_hook_record(&self.inner.paths, name) {
            Ok(record) => record,
            Err(err) => {
                tracing::debug!(session = name, %err, "ignore a bad hook record");
                None
            }
        }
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
            Ok(text) => PaneSample::Captured(detect_pane_status(def, &text)),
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
        // The paths come last: the last field keeps a tab in a path.
        let format = format!(
            "#{{{OPTION_AGENT_SESSION}}}\t#{{session_created}}\t#{{{OPTION_BRANCH}}}\t\
             #{{{OPTION_WORKTREE}}}\t#{{{OPTION_WORKDIR}}}"
        );
        match self.inner.tmux.display(&row.name, &format).await {
            Ok(value) => apply_adoption_data(row, &value),
            Err(err) => tracing::debug!(session = %row.name, %err, "cannot read session data"),
        }
    }

    /// Publishes the list when it differs from the current list.
    fn publish(&self, views: Vec<SessionView>) {
        self.inner.sessions.send_if_modified(|current| {
            if **current == views {
                false
            } else {
                *current = Arc::new(views);
                true
            }
        });
    }

    /// The monitor loop. It runs until the task is aborted.
    pub(super) async fn monitor_loop(self) {
        let interval = self.inner.options.monitor_interval.max(MIN_INTERVAL);
        let (events_tx, mut events) = mpsc::channel(1);
        // The loop keeps one sender, so the channel stays open also when the
        // watcher cannot start.
        let _sender = events_tx.clone();
        let _watcher = watch_hooks(self.inner.paths.hooks_dir(), events_tx);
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
    let mut fields = value.splitn(5, '\t');
    let mut next = || fields.next().unwrap_or_default().trim_end_matches('\n');
    let (id, created, branch, worktree, workdir) = (next(), next(), next(), next(), next());
    row.agent_session_id = Uuid::parse_str(id.trim()).ok();
    row.created = created
        .trim()
        .parse::<i64>()
        .ok()
        .and_then(|secs| Utc.timestamp_opt(secs, 0).single());
    row.workdir = (!workdir.is_empty()).then(|| PathBuf::from(workdir));
    row.worktree = (!worktree.is_empty() && !branch.is_empty()).then(|| Worktree {
        path: PathBuf::from(worktree),
        branch: branch.to_owned(),
    });
}

/// Watches the hooks directory and sends a signal when a hook record
/// changes. Returns `None` when the watcher cannot start: then the timer
/// alone drives the monitor.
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::hook::HookStatus;

    fn row() -> LiveRow {
        LiveRow {
            name: "bdd-x".to_owned(),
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
            ended_at: None,
            exit_code: None,
            worktree: None,
        }
    }

    #[test]
    fn a_record_that_a_forget_removed_does_not_come_back() {
        let named = |name: &str| LiveRow {
            name: name.to_owned(),
            ..row()
        };
        let rows = [named("bdd-kept"), named("bdd-forgotten"), named("bdd-new")];
        let loaded = [record("bdd-kept"), record("bdd-forgotten")];
        let fresh = [record("bdd-kept")];
        let names: Vec<String> = rows_without_forgotten(&rows, &loaded, &fresh)
            .into_iter()
            .map(|row| row.name)
            .collect();
        assert_eq!(names, vec!["bdd-kept", "bdd-new"]);
    }

    #[test]
    fn last_activity_is_the_newest_time_of_the_current_run() {
        let at = |minute| Utc.with_ymd_and_hms(2026, 12, 4, 10, minute, 0).unwrap();
        let hook = |minute| HookRecord {
            status: HookStatus::Running,
            event: "PreToolUse".to_owned(),
            at: at(minute),
            agent_session_id: None,
        };
        let mut session = record("bdd-x");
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
        let id = Uuid::new_v4();
        let mut full = row();
        let value = format!("{id}\t1764849600\tbead/x-2\t/r/.bdd/worktrees/bdd-x-2\t/r/a\tb\n");
        apply_adoption_data(&mut full, &value);
        assert_eq!(full.agent_session_id, Some(id));
        assert_eq!(full.created.map(|t| t.timestamp()), Some(1_764_849_600));
        assert_eq!(full.workdir, Some(PathBuf::from("/r/a\tb")));
        assert_eq!(
            full.worktree,
            Some(Worktree {
                path: PathBuf::from("/r/.bdd/worktrees/bdd-x-2"),
                branch: "bead/x-2".to_owned(),
            })
        );

        let mut empty = row();
        apply_adoption_data(&mut empty, "\t\t\t\t\n");
        assert_eq!(empty, row());
        let mut short = row();
        apply_adoption_data(&mut short, "x");
        assert_eq!(short, row());
    }
}

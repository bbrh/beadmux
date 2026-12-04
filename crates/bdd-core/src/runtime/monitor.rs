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

use super::{OPTION_AGENT_SESSION, Runtime, SessionView, State};
use crate::agent::hook::{read_hook_record, session_of_record_path};
use crate::agent::status::{Observation, PaneSample, StatusTracker, detect_pane_status};
use crate::session::model::{AgentSession, AgentStatus, TmuxState, is_valid_session_name};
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
        let panes = inner.tmux.list_panes().await?;
        let now = Utc::now();
        let mut rows: Vec<LiveRow> = panes.iter().filter_map(|p| self.live_row(p)).collect();
        let records = inner.store.load()?;
        for row in &mut rows {
            if !records.iter().any(|record| record.name == row.name) {
                self.read_adoption_data(row).await;
            }
        }

        let ws = &inner.options.workspace;
        let root = &inner.options.project_root;
        let mut reconciled = reconcile(&records, &rows, ws, root, now);
        if reconciled.changed {
            // Reconcile again under the store lock: a second process can
            // have changed the records since the load.
            reconciled = inner.store.update(|records| {
                let fresh = reconcile(records, &rows, ws, root, now);
                *records = fresh.records();
                fresh
            })?;
        }

        let mut views = Vec::with_capacity(reconciled.sessions.len());
        for item in reconciled.sessions {
            let attached = panes
                .iter()
                .find(|pane| pane.session_name == item.session.name)
                .is_some_and(|pane| pane.attached && item.tmux != TmuxState::Missing);
            let status = self.observe(state, &item, capture, now).await;
            views.push(SessionView {
                session: item.session,
                status,
                attached,
            });
        }
        state
            .trackers
            .retain(|name, _| views.iter().any(|view| &view.session.name == name));
        state.panes = panes;
        self.publish(views);
        Ok(())
    }

    /// Calculates the status of one session with its tracker.
    async fn observe(
        &self,
        state: &mut State,
        item: &ReconciledSession,
        capture: bool,
        now: DateTime<Utc>,
    ) -> AgentStatus {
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
        match tracker.status() {
            Some(AgentStatus::Exited { code: None }) => AgentStatus::Exited {
                code: session.exit_code,
            },
            Some(status) => status,
            None => AgentStatus::Unknown,
        }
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
        })
    }

    /// Reads the agent session id and the start time of a session without a
    /// record. This costs one tmux call, so it runs only for such sessions.
    async fn read_adoption_data(&self, row: &mut LiveRow) {
        let format = format!("#{{{OPTION_AGENT_SESSION}}}\t#{{session_created}}");
        match self.inner.tmux.display(&row.name, &format).await {
            Ok(value) => {
                let (id, created) = value.split_once('\t').unwrap_or((value.as_str(), ""));
                row.agent_session_id = Uuid::parse_str(id.trim()).ok();
                row.created = created
                    .trim()
                    .parse::<i64>()
                    .ok()
                    .and_then(|secs| Utc.timestamp_opt(secs, 0).single());
            }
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

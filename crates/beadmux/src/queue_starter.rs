//! Starts the approved entries of the queue while the TUI is open
//! (ARCHITECTURE 8.30).
//!
//! Only one process starts entries: it holds the lock of
//! [`QueueStore::try_starter`]. One [`Starter::step`] does this:
//!
//! 1. Remove each entry whose bead got an agent, and settle a start that a
//!    crash stopped.
//! 2. For each entry that can start, in the order of the queue: reserve an
//!    agent slot, record the begin, claim the bead, and start the agent.
//!
//! A machine without room ends the step before a claim. The reservation is a
//! lock of this process, so a crash loses no slot. The entry stays in the
//! record until the agent runs, so a crash loses no bead.

use std::time::Duration;

use anyhow::Context as _;
use beadmux_beads::{Bead, BeadId};
use beadmux_core::queue::{QueueEntry, QueueError, QueueStore, wait_reasons};
use beadmux_core::runtime::{Runtime, StartOptions};
use beadmux_core::slots::StartSlot;
use beadmux_core::{AgentSession, CoreError, Flock};
use chrono::Utc;

use crate::brief;
use crate::context::{AgentCli, check_agent_start};
use crate::delegate::{DelegateEnv, exited_at_once};
use crate::promotion::read_for_session;

/// The time between two steps.
pub const INTERVAL: Duration = Duration::from_secs(10);

/// What a step did with one entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// The agent runs, and the entry left the queue.
    Started {
        /// The bead.
        bead: String,
        /// The new session.
        session: String,
        /// The problems that did not stop the start.
        warnings: Vec<String>,
    },
    /// The start failed. The entry stays and shows the reason.
    Failed {
        /// The bead.
        bead: String,
        /// The reason.
        error: String,
    },
}

/// A start that failed.
struct StartFailure {
    error: String,
    /// The start uses one of the starts of the entry.
    counts: bool,
}

impl StartFailure {
    fn new(error: impl std::fmt::Display) -> Self {
        Self {
            error: error.to_string(),
            counts: true,
        }
    }
}

/// Starts the entries of one queue.
pub struct Starter {
    env: DelegateEnv,
    runtime: Runtime,
    store: QueueStore,
    /// The pane size of a new agent.
    size: (u16, u16),
    /// The lock of the process that starts entries.
    lock: Option<Flock>,
}

impl Starter {
    /// `None`: the runtime does not work, or an agent session runs this
    /// process. Then this process starts no entry.
    pub fn new(env: DelegateEnv, size: (u16, u16)) -> Option<Self> {
        let runtime = env.runtime.clone().filter(|_| env.caller.is_none())?;
        let store = QueueStore::for_workspace(&env.paths, &env.workspace);
        Some(Self {
            env,
            runtime,
            store,
            size,
            lock: None,
        })
    }

    /// Starts the entries that can start now. See the module docs.
    pub async fn step(&mut self) -> anyhow::Result<Vec<Event>> {
        if self.lock.is_none() {
            self.lock = self.store.run(QueueStore::try_starter).await?;
            if self.lock.is_none() {
                return Ok(Vec::new());
            }
        }
        let record = self.store.run(QueueStore::load).await?;
        if record.paused
            || record
                .entries
                .iter()
                .all(|entry| entry.approved_at.is_none())
        {
            return Ok(Vec::new());
        }
        self.runtime.refresh().await?;
        self.settle(&record.entries).await?;
        let record = self.store.run(QueueStore::load).await?;
        let now = Utc::now();
        let entries: Vec<QueueEntry> = record
            .entries
            .into_iter()
            .filter(|entry| entry.can_try(now))
            .collect();
        if entries.is_empty() {
            return Ok(Vec::new());
        }
        let run_starts = self.env.delegation().run_starts().await?;
        // Before the read of the beads: a full machine costs no `bd` command.
        if self.runtime.room(run_starts).await?.full().is_some() {
            return Ok(Vec::new());
        }
        let beads = self.env.beads.list_all().await;
        let beads = beads.context("cannot read the beads")?;
        let mut events = Vec::new();
        let owners = self.runtime.voyage_owners().await?;
        for entry in entries {
            if owners.contains_key(&entry.bead) {
                continue;
            }
            let sessions = self.runtime.bead_sessions(&entry.bead);
            let live = sessions.iter().find(|view| view.is_live());
            let live = live.map(|view| view.session.name.as_str());
            if !wait_reasons(&entry, &beads, live).is_empty() {
                continue;
            }
            let Ok(slot) = self.runtime.try_slot(run_starts).await else {
                break;
            };
            events.extend(self.start(&entry, &beads, slot).await?);
        }
        Ok(events)
    }

    /// Removes each entry whose bead has an agent session since the approval.
    /// Records a failure for a start that ended without a session. This
    /// process has the lock, so no other process does such a start now.
    async fn settle(&self, entries: &[QueueEntry]) -> anyhow::Result<()> {
        for entry in entries {
            let views = self.runtime.bead_sessions(&entry.bead);
            let sessions: Vec<AgentSession> = views.into_iter().map(|view| view.session).collect();
            let bead = entry.bead.clone();
            if entry.is_started(&sessions) {
                tracing::info!(bead, "the bead of a queue entry has an agent");
                self.store.run(move |s| s.finish_start(&bead)).await?;
            } else if entry.start.as_ref().is_some_and(|start| start.running) {
                let error = "bdm stopped during the start".to_owned();
                self.store
                    .run(move |s| s.fail_start(&bead, error, true, Utc::now()))
                    .await?;
            }
        }
        Ok(())
    }

    /// Starts one entry. `slot` lives until the session runs.
    async fn start(
        &self,
        entry: &QueueEntry,
        beads: &[Bead],
        slot: StartSlot,
    ) -> anyhow::Result<Option<Event>> {
        let seen = entry.clone();
        let begun = self.store.run(move |s| s.begin_start(&seen, Utc::now()));
        match begun.await {
            Ok(()) => {}
            // The operator changed the queue after the read.
            Err(QueueError::Paused | QueueError::Changed(_) | QueueError::NotInQueue(_)) => {
                return Ok(None);
            }
            Err(error) => return Err(error.into()),
        }
        let bead = entry.bead.clone();
        let id = bead.clone();
        match self.launch(entry, beads, slot).await {
            Ok((session, warnings)) => {
                self.store.run(move |s| s.finish_start(&id)).await?;
                Ok(Some(Event::Started {
                    bead,
                    session,
                    warnings,
                }))
            }
            Err(StartFailure { error, counts }) => {
                let reason = error.clone();
                self.store
                    .run(move |s| s.fail_start(&id, reason, counts, Utc::now()))
                    .await?;
                Ok(Some(Event::Failed { bead, error }))
            }
        }
    }

    /// The start of `bdm start <bead>`: the checks, the claim, then the agent
    /// with the same first prompt. It does not start without the claim.
    async fn launch(
        &self,
        entry: &QueueEntry,
        beads: &[Bead],
        slot: StartSlot,
    ) -> Result<(String, Vec<String>), StartFailure> {
        let (runtime, config) = (&self.runtime, &self.env.config);
        let id = BeadId::from(entry.bead.as_str());
        let mut options = StartOptions {
            size: self.size,
            agent: entry.agent.clone(),
            slot: Some(slot),
            ..StartOptions::default()
        };
        let agent = entry.agent.as_deref().unwrap_or(&config.agent.default);
        let cli = AgentCli::of(config, runtime.agents(), agent)
            .ok_or_else(|| CoreError::UnknownAgent(agent.to_owned()).to_string());
        check_agent_start(runtime, cli, &options)
            .await
            .map_err(StartFailure::new)?;
        if runtime.uses_worktree(&options) {
            // The operator confirmed these values. An agent can change the
            // bead later.
            if let Some(confirmed) = &entry.confirmed {
                options.promotion = Some(confirmed.promotion.clone());
                options.paths = confirmed.paths.clone();
                options.stage_confirmed = true;
            } else {
                let values = read_for_session(&config.promote, self.env.beads.as_ref(), &id);
                let values = values.await.map_err(StartFailure::new)?;
                options.promotion = values.promotion;
                options.paths = values.paths;
            }
            runtime
                .check_promotion(id.as_str(), &options)
                .await
                .map_err(StartFailure::new)?;
        }
        let title = beads.iter().find(|bead| bead.id == id);
        let title = title.map_or("", |bead| bead.title.as_str());
        let prepared = brief::prepare(self.env.beads.as_ref(), &id, title).await;
        if !prepared.brief.claimed {
            return Err(StartFailure {
                error: prepared.warnings.join("; "),
                counts: false,
            });
        }
        let started = runtime
            .start_agent_with(id.as_str(), &prepared.brief, options)
            .await
            .map_err(StartFailure::new)?;
        let name = started.view.session.name;
        if let Some(status) = exited_at_once(runtime, &name).await {
            let error = format!("the agent in {name} exited at once: {status}");
            return Err(StartFailure::new(error));
        }
        let mut warnings = prepared.warnings;
        warnings.extend(started.warnings.iter().map(ToString::to_string));
        Ok((name, warnings))
    }
}

#[cfg(test)]
pub(crate) mod tests;

//! Starts the approved entries of the queue while the TUI is open
//! (ARCHITECTURE 8.30).
//!
//! Only one process starts entries: it holds the lock of
//! [`QueueStore::try_starter`]. One [`Starter::step`] does this:
//!
//! 1. Remove each entry whose run started, and settle a start that a crash
//!    stopped.
//! 2. For each entry that can start, in the order of the queue: reserve an
//!    agent slot, record the begin, and start the run with
//!    [`start::Starter`]. The run keeps the id of its entry.
//!
//! A workflow that publishes never starts here: the operator must see its plan
//! (`bdm queue start`).
//!
//! A machine without room ends the step before a claim. The reservation is a
//! lock of this process, so a crash loses no slot. The entry stays in the
//! record until the agent runs, so a crash loses no bead.

use std::time::Duration;

use anyhow::Context as _;
use beadmux_beads::{Bead, BeadId};
use beadmux_core::delegate::StepCaller;
use beadmux_core::promote::StartValues;
use beadmux_core::queue::{QueueEntry, QueueError, QueueStore, wait_reasons};
use beadmux_core::runtime::{Runtime, StartOptions};
use beadmux_core::slots::StartSlot;
use beadmux_core::start::{AgentRequest, Request, StartError};
use beadmux_core::{AgentSession, Flock};
use chrono::Utc;

use crate::delegate::{DelegateEnv, exited_at_once};
use crate::queue_ops::has_voyage;
use crate::start::{self, Started};

/// The time between two steps.
pub const INTERVAL: Duration = Duration::from_secs(10);

/// What a step did with one entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// The run started, and its entry left the queue.
    Started {
        /// The bead.
        bead: String,
        /// The new session, or the run of a workflow.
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

impl From<anyhow::Error> for StartFailure {
    fn from(error: anyhow::Error) -> Self {
        Self {
            // No agent can have started.
            counts: !matches!(error.downcast_ref(), Some(StartError::NoClaim(_))),
            error: format!("{error:#}"),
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
            let event = self.start(&entry, &beads, slot).await?;
            let is_started = matches!(event, Some(Event::Started { .. }));
            events.extend(event);
            // The driver takes the slot of its agent itself. The next step
            // counts it.
            if is_started && entry.workflow.is_some() {
                break;
            }
        }
        Ok(events)
    }

    /// Removes each entry whose run has its voyage, or whose bead has an agent
    /// session since the approval. Records a failure for a start that ended
    /// without one. This process has the lock, so no other process does such a
    /// start now.
    async fn settle(&self, entries: &[QueueEntry]) -> anyhow::Result<()> {
        for entry in entries {
            let views = self.runtime.bead_sessions(&entry.bead);
            let bead = entry.run();
            if entry.has_agent(&views) || self.has_voyage(entry).await? {
                let lost = views.iter().find(|view| entry.adopts(&view.session));
                if let Some(AgentSession { name, .. }) = lost.map(|view| &view.session) {
                    self.runtime.adopt_run(name, entry.run()).await?;
                }
                tracing::info!(bead, "the run of a queue entry started");
                self.store.run(move |s| s.finish_start(&bead)).await?;
            } else if entry.start.as_ref().is_some_and(|start| start.running)
                && !entry.operator_starts(Utc::now())
            {
                let error = "bdm stopped during the start".to_owned();
                self.store
                    .run(move |s| s.fail_start(&bead, error, true, Utc::now()))
                    .await?;
            }
        }
        Ok(())
    }

    async fn has_voyage(&self, entry: &QueueEntry) -> anyhow::Result<bool> {
        has_voyage(&self.env.delegation(), entry).await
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
        let id = entry.run();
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
                // Without its driver, the voyage has the recovery.
                if self.has_voyage(entry).await? {
                    self.store.run(move |s| s.finish_start(&id)).await?;
                } else {
                    self.store
                        .run(move |s| s.fail_start(&id, reason, counts, Utc::now()))
                        .await?;
                }
                Ok(Some(Event::Failed { bead, error }))
            }
        }
    }

    /// The common start ([`start::Starter`]), with a new check of everything. The
    /// entry is no consent: only a stage that the operator confirmed gives one.
    async fn launch(
        &self,
        entry: &QueueEntry,
        beads: &[Bead],
        slot: StartSlot,
    ) -> Result<(String, Vec<String>), StartFailure> {
        let (runtime, config) = (&self.runtime, &self.env.config);
        let beads_client = self.env.beads.as_ref();
        let starter = start::Starter::new(runtime, config, beads_client, StepCaller::Operator);
        let (request, is_confirmed) = match &entry.workflow {
            Some(workflow) => {
                drop(slot);
                (Request::Workflow(workflow.request(&entry.bead)), false)
            }
            None => {
                let agent = self.agent(entry, beads, slot);
                let is_confirmed = agent.values.is_some();
                (Request::Agent(Box::new(agent)), is_confirmed)
            }
        };
        let preview = starter.preview(request).await?;
        // The caller `Operator` is no consent. Only the recorded answer gives
        // one, for the values that the operator saw.
        let consent = is_confirmed.then(|| preview.accept());
        let started = starter.start_queued(preview, consent.as_ref(), entry.run());
        match started.await? {
            Started::Workflow(voyage) => Ok((voyage.start.id, Vec::new())),
            Started::Coordinated(run) => Ok((run.id, Vec::new())),
            Started::Agent { view, warnings } => {
                let name = view.session.name;
                if let Some(status) = exited_at_once(runtime, &name).await {
                    let error = format!("the agent in {name} exited at once: {status}");
                    return Err(StartFailure {
                        error,
                        counts: true,
                    });
                }
                Ok((name, warnings))
            }
        }
    }

    fn agent(&self, entry: &QueueEntry, beads: &[Bead], slot: StartSlot) -> AgentRequest {
        let bead = BeadId::from(entry.bead.as_str());
        let options = StartOptions {
            size: self.size,
            agent: entry.agent.clone(),
            slot: Some(slot),
            ..StartOptions::default()
        };
        // The operator confirmed these values. An agent can change the bead
        // later.
        let confirmed = entry.confirmed.as_ref();
        let confirmed = confirmed.filter(|_| entry.approved_at.is_some());
        let confirmed = confirmed.filter(|_| self.runtime.uses_worktree(&options));
        let title = beads.iter().find(|found| found.id == bead);
        AgentRequest {
            title: Some(title.map_or_else(String::new, |bead| bead.title.clone())),
            values: confirmed.map(|stage| StartValues {
                promotion: Some(stage.promotion.clone()),
                paths: stage.paths.clone(),
            }),
            bead,
            options,
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;

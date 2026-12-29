//! The steps of a delegated run: dispatch, verify, retry, escalate,
//! takeover, pause, resume, handoff and status.
//!
//! Each step that acts holds the step lock of the run from its start to its
//! end ([`RunStore::lock_steps`]), so two processes never do steps of one
//! run at the same time. A step reads the run record, `bd` and the sessions
//! again each time: nothing stays in memory between two steps.
//!
//! The order of a dispatch for one bead:
//!
//! 1. Claim the bead for the claimant, only when it is free
//!    ([`BeadsClient::claim_unassigned`]). A bead that is not free starts
//!    nothing.
//! 2. Prepare the start point ([`WorkerHost::start_point`]).
//! 3. Write the entry of the bead in the state `running`, without a
//!    session. Thus a process that stops during the launch leaves an entry
//!    that the operator sees.
//! 4. Launch the worker ([`WorkerHost::launch`]). A failure releases the
//!    claim, counts one attempt and gives the state `failed`. It never
//!    counts as success.
//!
//! The machine is behind the trait [`WorkerHost`]: git, tmux and the agent
//! sessions. The binary implements it with the runtime, and the tests use
//! a fake.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::path::PathBuf;

use beadmux_beads::{BeadDetail, BeadEdit, BeadId, BeadStatus, BeadsClient};
use chrono::{DateTime, Utc};

use super::deliver::DeliverPart;
use super::handoff::one_line;
use super::outcome::{SessionFacts, WorkerFacts, WorkerOutcome, classify};
use super::run::{BeadEntry, BeadState, RunMode, RunRecord, RunState, RunStore};
use super::select::{
    Held, HoldReason, Prerequisite, SelectInput, Selection, Start, scope_beads, select,
};
use super::start_point::{StartPoint, StartPointError};
use super::{DelegateError, Result};
use crate::session::model::AgentStatus;

/// The note of a bead that had all attempts of the run.
pub(super) const ATTEMPTS_SPENT: &str = "The attempts of the run are spent.";
/// The longest commit id of a check that an error shows, in characters.
const COMMIT_CHARS: usize = 80;

/// The inputs of the launch of one worker.
#[derive(Debug, Clone, Copy)]
pub struct WorkerRequest<'a> {
    /// The run.
    pub run: &'a RunRecord,
    /// The bead from `bd show`, for the first prompt of the worker. The
    /// run claimed the bead before.
    pub bead: &'a BeadDetail,
    /// The number of this attempt, from 1.
    pub attempt: u8,
    /// Where the worktree of the worker starts.
    pub start_point: &'a StartPoint,
}

/// A worker that started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launched {
    /// The session name of the worker.
    pub session: String,
    /// The worktree of the worker.
    pub worktree: Option<PathBuf>,
    /// The branch of the worktree.
    pub branch: Option<String>,
}

/// What the steps of a run need from the machine.
pub trait WorkerHost: Sync {
    /// The beads with a live agent session: the bead id and the name of
    /// one such session.
    fn live_sessions(&self) -> impl Future<Output = BTreeMap<String, String>> + Send;

    /// Prepares the start point of the worker of `bead`
    /// ([`super::start_point::prepare_start_point`]).
    fn start_point(
        &self,
        bead: &str,
        after: &[Prerequisite],
    ) -> impl Future<Output = std::result::Result<StartPoint, StartPointError>> + Send;

    /// Starts a worker on the bead of `request` in a new worktree, never
    /// in the project root. `Err` gives the reason: the start failed, or
    /// the agent exited at once.
    fn launch(
        &self,
        request: WorkerRequest<'_>,
    ) -> impl Future<Output = std::result::Result<Launched, String>> + Send;

    /// The facts of the agent session `session`.
    fn facts(&self, session: &str) -> impl Future<Output = SessionFacts> + Send;

    /// Sends the follow-up prompt `text` to the idle agent session
    /// `session`. `Err` gives the reason.
    fn send(
        &self,
        session: &str,
        text: &str,
    ) -> impl Future<Output = std::result::Result<(), String>> + Send;
}

/// A worker that a dispatch started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Started {
    /// The bead id.
    pub bead: String,
    /// The number of the attempt, from 1.
    pub attempt: u8,
    /// The worker.
    pub worker: Launched,
}

/// A bead of the selection that got no worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotStarted {
    /// The bead id.
    pub bead: String,
    /// Why the bead got no worker.
    pub reason: String,
}

/// The result of a dispatch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchReport {
    /// The run record after the dispatch.
    pub run: RunRecord,
    /// The workers that started.
    pub started: Vec<Started>,
    /// The beads whose launch failed. Each one counts one attempt.
    pub failed: Vec<NotStarted>,
    /// The beads that were not free at the claim, or that need the operator
    /// before a start. They count no attempt.
    pub skipped: Vec<NotStarted>,
    /// The beads that the selection held.
    pub held: Vec<Held>,
}

/// What the coordinator found in its check of a result.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Checks {
    /// The change does the work of the bead, and the tests pass.
    Passed {
        /// The full id of the commit that the coordinator examined.
        commit: String,
    },
    /// The change or the tests have a problem.
    Failed,
}

/// The result of a verify.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifyReport {
    /// The bead id.
    pub bead: String,
    /// The state of the bead in the run after the verify.
    pub state: BeadState,
    /// The outcome of the worker from the facts of `bdm`.
    pub outcome: WorkerOutcome,
    /// The commit of a verified bead.
    pub commit: Option<String>,
}

/// The result of a retry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RetryReport {
    /// The worker got the follow-up prompt.
    Sent {
        /// The worker session.
        session: String,
        /// The number of the attempt that starts with this prompt.
        attempt: u8,
    },
    /// The bead had all attempts of the run. It now needs the operator, and
    /// the worker got no prompt.
    Escalated {
        /// The number of attempts.
        attempts: u8,
    },
}

/// One bead that the run touched, with the facts of its worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerStatus {
    /// The bead id.
    pub bead: String,
    /// The title of the bead. Empty when `bd` does not have the bead.
    pub title: String,
    /// The entry of the bead in the run record.
    pub entry: BeadEntry,
    /// The status of the worker session. `None` without a session.
    pub status: Option<AgentStatus>,
    /// The outcome of the worker. `None` when the entry has no session or
    /// `bd` does not have the bead.
    pub outcome: Option<WorkerOutcome>,
}

/// A run with the current state of its work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunStatus {
    /// The run record.
    pub run: RunRecord,
    /// The status of the coordinator session. `None` without a session.
    pub coordinator: Option<AgentStatus>,
    /// The beads that the run touched.
    pub workers: Vec<WorkerStatus>,
    /// What a dispatch can start now, and the reason for each other bead of
    /// the scope. Empty for a plan run and for a deliver run.
    pub selection: Selection,
    /// The proposal of a deliver run. The caller of [`Steps::status`] adds
    /// it. `None`: another mode, or nobody read the proposal.
    pub deliver: Option<DeliverPart>,
}

/// The steps of a run that need `bd` and the machine.
pub struct Steps<'a, H> {
    /// The run records of the workspace.
    pub store: &'a RunStore,
    /// The beads client.
    pub beads: &'a dyn BeadsClient,
    /// The machine.
    pub host: &'a H,
}

impl<H> Clone for Steps<'_, H> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<H> Copy for Steps<'_, H> {}

impl<H: WorkerHost> Steps<'_, H> {
    /// Starts workers on the beads of the run `id` that can start now. With
    /// `wanted`, only these beads start. See the order in the module docs.
    ///
    /// A plan run, a paused run and an ended run give an error, and nothing
    /// starts.
    pub async fn dispatch(
        &self,
        id: &str,
        wanted: &[String],
        now: DateTime<Utc>,
    ) -> Result<DispatchReport> {
        let _steps = self.store.lock_steps_async(id).await?;
        let run = self.store.load_async(id).await?;
        check_can_start(&run)?;
        let selection = self.selection(&run, wanted).await?;
        let mut report = DispatchReport {
            run: run.clone(),
            started: Vec::new(),
            failed: Vec::new(),
            skipped: Vec::new(),
            held: selection.held.clone(),
        };
        for start in &selection.starts {
            match self.start_one(&run, start, now).await? {
                StartResult::Started(started) => report.started.push(started),
                StartResult::Failed(reason) => report.failed.push(not_started(start, reason)),
                StartResult::Skipped(reason) => report.skipped.push(not_started(start, reason)),
            }
        }
        for held in &selection.held {
            if matches!(held.reason, HoldReason::AttemptsSpent { .. }) {
                let note = Some(ATTEMPTS_SPENT.to_owned());
                self.set_entry(id, &held.bead, now, BeadState::Escalated, note)
                    .await?;
            }
        }
        report.run = self.store.load_async(id).await?;
        Ok(report)
    }

    /// Records the check of the coordinator for the bead `bead` of the run
    /// `id`.
    ///
    /// [`Checks::Passed`] needs the outcome
    /// [`WorkerOutcome::ReadyForCheck`] from the facts of `bdm`. Else the
    /// result is [`DelegateError::NotReady`], and nothing changes. The head
    /// commit of the session branch must be the commit of the check: a
    /// branch can get a commit after the coordinator examined it. Else the
    /// result is [`DelegateError::CommitChanged`], and nothing changes.
    /// Then the bead is verified with this commit.
    ///
    /// [`Checks::Failed`] gives the state `failed`. A bead that the worker
    /// closed gets the status `in_progress` again, so `bd` does not show
    /// success.
    pub async fn verify(
        &self,
        id: &str,
        bead: &str,
        checks: Checks,
        note: Option<String>,
        now: DateTime<Utc>,
    ) -> Result<VerifyReport> {
        let _steps = self.store.lock_steps_async(id).await?;
        let run = self.store.load_async(id).await?;
        check_implement(&run)?;
        check_not_ended(&run)?;
        let entry = entry_in(&run, bead, &[BeadState::Running], "verify")?;
        let bead_id = BeadId::new(bead);
        let detail = self.beads.show(&bead_id).await?;
        let outcome = self.outcome(entry, detail.status).await;
        match checks {
            Checks::Passed { commit: reviewed } => {
                let commit = checked_commit(bead, &outcome, &reviewed)?;
                let stored = commit.clone();
                self.change_entry(id, bead, now, move |entry| {
                    entry.state = BeadState::Verified;
                    entry.commit = Some(stored);
                    entry.note = note;
                })
                .await?;
                Ok(VerifyReport {
                    bead: bead.to_owned(),
                    state: BeadState::Verified,
                    outcome,
                    commit: Some(commit),
                })
            }
            Checks::Failed => {
                self.reopen(&bead_id, detail.status).await?;
                self.set_entry(id, bead, now, BeadState::Failed, note)
                    .await?;
                Ok(VerifyReport {
                    bead: bead.to_owned(),
                    state: BeadState::Failed,
                    outcome,
                    commit: None,
                })
            }
        }
    }

    /// Sends the follow-up prompt `prompt` to the worker of the bead `bead`
    /// of the run `id` and counts one attempt. The worker must be idle.
    ///
    /// A bead that had all attempts gets no prompt: it becomes escalated
    /// ([`RetryReport::Escalated`]). A plan run, a paused run and an ended
    /// run give an error.
    pub async fn retry(
        &self,
        id: &str,
        bead: &str,
        prompt: &str,
        now: DateTime<Utc>,
    ) -> Result<RetryReport> {
        let _steps = self.store.lock_steps_async(id).await?;
        let run = self.store.load_async(id).await?;
        check_can_start(&run)?;
        let states = [BeadState::Running, BeadState::Failed];
        let entry = entry_in(&run, bead, &states, "retry")?;
        if entry.attempts >= run.limits.max_attempts {
            let note = Some(ATTEMPTS_SPENT.to_owned());
            self.set_entry(id, bead, now, BeadState::Escalated, note)
                .await?;
            return Ok(RetryReport::Escalated {
                attempts: entry.attempts,
            });
        }
        let Some(session) = entry.session.clone() else {
            return Err(DelegateError::NoWorker {
                bead: bead.to_owned(),
            });
        };
        let status = self.host.facts(&session).await.status;
        if status != Some(AgentStatus::Idle) {
            return Err(DelegateError::WorkerNotIdle {
                session,
                status: status.map_or_else(|| "unknown".to_owned(), |status| status.to_string()),
            });
        }
        if let Err(reason) = self.host.send(&session, prompt).await {
            return Err(DelegateError::Send { session, reason });
        }
        let attempt = entry.attempts.saturating_add(1);
        self.change_entry(id, bead, now, move |entry| {
            entry.state = BeadState::Running;
            entry.attempts = attempt;
            entry.note = None;
        })
        .await?;
        Ok(RetryReport::Sent { session, attempt })
    }

    /// Gives the bead `bead` of the run `id` to the operator, with the
    /// reason `note`. The run does not start or retry the bead again. The
    /// bead must be in the scope of the run.
    pub async fn escalate(
        &self,
        id: &str,
        bead: &str,
        note: String,
        now: DateTime<Utc>,
    ) -> Result<RunRecord> {
        let note = Some(note);
        self.mark(id, bead, BeadState::Escalated, note, "escalate", now)
            .await
    }

    /// The operator takes the bead `bead` of the run `id` over. The run
    /// does not touch the bead again. The worker session, the worktree and
    /// the claim stay as they are. The bead must be in the scope of the
    /// run.
    pub async fn takeover(&self, id: &str, bead: &str, now: DateTime<Utc>) -> Result<RunRecord> {
        self.mark(id, bead, BeadState::Manual, None, "takeover", now)
            .await
    }

    /// The run `id` with the current state of its work. This step changes
    /// nothing and takes no lock.
    pub async fn status(&self, id: &str) -> Result<RunStatus> {
        let run = self.store.load_async(id).await?;
        let beads = self.beads.list_all().await?;
        let selection = match run.mode {
            RunMode::Plan | RunMode::Deliver => Selection::default(),
            RunMode::Implement => self.select_in(&run, &beads, &[]).await?,
        };
        let coordinator = match &run.coordinator_session {
            Some(session) => self.host.facts(session).await.status,
            None => None,
        };
        let mut workers = Vec::new();
        for (id, entry) in &run.beads {
            let bead = beads.iter().find(|bead| bead.id.as_str() == id);
            let facts = match &entry.session {
                Some(session) => Some(self.host.facts(session).await),
                None => None,
            };
            let status = facts.as_ref().and_then(|facts| facts.status);
            let outcome = match (bead, &facts) {
                (Some(bead), Some(_)) => {
                    Some(classify(&WorkerFacts::of(facts.clone(), bead.status)))
                }
                _ => None,
            };
            workers.push(WorkerStatus {
                bead: id.clone(),
                title: bead.map(|bead| bead.title.clone()).unwrap_or_default(),
                entry: entry.clone(),
                status,
                outcome,
            });
        }
        Ok(RunStatus {
            run,
            coordinator,
            workers,
            selection,
            deliver: None,
        })
    }

    /// Reads `bd` and the sessions, and selects the beads to start.
    async fn selection(&self, run: &RunRecord, wanted: &[String]) -> Result<Selection> {
        let beads = self.beads.list_all().await?;
        self.select_in(run, &beads, wanted).await
    }

    async fn select_in(
        &self,
        run: &RunRecord,
        beads: &[beadmux_beads::Bead],
        wanted: &[String],
    ) -> Result<Selection> {
        let ready: BTreeSet<String> = self
            .beads
            .ready()
            .await?
            .into_iter()
            .map(|bead| bead.id.0)
            .collect();
        let live = self.host.live_sessions().await;
        Ok(select(&SelectInput {
            run,
            beads,
            ready: &ready,
            live: &live,
            wanted,
        }))
    }

    /// Gives a bead that the worker closed the status `in_progress` again,
    /// so `bd` does not show success. `status` is the present status.
    pub(super) async fn reopen(&self, bead: &BeadId, status: BeadStatus) -> Result<()> {
        if status == BeadStatus::Closed {
            self.beads.set_status(bead, BeadStatus::InProgress).await?;
        }
        Ok(())
    }

    /// The outcome of the worker of `entry` for a bead with `bead_status`.
    async fn outcome(&self, entry: &BeadEntry, bead_status: BeadStatus) -> WorkerOutcome {
        let facts = match &entry.session {
            Some(session) => Some(self.host.facts(session).await),
            None => None,
        };
        classify(&WorkerFacts::of(facts, bead_status))
    }

    /// The steps 1 to 4 of the module docs for one bead.
    async fn start_one(
        &self,
        run: &RunRecord,
        start: &Start,
        now: DateTime<Utc>,
    ) -> Result<StartResult> {
        let bead_id = BeadId::new(&start.bead);
        match self.beads.claim_unassigned(&bead_id, &run.claimant).await {
            Ok(true) => {}
            Ok(false) => {
                let reason = "the bead was not free at the claim".to_owned();
                return Ok(StartResult::Skipped(reason));
            }
            Err(error) => {
                return Ok(StartResult::Skipped(format!(
                    "cannot claim the bead: {error}"
                )));
            }
        }
        let point = match self.host.start_point(&start.bead, &start.after).await {
            Ok(point) => point,
            Err(StartPointError::Hold(reason)) => {
                let note = self.with_release(&bead_id, reason).await;
                let stored = Some(note.clone());
                self.set_entry(&run.id, &start.bead, now, BeadState::Escalated, stored)
                    .await?;
                return Ok(StartResult::Skipped(note));
            }
            Err(error @ (StartPointError::Git(_) | StartPointError::Read(_))) => {
                let reason = format!("cannot prepare the start point: {error}");
                return self.fail_start(run, start, reason, now).await;
            }
        };
        let detail = match self.beads.show(&bead_id).await {
            Ok(detail) => detail,
            Err(error) => {
                let reason = format!("cannot read the bead: {error}");
                return self.fail_start(run, start, reason, now).await;
            }
        };
        let attempt = start.attempt;
        self.change_entry(&run.id, &start.bead, now, move |entry| {
            entry.state = BeadState::Running;
            entry.attempts = attempt;
            entry.session = None;
            entry.commit = None;
            entry.note = None;
        })
        .await?;
        let request = WorkerRequest {
            run,
            bead: &detail,
            attempt,
            start_point: &point,
        };
        match self.host.launch(request).await {
            Ok(worker) => {
                let stored = worker.clone();
                self.change_entry(&run.id, &start.bead, now, move |entry| {
                    entry.session = Some(stored.session.clone());
                    entry.sessions.push(stored.session);
                    entry.worktree = stored.worktree;
                    entry.branch = stored.branch;
                })
                .await?;
                Ok(StartResult::Started(Started {
                    bead: start.bead.clone(),
                    attempt,
                    worker,
                }))
            }
            Err(reason) => {
                let reason = format!("the worker did not start: {reason}");
                self.fail_start(run, start, reason, now).await
            }
        }
    }

    /// Records a failed launch: releases the claim, counts the attempt and
    /// gives the state `failed`.
    async fn fail_start(
        &self,
        run: &RunRecord,
        start: &Start,
        reason: String,
        now: DateTime<Utc>,
    ) -> Result<StartResult> {
        let note = self.with_release(&BeadId::new(&start.bead), reason).await;
        let (attempt, stored) = (start.attempt, note.clone());
        self.change_entry(&run.id, &start.bead, now, move |entry| {
            entry.state = BeadState::Failed;
            entry.attempts = attempt;
            entry.session = None;
            entry.note = Some(stored);
        })
        .await?;
        Ok(StartResult::Failed(note))
    }

    /// Releases the claim of the run on `bead`: the status `open` and no
    /// assignee. Returns `reason`, with the problem of the release when it
    /// failed.
    async fn with_release(&self, bead: &BeadId, reason: String) -> String {
        let edit = BeadEdit {
            status: Some(BeadStatus::Open),
            assignee: Some(String::new()),
            ..BeadEdit::default()
        };
        match self.beads.edit(bead, &edit).await {
            Ok(()) => reason,
            Err(error) => {
                tracing::warn!(%bead, %error, "cannot release the claim of a run");
                format!("{reason}. The claim of the run stays, because bd failed: {error}")
            }
        }
    }

    /// Sets the state and the note of the entry of `bead`. Makes the entry
    /// when the run has none.
    async fn set_entry(
        &self,
        id: &str,
        bead: &str,
        now: DateTime<Utc>,
        state: BeadState,
        note: Option<String>,
    ) -> Result<()> {
        self.change_entry(id, bead, now, move |entry| {
            entry.state = state;
            entry.note = note;
        })
        .await
    }

    /// Changes the entry of `bead` in the record of the run `id`. Makes an
    /// entry in the state `running` first when the run has none.
    pub(super) async fn change_entry(
        &self,
        id: &str,
        bead: &str,
        now: DateTime<Utc>,
        change: impl FnOnce(&mut BeadEntry) + Send + 'static,
    ) -> Result<()> {
        let bead = bead.to_owned();
        self.store
            .update_async(id, now, move |record| {
                let entry = record
                    .beads
                    .entry(bead)
                    .or_insert_with(|| BeadEntry::new(BeadState::Running, now));
                change(entry);
                entry.updated_at = now;
                Ok(())
            })
            .await
    }

    /// Sets the state `state` for a bead of the scope: the escalation and
    /// the takeover.
    async fn mark(
        &self,
        id: &str,
        bead: &str,
        state: BeadState,
        note: Option<String>,
        step: &'static str,
        now: DateTime<Utc>,
    ) -> Result<RunRecord> {
        let _steps = self.store.lock_steps_async(id).await?;
        let run = self.store.load_async(id).await?;
        if run.mode == RunMode::Deliver {
            check_not_ended(&run)?;
            // Each bead of a deliver run is verified at the start, so the
            // state does not prevent the step.
            let entry = self.entry_to_mark(&run, bead, step, now).await?;
            self.change_entry(id, bead, now, move |stored| {
                *stored = BeadEntry {
                    state,
                    note,
                    ..entry
                };
            })
            .await?;
            return self.store.load_async(id).await;
        }
        check_implement(&run)?;
        check_not_ended(&run)?;
        let beads = self.beads.list_all().await?;
        let in_scope = scope_beads(&run.scope, &beads)
            .iter()
            .any(|scoped| scoped.id.as_str() == bead);
        if !in_scope {
            return Err(DelegateError::OutOfScope {
                bead: bead.to_owned(),
            });
        }
        if let Some(entry) = run.beads.get(bead)
            && entry.state == BeadState::Verified
        {
            return Err(DelegateError::WrongState {
                bead: bead.to_owned(),
                state: entry.state,
                step,
            });
        }
        self.set_entry(id, bead, now, state, note).await?;
        self.store.load_async(id).await
    }
}

/// The result of the start of one bead.
enum StartResult {
    Started(Started),
    Failed(String),
    Skipped(String),
}

fn not_started(start: &Start, reason: String) -> NotStarted {
    NotStarted {
        bead: start.bead.clone(),
        reason,
    }
}

/// Pauses the run `id`: it starts no worker and sends no retry. The
/// workers that run continue. A paused run stays paused. An ended run
/// gives [`DelegateError::RunEnded`].
pub async fn pause(store: &RunStore, id: &str, now: DateTime<Utc>) -> Result<RunRecord> {
    set_run_state(store, id, RunState::Paused, now).await
}

/// Continues the paused run `id`. An ended run gives
/// [`DelegateError::RunEnded`].
pub async fn resume(store: &RunStore, id: &str, now: DateTime<Utc>) -> Result<RunRecord> {
    set_run_state(store, id, RunState::Active, now).await
}

async fn set_run_state(
    store: &RunStore,
    id: &str,
    state: RunState,
    now: DateTime<Utc>,
) -> Result<RunRecord> {
    let _steps = store.lock_steps_async(id).await?;
    store
        .update_async(id, now, move |record| {
            check_not_ended(record)?;
            record.state = state;
            Ok(())
        })
        .await?;
    store.load_async(id).await
}

/// Ends the run `id` with a handoff to the operator. `note` gives a reason
/// when the run ends early, for example that the coordinator did not start.
/// The step stops no session, removes no worktree and releases no claim. A
/// run that is ended stays as it is.
pub async fn handoff(
    store: &RunStore,
    id: &str,
    note: Option<String>,
    now: DateTime<Utc>,
) -> Result<RunRecord> {
    let _steps = store.lock_steps_async(id).await?;
    store
        .update_async(id, now, move |record| {
            if record.is_open() {
                record.state = RunState::HandedOff;
                record.ended_at = Some(now);
                if note.is_some() {
                    record.note = note;
                }
            }
            Ok(())
        })
        .await?;
    store.load_async(id).await
}

/// Only an implement run has the steps of this module on a bead.
fn check_implement(run: &RunRecord) -> Result<()> {
    match run.mode {
        RunMode::Implement => Ok(()),
        RunMode::Plan => Err(DelegateError::PlanRun { id: run.id.clone() }),
        RunMode::Deliver => Err(DelegateError::DeliverRun { id: run.id.clone() }),
    }
}

fn check_not_ended(run: &RunRecord) -> Result<()> {
    match run.state {
        RunState::HandedOff => Err(DelegateError::RunEnded { id: run.id.clone() }),
        RunState::Active | RunState::Paused => Ok(()),
    }
}

/// A dispatch and a retry need an implement run that is active.
fn check_can_start(run: &RunRecord) -> Result<()> {
    check_implement(run)?;
    check_not_ended(run)?;
    match run.state {
        RunState::Paused => Err(DelegateError::RunPaused { id: run.id.clone() }),
        RunState::Active | RunState::HandedOff => Ok(()),
    }
}

/// The commit of a check that passed. The outcome must be
/// [`WorkerOutcome::ReadyForCheck`] with the commit `reviewed`, which the
/// coordinator examined.
pub(super) fn checked_commit(
    bead: &str,
    outcome: &WorkerOutcome,
    reviewed: &str,
) -> Result<String> {
    let WorkerOutcome::ReadyForCheck { commit } = outcome else {
        return Err(DelegateError::NotReady {
            bead: bead.to_owned(),
            outcome: outcome.to_string(),
        });
    };
    if !commit.eq_ignore_ascii_case(reviewed.trim()) {
        return Err(DelegateError::CommitChanged {
            bead: bead.to_owned(),
            reviewed: one_line(reviewed, COMMIT_CHARS),
            head: commit.clone(),
        });
    }
    Ok(commit.clone())
}

/// The entry of `bead` when its state is one of `states`.
fn entry_in<'a>(
    run: &'a RunRecord,
    bead: &str,
    states: &[BeadState],
    step: &'static str,
) -> Result<&'a BeadEntry> {
    let entry = run.beads.get(bead).ok_or_else(|| DelegateError::NotInRun {
        bead: bead.to_owned(),
    })?;
    if states.contains(&entry.state) {
        Ok(entry)
    } else {
        Err(DelegateError::WrongState {
            bead: bead.to_owned(),
            state: entry.state,
            step,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use beadmux_beads::fake::{FakeBeadsClient, bead, dependency};
    use beadmux_beads::{Bead, DepKind};
    use chrono::TimeZone;

    use super::*;
    use crate::delegate::outcome::ResultState;
    use crate::delegate::run::{NewRun, RunAgent, RunLimits, RunScope};
    use crate::worktree::WorktreeCounts;

    const CLAIMANT: &str = "Operator";

    fn at(minute: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 20, 10, minute, 0).unwrap()
    }

    #[derive(Default)]
    struct HostState {
        /// The sessions of the operator: bead id and session name.
        live: BTreeMap<String, String>,
        /// The beads whose launch fails.
        fail_launch: BTreeSet<String>,
        /// The beads whose start point needs the operator.
        hold: BTreeMap<String, String>,
        /// The facts of each session.
        facts: BTreeMap<String, SessionFacts>,
        /// The launches: bead id, attempt and start point.
        launches: Vec<(String, u8, StartPoint)>,
        /// The prompts: session and text.
        sent: Vec<(String, String)>,
        /// A bead that another actor claims after the read of the beads.
        steal: Option<String>,
    }

    struct FakeHost {
        beads: Arc<FakeBeadsClient>,
        state: Mutex<HostState>,
    }

    impl FakeHost {
        fn change<T>(&self, change: impl FnOnce(&mut HostState) -> T) -> T {
            change(&mut self.state.lock().unwrap())
        }

        fn launched(&self) -> Vec<String> {
            self.change(|state| state.launches.iter().map(|l| l.0.clone()).collect())
        }

        /// The worker of `bead` ends its turn: the status and the facts of
        /// a complete result, or of a result with a problem.
        fn finish(&self, bead: &str, facts: SessionFacts) {
            self.change(|state| state.facts.insert(session_of(bead), facts));
        }
    }

    fn session_of(bead: &str) -> String {
        format!("bdm-{bead}")
    }

    fn done(commit: &str) -> SessionFacts {
        SessionFacts {
            status: Some(AgentStatus::Idle),
            result: ResultState::Present,
            worktree: Some(WorktreeCounts {
                changed_files: 0,
                untracked_files: 0,
                unmerged_commits: 1,
                base: "main".to_owned(),
                head: Some(commit.to_owned()),
                outside: None,
            }),
        }
    }

    impl WorkerHost for FakeHost {
        async fn live_sessions(&self) -> BTreeMap<String, String> {
            let steal = self.change(|state| state.steal.take());
            if let Some(bead) = steal {
                let edit = BeadEdit {
                    status: Some(BeadStatus::InProgress),
                    assignee: Some("alice".to_owned()),
                    ..BeadEdit::default()
                };
                self.beads.edit(&BeadId::new(bead), &edit).await.unwrap();
            }
            self.change(|state| state.live.clone())
        }

        async fn start_point(
            &self,
            bead: &str,
            after: &[Prerequisite],
        ) -> std::result::Result<StartPoint, StartPointError> {
            if let Some(reason) = self.change(|state| state.hold.get(bead).cloned()) {
                return Err(StartPointError::Hold(reason));
            }
            Ok(match after.first() {
                Some(blocker) => StartPoint::Branch {
                    branch: format!("bead/{bead}"),
                    commit: blocker.commit.clone(),
                },
                None => StartPoint::Base,
            })
        }

        async fn launch(
            &self,
            request: WorkerRequest<'_>,
        ) -> std::result::Result<Launched, String> {
            let bead = request.bead.id.as_str().to_owned();
            // The claim comes before the launch.
            assert_eq!(request.bead.status, BeadStatus::InProgress);
            assert_eq!(request.bead.assignee.as_deref(), Some(CLAIMANT));
            let point = request.start_point.clone();
            self.change(|state| {
                state.launches.push((bead.clone(), request.attempt, point));
                if state.fail_launch.contains(&bead) {
                    return Err("the agent exited at once".to_owned());
                }
                let session = session_of(&bead);
                let facts = SessionFacts {
                    status: Some(AgentStatus::Running),
                    result: ResultState::Missing,
                    worktree: None,
                };
                state.facts.insert(session.clone(), facts);
                Ok(Launched {
                    session,
                    worktree: Some(PathBuf::from(format!("/repo/.bdm/worktrees/bdm-{bead}"))),
                    branch: Some(format!("bead/{bead}")),
                })
            })
        }

        async fn facts(&self, session: &str) -> SessionFacts {
            self.change(|state| state.facts.get(session).cloned())
                .unwrap_or(SessionFacts {
                    status: None,
                    result: ResultState::Missing,
                    worktree: None,
                })
        }

        async fn send(&self, session: &str, text: &str) -> std::result::Result<(), String> {
            self.change(|state| state.sent.push((session.to_owned(), text.to_owned())));
            Ok(())
        }
    }

    fn child(id: &str) -> Bead {
        let mut bead = bead(id, &format!("Title {id}"));
        bead.parent = Some("x".into());
        bead
    }

    /// The fixture of the epic `x`: two independent beads (`x.1`, `x.2`),
    /// two beads with the same area (`x.3`, `x.4`), a bead that depends on
    /// `x.1` (`x.5`) and a bead that `alice` claimed (`x.6`).
    fn fixture() -> Vec<Bead> {
        let mut epic = bead("x", "Epic");
        epic.issue_type = "epic".to_owned();
        let mut cli_one = child("x.3");
        cli_one.labels = vec!["area:cli".to_owned()];
        let mut cli_two = child("x.4");
        cli_two.labels = vec!["area:cli".to_owned()];
        let mut dependent = child("x.5");
        dependent.dependencies = Some(vec![dependency("x.5", "x.1", DepKind::Blocks)]);
        let mut claimed = child("x.6");
        claimed.status = BeadStatus::InProgress;
        claimed.assignee = Some("alice".to_owned());
        vec![
            epic,
            child("x.1"),
            child("x.2"),
            cli_one,
            cli_two,
            dependent,
            claimed,
        ]
    }

    struct World {
        _dir: tempfile::TempDir,
        store: RunStore,
        beads: Arc<FakeBeadsClient>,
        host: FakeHost,
        run: String,
    }

    impl World {
        fn new(max_workers: u8, max_attempts: u8) -> World {
            World::with_mode(RunMode::Implement, max_workers, max_attempts)
        }

        fn with_mode(mode: RunMode, max_workers: u8, max_attempts: u8) -> World {
            let dir = tempfile::tempdir().unwrap();
            let store = RunStore::new(dir.path().join("runs"));
            let new = NewRun {
                mode,
                source_run: None,
                goal: "Do the epic.".to_owned(),
                scope: RunScope {
                    epic: Some("x".to_owned()),
                    beads: Vec::new(),
                },
                limits: RunLimits {
                    max_workers,
                    max_attempts,
                },
                coordinator: RunAgent::default(),
                worker: RunAgent::default(),
                claimant: CLAIMANT.to_owned(),
                project_root: PathBuf::from("/repo"),
            };
            let run = store.create(new, at(0)).unwrap().id;
            let beads = Arc::new(FakeBeadsClient::with_beads(fixture()));
            let host = FakeHost {
                beads: Arc::clone(&beads),
                state: Mutex::new(HostState::default()),
            };
            World {
                _dir: dir,
                store,
                beads,
                host,
                run,
            }
        }

        fn steps(&self) -> Steps<'_, FakeHost> {
            Steps {
                store: &self.store,
                beads: self.beads.as_ref(),
                host: &self.host,
            }
        }

        async fn dispatch(&self) -> DispatchReport {
            self.steps().dispatch(&self.run, &[], at(1)).await.unwrap()
        }

        fn record(&self) -> RunRecord {
            self.store.load(&self.run).unwrap()
        }

        fn entry(&self, bead: &str) -> BeadEntry {
            let record = self.record();
            let entry = record.beads.get(bead);
            entry.unwrap_or_else(|| panic!("no entry {bead}")).clone()
        }

        async fn bead(&self, id: &str) -> BeadDetail {
            self.beads.show(&BeadId::new(id)).await.unwrap()
        }

        /// The worker of `bead` commits, writes its result and closes its
        /// bead.
        async fn worker_completes(&self, bead: &str, commit: &str) {
            self.beads.close(&BeadId::new(bead), "done").await.unwrap();
            self.host.finish(bead, done(commit));
        }

        async fn verify(&self, bead: &str, checks: Checks) -> Result<VerifyReport> {
            self.steps()
                .verify(&self.run, bead, checks, None, at(2))
                .await
        }
    }

    fn started(report: &DispatchReport) -> Vec<&str> {
        report.started.iter().map(|s| s.bead.as_str()).collect()
    }

    /// A check that passed for the commit `commit`.
    fn passed(commit: &str) -> Checks {
        Checks::Passed {
            commit: commit.to_owned(),
        }
    }

    fn held<'a>(report: &'a DispatchReport, bead: &str) -> &'a HoldReason {
        let held = report.held.iter().find(|held| held.bead == bead);
        &held.unwrap_or_else(|| panic!("{bead} is not held")).reason
    }

    #[tokio::test]
    async fn a_dispatch_claims_then_starts_up_to_the_limit() {
        let world = World::new(2, 2);
        let report = world.dispatch().await;
        assert_eq!(started(&report), ["x.1", "x.2"]);
        assert!(report.failed.is_empty() && report.skipped.is_empty());
        assert_eq!(held(&report, "x.3"), &HoldReason::NoSlot { max_workers: 2 });
        assert!(matches!(held(&report, "x.5"), HoldReason::Blocked { .. }));
        assert!(matches!(held(&report, "x.6"), HoldReason::Owned { .. }));
        assert_eq!(world.host.launched(), ["x.1", "x.2"]);

        // bd has the claim of the claimant, and the record has the worker.
        let detail = world.bead("x.1").await;
        assert_eq!(detail.status, BeadStatus::InProgress);
        assert_eq!(detail.assignee.as_deref(), Some(CLAIMANT));
        let entry = world.entry("x.1");
        assert_eq!(entry.state, BeadState::Running);
        assert_eq!(entry.attempts, 1);
        assert_eq!(entry.session.as_deref(), Some("bdm-x.1"));
        assert_eq!(entry.sessions, ["bdm-x.1"]);
        assert_eq!(entry.branch.as_deref(), Some("bead/x.1"));
        assert_eq!(report.run, world.record());
        assert_eq!(report.started[0].worker.session, "bdm-x.1");
        // The bead of alice did not change.
        assert_eq!(world.bead("x.6").await.assignee.as_deref(), Some("alice"));

        // A second dispatch starts nothing: the slots are in use, and a
        // bead that runs does not start again.
        let report = world.dispatch().await;
        assert!(report.started.is_empty());
        assert_eq!(world.host.launched(), ["x.1", "x.2"]);
        assert!(matches!(held(&report, "x.1"), HoldReason::Running { .. }));
        assert_eq!(held(&report, "x.3"), &HoldReason::NoSlot { max_workers: 2 });
    }

    #[tokio::test]
    async fn a_verify_frees_the_slot_and_lets_the_dependent_bead_start() {
        let world = World::new(2, 2);
        world.dispatch().await;

        // The worker closed x.1, but x.5 waits for the verify.
        world.worker_completes("x.1", "0123abc").await;
        let report = world.dispatch().await;
        assert!(report.started.is_empty());
        assert!(matches!(
            held(&report, "x.5"),
            HoldReason::Unverified { .. }
        ));

        let verified = world.verify("x.1", passed("0123abc")).await.unwrap();
        assert_eq!(verified.state, BeadState::Verified);
        assert_eq!(verified.commit.as_deref(), Some("0123abc"));
        assert!(verified.outcome.is_ready());
        let entry = world.entry("x.1");
        assert_eq!(entry.state, BeadState::Verified);
        assert_eq!(entry.commit.as_deref(), Some("0123abc"));

        // One slot is free. x.3 has the same priority and a lower id than
        // x.5, so it starts first.
        let report = world.dispatch().await;
        assert_eq!(started(&report), ["x.3"]);
        world.worker_completes("x.2", "0456def").await;
        world.verify("x.2", passed("0456def")).await.unwrap();
        let report = world.dispatch().await;
        assert_eq!(started(&report), ["x.5"]);
        assert!(matches!(held(&report, "x.4"), HoldReason::Overlap { .. }));
        // The dependent worker starts at the commit of its blocker.
        let launches = world.host.change(|state| state.launches.clone());
        let expected = StartPoint::Branch {
            branch: "bead/x.5".to_owned(),
            commit: "0123abc".to_owned(),
        };
        assert_eq!(launches.last(), Some(&("x.5".to_owned(), 1, expected)));
    }

    #[tokio::test]
    async fn a_failed_launch_releases_the_claim_and_is_never_success() {
        let world = World::new(2, 2);
        world
            .host
            .change(|state| state.fail_launch.insert("x.1".to_owned()));
        let report = world.dispatch().await;
        assert_eq!(started(&report), ["x.2"]);
        assert_eq!(report.failed.len(), 1);
        assert_eq!(report.failed[0].bead, "x.1");
        let reason = "the worker did not start: the agent exited at once";
        assert_eq!(report.failed[0].reason, reason);
        let entry = world.entry("x.1");
        assert_eq!(entry.state, BeadState::Failed);
        assert_eq!(entry.attempts, 1);
        assert_eq!(entry.session, None);
        assert!(entry.sessions.is_empty());
        assert_eq!(entry.note.as_deref(), Some(reason));
        let detail = world.bead("x.1").await;
        assert_eq!(detail.status, BeadStatus::Open);
        assert_eq!(detail.assignee.filter(|name| !name.is_empty()), None);
        // A verify of a failed launch is not possible.
        assert!(matches!(
            world.verify("x.1", passed("0123abc")).await,
            Err(DelegateError::WrongState { .. })
        ));

        // The next dispatch tries again. After the last attempt, the bead
        // needs the operator.
        let report = world.dispatch().await;
        assert_eq!(report.failed.len(), 1);
        assert_eq!(world.entry("x.1").attempts, 2);
        let report = world.dispatch().await;
        assert!(report.failed.is_empty());
        assert_eq!(
            held(&report, "x.1"),
            &HoldReason::AttemptsSpent { attempts: 2 }
        );
        let entry = world.entry("x.1");
        assert_eq!(entry.state, BeadState::Escalated);
        assert_eq!(entry.note.as_deref(), Some(ATTEMPTS_SPENT));
        let launches = world.host.launched();
        assert_eq!(launches.iter().filter(|bead| *bead == "x.1").count(), 2);
    }

    #[tokio::test]
    async fn a_bead_that_another_actor_claims_first_gets_no_worker() {
        let world = World::new(2, 2);
        world
            .host
            .change(|state| state.steal = Some("x.1".to_owned()));
        let report = world.dispatch().await;
        assert_eq!(started(&report), ["x.2"]);
        assert_eq!(report.skipped.len(), 1);
        assert_eq!(report.skipped[0].bead, "x.1");
        assert_eq!(
            report.skipped[0].reason,
            "the bead was not free at the claim"
        );
        assert_eq!(world.host.launched(), ["x.2"]);
        assert!(!world.record().beads.contains_key("x.1"));
        assert_eq!(world.bead("x.1").await.assignee.as_deref(), Some("alice"));
    }

    #[tokio::test]
    async fn a_start_point_that_needs_the_operator_releases_the_claim() {
        let world = World::new(2, 2);
        let reason = "the blockers a, b are on separate branches";
        world
            .host
            .change(|state| state.hold.insert("x.1".to_owned(), reason.to_owned()));
        let report = world.dispatch().await;
        assert_eq!(started(&report), ["x.2"]);
        assert_eq!(report.skipped[0].reason, reason);
        let entry = world.entry("x.1");
        assert_eq!(entry.state, BeadState::Escalated);
        assert_eq!(entry.attempts, 0);
        assert_eq!(world.bead("x.1").await.status, BeadStatus::Open);
        assert_eq!(world.host.launched(), ["x.2"]);
    }

    #[tokio::test]
    async fn a_passed_check_needs_the_facts_of_a_complete_result() {
        let world = World::new(2, 2);
        world.dispatch().await;
        let not_ready = |result: Result<VerifyReport>| match result {
            Err(DelegateError::NotReady { bead, outcome }) => {
                assert_eq!(bead, "x.1");
                outcome
            }
            other => panic!("{other:?}"),
        };
        // The worker works.
        let text = not_ready(world.verify("x.1", passed("0123abc")).await);
        assert_eq!(text, "the worker works");

        // A dialog, a missing result and changes that are not committed.
        world
            .beads
            .close(&BeadId::new("x.1"), "done")
            .await
            .unwrap();
        let waiting = SessionFacts {
            status: Some(AgentStatus::Waiting),
            ..done("0123abc")
        };
        let missing = SessionFacts {
            result: ResultState::Missing,
            ..done("0123abc")
        };
        let mut dirty = done("0123abc");
        if let Some(counts) = &mut dirty.worktree {
            counts.changed_files = 2;
        }
        for (facts, part) in [
            (waiting, "only the operator"),
            (missing, "no result file"),
            (dirty, "not committed"),
        ] {
            world.host.finish("x.1", facts);
            let text = not_ready(world.verify("x.1", passed("0123abc")).await);
            assert!(text.contains(part), "{text}");
            let entry = world.entry("x.1");
            assert_eq!(entry.state, BeadState::Running);
            assert_eq!(entry.commit, None);
        }

        // The worker did not close the bead.
        world
            .beads
            .set_status(&BeadId::new("x.1"), BeadStatus::InProgress)
            .await
            .unwrap();
        world.host.finish("x.1", done("0123abc"));
        let text = not_ready(world.verify("x.1", passed("0123abc")).await);
        assert!(text.contains("did not close the bead"), "{text}");

        // A bead without an entry.
        assert!(matches!(
            world.verify("x.3", passed("0123abc")).await,
            Err(DelegateError::NotInRun { bead }) if bead == "x.3"
        ));
    }

    #[tokio::test]
    async fn a_passed_check_needs_the_commit_of_the_check() {
        let world = World::new(2, 2);
        world.dispatch().await;
        world.worker_completes("x.1", "0123abc").await;
        // The branch got a commit after the check of the coordinator.
        world.host.finish("x.1", done("0456def"));
        for reviewed in ["0123abc", "0456", ""] {
            match world.verify("x.1", passed(reviewed)).await {
                Err(DelegateError::CommitChanged {
                    bead,
                    reviewed: given,
                    head,
                }) => {
                    assert_eq!((bead.as_str(), head.as_str()), ("x.1", "0456def"));
                    assert_eq!(given, reviewed);
                }
                other => panic!("{reviewed:?}: {other:?}"),
            }
            let entry = world.entry("x.1");
            assert_eq!(entry.state, BeadState::Running);
            assert_eq!(entry.commit, None);
        }
        // An id with a line break is on one line in the error.
        let error = world.verify("x.1", passed("0\n1")).await.unwrap_err();
        assert!(
            error.to_string().contains("not at the commit 0 1 of"),
            "{error}"
        );

        // The check of the head commit passes. The case of the letters has
        // no effect.
        let verified = world.verify("x.1", passed(" 0456DEF\n")).await.unwrap();
        assert_eq!(verified.state, BeadState::Verified);
        assert_eq!(verified.commit.as_deref(), Some("0456def"));
        assert_eq!(world.entry("x.1").commit.as_deref(), Some("0456def"));
    }

    #[tokio::test]
    async fn a_failed_check_reopens_the_bead_and_a_retry_counts_an_attempt() {
        let world = World::new(2, 2);
        world.dispatch().await;
        world.worker_completes("x.1", "0123abc").await;
        let note = Some("The test parser_reads_a_list fails.".to_owned());
        let report = world
            .steps()
            .verify(&world.run, "x.1", Checks::Failed, note.clone(), at(2))
            .await
            .unwrap();
        assert_eq!(report.state, BeadState::Failed);
        assert_eq!(report.commit, None);
        let entry = world.entry("x.1");
        assert_eq!(entry.state, BeadState::Failed);
        assert_eq!(entry.note, note);
        // bd does not show success.
        let detail = world.bead("x.1").await;
        assert_eq!(detail.status, BeadStatus::InProgress);
        // The failed bead holds no slot, but it does not start again.
        let report = world.dispatch().await;
        assert_eq!(started(&report), ["x.3"]);
        assert_eq!(held(&report, "x.1"), &HoldReason::Failed);

        // The retry goes to the idle worker and counts the second attempt.
        let retry = world
            .steps()
            .retry(&world.run, "x.1", "Fix the test.", at(3))
            .await
            .unwrap();
        let sent = RetryReport::Sent {
            session: "bdm-x.1".to_owned(),
            attempt: 2,
        };
        assert_eq!(retry, sent);
        let prompts = world.host.change(|state| state.sent.clone());
        assert_eq!(
            prompts,
            [("bdm-x.1".to_owned(), "Fix the test.".to_owned())]
        );
        let entry = world.entry("x.1");
        assert_eq!((entry.state, entry.attempts), (BeadState::Running, 2));
        assert_eq!(entry.note, None);

        // At the limit, the worker gets no prompt and the bead needs the
        // operator.
        let retry = world
            .steps()
            .retry(&world.run, "x.1", "Fix it again.", at(4))
            .await
            .unwrap();
        assert_eq!(retry, RetryReport::Escalated { attempts: 2 });
        assert_eq!(world.host.change(|state| state.sent.len()), 1);
        let entry = world.entry("x.1");
        assert_eq!(entry.state, BeadState::Escalated);
        assert_eq!(entry.note.as_deref(), Some(ATTEMPTS_SPENT));
        assert!(matches!(
            world.steps().retry(&world.run, "x.1", "More.", at(5)).await,
            Err(DelegateError::WrongState { .. })
        ));
    }

    #[tokio::test]
    async fn a_retry_needs_an_idle_worker() {
        let world = World::new(2, 3);
        world.dispatch().await;
        // The worker works.
        let result = world.steps().retry(&world.run, "x.1", "More.", at(2)).await;
        match result {
            Err(DelegateError::WorkerNotIdle { session, status }) => {
                assert_eq!(session, "bdm-x.1");
                assert_eq!(status, AgentStatus::Running.to_string());
            }
            other => panic!("{other:?}"),
        }
        let waiting = SessionFacts {
            status: Some(AgentStatus::Waiting),
            ..done("0123abc")
        };
        world.host.finish("x.1", waiting);
        assert!(matches!(
            world.steps().retry(&world.run, "x.1", "More.", at(2)).await,
            Err(DelegateError::WorkerNotIdle { .. })
        ));
        assert!(world.host.change(|state| state.sent.is_empty()));
        assert_eq!(world.entry("x.1").attempts, 1);

        // A bead whose launch failed has no worker for a prompt.
        world
            .host
            .change(|state| state.fail_launch.insert("x.3".to_owned()));
        world.verify("x.2", Checks::Failed).await.unwrap();
        world.dispatch().await;
        assert_eq!(world.entry("x.3").state, BeadState::Failed);
        assert!(matches!(
            world.steps().retry(&world.run, "x.3", "More.", at(2)).await,
            Err(DelegateError::NoWorker { bead }) if bead == "x.3"
        ));
    }

    #[tokio::test]
    async fn pause_stops_dispatch_and_retry_and_resume_continues() {
        let world = World::new(1, 2);
        let report = world.dispatch().await;
        assert_eq!(started(&report), ["x.1"]);
        let paused = pause(&world.store, &world.run, at(2)).await.unwrap();
        assert_eq!(paused.state, RunState::Paused);
        assert_eq!(
            pause(&world.store, &world.run, at(2)).await.unwrap().state,
            RunState::Paused
        );
        let steps = world.steps();
        assert!(matches!(
            steps.dispatch(&world.run, &[], at(3)).await,
            Err(DelegateError::RunPaused { id }) if id == world.run
        ));
        assert!(matches!(
            steps.retry(&world.run, "x.1", "More.", at(3)).await,
            Err(DelegateError::RunPaused { .. })
        ));
        assert_eq!(world.host.launched(), ["x.1"]);
        // The worker continues, and a verify during the pause works.
        world.worker_completes("x.1", "0123abc").await;
        world.verify("x.1", passed("0123abc")).await.unwrap();
        // The status shows why nothing starts.
        let status = steps.status(&world.run).await.unwrap();
        assert!(status.selection.starts.is_empty());
        let reason = status.selection.held.iter().find(|held| held.bead == "x.2");
        assert_eq!(
            reason.map(|held| &held.reason),
            Some(&HoldReason::RunPaused)
        );

        let resumed = resume(&world.store, &world.run, at(4)).await.unwrap();
        assert_eq!(resumed.state, RunState::Active);
        let report = world.dispatch().await;
        assert_eq!(started(&report), ["x.2"]);
    }

    #[tokio::test]
    async fn a_takeover_and_an_escalation_keep_the_bead_out_of_the_run() {
        let world = World::new(8, 2);
        let steps = world.steps();
        let run = steps.takeover(&world.run, "x.2", at(1)).await.unwrap();
        assert_eq!(
            run.beads.get("x.2").map(|e| e.state),
            Some(BeadState::Manual)
        );
        let note = "The description does not say which parser.".to_owned();
        steps
            .escalate(&world.run, "x.3", note.clone(), at(1))
            .await
            .unwrap();
        let report = world.dispatch().await;
        assert_eq!(started(&report), ["x.1", "x.4"]);
        assert_eq!(held(&report, "x.2"), &HoldReason::Manual);
        assert_eq!(held(&report, "x.3"), &HoldReason::Escalated);
        assert_eq!(world.entry("x.3").note, Some(note));
        // bd did not change for these beads.
        assert_eq!(world.bead("x.2").await.status, BeadStatus::Open);

        // A takeover of a bead with a worker keeps the session and the claim.
        let run = steps.takeover(&world.run, "x.1", at(2)).await.unwrap();
        let entry = run.beads.get("x.1").unwrap();
        assert_eq!(entry.state, BeadState::Manual);
        assert_eq!(entry.session.as_deref(), Some("bdm-x.1"));
        assert_eq!(world.bead("x.1").await.assignee.as_deref(), Some(CLAIMANT));
        assert!(matches!(
            world.verify("x.1", passed("0123abc")).await,
            Err(DelegateError::WrongState {
                state: BeadState::Manual,
                ..
            })
        ));

        // Only beads of the scope, and not a verified bead.
        for bad in ["x", "y.1", "nope"] {
            assert!(matches!(
                steps.takeover(&world.run, bad, at(3)).await,
                Err(DelegateError::OutOfScope { bead }) if bead == bad
            ));
        }
        world.worker_completes("x.4", "0456def").await;
        world.verify("x.4", passed("0456def")).await.unwrap();
        assert!(matches!(
            steps.takeover(&world.run, "x.4", at(3)).await,
            Err(DelegateError::WrongState {
                step: "takeover",
                ..
            })
        ));
    }

    #[tokio::test]
    async fn a_handoff_ends_the_run_and_changes_no_session_and_no_claim() {
        let world = World::new(2, 2);
        world.dispatch().await;
        let ended = handoff(&world.store, &world.run, None, at(5))
            .await
            .unwrap();
        assert_eq!(ended.state, RunState::HandedOff);
        assert_eq!(ended.ended_at, Some(at(5)));
        // The work stays: the entries, the claims and the sessions.
        assert_eq!(ended.beads.len(), 2);
        assert_eq!(world.bead("x.1").await.assignee.as_deref(), Some(CLAIMANT));
        assert_eq!(world.host.change(|state| state.facts.len()), 2);

        let steps = world.steps();
        for result in [
            steps.dispatch(&world.run, &[], at(6)).await.map(|_| ()),
            steps
                .retry(&world.run, "x.1", "More.", at(6))
                .await
                .map(|_| ()),
            world.verify("x.1", Checks::Failed).await.map(|_| ()),
            steps.takeover(&world.run, "x.2", at(6)).await.map(|_| ()),
            pause(&world.store, &world.run, at(6)).await.map(|_| ()),
            resume(&world.store, &world.run, at(6)).await.map(|_| ()),
        ] {
            assert!(
                matches!(result, Err(DelegateError::RunEnded { ref id }) if *id == world.run),
                "{result:?}"
            );
        }
        // A second handoff changes nothing.
        let note = Some("again".to_owned());
        let again = handoff(&world.store, &world.run, note, at(7))
            .await
            .unwrap();
        assert_eq!(again, ended);
        // The status still shows the work.
        let status = steps.status(&world.run).await.unwrap();
        assert_eq!(status.workers.len(), 2);
        assert!(status.selection.starts.is_empty());
    }

    #[tokio::test]
    async fn a_plan_run_starts_no_worker() {
        let world = World::with_mode(RunMode::Plan, 2, 2);
        let steps = world.steps();
        let is_plan = |result: Result<()>| {
            assert!(
                matches!(result, Err(DelegateError::PlanRun { ref id }) if *id == world.run),
                "{result:?}"
            );
        };
        is_plan(steps.dispatch(&world.run, &[], at(1)).await.map(|_| ()));
        is_plan(
            steps
                .retry(&world.run, "x.1", "Go.", at(1))
                .await
                .map(|_| ()),
        );
        is_plan(world.verify("x.1", passed("0123abc")).await.map(|_| ()));
        is_plan(steps.takeover(&world.run, "x.1", at(1)).await.map(|_| ()));
        let note = "A question.".to_owned();
        is_plan(
            steps
                .escalate(&world.run, "x.1", note, at(1))
                .await
                .map(|_| ()),
        );
        assert!(world.host.launched().is_empty());
        assert_eq!(world.bead("x.1").await.status, BeadStatus::Open);
        let status = steps.status(&world.run).await.unwrap();
        assert_eq!(status.selection, Selection::default());
        // A plan run can pause and end.
        pause(&world.store, &world.run, at(2)).await.unwrap();
        let ended = handoff(&world.store, &world.run, None, at(3))
            .await
            .unwrap();
        assert_eq!(ended.state, RunState::HandedOff);
    }

    #[tokio::test]
    async fn a_deliver_run_refuses_the_steps_of_an_implement_run() {
        let world = World::with_mode(RunMode::Deliver, 2, 2);
        let steps = world.steps();
        let (run, now) = (world.run.as_str(), at(1));
        let note = "A question.".to_owned();
        for result in [
            steps.dispatch(run, &[], now).await.map(|_| ()),
            steps.retry(run, "x.1", "Go.", now).await.map(|_| ()),
            world.verify("x.1", passed("0123abc")).await.map(|_| ()),
        ] {
            assert!(
                matches!(result, Err(DelegateError::DeliverRun { ref id }) if id == run),
                "{result:?}"
            );
        }
        // The takeover and the escalation use the beads of the proposal
        // record, which this run does not have.
        for result in [
            steps.takeover(run, "x.1", now).await,
            steps.escalate(run, "x.1", note, now).await,
        ] {
            assert!(matches!(result, Err(DelegateError::NoProposal { .. })));
        }
        assert!(world.host.launched().is_empty());
        assert_eq!(world.bead("x.1").await.status, BeadStatus::Open);
        let status = steps.status(run).await.unwrap();
        assert_eq!(status.selection, Selection::default());
        // A deliver run can pause, continue and end.
        pause(&world.store, run, at(2)).await.unwrap();
        resume(&world.store, run, at(3)).await.unwrap();
        let ended = handoff(&world.store, run, None, at(4)).await.unwrap();
        assert_eq!(ended.state, RunState::HandedOff);
    }

    #[tokio::test]
    async fn the_status_gives_the_outcome_of_each_worker() {
        let world = World::new(2, 2);
        world
            .store
            .update(&world.run, at(0), |record| {
                record.coordinator_session = Some("bdm-root-repo".to_owned());
                Ok(())
            })
            .unwrap();
        let idle = SessionFacts {
            status: Some(AgentStatus::Idle),
            result: ResultState::Missing,
            worktree: None,
        };
        world
            .host
            .change(|state| state.facts.insert("bdm-root-repo".to_owned(), idle));
        world
            .host
            .change(|state| state.fail_launch.insert("x.2".to_owned()));
        world.dispatch().await;
        world.worker_completes("x.1", "0123abc").await;

        let status = world.steps().status(&world.run).await.unwrap();
        assert_eq!(status.coordinator, Some(AgentStatus::Idle));
        assert_eq!(status.run, world.record());
        let worker = |bead: &str| status.workers.iter().find(|w| w.bead == bead).unwrap();
        let one = worker("x.1");
        assert_eq!(one.title, "Title x.1");
        assert_eq!(one.status, Some(AgentStatus::Idle));
        assert!(one.outcome.as_ref().is_some_and(WorkerOutcome::is_ready));
        let two = worker("x.2");
        assert_eq!(two.entry.state, BeadState::Failed);
        assert_eq!((two.status, &two.outcome), (None, &None));
        // The failed launch can start again, and x.3 can start in the free
        // slot of x.2.
        let starts: Vec<&str> = status
            .selection
            .starts
            .iter()
            .map(|s| s.bead.as_str())
            .collect();
        assert_eq!(starts, ["x.2"]);
        // The status changed nothing.
        assert_eq!(world.host.launched(), ["x.1", "x.2"]);
    }

    #[tokio::test]
    async fn only_the_wanted_beads_start() {
        let world = World::new(8, 2);
        let wanted = ["x.2".to_owned(), "x.6".to_owned(), "y.9".to_owned()];
        let report = world
            .steps()
            .dispatch(&world.run, &wanted, at(1))
            .await
            .unwrap();
        assert_eq!(started(&report), ["x.2"]);
        assert!(matches!(held(&report, "x.6"), HoldReason::Owned { .. }));
        assert_eq!(held(&report, "y.9"), &HoldReason::UnknownBead);
        assert_eq!(world.host.launched(), ["x.2"]);
    }
}

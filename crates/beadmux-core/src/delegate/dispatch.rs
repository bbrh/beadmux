//! The steps of a delegated run: dispatch, verify, retry, escalate,
//! takeover, pause, resume, handoff and status.
//!
//! Each step that acts holds the step lock of the run from its start to its
//! end ([`RunStore::lock_steps`]), so two processes never do steps of one
//! run at the same time. A step reads the run record, `bd` and the sessions
//! again each time: nothing stays in memory between two steps.
//!
//! The order of a dispatch for one bead, after the selection and, in a routed
//! run, the choice of its profile ([`super::route`]):
//!
//! 1. Write the entry of the bead in the state `running` with a new
//!    [`Attempt`] in the phase `claiming`.
//! 2. Claim the bead for the claimant, only when it is free
//!    ([`BeadsClient::claim_unassigned`]). A bead that is not free starts
//!    nothing, and the entry gets its old value. Else the phase is
//!    `claimed`.
//! 3. Prepare the start point ([`WorkerHost::start_point`]).
//! 4. Write the phase `launching` and count the attempt.
//! 5. Launch the worker ([`WorkerHost::launch`]), and write its session and
//!    the phase `launched`. A failure releases the claim and gives the
//!    state `failed`. It never counts as success.
//!
//! A retry writes the phase `prompting` and counts the attempt before it
//! sends the prompt, and writes the phase `prompted` after it. Thus a
//! process that stops leaves an intent for each external action that it
//! possibly did.
//!
//! The coordinator and the operator can do the steps, and only the operator
//! does a takeover ([`StepCaller`]). The recovery after a crash is in
//! [`super::recover`].
//!
//! The machine is behind the trait [`WorkerHost`]: git, tmux and the agent
//! sessions. The binary implements it with the runtime, and the tests use
//! a fake.

use crate::engine::Command;
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::path::{Path, PathBuf};

use beadmux_beads::{Bead, BeadDetail, BeadId, BeadStatus, BeadsClient};
use chrono::{DateTime, Utc};

use super::caller::{StepCaller, load_for_coordinator};
use super::deliver::DeliverPart;
use super::git_facts::{BranchFact, GitFacts, GitQuery};
use super::handoff::one_line;
use super::outcome::{SessionFacts, WorkerFacts, WorkerOutcome, classify};
use super::reconcile::{Finding, SeenSession, UnknownFact, given_at};
use super::route::{Route, RouteFacts, Router, Tasks, classified};
use super::run::{
    Attempt, AttemptCheck, AttemptKind, AttemptPhase, BeadEntry, BeadState, BranchRelease,
    CheckOutcome, RunMode, RunRecord, RunStore, SessionIdentity, StepLock,
};
use super::select::{
    BlockerCheck, DependentBead, Held, HoldReason, Prerequisite, SelectInput, Selection, Start,
    dependent_beads, entry_branch, free_beads, scope_beads, select, select_with,
};
use super::start_point::{StartPoint, StartPointError};
use super::{DelegateError, Result};
use crate::routing::{Profile, Task};
use crate::session::model::AgentStatus;

/// The note of a bead that had all attempts of the run.
pub(super) const ATTEMPTS_SPENT: &str = "The attempts of the run are spent.";
/// The end of the reason when a claim gave an error and the bead is possibly
/// claimed.
const CLAIM_UNKNOWN: &str = ". The bead is possibly claimed, so the run keeps it";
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
    /// The recorded choice in a routed run. `None`: [`RunRecord::worker`].
    pub route: Option<&'a Route>,
}

/// The inputs of the restart of one worker.
#[derive(Debug, Clone, Copy)]
pub struct RestartRequest<'a> {
    /// The run. Its claimant has the bead.
    pub run: &'a RunRecord,
    /// The bead from `bd show`.
    pub bead: &'a BeadDetail,
    /// The session of the worker that is gone.
    pub gone: &'a SessionIdentity,
    /// The worktree of that worker.
    pub worktree: &'a Path,
    /// The branch of the worktree.
    pub branch: &'a str,
    /// The head commit of the branch. A branch at another commit must give an
    /// error before a session starts.
    pub head: &'a str,
    /// The commit where the work on the bead started.
    pub base_commit: &'a str,
    /// The recorded choice of the worker that is gone, in a routed run.
    pub route: Option<&'a Route>,
}

/// A restart that did not work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestartError {
    /// The cause.
    pub reason: String,
    /// The new session, when one started and then ended.
    pub session: Option<SessionIdentity>,
}

/// The inputs of the check of a worker that the run did not record.
#[derive(Debug, Clone, Copy)]
pub struct AdoptRequest<'a> {
    /// The bead id.
    pub bead: &'a str,
    /// The session.
    pub session: &'a SessionIdentity,
    /// Where its worktree had to start. `None`: a restart in the worktree of
    /// an earlier worker, which has the commits of that worker.
    pub start_point: Option<&'a StartPoint>,
}

/// A worker that started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launched {
    /// The session of the worker.
    pub session: SessionIdentity,
    /// The worktree of the worker.
    pub worktree: Option<PathBuf>,
    /// The branch of the worktree.
    pub branch: Option<String>,
    /// The head commit of the worktree at the start.
    pub base_commit: Option<String>,
    /// The agent, the model and the effort in the session record. `None`: the
    /// choice of the request.
    pub choice: Option<Profile>,
}

/// What the steps of a run need from the machine.
pub trait WorkerHost: Sync {
    /// The time now, for the phases of an attempt. It has the same clock as
    /// the start times of the sessions.
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }

    /// The beads with a live agent session: the bead id and the name of
    /// one such session.
    fn live_sessions(&self) -> impl Future<Output = BTreeMap<String, String>> + Send;

    /// The usage limits, and what decides now if a worker can start with a
    /// profile, for the choice of a profile for `tasks`. `run` is a routed run.
    /// `Err` gives the reason.
    fn route_facts(
        &self,
        run: &RunRecord,
        tasks: &[Task],
    ) -> impl Future<Output = std::result::Result<RouteFacts, String>> + Send;

    /// Prepares the start point of the worker of `bead`
    /// ([`super::start_point::prepare_start_point`]).
    fn start_point(
        &self,
        bead: &str,
        after: &[Prerequisite],
    ) -> impl Future<Output = std::result::Result<StartPoint, StartPointError>> + Send;

    /// Does the worker of `bead` get the work of all blockers
    /// ([`super::blockers::check_blockers`])? The read changes nothing.
    fn check_blockers(&self, bead: &DependentBead) -> impl Future<Output = BlockerCheck> + Send;

    /// The reason why an old session branch holds `bead`, with the verified
    /// blockers `after` ([`super::start_point::check_old_branch`]). The read
    /// changes nothing.
    fn check_old_branch(
        &self,
        bead: &str,
        after: &[Prerequisite],
    ) -> impl Future<Output = Option<String>> + Send;

    /// Starts a worker on the bead of `request` in a new worktree, never
    /// in the project root. `Err` gives the reason: the start failed, or
    /// the agent exited at once.
    fn launch(
        &self,
        request: WorkerRequest<'_>,
    ) -> impl Future<Output = std::result::Result<Launched, String>> + Send;

    /// Starts a worker again in the worktree and on the branch of a worker
    /// that is gone. It makes, moves and cleans no worktree, and it changes no
    /// file, commit or branch.
    fn restart(
        &self,
        request: RestartRequest<'_>,
    ) -> impl Future<Output = std::result::Result<Launched, RestartError>> + Send;

    /// Does the checks of [`WorkerHost::launch`] for a worker that started
    /// before a crash. It changes nothing and stops no session. `Err` gives
    /// the reason why the session cannot be a worker of the run.
    fn check_adoption(
        &self,
        request: AdoptRequest<'_>,
    ) -> impl Future<Output = std::result::Result<Launched, String>> + Send;

    /// Starts a coordinator session for `run` in the project root. It does
    /// not wait for a command of the coordinator: such a command waits for
    /// the step lock, which the caller holds. `Err` gives the reason.
    fn start_coordinator(
        &self,
        run: &RunRecord,
    ) -> impl Future<Output = std::result::Result<SessionIdentity, String>> + Send;

    /// Waits a short time after the start of the session `session`. Gives its
    /// status when the agent exited.
    fn exited_at_once(&self, session: &str) -> impl Future<Output = Option<String>> + Send;

    /// The facts of the agent session `session`.
    fn facts(&self, session: &str) -> impl Future<Output = SessionFacts> + Send;

    /// All agent sessions of the workspace, also the sessions that ended and
    /// have a record. `None`: `bdm` cannot read them.
    fn sessions(&self) -> impl Future<Output = Option<Vec<SeenSession>>> + Send;

    /// The git facts for each query, in the order of `queries`
    /// ([`super::git_facts::read_git_facts`]). The read changes nothing.
    fn git_facts(&self, queries: &[GitQuery]) -> impl Future<Output = Vec<GitFacts>> + Send;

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
    /// The choice of the worker in a routed run.
    pub route: Option<Route>,
    /// What `bdm` cannot know about the work in the start commit. The note of
    /// the entry has it too.
    pub warning: Option<String>,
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
#[derive(Debug, Clone, PartialEq)]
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
    /// The status of the bead in `bd` after the verify.
    pub bead_status: BeadStatus,
    /// The assignee of the bead in `bd`. It is untrusted.
    pub assignee: Option<String>,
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
#[derive(Debug, Clone, PartialEq)]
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
    /// Who asks for the steps.
    pub caller: &'a StepCaller,
}

impl<H> Clone for Steps<'_, H> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<H> Copy for Steps<'_, H> {}

impl<H: WorkerHost> Steps<'_, H> {
    /// Takes the step lock of the run `id`, and reads the run for the step
    /// `what` of the coordinator or of the operator.
    async fn begin(
        &self,
        id: &str,
        what: &'static str,
        now: DateTime<Utc>,
    ) -> Result<(StepLock, RunRecord)> {
        let lock = self.store.lock_steps_async(id).await?;
        let run = load_for_coordinator(self.store, id, &lock, self.caller, what, now).await?;
        Ok((lock, run))
    }

    /// Takes the step lock of the run `id`, and reads the run for the step
    /// `what` of the operator.
    pub(super) async fn begin_operator(
        &self,
        id: &str,
        what: &'static str,
    ) -> Result<(StepLock, RunRecord)> {
        self.caller.check_operator(what)?;
        let lock = self.store.lock_steps_async(id).await?;
        let run = self.store.load_async(id).await?;
        Ok((lock, run))
    }

    /// Starts workers on the beads of the run `id` that can start now. With
    /// `wanted`, only these beads start. See the order in the module docs.
    ///
    /// In a routed run, `tasks` gives the classification of each bead, and the
    /// approved policy gives the profile of each worker ([`super::route`]). In
    /// another run, `tasks` must be empty ([`DelegateError::NotRouted`]).
    ///
    /// A plan run, a paused run and an ended run give an error, and nothing
    /// starts.
    pub async fn dispatch(
        &self,
        id: &str,
        wanted: &[String],
        tasks: &Tasks,
        now: DateTime<Utc>,
    ) -> Result<DispatchReport> {
        let (_steps, run) = self.begin(id, "start workers", now).await?;
        check_can_start(&run)?;
        let (selection, mut routes) = self.selection(&run, wanted, tasks).await?;
        let mut report = DispatchReport {
            run: run.clone(),
            started: Vec::new(),
            failed: Vec::new(),
            skipped: Vec::new(),
            held: selection.held.clone(),
        };
        for start in &selection.starts {
            let route = routes.remove(&start.bead);
            match self.start_one(&run, start, route, now).await? {
                StartResult::Started(started) => report.started.push(*started),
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
    /// Then the bead is verified with this commit. A result that is older
    /// than the last start or prompt gives [`DelegateError::NotReady`].
    ///
    /// [`Checks::Failed`] gives the state `failed`. A bead that the worker
    /// closed gets the status `in_progress` again, so `bd` does not show
    /// success. The bead of another person does not change in `bd`. When the
    /// bead changes in `bd` during the check, the result is
    /// [`DelegateError::Refused`], and nothing changes. A start
    /// that stopped before its end has no result: a failed check of it gives
    /// [`DelegateError::Refused`], because its worker possibly lives.
    pub async fn verify(
        &self,
        id: &str,
        bead: &str,
        checks: Checks,
        note: Option<String>,
        now: DateTime<Utc>,
    ) -> Result<VerifyReport> {
        let (_steps, run) = self.begin(id, "record a check", now).await?;
        check_implement(&run)?;
        run.check_open()?;
        let entry = entry_in(&run, bead, &[BeadState::Running], "verify")?;
        let stopped = entry.open_attempt().map(|attempt| attempt.phase);
        if let Some(phase) = stopped.filter(|phase| *phase != AttemptPhase::Prompting) {
            let reason = format!(
                "a step stopped in the phase {}. The operator recovers it first with `bdm \
                 delegate recover`",
                phase.as_str()
            );
            let bead = bead.to_owned();
            return Err(match checks {
                Checks::Passed { .. } => DelegateError::NotReady {
                    bead,
                    outcome: reason,
                },
                Checks::Failed => DelegateError::Refused {
                    bead,
                    step: "verify",
                    reason,
                },
            });
        }
        let bead_id = BeadId::new(bead);
        let detail = self.beads.show(&bead_id).await?;
        let facts = self.worker_facts(entry).await;
        let session = facts.as_ref().and_then(|facts| facts.identity.clone());
        let head = facts
            .as_ref()
            .and_then(|facts| facts.worktree.as_ref()?.head.clone());
        let result_at = facts.as_ref().and_then(|facts| facts.result_at);
        let outcome = classify(&WorkerFacts::of(facts, detail.status));
        let check = move |entry: &mut BeadEntry, outcome, head| {
            // A failed attempt has no result.
            let mut attempts = entry.history.iter_mut().rev();
            let Some(attempt) = attempts.find(|a| a.phase != AttemptPhase::Failed) else {
                return;
            };
            attempt.check = Some(AttemptCheck { outcome, at: now });
            attempt.result_commit = head;
            // Some agents give their session id after the start.
            if session.is_some() {
                attempt.session = session;
            }
        };
        match checks {
            Checks::Passed { commit: reviewed } => {
                if let WorkerOutcome::ReadyForCheck { .. } = &outcome
                    && let Some(problem) = old_result(entry, result_at)
                {
                    return Err(DelegateError::NotReady {
                        bead: bead.to_owned(),
                        outcome: problem.to_string(),
                    });
                }
                let commit = checked_commit(bead, &outcome, &reviewed)?;
                let stored = commit.clone();
                self.change_entry(id, bead, now, move |entry| {
                    entry.state = BeadState::Verified;
                    check(entry, CheckOutcome::Passed, Some(stored.clone()));
                    entry.commit = Some(stored);
                    // Without a new note, the warning of the start stays.
                    entry.note = note.or(entry.note.take());
                })
                .await?;
                Ok(VerifyReport {
                    bead: bead.to_owned(),
                    state: BeadState::Verified,
                    outcome,
                    commit: Some(commit),
                    bead_status: detail.status,
                    assignee: detail.assignee,
                })
            }
            Checks::Failed => {
                let bead_status = match other_person(&run, &detail) {
                    Some(_) => detail.status,
                    None => self.reopen(&detail).await?,
                };
                self.change_entry(id, bead, now, move |entry| {
                    entry.state = BeadState::Failed;
                    check(entry, CheckOutcome::Failed, head);
                    entry.note = note;
                })
                .await?;
                Ok(VerifyReport {
                    bead: bead.to_owned(),
                    state: BeadState::Failed,
                    outcome,
                    commit: None,
                    bead_status,
                    assignee: detail.assignee,
                })
            }
        }
    }

    /// Sends the follow-up prompt `prompt` to the worker of the bead `bead`
    /// of the run `id` and counts one attempt. The worker must be idle. A
    /// prompt that does not get to the worker counts no attempt.
    ///
    /// A bead that had all attempts gets no prompt: it becomes escalated
    /// ([`RetryReport::Escalated`]). A plan run, a paused run and an ended
    /// run give an error. A bead that the claimant of the run does not have
    /// gives [`DelegateError::Refused`].
    pub async fn retry(
        &self,
        id: &str,
        bead: &str,
        prompt: &str,
        now: DateTime<Utc>,
    ) -> Result<RetryReport> {
        let (_steps, run) = self.begin(id, "send a retry", now).await?;
        check_can_start(&run)?;
        let states = [BeadState::Running, BeadState::Failed];
        let entry = entry_in(&run, bead, &states, "retry")?;
        let Some(attempt) = run.next_attempt(entry.attempts) else {
            let note = Some(ATTEMPTS_SPENT.to_owned());
            self.set_entry(id, bead, now, BeadState::Escalated, note)
                .await?;
            return Ok(RetryReport::Escalated {
                attempts: entry.attempts,
            });
        };
        let Some(session) = entry.session.clone() else {
            return Err(DelegateError::NoWorker {
                bead: bead.to_owned(),
            });
        };
        let facts = self.worker_facts(entry).await;
        let facts = facts.unwrap_or_else(SessionFacts::unknown);
        // A prompt has no condition in `bd`. Thus this is the last read
        // before the write and the prompt.
        let detail = self.beads.show(&BeadId::new(bead)).await?;
        if detail.assignee.as_deref() != Some(&run.claimant) {
            return Err(DelegateError::Refused {
                bead: bead.to_owned(),
                step: "retry",
                reason: match other_person(&run, &detail) {
                    Some(other) => format!("{other} has the bead"),
                    None => format!(
                        "it has no assignee in bd. Assign it to {} first",
                        run.claimant
                    ),
                },
            });
        }
        if facts.status != Some(AgentStatus::Idle) {
            let status = facts.status.map(|status| status.to_string());
            return Err(DelegateError::WorkerNotIdle {
                session,
                status: status.unwrap_or_else(|| "unknown".to_owned()),
            });
        }
        let intent = Attempt {
            session: facts
                .identity
                .or_else(|| Some(SessionIdentity::unknown(&session))),
            worktree: entry.worktree.clone(),
            branch: entry.branch.clone(),
            base_commit: facts.worktree.and_then(|counts| counts.head),
            // The prompt goes to the same session.
            route: entry.route().cloned(),
            ..Attempt::new(
                attempt,
                AttemptKind::Retry,
                AttemptPhase::Prompting,
                self.host.now(),
            )
        };
        self.change_entry(id, bead, now, move |entry| {
            entry.state = BeadState::Running;
            entry.attempts = attempt;
            entry.note = None;
            entry.history.push(intent);
        })
        .await?;
        if let Err(reason) = self.host.send(&session, prompt).await {
            // The attempt does not count, but the prompt can be in the
            // input of the agent. Thus the attempt stays in the history.
            let (at, before) = (self.host.now(), entry.clone());
            self.change_entry(id, bead, now, move |entry| {
                entry.state = before.state;
                entry.attempts = before.attempts;
                entry.note = before.note;
                enter(entry, AttemptPhase::Failed, at);
            })
            .await?;
            return Err(DelegateError::Send { session, reason });
        }
        let at = self.host.now();
        self.change_entry(id, bead, now, move |entry| {
            enter(entry, AttemptPhase::Prompted, at);
        })
        .await?;
        Ok(RetryReport::Sent { session, attempt })
    }

    /// Gives the bead `bead` of the run `id` to the operator, with the
    /// reason `note`. The run does not start or retry the bead again. The
    /// bead must be in the scope of the run. A verified bead and a bead that
    /// the operator took over give [`DelegateError::WrongState`].
    pub async fn escalate(
        &self,
        id: &str,
        bead: &str,
        note: String,
        now: DateTime<Utc>,
    ) -> Result<RunRecord> {
        let (_steps, run) = self.begin(id, "escalate a bead", now).await?;
        let (state, note) = (BeadState::Escalated, Some(note));
        self.mark(&run, bead, state, note, "escalate", now).await
    }

    /// The operator takes the bead `bead` of the run `id` over. The run
    /// does not touch the bead again. The worker session, the worktree and
    /// the claim stay as they are. The bead must be in the scope of the
    /// run. A second takeover changes nothing. Only the operator can do this.
    pub async fn takeover(&self, id: &str, bead: &str, now: DateTime<Utc>) -> Result<RunRecord> {
        let (_steps, run) = self.begin_operator(id, "take a bead over").await?;
        self.mark(&run, bead, BeadState::Manual, None, "takeover", now)
            .await
    }

    /// Releases the work of the bead `bead` of the run `id`: the beads that
    /// depend on it can start without this work. The record keeps the commit.
    ///
    /// - A bead that the operator took over: the present head of its branch. A
    ///   later commit holds again.
    /// - A verified bead: its verified commit.
    ///
    /// A bead in another state gives [`DelegateError::WrongState`]. A second
    /// release of the same commit changes nothing. Only the operator can do
    /// this.
    pub async fn release(&self, id: &str, bead: &str, now: DateTime<Utc>) -> Result<BranchRelease> {
        let (_steps, run) = self.begin_operator(id, "release a branch").await?;
        check_implement(&run)?;
        run.check_open()?;
        let entry = run.beads.get(bead).ok_or_else(|| DelegateError::NotInRun {
            bead: bead.to_owned(),
        })?;
        let commit = match (entry.state, &entry.commit) {
            (BeadState::Manual, _) => self.branch_to_release(bead, entry).await?,
            (BeadState::Verified, Some(commit)) => commit.clone(),
            (state, _) => {
                return Err(DelegateError::WrongState {
                    bead: bead.to_owned(),
                    state,
                    step: "release",
                });
            }
        };
        if let Some(released) = entry.released.as_ref().filter(|r| r.commit == commit) {
            return Ok(released.clone());
        }
        let release = BranchRelease { commit, at: now };
        let stored = release.clone();
        self.change_entry(id, bead, now, move |entry| entry.released = Some(stored))
            .await?;
        Ok(release)
    }

    /// The head of the branch of the manual bead `bead`.
    async fn branch_to_release(&self, bead: &str, entry: &BeadEntry) -> Result<String> {
        let branch = entry_branch(bead, entry);
        let query = GitQuery {
            branch: Some(branch.clone()),
            ..GitQuery::default()
        };
        let facts = self.host.git_facts(&[query]).await.into_iter().next();
        match facts.map(|facts| facts.branch) {
            Some(BranchFact::Head { commit, .. }) => Ok(commit),
            Some(BranchFact::Missing) => Err(DelegateError::NothingToRelease {
                bead: bead.to_owned(),
                branch,
            }),
            _ => Err(DelegateError::UnreadableBranch(branch)),
        }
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
        let coordinator = match &run.coordinator_identity() {
            Some(session) => self.session_facts(session).await.status,
            None => None,
        };
        let mut workers = Vec::new();
        for (id, entry) in &run.beads {
            let bead = beads.iter().find(|bead| bead.id.as_str() == id);
            let facts = self.worker_facts(entry).await;
            let status = facts.as_ref().and_then(|facts| facts.status);
            let outcome = match (bead, &facts) {
                (Some(bead), Some(facts)) => {
                    let outcome = classify(&WorkerFacts::of(Some(facts.clone()), bead.status));
                    // `verify` refuses these results. A deliver run has its
                    // own time of the fix.
                    match old_result(entry, facts.result_at) {
                        Some(problem) if outcome.is_ready() && run.mode == RunMode::Implement => {
                            Some(match problem {
                                Finding::StaleResult => WorkerOutcome::OldResult,
                                _ => WorkerOutcome::UndatedResult,
                            })
                        }
                        _ => Some(outcome),
                    }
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

    /// Reads `bd` and the sessions, and selects the beads to start. In a routed
    /// run, each start has its choice.
    async fn selection(
        &self,
        run: &RunRecord,
        wanted: &[String],
        tasks: &Tasks,
    ) -> Result<(Selection, BTreeMap<String, Route>)> {
        if run.routing.is_none() && !tasks.is_empty() {
            return Err(DelegateError::NotRouted { id: run.id.clone() });
        }
        let beads = self.beads.list_all().await?;
        let Some(policy) = &run.routing else {
            let selection = self.select_in(run, &beads, wanted).await?;
            return Ok((selection, BTreeMap::new()));
        };
        let facts = self.select_facts(run, &beads, wanted).await?;
        let input = facts.input(run, &beads, wanted);
        let (selection, needed) = classified(policy, tasks, &input);
        let is_examined = |bead: &String| {
            selection.starts.iter().any(|start| start.bead == *bead)
                || selection.held.iter().any(|held| held.bead == *bead)
        };
        if let Some(bead) = tasks.keys().find(|bead| !is_examined(bead)) {
            return Err(DelegateError::TaskWithoutBead { bead: bead.clone() });
        }
        if needed.is_empty() {
            return Ok((selection, BTreeMap::new()));
        }
        let facts = self.host.route_facts(run, &needed).await;
        let facts = facts.map_err(DelegateError::RouteFacts)?;
        let mut router = Router::new(policy, tasks, &facts, self.host.now());
        let selection = select_with(&input, &mut |bead| router.choose(bead));
        Ok((selection, router.routes))
    }

    async fn select_in(
        &self,
        run: &RunRecord,
        beads: &[Bead],
        wanted: &[String],
    ) -> Result<Selection> {
        let facts = self.select_facts(run, beads, wanted).await?;
        Ok(select(&facts.input(run, beads, wanted)))
    }

    /// Reads the facts of a selection from `bd`, the sessions and git.
    async fn select_facts(
        &self,
        run: &RunRecord,
        beads: &[Bead],
        wanted: &[String],
    ) -> Result<SelectFacts> {
        let ready: BTreeSet<String> = self
            .beads
            .ready()
            .await?
            .into_iter()
            .map(|bead| bead.id.0)
            .collect();
        let mut facts = SelectFacts {
            ready,
            live: self.host.live_sessions().await,
            checks: BTreeMap::new(),
            old_branches: BTreeMap::new(),
        };
        let examine = dependent_beads(&facts.input(run, beads, wanted));
        for bead in examine {
            let check = self.host.check_blockers(&bead).await;
            facts.checks.insert(bead.manual.bead, check);
        }
        let free = free_beads(&facts.input(run, beads, wanted));
        for (bead, after) in free {
            if let Some(reason) = self.host.check_old_branch(&bead, &after).await {
                facts.old_branches.insert(bead, reason);
            }
        }
        Ok(facts)
    }

    /// Gives a bead that the worker closed the status `in_progress` again,
    /// so `bd` does not show success. `bead` is the bead that the step read.
    /// When its status or its assignee changed after the read, `bd` changes
    /// nothing, and the result is [`DelegateError::Refused`]. Returns the
    /// status after the step.
    async fn reopen(&self, bead: &BeadDetail) -> Result<BeadStatus> {
        if bead.status != BeadStatus::Closed {
            return Ok(bead.status);
        }
        let assignee = bead.assignee.as_deref();
        let (id, from) = (&bead.id, bead.status);
        if self.beads.set_in_progress(id, from, assignee).await? {
            return Ok(BeadStatus::InProgress);
        }
        Err(DelegateError::Refused {
            bead: bead.id.0.clone(),
            step: "verify",
            reason: "it changed in bd during the check. Look at the bead, then record the check \
                     again"
                .to_owned(),
        })
    }

    /// The facts of the worker session of `entry`. `None`: the entry has no
    /// session.
    async fn worker_facts(&self, entry: &BeadEntry) -> Option<SessionFacts> {
        match entry.identity() {
            Some(session) => Some(self.session_facts(&session).await),
            None => None,
        }
    }

    /// The facts of the session `recorded` of the run record. The facts of
    /// another session with the same name are not facts of the run. A
    /// recorded identity that is unknown cannot tell the two apart.
    async fn session_facts(&self, recorded: &SessionIdentity) -> SessionFacts {
        let facts = self.host.facts(&recorded.name).await;
        let same = facts.identity.as_ref().is_some_and(|s| s.is_same(recorded));
        if recorded.is_known() && !same {
            return SessionFacts::unknown();
        }
        facts
    }

    /// The steps 1 to 5 of the module docs for one bead.
    async fn start_one(
        &self,
        run: &RunRecord,
        start: &Start,
        route: Option<Route>,
        now: DateTime<Utc>,
    ) -> Result<StartResult> {
        let bead_id = BeadId::new(&start.bead);
        // The choice is in the record before the claim, so a recovery has it.
        let intent = Attempt {
            route: route.clone(),
            ..Attempt::new(
                start.attempt,
                AttemptKind::Start,
                AttemptPhase::Claiming,
                self.host.now(),
            )
        };
        let warning = start.warning.clone();
        self.change_entry(&run.id, &start.bead, now, move |entry| {
            entry.state = BeadState::Running;
            entry.note = warning;
            entry.history.push(intent);
        })
        .await?;
        match self.beads.claim_unassigned(&bead_id, &run.claimant).await {
            Ok(true) => {
                self.enter_phase(run, start, AttemptPhase::Claimed, now)
                    .await?;
            }
            Ok(false) => {
                self.withdraw_claim(run, start, now).await?;
                let reason = "the bead was not free at the claim".to_owned();
                return Ok(StartResult::Skipped(reason));
            }
            Err(error) => {
                let mut reason = format!("cannot claim the bead: {error}");
                if self.is_possibly_claimed(&bead_id, &run.claimant).await {
                    reason.push_str(CLAIM_UNKNOWN);
                    let note = Some(reason.clone());
                    self.set_entry(&run.id, &start.bead, now, BeadState::Running, note)
                        .await?;
                } else {
                    self.withdraw_claim(run, start, now).await?;
                }
                return Ok(StartResult::Skipped(reason));
            }
        }
        let point = match self.host.start_point(&start.bead, &start.after).await {
            Ok(point) => point,
            Err(StartPointError::Hold(reason) | StartPointError::OldBranch(reason)) => {
                let note = self.with_release(run, &start.bead, reason).await;
                let (stored, at) = (Some(note.clone()), self.host.now());
                self.change_entry(&run.id, &start.bead, now, move |entry| {
                    entry.state = BeadState::Escalated;
                    entry.note = stored;
                    enter(entry, AttemptPhase::Failed, at);
                })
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
        let (attempt, at) = (start.attempt, self.host.now());
        // An adoption after a crash needs the start point.
        let base = match &point {
            StartPoint::Base => None,
            StartPoint::Branch { commit, .. } => Some(commit.clone()),
        };
        self.change_entry(&run.id, &start.bead, now, move |entry| {
            entry.attempts = attempt;
            entry.session = None;
            entry.commit = None;
            enter(entry, AttemptPhase::Launching, at);
            if let Some(attempt) = entry.history.last_mut() {
                attempt.base_commit = base;
            }
        })
        .await?;
        let request = WorkerRequest {
            run,
            bead: &detail,
            attempt,
            start_point: &point,
            route: route.as_ref(),
        };
        match self.host.launch(request).await {
            Ok(worker) => {
                self.record_worker(&run.id, &start.bead, &worker, now)
                    .await?;
                Ok(StartResult::Started(Box::new(Started {
                    bead: start.bead.clone(),
                    attempt,
                    worker,
                    route,
                    warning: start.warning.clone(),
                })))
            }
            Err(reason) => {
                let reason = format!("the worker did not start: {reason}");
                self.fail_start(run, start, reason, now).await
            }
        }
    }

    /// Records the worker of the last attempt of `bead`: the phase is
    /// `launched`.
    pub(super) async fn record_worker(
        &self,
        id: &str,
        bead: &str,
        worker: &Launched,
        now: DateTime<Utc>,
    ) -> Result<()> {
        let (stored, at) = (worker.clone(), self.host.now());
        self.change_entry(id, bead, now, move |entry| {
            entry.session = Some(stored.session.name.clone());
            entry.sessions.push(stored.session.name.clone());
            entry.worktree = stored.worktree.clone();
            entry.branch = stored.branch.clone();
            if let Some(attempt) = entry.history.last_mut() {
                attempt.enter(AttemptPhase::Launched, at);
                attempt.session = Some(stored.session);
                attempt.worktree = stored.worktree;
                attempt.branch = stored.branch;
                attempt.base_commit = stored.base_commit;
                // An adopted session keeps what it has.
                if let (Some(route), Some(choice)) = (&mut attempt.route, stored.choice)
                    && route.choice != choice
                {
                    route.choice = choice;
                    route.reason = "the operator adopted a session with another choice".to_owned();
                }
            }
        })
        .await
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
        let note = self.with_release(run, &start.bead, reason).await;
        let (attempt, stored, at) = (start.attempt, note.clone(), self.host.now());
        self.change_entry(&run.id, &start.bead, now, move |entry| {
            entry.state = BeadState::Failed;
            entry.attempts = attempt;
            entry.session = None;
            entry.note = Some(stored);
            enter(entry, AttemptPhase::Failed, at);
        })
        .await?;
        Ok(StartResult::Failed(note))
    }

    /// Writes the phase `phase` of the last attempt of the bead of `start`.
    async fn enter_phase(
        &self,
        run: &RunRecord,
        start: &Start,
        phase: AttemptPhase,
        now: DateTime<Utc>,
    ) -> Result<()> {
        let at = self.host.now();
        self.change_entry(&run.id, &start.bead, now, move |entry| {
            enter(entry, phase, at);
        })
        .await
    }

    /// Removes the intent of a claim that did not occur: the entry of the
    /// bead gets its value from `run`, the record before the dispatch.
    async fn withdraw_claim(
        &self,
        run: &RunRecord,
        start: &Start,
        now: DateTime<Utc>,
    ) -> Result<()> {
        let (bead, before) = (start.bead.clone(), run.beads.get(&start.bead).cloned());
        self.store
            .update_async(&run.id, now, move |record| {
                match before {
                    Some(entry) => record.beads.insert(bead, entry),
                    None => record.beads.remove(&bead),
                };
                Ok(())
            })
            .await
    }

    /// Returns false when `bd` shows that `claimant` does not have the bead
    /// after a claim that gave an error. `bd` can fail after its write.
    async fn is_possibly_claimed(&self, bead: &BeadId, claimant: &str) -> bool {
        match self.beads.show(bead).await {
            Ok(detail) => detail.assignee.as_deref() == Some(claimant),
            Err(_) => true,
        }
    }

    /// Releases the claim of the run on `bead`: the status `open` and no
    /// assignee. `bd` changes nothing when the claimant does not have the
    /// bead now. Returns `reason`, with the problem of the release when it
    /// failed.
    async fn with_release(&self, run: &RunRecord, bead: &str, reason: String) -> String {
        let released = self
            .beads
            .release_claim(&BeadId::new(bead), &run.claimant)
            .await;
        match released {
            Ok(true) => reason,
            Ok(false) => format!(
                "{reason}. The run released no claim, because the bead changed in bd after the \
                 claim"
            ),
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
    /// the takeover. The caller holds the step lock.
    async fn mark(
        &self,
        run: &RunRecord,
        bead: &str,
        state: BeadState,
        note: Option<String>,
        step: &'static str,
        now: DateTime<Utc>,
    ) -> Result<RunRecord> {
        if run.mode == RunMode::Deliver {
            run.check_open()?;
            // Each bead of a deliver run is verified at the start, so the
            // state does not prevent the step.
            let entry = self.entry_to_mark(run, bead, step, now).await?;
            self.change_entry(&run.id, bead, now, move |stored| {
                *stored = BeadEntry {
                    state,
                    note,
                    ..entry
                };
            })
            .await?;
            return self.store.load_async(&run.id).await;
        }
        check_implement(run)?;
        run.check_open()?;
        let beads = self.beads.list_all().await?;
        let in_scope = scope_beads(&run.scope, &beads)
            .iter()
            .any(|scoped| scoped.id.as_str() == bead);
        if !in_scope {
            return Err(DelegateError::OutOfScope {
                bead: bead.to_owned(),
            });
        }
        match run.beads.get(bead).map(|entry| entry.state) {
            Some(BeadState::Manual) if state == BeadState::Manual => return Ok(run.clone()),
            Some(found @ (BeadState::Verified | BeadState::Manual)) => {
                return Err(DelegateError::WrongState {
                    bead: bead.to_owned(),
                    state: found,
                    step,
                });
            }
            _ => {}
        }
        self.set_entry(&run.id, bead, now, state, note).await?;
        self.store.load_async(&run.id).await
    }
}

/// What [`SelectInput`] needs from `bd`, the sessions and git.
struct SelectFacts {
    ready: BTreeSet<String>,
    live: BTreeMap<String, String>,
    checks: BTreeMap<String, BlockerCheck>,
    old_branches: BTreeMap<String, String>,
}

impl SelectFacts {
    fn input<'a>(
        &'a self,
        run: &'a RunRecord,
        beads: &'a [Bead],
        wanted: &'a [String],
    ) -> SelectInput<'a> {
        SelectInput {
            run,
            beads,
            ready: &self.ready,
            live: &self.live,
            wanted,
            checks: &self.checks,
            old_branches: &self.old_branches,
        }
    }
}

/// The result of the start of one bead.
enum StartResult {
    Started(Box<Started>),
    Failed(String),
    Skipped(String),
}

/// Writes the phase `phase` of the last attempt of `entry`.
pub(super) fn enter(entry: &mut BeadEntry, phase: AttemptPhase, at: DateTime<Utc>) {
    if let Some(attempt) = entry.history.last_mut() {
        attempt.enter(phase, at);
    }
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
    command(store, id, Command::Pause, now).await
}

/// Continues the paused run `id`. An ended run gives
/// [`DelegateError::RunEnded`].
pub async fn resume(store: &RunStore, id: &str, now: DateTime<Utc>) -> Result<RunRecord> {
    command(store, id, Command::Resume, now).await
}

/// The step lock orders the command with the starts and the prompts.
async fn command(
    store: &RunStore,
    id: &str,
    command: Command,
    now: DateTime<Utc>,
) -> Result<RunRecord> {
    let _steps = store.lock_steps_async(id).await?;
    store
        .update_async(id, now, move |record| {
            let state = record.state.apply(command);
            record.state = state.map_err(|stop| record.stopped(stop))?;
            Ok(())
        })
        .await?;
    store.load_async(id).await
}

/// Ends the run `id` with a handoff to the operator. `note` gives a reason
/// when the run ends early, for example that the coordinator did not start.
/// The step stops no session, removes no worktree and releases no claim. A
/// run that is ended stays as it is. The coordinator of the run and the
/// operator can do this.
pub async fn handoff(
    store: &RunStore,
    caller: &StepCaller,
    id: &str,
    note: Option<String>,
    now: DateTime<Utc>,
) -> Result<RunRecord> {
    let steps = store.lock_steps_async(id).await?;
    load_for_coordinator(store, id, &steps, caller, "end the run", now).await?;
    store
        .update_async(id, now, move |record| {
            if let Ok(state) = record.state.apply(Command::HandOff) {
                record.state = state;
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
pub(super) fn check_implement(run: &RunRecord) -> Result<()> {
    match run.mode {
        RunMode::Implement => Ok(()),
        RunMode::Plan => Err(DelegateError::PlanRun { id: run.id.clone() }),
        RunMode::Deliver => Err(DelegateError::DeliverRun { id: run.id.clone() }),
    }
}

/// A dispatch and a retry need an implement run that is active.
pub(super) fn check_can_start(run: &RunRecord) -> Result<()> {
    check_implement(run)?;
    run.check_launch()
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

/// The assignee of `bead` when it is not the claimant of `run`.
fn other_person<'a>(run: &RunRecord, bead: &'a BeadDetail) -> Option<&'a str> {
    other_than(&[&run.claimant], bead)
}

/// The assignee of `bead` when it is not one of `claimants`.
pub(super) fn other_than<'a>(claimants: &[&str], bead: &'a BeadDetail) -> Option<&'a str> {
    let assignee = bead.assignee.as_deref().filter(|a| !a.trim().is_empty());
    assignee.filter(|assignee| !claimants.contains(assignee))
}

/// The problem of a result file from the time `result_at`: it must be newer
/// than the last work that the run gave to the worker. An entry of version 1
/// does not have the time of this work.
fn old_result(entry: &BeadEntry, result_at: Option<DateTime<Utc>>) -> Option<Finding> {
    let Some(result_at) = result_at else {
        return Some(Finding::Unknown(UnknownFact::Result));
    };
    given_at(entry)
        .is_some_and(|given_at| result_at < given_at)
        .then_some(Finding::StaleResult)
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

    use beadmux_beads::fake::{FakeBeadsClient, FakeOp, bead, dependency};
    use beadmux_beads::{BeadEdit, BeadsError, DepKind};
    use chrono::{TimeDelta, TimeZone};
    use tokio::sync::Notify;

    use super::*;
    use crate::delegate::RunState;
    use crate::delegate::fixture::{BEAD, Bd, Machine, Point, Stop, World as Recovered};
    use crate::delegate::outcome::ResultState;
    use crate::delegate::reconcile::Action;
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
        /// Another person takes each bead whose launch fails.
        take_failed: bool,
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
        /// The identities of the sessions that exist.
        identities: BTreeMap<String, SessionIdentity>,
        /// The seconds of the clock. Each read of the clock adds one.
        clock: i64,
        /// The next prompt does not get to the worker.
        fail_send: bool,
        /// The process stops after the next launch or the next prompt.
        stop: bool,
    }

    struct FakeHost {
        beads: Arc<FakeBeadsClient>,
        state: Mutex<HostState>,
        stopped: Notify,
    }

    impl FakeHost {
        /// With [`HostState::stop`]: the action is done, and the caller
        /// never gets the result.
        async fn stop_here(&self) {
            if self.change(|state| state.stop) {
                self.stopped.notify_one();
                std::future::pending::<()>().await;
            }
        }

        /// A new session with the name `name`.
        fn new_session(&self, name: &str) -> SessionIdentity {
            let identity = SessionIdentity {
                name: name.to_owned(),
                started_at: Some(self.now()),
                resume_id: None,
            };
            self.change(|state| {
                state.identities.insert(name.to_owned(), identity.clone());
            });
            identity
        }

        fn change<T>(&self, change: impl FnOnce(&mut HostState) -> T) -> T {
            change(&mut self.state.lock().unwrap())
        }

        fn launched(&self) -> Vec<String> {
            self.change(|state| state.launches.iter().map(|l| l.0.clone()).collect())
        }

        /// The worker of `bead` ends its turn: the status and the facts of
        /// a complete result, or of a result with a problem.
        fn finish(&self, bead: &str, facts: SessionFacts) {
            let facts = SessionFacts {
                result_at: Some(self.now()),
                ..facts
            };
            self.change(|state| state.facts.insert(session_of(bead), facts));
        }
    }

    fn session_of(bead: &str) -> String {
        format!("bdm-{bead}")
    }

    fn done(commit: &str) -> SessionFacts {
        SessionFacts {
            identity: None,
            status: Some(AgentStatus::Idle),
            result: ResultState::Present,
            result_at: None,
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
        fn now(&self) -> DateTime<Utc> {
            let seconds = self.change(|state| {
                state.clock += 1;
                state.clock
            });
            at(30) + TimeDelta::seconds(seconds)
        }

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

        async fn route_facts(
            &self,
            _: &RunRecord,
            _: &[Task],
        ) -> std::result::Result<RouteFacts, String> {
            panic!("the workers have a fixed choice");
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

        async fn check_blockers(&self, bead: &DependentBead) -> BlockerCheck {
            BlockerCheck::Start {
                after: bead.manual.after.clone(),
                warning: None,
            }
        }

        async fn check_old_branch(&self, _: &str, _: &[Prerequisite]) -> Option<String> {
            None
        }

        async fn launch(
            &self,
            request: WorkerRequest<'_>,
        ) -> std::result::Result<Launched, String> {
            let bead = request.bead.id.as_str().to_owned();
            // The claim comes before the launch.
            assert_eq!(request.bead.status, BeadStatus::InProgress);
            assert_eq!(request.bead.assignee.as_deref(), Some(CLAIMANT));
            if self.change(|state| state.take_failed && state.fail_launch.contains(&bead)) {
                let edit = BeadEdit {
                    assignee: Some("alice".to_owned()),
                    ..BeadEdit::default()
                };
                self.beads.edit(&BeadId::new(&bead), &edit).await.unwrap();
            }
            let point = request.start_point.clone();
            let identity = self.new_session(&session_of(&bead));
            let launched = self.change(|state| {
                state.launches.push((bead.clone(), request.attempt, point));
                if state.fail_launch.contains(&bead) {
                    return Err("the agent exited at once".to_owned());
                }
                let session = session_of(&bead);
                let facts = SessionFacts {
                    identity: None,
                    status: Some(AgentStatus::Running),
                    result: ResultState::Missing,
                    result_at: None,
                    worktree: None,
                };
                state.facts.insert(session, facts);
                Ok(Launched {
                    session: identity,
                    worktree: Some(PathBuf::from(format!("/repo/.bdm/worktrees/bdm-{bead}"))),
                    branch: Some(format!("bead/{bead}")),
                    base_commit: Some("000ba5e".to_owned()),
                    choice: None,
                })
            });
            self.stop_here().await;
            launched
        }

        async fn restart(
            &self,
            request: RestartRequest<'_>,
        ) -> std::result::Result<Launched, RestartError> {
            panic!("a restart for {}", request.bead.id)
        }

        async fn check_adoption(
            &self,
            request: AdoptRequest<'_>,
        ) -> std::result::Result<Launched, String> {
            panic!("an adoption for {}", request.bead)
        }

        async fn start_coordinator(
            &self,
            run: &RunRecord,
        ) -> std::result::Result<SessionIdentity, String> {
            panic!("a coordinator for {}", run.id)
        }

        async fn exited_at_once(&self, session: &str) -> Option<String> {
            panic!("a check of {session}")
        }

        async fn facts(&self, session: &str) -> SessionFacts {
            self.change(|state| {
                let facts = state.facts.get(session).cloned();
                SessionFacts {
                    identity: state.identities.get(session).cloned(),
                    ..facts.unwrap_or_else(SessionFacts::unknown)
                }
            })
        }

        async fn sessions(&self) -> Option<Vec<SeenSession>> {
            None
        }

        async fn git_facts(&self, queries: &[GitQuery]) -> Vec<GitFacts> {
            vec![GitFacts::unreadable(); queries.len()]
        }

        async fn send(&self, session: &str, text: &str) -> std::result::Result<(), String> {
            if self.change(|state| std::mem::take(&mut state.fail_send)) {
                return Err("tmux failed".to_owned());
            }
            self.change(|state| state.sent.push((session.to_owned(), text.to_owned())));
            self.stop_here().await;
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
                routing: None,
            };
            let run = store.create(new, at(0)).unwrap().id;
            let beads = Arc::new(FakeBeadsClient::with_beads(fixture()));
            let host = FakeHost {
                beads: Arc::clone(&beads),
                state: Mutex::new(HostState::default()),
                stopped: Notify::new(),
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
                caller: &StepCaller::Operator,
            }
        }

        async fn dispatch(&self) -> DispatchReport {
            let steps = self.steps();
            let done = steps.dispatch(&self.run, &[], &Tasks::new(), at(1)).await;
            done.unwrap()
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
        assert_eq!(report.started[0].worker.session.name, "bdm-x.1");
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

    /// The snapshot is from the `bdm` before the profiles for each bead: the
    /// record bytes after two starts, a failed launch, a retry and a check.
    #[tokio::test]
    async fn a_run_with_a_fixed_worker_keeps_its_record_bytes() {
        let world = World::new(2, 2);
        world.host.change(|state| {
            state.fail_launch.insert("x.2".to_owned());
        });
        world.dispatch().await;
        world.host.finish("x.1", done("c1"));
        let steps = world.steps();
        let retried = steps.retry(&world.run, "x.1", "Again.", at(2)).await;
        retried.unwrap();
        let text = std::fs::read_to_string(world.store.record_file(&world.run).unwrap()).unwrap();
        insta::assert_snapshot!(
            "fixed_worker_steps",
            text.replace(&world.run, "run-0123abcd")
        );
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
    async fn a_failed_launch_does_not_release_the_claim_of_another_person() {
        let world = World::new(1, 2);
        world.host.change(|state| {
            state.take_failed = true;
            state.fail_launch.insert("x.1".to_owned());
        });
        let report = world.dispatch().await;
        let reason = &report.failed[0].reason;
        assert!(reason.contains("The run released no claim"), "{reason}");
        let detail = world.bead("x.1").await;
        assert_eq!(detail.status, BeadStatus::InProgress);
        assert_eq!(detail.assignee.as_deref(), Some("alice"));
    }

    #[tokio::test]
    async fn the_intent_of_a_launch_has_the_commit_of_the_start_point() {
        let world = World::new(1, 2);
        world.dispatch().await;
        world.worker_completes("x.1", "0123abc").await;
        world.verify("x.1", passed("0123abc")).await.unwrap();
        world.host.change(|state| state.stop = true);
        let (steps, wanted) = (world.steps(), ["x.5".to_owned()]);
        crash(
            steps.dispatch(&world.run, &wanted, &Tasks::new(), at(3)),
            &world.host.stopped,
        )
        .await;
        let entry = world.entry("x.5");
        let attempt = entry.open_attempt().unwrap();
        assert_eq!(attempt.phase, AttemptPhase::Launching);
        assert_eq!(attempt.base_commit.as_deref(), Some("0123abc"));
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
            identity: None,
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
            identity: None,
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
    async fn two_dispatches_at_the_same_time_start_each_bead_one_time() {
        let world = World::new(2, 2);
        let (steps, tasks) = (world.steps(), Tasks::new());
        let (one, two) = tokio::join!(
            steps.dispatch(&world.run, &[], &tasks, at(1)),
            steps.dispatch(&world.run, &[], &tasks, at(1))
        );
        let count = one.unwrap().started.len() + two.unwrap().started.len();
        let mut launched = world.host.launched();
        assert_eq!(launched.len(), count);
        assert!(count > 0);
        launched.sort();
        launched.dedup();
        assert_eq!(launched.len(), count);
        assert!(launched.iter().all(|bead| world.entry(bead).attempts == 1));
    }

    #[tokio::test]
    async fn a_run_of_version_1_has_the_controls_and_a_newer_one_does_not_change() {
        let world = World::new(1, 2);
        world.dispatch().await;
        let file = world.store.record_file(&world.run).unwrap();
        let set_version = |version: u32| {
            let text = std::fs::read_to_string(&file).unwrap();
            let mut value: serde_json::Value = serde_json::from_str(&text).unwrap();
            value["version"] = version.into();
            if version == 1 {
                let bead = value["beads"]["x.1"].as_object_mut().unwrap();
                bead.remove("history");
            }
            std::fs::write(&file, value.to_string()).unwrap();
            std::fs::read(&file).unwrap()
        };
        set_version(1);
        let (store, id) = (&world.store, world.run.as_str());
        let paused = pause(store, id, at(2)).await.unwrap();
        assert_eq!((paused.state, paused.version), (RunState::Paused, 2));
        let resumed = resume(store, id, at(3)).await.unwrap();
        assert_eq!(resumed.state, RunState::Active);
        assert_eq!(resumed.beads["x.1"].attempts, 1);

        let before = set_version(99);
        let steps = world.steps();
        for refused in [
            pause(store, id, at(4)).await.map(drop),
            resume(store, id, at(4)).await.map(drop),
            handoff(store, &StepCaller::Operator, id, None, at(4))
                .await
                .map(drop),
            steps
                .dispatch(id, &[], &Tasks::new(), at(4))
                .await
                .map(drop),
            steps.retry(id, "x.1", "More.", at(4)).await.map(drop),
        ] {
            assert!(matches!(
                refused,
                Err(DelegateError::UnsupportedVersion { found: 99, .. })
            ));
        }
        assert_eq!(std::fs::read(&file).unwrap(), before);
        assert_eq!(world.host.launched(), ["x.1"]);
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
            steps.dispatch(&world.run, &[], &Tasks::new(), at(3)).await,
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
        let ended = handoff(&world.store, &StepCaller::Operator, &world.run, None, at(5))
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
            steps
                .dispatch(&world.run, &[], &Tasks::new(), at(6))
                .await
                .map(|_| ()),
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
        let again = handoff(&world.store, &StepCaller::Operator, &world.run, note, at(7))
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
        is_plan(
            steps
                .dispatch(&world.run, &[], &Tasks::new(), at(1))
                .await
                .map(|_| ()),
        );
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
        let ended = handoff(&world.store, &StepCaller::Operator, &world.run, None, at(3))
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
            steps
                .dispatch(run, &[], &Tasks::new(), now)
                .await
                .map(|_| ()),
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
        let ended = handoff(&world.store, &StepCaller::Operator, run, None, at(4))
            .await
            .unwrap();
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
            identity: None,
            status: Some(AgentStatus::Idle),
            result: ResultState::Missing,
            result_at: None,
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
            .dispatch(&world.run, &wanted, &Tasks::new(), at(1))
            .await
            .unwrap();
        assert_eq!(started(&report), ["x.2"]);
        assert!(matches!(held(&report, "x.6"), HoldReason::Owned { .. }));
        assert_eq!(held(&report, "y.9"), &HoldReason::UnknownBead);
        assert_eq!(world.host.launched(), ["x.2"]);
    }

    /// The phase, the kind and the number of each attempt.
    fn phases(entry: &BeadEntry) -> Vec<(u8, AttemptKind, AttemptPhase)> {
        let attempts = entry.history.iter();
        attempts.map(|a| (a.number, a.kind, a.phase)).collect()
    }

    /// Runs `step` until `stopped`, and then drops it as a crash does.
    async fn crash<T: std::fmt::Debug>(step: impl Future<Output = T>, stopped: &Notify) {
        tokio::select! {
            result = step => panic!("the step came to its end: {result:?}"),
            () = stopped.notified() => {}
        }
    }

    #[tokio::test]
    async fn a_stop_after_the_claim_leaves_the_intent_of_the_claim() {
        let world = World::new(1, 2);
        let machine = Machine::new();
        let beads = Bd::new(Arc::clone(&world.beads), Arc::clone(&machine));
        let steps = Steps {
            beads: &beads,
            ..world.steps()
        };
        machine
            .crash(
                Stop::After(Point::Claim),
                steps.dispatch(&world.run, &[], &Tasks::new(), at(1)),
            )
            .await;

        assert_eq!(world.bead("x.1").await.assignee.as_deref(), Some(CLAIMANT));
        assert!(world.host.launched().is_empty());
        let entry = world.entry("x.1");
        let claiming = (1, AttemptKind::Start, AttemptPhase::Claiming);
        assert_eq!(phases(&entry), [claiming]);
        assert_eq!((entry.state, entry.attempts), (BeadState::Running, 0));
        assert!(entry.open_attempt().is_some_and(|a| a.phase.is_intent()));
        // The intent is not success, and no dispatch starts the bead again.
        assert!(matches!(
            world.verify("x.1", passed("0123abc")).await,
            Err(DelegateError::NotReady { .. })
        ));
        assert!(world.dispatch().await.started.is_empty());
    }

    #[tokio::test]
    async fn a_stop_after_the_launch_leaves_the_intent_of_the_launch() {
        let world = World::new(1, 2);
        world.host.change(|state| state.stop = true);
        let steps = world.steps();
        crash(
            steps.dispatch(&world.run, &[], &Tasks::new(), at(1)),
            &world.host.stopped,
        )
        .await;

        assert_eq!(world.host.launched(), ["x.1"]);
        let entry = world.entry("x.1");
        let launching = (1, AttemptKind::Start, AttemptPhase::Launching);
        assert_eq!(phases(&entry), [launching]);
        assert_eq!((entry.state, entry.attempts), (BeadState::Running, 1));
        assert_eq!((&entry.session, entry.identity()), (&None, None));
        let attempt = entry.open_attempt().unwrap();
        assert!(attempt.phase.is_intent());
        assert_eq!(attempt.session, None);
        // The worker started after the intent.
        let worker = world.host.facts("bdm-x.1").await.identity.unwrap();
        assert!(worker.started_at.unwrap() > attempt.phase_at);
        // Also with a complete result, the intent is not success.
        world.worker_completes("x.1", "0123abc").await;
        assert!(matches!(
            world.verify("x.1", passed("0123abc")).await,
            Err(DelegateError::NotReady { .. })
        ));
    }

    #[tokio::test]
    async fn a_stop_after_the_prompt_leaves_the_intent_and_the_counted_attempt() {
        let world = World::new(1, 2);
        world.dispatch().await;
        world.worker_completes("x.1", "0123abc").await;
        world.verify("x.1", Checks::Failed).await.unwrap();
        world.host.change(|state| state.stop = true);
        let steps = world.steps();
        crash(
            steps.retry(&world.run, "x.1", "Fix it.", at(3)),
            &world.host.stopped,
        )
        .await;

        assert_eq!(world.host.change(|state| state.sent.len()), 1);
        let entry = world.entry("x.1");
        let started = (1, AttemptKind::Start, AttemptPhase::Launched);
        let prompting = (2, AttemptKind::Retry, AttemptPhase::Prompting);
        assert_eq!(phases(&entry), [started, prompting]);
        assert_eq!((entry.state, entry.attempts), (BeadState::Running, 2));
        assert!(entry.open_attempt().is_some_and(|a| a.phase.is_intent()));
        // The attempt counts, so the limit holds after the crash.
        world.host.change(|state| state.stop = false);
        let retry = steps.retry(&world.run, "x.1", "More.", at(4)).await;
        assert_eq!(retry.unwrap(), RetryReport::Escalated { attempts: 2 });
    }

    #[tokio::test]
    async fn two_attempts_keep_their_session_their_commits_and_their_check() {
        let world = World::new(1, 2);
        world.dispatch().await;
        world.worker_completes("x.1", "0123abc").await;
        world.verify("x.1", Checks::Failed).await.unwrap();
        // bdm finds the session id of the agent after the start.
        world.host.change(|state| {
            let session = state.identities.get_mut("bdm-x.1").unwrap();
            session.resume_id = Some("ses_1".to_owned());
        });
        let steps = world.steps();
        steps
            .retry(&world.run, "x.1", "Fix it.", at(3))
            .await
            .unwrap();
        world.worker_completes("x.1", "0456def").await;
        world.verify("x.1", passed("0456def")).await.unwrap();

        let entry = world.entry("x.1");
        let [first, second] = entry.history.as_slice() else {
            panic!("{entry:?}");
        };
        assert_eq!((first.number, first.kind), (1, AttemptKind::Start));
        assert_eq!(first.phase, AttemptPhase::Launched);
        assert_eq!(first.base_commit.as_deref(), Some("000ba5e"));
        assert_eq!(first.result_commit.as_deref(), Some("0123abc"));
        let check = |outcome| Some(AttemptCheck { outcome, at: at(2) });
        assert_eq!(first.check, check(CheckOutcome::Failed));
        assert_eq!((second.number, second.kind), (2, AttemptKind::Retry));
        assert_eq!(second.phase, AttemptPhase::Prompted);
        assert_eq!(second.base_commit.as_deref(), Some("0123abc"));
        assert_eq!(second.result_commit.as_deref(), Some("0456def"));
        assert_eq!(second.check, check(CheckOutcome::Passed));
        for attempt in [first, second] {
            assert_eq!(attempt.branch.as_deref(), Some("bead/x.1"));
            assert_eq!(attempt.worktree, entry.worktree);
        }
        let (one, two) = (
            first.session.as_ref().unwrap(),
            second.session.as_ref().unwrap(),
        );
        assert!(one.is_same(two));
        assert_eq!(one.resume_id, None);
        assert_eq!(two.resume_id.as_deref(), Some("ses_1"));
        assert_eq!(entry.open_attempt(), None);
    }

    #[tokio::test]
    async fn a_later_session_with_the_name_of_a_worker_is_not_the_worker() {
        let world = World::new(1, 3);
        world.dispatch().await;
        world.worker_completes("x.1", "0123abc").await;
        let before = world.record();
        let old = before.beads["x.1"].identity().unwrap();
        // The operator removed the worker, and a new session has its name.
        let new = world.host.new_session("bdm-x.1");
        assert_eq!(old.name, new.name);
        assert!(!old.is_same(&new));
        match world.verify("x.1", passed("0123abc")).await {
            Err(DelegateError::NotReady { outcome, .. }) => {
                assert_eq!(outcome, "the bead has no worker session");
            }
            other => panic!("{other:?}"),
        }
        let steps = world.steps();
        assert!(matches!(
            steps.retry(&world.run, "x.1", "More.", at(3)).await,
            Err(DelegateError::WorkerNotIdle { .. })
        ));
        assert!(world.host.change(|state| state.sent.is_empty()));
        let status = steps.status(&world.run).await.unwrap();
        assert_eq!(status.workers[0].status, None);
        assert_eq!(world.record(), before);
    }

    #[tokio::test]
    async fn a_retry_of_an_old_entry_records_the_session_that_gets_the_prompt() {
        let world = World::new(1, 3);
        world.dispatch().await;
        world.host.finish("x.1", done("0123abc"));
        // A record of version 1 has no attempts.
        world
            .store
            .update(&world.run, at(2), |record| {
                record.beads.get_mut("x.1").unwrap().history.clear();
                Ok(())
            })
            .unwrap();
        assert!(!world.entry("x.1").identity().unwrap().is_known());
        let steps = world.steps();
        steps
            .retry(&world.run, "x.1", "More.", at(3))
            .await
            .unwrap();
        let entry = world.entry("x.1");
        let prompted = (2, AttemptKind::Retry, AttemptPhase::Prompted);
        assert_eq!(phases(&entry), [prompted]);
        assert_eq!(entry.identity(), world.host.facts("bdm-x.1").await.identity);
    }

    #[tokio::test]
    async fn a_prompt_that_fails_counts_no_attempt_and_stays_in_the_history() {
        let world = World::new(1, 2);
        world.dispatch().await;
        world.worker_completes("x.1", "0123abc").await;
        let note = Some("A test fails.".to_owned());
        let steps = world.steps();
        steps
            .verify(&world.run, "x.1", Checks::Failed, note.clone(), at(2))
            .await
            .unwrap();
        world.host.change(|state| state.fail_send = true);
        assert!(matches!(
            steps.retry(&world.run, "x.1", "Fix it.", at(3)).await,
            Err(DelegateError::Send { .. })
        ));
        let entry = world.entry("x.1");
        assert_eq!((entry.state, entry.attempts), (BeadState::Failed, 1));
        assert_eq!(entry.note, note);
        let started = (1, AttemptKind::Start, AttemptPhase::Launched);
        let failed = (2, AttemptKind::Retry, AttemptPhase::Failed);
        assert_eq!(phases(&entry), [started, failed]);
        assert_eq!(entry.open_attempt(), None);

        let sent = steps.retry(&world.run, "x.1", "Fix it.", at(4)).await;
        assert!(matches!(
            sent.unwrap(),
            RetryReport::Sent { attempt: 2, .. }
        ));
        let prompted = (2, AttemptKind::Retry, AttemptPhase::Prompted);
        assert_eq!(phases(&world.entry("x.1")), [started, failed, prompted]);
    }

    #[tokio::test]
    async fn a_claim_with_an_error_keeps_its_intent_only_when_it_is_possibly_done() {
        let error = || BeadsError::Timeout {
            command: "bd update".to_owned(),
            timeout: std::time::Duration::from_secs(30),
        };
        // bd shows that the bead is free: the run did nothing.
        let world = World::new(1, 2);
        world.beads.fail_next(FakeOp::ClaimUnassigned, error());
        let report = world.dispatch().await;
        assert!(report.skipped[0].reason.starts_with("cannot claim"));
        assert!(world.record().beads.is_empty());

        // bd does not answer: the claim is possibly done.
        world.beads.fail_next(FakeOp::ClaimUnassigned, error());
        world.beads.fail_next(FakeOp::Show, error());
        let report = world.dispatch().await;
        assert!(report.skipped[0].reason.ends_with(CLAIM_UNKNOWN));
        let entry = world.entry("x.1");
        let claiming = (1, AttemptKind::Start, AttemptPhase::Claiming);
        assert_eq!(phases(&entry), [claiming]);
        assert_eq!(entry.note.as_ref(), Some(&report.skipped[0].reason));
        assert!(world.host.launched().is_empty());
    }

    #[tokio::test]
    async fn a_failed_check_changes_nothing_when_another_person_takes_the_bead() {
        let world = Recovered::new();
        let id = BeadId::new(BEAD);
        world.beads.close(&id, "done").await.unwrap();
        let before = world.record();
        let steps = world.operator();
        let step = steps.verify(&world.id, BEAD, Checks::Failed, None, Utc::now());
        let taken = world.assign("alice");
        let stop = Stop::Before(Point::SetStatus);
        let refused = world.host.machine.during(stop, step, taken).await;
        assert!(
            matches!(refused, Err(DelegateError::Refused { .. })),
            "{refused:?}"
        );
        let bead = world.bead().await;
        assert_eq!(bead.status, BeadStatus::Closed);
        assert_eq!(bead.assignee.as_deref(), Some("alice"));
        assert_eq!(world.record(), before);
    }

    #[tokio::test]
    async fn a_retry_sends_nothing_when_another_person_takes_the_bead() {
        let world = Recovered::new();
        world.idle();
        let before = world.record();
        let steps = world.operator();
        let step = steps.retry(&world.id, BEAD, "More.", Utc::now());
        let taken = world.assign("alice");
        let stop = Stop::After(Point::Facts);
        let refused = world.host.machine.during(stop, step, taken).await;
        assert!(
            matches!(&refused, Err(DelegateError::Refused { reason, .. })
                if reason == "alice has the bead"),
            "{refused:?}"
        );
        assert!(world.host.prompts().is_empty());
        assert_eq!(world.record(), before);
    }

    #[tokio::test]
    async fn a_retry_refuses_a_bead_without_an_assignee() {
        let world = Recovered::new();
        world.idle();
        world.assign("").await;
        let before = world.record();
        let steps = world.operator();
        let refused = steps.retry(&world.id, BEAD, "More.", Utc::now()).await;
        assert!(
            matches!(&refused, Err(DelegateError::Refused { reason, .. })
                if reason.contains("no assignee")),
            "{refused:?}"
        );
        assert!(world.host.prompts().is_empty());
        assert_eq!(world.record(), before);
        // The summary does not offer what the steps refuse.
        let found = steps.reconcile(&world.id).await.unwrap();
        let actions = &found.beads[0].actions;
        assert!(!actions.contains(&Action::Prompt), "{actions:?}");
        assert!(actions.contains(&Action::Inspect), "{actions:?}");
    }

    #[tokio::test]
    async fn the_status_does_not_show_an_old_result_as_ready() {
        let world = World::new(2, 2);
        world.dispatch().await;
        world.worker_completes("x.1", "0123abc").await;
        let written = |result_at| {
            world.host.change(|state| {
                let facts = state.facts.get_mut(&session_of("x.1")).unwrap();
                facts.result_at = result_at;
            });
        };
        let started_at = world.entry("x.1").identity().unwrap().started_at.unwrap();
        for (result_at, name) in [
            (Some(started_at - TimeDelta::minutes(1)), "old_result"),
            (None, "undated_result"),
            (Some(started_at + TimeDelta::minutes(1)), "ready_for_check"),
        ] {
            written(result_at);
            let status = world.steps().status(&world.run).await.unwrap();
            let outcome = status.workers[0].outcome.as_ref().unwrap();
            assert_eq!(outcome.name(), name);
            let verified = world.verify("x.1", passed("0123abc")).await;
            assert_eq!(verified.is_ok(), outcome.is_ready());
        }
    }
}

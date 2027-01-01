//! The reconcile step of a delegated run: it compares the run record with
//! `bd`, the agent sessions, the worktrees and git.
//!
//! After a crash or a reboot, the record can show work that stopped. The
//! step gives one [`Finding`] for each bead of the record, one
//! [`CoordinatorFinding`], and the [`RunSummary`]. It names the actions
//! that are possible ([`Action`]), and it does none of them. It writes
//! nothing: not the record, `bd`, tmux or git.
//!
//! The rules:
//!
//! - A fact that `bdm` cannot read gives an unknown finding, never success.
//! - Only a session with the recorded identity is a worker of the run. The
//!   status, the result and the worktree of another session with the same
//!   name are not facts of the run. An identity that is unknown is not
//!   trusted.
//! - A result counts only when it is newer than the last work that the run
//!   gave to the worker.
//!
//! [`classify_bead`], [`classify_coordinator`] and [`summarize`] do no I/O.
//! [`Steps::reconcile`] reads the facts.

use std::collections::HashMap;
use std::fmt;

use beadmux_beads::{Bead, BeadStatus};
use chrono::{DateTime, Duration, Utc};

use super::dispatch::{Steps, WorkerHost};
use super::git_facts::{BranchFact, GitFacts, GitQuery, Relation, TreeFact};
use super::outcome::{SessionFacts, WorkerFacts, WorkerOutcome, classify};
use super::run::{
    Attempt, AttemptKind, AttemptPhase, BeadEntry, BeadState, CheckOutcome, RunMode, RunRecord,
    RunState, SessionIdentity, StepLock,
};
use super::text::counted;
use super::{DelegateError, Result};
use crate::decisions::{DeliveryState, Record, State};
use crate::engine::{Found, Observed, Recovery};
use crate::session::model::{AgentStatus, Worktree};

/// `bd` stores its times in full seconds, and it can round them up.
pub(super) const BD_CLOCK: Duration = Duration::seconds(1);

/// One agent session of the workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeenSession {
    /// The identity of the session.
    pub identity: SessionIdentity,
    /// The bead of the session. Empty for a project session.
    pub bead: String,
    /// The name of the owner of a helper session.
    pub owner: Option<String>,
    /// The status of the session.
    pub status: AgentStatus,
    /// The tmux session exists. After a reboot, only the session record
    /// exists.
    pub in_tmux: bool,
    /// The time when `bdm` saw that the agent exited.
    pub ended_at: Option<DateTime<Utc>>,
    /// The worktree of the session.
    pub worktree: Option<Worktree>,
    /// A review session (8.17). It does no work on its bead.
    pub is_review: bool,
}

impl SeenSession {
    /// Returns true when the agent process can still run.
    pub fn is_live(&self) -> bool {
        self.in_tmux && self.status.is_live()
    }
}

/// What `bd` tells about a bead of the run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BeadFact<'a> {
    /// `bdm` cannot read `bd`.
    Unreadable,
    /// `bd` does not have the bead.
    Missing,
    /// The bead.
    Known(&'a Bead),
}

/// The inputs of [`classify_bead`].
#[derive(Debug, Clone, Copy)]
pub struct BeadInput<'a> {
    /// The run.
    pub run: &'a RunRecord,
    /// The id of the bead.
    pub id: &'a str,
    /// The entry of the bead in the run record.
    pub entry: &'a BeadEntry,
    /// The bead in `bd`.
    pub bead: BeadFact<'a>,
    /// All sessions of the workspace. `None`: `bdm` cannot read them.
    pub sessions: Option<&'a [SeenSession]>,
    /// The facts of the worker session. `None`: the session with the
    /// recorded identity does not exist, or `bdm` did not read the facts.
    pub facts: Option<&'a SessionFacts>,
    /// The git facts of the bead. `None`: `bdm` did not read them.
    pub git: Option<&'a GitFacts>,
    /// Another process does a step of the run now.
    pub step_active: bool,
}

/// A fact that `bdm` cannot read or does not know.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UnknownFact {
    /// The bead in `bd`.
    Bead,
    /// The agent sessions.
    Sessions,
    /// The status of the worker session.
    SessionStatus,
    /// The result file of the worker.
    Result,
    /// The git state of the worktree.
    Worktree,
    /// The session branch.
    Branch,
    /// The commit where the work started, or its place in the branch.
    BaseCommit,
    /// The commit of the check, or its place in the branch.
    ResultCommit,
}

impl UnknownFact {
    fn text(self) -> &'static str {
        match self {
            Self::Bead => "the bead in bd",
            Self::Sessions => "the agent sessions",
            Self::SessionStatus => "the status of the worker",
            Self::Result => "the result file of the worker",
            Self::Worktree => "the git state of the worktree",
            Self::Branch => "the session branch",
            Self::BaseCommit => "the commit where the work started",
            Self::ResultCommit => "the commit of the check",
        }
    }
}

/// The worker of an interrupted attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InterruptedWorker {
    /// No session can be the worker.
    None,
    /// This session is the worker.
    Certain(SessionIdentity),
    /// The sessions with these names can be the worker, but `bdm` cannot
    /// prove it.
    Uncertain(Vec<String>),
}

impl InterruptedWorker {
    /// What can follow, with the rule of the engine. A launch has no effect
    /// outside its session.
    pub fn recovery(&self) -> Recovery {
        let session = match self {
            Self::None => Found::No,
            Self::Certain(session) => Found::Yes(session.name.clone()),
            Self::Uncertain(names) => Found::Unknown(names.join(", ")),
        };
        let observed = Observed {
            session,
            effect: Found::No,
            result: None,
        };
        observed.recovery()
    }
}

/// How a session branch does not agree with the run record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BranchChange {
    /// The branch does not exist.
    Missing,
    /// The worktree has another branch or no branch checked out.
    NotCheckedOut,
    /// The branch does not have the commit where the work started.
    BaseLost,
    /// The branch does not have the commit of the last check.
    ResultLost {
        /// The head commit now.
        head: String,
    },
}

/// What changed on a bead after its verify.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerifiedChange {
    /// The bead is not closed.
    NotClosed {
        /// The status in `bd`.
        status: BeadStatus,
    },
    /// The bead has a change in `bd` that is newer than the verify.
    Bead,
    /// The branch does not exist, for example after a merge.
    BranchMissing,
    /// The branch is not at the verified commit.
    Head {
        /// The head commit now.
        head: String,
    },
    /// The worktree has changes that are not committed.
    Files {
        /// The number of files.
        files: u32,
    },
}

/// The finding for one bead of a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Finding {
    /// The operator took the bead over.
    Manual,
    /// The bead is verified, and nothing changed after it.
    Verified,
    /// The bead or its branch changed after the verify.
    VerifiedChanged(VerifiedChange),
    /// `bdm` cannot read a fact that it needs.
    Unknown(UnknownFact),
    /// `bd` does not have the bead.
    MissingBead,
    /// Another person has the bead.
    ClaimedByOther {
        /// The assignee in `bd`.
        assignee: String,
    },
    /// Another process does a step on the bead now.
    InStep {
        /// The last phase in the record.
        phase: AttemptPhase,
    },
    /// The step of the last attempt did not come to its end.
    Interrupted {
        /// The last phase in the record.
        phase: AttemptPhase,
        /// The worker of the attempt.
        worker: InterruptedWorker,
    },
    /// The bead waits for the operator.
    Escalated,
    /// The last launch failed, and the run does not hold the bead.
    LaunchFailed,
    /// The claimant of the run has the bead, and no worker exists.
    AbandonedClaim,
    /// The bead has a live session that the run did not record, and no
    /// live worker.
    UnrecordedSession {
        /// The session name.
        session: String,
    },
    /// The record has only the name of the worker session.
    UnknownIdentity {
        /// The session name.
        session: String,
    },
    /// Another session has the name of the worker session.
    ReusedName {
        /// The session name.
        session: String,
    },
    /// The worker works.
    Working,
    /// The worker shows a dialog. Only the operator answers it.
    Dialog,
    /// The worker session is gone, for example after a reboot, without a
    /// complete result.
    WorkerGone {
        /// The worktree has changes that are not committed, or the branch
        /// has commits after the start of the work.
        has_work: bool,
    },
    /// The worktree of a worker that does not work now is missing.
    MissingWorktree,
    /// The session branch does not agree with the record.
    BranchChanged(BranchChange),
    /// The worktree has work that no attempt of the run reported: `bdm`
    /// does not know who made it.
    ManualEdit {
        /// The number of files with a change that is not committed.
        files: u32,
        /// The number of commits after the commit of the last check.
        commits: u32,
    },
    /// The worker is idle or exited, and its result is older than the last
    /// work that the run gave to it.
    StaleResult,
    /// The worker is idle or exited without a complete result.
    Incomplete(WorkerOutcome),
    /// The last check failed, and nothing changed after it.
    CheckFailed,
    /// The result is complete and waits for the check of the coordinator.
    Complete {
        /// The head commit of the session branch.
        commit: String,
    },
}

impl Finding {
    /// The short name in the JSON output.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::Verified => "verified",
            Self::VerifiedChanged(_) => "verified_changed",
            Self::Unknown(_) => "unknown",
            Self::MissingBead => "missing_bead",
            Self::ClaimedByOther { .. } => "claimed_by_other",
            Self::InStep { .. } => "in_step",
            Self::Interrupted { .. } => "interrupted",
            Self::Escalated => "escalated",
            Self::LaunchFailed => "launch_failed",
            Self::AbandonedClaim => "abandoned_claim",
            Self::UnrecordedSession { .. } => "unrecorded_session",
            Self::UnknownIdentity { .. } => "unknown_identity",
            Self::ReusedName { .. } => "reused_name",
            Self::Working => "working",
            Self::Dialog => "dialog",
            Self::WorkerGone { .. } => "worker_gone",
            Self::MissingWorktree => "missing_worktree",
            Self::BranchChanged(_) => "branch_changed",
            Self::ManualEdit { .. } => "manual_edit",
            Self::StaleResult => "stale_result",
            Self::Incomplete(_) => "incomplete",
            Self::CheckFailed => "check_failed",
            Self::Complete { .. } => "complete",
        }
    }
}

/// The text can have a value from `bd`, for example an assignee: it is
/// untrusted.
impl fmt::Display for Finding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Manual => write!(f, "the operator took the bead over"),
            Self::Verified => write!(f, "the bead is verified"),
            Self::VerifiedChanged(change) => match change {
                VerifiedChange::NotClosed { status } => write!(
                    f,
                    "the bead is not closed after the verify (status {})",
                    status.as_str()
                ),
                VerifiedChange::Bead => write!(f, "the bead changed in bd after the verify"),
                VerifiedChange::BranchMissing => write!(
                    f,
                    "the branch of the verified bead does not exist, for example after a merge"
                ),
                VerifiedChange::Head { head } => write!(
                    f,
                    "the branch is at the commit {head}, not at the verified commit"
                ),
                VerifiedChange::Files { files } => write!(
                    f,
                    "the worktree of the verified bead has {} with changes that are not committed",
                    counted(*files, "file", "files")
                ),
            },
            Self::Unknown(fact) => write!(f, "bdm does not know {}", fact.text()),
            Self::MissingBead => write!(f, "bd does not have the bead"),
            Self::ClaimedByOther { assignee } => write!(f, "{assignee} has the bead"),
            Self::InStep { phase } => write!(
                f,
                "another command works on the bead now (phase {})",
                phase.as_str()
            ),
            Self::Interrupted { phase, worker } => {
                write!(f, "a step stopped in the phase {}", phase.as_str())?;
                match worker {
                    InterruptedWorker::None => write!(f, ", and no worker exists"),
                    InterruptedWorker::Certain(session) => {
                        write!(f, ", and its worker is the session {}", session.name)
                    }
                    InterruptedWorker::Uncertain(names) => write!(
                        f,
                        ", and bdm cannot prove that its worker is one of: {}",
                        names.join(", ")
                    ),
                }
            }
            Self::Escalated => write!(f, "the bead waits for the operator"),
            Self::LaunchFailed => write!(f, "the last launch failed, and no worker exists"),
            Self::AbandonedClaim => {
                write!(f, "the run has the claim of the bead, and no worker exists")
            }
            Self::UnrecordedSession { session } => write!(
                f,
                "the session {session} works on the bead, and the run did not record it"
            ),
            Self::UnknownIdentity { session } => write!(
                f,
                "the run record does not have the identity of the session {session}"
            ),
            Self::ReusedName { session } => write!(
                f,
                "another session has the name {session} now, and it is not the worker"
            ),
            Self::Working => write!(f, "the worker works"),
            Self::Dialog => write!(
                f,
                "the worker shows a dialog, and only the operator answers it"
            ),
            Self::WorkerGone { has_work: true } => write!(
                f,
                "the worker is gone, and its worktree or its branch has work"
            ),
            Self::WorkerGone { has_work: false } => {
                write!(f, "the worker is gone, and it left no work")
            }
            Self::MissingWorktree => write!(f, "the worktree of the worker is missing"),
            Self::BranchChanged(change) => match change {
                BranchChange::Missing => write!(f, "the session branch does not exist"),
                BranchChange::NotCheckedOut => {
                    write!(f, "the worktree does not have the session branch")
                }
                BranchChange::BaseLost => write!(
                    f,
                    "the session branch does not have the commit where the work started"
                ),
                BranchChange::ResultLost { head } => write!(
                    f,
                    "the session branch is at the commit {head} and does not have the commit of \
                     the last check"
                ),
            },
            Self::ManualEdit { files, commits } => write!(
                f,
                "the run did not record who made {} and the changes in {} that are not committed",
                counted(*commits, "new commit", "new commits"),
                counted(*files, "file", "files")
            ),
            Self::StaleResult => {
                write!(f, "the result of the worker is older than the last attempt")
            }
            Self::Incomplete(outcome) => write!(f, "{outcome}"),
            Self::CheckFailed => write!(f, "the last check failed"),
            Self::Complete { commit } => {
                write!(f, "the result is ready for the check (commit {commit})")
            }
        }
    }
}

/// The finding for the coordinator of a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoordinatorFinding {
    /// The run ended with a handoff.
    HandedOff,
    /// The record has no coordinator session.
    NotStarted,
    /// Another process starts a coordinator now.
    InStep,
    /// The start of a coordinator did not come to its end. The live project
    /// sessions with these names started after it, so each of them is
    /// possibly that coordinator.
    Interrupted {
        /// The session names.
        sessions: Vec<String>,
    },
    /// `bdm` cannot read the sessions.
    Unknown,
    /// The record has only the name of the coordinator session, and a live
    /// session has this name. It is possibly the coordinator.
    UnknownIdentity,
    /// Another session has the name of the coordinator session.
    ReusedName,
    /// The coordinator session is gone, for example after a reboot.
    Gone,
    /// The coordinator exited, and its tmux session exists.
    Exited,
    /// The coordinator shows a dialog. Only the operator answers it.
    Dialog,
    /// The coordinator lives.
    Live(AgentStatus),
}

impl CoordinatorFinding {
    /// What can follow, with the rule of the engine. Only `Repeat` permits a
    /// new coordinator, so a run never has two of them.
    pub fn recovery(&self) -> Recovery {
        let session = match self {
            Self::NotStarted | Self::ReusedName | Self::Gone | Self::Exited => Found::No,
            Self::Interrupted { sessions } if sessions.is_empty() => Found::No,
            Self::Interrupted { sessions } => Found::Unknown(sessions.join(", ")),
            Self::Dialog | Self::Live(_) => Found::Yes("the coordinator".to_owned()),
            Self::HandedOff | Self::InStep | Self::Unknown | Self::UnknownIdentity => {
                Found::Unknown(self.to_string())
            }
        };
        let observed = Observed {
            session,
            effect: Found::No,
            result: None,
        };
        observed.recovery()
    }

    /// The short name in the JSON output.
    pub fn name(&self) -> &'static str {
        match self {
            Self::HandedOff => "handed_off",
            Self::NotStarted => "not_started",
            Self::InStep => "in_step",
            Self::Interrupted { .. } => "interrupted",
            Self::Unknown => "unknown",
            Self::UnknownIdentity => "unknown_identity",
            Self::ReusedName => "reused_name",
            Self::Gone => "gone",
            Self::Exited => "exited",
            Self::Dialog => "dialog",
            Self::Live(_) => "live",
        }
    }
}

impl fmt::Display for CoordinatorFinding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::HandedOff => write!(f, "the run ended with a handoff"),
            Self::NotStarted => write!(f, "the run has no coordinator session"),
            Self::InStep => write!(f, "another command starts a coordinator now"),
            Self::Interrupted { sessions } => {
                write!(f, "the start of a coordinator stopped before its end")?;
                match sessions.as_slice() {
                    [] => write!(f, ", and no new session exists"),
                    names => write!(f, ", and it possibly made one of: {}", names.join(", ")),
                }
            }
            Self::Unknown => write!(f, "bdm cannot read the agent sessions"),
            Self::UnknownIdentity => write!(
                f,
                "the run record has only the name of the coordinator, and a live session has it"
            ),
            Self::ReusedName => write!(
                f,
                "another session has the name of the coordinator, and it is not the coordinator"
            ),
            Self::Gone => write!(f, "the coordinator is gone"),
            Self::Exited => write!(f, "the coordinator exited"),
            Self::Dialog => write!(
                f,
                "the coordinator shows a dialog, and only the operator answers it"
            ),
            Self::Live(status) => write!(f, "the coordinator lives ({status})"),
        }
    }
}

/// An action that is possible for a finding. The step that does it checks
/// its conditions again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Action {
    /// Attach to the live session, for example to answer its dialog.
    Attach,
    /// Examine the bead, the session, the worktree and the branch.
    Inspect,
    /// Start a worker with a dispatch.
    Dispatch,
    /// Check the result and record the check.
    Verify,
    /// Send a follow-up prompt to the idle worker.
    Prompt,
    /// Start a worker again in the existing worktree and branch.
    Restart,
    /// Record the session of an interrupted launch as the worker.
    Adopt,
    /// Give an interrupted step or an abandoned claim a clear state.
    Settle,
    /// Take the bead over.
    Takeover,
    /// Give the run a new coordinator.
    ReplaceCoordinator,
    /// Continue the paused run.
    Resume,
    /// End the run.
    Handoff,
}

impl Action {
    /// The short name in the JSON output.
    pub fn name(self) -> &'static str {
        match self {
            Self::Attach => "attach",
            Self::Inspect => "inspect",
            Self::Dispatch => "dispatch",
            Self::Verify => "verify",
            Self::Prompt => "prompt",
            Self::Restart => "restart",
            Self::Adopt => "adopt",
            Self::Settle => "settle",
            Self::Takeover => "takeover",
            Self::ReplaceCoordinator => "replace_coordinator",
            Self::Resume => "resume",
            Self::Handoff => "handoff",
        }
    }
}

/// The finding for one bead with the facts behind it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BeadReport {
    /// The bead id.
    pub bead: String,
    /// The title of the bead. Empty when `bdm` does not know it. It is
    /// untrusted.
    pub title: String,
    /// The state of the bead in the run record.
    pub state: BeadState,
    /// The finding.
    pub finding: Finding,
    /// The worker session: the session with the recorded identity, or the
    /// certain worker of an interrupted launch.
    pub worker: Option<SeenSession>,
    /// The git facts. `None`: the finding needs no git facts.
    pub git: Option<GitFacts>,
    /// The actions that are possible.
    pub actions: Vec<Action>,
}

/// The finding for the coordinator with the facts behind it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoordinatorReport {
    /// The finding.
    pub finding: CoordinatorFinding,
    /// The session with the recorded identity.
    pub session: Option<SeenSession>,
    /// The actions that are possible.
    pub actions: Vec<Action>,
}

/// The state of a question of a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum QuestionState {
    /// The question waits for the operator.
    Open,
    /// The operator answers later.
    Deferred,
    /// The asker did not take the answer.
    AnswerWaits,
    /// The run record names the decision record, and `bd` does not have it.
    Missing,
}

/// A question of the run that is not done.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingQuestion {
    /// The id of the decision record.
    pub record: String,
    /// The bead that the question is about.
    pub bead: Option<String>,
    /// The question. Empty when `bd` does not have the record. It is
    /// untrusted.
    pub title: String,
    /// The time of the question.
    pub asked_at: DateTime<Utc>,
    /// The state.
    pub state: QuestionState,
}

/// A bead that needs the operator before the run can go on with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Blocker {
    /// The bead id.
    pub bead: String,
    /// The reason. It is untrusted.
    pub reason: String,
}

/// An event of the run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ChangeKind {
    /// The run started.
    RunStarted,
    /// The run ended.
    RunEnded,
    /// The coordinator session started.
    CoordinatorStarted,
    /// An attempt came to this phase.
    Attempt(AttemptPhase),
    /// The coordinator recorded a check.
    Checked(CheckOutcome),
    /// The bead got the state `escalated`.
    Escalated,
    /// The operator took the bead over.
    TakenOver,
    /// The coordinator or a worker exited.
    SessionEnded,
    /// The bead was closed in `bd`.
    BeadClosed,
    /// The bead has another change in `bd`.
    BeadUpdated,
    /// The run asked the operator.
    QuestionAsked,
    /// A question got its answer or was closed.
    QuestionDone,
}

impl ChangeKind {
    /// The short name in the JSON output.
    pub fn name(self) -> &'static str {
        match self {
            Self::RunStarted => "run_started",
            Self::RunEnded => "run_ended",
            Self::CoordinatorStarted => "coordinator_started",
            Self::Attempt(phase) => phase.as_str(),
            Self::Checked(CheckOutcome::Passed) => "check_passed",
            Self::Checked(CheckOutcome::Failed) => "check_failed",
            Self::Escalated => "escalated",
            Self::TakenOver => "taken_over",
            Self::SessionEnded => "session_ended",
            Self::BeadClosed => "bead_closed",
            Self::BeadUpdated => "bead_updated",
            Self::QuestionAsked => "question_asked",
            Self::QuestionDone => "question_done",
        }
    }
}

/// A change after the last visit of the operator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    /// The time of the change.
    pub at: DateTime<Utc>,
    /// The bead. `None`: the change is of the run.
    pub bead: Option<String>,
    /// What changed.
    pub kind: ChangeKind,
}

/// The summary of a run for the operator. The lists have bead ids.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunSummary {
    /// The verified beads without a later change.
    pub completed: Vec<String>,
    /// The beads with a live worker of the run.
    pub active: Vec<String>,
    /// The beads that the operator took over.
    pub manual: Vec<String>,
    /// The beads that need the operator.
    pub blockers: Vec<Blocker>,
    /// The beads whose result needs a check, or whose check does not hold
    /// or did not pass.
    pub unresolved: Vec<String>,
    /// The questions that are not done, the oldest first. `None`: `bdm`
    /// cannot read them.
    pub questions: Option<Vec<PendingQuestion>>,
    /// The changes after the last visit, the oldest first. Without a visit:
    /// all changes that `bdm` knows.
    pub changes: Vec<Change>,
}

/// The result of the reconcile step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reconciliation {
    /// The run record of the comparison.
    pub run: RunRecord,
    /// The time of the start of the read. [`RunSummary::changes`] has no
    /// later change, so this is the time for
    /// [`super::RunStore::record_visit`].
    pub read_at: DateTime<Utc>,
    /// Another process does a step of the run now.
    pub step_active: bool,
    /// The coordinator.
    pub coordinator: CoordinatorReport,
    /// The beads of the record, by bead id.
    pub beads: Vec<BeadReport>,
    /// The summary.
    pub summary: RunSummary,
}

/// The session that has a recorded name now.
enum Recorded<'a> {
    /// No session has the name.
    Gone,
    /// The recorded identity is unknown.
    UnknownIdentity,
    /// Another session has the name.
    Reused,
    /// The recorded session.
    Same(&'a SeenSession),
}

fn recorded<'a>(identity: &SessionIdentity, sessions: &'a [SeenSession]) -> Recorded<'a> {
    if !identity.is_known() {
        return Recorded::UnknownIdentity;
    }
    let mut named = sessions.iter().filter(|s| s.identity.name == identity.name);
    match named.next() {
        None => Recorded::Gone,
        Some(session) if session.identity.is_same(identity) => Recorded::Same(session),
        Some(_) => Recorded::Reused,
    }
}

/// The worker session of `entry`, when it has the recorded identity.
fn worker_of<'a>(entry: &BeadEntry, sessions: &'a [SeenSession]) -> Option<&'a SeenSession> {
    match recorded(&entry.identity()?, sessions) {
        Recorded::Same(session) => Some(session),
        _ => None,
    }
}

/// The commit where the work of the worker of `entry` started: the base of
/// its launch. The base of a retry is only the head at the prompt, and a
/// worker can replace its own commits.
pub(super) fn start_commit(entry: &BeadEntry) -> Option<&str> {
    let mut attempts = entry.history.iter().rev();
    attempts
        .find(|attempt| attempt.kind == AttemptKind::Start && attempt.phase != AttemptPhase::Failed)
        .and_then(|attempt| attempt.base_commit.as_deref())
}

/// The commit of the last check, when no later attempt gave new work.
fn checked_commit(entry: &BeadEntry) -> Option<&str> {
    entry
        .last_work()
        .filter(|attempt| attempt.check.is_some())
        .and_then(|attempt| attempt.result_commit.as_deref())
}

/// The live sessions on the bead `id` that are not in the record.
pub(super) fn unrecorded<'a>(
    id: &'a str,
    entry: &'a BeadEntry,
    sessions: &'a [SeenSession],
) -> impl Iterator<Item = &'a SeenSession> {
    sessions.iter().filter(move |session| {
        session.bead == id
            && !session.is_review
            && !entry
                .history
                .iter()
                .filter_map(|attempt| attempt.session.as_ref())
                .any(|known| known.is_same(&session.identity))
    })
}

/// The worker of the interrupted attempt `attempt`.
fn interrupted_worker(
    input: &BeadInput<'_>,
    attempt: &Attempt,
    sessions: &[SeenSession],
) -> InterruptedWorker {
    if attempt.phase == AttemptPhase::Prompting {
        let Some(identity) = &attempt.session else {
            return InterruptedWorker::None;
        };
        return match recorded(identity, sessions) {
            Recorded::Same(session) => InterruptedWorker::Certain(session.identity.clone()),
            Recorded::UnknownIdentity => InterruptedWorker::Uncertain(vec![identity.name.clone()]),
            Recorded::Gone | Recorded::Reused => InterruptedWorker::None,
        };
    }
    // The owner in a session record is only a name. Another session that has
    // the name now possibly started the worker.
    let is_owned = |session: &SeenSession| {
        input.run.coordinators().any(|coordinator| {
            Some(&coordinator.name) == session.owner.as_ref()
                && matches!(
                    recorded(&coordinator, sessions),
                    Recorded::Same(_) | Recorded::Gone
                )
        })
    };
    // Only a launch of the run gives a session of the coordinator on the
    // bead, and only after the intent.
    let is_certain = |session: &SeenSession| {
        attempt.phase == AttemptPhase::Launching
            && session.identity.started_at > Some(attempt.phase_at)
            && is_owned(session)
            && session.worktree.is_some()
    };
    let candidates: Vec<&SeenSession> = unrecorded(input.id, input.entry, sessions)
        .filter(|session| session.is_live() || is_certain(session))
        .collect();
    match candidates.as_slice() {
        [] => InterruptedWorker::None,
        [session] if is_certain(session) => InterruptedWorker::Certain(session.identity.clone()),
        several => {
            InterruptedWorker::Uncertain(several.iter().map(|s| s.identity.name.clone()).collect())
        }
    }
}

/// Gives the finding for one bead. The first rule that applies gives the
/// finding:
///
/// 1. A manual bead, then the bead in `bd`, then a verified bead.
/// 2. A claim of another person, then an interrupted step, then an
///    escalation.
/// 3. The worker session: none, an unknown identity, a reused name, a live
///    worker that works or shows a dialog.
/// 4. The worktree and the branch of a worker that does not work now.
/// 5. The last check, else the result.
pub fn classify_bead(input: &BeadInput<'_>) -> Finding {
    let entry = input.entry;
    if entry.state == BeadState::Manual {
        return Finding::Manual;
    }
    let bead = match input.bead {
        BeadFact::Unreadable => return Finding::Unknown(UnknownFact::Bead),
        BeadFact::Missing => return Finding::MissingBead,
        BeadFact::Known(bead) => bead,
    };
    if entry.state == BeadState::Verified {
        return classify_verified(input, bead);
    }
    let assignee = bead.assignee.as_deref().filter(|a| !a.trim().is_empty());
    if let Some(other) = assignee.filter(|assignee| *assignee != input.run.claimant) {
        return Finding::ClaimedByOther {
            assignee: other.to_owned(),
        };
    }
    let Some(sessions) = input.sessions else {
        return Finding::Unknown(UnknownFact::Sessions);
    };
    if let Some(attempt) = entry.open_attempt() {
        let phase = attempt.phase;
        if input.step_active {
            return Finding::InStep { phase };
        }
        let worker = interrupted_worker(input, attempt, sessions);
        return Finding::Interrupted { phase, worker };
    }
    if entry.state == BeadState::Escalated {
        return Finding::Escalated;
    }
    let other_live = || {
        unrecorded(input.id, entry, sessions)
            .find(|session| session.is_live())
            .map(|session| Finding::UnrecordedSession {
                session: session.identity.name.clone(),
            })
    };
    let Some(identity) = entry.identity() else {
        return other_live().unwrap_or(
            if assignee.is_some() && bead.status != BeadStatus::Closed {
                Finding::AbandonedClaim
            } else {
                Finding::LaunchFailed
            },
        );
    };
    let worker = match recorded(&identity, sessions) {
        Recorded::UnknownIdentity => {
            return Finding::UnknownIdentity {
                session: identity.name,
            };
        }
        Recorded::Reused => {
            return Finding::ReusedName {
                session: identity.name,
            };
        }
        Recorded::Gone => None,
        Recorded::Same(session) => Some(session),
    };
    match worker.filter(|worker| worker.is_live()) {
        Some(worker) => match worker.status {
            AgentStatus::Starting | AgentStatus::Running => return Finding::Working,
            AgentStatus::Waiting => return Finding::Dialog,
            AgentStatus::Unknown => return Finding::Unknown(UnknownFact::SessionStatus),
            AgentStatus::Idle | AgentStatus::Exited { .. } => {}
        },
        None => {
            if let Some(finding) = other_live() {
                return finding;
            }
        }
    }
    classify_work(input, bead, worker)
}

/// The finding for a verified bead. The worker session has no part in it.
fn classify_verified(input: &BeadInput<'_>, bead: &Bead) -> Finding {
    let entry = input.entry;
    let changed = Finding::VerifiedChanged;
    let unknown = Finding::Unknown;
    if bead.status != BeadStatus::Closed {
        return changed(VerifiedChange::NotClosed {
            status: bead.status,
        });
    }
    let check = entry.last_work().and_then(|attempt| attempt.check);
    let verified_at = check.map_or(entry.updated_at, |check| check.at) + BD_CLOCK;
    if bead.updated_at > verified_at || bead.closed_at.is_some_and(|at| at > verified_at) {
        return changed(VerifiedChange::Bead);
    }
    let Some(commit) = &entry.commit else {
        return unknown(UnknownFact::ResultCommit);
    };
    // Without the sessions, the worktree can be of another session.
    if input.sessions.is_none() {
        return unknown(UnknownFact::Sessions);
    }
    let Some(git) = input.git else {
        return unknown(UnknownFact::Branch);
    };
    match &git.branch {
        BranchFact::NotAsked | BranchFact::Unreadable => return unknown(UnknownFact::Branch),
        BranchFact::Missing => return changed(VerifiedChange::BranchMissing),
        BranchFact::Head { commit: head, .. } if !head.eq_ignore_ascii_case(commit) => {
            return changed(VerifiedChange::Head { head: head.clone() });
        }
        BranchFact::Head { .. } => {}
    }
    match git.worktree {
        TreeFact::Unreadable => unknown(UnknownFact::Worktree),
        TreeFact::Present { uncommitted, .. } if uncommitted > 0 => {
            changed(VerifiedChange::Files { files: uncommitted })
        }
        // The operator can remove the worktree of a verified bead.
        TreeFact::NotAsked | TreeFact::Missing | TreeFact::Present { .. } => Finding::Verified,
    }
}

/// The finding for a bead whose worker is idle, exited or gone.
fn classify_work(input: &BeadInput<'_>, bead: &Bead, worker: Option<&SeenSession>) -> Finding {
    let entry = input.entry;
    let unknown = Finding::Unknown;
    let is_gone = worker.is_none_or(|worker| !worker.in_tmux);
    let Some(git) = input.git else {
        return unknown(UnknownFact::Worktree);
    };
    let (files, on_branch) = match git.worktree {
        TreeFact::Missing => return Finding::MissingWorktree,
        TreeFact::NotAsked | TreeFact::Unreadable => return unknown(UnknownFact::Worktree),
        TreeFact::Present {
            uncommitted,
            on_branch,
        } => (uncommitted, on_branch),
    };
    let (head, base, result) = match &git.branch {
        BranchFact::NotAsked | BranchFact::Unreadable => return unknown(UnknownFact::Branch),
        BranchFact::Missing => return Finding::BranchChanged(BranchChange::Missing),
        BranchFact::Head {
            commit,
            base,
            result,
        } => (commit, *base, *result),
    };
    if !on_branch {
        return Finding::BranchChanged(BranchChange::NotCheckedOut);
    }
    let commits = match base {
        Relation::NotAsked | Relation::Unreadable => return unknown(UnknownFact::BaseCommit),
        Relation::Lost => return Finding::BranchChanged(BranchChange::BaseLost),
        Relation::Has { ahead } => ahead,
    };
    let gone = Finding::WorkerGone {
        has_work: files > 0 || commits > 0,
    };
    if entry
        .last_work()
        .is_some_and(|attempt| attempt.check.is_some())
    {
        return match result {
            // The check did not know the commit, for example of a worker
            // without a session record.
            Relation::NotAsked if is_gone && checked_commit(entry).is_none() => gone,
            Relation::NotAsked | Relation::Unreadable => unknown(UnknownFact::ResultCommit),
            Relation::Lost => {
                Finding::BranchChanged(BranchChange::ResultLost { head: head.clone() })
            }
            Relation::Has { ahead } if ahead > 0 || files > 0 => Finding::ManualEdit {
                files,
                commits: ahead,
            },
            Relation::Has { .. } if is_gone => gone,
            Relation::Has { .. } => Finding::CheckFailed,
        };
    }
    let facts = match (worker, input.facts) {
        (None, _) => None,
        (Some(worker), Some(facts))
            if facts
                .identity
                .as_ref()
                .is_some_and(|identity| identity.is_same(&worker.identity)) =>
        {
            Some(facts)
        }
        // The session changed during the read.
        (Some(_), _) => return unknown(UnknownFact::Sessions),
    };
    let outcome = classify(&WorkerFacts::of(facts.cloned(), bead.status));
    let has_result = match &outcome {
        // `bdm` did not read the text of such a result.
        WorkerOutcome::UnsafeResult => return unknown(UnknownFact::Result),
        WorkerOutcome::UnknownWorktree => return unknown(UnknownFact::Worktree),
        WorkerOutcome::ReadyForCheck { .. } | WorkerOutcome::Uncommitted { .. } => true,
        _ => false,
    };
    if !has_result {
        return if is_gone {
            gone
        } else {
            Finding::Incomplete(outcome)
        };
    }
    let Some(written_at) = facts.and_then(|facts| facts.result_at) else {
        return unknown(UnknownFact::Result);
    };
    if given_at(entry).is_none_or(|given_at| written_at < given_at) {
        return if is_gone { gone } else { Finding::StaleResult };
    }
    match outcome {
        WorkerOutcome::ReadyForCheck { commit } if files == 0 => {
            if commit.eq_ignore_ascii_case(head) {
                Finding::Complete { commit }
            } else {
                // The branch changed during the read.
                unknown(UnknownFact::Branch)
            }
        }
        // The worker reported its work as complete, so a change that is
        // not committed is not a part of its result.
        _ => Finding::ManualEdit { files, commits: 0 },
    }
}

/// The time when the worker got its last work. A result that is older is a
/// result of earlier work.
pub(super) fn given_at(entry: &BeadEntry) -> Option<DateTime<Utc>> {
    let attempt = entry.last_work()?;
    match attempt.kind {
        AttemptKind::Start => attempt.session.as_ref()?.started_at,
        AttemptKind::Retry => Some(attempt.phase_at),
    }
}

/// The live project sessions that are possibly a coordinator that the run
/// did not record.
fn possible_coordinators(run: &RunRecord, sessions: &[SeenSession]) -> Vec<String> {
    sessions
        .iter()
        .filter(|session| {
            session.bead.is_empty()
                && !session.is_review
                && session.owner.is_none()
                && session.is_live()
                && run.is_possibly_new_coordinator(&session.identity)
                && !run
                    .coordinators()
                    .any(|known| known.is_same(&session.identity))
        })
        .map(|session| session.identity.name.clone())
        .collect()
}

/// Gives the finding for the coordinator of `run`. `sessions`: all sessions
/// of the workspace, or `None` when `bdm` cannot read them. `step_active`:
/// another process does a step of the run now.
///
/// A live coordinator comes first, then a start that stopped before its end.
pub fn classify_coordinator(
    run: &RunRecord,
    sessions: Option<&[SeenSession]>,
    step_active: bool,
) -> CoordinatorFinding {
    if run.state == RunState::HandedOff {
        return CoordinatorFinding::HandedOff;
    }
    let Some(sessions) = sessions else {
        return CoordinatorFinding::Unknown;
    };
    let gone = match run.coordinator_identity() {
        None => CoordinatorFinding::NotStarted,
        Some(identity) => match recorded(&identity, sessions) {
            Recorded::UnknownIdentity => {
                let mut named = sessions.iter().filter(|s| s.identity.name == identity.name);
                match named.find(|session| session.is_live()) {
                    Some(session) if run.is_coordinator(&session.identity) => {
                        return CoordinatorFinding::UnknownIdentity;
                    }
                    Some(_) => CoordinatorFinding::ReusedName,
                    None => CoordinatorFinding::Gone,
                }
            }
            Recorded::Reused => CoordinatorFinding::ReusedName,
            Recorded::Gone => CoordinatorFinding::Gone,
            Recorded::Same(session) if !session.in_tmux => CoordinatorFinding::Gone,
            Recorded::Same(session) => match session.status {
                AgentStatus::Exited { .. } => CoordinatorFinding::Exited,
                AgentStatus::Waiting => return CoordinatorFinding::Dialog,
                status => return CoordinatorFinding::Live(status),
            },
        },
    };
    if run.coordinator_intent.is_none() && run.coordinator_session.is_some() {
        return gone;
    }
    if step_active {
        return CoordinatorFinding::InStep;
    }
    let possible = possible_coordinators(run, sessions);
    if possible.is_empty() && run.coordinator_intent.is_none() {
        return gone;
    }
    CoordinatorFinding::Interrupted { sessions: possible }
}

/// The actions that are possible for the coordinator of `run`.
fn coordinator_actions(run: &RunRecord, finding: &CoordinatorFinding) -> Vec<Action> {
    let mut actions = match (finding, finding.recovery()) {
        (CoordinatorFinding::HandedOff, _) => return Vec::new(),
        (CoordinatorFinding::InStep, _) => Vec::new(),
        (CoordinatorFinding::UnknownIdentity, _) => vec![Action::Attach, Action::Inspect],
        (_, Recovery::Repeat) => vec![Action::ReplaceCoordinator],
        (_, Recovery::Follow(_)) => vec![Action::Attach],
        (_, Recovery::Inspect(_) | Recovery::Reuse(_)) => vec![Action::Inspect],
    };
    if run.state == RunState::Paused {
        actions.push(Action::Resume);
    }
    actions.push(Action::Handoff);
    actions
}

/// The actions that are possible for `finding`. `worker` is the worker of
/// the report.
fn bead_actions(
    input: &BeadInput<'_>,
    finding: &Finding,
    worker: Option<&SeenSession>,
) -> Vec<Action> {
    let (run, entry) = (input.run, input.entry);
    let is_live = worker.is_some_and(SeenSession::is_live);
    let mut actions = Vec::new();
    if is_live || matches!(finding, Finding::UnrecordedSession { .. }) {
        actions.push(Action::Attach);
    }
    match finding {
        Finding::Manual | Finding::Verified | Finding::InStep { .. } => return actions,
        // The run cannot act on such a bead.
        Finding::VerifiedChanged(_)
        | Finding::MissingBead
        | Finding::Unknown(UnknownFact::Bead) => {
            actions.push(Action::Inspect);
            return actions;
        }
        _ => {}
    }
    if !run.is_open() {
        actions.push(Action::Inspect);
        return actions;
    }
    let has_slot = entry.state == BeadState::Running || run.has_slot(0);
    let has_attempt =
        run.check_launch().is_ok() && run.next_attempt(entry.attempts).is_some() && has_slot;
    let (bead_status, is_claimed) = match input.bead {
        BeadFact::Known(bead) => (
            Some(bead.status),
            bead.assignee.as_deref() == Some(&run.claimant),
        ),
        BeadFact::Unreadable | BeadFact::Missing => (None, false),
    };
    let again = |actions: &mut Vec<Action>| match bead_status {
        // A retry and a restart refuse a bead that the claimant does not have.
        _ if !is_claimed => {
            if !actions.contains(&Action::Inspect) {
                actions.push(Action::Inspect);
            }
        }
        _ if is_live => actions.extend(has_attempt.then_some(Action::Prompt)),
        Some(BeadStatus::InProgress) => actions.extend(has_attempt.then_some(Action::Restart)),
        // A restart does not open a closed bead. A failed check does.
        Some(BeadStatus::Closed) if entry.state == BeadState::Running => {
            actions.push(Action::Verify);
        }
        _ if !actions.contains(&Action::Inspect) => actions.push(Action::Inspect),
        _ => {}
    };
    match finding {
        Finding::Complete { .. } => actions.push(Action::Verify),
        Finding::Incomplete(_) | Finding::StaleResult | Finding::CheckFailed => {
            again(&mut actions);
        }
        Finding::WorkerGone { .. } => again(&mut actions),
        Finding::ManualEdit { .. } => {
            actions.push(Action::Inspect);
            again(&mut actions);
        }
        Finding::LaunchFailed => {
            if has_attempt && bead_status == Some(BeadStatus::Open) {
                actions.push(Action::Dispatch);
            }
        }
        Finding::AbandonedClaim => actions.push(Action::Settle),
        Finding::Interrupted { phase, worker } => match worker.recovery() {
            Recovery::Follow(_) if *phase == AttemptPhase::Launching => {
                actions.push(Action::Adopt);
                // `settle` refuses a worker that lives or that `adopt` accepts.
                if !is_live {
                    actions.push(Action::Settle);
                }
            }
            Recovery::Inspect(_) => actions.push(Action::Inspect),
            Recovery::Follow(_) | Recovery::Repeat | Recovery::Reuse(_) => {
                actions.push(Action::Settle);
            }
        },
        Finding::ClaimedByOther { .. } => {
            actions.push(Action::Inspect);
            if entry.open_attempt().is_some() && !input.step_active {
                actions.push(Action::Settle);
            }
        }
        Finding::Unknown(_)
        | Finding::UnknownIdentity { .. }
        | Finding::ReusedName { .. }
        | Finding::UnrecordedSession { .. }
        | Finding::MissingWorktree
        | Finding::BranchChanged(_) => actions.push(Action::Inspect),
        Finding::Manual
        | Finding::Verified
        | Finding::VerifiedChanged(_)
        | Finding::MissingBead
        | Finding::InStep { .. }
        | Finding::Escalated
        | Finding::Working
        | Finding::Dialog => {}
    }
    actions.push(Action::Takeover);
    actions
}

/// The report for one bead from its facts.
fn bead_report(input: &BeadInput<'_>) -> BeadReport {
    let finding = classify_bead(input);
    let sessions = input.sessions.unwrap_or_default();
    let worker = match &finding {
        Finding::Interrupted {
            worker: InterruptedWorker::Certain(identity),
            ..
        } => sessions.iter().find(|s| s.identity.is_same(identity)),
        _ => worker_of(input.entry, sessions),
    };
    BeadReport {
        bead: input.id.to_owned(),
        title: match input.bead {
            BeadFact::Known(bead) => bead.title.clone(),
            BeadFact::Unreadable | BeadFact::Missing => String::new(),
        },
        state: input.entry.state,
        actions: bead_actions(input, &finding, worker),
        finding,
        worker: worker.cloned(),
        git: input.git.cloned(),
    }
}

/// The questions of `run` in `beads`, and the references of the record that
/// `bd` does not have.
///
/// A worker in a sandbox cannot always write its reference in the run
/// record. Thus the data of each decision record counts too.
fn questions(
    run: &RunRecord,
    beads: &[Bead],
    sessions: Option<&[SeenSession]>,
) -> (Vec<Record>, Vec<PendingQuestion>) {
    let records: Vec<Record> = beads.iter().filter_map(Record::from_bead).collect();
    let missing = run
        .decisions
        .iter()
        .filter(|known| !records.iter().any(|r| r.id.as_str() == known.record))
        .map(|known| PendingQuestion {
            record: known.record.clone(),
            bead: known.bead.clone(),
            title: String::new(),
            asked_at: known.asked_at,
            state: QuestionState::Missing,
        })
        .collect();
    let of_run = records
        .into_iter()
        .filter(|record| {
            let is_known = run.decisions.iter().any(|d| d.record == record.id.as_str());
            is_known || asked_by_run(run, record, sessions)
        })
        .collect();
    (of_run, missing)
}

/// Returns true when the data of `record` shows that `run` asked. A session
/// name alone does not show it: the question must be from the time of the
/// run, and from the time of the recorded session.
fn asked_by_run(run: &RunRecord, record: &Record, sessions: Option<&[SeenSession]>) -> bool {
    let data = &record.data;
    if !run.asks(data.run.as_deref(), data.session.as_deref()) {
        return false;
    }
    if data.run.is_some() {
        return true;
    }
    let asked_at = record.created_at;
    if asked_at < run.created_at || run.ended_at.is_some_and(|ended_at| asked_at > ended_at) {
        return false;
    }
    let Some(name) = data.session.as_deref() else {
        return false;
    };
    let identities: Vec<SessionIdentity> = run
        .beads
        .values()
        .flat_map(|entry| &entry.history)
        .filter_map(|attempt| attempt.session.clone())
        .chain(run.coordinators())
        .filter(|identity| identity.name == name && identity.is_known())
        .collect();
    let can_ask = |identity: &SessionIdentity| {
        identity
            .started_at
            .is_some_and(|started_at| record.can_be_asker(started_at))
    };
    // A later session with the same name possibly asked.
    let is_reused = sessions.unwrap_or_default().iter().any(|session| {
        session.identity.name == name
            && !identities.is_empty()
            && !identities
                .iter()
                .any(|known| known.is_same(&session.identity))
            && can_ask(&session.identity)
    });
    !is_reused && (identities.is_empty() || identities.iter().any(can_ask))
}

fn pending(record: &Record) -> Option<PendingQuestion> {
    let state = match record.state() {
        State::Open => QuestionState::Open,
        State::Deferred => QuestionState::Deferred,
        State::Answered if record.delivery() == DeliveryState::Pending => {
            QuestionState::AnswerWaits
        }
        State::Answered | State::Closed => return None,
    };
    Some(PendingQuestion {
        record: record.id.as_str().to_owned(),
        bead: record.data.target.as_ref().map(|id| id.as_str().to_owned()),
        title: record.title.clone(),
        asked_at: record.created_at,
        state,
    })
}

/// Makes the summary of `run` from the reports of its beads. `beads`: all
/// beads of the workspace, or `None` when `bdm` cannot read them. `read_at`
/// is the time of the read: a later change is not in the summary.
pub fn summarize(
    run: &RunRecord,
    reports: &[BeadReport],
    coordinator: Option<&SeenSession>,
    beads: Option<&[Bead]>,
    sessions: Option<&[SeenSession]>,
    read_at: DateTime<Utc>,
) -> RunSummary {
    let mut summary = RunSummary::default();
    for report in reports {
        let bead = || report.bead.clone();
        if report.state != BeadState::Manual
            && report.worker.as_ref().is_some_and(SeenSession::is_live)
        {
            summary.active.push(bead());
        }
        match &report.finding {
            Finding::Manual => summary.manual.push(bead()),
            Finding::Verified => summary.completed.push(bead()),
            Finding::Working | Finding::InStep { .. } => {}
            Finding::Complete { .. }
            | Finding::CheckFailed
            | Finding::StaleResult
            | Finding::Incomplete(_) => summary.unresolved.push(bead()),
            finding => {
                if matches!(
                    finding,
                    Finding::VerifiedChanged(_)
                        | Finding::ManualEdit { .. }
                        | Finding::BranchChanged(_)
                ) {
                    summary.unresolved.push(bead());
                }
                let note = run
                    .escalations()
                    .find(|escalation| escalation.bead == report.bead)
                    .and_then(|escalation| escalation.note);
                summary.blockers.push(Blocker {
                    bead: bead(),
                    reason: match note {
                        Some(note) if *finding == Finding::Escalated => note.to_owned(),
                        _ => finding.to_string(),
                    },
                });
            }
        }
    }
    let found = beads.map(|beads| questions(run, beads, sessions));
    let records = found.as_ref().map_or(&[][..], |(records, _)| records);
    summary.changes = changes(run, reports, coordinator, beads, records);
    summary
        .changes
        .retain(|change| change.at <= read_at && Some(change.at) > run.last_visit);
    summary
        .changes
        .sort_by(|a, b| (a.at, &a.bead).cmp(&(b.at, &b.bead)));
    summary.questions = found.map(|(records, missing)| {
        let mut all: Vec<PendingQuestion> = records.iter().filter_map(pending).collect();
        all.extend(missing);
        all.sort_by(|a, b| (a.asked_at, &a.record).cmp(&(b.asked_at, &b.record)));
        all
    });
    summary
}

/// All changes of the run that have a time.
fn changes(
    run: &RunRecord,
    reports: &[BeadReport],
    coordinator: Option<&SeenSession>,
    beads: Option<&[Bead]>,
    questions: &[Record],
) -> Vec<Change> {
    let mut out = Vec::new();
    let mut add = |at: Option<DateTime<Utc>>, bead: Option<&str>, kind| {
        out.extend(at.map(|at| Change {
            at,
            bead: bead.map(str::to_owned),
            kind,
        }));
    };
    add(Some(run.created_at), None, ChangeKind::RunStarted);
    add(run.ended_at, None, ChangeKind::RunEnded);
    for session in run.coordinators() {
        add(session.started_at, None, ChangeKind::CoordinatorStarted);
    }
    let ended_at = coordinator.and_then(|session| session.ended_at);
    add(ended_at, None, ChangeKind::SessionEnded);
    let by_id: HashMap<&str, &Bead> = beads
        .unwrap_or_default()
        .iter()
        .map(|bead| (bead.id.as_str(), bead))
        .collect();
    for (id, entry) in &run.beads {
        let id = Some(id.as_str());
        for attempt in &entry.history {
            add(
                Some(attempt.phase_at),
                id,
                ChangeKind::Attempt(attempt.phase),
            );
            if let Some(check) = attempt.check {
                add(Some(check.at), id, ChangeKind::Checked(check.outcome));
            }
        }
        match entry.state {
            BeadState::Escalated => add(Some(entry.updated_at), id, ChangeKind::Escalated),
            BeadState::Manual => add(Some(entry.updated_at), id, ChangeKind::TakenOver),
            BeadState::Running | BeadState::Verified | BeadState::Failed => {}
        }
        if let Some(bead) = id.and_then(|id| by_id.get(id)) {
            // A change before the start of the run is not a change of the run.
            let of_run = |at: &DateTime<Utc>| *at >= run.created_at;
            let closed_at = bead.closed_at.filter(of_run);
            add(closed_at, id, ChangeKind::BeadClosed);
            if bead.closed_at != Some(bead.updated_at) {
                let updated_at = Some(bead.updated_at).filter(of_run);
                add(updated_at, id, ChangeKind::BeadUpdated);
            }
        }
    }
    for report in reports {
        let ended_at = report.worker.as_ref().and_then(|worker| worker.ended_at);
        add(ended_at, Some(&report.bead), ChangeKind::SessionEnded);
    }
    for record in questions {
        let bead = record.data.target.as_ref().map(|id| id.as_str());
        add(Some(record.created_at), bead, ChangeKind::QuestionAsked);
        add(record.closed_at, bead, ChangeKind::QuestionDone);
    }
    out
}

/// A deliver run has no recovery for now: its proposal, its reviews and its
/// checks are not in the comparison.
pub(super) fn check_recoverable(run: &RunRecord) -> Result<()> {
    match run.mode {
        RunMode::Plan | RunMode::Implement => Ok(()),
        RunMode::Deliver => Err(DelegateError::DeliverRecovery { id: run.id.clone() }),
    }
}

impl<H: WorkerHost> Steps<'_, H> {
    /// Compares the record of the run `id` with `bd`, the sessions, the
    /// worktrees and git. It takes no lock and writes nothing. When another
    /// process does a step now, a bead in an open phase gives
    /// [`Finding::InStep`].
    ///
    /// A run record that `bdm` cannot read gives an error, and a deliver run
    /// gives [`DelegateError::DeliverRecovery`].
    pub async fn reconcile(&self, id: &str) -> Result<Reconciliation> {
        let read_at = self.host.now();
        let before = self.store.is_step_active_async(id).await?;
        let run = self.store.load_async(id).await?;
        check_recoverable(&run)?;
        let step_active = before || self.store.is_step_active_async(id).await?;
        Ok(self.compare(run, read_at, step_active).await)
    }

    /// [`Steps::reconcile`] for a caller that holds the step lock of the run
    /// `id`: no other process does a step.
    pub async fn reconcile_locked(&self, id: &str, _lock: &StepLock) -> Result<Reconciliation> {
        let read_at = self.host.now();
        let run = self.store.load_async(id).await?;
        check_recoverable(&run)?;
        Ok(self.compare(run, read_at, false).await)
    }

    async fn compare(
        &self,
        run: RunRecord,
        read_at: DateTime<Utc>,
        step_active: bool,
    ) -> Reconciliation {
        let sessions = self.host.sessions().await;
        let sessions = sessions.as_deref();
        let beads = match self.beads.list_all().await {
            Ok(beads) => Some(beads),
            Err(error) => {
                tracing::warn!(%error, "cannot read the beads of a run");
                None
            }
        };
        let by_id: Option<HashMap<&str, &Bead>> = beads
            .as_ref()
            .map(|beads| beads.iter().map(|b| (b.id.as_str(), b)).collect());

        let mut facts: HashMap<&str, SessionFacts> = HashMap::new();
        let mut asked: Vec<&str> = Vec::new();
        let mut queries: Vec<GitQuery> = Vec::new();
        for (id, entry) in &run.beads {
            let worker = worker_of(entry, sessions.unwrap_or_default());
            if let Some(worker) = worker {
                facts.insert(id, self.host.facts(&worker.identity.name).await);
            }
            if let Some(query) = git_query(entry, sessions, worker, facts.get(id.as_str())) {
                asked.push(id);
                queries.push(query);
            }
        }
        let git: HashMap<&str, GitFacts> = match queries.as_slice() {
            [] => HashMap::new(),
            queries => {
                let found = self.host.git_facts(queries).await;
                asked.into_iter().zip(found).collect()
            }
        };

        let reports: Vec<BeadReport> = run
            .beads
            .iter()
            .map(|(id, entry)| {
                bead_report(&BeadInput {
                    run: &run,
                    id,
                    entry,
                    bead: match &by_id {
                        None => BeadFact::Unreadable,
                        Some(beads) => beads
                            .get(id.as_str())
                            .map_or(BeadFact::Missing, |bead| BeadFact::Known(bead)),
                    },
                    sessions,
                    facts: facts.get(id.as_str()),
                    git: git.get(id.as_str()),
                    step_active,
                })
            })
            .collect();
        let finding = classify_coordinator(&run, sessions, step_active);
        let session =
            run.coordinator_identity()
                .and_then(|identity| match recorded(&identity, sessions?) {
                    Recorded::Same(session) => Some(session.clone()),
                    _ => None,
                });
        let summary = summarize(
            &run,
            &reports,
            session.as_ref(),
            beads.as_deref(),
            sessions,
            read_at,
        );
        Reconciliation {
            read_at,
            step_active,
            coordinator: CoordinatorReport {
                actions: coordinator_actions(&run, &finding),
                finding,
                session,
            },
            beads: reports,
            summary,
            run,
        }
    }
}

/// The git facts that the finding for `entry` needs. `None`: the finding
/// needs none, so the read of a large run makes no git call for it.
fn git_query(
    entry: &BeadEntry,
    sessions: Option<&[SeenSession]>,
    worker: Option<&SeenSession>,
    facts: Option<&SessionFacts>,
) -> Option<GitQuery> {
    let sessions = sessions?;
    let is_verified = match entry.state {
        BeadState::Manual | BeadState::Escalated => return None,
        BeadState::Verified => true,
        BeadState::Running | BeadState::Failed => false,
    };
    let state = recorded(&entry.identity()?, sessions);
    // The worktree of a name that another session has, or possibly has, is
    // not a fact of the run.
    let is_trusted = matches!(state, Recorded::Gone | Recorded::Same(_));
    let is_busy = worker.is_some_and(|w| w.is_live() && w.status != AgentStatus::Idle);
    if !is_verified && (!is_trusted || is_busy || entry.open_attempt().is_some()) {
        return None;
    }
    let owns_tree = worker
        .and_then(|worker| worker.worktree.as_ref())
        .is_some_and(|tree| {
            Some(&tree.path) == entry.worktree.as_ref()
                && Some(&tree.branch) == entry.branch.as_ref()
        });
    Some(GitQuery {
        worktree: entry.worktree.clone().filter(|_| is_trusted),
        branch: entry.branch.clone(),
        base: start_commit(entry)
            .filter(|_| !is_verified)
            .map(str::to_owned),
        result: checked_commit(entry)
            .filter(|_| !is_verified)
            .map(str::to_owned),
        counts: facts
            .filter(|_| owns_tree)
            .and_then(|facts| facts.worktree.clone()),
    })
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    use beadmux_beads::fake::{FakeBeadsClient, FakeOp, bead};
    use beadmux_beads::{BeadId, BeadsClient, BeadsError};
    use chrono::{TimeDelta, TimeZone};

    use super::*;
    use crate::decisions::{ISSUE_TYPE, LABEL, METADATA_KEY};
    use crate::delegate::caller::StepCaller;
    use crate::delegate::dispatch::{AdoptRequest, RestartError, RestartRequest, WorkerRequest};
    use crate::delegate::git_facts::read_git_facts;
    use crate::delegate::outcome::ResultState;
    use crate::delegate::run::{
        AttemptCheck, DecisionRef, Launched, NewRun, RunAgent, RunLimits, RunScope, RunStore,
    };
    use crate::delegate::select::HoldReason;
    use crate::delegate::select::{BlockerCheck, DependentBead, Prerequisite};
    use crate::delegate::start_point::{StartPoint, StartPointError};
    use crate::worktree::WorktreeCounts;

    const CLAIMANT: &str = "Operator";
    const BEAD: &str = "x-1";
    const WORKER: &str = "bdm-x-1";
    const COORDINATOR: &str = "bdm-root-repo";
    const BASE: &str = "000ba5e";
    const DONE: &str = "0123abc";

    fn at(minute: i64) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 20, 10, 0, 0).unwrap() + TimeDelta::minutes(minute)
    }

    fn identity(name: &str, minute: i64) -> SessionIdentity {
        SessionIdentity {
            name: name.to_owned(),
            started_at: Some(at(minute)),
            resume_id: None,
        }
    }

    fn tree() -> Worktree {
        Worktree {
            path: PathBuf::from("/repo/.bdm/worktrees/bdm-x-1"),
            branch: "bead/x-1".to_owned(),
            chosen: false,
        }
    }

    fn seen(name: &str, minute: i64, status: AgentStatus) -> SeenSession {
        SeenSession {
            identity: identity(name, minute),
            bead: BEAD.to_owned(),
            owner: Some(COORDINATOR.to_owned()),
            status,
            in_tmux: true,
            ended_at: None,
            worktree: Some(tree()),
            is_review: false,
        }
    }

    /// The coordinator of [`Case`].
    fn coordinator() -> SeenSession {
        SeenSession {
            bead: String::new(),
            owner: None,
            worktree: None,
            ..seen(COORDINATOR, 0, AgentStatus::Idle)
        }
    }

    fn run() -> RunRecord {
        let dir = tempfile::tempdir().unwrap();
        let mut run = RunStore::new(dir.path()).create(new_run(), at(0)).unwrap();
        run.set_coordinator(identity(COORDINATOR, 0));
        run
    }

    fn new_run() -> NewRun {
        NewRun {
            mode: RunMode::Implement,
            source_run: None,
            goal: "Do it.".to_owned(),
            scope: RunScope {
                epic: None,
                beads: vec![BEAD.to_owned()],
                excluded: Vec::new(),
            },
            limits: RunLimits {
                max_workers: 1,
                max_attempts: 2,
            },
            coordinator: RunAgent::default(),
            worker: RunAgent::default(),
            claimant: CLAIMANT.to_owned(),
            project_root: PathBuf::from("/repo"),
            routing: None,
        }
    }

    /// The facts of one bead. The default is a worker that exited with a
    /// complete result.
    #[derive(Clone)]
    struct Case {
        run: RunRecord,
        entry: BeadEntry,
        bead: Option<Bead>,
        bd_fails: bool,
        sessions: Option<Vec<SeenSession>>,
        facts: Option<SessionFacts>,
        git: Option<GitFacts>,
        step_active: bool,
    }

    fn launched() -> Attempt {
        let kind = AttemptKind::Start;
        Attempt {
            session: Some(identity(WORKER, 2)),
            worktree: Some(tree().path),
            branch: Some(tree().branch),
            base_commit: Some(BASE.to_owned()),
            ..Attempt::new(1, kind, AttemptPhase::Launched, at(2))
        }
    }

    fn case() -> Case {
        let mut entry = BeadEntry::new(BeadState::Running, at(2));
        entry.attempts = 1;
        entry.session = Some(WORKER.to_owned());
        entry.sessions = vec![WORKER.to_owned()];
        entry.worktree = Some(tree().path);
        entry.branch = Some(tree().branch);
        entry.history = vec![launched()];
        let mut closed = bead(BEAD, "Title");
        closed.status = BeadStatus::Closed;
        closed.assignee = Some(CLAIMANT.to_owned());
        closed.updated_at = at(5);
        closed.closed_at = Some(at(5));
        let exited = AgentStatus::Exited { code: Some(0) };
        Case {
            run: run(),
            entry,
            bead: Some(closed),
            bd_fails: false,
            sessions: Some(vec![coordinator(), seen(WORKER, 2, exited)]),
            facts: Some(SessionFacts {
                identity: Some(identity(WORKER, 2)),
                status: Some(exited),
                result: ResultState::Present,
                result_at: Some(at(4)),
                worktree: Some(WorktreeCounts {
                    unmerged_commits: 1,
                    base: "main".to_owned(),
                    head: Some(DONE.to_owned()),
                    ..WorktreeCounts::default()
                }),
            }),
            git: Some(GitFacts {
                worktree: TreeFact::Present {
                    uncommitted: 0,
                    on_branch: true,
                },
                branch: BranchFact::Head {
                    commit: DONE.to_owned(),
                    base: Relation::Has { ahead: 1 },
                    result: Relation::NotAsked,
                },
            }),
            step_active: false,
        }
    }

    impl Case {
        fn report(&self) -> BeadReport {
            let mut run = self.run.clone();
            run.beads.insert(BEAD.to_owned(), self.entry.clone());
            bead_report(&BeadInput {
                run: &run,
                id: BEAD,
                entry: &self.entry,
                bead: match &self.bead {
                    _ if self.bd_fails => BeadFact::Unreadable,
                    None => BeadFact::Missing,
                    Some(bead) => BeadFact::Known(bead),
                },
                sessions: self.sessions.as_deref(),
                facts: self.facts.as_ref(),
                git: self.git.as_ref(),
                step_active: self.step_active,
            })
        }

        fn bead(&mut self) -> &mut Bead {
            self.bead.as_mut().unwrap()
        }

        fn worker(&mut self) -> &mut SeenSession {
            &mut self.sessions.as_mut().unwrap()[1]
        }

        fn status(&mut self, status: AgentStatus) {
            self.worker().status = status;
            self.facts.as_mut().unwrap().status = Some(status);
        }

        fn result(&mut self, result: ResultState) {
            self.facts.as_mut().unwrap().result = result;
        }

        fn files(&mut self, files: u32) {
            let facts = self.facts.as_mut().unwrap();
            facts.worktree.as_mut().unwrap().changed_files = files;
            self.git.as_mut().unwrap().worktree = TreeFact::Present {
                uncommitted: files,
                on_branch: true,
            };
        }

        fn relations(&mut self, new_base: Relation, new_result: Relation) {
            match &mut self.git.as_mut().unwrap().branch {
                BranchFact::Head { base, result, .. } => (*base, *result) = (new_base, new_result),
                other => panic!("{other:?}"),
            }
        }

        /// After a reboot, only the session record is left.
        fn reboot(&mut self) {
            self.status(AgentStatus::Exited { code: None });
            self.worker().in_tmux = false;
        }

        /// The worker did not close its bead, or a failed check opened it.
        fn not_closed(&mut self) {
            self.bead().status = BeadStatus::InProgress;
            self.bead().closed_at = None;
        }

        /// The bead is claimed and not closed, without a session.
        fn no_session(&mut self) {
            self.not_closed();
            self.sessions = Some(vec![coordinator()]);
            self.entry.session = None;
            self.entry.sessions.clear();
            self.entry.history.clear();
            self.facts = None;
            self.git = None;
        }

        fn interrupted(&mut self, phase: AttemptPhase) {
            self.no_session();
            let attempt = Attempt::new(1, AttemptKind::Start, phase, at(1));
            self.entry.history.push(attempt);
        }

        fn checked(&mut self, outcome: CheckOutcome) {
            let attempt = self.entry.history.last_mut().unwrap();
            attempt.check = Some(AttemptCheck { outcome, at: at(6) });
            attempt.result_commit = Some(DONE.to_owned());
            self.entry.state = BeadState::Failed;
            if outcome == CheckOutcome::Failed {
                self.not_closed();
            }
            self.relations(Relation::Has { ahead: 1 }, Relation::Has { ahead: 0 });
        }

        fn verified(&mut self) {
            self.checked(CheckOutcome::Passed);
            self.entry.state = BeadState::Verified;
            self.entry.commit = Some(DONE.to_owned());
        }
    }

    type Edit = fn(&mut Case);

    #[test]
    fn each_state_gives_its_finding_and_its_actions() {
        use Action::*;
        use InterruptedWorker as Who;
        let complete = Finding::Complete {
            commit: DONE.to_owned(),
        };
        let interrupted = |phase, worker| Finding::Interrupted { phase, worker };
        let session = || WORKER.to_owned();
        let table: Vec<(&str, Edit, Finding, Vec<Action>)> = vec![
            ("complete", |_| {}, complete.clone(), vec![Verify, Takeover]),
            (
                "idle and complete",
                |c| c.status(AgentStatus::Idle),
                complete.clone(),
                vec![Attach, Verify, Takeover],
            ),
            (
                "complete before a reboot",
                Case::reboot,
                complete,
                vec![Verify, Takeover],
            ),
            (
                "live",
                |c| c.status(AgentStatus::Running),
                Finding::Working,
                vec![Attach, Takeover],
            ),
            (
                "dialog",
                |c| c.status(AgentStatus::Waiting),
                Finding::Dialog,
                vec![Attach, Takeover],
            ),
            (
                "exited without a result",
                |c| {
                    c.not_closed();
                    c.result(ResultState::Missing);
                },
                Finding::Incomplete(WorkerOutcome::MissingResult),
                vec![Restart, Takeover],
            ),
            // A failed check opens the bead, and a restart is then possible.
            (
                "exited without a result and the bead is closed",
                |c| c.result(ResultState::Missing),
                Finding::Incomplete(WorkerOutcome::MissingResult),
                vec![Verify, Takeover],
            ),
            (
                "idle without a result",
                |c| {
                    c.status(AgentStatus::Idle);
                    c.result(ResultState::Missing);
                },
                Finding::Incomplete(WorkerOutcome::MissingResult),
                vec![Attach, Prompt, Takeover],
            ),
            (
                "the bead is not closed",
                |c| c.bead().status = BeadStatus::InProgress,
                Finding::Incomplete(WorkerOutcome::BeadNotClosed {
                    status: BeadStatus::InProgress,
                }),
                vec![Restart, Takeover],
            ),
            (
                "gone with commits",
                |c| {
                    c.reboot();
                    c.not_closed();
                    c.result(ResultState::Missing);
                },
                Finding::WorkerGone { has_work: true },
                vec![Restart, Takeover],
            ),
            (
                "gone with edits",
                |c| {
                    c.reboot();
                    c.not_closed();
                    c.result(ResultState::Missing);
                    c.files(2);
                    c.relations(Relation::Has { ahead: 0 }, Relation::NotAsked);
                },
                Finding::WorkerGone { has_work: true },
                vec![Restart, Takeover],
            ),
            (
                "gone without work",
                |c| {
                    c.reboot();
                    c.not_closed();
                    c.result(ResultState::Missing);
                    c.relations(Relation::Has { ahead: 0 }, Relation::NotAsked);
                },
                Finding::WorkerGone { has_work: false },
                vec![Restart, Takeover],
            ),
            (
                "removed",
                |c| {
                    c.not_closed();
                    c.sessions = Some(vec![coordinator()]);
                    c.facts = None;
                },
                Finding::WorkerGone { has_work: true },
                vec![Restart, Takeover],
            ),
            (
                "gone and all attempts are spent",
                |c| {
                    c.reboot();
                    c.not_closed();
                    c.result(ResultState::Missing);
                    c.entry.attempts = 2;
                },
                Finding::WorkerGone { has_work: true },
                vec![Takeover],
            ),
            (
                "gone in a paused run",
                |c| {
                    c.reboot();
                    c.not_closed();
                    c.result(ResultState::Missing);
                    c.run.state = RunState::Paused;
                },
                Finding::WorkerGone { has_work: true },
                vec![Takeover],
            ),
            (
                "gone in an ended run",
                |c| {
                    c.reboot();
                    c.not_closed();
                    c.result(ResultState::Missing);
                    c.run.state = RunState::HandedOff;
                },
                Finding::WorkerGone { has_work: true },
                vec![Inspect],
            ),
            (
                "interrupted claim",
                |c| c.interrupted(AttemptPhase::Claiming),
                interrupted(AttemptPhase::Claiming, Who::None),
                vec![Settle, Takeover],
            ),
            (
                "claimed without a launch",
                |c| c.interrupted(AttemptPhase::Claimed),
                interrupted(AttemptPhase::Claimed, Who::None),
                vec![Settle, Takeover],
            ),
            (
                "interrupted launch without a worker",
                |c| c.interrupted(AttemptPhase::Launching),
                interrupted(AttemptPhase::Launching, Who::None),
                vec![Settle, Takeover],
            ),
            (
                "interrupted launch with its worker",
                |c| {
                    c.interrupted(AttemptPhase::Launching);
                    let worker = seen(WORKER, 2, AgentStatus::Running);
                    c.sessions.as_mut().unwrap().push(worker);
                },
                interrupted(AttemptPhase::Launching, Who::Certain(identity(WORKER, 2))),
                vec![Attach, Adopt, Takeover],
            ),
            (
                "interrupted launch with a session of the operator",
                |c| {
                    c.interrupted(AttemptPhase::Launching);
                    let mut other = seen(WORKER, 2, AgentStatus::Running);
                    other.owner = None;
                    c.sessions.as_mut().unwrap().push(other);
                },
                interrupted(AttemptPhase::Launching, Who::Uncertain(vec![session()])),
                vec![Inspect, Takeover],
            ),
            (
                "interrupted launch with an older session",
                |c| {
                    c.interrupted(AttemptPhase::Launching);
                    let older = seen(WORKER, 0, AgentStatus::Running);
                    c.sessions.as_mut().unwrap().push(older);
                },
                interrupted(AttemptPhase::Launching, Who::Uncertain(vec![session()])),
                vec![Inspect, Takeover],
            ),
            (
                "interrupted retry",
                |c| {
                    c.status(AgentStatus::Idle);
                    let attempt = Attempt {
                        session: Some(identity(WORKER, 2)),
                        ..Attempt::new(2, AttemptKind::Retry, AttemptPhase::Prompting, at(7))
                    };
                    c.entry.history.push(attempt);
                },
                interrupted(AttemptPhase::Prompting, Who::Certain(identity(WORKER, 2))),
                vec![Attach, Settle, Takeover],
            ),
            (
                "a step of another process",
                |c| {
                    c.interrupted(AttemptPhase::Launching);
                    c.step_active = true;
                },
                Finding::InStep {
                    phase: AttemptPhase::Launching,
                },
                vec![],
            ),
            (
                "abandoned claim",
                Case::no_session,
                Finding::AbandonedClaim,
                vec![Settle, Takeover],
            ),
            (
                "failed launch",
                |c| {
                    c.no_session();
                    c.entry.state = BeadState::Failed;
                    c.bead().status = BeadStatus::Open;
                    c.bead().assignee = None;
                },
                Finding::LaunchFailed,
                vec![Dispatch, Takeover],
            ),
            (
                "claim of another person",
                |c| {
                    c.no_session();
                    c.bead().assignee = Some("alice".to_owned());
                },
                Finding::ClaimedByOther {
                    assignee: "alice".to_owned(),
                },
                vec![Inspect, Takeover],
            ),
            (
                "a session that the run did not start",
                |c| {
                    c.reboot();
                    let other = seen("bdm-x-1-2", 9, AgentStatus::Running);
                    c.sessions.as_mut().unwrap().push(other);
                },
                Finding::UnrecordedSession {
                    session: "bdm-x-1-2".to_owned(),
                },
                vec![Attach, Inspect, Takeover],
            ),
            (
                "reused name with a result and a closed bead",
                |c| {
                    c.worker().identity = identity(WORKER, 3);
                    c.facts.as_mut().unwrap().identity = Some(identity(WORKER, 3));
                },
                Finding::ReusedName { session: session() },
                vec![Inspect, Takeover],
            ),
            (
                "unknown identity",
                |c| c.entry.history.clear(),
                Finding::UnknownIdentity { session: session() },
                vec![Inspect, Takeover],
            ),
            (
                "stale result",
                |c| {
                    let attempt = Attempt {
                        session: Some(identity(WORKER, 2)),
                        ..Attempt::new(2, AttemptKind::Retry, AttemptPhase::Prompted, at(7))
                    };
                    c.entry.history.push(attempt);
                },
                Finding::StaleResult,
                vec![Verify, Takeover],
            ),
            (
                "missing worktree",
                |c| c.git.as_mut().unwrap().worktree = TreeFact::Missing,
                Finding::MissingWorktree,
                vec![Inspect, Takeover],
            ),
            (
                "dirty worktree after a complete result",
                |c| c.files(2),
                Finding::ManualEdit {
                    files: 2,
                    commits: 0,
                },
                vec![Inspect, Verify, Takeover],
            ),
            (
                "the base is not an ancestor",
                |c| c.relations(Relation::Lost, Relation::NotAsked),
                Finding::BranchChanged(BranchChange::BaseLost),
                vec![Inspect, Takeover],
            ),
            (
                "the branch is missing",
                |c| c.git.as_mut().unwrap().branch = BranchFact::Missing,
                Finding::BranchChanged(BranchChange::Missing),
                vec![Inspect, Takeover],
            ),
            (
                "another branch is checked out",
                |c| {
                    c.git.as_mut().unwrap().worktree = TreeFact::Present {
                        uncommitted: 0,
                        on_branch: false,
                    };
                },
                Finding::BranchChanged(BranchChange::NotCheckedOut),
                vec![Inspect, Takeover],
            ),
            (
                "failed check",
                |c| c.checked(CheckOutcome::Failed),
                Finding::CheckFailed,
                vec![Restart, Takeover],
            ),
            (
                "the result commit is not in the branch",
                |c| {
                    c.checked(CheckOutcome::Failed);
                    c.relations(Relation::Has { ahead: 1 }, Relation::Lost);
                },
                Finding::BranchChanged(BranchChange::ResultLost {
                    head: DONE.to_owned(),
                }),
                vec![Inspect, Takeover],
            ),
            (
                "commits after the check",
                |c| {
                    c.checked(CheckOutcome::Failed);
                    c.relations(Relation::Has { ahead: 3 }, Relation::Has { ahead: 2 });
                },
                Finding::ManualEdit {
                    files: 0,
                    commits: 2,
                },
                vec![Inspect, Restart, Takeover],
            ),
            ("verified", Case::verified, Finding::Verified, vec![]),
            (
                "verified and open again",
                |c| {
                    c.verified();
                    c.bead().status = BeadStatus::Open;
                },
                Finding::VerifiedChanged(VerifiedChange::NotClosed {
                    status: BeadStatus::Open,
                }),
                vec![Inspect],
            ),
            (
                "verified and changed in bd",
                |c| {
                    c.verified();
                    c.bead().updated_at = at(8);
                },
                Finding::VerifiedChanged(VerifiedChange::Bead),
                vec![Inspect],
            ),
            (
                "verified and a new head",
                |c| {
                    c.verified();
                    c.entry.commit = Some("0456def".to_owned());
                },
                Finding::VerifiedChanged(VerifiedChange::Head {
                    head: DONE.to_owned(),
                }),
                vec![Inspect],
            ),
            (
                "verified and edited",
                |c| {
                    c.verified();
                    c.files(1);
                },
                Finding::VerifiedChanged(VerifiedChange::Files { files: 1 }),
                vec![Inspect],
            ),
            (
                "verified and the branch is gone",
                |c| {
                    c.verified();
                    c.git.as_mut().unwrap().branch = BranchFact::Missing;
                },
                Finding::VerifiedChanged(VerifiedChange::BranchMissing),
                vec![Inspect],
            ),
            (
                "escalated",
                |c| c.entry.state = BeadState::Escalated,
                Finding::Escalated,
                vec![Takeover],
            ),
            (
                "manual",
                |c| {
                    c.entry.state = BeadState::Manual;
                    c.bd_fails = true;
                    c.sessions = None;
                },
                Finding::Manual,
                vec![],
            ),
            (
                "deleted bead",
                |c| c.bead = None,
                Finding::MissingBead,
                vec![Inspect],
            ),
        ];
        for (name, edit, finding, actions) in table {
            let mut case = case();
            edit(&mut case);
            let report = case.report();
            assert_eq!(report.finding, finding, "{name}");
            assert_eq!(report.actions, actions, "{name}");
        }
    }

    #[test]
    fn a_text_with_the_number_one_is_singular() {
        let text = |files, commits| Finding::ManualEdit { files, commits }.to_string();
        assert_eq!(
            text(1, 1),
            "the run did not record who made 1 new commit and the changes in 1 file that are not \
             committed"
        );
        assert_eq!(
            text(0, 2),
            "the run did not record who made 2 new commits and the changes in 0 files that are \
             not committed"
        );
        let files = Finding::VerifiedChanged(VerifiedChange::Files { files: 1 });
        assert_eq!(
            files.to_string(),
            "the worktree of the verified bead has 1 file with changes that are not committed"
        );
        assert_eq!(
            WorkerOutcome::Uncommitted { files: 1 }.to_string(),
            "the worktree has 1 file with changes that are not committed"
        );
        let spent = |attempts| HoldReason::AttemptsSpent { attempts }.to_string();
        assert_eq!(spent(1), "the bead had the only attempt of the run");
        assert_eq!(spent(2), "the bead had all 2 attempts of the run");
        let no_slot = |max_workers| HoldReason::NoSlot { max_workers }.to_string();
        assert_eq!(no_slot(1), "the only worker slot is in use");
        assert_eq!(no_slot(2), "all 2 worker slots are in use");
    }

    #[test]
    fn an_unreadable_fact_gives_unknown() {
        let table: Vec<(Edit, UnknownFact)> = vec![
            (|c| c.bd_fails = true, UnknownFact::Bead),
            (|c| c.sessions = None, UnknownFact::Sessions),
            (|c| c.facts = None, UnknownFact::Sessions),
            (
                |c| c.status(AgentStatus::Unknown),
                UnknownFact::SessionStatus,
            ),
            (|c| c.result(ResultState::Unsafe), UnknownFact::Result),
            (
                |c| c.facts.as_mut().unwrap().result_at = None,
                UnknownFact::Result,
            ),
            (
                |c| c.facts.as_mut().unwrap().worktree = None,
                UnknownFact::Worktree,
            ),
            (|c| c.git = None, UnknownFact::Worktree),
            (
                |c| c.git.as_mut().unwrap().worktree = TreeFact::Unreadable,
                UnknownFact::Worktree,
            ),
            (
                |c| c.git.as_mut().unwrap().branch = BranchFact::Unreadable,
                UnknownFact::Branch,
            ),
            (
                |c| c.relations(Relation::NotAsked, Relation::NotAsked),
                UnknownFact::BaseCommit,
            ),
            (
                |c| c.relations(Relation::Unreadable, Relation::NotAsked),
                UnknownFact::BaseCommit,
            ),
            (
                |c| {
                    c.checked(CheckOutcome::Failed);
                    c.relations(Relation::Has { ahead: 1 }, Relation::Unreadable);
                },
                UnknownFact::ResultCommit,
            ),
            // The branch changed between the two reads.
            (
                |c| {
                    let facts = c.facts.as_mut().unwrap();
                    facts.worktree.as_mut().unwrap().head = Some("0456def".to_owned());
                },
                UnknownFact::Branch,
            ),
            (
                |c| {
                    c.verified();
                    c.sessions = None;
                },
                UnknownFact::Sessions,
            ),
            (
                |c| {
                    c.verified();
                    c.git = Some(GitFacts::unreadable());
                },
                UnknownFact::Branch,
            ),
            (
                |c| {
                    c.verified();
                    c.git.as_mut().unwrap().worktree = TreeFact::Unreadable;
                },
                UnknownFact::Worktree,
            ),
            (
                |c| {
                    c.verified();
                    c.entry.commit = None;
                },
                UnknownFact::ResultCommit,
            ),
        ];
        for (row, (edit, fact)) in table.into_iter().enumerate() {
            let mut case = case();
            edit(&mut case);
            assert_eq!(case.report().finding, Finding::Unknown(fact), "row {row}");
        }
    }

    #[test]
    fn the_coordinator_has_one_finding() {
        use Action::*;
        type EditRun = fn(&mut RunRecord, &mut SeenSession);
        let table: Vec<(EditRun, CoordinatorFinding, Vec<Action>)> = vec![
            (
                |_, _| {},
                CoordinatorFinding::Live(AgentStatus::Idle),
                vec![Attach, Handoff],
            ),
            (
                |run, _| run.state = RunState::Paused,
                CoordinatorFinding::Live(AgentStatus::Idle),
                vec![Attach, Resume, Handoff],
            ),
            (
                |_, session| session.status = AgentStatus::Waiting,
                CoordinatorFinding::Dialog,
                vec![Attach, Handoff],
            ),
            (
                |_, session| session.status = AgentStatus::Exited { code: Some(1) },
                CoordinatorFinding::Exited,
                vec![ReplaceCoordinator, Handoff],
            ),
            (
                |_, session| session.in_tmux = false,
                CoordinatorFinding::Gone,
                vec![ReplaceCoordinator, Handoff],
            ),
            (
                |_, session| session.identity.name = "bdm-other".to_owned(),
                CoordinatorFinding::Gone,
                vec![ReplaceCoordinator, Handoff],
            ),
            (
                |_, session| session.identity.started_at = Some(at(1)),
                CoordinatorFinding::ReusedName,
                vec![ReplaceCoordinator, Handoff],
            ),
            (
                |run, _| run.coordinator_start = None,
                CoordinatorFinding::UnknownIdentity,
                vec![Attach, Inspect, Handoff],
            ),
            (
                |run, session| {
                    run.coordinator_start = None;
                    session.status = AgentStatus::Exited { code: None };
                },
                CoordinatorFinding::Gone,
                vec![ReplaceCoordinator, Handoff],
            ),
            // The session started before the run, so it is not the
            // coordinator of a record of version 1.
            (
                |run, session| {
                    run.coordinator_start = None;
                    session.identity.started_at = Some(at(-1));
                },
                CoordinatorFinding::ReusedName,
                vec![ReplaceCoordinator, Handoff],
            ),
            (
                |run, _| run.coordinator_intent = Some(at(4)),
                CoordinatorFinding::Live(AgentStatus::Idle),
                vec![Attach, Handoff],
            ),
            (
                |run, session| {
                    run.coordinator_intent = Some(at(4));
                    session.in_tmux = false;
                },
                CoordinatorFinding::Interrupted { sessions: vec![] },
                vec![ReplaceCoordinator, Handoff],
            ),
            (
                |run, session| {
                    run.coordinator_intent = Some(at(4));
                    session.identity = identity("bdm-root-repo-2", 5);
                },
                CoordinatorFinding::Interrupted {
                    sessions: vec!["bdm-root-repo-2".to_owned()],
                },
                vec![Inspect, Handoff],
            ),
            (
                |run, session| {
                    run.coordinator_session = None;
                    session.identity = identity("bdm-root-repo-2", 5);
                },
                CoordinatorFinding::Interrupted {
                    sessions: vec!["bdm-root-repo-2".to_owned()],
                },
                vec![Inspect, Handoff],
            ),
            // A worker, a review and an older session are not a coordinator.
            (
                |run, session| {
                    run.coordinator_intent = Some(at(4));
                    session.identity = identity("bdm-review", 5);
                    session.is_review = true;
                },
                CoordinatorFinding::Interrupted { sessions: vec![] },
                vec![ReplaceCoordinator, Handoff],
            ),
            (
                |run, session| {
                    run.coordinator_intent = Some(at(4));
                    session.identity = identity("bdm-root-repo-2", 3);
                },
                CoordinatorFinding::Interrupted { sessions: vec![] },
                vec![ReplaceCoordinator, Handoff],
            ),
            (
                |run, session| {
                    run.coordinator_session = None;
                    session.identity.started_at = Some(at(-1));
                },
                CoordinatorFinding::NotStarted,
                vec![ReplaceCoordinator, Handoff],
            ),
            (
                |run, _| run.state = RunState::HandedOff,
                CoordinatorFinding::HandedOff,
                vec![],
            ),
        ];
        for (row, (edit, finding, actions)) in table.into_iter().enumerate() {
            let (mut run, mut session) = (run(), coordinator());
            edit(&mut run, &mut session);
            let found = classify_coordinator(&run, Some(&[session]), false);
            assert_eq!(found, finding, "row {row}");
            assert_eq!(coordinator_actions(&run, &found), actions, "row {row}");
        }
        let found = classify_coordinator(&run(), None, false);
        assert_eq!(found, CoordinatorFinding::Unknown);

        let mut starting = run();
        starting.coordinator_intent = Some(at(4));
        let found = classify_coordinator(&starting, Some(&[]), true);
        assert_eq!(found, CoordinatorFinding::InStep);
        assert_eq!(coordinator_actions(&starting, &found), [Handoff]);
    }

    /// A machine that only gives facts. Each action is an error of the test.
    struct ReadHost {
        sessions: Option<Vec<SeenSession>>,
        facts: HashMap<String, SessionFacts>,
        /// The repository of the git facts. `None`: the facts of [`case`].
        repo: Option<PathBuf>,
        /// The queries of each read of git.
        queries: Mutex<Vec<Vec<GitQuery>>>,
    }

    impl WorkerHost for ReadHost {
        fn now(&self) -> DateTime<Utc> {
            at(60)
        }

        async fn live_sessions(&self) -> std::collections::BTreeMap<String, String> {
            panic!("the reconcile step selects no bead")
        }

        async fn route_facts(
            &self,
            run: &RunRecord,
            _: &[crate::routing::Task],
        ) -> std::result::Result<crate::delegate::RouteFacts, String> {
            panic!("a profile for {}", run.id)
        }

        async fn start_point(
            &self,
            bead: &str,
            _after: &[Prerequisite],
        ) -> std::result::Result<StartPoint, StartPointError> {
            panic!("a start point for {bead}")
        }

        async fn check_blockers(&self, bead: &DependentBead) -> BlockerCheck {
            panic!("the blockers of {}", bead.manual.bead)
        }

        async fn check_old_branch(&self, _: &str, _: &[Prerequisite]) -> Option<String> {
            None
        }

        async fn launch(
            &self,
            request: WorkerRequest<'_>,
        ) -> std::result::Result<Launched, String> {
            panic!("a launch for {}", request.bead.id)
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
            let facts = self.facts.get(session).cloned();
            facts.unwrap_or_else(SessionFacts::unknown)
        }

        async fn sessions(&self) -> Option<Vec<SeenSession>> {
            self.sessions.clone()
        }

        async fn git_facts(&self, queries: &[GitQuery]) -> Vec<GitFacts> {
            self.queries.lock().unwrap().push(queries.to_vec());
            match &self.repo {
                Some(repo) => read_git_facts(repo, queries).await,
                None => vec![case().git.unwrap(); queries.len()],
            }
        }

        async fn send(&self, session: &str, _text: &str) -> std::result::Result<(), String> {
            panic!("a prompt for {session}")
        }
    }

    struct World {
        dir: tempfile::TempDir,
        store: RunStore,
        beads: FakeBeadsClient,
        host: ReadHost,
        id: String,
    }

    impl World {
        /// The run of `case` in a store, and its facts on the machine.
        fn new(case: Case) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let store = RunStore::new(dir.path().join("runs"));
            let id = store.create(new_run(), at(0)).unwrap().id;
            let entry = case.entry;
            store
                .update(&id, at(2), |run| {
                    run.set_coordinator(identity(COORDINATOR, 0));
                    run.beads.insert(BEAD.to_owned(), entry);
                    Ok(())
                })
                .unwrap();
            let facts = case.facts.map(|facts| (WORKER.to_owned(), facts));
            World {
                store,
                beads: FakeBeadsClient::with_beads(case.bead.into_iter().collect()),
                host: ReadHost {
                    sessions: case.sessions,
                    facts: facts.into_iter().collect(),
                    repo: None,
                    queries: Mutex::default(),
                },
                id,
                dir,
            }
        }

        fn change(&self, change: impl FnOnce(&mut RunRecord)) {
            let changed = self.store.update(&self.id, at(3), |run| {
                change(run);
                Ok(())
            });
            changed.unwrap();
        }

        async fn reconcile(&self) -> Reconciliation {
            let steps = Steps {
                store: &self.store,
                beads: &self.beads,
                host: &self.host,
                caller: &StepCaller::Operator,
            };
            steps.reconcile(&self.id).await.unwrap()
        }

        async fn finding(&self) -> Finding {
            self.reconcile().await.beads.remove(0).finding
        }

        /// The path and the content of each file of the run.
        fn files(&self) -> Vec<(PathBuf, Vec<u8>)> {
            let dir = self.store.run_dir(&self.id).unwrap();
            let entries = std::fs::read_dir(dir).unwrap();
            let paths = entries.map(|entry| entry.unwrap().path());
            let mut files: Vec<_> = paths
                .map(|path| (path.clone(), std::fs::read(&path).unwrap()))
                .collect();
            files.sort();
            files
        }
    }

    fn complete() -> Finding {
        Finding::Complete {
            commit: DONE.to_owned(),
        }
    }

    #[tokio::test]
    async fn the_reconcile_step_changes_nothing() {
        let mut dead = case();
        dead.interrupted(AttemptPhase::Launching);
        for case in [case(), dead] {
            let world = World::new(case);
            let before = (
                world.files(),
                world.beads.list_all().await.unwrap(),
                world.host.sessions.clone(),
            );
            let first = world.reconcile().await;
            assert_eq!(first, world.reconcile().await);
            let after = (
                world.files(),
                world.beads.list_all().await.unwrap(),
                world.host.sessions.clone(),
            );
            assert_eq!(after, before);
            assert_eq!(first.run.last_visit, None);
            for op in [
                FakeOp::Claim,
                FakeOp::ClaimUnassigned,
                FakeOp::SetStatus,
                FakeOp::SetInProgress,
                FakeOp::Edit,
                FakeOp::Close,
                FakeOp::Reopen,
                FakeOp::Create,
                FakeOp::AddDependency,
            ] {
                assert_eq!(world.beads.calls(op), 0, "{op:?}");
            }
        }
    }

    #[tokio::test]
    async fn a_deliver_run_has_no_comparison() {
        let world = World::new(case());
        world.change(|run| run.mode = RunMode::Deliver);
        let before = world.files();
        let steps = Steps {
            store: &world.store,
            beads: &world.beads,
            host: &world.host,
            caller: &StepCaller::Operator,
        };
        let lock = world.store.lock_steps(&world.id).unwrap();
        for result in [
            steps.reconcile_locked(&world.id, &lock).await,
            steps.reconcile(&world.id).await,
        ] {
            let error = result.unwrap_err();
            assert!(
                matches!(&error, DelegateError::DeliverRecovery { id } if *id == world.id),
                "{error:?}"
            );
            assert!(error.to_string().contains("cannot recover a deliver run"));
        }
        drop(lock);
        let after = world.files();
        let record = |files: &[(PathBuf, Vec<u8>)]| {
            let found = files.iter().find(|(path, _)| path.ends_with("run.json"));
            found.unwrap().1.clone()
        };
        assert_eq!(record(&after), record(&before));
        assert_eq!(world.beads.calls(FakeOp::ListAll), 0);
    }

    #[tokio::test]
    async fn a_reused_name_gives_no_fact_to_the_run() {
        let mut reused = case();
        reused.worker().identity = identity(WORKER, 3);
        reused.facts.as_mut().unwrap().identity = Some(identity(WORKER, 3));
        let world = World::new(reused);
        let result = world.reconcile().await;
        let report = &result.beads[0];
        assert_eq!(report.finding.name(), "reused_name");
        assert_eq!((&report.worker, &report.git), (&None, &None));
        assert!(world.host.queries.lock().unwrap().is_empty());
        assert!(result.summary.completed.is_empty() && result.summary.active.is_empty());
        assert_eq!(result.summary.blockers[0].bead, BEAD);
    }

    #[tokio::test]
    async fn unreadable_bd_and_sessions_give_unknown() {
        let world = World::new(case());
        let error = BeadsError::Unsupported("read".to_owned());
        world.beads.fail_next(FakeOp::ListAll, error);
        let result = world.reconcile().await;
        let finding = &result.beads[0].finding;
        assert_eq!(finding, &Finding::Unknown(UnknownFact::Bead));
        assert_eq!(result.summary.questions, None);

        let mut world = World::new(case());
        world.host.sessions = None;
        let result = world.reconcile().await;
        let finding = &result.beads[0].finding;
        assert_eq!(finding, &Finding::Unknown(UnknownFact::Sessions));
        assert_eq!(result.coordinator.finding, CoordinatorFinding::Unknown);
    }

    #[tokio::test]
    async fn a_step_that_runs_now_is_not_an_interrupted_step() {
        let mut case = case();
        case.interrupted(AttemptPhase::Launching);
        let world = World::new(case);
        assert_eq!(world.finding().await.name(), "interrupted");
        let lock = world.store.lock_steps(&world.id).unwrap();
        let result = world.reconcile().await;
        assert!(result.step_active);
        assert_eq!(result.beads[0].finding.name(), "in_step");
        // The holder of the lock sees the interrupted step.
        let steps = Steps {
            store: &world.store,
            beads: &world.beads,
            host: &world.host,
            caller: &StepCaller::Operator,
        };
        let held = steps.reconcile_locked(&world.id, &lock).await.unwrap();
        assert_eq!(held.beads[0].finding.name(), "interrupted");
        drop(lock);
        assert_eq!(world.finding().await.name(), "interrupted");
    }

    #[tokio::test]
    async fn the_reads_do_not_grow_with_the_run() {
        let world = World::new(case());
        world.change(|run| {
            let entry = run.beads[BEAD].clone();
            for n in 2..40 {
                run.beads.insert(format!("x-{n}"), entry.clone());
            }
        });
        let result = world.reconcile().await;
        assert_eq!(result.beads.len(), 39);
        assert_eq!(world.beads.calls(FakeOp::ListAll), 1);
        assert_eq!(world.beads.calls(FakeOp::Show), 0);
        let queries = world.host.queries.lock().unwrap();
        assert_eq!(queries.len(), 1);
        // The state of a session worktree is known, so git reads no status.
        assert!(queries[0].iter().all(|query| query.counts.is_some()));
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.email=test@example.com", "-c", "user.name=test"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "git {args:?}: {stderr}");
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    fn commit(dir: &Path, name: &str) -> String {
        std::fs::write(dir.join(name), name).unwrap();
        git(dir, &["add", name]);
        git(dir, &["commit", "-q", "-m", name]);
        git(dir, &["rev-parse", "HEAD"])
    }

    #[tokio::test]
    async fn the_work_of_a_removed_session_comes_from_the_repository() {
        let mut gone = case();
        gone.sessions = Some(vec![coordinator()]);
        gone.facts = None;
        let mut world = World::new(gone);
        let (root, tree) = (world.dir.path().join("repo"), world.dir.path().join("tree"));
        std::fs::create_dir_all(&root).unwrap();
        git(&root, &["init", "-q", "-b", "main"]);
        let base = commit(&root, "README.md");
        let path = tree.to_str().unwrap();
        git(&root, &["worktree", "add", "-q", "-b", "bead/x-1", path]);
        world.host.repo = Some(root);
        world.change(|run| {
            let entry = run.beads.get_mut(BEAD).unwrap();
            entry.worktree = Some(tree.clone());
            entry.history[0].base_commit = Some(base);
        });
        let gone = |has_work| Finding::WorkerGone { has_work };
        assert_eq!(world.finding().await, gone(false));
        std::fs::write(tree.join("README.md"), "edit").unwrap();
        assert_eq!(world.finding().await, gone(true));
        git(&tree, &["checkout", "-q", "README.md"]);
        let first = commit(&tree, "work");
        assert_eq!(world.finding().await, gone(true));

        // After a verify, a new commit is a change.
        world.change(|run| {
            let entry = run.beads.get_mut(BEAD).unwrap();
            entry.state = BeadState::Verified;
            entry.commit = Some(first);
            entry.updated_at = at(6);
        });
        assert_eq!(world.finding().await, Finding::Verified);
        let head = commit(&tree, "more");
        let changed = Finding::VerifiedChanged(VerifiedChange::Head { head });
        assert_eq!(world.finding().await, changed);

        world.change(|run| run.beads.get_mut(BEAD).unwrap().state = BeadState::Running);
        std::fs::remove_dir_all(&tree).unwrap();
        assert_eq!(world.finding().await, Finding::MissingWorktree);
    }

    /// A decision record on the bead [`BEAD`].
    fn question(id: &str, minute: i64, data: &serde_json::Value) -> Bead {
        let mut record = bead(id, &format!("Question {id}"));
        record.issue_type = ISSUE_TYPE.to_owned();
        record.labels = vec![LABEL.to_owned()];
        record.created_at = at(minute);
        record.updated_at = at(minute);
        record
            .metadata
            .insert(METADATA_KEY.to_owned(), data.to_string());
        record
    }

    #[tokio::test]
    async fn the_summary_has_the_questions_of_the_run() {
        use serde_json::json;
        let world = World::new(case());
        let mut beads = world.beads.list_all().await.unwrap();
        let mut answered = question("q-3", 5, &json!({"v": 1, "session": WORKER}));
        answered.status = BeadStatus::Closed;
        answered.closed_at = Some(at(8));
        let mut done = question("q-4", 5, &json!({"v": 1, "run": world.id}));
        done.status = BeadStatus::Closed;
        done.assignee = Some(WORKER.to_owned());
        beads.extend([
            question("q-1", 4, &json!({"v": 1, "run": world.id, "target": BEAD})),
            // The worker could not write its reference.
            question("q-2", 5, &json!({"v": 1, "session": WORKER})),
            answered,
            done,
            question("q-5", 5, &json!({"v": 1, "run": "run-ffffffff"})),
            // A session with this name asked before the worker started.
            question("q-6", 1, &json!({"v": 1, "session": WORKER})),
            question("q-7", 5, &json!({"v": 1})),
        ]);
        world.beads.set_beads(beads);
        world.change(|run| {
            run.decisions = ["q-7", "q-8"]
                .map(|id| DecisionRef {
                    record: id.to_owned(),
                    bead: None,
                    asked_at: at(5),
                })
                .to_vec();
        });
        let result = world.reconcile().await;
        let questions = result.summary.questions.unwrap();
        let found: Vec<_> = questions
            .iter()
            .map(|q| (q.record.as_str(), q.state))
            .collect();
        assert_eq!(
            found,
            [
                ("q-1", QuestionState::Open),
                ("q-2", QuestionState::Open),
                ("q-3", QuestionState::AnswerWaits),
                ("q-7", QuestionState::Open),
                ("q-8", QuestionState::Missing),
            ]
        );
        assert_eq!(questions[0].bead.as_deref(), Some(BEAD));
    }

    #[tokio::test]
    async fn the_summary_sorts_the_beads_and_shows_only_new_changes() {
        let world = World::new(case());
        let result = world.reconcile().await;
        assert_eq!(result.beads[0].finding, complete());
        assert_eq!(result.summary.unresolved, [BEAD]);
        assert!(result.summary.completed.is_empty() && result.summary.blockers.is_empty());
        let kinds: Vec<&str> = result
            .summary
            .changes
            .iter()
            .map(|change| change.kind.name())
            .collect();
        assert_eq!(
            kinds,
            [
                "run_started",
                "coordinator_started",
                "launched",
                "bead_closed"
            ]
        );

        world.change(|run| run.last_visit = Some(at(4)));
        let result = world.reconcile().await;
        let closed = Change {
            at: at(5),
            bead: Some(BEAD.to_owned()),
            kind: ChangeKind::BeadClosed,
        };
        assert_eq!(result.summary.changes, [closed]);

        // A visit at the time of the read leaves no old change.
        world.store.record_visit(&world.id, result.read_at).unwrap();
        assert!(world.reconcile().await.summary.changes.is_empty());

        world.change(|run| {
            let entry = run.beads.get_mut(BEAD).unwrap();
            entry.state = BeadState::Escalated;
            entry.note = Some("Which format?".to_owned());
            let manual = BeadEntry::new(BeadState::Manual, at(3));
            run.beads.insert("x-2".to_owned(), manual);
            let mut verified = case();
            verified.verified();
            run.beads.insert("x-3".to_owned(), verified.entry);
        });
        let mut beads = world.beads.list_all().await.unwrap();
        let mut third = beads[0].clone();
        third.id = BeadId::new("x-3");
        beads.push(third);
        world.beads.set_beads(beads);
        let summary = world.reconcile().await.summary;
        let blocker = Blocker {
            bead: BEAD.to_owned(),
            reason: "Which format?".to_owned(),
        };
        assert_eq!(summary.blockers, [blocker]);
        assert_eq!(summary.manual, ["x-2"]);
        assert_eq!(summary.completed, ["x-3"]);
        assert!(summary.unresolved.is_empty());
    }
}

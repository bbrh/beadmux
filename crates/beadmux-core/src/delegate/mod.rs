//! Delegated runs (ARCHITECTURE 8.21).
//!
//! A delegated run is an opt-in run in which a project agent, the
//! coordinator, plans work or supervises the implementation for the
//! operator. A run starts only on a command of the operator. Without a run,
//! nothing in this module has an effect, so the manual workflow does not
//! change.
//!
//! The terms:
//!
//! - Coordinator: the project session of a run (8.12).
//! - Worker: a helper session (8.20) that the run starts on one bead, in
//!   its own worktree.
//! - Run record: the file `run.json` of a run ([`run`]). It holds the
//!   approved scope, the run limits and the state of each bead that the run
//!   touched. Beads keeps the task state.
//! - Claimant: the one `bd` actor that claims the beads of a run.
//!
//! There is no daemon. Each step reads the run record, `bd`, tmux and git,
//! does its work and ends.

pub mod deliver;
pub mod dispatch;
pub mod handoff;
pub mod outcome;
pub mod prompt;
pub mod proposal;
pub mod run;
pub mod select;
pub mod start_point;
mod text;

use std::path::PathBuf;

use beadmux_beads::BeadsError;

use crate::error::CoreError;

pub use dispatch::{
    Checks, DispatchReport, Launched, NotStarted, RetryReport, RunStatus, Started, Steps,
    VerifyReport, WorkerHost, WorkerRequest, WorkerStatus, handoff, pause, resume,
};
pub use handoff::{one_line, report};
pub use outcome::{ResultState, SessionFacts, WorkerFacts, WorkerOutcome, classify};
pub use prompt::{
    GOAL_LIMIT, MAX_SCOPE_BEADS, brief, check_goal, default_goal, first_prompt, scope_text,
    write_brief,
};
pub use proposal::{
    ApplyPlan, ApplyReport, DepTarget, MAX_PROPOSAL_BYTES, PROPOSAL_EXAMPLE, PlanAction, PlanItem,
    PlannedDep, Proposal, ProposedBead, Question, Reused, apply, check_plan_mode, plan, preview,
    propose, read_proposal,
};
pub use run::{
    BRIEF_FILE, BeadEntry, BeadState, NewRun, PROPOSAL_FILE, RUN_VERSION, RunAgent, RunLimits,
    RunMode, RunRecord, RunScope, RunState, RunStore, StepLock, is_valid_run_id,
};

pub use select::{
    AREA_PREFIX, Held, HoldReason, Prerequisite, SelectInput, Selection, Start, scope_beads, select,
};
pub use start_point::{StartPoint, StartPointError, check_worker_start, prepare_start_point};

/// An error of a delegated run.
#[derive(Debug, thiserror::Error)]
pub enum DelegateError {
    /// An error of the core, for example a file error.
    #[error(transparent)]
    Core(#[from] CoreError),
    /// An error of the beads client.
    #[error(transparent)]
    Beads(#[from] BeadsError),
    /// The text is not a run id.
    #[error("{0:?} is not a run id. A run id is `run-` and 8 hexadecimal characters")]
    InvalidRunId(String),
    /// The project has no run with this id.
    #[error("no delegated run {0}. Run `bdm delegate status` to see the runs")]
    UnknownRun(String),
    /// The project has no run that is not ended.
    #[error("this project has no delegated run that is not ended")]
    NoOpenRun,
    /// A new run cannot start, because a run of the project is not ended.
    #[error("the delegated run {id} is not ended. End it with `bdm delegate handoff` first")]
    RunOpen {
        /// The id of the run that is not ended.
        id: String,
    },
    /// The step needs an implement run, and the run is a plan run.
    #[error("the delegated run {id} is a plan run. A plan run starts no worker")]
    PlanRun {
        /// The run id.
        id: String,
    },
    /// The step needs a plan run or an implement run.
    #[error(
        "the delegated run {id} is a deliver run. It delivers verified beads, so this step does \
         not apply to it"
    )]
    DeliverRun {
        /// The run id.
        id: String,
    },
    /// The step needs a deliver run.
    #[error("the delegated run {id} is not a deliver run")]
    NotDeliverRun {
        /// The run id.
        id: String,
    },
    /// The deliver run has no proposal record.
    #[error("the delegated run {id} has no proposal record")]
    NoProposal {
        /// The run id.
        id: String,
    },
    /// The deliver run has a proposal record already.
    #[error("the delegated run {id} has a proposal record already")]
    ProposalExists {
        /// The run id.
        id: String,
    },
    /// The step needs an active run, and the operator paused the run.
    #[error(
        "the delegated run {id} is paused. The operator continues it with `bdm delegate resume`"
    )]
    RunPaused {
        /// The run id.
        id: String,
    },
    /// The run is ended.
    #[error("the delegated run {id} is ended")]
    RunEnded {
        /// The run id.
        id: String,
    },
    /// The operator did not approve the bead for the run.
    #[error("the bead {bead} is not in the scope of the delegated run")]
    OutOfScope {
        /// The bead id.
        bead: String,
    },
    /// The run did not start a worker on the bead.
    #[error("the delegated run has no entry for the bead {bead}")]
    NotInRun {
        /// The bead id.
        bead: String,
    },
    /// The state of the bead in the run does not permit the step.
    #[error("cannot {step} the bead {bead}: its state in the delegated run is {}", state.as_str())]
    WrongState {
        /// The bead id.
        bead: String,
        /// The state of the bead in the run.
        state: BeadState,
        /// The step, for example `verify`.
        step: &'static str,
    },
    /// The facts of `bdm` do not agree with a check that passed.
    #[error("the bead {bead} is not ready for a check that passed: {outcome}")]
    NotReady {
        /// The bead id.
        bead: String,
        /// The outcome of the worker, as text.
        outcome: String,
    },
    /// The session branch is not at the commit that the coordinator
    /// examined, for example because it got a commit after the check.
    #[error(
        "the branch of the bead {bead} is at the commit {head}, not at the commit {reviewed} of \
         the check. Examine the commit {head}, then record the check with its full id"
    )]
    CommitChanged {
        /// The bead id.
        bead: String,
        /// The commit that the coordinator gave.
        reviewed: String,
        /// The head commit of the session branch.
        head: String,
    },
    /// The bead has no worker session, for example after a failed launch.
    #[error("the bead {bead} has no worker session. A dispatch starts a new worker")]
    NoWorker {
        /// The bead id.
        bead: String,
    },
    /// A follow-up prompt needs an idle worker.
    #[error("the worker session {session} is not idle (status {status}), so it gets no prompt")]
    WorkerNotIdle {
        /// The worker session.
        session: String,
        /// The status of the session.
        status: String,
    },
    /// The follow-up prompt did not get to the worker.
    #[error("cannot send the prompt to the worker session {session}: {reason}")]
    Send {
        /// The worker session.
        session: String,
        /// The cause.
        reason: String,
    },
    /// The goal of a run is not usable.
    #[error("{0}")]
    InvalidGoal(String),
    /// The step needs a plan run, and the run is an implement run.
    #[error("the delegated run {id} is an implement run. Only a plan run has a proposal")]
    NotPlanRun {
        /// The run id.
        id: String,
    },
    /// The proposal of a plan run has problems. `bdm` wrote no bead.
    #[error("the proposal is not valid:{}", problem_lines(problems))]
    InvalidProposal {
        /// The problems, one text for each.
        problems: Vec<String>,
    },
    /// A newer `bdm` wrote the record of a run or of a proposal.
    #[error(
        "{}: the record has the version {found}, but this bdm supports the versions to {supported}",
        path.display()
    )]
    UnsupportedVersion {
        /// The record file.
        path: PathBuf,
        /// The version in the file.
        found: u32,
        /// The newest version that this program reads.
        supported: u32,
    },
}

/// The problems of a proposal, each on a line of its own.
fn problem_lines(problems: &[String]) -> String {
    problems
        .iter()
        .map(|problem| format!("\n- {problem}"))
        .collect()
}

/// The result of a function of a delegated run.
pub type Result<T> = std::result::Result<T, DelegateError>;

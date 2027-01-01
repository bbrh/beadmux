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

mod blockers;
pub mod caller;
pub mod deliver;
pub mod dispatch;
pub mod git_facts;
pub mod handoff;
pub mod outcome;
pub mod preset;
pub mod prompt;
pub mod proposal;
pub mod reconcile;
pub mod recover;
pub mod route;
pub mod run;
pub mod select;
pub mod start_point;
pub(crate) mod text;

#[cfg(test)]
mod faults;
#[cfg(test)]
pub(crate) mod fixture;

use std::path::PathBuf;

use beadmux_beads::BeadsError;

use crate::error::CoreError;
use crate::pull_request::PullRequestError;

use deliver::NotReadyReason;

pub use caller::StepCaller;
pub use dispatch::{
    AdoptRequest, Checks, DispatchReport, NotStarted, RestartError, RestartRequest, RetryReport,
    RunStatus, Started, Steps, VerifyReport, WorkerHost, WorkerRequest, WorkerStatus, handoff,
    pause, resume,
};
pub use git_facts::{BranchFact, GitFacts, GitQuery, Relation, TreeFact, read_git_facts};
pub use handoff::{one_line, report};
pub use outcome::{ResultState, SessionFacts, WorkerFacts, WorkerOutcome, classify};
pub use preset::Preset;
pub use prompt::{
    GOAL_LIMIT, MAX_SCOPE_BEADS, brief, check_goal, default_goal, first_prompt, scope_text,
    write_brief,
};
pub use proposal::{
    ApplyPlan, ApplyReport, DepTarget, MAX_PROPOSAL_BYTES, PROPOSAL_EXAMPLE, PlanAction, PlanItem,
    PlannedDep, Proposal, ProposedBead, Question, Reused, apply, check_plan_mode, plan, preview,
    propose, read_proposal,
};
pub use reconcile::{
    Action, BeadFact, BeadInput, BeadReport, Blocker, BranchChange, Change, ChangeKind,
    CoordinatorFinding, CoordinatorReport, Finding, InterruptedWorker, PendingQuestion,
    QuestionState, Reconciliation, RunSummary, SeenSession, UnknownFact, VerifiedChange,
    classify_bead, classify_coordinator, summarize,
};
pub use recover::Settled;
pub use route::{
    Classification, Route, RouteCode, RouteFacts, Tasks, policy_lines, rejected_text, reset_text,
};
pub use run::{
    Attempt, AttemptCheck, AttemptKind, AttemptPhase, BRIEF_FILE, BeadEntry, BeadState,
    BranchRelease, CheckOutcome, DecisionRef, EXCLUDING_RUN_VERSION, Escalation, Launched, NewRun,
    PROPOSAL_FILE, ROUTED_RUN_VERSION, RUN_VERSION, RunAgent, RunLimits, RunMode, RunRecord,
    RunScope, RunState, RunStore, SessionIdentity, StepLock, is_valid_run_id,
};

pub use blockers::{check_blockers, unknown_blockers};
pub use select::{
    AREA_PREFIX, BlockerCheck, DependentBead, Held, HoldReason, HostMerge, ManualBlocker,
    ManualBlockers, OpenBlocker, Prerequisite, SelectInput, Selection, SeparateWork, Start,
    UnmergedBranch, UnmergedWork, VerifiedBlocker, dependent_beads, free_beads, scope_beads,
    select,
};
pub use start_point::{
    HostMerges, StartPoint, StartPointError, check_adopted_start, check_old_branch,
    check_worker_start, has_session_branch, prepare_start_point,
};
pub use text::{counted, limits_text};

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
    /// The record has the version of a routed run and no policy.
    #[error(
        "the record of the delegated run {id} does not have the approved profiles of its workers. \
         bdm does not use another agent for them"
    )]
    NoPolicy {
        /// The run id.
        id: String,
    },
    /// The record has the version of a run with excluded beads and names none.
    #[error(
        "the record of the delegated run {id} does not have the excluded beads. bdm does not \
         start work that the operator possibly excluded"
    )]
    NoExclusions {
        /// The run id.
        id: String,
    },
    /// Only a routed run has a use for a classification.
    #[error(
        "the delegated run {id} has one fixed choice for all workers, so `--task` has no use. \
         Nothing started. Only the operator can select a profile for each bead, at the start of a \
         run"
    )]
    NotRouted {
        /// The run id.
        id: String,
    },
    /// A classification of a bead that the dispatch does not examine.
    #[error(
        "the bead {} of `--task` is not a bead of this dispatch. Nothing started. Give a bead \
         of the scope, and when you name the beads to start, name it too",
        text::printable(bead)
    )]
    TaskWithoutBead {
        /// The bead id.
        bead: String,
    },
    /// The host cannot read what the choice of a profile needs.
    #[error("bdm cannot select a profile for the workers, and nothing started: {}", text::printable(.0))]
    RouteFacts(String),
    /// The step needs an implement run, and the run is a plan run.
    #[error("the delegated run {id} is a plan run. A plan run starts no worker")]
    PlanRun {
        /// The run id.
        id: String,
    },
    /// The step needs a plan run or an implement run.
    #[error(
        "the delegated run {id} is a deliver run, which does not have this step. `bdm delegate \
         status` shows its next steps"
    )]
    DeliverRun {
        /// The run id.
        id: String,
    },
    /// The run is a deliver run, which has no recovery for now (bdd-qqlz).
    #[error(
        "the delegated run {id} is a deliver run, and bdm cannot recover a deliver run for now. \
         Nothing changed. `bdm delegate status` shows the run, and you can take a bead over, \
         reject the proposal, or end the run with `bdm delegate handoff`"
    )]
    DeliverRecovery {
        /// The run id.
        id: String,
    },
    /// A process has a name in `BDM_SESSION` that no agent session of the
    /// workspace has.
    #[error(
        "only {who} can {what}. BDM_SESSION has the name {name:?}, and bdm knows no agent session \
         with this name in this workspace"
    )]
    UnknownCaller {
        /// Who can do the step.
        who: String,
        /// The step, for example `take a bead over`.
        what: &'static str,
        /// The value of `BDM_SESSION`.
        name: String,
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
    /// Only an implement run can be the source of a deliver run.
    #[error("the delegated run {id} is not an implement run, so it has no beads to deliver")]
    SourceNotImplement {
        /// The run id.
        id: String,
    },
    /// The source of a deliver run must be ended.
    #[error(
        "the delegated run {id} is not ended. End it with `bdm delegate handoff`, then deliver \
         its beads"
    )]
    SourceOpen {
        /// The run id.
        id: String,
    },
    /// The source run has no verified bead.
    #[error("the delegated run {id} has no verified bead")]
    NothingVerified {
        /// The run id.
        id: String,
    },
    /// The source run has no verified commit for a bead of the scope.
    #[error("the delegated run {run} has no verified commit for the bead {bead}")]
    NotVerified {
        /// The id of the source run.
        run: String,
        /// The bead id.
        bead: String,
    },
    /// The source run has no check for the verified commit of a bead.
    #[error(
        "the delegated run {run} has no passed check for the verified commit of the bead {bead}, \
         so bdm does not combine it. Leave the bead out with --bead"
    )]
    NoEvidence {
        /// The id of the source run.
        run: String,
        /// The bead id.
        bead: String,
    },
    /// `bd` does not have a bead of the scope.
    #[error("bd has no bead {bead}")]
    UnknownBead {
        /// The bead id.
        bead: String,
    },
    /// The source run worked on a blocker that the proposal does not get.
    #[error(
        "the bead {bead} needs its blocker {blocker}, but the blocker is not in the scope and \
         its verified commit is not in the base branch {base}"
    )]
    BlockerLeftOut {
        /// The bead id.
        bead: String,
        /// The id of the blocker.
        blocker: String,
        /// The base branch.
        base: String,
    },
    /// The proposal branch is not at the commit of the record.
    #[error(
        "the proposal branch {branch} is at {}, not at {}. bdm did not move it and does not \
         overwrite it. Examine the branch, then set it back",
        commit_text(found.as_deref()), commit_text(expected.as_deref())
    )]
    ProposalMoved {
        /// The proposal branch.
        branch: String,
        /// The commit of the record. `None`: the branch must not exist.
        expected: Option<String>,
        /// The commit of the branch. `None`: the branch does not exist.
        found: Option<String>,
    },
    /// A worktree has the proposal branch checked out, so a move of the
    /// branch would change the state of that worktree.
    #[error(
        "the proposal branch {branch} is checked out in {}. Select another branch there, or \
         detach it",
        path.display()
    )]
    ProposalCheckedOut {
        /// The proposal branch.
        branch: String,
        /// The worktree.
        path: PathBuf,
    },
    /// The proposal has no combined revision that a step can use.
    #[error("the proposal of the delegated run {id} has no head commit. Integrate its beads first")]
    NoHead {
        /// The run id.
        id: String,
    },
    /// A review did not start.
    #[error("the review of the proposal did not start: {0}")]
    ReviewStart(String),
    /// The session is not a review session.
    #[error("{0} is not a review session that bdm knows")]
    NotReviewSession(String),
    /// A session that did the work cannot review it.
    #[error(
        "the session {0} is a worker or a coordinator of the work, so it cannot review the proposal"
    )]
    NotIndependent(String),
    /// The review examined another commit than the present head.
    #[error(
        "the review {session} examined the commit {commit}, not the present head {head} of the \
         proposal. Start a new review"
    )]
    ReviewCommit {
        /// The review session.
        session: String,
        /// The commit of the review.
        commit: String,
        /// The present head.
        head: String,
    },
    /// The review compared the head with another base.
    #[error(
        "the review {session} has the base {}, not the base {base} of the proposal",
        found.as_deref().unwrap_or("of another pull request")
    )]
    ReviewBase {
        /// The review session.
        session: String,
        /// The base commit of the review. `None`: the review is of a pull
        /// request that is not the pull request of the proposal.
        found: Option<String>,
        /// The base commit of the proposal.
        base: String,
    },
    /// The record has the review already.
    #[error("the proposal has the review {0} already")]
    ReviewExists(String),
    /// The operator configured no check for the project.
    #[error(
        "the global configuration has no check for this project. Add [[delegate.checks]] to it"
    )]
    NoChecks,
    /// A validation session did not start, or it is not safe.
    #[error("the checks of the proposal did not start: {0}")]
    ValidationStart(String),
    /// The proposal has no validation of this session.
    #[error("the proposal has no validation session {0}")]
    UnknownValidation(String),
    /// The proposal has no review of this session.
    #[error("the proposal has no review {0}")]
    UnknownReview(String),
    /// Findings need a completed review.
    #[error("the review {0} is not complete, so it has no findings")]
    ReviewNotComplete(String),
    /// The proposal has no finding with this number.
    #[error("the proposal has no finding {0}")]
    UnknownFinding(u32),
    /// The state of the finding does not permit the change.
    #[error("the finding {id} is {state}, so it cannot change")]
    FindingClosed {
        /// The number of the finding.
        id: u32,
        /// The state of the finding.
        state: &'static str,
    },
    /// A finding is fixed only after a review of a later head.
    #[error(
        "the finding {0} stays open: no review of a later head is complete. Integrate the fix and \
         review the new head first"
    )]
    NoLaterReview(u32),
    /// The operator did not decide about a disputed finding.
    #[error("the finding {id} waits for the decision {decision}")]
    DecisionOpen {
        /// The number of the finding.
        id: u32,
        /// The id of the decision record.
        decision: String,
    },
    /// The id is not the id of a decision record.
    #[error("{0:?} is not the id of a decision record. Ask the operator with `bdm decisions ask`")]
    NotDecision(String),
    /// The decision record has no answer that a worker can follow.
    #[error("the decision {id} gives the worker no task: {reason}")]
    NoAnswer {
        /// The id of the decision record.
        id: String,
        /// The cause.
        reason: String,
    },
    /// A finding or its answer is not usable.
    #[error("{0}")]
    InvalidFinding(String),
    /// A fix is not usable.
    #[error("{0}")]
    InvalidFix(String),
    /// The deliver run names no source run.
    #[error("the delegated run {id} names no source run")]
    NoSourceRun {
        /// The run id.
        id: String,
    },
    /// The operator gave no permission to publish.
    #[error(
        "the operator did not authorize the delegated run {id} to publish, so its proposal stays \
         local. Only the start of a run can give this permission"
    )]
    NotAuthorized {
        /// The run id.
        id: String,
    },
    /// The remote or the target branch is not usable for a pull request.
    #[error("bdm cannot publish to the remote {remote}: {reason}")]
    PublishTarget {
        /// The name of the remote.
        remote: String,
        /// The cause.
        reason: String,
    },
    /// The remote does not have the URL of the authorization any more.
    #[error(
        "git pushes to {found} for the remote {remote}, but the operator authorized {expected}. \
         bdm pushed nothing"
    )]
    RemoteChanged {
        /// The name of the remote.
        remote: String,
        /// The authorized URL.
        expected: String,
        /// The present URLs.
        found: String,
    },
    /// Only a ready proposal goes to the remote.
    #[error(
        "the proposal is not ready, so bdm does not publish it:{}",
        reason_lines(reasons)
    )]
    ProposalNotReady {
        /// All reasons.
        reasons: Vec<NotReadyReason>,
    },
    /// The push would run hooks on the host.
    #[error(
        "git would run hooks on this computer: {}. bdm runs no code of the repository outside a \
         sandbox and pushed nothing. To accept the hooks, push the commit yourself with `git \
         push {remote} {commit}:refs/heads/{branch}`, then publish again",
        hooks.join(", ")
    )]
    PublishHooks {
        /// The hooks.
        hooks: Vec<String>,
        /// The name of the remote.
        remote: String,
        /// The commit of the proposal.
        commit: String,
        /// The proposal branch.
        branch: String,
    },
    /// The remote proposal branch has work that the proposal does not have.
    #[error(
        "the remote branch {branch} is at the commit {found}, which is not in the proposal. bdm \
         does not overwrite it. Examine the remote branch"
    )]
    RemoteBranchMoved {
        /// The proposal branch.
        branch: String,
        /// The commit of the remote branch.
        found: String,
    },
    /// The open pull request goes to another branch than the authorized one.
    #[error(
        "the pull request {url} goes to the branch {found}, but the operator authorized {target}. \
         bdm did not change it"
    )]
    PullRequestTarget {
        /// The web address.
        url: String,
        /// The target branch of the pull request.
        found: String,
        /// The authorized target branch.
        target: String,
    },
    /// GitHub does not list the pull request of the record.
    #[error(
        "GitHub does not list the pull request {url} of the proposal. bdm does not open a second \
         one"
    )]
    PullRequestGone {
        /// The web address in the record.
        url: String,
    },
    /// A git command or a `gh` command of a deliver run failed.
    #[error(transparent)]
    Git(#[from] PullRequestError),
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
    /// The branch of a manual bead does not exist, so it holds no bead.
    #[error("the repository has no branch {branch}, so the bead {bead} holds no other bead")]
    NothingToRelease {
        /// The bead id.
        bead: String,
        /// The branch.
        branch: String,
    },
    /// `bdm` cannot read the head of a branch.
    #[error("bdm cannot read the branch {0}. The log has the error of git")]
    UnreadableBranch(String),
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
    /// Only the operator can do the step, and an agent session asked for it.
    #[error("only the operator can {what}. This command runs in the agent session {session}")]
    OperatorOnly {
        /// The step, for example `take a bead over`.
        what: &'static str,
        /// The agent session.
        session: String,
    },
    /// Only the coordinator and the operator can do the step, and another
    /// agent session asked for it.
    #[error(
        "only the coordinator of the delegated run {id} or the operator can {what}. This command \
         runs in the agent session {session}"
    )]
    NotCoordinator {
        /// The run id.
        id: String,
        /// The step, for example `start workers`.
        what: &'static str,
        /// The agent session.
        session: String,
    },
    /// The agent session was the coordinator, and the operator gave the run
    /// a new one.
    #[error(
        "the delegated run {id} has a new coordinator, so the agent session {session} cannot \
         {what}. Stop your work on this run"
    )]
    ReplacedCoordinator {
        /// The run id.
        id: String,
        /// The step, for example `start workers`.
        what: &'static str,
        /// The agent session.
        session: String,
    },
    /// The state is not the state that the operator saw. Nothing changed.
    #[error("the state of {what} changed, so bdm did nothing. Before: {seen}. Now: {found}")]
    StateChanged {
        /// What changed, for example `the bead x.1`.
        what: String,
        /// The finding that the operator saw.
        seen: String,
        /// The finding now. The text can have a value from `bd`: it is
        /// untrusted.
        found: String,
    },
    /// The coordinator of the run cannot be replaced.
    #[error("the delegated run {id} gets no new coordinator: {finding}")]
    CannotReplace {
        /// The run id.
        id: String,
        /// The finding for the coordinator.
        finding: String,
    },
    /// The coordinator did not start, or its agent exited at once.
    #[error("the coordinator of the delegated run {id} did not start: {reason}")]
    CoordinatorStart {
        /// The run id.
        id: String,
        /// The cause.
        reason: String,
    },
    /// The conditions of a recovery action do not hold.
    #[error("cannot {step} the bead {bead}: {reason}")]
    Refused {
        /// The bead id.
        bead: String,
        /// The action, for example `restart`.
        step: &'static str,
        /// The cause. The text can have a value from `bd`: it is untrusted.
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

fn commit_text(commit: Option<&str>) -> String {
    match commit {
        Some(commit) => format!("the commit {commit}"),
        None => "no commit (no such branch)".to_owned(),
    }
}

/// The problems of a proposal, each on a line of its own.
fn problem_lines(problems: &[String]) -> String {
    problems
        .iter()
        .map(|problem| format!("\n- {problem}"))
        .collect()
}

/// The reasons against a proposal, each on a line of its own. A reason can
/// have text of an agent.
fn reason_lines(reasons: &[NotReadyReason]) -> String {
    reasons
        .iter()
        .map(|reason| format!("\n- {}", text::printable(&reason.to_string())))
        .collect()
}

/// The result of a function of a delegated run.
pub type Result<T> = std::result::Result<T, DelegateError>;

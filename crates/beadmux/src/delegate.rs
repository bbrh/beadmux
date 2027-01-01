//! The delegated runs for the CLI and the TUI (ARCHITECTURE 8.21): the
//! checks before a run starts, the start of the coordinator, the machine
//! behind the steps of a run, and the guard of the manual start commands.
//!
//! A delegated run is opt-in. Nothing in this module runs for a manual
//! start, except [`guard_start`] for a start that an agent session asks
//! for.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, bail};
use beadmux_beads::{Bead, BeadDetail, BeadId, BeadStatus, BeadsClient, bd_actor};
use beadmux_core::agent::launch::check_validation;
use beadmux_core::agent::root_lock::check_operator;
use beadmux_core::capacity::{Reason, check_writable};
use beadmux_core::config::CheckConfig;
use beadmux_core::decisions::printable;
use beadmux_core::delegate::deliver::{
    DeliverHost, DeliverPart, DeliverStatus, EvidenceKind, EvidenceSession, Finding, FindingChange,
    FixReport, FixRequest, HoldAnswer, HoldFix, HoldKind, IntegrationInput, IntegrationReport,
    NewFinding, NewProposal, ProposalFacts, ProposalRecord, ProposalStore, PublishInput,
    PublishRemote, PublishReport, Publisher, ReviewEvidence, ReviewReport, ReviewRequest,
    ReviewSession, SessionResult, SummaryReport, TreeState, ValidationHost, ValidationReport,
    ValidationRequest, ValidationRun, ValidationSession, Verdict, authorize, integrate, prepare,
    proposal_branch, publish_hooks, publish_remotes, reject, verified_beads,
};
use beadmux_core::delegate::{
    AdoptRequest, ApplyPlan, ApplyReport, AttemptKind, BeadEntry, BeadState, BlockerCheck,
    BranchRelease, Checks, DelegateError, DependentBead, GitFacts, GitQuery, HoldReason, Launched,
    MAX_SCOPE_BEADS, NewRun, Prerequisite, RestartError, RestartRequest, ResultState, Route,
    RouteFacts, RunAgent, RunLimits, RunMode, RunRecord, RunScope, RunState, RunStatus, RunStore,
    SeenSession, SessionFacts, SessionIdentity, StartPoint, StartPointError, StepCaller, Steps,
    VerifyReport, WorkerHost, WorkerOutcome, WorkerRequest, apply, check_adopted_start,
    check_blockers, check_goal, check_old_branch, check_plan_mode, check_worker_start, counted,
    default_goal, first_prompt, handoff, has_session_branch, limits_text, one_line, pause,
    policy_lines, prepare_start_point, preview, read_git_facts, read_proposal, resume, scope_beads,
    scope_text, unknown_blockers, write_brief,
};
use beadmux_core::paths::{CHECK_REPORT_FILE_NAME, RESULT_FILE_NAME};
use beadmux_core::promote::StartValues;
use beadmux_core::pull_request::SystemRunner;
use beadmux_core::routing::{
    AgentTraits, Approval, Profile, ProfileCheck, RoutingConfig, Task, Unsupported,
};
use beadmux_core::runtime::{EarlierWork, Runtime, SessionView, StartOptions};
use beadmux_core::session::model::AgentStatus;
use beadmux_core::slots::Room;
use beadmux_core::worktree::{base_branch, review_base};
use beadmux_core::{
    AgentSession, BeadBrief, BeadContent, Config, EffortChoice, ModelChoice, Paths, SessionStore,
    Worktree, WorktreeState,
};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use tokio::sync::OnceCell;

use crate::capacity;
use crate::cli::result::{ResultError, read_result, read_result_file, read_untrusted_file};
use crate::context::{AgentCli, AppContext, check_agent_start, workspace_bd};
use crate::promotion::read_for_session;
use crate::recommend::Checks as ProfileChecks;

pub mod recovery;

/// The wait after a start before the check for an agent that exited at once.
const START_CHECK_DELAY: Duration = Duration::from_millis(500);

/// The action of `bdm delegate plan`, `implement` and `deliver`.
const START_RUN: &str = "start a delegated run";

/// The longest title of a bead in the start question, in characters.
const TITLE_CHARS: usize = 100;

/// The longest reason for a profile that a run cannot use, in characters.
const LEFT_OUT_CHARS: usize = 300;

/// What a publishing authorization covers after the start. The start
/// question and the start form have this sentence.
pub const LATER_COMMITS: &str =
    "This also covers later commits of this proposal that you did not see.";

/// Gives the caller of a command of `run`. `pane` is the agent session whose
/// pane runs this process. It comes before `caller`, the value of
/// `BDM_SESSION`, which an agent can remove or change. `session` is the
/// identity of the agent session of this workspace with the name.
///
/// A session of a pane, or a name that `run` knows, without this identity is
/// a session with an unknown identity. Another name is
/// [`StepCaller::Unknown`].
pub fn step_caller(
    pane: Option<&str>,
    caller: Option<&str>,
    session: Option<SessionIdentity>,
    run: Option<&RunRecord>,
) -> StepCaller {
    let Some(name) = pane.or(caller) else {
        return StepCaller::Operator;
    };
    // Without a run reference, `asks` tells if the session is of the run.
    let is_of_run = || run.is_some_and(|run| run.asks(None, Some(name)));
    match session {
        Some(identity) => StepCaller::Session(identity),
        None if pane.is_some() || is_of_run() => {
            StepCaller::Session(SessionIdentity::unknown(name))
        }
        None => StepCaller::Unknown(name.to_owned()),
    }
}

/// The identity of the agent session `name` of this workspace. Without the
/// runtime, the session records in `sessions` give the identity. `bdm` then
/// cannot tell an agent session from another name, so a name without a record
/// is a session with an unknown identity. Records that `bdm` cannot read are
/// an error.
async fn session_identity(
    runtime: Option<&Runtime>,
    sessions: &SessionStore,
    name: &str,
) -> beadmux_core::Result<Option<SessionIdentity>> {
    let Some(runtime) = runtime else {
        let records = sessions.load_async().await?;
        let record = records.iter().find(|record| record.name == name);
        let identity = record.map(SessionIdentity::of);
        return Ok(Some(
            identity.unwrap_or_else(|| SessionIdentity::unknown(name)),
        ));
    };
    let view = runtime.find_session(name);
    let view = view.filter(|view| view.session.name == name);
    Ok(view.map(|view| SessionIdentity::of(&view.session)))
}

/// What a start command starts, for [`guard`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartKind {
    /// An agent on a bead (`bdm start <bead>`).
    Bead,
    /// A project session (`bdm start --project`).
    Project,
    /// A review session (`bdm review`).
    Review,
}

/// The guard of `bdm start` and `bdm review` for the coordinator of the
/// run `open` that is not ended. `caller` is the agent session of the command.
/// A replaced coordinator, and a session that is possibly a coordinator, has
/// the rules of the coordinator.
///
/// - The coordinator of a plan run starts no session.
/// - The coordinator of an implement run starts a worker only with
///   `bdm delegate dispatch`. It can start a review session.
/// - The coordinator of a deliver run starts a session only with `bdm
///   delegate review` and `bdm delegate check`.
/// - A run whose coordinator session is not recorded holds each agent
///   caller, because the caller can be the coordinator. A run whose new
///   coordinator is not recorded holds each caller that can be it.
///
/// `Err` gives the reason of the refusal.
pub fn guard(
    open: Option<&RunRecord>,
    caller: &SessionIdentity,
    kind: StartKind,
) -> Result<(), String> {
    let Some(run) = open else {
        return Ok(());
    };
    let id = &run.id;
    if run.coordinator_session.is_none() || run.is_possibly_new_coordinator(caller) {
        return Err(format!(
            "the delegated run {id} starts a coordinator. An agent session starts no session until \
             the coordinator of the run is known. If the start stopped, the operator ends the run \
             with `bdm delegate handoff`"
        ));
    }
    if !run.is_possibly_coordinator(caller) {
        return Ok(());
    }
    match (run.mode, kind) {
        (RunMode::Plan, _) => Err(format!(
            "the delegated run {id} is a plan run. Its coordinator starts no session"
        )),
        // The other sessions of a deliver run are evidence, so the
        // coordinator cannot start one with a manual command.
        (RunMode::Deliver, _) => Err(format!(
            "the delegated run {id} is a deliver run. Its coordinator starts a session only \
             with `bdm delegate review` and `bdm delegate check`"
        )),
        (RunMode::Implement, StartKind::Review) => Ok(()),
        (RunMode::Implement, StartKind::Bead) => Err(format!(
            "the coordinator of the delegated run {id} starts a worker only with \
             `bdm delegate dispatch`"
        )),
        (RunMode::Implement, StartKind::Project) => Err(format!(
            "the coordinator of the delegated run {id} starts no project session. \
             A worker runs only in its own worktree"
        )),
    }
}

/// Runs [`guard`] for a start command of the workspace of `ctx`. Without
/// `caller`, the command is a manual start of the operator: the function
/// reads nothing and refuses nothing.
pub async fn guard_start(
    ctx: &AppContext,
    caller: Option<&str>,
    kind: StartKind,
) -> anyhow::Result<()> {
    let Some(caller) = caller else {
        return Ok(());
    };
    let (caller, open) = caller_and_run(ctx, caller).await?;
    guard(open.as_ref(), &caller, kind).map_err(anyhow::Error::msg)
}

/// The guard of `bdm send` for the coordinator of the run `open` that is
/// not ended. `caller` is the agent session of the command, and `target` is
/// the session that gets the prompt. The callers that it holds are the callers
/// of [`guard`].
///
/// A prompt for a worker of the run goes through `bdm delegate retry`, so
/// each prompt counts one attempt and the limit of attempts holds. In a
/// deliver run (`deliver`), it goes through `bdm delegate fix`, also for a
/// worker of the source run. The reviewers and the validation sessions of a
/// deliver run get no prompt, because their work is evidence. Each other
/// send passes.
pub fn send_guard(
    open: Option<&RunRecord>,
    deliver: Option<&DeliverRecords>,
    caller: &SessionIdentity,
    target: &str,
) -> Result<(), String> {
    let Some(run) = open else {
        return Ok(());
    };
    if !run.is_possibly_coordinator(caller) && !run.is_possibly_new_coordinator(caller) {
        return Ok(());
    }
    if run.mode == RunMode::Deliver {
        let source = deliver.and_then(|records| records.source.as_ref());
        let bead = run
            .bead_of_session(target)
            .or_else(|| source.and_then(|source| source.bead_of_session(target)));
        if let Some(bead) = bead {
            return Err(format!(
                "the agent session {target} is the worker of the bead {bead} for the delegated run \
                 {}. Send it a problem with `bdm delegate fix {bead}`, so the prompt counts as one \
                 attempt",
                run.id
            ));
        }
        let evidence = deliver
            .and_then(|records| records.proposal.as_ref())
            .is_some_and(|p| p.review(target).is_some() || p.validation(target).is_some());
        if evidence {
            return Err(format!(
                "the agent session {target} gives evidence for the delegated run {}, so its \
                 coordinator sends it no prompt. Start a new session with `bdm delegate review` or \
                 `bdm delegate check`",
                run.id
            ));
        }
        return Ok(());
    }
    match run.bead_of_session(target) {
        None => Ok(()),
        Some(bead) => Err(format!(
            "the agent session {target} is the worker of the bead {bead} in the delegated run {}. \
             Send its prompt with `bdm delegate retry {bead} --file <FILE>`, so the prompt counts \
             as one attempt",
            run.id
        )),
    }
}

/// The records of a deliver run for [`send_guard`].
#[derive(Debug, Default)]
pub struct DeliverRecords {
    /// The source run.
    pub source: Option<RunRecord>,
    /// The proposal. `None`: the run has no proposal record.
    pub proposal: Option<ProposalRecord>,
}

/// Runs [`send_guard`] for `bdm send` in the workspace of `ctx`. Without
/// `caller`, the operator sends the prompt: the function reads nothing and
/// refuses nothing.
pub async fn guard_send(
    ctx: &AppContext,
    caller: Option<&str>,
    target: &str,
) -> anyhow::Result<()> {
    let Some(caller) = caller else {
        return Ok(());
    };
    let (caller, open) = caller_and_run(ctx, caller).await?;
    let mut records = DeliverRecords::default();
    if let Some(run) = open.as_ref().filter(|run| run.mode == RunMode::Deliver) {
        let store = RunStore::for_workspace(&ctx.paths, &ctx.workspace.path);
        if let Some(source) = &run.source_run {
            records.source = Some(store.load_async(source).await?);
        }
        records.proposal = match ProposalStore::new(&store).load_async(&run.id).await {
            Ok(proposal) => Some(proposal),
            Err(DelegateError::NoProposal { .. }) => None,
            Err(error) => return Err(error.into()),
        };
    }
    send_guard(open.as_ref(), Some(&records), &caller, target).map_err(anyhow::Error::msg)
}

/// The identity of the agent session `caller`, and the run of the workspace of
/// `ctx` that is not ended.
///
/// A coordinator can run its first command before the process that started it
/// records its identity. That process holds the step lock, so the function
/// waits for the lock and then reads the run again.
async fn caller_and_run(
    ctx: &AppContext,
    caller: &str,
) -> anyhow::Result<(SessionIdentity, Option<RunRecord>)> {
    let sessions = SessionStore::for_workspace(&ctx.paths, &ctx.workspace.path);
    let caller = session_identity(ctx.runtime.as_ref(), &sessions, caller)
        .await
        .unwrap_or_else(|error| {
            // The guards hold an unknown identity, so this permits nothing.
            tracing::warn!(%error, "cannot read the session records");
            None
        })
        .unwrap_or_else(|| SessionIdentity::unknown(caller));
    let store = RunStore::for_workspace(&ctx.paths, &ctx.workspace.path);
    let read = async || {
        let open = store.open_run_async().await;
        open.context("cannot read the delegated runs")
    };
    let open = read().await?;
    match &open {
        Some(run) if run.is_possibly_new_coordinator(&caller) => {
            if let Err(error) = store.lock_steps_async(&run.id).await {
                tracing::warn!(%error, "cannot wait for the start of a coordinator");
            }
            Ok((caller, read().await?))
        }
        _ => Ok((caller, open)),
    }
}

/// What the operator asks for at the start of a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartRequest {
    /// The mode.
    pub mode: RunMode,
    /// The goal. `None`: the default goal of the mode.
    pub goal: Option<String>,
    /// The epic of the scope.
    pub epic: Option<String>,
    /// The beads of the scope that the operator names.
    pub beads: Vec<String>,
    /// The limit of workers at the same time. `None`: the setting
    /// `delegate.max_workers`.
    pub max_workers: Option<u8>,
    /// The limit of attempts for each bead. `None`: the setting
    /// `delegate.max_attempts`.
    pub max_attempts: Option<u8>,
    /// The agent choice of the coordinator.
    pub coordinator: RunAgent,
    /// The agent choice of the workers. In a deliver run: of the review
    /// sessions and of the validation sessions.
    pub worker: RunAgent,
    /// Implement: select a profile for each bead from the lists of the
    /// configuration, and not one choice for all workers. Only the operator
    /// sets this, for one run. No setting does it.
    pub route_workers: bool,
    /// Deliver: the id of the source run. `None`: the newest implement run.
    pub source: Option<String>,
    /// Deliver: the base branch. `None`: the setting `agent.base_branch`,
    /// else the branch of the project root.
    pub base: Option<String>,
    /// Deliver: where the run can publish. `None`: the run is local only.
    pub publish: Option<PublishChoice>,
}

/// The publishing that the operator authorizes at the start of a deliver
/// run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishChoice {
    /// The name of the remote.
    pub remote: String,
    /// The target branch of the pull request.
    pub target: String,
}

/// What a deliver run can start from: the choices of the start form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliverOptions {
    /// The implement runs that are ended and have a verified bead, the
    /// newest first. The list is not empty.
    pub sources: Vec<DeliverSource>,
    /// The base branch of a request without a base. `None`: git gives none.
    pub base: Option<String>,
    /// The remotes of the project.
    pub remotes: Vec<PublishRemote>,
}

/// An implement run that a deliver run can start from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliverSource {
    /// The run id.
    pub run: String,
    /// The verified beads.
    pub beads: Vec<String>,
}

impl StartRequest {
    /// A request for a run of `mode` without a scope, with the goal, the
    /// limits and the agents of the settings.
    pub fn new(mode: RunMode) -> Self {
        Self {
            mode,
            goal: None,
            epic: None,
            beads: Vec::new(),
            max_workers: None,
            max_attempts: None,
            coordinator: RunAgent::default(),
            worker: RunAgent::default(),
            route_workers: false,
            source: None,
            base: None,
            publish: None,
        }
    }
}

/// A run that can start: the result of [`check_start`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartPlan {
    /// The inputs of the run record.
    pub new: NewRun,
    /// The first proposal record of a deliver run, with the publishing
    /// authorization. `None` in the other modes.
    pub proposal: Option<NewProposal>,
    /// The text that the operator reads before the confirmation.
    pub summary: String,
}

impl StartPlan {
    /// True when the start authorizes the run to publish.
    pub fn publishes(&self) -> bool {
        let proposal = self.proposal.as_ref();
        proposal.is_some_and(|proposal| proposal.authority.is_some())
    }

    /// The question below the summary.
    pub fn question(&self) -> &'static str {
        if self.publishes() {
            "Start this run and authorize this publishing?"
        } else {
            "Start this run?"
        }
    }
}

/// The text above the question of a rejection of the run `id`.
pub fn reject_text(id: &str) -> String {
    format!(
        "This ends the delegated run {id}. All branches, worktrees and sessions stay, and bdm does \
         not close a pull request."
    )
}

/// The question of a rejection.
pub const REJECT_QUESTION: &str = "Reject this proposal?";

/// The message after the takeover of the bead `bead` of a run of `mode`.
pub fn takeover_text(mode: RunMode, bead: &str) -> String {
    match mode {
        RunMode::Deliver => format!(
            "The bead {bead} is now yours, and the proposal is not ready without it. When your \
             work is committed and the bead is closed, give it back with: bdm delegate verify \
             {bead} --checks passed --commit <id>"
        ),
        RunMode::Plan | RunMode::Implement => {
            format!("The bead {bead} is now yours. The run does not touch it again.")
        }
    }
}

/// The facts that [`check_start`] needs.
pub struct StartFacts<'a> {
    /// The settings.
    pub config: &'a Config,
    /// The project root.
    pub project_root: &'a Path,
    /// All beads of the workspace.
    pub beads: &'a [Bead],
    /// The run of the project that is not ended.
    pub open_run: Option<&'a RunRecord>,
    /// Who asks for the start.
    pub caller: &'a StepCaller,
    /// The `bd` actor of the operator.
    pub claimant: &'a str,
    /// Tells if an agent definition has this id.
    pub known_agent: &'a (dyn Fn(&str) -> bool + Sync),
    /// The facts of a deliver run.
    pub deliver: Option<&'a DeliverFacts>,
    /// The profiles that cannot start a worker, with the reason. Only for
    /// [`StartRequest::route_workers`].
    pub refused_profiles: &'a BTreeMap<String, String>,
}

/// The facts for the start of a deliver run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliverFacts {
    /// The id of the source run.
    pub source: String,
    /// The base, the beads and the publishing authorization.
    pub proposal: NewProposal,
    /// The checks of the operator for the project.
    pub checks: Vec<CheckConfig>,
    /// The hooks that will stop a publish. Empty without an authorization.
    pub hooks: Vec<String>,
}

/// Checks the start request `request` of a run and gives the run to start
/// with its summary. `Err` gives the reason of the refusal. The function
/// does no I/O.
///
/// The limits come from the settings. A request can make a limit lower. It
/// cannot make a limit higher, so a run never has more authority than the
/// settings give.
pub fn check_start(facts: &StartFacts<'_>, request: &StartRequest) -> Result<StartPlan, String> {
    let delegate = &facts.config.delegate;
    check_permitted(facts.config, facts.caller, facts.open_run)?;
    let mode = request.mode;
    let scope = match (mode, facts.deliver) {
        (RunMode::Deliver, None) => {
            return Err(
                "a deliver run needs an implement run that ended as its source. This start has \
                 no source run"
                    .to_owned(),
            );
        }
        (RunMode::Deliver, Some(deliver)) => deliver_scope(deliver)?,
        (RunMode::Plan | RunMode::Implement, _) => checked_scope(facts.beads, mode, request)?,
    };
    let limit = |given: Option<u8>, setting: u8, key: &str| match given {
        None => Ok(setting),
        Some(0) => Err(format!("{key} must be 1 or more")),
        Some(value) if value > setting => Err(format!(
            "{key} = {value} is more than the limit {setting} of the settings (delegate.{key}). \
             A run can only make the limit lower"
        )),
        Some(value) => Ok(value),
    };
    let limits = RunLimits {
        max_workers: limit(request.max_workers, delegate.max_workers, "max_workers")?,
        max_attempts: limit(request.max_attempts, delegate.max_attempts, "max_attempts")?,
    };
    let default_agent = &facts.config.agent.default;
    let coordinator = checked_agent(&request.coordinator, facts.known_agent)?;
    let worker = checked_agent(&request.worker, facts.known_agent)?;
    let approval = if request.route_workers {
        Some(approve(facts, mode, &worker)?)
    } else {
        None
    };
    if mode == RunMode::Implement && approval.is_none() {
        check_worker_actor(facts.config, &worker)?;
    }
    let goal = match request.goal.as_deref().map(str::trim) {
        Some(goal) if !goal.is_empty() => check_goal(goal).map_err(|error| error.to_string())?,
        _ => default_goal(mode, &scope),
    };
    let new = NewRun {
        mode,
        source_run: facts.deliver.map(|deliver| deliver.source.clone()),
        goal,
        scope,
        limits,
        coordinator,
        worker,
        claimant: facts.claimant.to_owned(),
        project_root: facts.project_root.to_path_buf(),
        routing: approval.as_ref().map(|approval| approval.policy.clone()),
    };
    let left_out = approval.map(|approval| approval.left_out);
    let left_out = left_out.unwrap_or_default();
    let summary = summary(&new, facts.beads, default_agent, facts.deliver, &left_out);
    Ok(StartPlan {
        new,
        proposal: facts.deliver.map(|deliver| deliver.proposal.clone()),
        summary,
    })
}

/// The policy that the operator approves with the start of a routed run.
fn approve(facts: &StartFacts<'_>, mode: RunMode, worker: &RunAgent) -> Result<Approval, String> {
    if mode != RunMode::Implement {
        return Err("only an implement run can select a profile for each bead".to_owned());
    }
    if *worker != RunAgent::default() {
        return Err(
            "a run has one agent choice for all workers, or a profile for each bead. Remove the \
             agent, the model and the effort of the workers"
                .to_owned(),
        );
    }
    let approval = facts.config.routing.approve(facts.refused_profiles);
    approval.map_err(|error| format!("the run cannot select a profile for each bead: {error}"))
}

/// Checks that the settings, the caller and the runs of the project permit a
/// new run. `open` is the run that is not ended.
fn check_permitted(
    config: &Config,
    caller: &StepCaller,
    open: Option<&RunRecord>,
) -> Result<(), String> {
    check_enabled(config)?;
    let operator = caller.check_operator(START_RUN);
    operator.map_err(|error| error.to_string())?;
    match open {
        Some(run) => Err(DelegateError::RunOpen { id: run.id.clone() }.to_string()),
        None => Ok(()),
    }
}

/// The scope of a deliver run: the beads of its proposal.
fn deliver_scope(deliver: &DeliverFacts) -> Result<RunScope, String> {
    let beads: Vec<String> = deliver
        .proposal
        .beads
        .iter()
        .map(|bead| bead.bead.clone())
        .collect();
    if beads.len() > MAX_SCOPE_BEADS {
        return Err(format!(
            "the run {} has {} verified beads. The limit is {MAX_SCOPE_BEADS}. Select a part of \
             them with --bead",
            deliver.source,
            beads.len()
        ));
    }
    Ok(RunScope { epic: None, beads })
}

/// Refuses a start when the delegated runs are off.
fn check_enabled(config: &Config) -> Result<(), String> {
    if config.delegate.enabled {
        return Ok(());
    }
    Err(
        "delegated runs are off for this project (delegate.enabled = false). \
         The manual workflow does not change"
            .to_owned(),
    )
}

/// Refuses an agent choice of the workers with a `bd` actor of its own.
pub(crate) fn check_worker_actor(config: &Config, worker: &RunAgent) -> Result<(), String> {
    let id = worker.agent.as_deref().unwrap_or(&config.agent.default);
    if config.agent_config(id).actor.is_none() {
        return Ok(());
    }
    Err(format!(
        "the setting agents.{id}.actor gives a worker another bd actor than the claimant \
         of the run, and bd then refuses the close of the bead. Remove the setting, or use \
         another agent for the workers"
    ))
}

/// The scope of `request` after the checks against the beads of `bd`.
fn checked_scope(
    beads: &[Bead],
    mode: RunMode,
    request: &StartRequest,
) -> Result<RunScope, String> {
    let find = |id: &str| beads.iter().find(|bead| bead.id.as_str() == id);
    let epic = match request.epic.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(id) => {
            let bead = find(id).ok_or_else(|| format!("bd has no bead {id}"))?;
            if bead.issue_type != "epic" {
                return Err(format!(
                    "the bead {id} is not an epic. Name it as a bead of the scope"
                ));
            }
            if bead.status == BeadStatus::Closed {
                return Err(format!("the epic {id} is closed"));
            }
            Some(id.to_owned())
        }
    };
    let mut named: Vec<String> = Vec::new();
    for id in request.beads.iter().map(|id| id.trim()) {
        if id.is_empty() || named.iter().any(|known| known == id) {
            continue;
        }
        let bead = find(id).ok_or_else(|| format!("bd has no bead {id}"))?;
        if bead.status == BeadStatus::Closed {
            return Err(format!("the bead {id} is closed"));
        }
        if mode == RunMode::Implement && bead.issue_type == "epic" {
            return Err(format!(
                "the bead {id} is an epic. Give it as the epic of the run"
            ));
        }
        named.push(id.to_owned());
    }
    if named.len() > MAX_SCOPE_BEADS {
        return Err(format!(
            "the run names {} beads. The limit is {MAX_SCOPE_BEADS}",
            named.len()
        ));
    }
    if epic.is_none() && named.is_empty() {
        return Err("the run has no scope. Give an epic or one or more beads".to_owned());
    }
    Ok(RunScope { epic, beads: named })
}

/// The agent choice without blank values. An agent id without a definition
/// gives an error.
fn checked_agent(
    agent: &RunAgent,
    known: &(dyn Fn(&str) -> bool + Sync),
) -> Result<RunAgent, String> {
    let clean = |value: &Option<String>| {
        let value = value.as_deref().map(str::trim);
        value.filter(|v| !v.is_empty()).map(str::to_owned)
    };
    let checked = RunAgent {
        agent: clean(&agent.agent),
        model: clean(&agent.model),
        effort: clean(&agent.effort),
    };
    match &checked.agent {
        Some(id) if !known(id) => Err(format!("no agent definition has the id {id}")),
        _ => Ok(checked),
    }
}

/// The text that the operator reads before the start of the run `new`.
fn summary(
    new: &NewRun,
    beads: &[Bead],
    default_agent: &str,
    deliver: Option<&DeliverFacts>,
    left_out: &BTreeMap<String, String>,
) -> String {
    let agent = |agent: &RunAgent| {
        format!(
            "agent {}, model {}, effort {}",
            agent.agent.as_deref().unwrap_or(default_agent),
            agent.model.as_deref().unwrap_or("of the settings"),
            agent.effort.as_deref().unwrap_or("of the settings")
        )
    };
    let mut text = format!("Delegated run ({})\n", new.mode.as_str());
    let _ = writeln!(text, "  Project:     {}", new.project_root.display());
    let mut goal = new.goal.lines();
    let _ = writeln!(text, "  Goal:        {}", goal.next().unwrap_or_default());
    for line in goal {
        let _ = writeln!(text, "               {line}");
    }
    let _ = writeln!(text, "  Scope:       {}", scope_text(&new.scope));
    let _ = writeln!(
        text,
        "  Coordinator: {}. A project session in the project root.",
        agent(&new.coordinator)
    );
    match new.mode {
        RunMode::Plan => {
            text.push_str(
                "The coordinator proposes beads. bdm writes a bead only after you accept the proposal.\n\
                 A plan run starts no worker.\n",
            );
        }
        RunMode::Deliver => {
            let _ = writeln!(
                text,
                "  Reviews:     {}. Also for the checks. Each session in a new git worktree.",
                agent(&new.worker)
            );
            let _ = writeln!(
                text,
                "  Limit:       {} for each bead",
                counted(new.limits.max_attempts, "fix", "fixes")
            );
            if let Some(deliver) = deliver {
                deliver_summary(&mut text, deliver, beads);
            }
            text.push_str(
                "bdm never merges the proposal and never pushes to the target branch. You merge \
                 it.\n\
                 You can pause the run, take a bead over, reject the proposal, or end the run at \
                 each moment.\n",
            );
        }
        RunMode::Implement => {
            let scope = scope_beads(&new.scope, beads);
            let open = scope
                .iter()
                .filter(|bead| bead.status != BeadStatus::Closed);
            let _ = writeln!(
                text,
                "  Beads:       {} in the scope, {} not closed",
                scope.len(),
                open.count()
            );
            match &new.routing {
                None => {
                    let _ = writeln!(
                        text,
                        "  Workers:     {}. Each worker in a new git worktree.",
                        agent(&new.worker)
                    );
                }
                Some(policy) => routing_summary(&mut text, policy, left_out),
            }
            let _ = writeln!(text, "  Limits:      {}", limits_text(new.limits));
            let _ = writeln!(
                text,
                "  Claimant:    {} (the bd actor that claims the beads)",
                new.claimant
            );
            if new.routing.is_some() {
                text.push_str(
                    "The coordinator classifies each bead, and bdm takes the first profile of its \
                     list with sufficient capacity.\n\
                     These profiles, lists and percentages stay for the full run. A later change \
                     of the configuration can only remove a choice.\n",
                );
            }
            text.push_str(
                "bdm makes no push, no pull request and no merge.\n\
                 You can pause the run, take a bead over, or end the run at each moment.\n",
            );
        }
    }
    text
}

/// The policy that the operator approves: the numbers, the profiles and the
/// lists, and what the run cannot use.
fn routing_summary(text: &mut String, policy: &RoutingConfig, left_out: &BTreeMap<String, String>) {
    text.push_str(
        "  Workers:     an approved profile for each bead. Each worker in a new git worktree.\n",
    );
    for line in policy_lines(policy) {
        let _ = writeln!(text, "               {line}");
    }
    for (name, reason) in left_out {
        let reason = one_line(reason, LEFT_OUT_CHARS);
        let _ = writeln!(text, "               not approved: {name}: {reason}");
    }
}

/// The part of the start question for a deliver run: the source, the beads
/// with their commits, the checks and the exact publishing authority.
fn deliver_summary(text: &mut String, deliver: &DeliverFacts, beads: &[Bead]) {
    let proposal = &deliver.proposal;
    let _ = writeln!(text, "  Source run:  {}", deliver.source);
    let _ = writeln!(
        text,
        "  Base:        {} at {}",
        proposal.base.branch, proposal.base.commit
    );
    let _ = writeln!(
        text,
        "  Beads:       {}, in this order",
        proposal.beads.len()
    );
    for entry in &proposal.beads {
        let bead = beads.iter().find(|bead| bead.id.as_str() == entry.bead);
        let title = bead.map_or("", |bead| bead.title.as_str());
        let _ = writeln!(
            text,
            "    {}  {}  {}",
            entry.bead,
            entry.verified,
            one_line(&printable(title), TITLE_CHARS)
        );
    }
    if deliver.checks.is_empty() {
        text.push_str(
            "  Checks:      NONE is configured for this project. Without a required check, the \
             proposal is never ready.\n               Add [[delegate.checks]] to the global \
             configuration file.\n",
        );
    } else {
        let _ = writeln!(
            text,
            "  Checks:      {}, in a sandboxed session",
            deliver.checks.len()
        );
        for check in &deliver.checks {
            let kind = if check.required {
                "required"
            } else {
                "optional"
            };
            let command = printable(&check.command.join(" "));
            let _ = writeln!(text, "    {} ({kind}): {command}", check.name);
        }
        if deliver.checks.iter().all(|check| !check.required) {
            text.push_str(
                "    No check is required, so the proposal is never ready. Set required = true for \
                 one of them.\n",
            );
        }
    }
    let Some(authority) = &proposal.authority else {
        text.push_str(
            "  Publishing:  off. The proposal stays on this computer. bdm makes no push and no \
             pull request.\n",
        );
        return;
    };
    let _ = write!(
        text,
        "  Publishing:  YOU AUTHORIZE IT WITH THIS START.\n\
         \x20   Remote:        {}\n\
         \x20   URL:           {}\n\
         \x20   Pushed branch: {}\n\
         \x20   Target branch: {} (only the target of the pull request)\n\
         \x20   bdm pushes the proposal branch and opens or changes one pull request, without a \
         new question.\n\
         \x20   {LATER_COMMITS}\n\
         \x20   Each publish overwrites the title and the text of the pull request.\n\
         \x20   bdm publishes only a proposal that is ready, and never with force.\n",
        printable(&authority.remote),
        printable(&authority.url),
        proposal_branch("<run id>"),
        printable(&authority.target),
    );
    if !deliver.hooks.is_empty() {
        let _ = writeln!(
            text,
            "    WARNING: these git hooks will stop each publish: {}.\n    bdm does not run them \
             on this computer. The refusal then gives you the git push command.",
            printable(&deliver.hooks.join(", "))
        );
    }
}

/// The parts of the application that a delegated run uses.
pub struct Delegation<'a> {
    /// The settings.
    pub config: &'a Config,
    /// The directories of `bdm`.
    pub paths: &'a Paths,
    /// The beads workspace directory.
    pub workspace: &'a Path,
    /// The project root.
    pub project_root: &'a Path,
    /// The beads client.
    pub beads: &'a dyn BeadsClient,
    /// The agent runtime. `None` when tmux does not work.
    pub runtime: Option<&'a Runtime>,
    /// The value of `BDM_SESSION` of this process.
    pub caller: Option<String>,
}

impl<'a> Delegation<'a> {
    /// The delegation of the application `ctx` for the caller `caller`.
    pub fn of(ctx: &'a AppContext, caller: Option<String>) -> Self {
        Self {
            config: &ctx.config,
            paths: &ctx.paths,
            workspace: &ctx.workspace.path,
            project_root: &ctx.project_root,
            beads: ctx.beads.as_ref(),
            runtime: ctx.runtime.as_ref(),
            caller,
        }
    }

    /// The run records of the workspace.
    pub fn store(&self) -> RunStore {
        RunStore::for_workspace(self.paths, self.workspace)
    }

    /// Who runs this process, for a command of `run` ([`step_caller`]). When
    /// `bdm` cannot find the agent pane, the caller is not known, and the
    /// command stops. It also stops when `bdm` cannot read the session record
    /// that proves the identity of the caller.
    ///
    /// A coordinator can run its first command before the process that started
    /// it stored its session record and its identity. That process holds the
    /// step lock, so the function waits for the lock and reads the identity
    /// again. The caller must not hold the lock.
    pub async fn caller_of(&self, run: Option<&RunRecord>) -> anyhow::Result<StepCaller> {
        let pane = match self.runtime {
            Some(runtime) => runtime
                .session_of_this_process()
                .await
                .context(crate::cli::NO_CALLER)?,
            None => None,
        };
        let sessions = SessionStore::for_workspace(self.paths, self.workspace);
        let session = match pane.as_deref().or(self.caller.as_deref()) {
            Some(name) => self.identity_of_caller(&sessions, name, run).await?,
            None => None,
        };
        let caller = self.caller.as_deref();
        Ok(step_caller(pane.as_deref(), caller, session, run))
    }

    /// The identity of the calling session `name` for [`Delegation::caller_of`].
    async fn identity_of_caller(
        &self,
        sessions: &SessionStore,
        name: &str,
        run: Option<&RunRecord>,
    ) -> anyhow::Result<Option<SessionIdentity>> {
        let unknown = SessionIdentity::unknown(name);
        let first = match session_identity(self.runtime, sessions, name).await {
            Ok(identity) => identity,
            // The name is sufficient for the coordinator of a deliver run.
            Err(_) if run.is_some_and(|run| run.is_coordinator(&unknown)) => None,
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("cannot find the session record of the caller {name} of this command")
                });
            }
        };
        let Some(run) = run else {
            return Ok(first);
        };
        let seen = first.as_ref().unwrap_or(&unknown);
        let starts = run.is_possibly_new_coordinator(seen);
        let has_name = run.coordinator_session.as_deref() == Some(name);
        if run.is_coordinator(seen) || !(starts || has_name) {
            return Ok(first);
        }
        if starts {
            drop(self.store().lock_steps_async(&run.id).await?);
        }
        if let Some(runtime) = self.runtime {
            let refreshed = runtime.refresh().await;
            refreshed.context("cannot read the agent sessions")?;
        }
        let again = session_identity(self.runtime, sessions, name).await;
        again.context("cannot read the session records")
    }

    /// Refuses a caller that is not the operator. `what` names the command,
    /// for example `pause a delegated run`. A process that cannot write in the
    /// project root is not the operator ([`check_operator`]).
    pub async fn require_operator(
        &self,
        run: &RunRecord,
        what: &'static str,
    ) -> anyhow::Result<StepCaller> {
        let caller = self.caller_of(Some(run)).await?;
        if let StepCaller::Session(session) = &caller
            && run.is_coordinator(session)
        {
            bail!("only the operator can {what}. This command runs in the coordinator session");
        }
        caller.check_operator(what)?;
        check_operator(self.project_root, None, what).await?;
        Ok(caller)
    }

    /// Checks the start request `request` ([`check_start`]), and then the
    /// agent CLIs of the coordinator and of the workers. The function
    /// starts nothing and writes nothing.
    pub async fn plan_start(&self, request: &StartRequest) -> anyhow::Result<StartPlan> {
        let runtime = self.require_runtime()?;
        let caller = self.caller_of(None).await?;
        if caller == StepCaller::Operator {
            check_operator(self.project_root, None, START_RUN).await?;
        }
        let store = self.store();
        let open = store.open_run_async().await?;
        let beads = self
            .beads
            .list_all()
            .await
            .context("cannot read the beads")?;
        let deliver = if request.mode == RunMode::Deliver {
            // Nothing reads the source or the remote for another caller.
            check_permitted(self.config, &caller, open.as_ref()).map_err(anyhow::Error::msg)?;
            Some(self.deliver_facts(&store, &beads, request).await?)
        } else {
            None
        };
        let refused_profiles = if request.route_workers {
            // No agent CLI starts for another caller.
            check_permitted(self.config, &caller, open.as_ref()).map_err(anyhow::Error::msg)?;
            self.refused_profiles(runtime).await?
        } else {
            BTreeMap::new()
        };
        let claimant = bd_actor(self.project_root).await;
        let known_agent = |id: &str| runtime.agents().get(id).is_some();
        let facts = StartFacts {
            config: self.config,
            project_root: self.project_root,
            beads: &beads,
            open_run: open.as_ref(),
            caller: &caller,
            claimant: &claimant,
            known_agent: &known_agent,
            deliver: deliver.as_ref(),
            refused_profiles: &refused_profiles,
        };
        let plan = check_start(&facts, request).map_err(anyhow::Error::msg)?;
        // The approval has the checks of the workers of a routed run.
        let has_fixed_worker = plan.new.mode == RunMode::Implement && plan.new.routing.is_none();
        let worker = has_fixed_worker.then_some(&plan.new.worker);
        self.check_agents(runtime, Some(&plan.new.coordinator), worker)
            .await?;
        if let Some(deliver) = &deliver {
            self.check_reviewer(runtime, &plan.new.worker, !deliver.checks.is_empty())
                .await?;
        }
        Ok(plan)
    }

    /// The profiles of the lists that cannot start a worker now, with the
    /// reason.
    async fn refused_profiles(
        &self,
        runtime: &Runtime,
    ) -> anyhow::Result<BTreeMap<String, String>> {
        let routing = &self.config.routing;
        let names = routing.listed().into_iter();
        // The approval gives the reason for a name without a valid definition.
        let profiles: Vec<(&str, &Profile)> = names
            .filter_map(|name| Some((name, routing.resolve(name).ok()?)))
            .collect();
        let ids = profiles.iter().map(|(_, profile)| profile.agent.as_str());
        let checks = WorkerChecks::load(self.config, self.paths, runtime, ids.collect()).await?;
        let refused = profiles.into_iter().filter_map(|(name, profile)| {
            let reason = checks.refusal(profile)?;
            Some((name.to_owned(), reason))
        });
        Ok(refused.collect())
    }

    /// Checks that the agent CLIs of the sessions that start can run.
    async fn check_agents(
        &self,
        runtime: &Runtime,
        coordinator: Option<&RunAgent>,
        worker: Option<&RunAgent>,
    ) -> anyhow::Result<()> {
        let default_agent = &self.config.agent.default;
        let cli = |agent: &RunAgent| {
            let id = agent.agent.as_deref().unwrap_or(default_agent);
            AgentCli::of(self.config, runtime.agents(), id)
                .ok_or_else(|| format!("no agent definition has the id {id}"))
        };
        if let Some(coordinator) = coordinator {
            cli(coordinator)
                .map_err(anyhow::Error::msg)?
                .check_start()
                .await
                .map_err(anyhow::Error::msg)
                .context("the coordinator cannot start")?;
        }
        if let Some(worker) = worker {
            let options = worker_options(worker, (0, 0), None, StartValues::default());
            check_agent_start(runtime, cli(worker), &options)
                .await
                .map_err(anyhow::Error::msg)
                .context("a worker cannot start")?;
        }
        Ok(())
    }

    /// Checks that the agent of the review sessions, and of the validation
    /// sessions when the project `has_checks`, can run.
    async fn check_reviewer(
        &self,
        runtime: &Runtime,
        agent: &RunAgent,
        has_checks: bool,
    ) -> anyhow::Result<()> {
        let id = agent.agent.as_deref();
        let id = id.unwrap_or(&self.config.agent.default);
        let def = runtime.agents().get(id);
        let checked = AgentCli::of(self.config, runtime.agents(), id)
            .with_context(|| format!("no agent definition has the id {id}"))?
            .check_start()
            .await;
        checked
            .map_err(anyhow::Error::msg)
            .context("a reviewer cannot start")?;
        if let Some(def) = def.filter(|_| has_checks) {
            let sandbox = self.config.agent.sandbox;
            check_validation(def, &self.config.agent_config(id), sandbox)
                .context("the checks cannot run with the agent of the reviews")?;
        }
        Ok(())
    }

    /// The facts for the start of the deliver run of `request`. It writes
    /// nothing and makes no remote call.
    async fn deliver_facts(
        &self,
        store: &RunStore,
        beads: &[Bead],
        request: &StartRequest,
    ) -> anyhow::Result<DeliverFacts> {
        let source = match request.source.as_deref().map(str::trim) {
            Some(id) => store.load_async(id).await?,
            None => {
                let mut runs = store.list_async().await?.into_iter();
                runs.find(|run| run.mode == RunMode::Implement).context(
                    "this project has no implement run. A deliver run needs the verified beads of \
                     an implement run that ended. Start one with `bdm delegate implement`",
                )?
            }
        };
        let runner = SystemRunner::default();
        // The rule of `Runtime::base_branch`.
        let setting = self.config.agent.base_branch.as_deref();
        let base = base_branch(self.project_root, request.base.as_deref().or(setting)).await?;
        let mut proposal = prepare(&runner, &source, &request.beads, beads, &base).await?;
        let mut hooks = Vec::new();
        if let Some(publish) = &request.publish {
            let (root, remote) = (self.project_root, publish.remote.trim());
            let authority = authorize(&runner, root, remote, publish.target.trim()).await?;
            proposal.authority = Some(authority);
            hooks = publish_hooks(&runner, root).await?;
        }
        Ok(DeliverFacts {
            source: source.id,
            proposal,
            checks: self.checks(),
            hooks,
        })
    }

    /// The choices for the start of a deliver run. `None`: a run is not
    /// ended, or no ended implement run has a verified bead. It writes
    /// nothing and makes no remote call.
    pub async fn deliver_options(&self) -> anyhow::Result<Option<DeliverOptions>> {
        let runs = self.store().list_async().await?;
        if runs.iter().any(RunRecord::is_open) {
            return Ok(None);
        }
        let sources: Vec<DeliverSource> = runs
            .iter()
            .map(|run| DeliverSource {
                run: run.id.clone(),
                beads: verified_beads(run),
            })
            .filter(|source| !source.beads.is_empty())
            .collect();
        if sources.is_empty() {
            return Ok(None);
        }
        let setting = self.config.agent.base_branch.as_deref();
        Ok(Some(DeliverOptions {
            sources,
            // Without a base, the start gives the reason.
            base: base_branch(self.project_root, setting).await.ok(),
            remotes: publish_remotes(&SystemRunner::default(), self.project_root).await?,
        }))
    }

    /// The present checks of the operator for the project.
    fn checks(&self) -> Vec<CheckConfig> {
        self.config.delegate.checks_for(self.project_root)
    }

    /// Starts the run of `plan`: makes the run record and the brief file,
    /// and starts the coordinator as a project session with the pane size
    /// `size`. When the coordinator does not start, the run ends at once
    /// with a note, so the project has no run without a coordinator.
    pub async fn start(&self, plan: StartPlan, size: (u16, u16)) -> anyhow::Result<RunRecord> {
        self.require_runtime()?;
        let store = self.store();
        let caller = self.caller_of(None).await?;
        let now = Utc::now();
        let run = store.create_async(plan.new, now).await?;
        let host = self.host(size);
        let started = async {
            if let Some(proposal) = plan.proposal {
                let proposals = ProposalStore::new(&store);
                proposals.create_async(&run, proposal, now).await?;
            }
            let steps = self.steps(&store, &host, &caller);
            steps.start_coordinator(&run.id).await
        };
        match started.await {
            Ok(run) => Ok(run),
            Err(error) => {
                let note = Some(error.to_string());
                if let Err(end) = handoff(&store, &caller, &run.id, note, Utc::now()).await {
                    tracing::warn!(run = run.id, %end, "cannot end a run without a coordinator");
                }
                let text = format!("the delegated run {} did not start", run.id);
                Err(anyhow::Error::from(error).context(text))
            }
        }
    }

    /// The machine for one step of a run. A new session gets the pane size
    /// `size`.
    pub fn host(&self, size: (u16, u16)) -> RuntimeHost<'a> {
        RuntimeHost {
            runtime: self.runtime,
            paths: self.paths,
            project_root: self.project_root,
            beads: self.beads,
            config: self.config,
            store: self.store(),
            size,
            owner: None,
            refreshed: OnceCell::new(),
        }
    }

    /// [`Delegation::host`] for the review and validation sessions of `run`:
    /// the coordinator is their owner.
    fn host_of(&self, run: &RunRecord, size: (u16, u16)) -> RuntimeHost<'a> {
        RuntimeHost {
            owner: owner_of(run),
            ..self.host(size)
        }
    }

    /// The number of beads that the open implement run can start now. The run
    /// goes before the queue, because the operator started it.
    pub async fn run_starts(&self) -> anyhow::Result<usize> {
        let open = self.store().open_run_async().await?;
        let Some(run) = open.filter(|run| {
            run.mode == RunMode::Implement
                && run.state == RunState::Active
                && run.running() < usize::from(run.limits.max_workers)
        }) else {
            return Ok(0);
        };
        let status = self.status(Some(&run.id)).await?;
        Ok(status.map_or(0, |status| status.selection.starts.len()))
    }

    /// The use of the machine now, for the views and the commands. `None`:
    /// the runtime does not work.
    pub async fn room(&self) -> anyhow::Result<Option<Room>> {
        let Some(runtime) = self.runtime else {
            return Ok(None);
        };
        Ok(Some(runtime.room(self.run_starts().await?).await?))
    }

    /// The run `id` with the current state of its work. Without `id`: the
    /// run that is not ended, else the newest run. `None`: the project has
    /// no run.
    pub async fn status(&self, id: Option<&str>) -> anyhow::Result<Option<RunStatus>> {
        let store = self.store();
        let run = match id {
            Some(id) => store.load_async(id).await?,
            None => match store.open_run_async().await? {
                Some(run) => run,
                None => match store.list_async().await?.into_iter().next() {
                    Some(run) => run,
                    None => return Ok(None),
                },
            },
        };
        let host = self.host((0, 0));
        // The status checks no caller.
        let steps = self.steps(&store, &host, &StepCaller::Operator);
        if run.mode != RunMode::Deliver {
            return Ok(Some(steps.status(&run.id).await?));
        }
        let mut status = steps.deliver_status(&run.id).await?;
        status.deliver = Some(self.deliver_part(&store, &run.id).await);
        Ok(Some(status))
    }

    /// The proposal of the deliver run `id` for its status. An error does
    /// not hide the other parts of the status.
    async fn deliver_part(&self, store: &RunStore, id: &str) -> DeliverPart {
        let bd = workspace_bd(self.config, self.workspace);
        let facts = ProposalFacts::load(&SystemRunner::default(), store, &bd, id).await;
        let facts = facts.map_err(|error| error.to_string())?;
        let views = match self.runtime {
            Some(runtime) => runtime.sessions().borrow().clone(),
            None => Arc::default(),
        };
        let sessions = evidence_sessions(&views, &facts.proposal);
        Ok(Box::new(DeliverStatus::new(facts, self.checks(), sessions)))
    }

    /// The run of the project that is not ended, with the store.
    pub async fn open_run(&self) -> anyhow::Result<(RunStore, RunRecord)> {
        let store = self.store();
        let run = store.resolve_async(None).await?;
        Ok((store, run))
    }

    /// Pauses the run of the project: it starts no worker and sends no
    /// retry. Only the operator can do this.
    pub async fn pause(&self) -> anyhow::Result<RunRecord> {
        let (store, run) = self.open_run().await?;
        self.require_operator(&run, "pause a delegated run").await?;
        Ok(pause(&store, &run.id, Utc::now()).await?)
    }

    /// Continues the paused run of the project. Only the operator can do
    /// this.
    pub async fn resume(&self) -> anyhow::Result<RunRecord> {
        let (store, run) = self.open_run().await?;
        self.require_operator(&run, "continue a delegated run")
            .await?;
        Ok(resume(&store, &run.id, Utc::now()).await?)
    }

    /// Gives the bead `bead` of the run of the project to the operator: the
    /// run does not touch it again. Only the operator can do this.
    pub async fn takeover(&self, bead: &str) -> anyhow::Result<RunRecord> {
        let (store, run) = self.open_run().await?;
        let caller = self.require_operator(&run, "take a bead over").await?;
        let host = self.host((0, 0));
        let steps = self.steps(&store, &host, &caller);
        Ok(steps.takeover(&run.id, bead, Utc::now()).await?)
    }

    /// Releases the work of the manual or verified bead `bead` of the run of the
    /// project at its present commit ([`Steps::release`]). Only the operator can do this.
    pub async fn release(&self, bead: &str) -> anyhow::Result<BranchRelease> {
        let (store, run) = self.open_run().await?;
        let caller = self.require_operator(&run, "release a branch").await?;
        let host = self.host((0, 0));
        let steps = self.steps(&store, &host, &caller);
        Ok(steps.release(&run.id, bead, Utc::now()).await?)
    }

    /// Gives the bead `bead` of the run of the project to the operator with
    /// the reason `reason`. The coordinator does this.
    pub async fn escalate(&self, bead: &str, reason: String) -> anyhow::Result<RunRecord> {
        let (store, run) = self.open_run().await?;
        let caller = self.caller_of(Some(&run)).await?;
        let host = self.host((0, 0));
        let steps = self.steps(&store, &host, &caller);
        Ok(steps.escalate(&run.id, bead, reason, Utc::now()).await?)
    }

    /// Records the check of the coordinator for the bead `bead` of the run
    /// of the project. In a deliver run, this is the check of a fix. Gives
    /// the run too. Only the operator can verify a bead of a deliver run that
    /// the operator took over.
    pub async fn verify(
        &self,
        bead: &str,
        checks: Checks,
        note: Option<String>,
    ) -> anyhow::Result<(RunRecord, VerifyReport)> {
        let (store, run) = self.open_run().await?;
        let caller = self.caller_of(Some(&run)).await?;
        if run.mode == RunMode::Deliver {
            caller.check_coordinator(&run, "record a check")?;
        }
        let host = self.host((0, 0));
        let steps = self.steps(&store, &host, &caller);
        let now = Utc::now();
        let manual = run
            .beads
            .get(bead)
            .is_some_and(|entry| entry.state == BeadState::Manual);
        let report = match run.mode {
            RunMode::Deliver if manual => {
                self.require_operator(&run, "verify a bead that the operator took over")
                    .await?;
                let Checks::Passed { commit } = checks else {
                    bail!(
                        "the bead {bead} is yours, so a failed check has no effect. Correct the \
                         work, then record it with `--checks passed --commit <id>`"
                    );
                };
                steps
                    .verify_takeover(&run.id, bead, &commit, note, now)
                    .await?
            }
            RunMode::Deliver => steps.verify_fix(&run.id, bead, checks, note, now).await?,
            RunMode::Plan | RunMode::Implement => {
                steps.verify(&run.id, bead, checks, note, now).await?
            }
        };
        Ok((run, report))
    }

    /// The run of the project that is not ended and the caller, for a step
    /// of a deliver run. The caller must be the coordinator of the run or the
    /// operator. `what` names the step.
    async fn coordinated(
        &self,
        what: &'static str,
    ) -> anyhow::Result<(RunStore, RunRecord, StepCaller)> {
        let (store, run) = self.open_run().await?;
        let caller = self.caller_of(Some(&run)).await?;
        caller.check_coordinator(&run, what)?;
        Ok((store, run, caller))
    }

    fn steps<'s>(
        &'s self,
        store: &'s RunStore,
        host: &'s RuntimeHost<'a>,
        caller: &'s StepCaller,
    ) -> Steps<'s, RuntimeHost<'a>> {
        Steps {
            store,
            beads: self.beads,
            host,
            caller,
        }
    }

    /// All session records of the workspace, also of exited sessions.
    async fn sessions(&self) -> anyhow::Result<Vec<AgentSession>> {
        // Without the records, `bdm` would not know who made a commit.
        let runtime = self
            .runtime
            .context("the agent runtime is not available, so bdm cannot read the sessions")?;
        runtime.refresh().await?;
        let views = runtime.sessions().borrow().clone();
        Ok(views.iter().map(|view| view.session.clone()).collect())
    }

    /// Brings the verified commits of the deliver run of the project to its
    /// proposal branch.
    pub async fn integrate(&self) -> anyhow::Result<IntegrationReport> {
        let (store, run, _) = self.coordinated("integrate the beads").await?;
        let sessions = self.sessions().await?;
        let input = IntegrationInput {
            sessions: &sessions,
            always_permitted: &self.config.promote.always_permitted,
        };
        let runner = SystemRunner::default();
        Ok(integrate(&runner, &store, &run.id, &input, Utc::now()).await?)
    }

    /// Starts a review of the present head of the proposal with the agent
    /// that the operator chose at the start.
    pub async fn start_review(&self, size: (u16, u16)) -> anyhow::Result<ReviewEvidence> {
        let (store, run, caller) = self.coordinated("start a review").await?;
        let host = self.host_of(&run, size);
        let steps = self.steps(&store, &host, &caller);
        Ok(steps.start_review(&run.id, &run.worker, Utc::now()).await?)
    }

    /// Records the review session `session` that the run did not start, for
    /// example from `bdm review` of the operator.
    pub async fn record_review(&self, session: &str) -> anyhow::Result<ReviewEvidence> {
        let (store, run, caller) = self.coordinated("record a review").await?;
        let host = self.host((0, 0));
        let steps = self.steps(&store, &host, &caller);
        Ok(steps.record_review(&run.id, session, Utc::now()).await?)
    }

    /// Reads the result of the review session `session`.
    pub async fn complete_review(&self, session: &str) -> anyhow::Result<ReviewReport> {
        let (store, run, caller) = self.coordinated("complete a review").await?;
        let host = self.host((0, 0));
        let steps = self.steps(&store, &host, &caller);
        Ok(steps.complete_review(&run.id, session, Utc::now()).await?)
    }

    /// Records a finding of the completed review `session`.
    pub async fn add_finding(&self, session: &str, new: NewFinding) -> anyhow::Result<Finding> {
        let (store, run, caller) = self.coordinated("record a finding").await?;
        let host = self.host((0, 0));
        let steps = self.steps(&store, &host, &caller);
        let added = steps.record_findings(&run.id, session, vec![new], Utc::now());
        let added = added.await?.into_iter().next();
        added.context("bdm recorded no finding")
    }

    /// Answers the finding `finding`.
    pub async fn change_finding(
        &self,
        finding: u32,
        change: FindingChange,
    ) -> anyhow::Result<Finding> {
        let (store, run, caller) = self.coordinated("answer a finding").await?;
        let host = self.host((0, 0));
        let steps = self.steps(&store, &host, &caller);
        let changed = steps.change_finding(&run.id, finding, change, Utc::now());
        Ok(changed.await?)
    }

    /// Sends the problems of `choice` to the worker of the bead `bead`. A
    /// hold needs a decision that the operator answered. Gives the run too.
    pub async fn fix(
        &self,
        bead: &str,
        choice: FixChoice,
    ) -> anyhow::Result<(RunRecord, FixReport)> {
        let (store, run, caller) = self.coordinated("send a fix").await?;
        let hold = match choice.hold {
            Some((kind, decision)) => {
                let bd = workspace_bd(self.config, self.workspace);
                let answer = HoldAnswer::load(&bd, &decision).await?;
                Some(HoldFix { kind, answer })
            }
            None => None,
        };
        let request = FixRequest {
            findings: choice.findings,
            checks: choice.checks,
            hold,
            note: choice.note,
        };
        let host = self.host((0, 0));
        let steps = self.steps(&store, &host, &caller);
        let report = steps.fix(&run.id, bead, &request, Utc::now()).await?;
        Ok((run, report))
    }

    /// Starts a validation session for the present head of the proposal.
    pub async fn start_validation(&self, size: (u16, u16)) -> anyhow::Result<ValidationRun> {
        let (store, run, caller) = self.coordinated("start the checks").await?;
        let host = self.host_of(&run, size);
        let steps = self.steps(&store, &host, &caller);
        let started = steps.start_validation(&run.id, &run.worker, self.checks(), Utc::now());
        Ok(started.await?)
    }

    /// Reads the results of the validation session `session`.
    pub async fn complete_validation(&self, session: &str) -> anyhow::Result<ValidationReport> {
        let (store, run, caller) = self.coordinated("record the checks").await?;
        let host = self.host((0, 0));
        let steps = self.steps(&store, &host, &caller);
        let report = steps.complete_validation(&run.id, session, Utc::now());
        Ok(report.await?)
    }

    /// Writes the summary of the proposal of the deliver run `id`. Without
    /// `id`: the run of the project that is not ended. It makes no remote
    /// call.
    pub async fn summary(&self, id: Option<&str>) -> anyhow::Result<SummaryReport> {
        let store = self.store();
        let run = store.resolve_async(id).await?;
        self.caller_of(Some(&run))
            .await?
            .check_coordinator(&run, "write the summary")?;
        let (sessions, checks) = (self.sessions().await?, self.checks());
        let input = PublishInput {
            checks: &checks,
            sessions: &sessions,
        };
        let bd = workspace_bd(self.config, self.workspace);
        let publisher = Publisher {
            runner: &SystemRunner::default(),
            runs: &store,
            beads: &bd,
        };
        Ok(publisher.summary(&run.id, &input).await?)
    }

    /// Publishes the ready proposal of the run of the project with the
    /// authorization of the operator from the start of the run.
    pub async fn publish(&self) -> anyhow::Result<PublishReport> {
        let (store, run, _) = self.coordinated("publish the proposal").await?;
        let (sessions, checks) = (self.sessions().await?, self.checks());
        let input = PublishInput {
            checks: &checks,
            sessions: &sessions,
        };
        let bd = workspace_bd(self.config, self.workspace);
        let publisher = Publisher {
            runner: &SystemRunner::default(),
            runs: &store,
            beads: &bd,
        };
        Ok(publisher.publish(&run.id, &input, Utc::now()).await?)
    }

    /// Checks that the caller can reject the proposal of the run of the
    /// project, and gives this run for the question.
    pub async fn run_to_reject(&self) -> anyhow::Result<RunRecord> {
        let (_, run) = self.open_run().await?;
        self.require_operator(&run, "reject a proposal").await?;
        if run.mode != RunMode::Deliver {
            return Err(DelegateError::NotDeliverRun { id: run.id }.into());
        }
        Ok(run)
    }

    /// Ends the deliver run `id` because the operator refuses its proposal.
    /// All branches, worktrees and sessions stay. Only the operator can do
    /// this.
    pub async fn reject(&self, id: &str, reason: Option<&str>) -> anyhow::Result<RunRecord> {
        let store = self.store();
        let run = store.load_async(id).await?;
        self.require_operator(&run, "reject a proposal").await?;
        Ok(reject(&store, &run.id, reason, Utc::now()).await?)
    }

    /// Ends the run of the project. The operator and the coordinator of the
    /// run can do this. The function stops no session and writes nothing to
    /// `bd` or git.
    pub async fn handoff(&self) -> anyhow::Result<RunRecord> {
        let (store, run) = self.open_run().await?;
        let caller = self.caller_of(Some(&run)).await?;
        Ok(handoff(&store, &caller, &run.id, None, Utc::now()).await?)
    }

    /// The proposal of the plan run `run`: its text, and what an accept
    /// writes. The function writes nothing.
    pub async fn proposal(
        &self,
        store: &RunStore,
        run: &RunRecord,
    ) -> anyhow::Result<(String, ApplyPlan)> {
        check_plan_mode(run)?;
        let text = read_proposal(store, &run.id).await?.with_context(|| {
            format!(
                "the delegated run {} has no proposal. Its coordinator gives one with \
                 `bdm delegate propose`",
                run.id
            )
        })?;
        let plan = preview(store, self.beads, &run.id, &text).await?;
        Ok((text, plan))
    }

    /// The proposal of the plan run of the project for an accept
    /// ([`Delegation::proposal`]). Only the operator can do this.
    pub async fn proposal_to_accept(&self) -> anyhow::Result<(String, ApplyPlan)> {
        let (store, run) = self.open_run().await?;
        self.require_operator(&run, "accept a proposal").await?;
        self.proposal(&store, &run).await
    }

    /// The accept of the operator: writes the beads and the dependencies of
    /// the proposal `text` of the plan run of the project. `text` is the
    /// text that the operator read, so a later change of the proposal file
    /// has no effect. Only the operator can do this.
    pub async fn accept(&self, text: &str) -> anyhow::Result<ApplyReport> {
        let (store, run) = self.open_run().await?;
        self.require_operator(&run, "accept a proposal").await?;
        Ok(apply(&store, self.beads, &run.id, text, Utc::now()).await?)
    }

    fn require_runtime(&self) -> anyhow::Result<&'a Runtime> {
        self.runtime.context(
            "the agent runtime is not available, so a delegated run cannot start a session",
        )
    }
}

/// The problems that [`Delegation::fix`] sends.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FixChoice {
    /// The numbers of the findings.
    pub findings: Vec<u32>,
    /// The names of the failed checks.
    pub checks: Vec<String>,
    /// The kind of a hold and the id of the decision about it.
    pub hold: Option<(HoldKind, String)>,
    /// A note for the worker.
    pub note: Option<String>,
}

/// The sessions of `views` that review the proposal branch of `proposal` or
/// check its commits.
fn evidence_sessions(views: &[SessionView], proposal: &ProposalRecord) -> Vec<EvidenceSession> {
    let of = |view: &SessionView| {
        let session = &view.session;
        let (kind, commit) = match (&session.branch_review, &session.validation) {
            (Some(review), _) if review.branch == proposal.branch => {
                (EvidenceKind::Review, &review.head_oid)
            }
            (_, Some(check)) if check.run == proposal.run => {
                (EvidenceKind::Validation, &check.head_oid)
            }
            // A review of the pull request has no name of the branch.
            _ => {
                let review = session.review.as_ref()?;
                proposal.review(&session.name)?;
                (EvidenceKind::Review, &review.head_oid)
            }
        };
        Some(EvidenceSession {
            session: session.name.clone(),
            kind,
            commit: commit.clone(),
            status: view.status,
        })
    };
    views.iter().filter_map(of).collect()
}

/// The parts of the application that a delegated run uses, as owned
/// values: the TUI gives them to its background tasks.
#[derive(Clone)]
pub struct DelegateEnv {
    /// The settings.
    pub config: Arc<Config>,
    /// The directories of `bdm`.
    pub paths: Paths,
    /// The beads workspace directory.
    pub workspace: PathBuf,
    /// The project root.
    pub project_root: PathBuf,
    /// The beads client.
    pub beads: Arc<dyn BeadsClient>,
    /// The agent runtime. `None` when tmux does not work.
    pub runtime: Option<Runtime>,
    /// The value of `BDM_SESSION` of this process.
    pub caller: Option<String>,
}

impl DelegateEnv {
    /// The delegation of these parts.
    pub fn delegation(&self) -> Delegation<'_> {
        Delegation {
            config: &self.config,
            paths: &self.paths,
            workspace: &self.workspace,
            project_root: &self.project_root,
            beads: self.beads.as_ref(),
            runtime: self.runtime.as_ref(),
            caller: self.caller.clone(),
        }
    }

    /// The `bd` actor of the operator: the claimant of a new run.
    pub async fn claimant(&self) -> String {
        bd_actor(&self.project_root).await
    }
}

/// Writes the brief file and starts the coordinator session of `run`.
async fn start_coordinator(
    runtime: &Runtime,
    store: &RunStore,
    run: &RunRecord,
    size: (u16, u16),
) -> anyhow::Result<SessionIdentity> {
    let brief = write_brief(store, run).await?;
    let prompt = first_prompt(run, &brief)?;
    let agent = &run.coordinator;
    let options = StartOptions {
        size,
        worktree: None,
        // The operator can have a project session of their own.
        allow_more: true,
        agent: agent.agent.clone(),
        no_wrapper: false,
        branch: None,
        no_prompt: false,
        project_prompt: Some(prompt),
        model: agent.model.clone().map(ModelChoice::Model),
        effort: agent.effort.clone().map(EffortChoice::Level),
        caller: None,
        promotion: None,
        stage_confirmed: false,
        paths: None,
        no_earlier_work: false,
        unlock: false,
        slot: None,
        voyage: None,
        run: None,
    };
    let view = runtime.start_project_session_with(options).await?;
    Ok(SessionIdentity::of(&view.session))
}

/// Waits a short time. Returns the status of the session `name` when its
/// agent exited.
pub(crate) async fn exited_at_once(runtime: &Runtime, name: &str) -> Option<String> {
    let status = status_after_start(runtime, name).await?;
    (!status.is_live()).then(|| status.to_string())
}

/// Waits a short time. Returns the status of the session `name`.
pub(crate) async fn status_after_start(runtime: &Runtime, name: &str) -> Option<AgentStatus> {
    tokio::time::sleep(START_CHECK_DELAY).await;
    if let Err(error) = runtime.refresh().await {
        tracing::warn!(%error, "cannot refresh the sessions after a start");
    }
    Some(runtime.find_session(name)?.status)
}

/// What the first prompt of a worker shows. The run claimed the bead before.
/// `earlier_work`: the worktree has the work of an earlier worker.
pub(crate) fn worker_brief(bead: &BeadDetail, earlier_work: bool) -> BeadBrief {
    BeadBrief {
        title: bead.title.clone(),
        issue_type: bead.issue_type.clone(),
        content: Some(BeadContent {
            description: bead.description.clone().unwrap_or_default(),
            design: bead.design.clone().unwrap_or_default(),
            acceptance_criteria: bead.acceptance_criteria.clone().unwrap_or_default(),
            notes: bead.notes.clone().unwrap_or_default(),
            comment_count: bead.comment_count,
        }),
        claimed: true,
        earlier_work,
        note: None,
    }
}

/// The start options of a worker with the agent choice `worker` and the owner
/// `owner`. No operator confirms the stage of a worker, so its record gets the
/// stage `none`.
pub(crate) fn worker_options(
    worker: &RunAgent,
    size: (u16, u16),
    owner: Option<String>,
    values: StartValues,
) -> StartOptions {
    StartOptions {
        size,
        // Required: outside git the start fails. A worker never runs in
        // the project root.
        worktree: Some(true),
        allow_more: false,
        agent: worker.agent.clone(),
        no_wrapper: false,
        branch: None,
        no_prompt: false,
        project_prompt: None,
        model: worker.model.clone().map(ModelChoice::Model),
        effort: worker.effort.clone().map(EffortChoice::Level),
        caller: owner,
        promotion: values.promotion,
        stage_confirmed: false,
        paths: values.paths,
        no_earlier_work: false,
        unlock: false,
        slot: None,
        voyage: None,
        run: None,
    }
}

/// The start options of a worker of `run`. In a routed run, the recorded choice
/// `route` gives the agent, the model and the effort, and never the fixed
/// choice of the run.
fn options_of(
    runtime: &Runtime,
    run: &RunRecord,
    route: Option<&Route>,
    size: (u16, u16),
    values: StartValues,
) -> Result<StartOptions, String> {
    let owner = owner_of(run);
    let Some(route) = route else {
        return match run.routing {
            None => Ok(worker_options(&run.worker, size, owner, values)),
            Some(_) => Err("the run record does not have the profile of the worker".to_owned()),
        };
    };
    let traits = runtime.agents().get(&route.choice.agent);
    let traits = traits.map(AgentTraits::from);
    Ok(route_options(&route.choice, traits, size, owner, values))
}

/// The start options of a worker with the profile `profile`. The settings of
/// the agent give no model and no effort.
fn route_options(
    profile: &Profile,
    traits: Option<AgentTraits<'_>>,
    size: (u16, u16),
    owner: Option<String>,
    values: StartValues,
) -> StartOptions {
    let (model, effort) = profile.choices(traits);
    StartOptions {
        agent: Some(profile.agent.clone()),
        model: Some(model),
        effort: Some(effort),
        ..worker_options(&RunAgent::default(), size, owner, values)
    }
}

/// The checks of the profiles for a worker of a run: those of
/// `bdm start --profile`, and those of the start of a run with a fixed agent.
struct WorkerChecks {
    profiles: ProfileChecks,
    /// The agents that cannot start a worker.
    agents: BTreeMap<String, (Unsupported, String)>,
}

impl WorkerChecks {
    async fn load(
        config: &Config,
        paths: &Paths,
        runtime: &Runtime,
        ids: BTreeSet<&str>,
    ) -> anyhow::Result<Self> {
        let of_agents = ids.iter().map(async |id| {
            let refused = refused_worker(config, runtime, id).await?;
            Some(((*id).to_owned(), refused))
        });
        let of_agents = futures::future::join_all(of_agents);
        let profiles = ProfileChecks::load(paths, config, ids.clone());
        let (agents, profiles) = tokio::join!(of_agents, profiles);
        Ok(Self {
            profiles: profiles?,
            agents: agents.into_iter().flatten().collect(),
        })
    }

    fn check(&self, profile: &Profile) -> ProfileCheck {
        let of_agent = self.agents.get(&profile.agent);
        match (self.profiles.check(profile), of_agent) {
            (ProfileCheck::Unsupported(reason), _) => ProfileCheck::Unsupported(reason),
            (_, Some((reason, _))) => ProfileCheck::Unsupported(*reason),
            (check, None) => check,
        }
    }

    /// Why the profile cannot start a worker, with the error of the agent.
    fn refusal(&self, profile: &Profile) -> Option<String> {
        let ProfileCheck::Unsupported(reason) = self.check(profile) else {
            return None;
        };
        let of_agent = self.agents.get(&profile.agent);
        Some(match of_agent.filter(|(found, _)| *found == reason) {
            Some((_, error)) => error.clone(),
            None => reason.to_string(),
        })
    }
}

/// Why the agent `id` cannot start a worker of a run: the reason for the
/// output, and the error.
async fn refused_worker(
    config: &Config,
    runtime: &Runtime,
    id: &str,
) -> Option<(Unsupported, String)> {
    let worker = RunAgent {
        agent: Some(id.to_owned()),
        ..RunAgent::default()
    };
    if let Err(error) = check_worker_actor(config, &worker) {
        return Some((Unsupported::WorkerActor, error));
    }
    let cli = AgentCli::of(config, runtime.agents(), id)
        .ok_or_else(|| format!("no agent definition has the id {id}"));
    // The profile has its model and its effort, not the settings.
    let options = StartOptions {
        model: Some(ModelChoice::NoFlag),
        effort: Some(EffortChoice::NoFlag),
        ..worker_options(&worker, (0, 0), None, StartValues::default())
    };
    let error = check_agent_start(runtime, cli, &options).await.err()?;
    tracing::warn!(agent = id, %error, "this agent cannot start a worker");
    Some((Unsupported::CannotStart, error))
}

/// The owner of the workers of `run`. A worker is a helper session of the
/// coordinator (8.20), also when the operator runs the step.
fn owner_of(run: &RunRecord) -> Option<String> {
    run.coordinator_session.clone()
}

/// The state of the result file in the result directory `dir`. It blocks
/// the thread.
fn result_state(dir: &Path) -> ResultState {
    match read_result(dir) {
        Ok(text) if text.trim().is_empty() => ResultState::Empty,
        Ok(_) => ResultState::Present,
        Err(ResultError::Missing(_)) => ResultState::Missing,
        Err(error) => {
            tracing::warn!(%error, "bdm does not read this result file");
            ResultState::Unsafe
        }
    }
}

/// The time of the last write of the result file in the result directory
/// `dir`. It blocks the thread.
fn result_time(dir: &Path) -> Option<DateTime<Utc>> {
    let meta = std::fs::symlink_metadata(dir.join(RESULT_FILE_NAME)).ok()?;
    meta.modified().ok().map(DateTime::from)
}

/// The agent sessions after the last refresh of `runtime`.
pub(crate) async fn seen_sessions(runtime: &Runtime) -> Vec<SeenSession> {
    let in_tmux = runtime.tmux_sessions().await;
    let views = runtime.sessions().borrow().clone();
    let seen = views.iter().map(|view| {
        let session = &view.session;
        SeenSession {
            identity: SessionIdentity::of(session),
            bead: session.bead_id.clone(),
            owner: session.owner.clone(),
            status: view.status,
            in_tmux: in_tmux.contains(&session.name),
            ended_at: session.ended_at,
            worktree: session.worktree.clone(),
            is_review: session.is_review(),
        }
    });
    seen.collect()
}

/// Which head the worktree of a new worker can have at the check after its
/// start.
#[derive(Clone, Copy, Debug)]
pub(crate) enum StartHead {
    /// Only the start point ([`check_worker_start`]).
    Unmoved,
    /// Also commits after the commit in the session record, which `bdm` reads
    /// before the agent starts ([`check_adopted_start`]).
    CanAdvance,
}

/// The machine behind the steps of a run: the agent runtime, git and the
/// result files ([`WorkerHost`]).
pub struct RuntimeHost<'a> {
    runtime: Option<&'a Runtime>,
    paths: &'a Paths,
    project_root: &'a Path,
    beads: &'a dyn BeadsClient,
    config: &'a Config,
    store: RunStore,
    size: (u16, u16),
    /// The owner of a review or validation session.
    owner: Option<String>,
    /// The result of the refresh: false when it failed.
    refreshed: OnceCell<bool>,
}

impl RuntimeHost<'_> {
    /// Reads the sessions and the git state of their worktrees again, one
    /// time for each host. A host lives for one step. Returns false when
    /// `bdm` cannot read the sessions.
    async fn refresh(&self, runtime: &Runtime) -> bool {
        *self
            .refreshed
            .get_or_init(|| async {
                let refreshed = runtime.refresh().await;
                if let Err(error) = &refreshed {
                    tracing::warn!(%error, "cannot refresh the sessions");
                }
                runtime.refresh_worktrees().await;
                refreshed.is_ok()
            })
            .await
    }

    /// The promotion and the expected paths of a worker on `bead` (8.25, 8.26).
    pub(crate) async fn start_values(&self, bead: &BeadId) -> Result<StartValues, String> {
        read_for_session(&self.config.promote, self.beads, bead).await
    }

    /// Starts a worker on a claimed bead at the start point `point`. After an
    /// error, its session does not run.
    pub(crate) async fn start_worker(
        &self,
        bead: &BeadId,
        brief: &BeadBrief,
        point: &StartPoint,
        options: StartOptions,
    ) -> Result<Launched, String> {
        let runtime = self.runtime.ok_or("the agent runtime is not available")?;
        let begun = self.begin_worker(bead, brief, point, options, StartHead::Unmoved);
        let launched = begun.await?;
        let name = &launched.session.name;
        if let Some(status) = exited_at_once(runtime, name).await {
            return Err(format!("the agent in {name} exited at once: {status}"));
        }
        Ok(launched)
    }

    /// [`Self::start_worker`] without the check for an agent that exited at
    /// once. After an error, the session does not run.
    pub(crate) async fn begin_worker(
        &self,
        bead: &BeadId,
        brief: &BeadBrief,
        point: &StartPoint,
        options: StartOptions,
        start_head: StartHead,
    ) -> Result<Launched, String> {
        let runtime = self.runtime.ok_or("the agent runtime is not available")?;
        let options = StartOptions {
            no_earlier_work: true,
            ..options
        };
        let started = runtime
            .start_agent_with(bead.as_str(), brief, options)
            .await
            .map_err(|error| error.to_string())?;
        let session = started.view.session;
        let identity = SessionIdentity::of(&session);
        let name = session.name.clone();
        let base = session.base().map(str::to_owned);
        let Some(tree) = session.worktree else {
            stop(runtime, &name).await;
            return Err(format!("the session {name} has no worktree"));
        };
        // A branch that another worktree has checked out gives a new
        // branch at HEAD, without the commit of the blocker.
        if let StartPoint::Branch { branch, .. } = point
            && tree.branch != *branch
        {
            stop(runtime, &name).await;
            return Err(format!(
                "the session {name} got the branch {}, not the branch {branch} with the commit of \
                 the blocker. Another worktree has the branch {branch} checked out",
                tree.branch
            ));
        }
        // The session branch can get commits between the check of the
        // start point and the start of the worktree.
        let (root, base) = (self.project_root, base.as_deref());
        let checked = match start_head {
            StartHead::Unmoved => check_worker_start(root, &tree.path, point, base).await,
            StartHead::CanAdvance => {
                let start = session.start_commit.unwrap_or_default();
                check_adopted_start(root, &tree.path, &start, point, base)
                    .await
                    .map(|()| start)
            }
        };
        let base_commit = match checked {
            Ok(head) => head,
            Err(error) => {
                stop(runtime, &name).await;
                return Err(format!("the session {name} cannot do its work: {error}"));
            }
        };
        Ok(Launched {
            session: identity,
            worktree: Some(tree.path),
            branch: Some(tree.branch),
            base_commit: Some(base_commit),
            choice: None,
        })
    }

    /// Starts a worker in the worktree and on the branch of `earlier`.
    pub(crate) async fn continue_worker(
        &self,
        bead: &BeadId,
        brief: &BeadBrief,
        earlier: EarlierWork,
        options: StartOptions,
    ) -> Result<Launched, RestartError> {
        let runtime = self.runtime.ok_or_else(|| RestartError {
            reason: "the agent runtime is not available".to_owned(),
            session: None,
        })?;
        let launched = self.begin_again(bead, brief, earlier, options).await?;
        let name = &launched.session.name;
        if let Some(status) = exited_at_once(runtime, name).await {
            return Err(RestartError {
                reason: format!("the agent in {name} exited at once: {status}"),
                session: Some(launched.session),
            });
        }
        Ok(launched)
    }

    /// [`Self::continue_worker`] without the check for an agent that exited at
    /// once.
    pub(crate) async fn begin_again(
        &self,
        bead: &BeadId,
        brief: &BeadBrief,
        earlier: EarlierWork,
        options: StartOptions,
    ) -> Result<Launched, RestartError> {
        let failed = |reason: String| RestartError {
            reason,
            session: None,
        };
        let runtime = self.runtime;
        let runtime =
            runtime.ok_or_else(|| failed("the agent runtime is not available".to_owned()))?;
        let started = runtime
            .continue_agent_with(bead.as_str(), brief, &earlier, options)
            .await
            .map_err(|error| failed(error.to_string()))?;
        Ok(Launched {
            session: SessionIdentity::of(&started.view.session),
            worktree: Some(earlier.worktree.path),
            branch: Some(earlier.worktree.branch),
            base_commit: Some(earlier.start_commit),
            choice: None,
        })
    }
}

impl WorkerHost for RuntimeHost<'_> {
    async fn live_sessions(&self) -> BTreeMap<String, String> {
        let Some(runtime) = self.runtime else {
            return BTreeMap::new();
        };
        self.refresh(runtime).await;
        let sessions = runtime.sessions().borrow().clone();
        let mut live: BTreeMap<_, _> = sessions
            .iter()
            .filter(|view| view.is_live() && !view.session.bead_id.is_empty())
            .map(|view| (view.session.bead_id.clone(), view.session.name.clone()))
            .collect();
        match runtime.voyage_owners().await {
            Ok(owners) => live.extend(owners),
            Err(error) => tracing::warn!(%error, "cannot read voyage owners"),
        }
        live
    }

    async fn route_facts(&self, run: &RunRecord, tasks: &[Task]) -> Result<RouteFacts, String> {
        let runtime = self.runtime.ok_or("the agent runtime is not available")?;
        let policy = run.routing.as_ref();
        let policy = policy.ok_or("the run has no approved profiles")?;
        // A process in the sandbox of an agent only reads, as `bdm capacity`.
        let writable = check_writable(self.paths).await.is_ok();
        let refresh = async {
            if writable {
                capacity::refresh(self.paths, self.config).await;
            }
        };
        let workers = async {
            if writable {
                capacity::workers(Some(runtime)).await
            } else {
                Err(Reason::NoAccess)
            }
        };
        let ids = tasks
            .iter()
            .flat_map(|task| policy.candidate_agents(task, None));
        let checks = WorkerChecks::load(self.config, self.paths, runtime, ids.collect());
        let ((), workers, checks) = tokio::join!(refresh, workers, checks);
        let checks = checks.map_err(|error| format!("{error:#}"))?;
        let report = capacity::read(self.paths, workers).await;
        Ok(RouteFacts {
            report: report.map_err(|error| format!("{error:#}"))?,
            allowed: self.config.routing.allowed_profiles.clone(),
            check: Box::new(move |profile| checks.check(profile)),
        })
    }

    async fn start_point(
        &self,
        bead: &str,
        after: &[Prerequisite],
    ) -> Result<StartPoint, StartPointError> {
        let values = self.start_values(&BeadId::from(bead)).await;
        let values = values.map_err(StartPointError::Read)?;
        let base = values.promotion.as_ref().map(|p| p.base.as_str());
        let dir = &self.config.agent.worktree_dir;
        prepare_start_point(self.project_root, bead, after, base, dir).await
    }

    async fn check_blockers(&self, bead: &DependentBead) -> BlockerCheck {
        let id = BeadId::from(bead.manual.bead.as_str());
        let values = match self.start_values(&id).await {
            Ok(values) => values,
            Err(error) => return unknown_blockers(bead, &error),
        };
        let base = values.promotion.as_ref().map(|p| p.base.as_str());
        check_blockers(self.project_root, bead, base, &self.runtime).await
    }

    async fn check_old_branch(&self, bead: &str, after: &[Prerequisite]) -> Option<String> {
        // `bd` gets a question only for a bead with a branch.
        if !has_session_branch(self.project_root, bead).await {
            return None;
        }
        // The start point reports a promotion that bdm cannot read.
        let values = self.start_values(&BeadId::from(bead)).await.ok()?;
        let base = values.promotion.as_ref().map(|p| p.base.as_str());
        let dir = &self.config.agent.worktree_dir;
        check_old_branch(self.project_root, bead, after, base, dir).await
    }

    async fn launch(&self, request: WorkerRequest<'_>) -> Result<Launched, String> {
        let runtime = self.runtime.ok_or("the agent runtime is not available")?;
        let detail = request.bead;
        let brief = worker_brief(detail, false);
        let values = self.start_values(&detail.id).await?;
        let options = options_of(runtime, request.run, request.route, self.size, values)?;
        self.start_worker(&detail.id, &brief, request.start_point, options)
            .await
    }

    async fn restart(&self, request: RestartRequest<'_>) -> Result<Launched, RestartError> {
        let failed = |reason: String| RestartError {
            reason,
            session: None,
        };
        let runtime = self.runtime;
        let runtime =
            runtime.ok_or_else(|| failed("the agent runtime is not available".to_owned()))?;
        let (run, detail) = (request.run, request.bead);
        let values = self.start_values(&detail.id).await.map_err(failed)?;
        let options = options_of(runtime, run, request.route, self.size, values);
        let options = options.map_err(failed)?;
        let earlier = EarlierWork {
            session: request.gone.name.clone(),
            worktree: Worktree {
                path: request.worktree.to_path_buf(),
                branch: request.branch.to_owned(),
                chosen: false,
            },
            head: request.head.to_owned(),
            start_commit: request.base_commit.to_owned(),
        };
        let brief = worker_brief(detail, true);
        self.continue_worker(&detail.id, &brief, earlier, options)
            .await
    }

    async fn check_adoption(&self, request: AdoptRequest<'_>) -> Result<Launched, String> {
        let runtime = self.runtime.ok_or("the agent runtime is not available")?;
        let name = &request.session.name;
        let view = runtime.find_session(name).filter(|view| {
            SessionIdentity::of(&view.session).is_same(request.session)
                && view.session.bead_id == request.bead
        });
        let session = view
            .ok_or_else(|| format!("the session {name} is gone"))?
            .session;
        let tree = session.worktree.as_ref();
        let tree = tree.ok_or_else(|| format!("the session {name} has no worktree"))?;
        if let Some(point) = request.start_point {
            if let StartPoint::Branch { branch, .. } = point
                && tree.branch != *branch
            {
                return Err(format!(
                    "the session {name} has the branch {}, not the branch {branch} with the commit \
                     of the blocker",
                    tree.branch
                ));
            }
            let start = session.start_commit.as_deref().unwrap_or_default();
            check_adopted_start(self.project_root, &tree.path, start, point, session.base())
                .await
                .map_err(|error| format!("the session {name} cannot do its work: {error}"))?;
        }
        Ok(Launched {
            session: request.session.clone(),
            worktree: Some(tree.path.clone()),
            branch: Some(tree.branch.clone()),
            base_commit: session.start_commit.clone(),
            choice: Some(Profile {
                agent: session.agent.clone(),
                model: session.model.clone().unwrap_or_default(),
                effort: session.effort.clone().unwrap_or_default(),
            }),
        })
    }

    async fn start_coordinator(&self, run: &RunRecord) -> Result<SessionIdentity, String> {
        let runtime = self.runtime.ok_or("the agent runtime is not available")?;
        start_coordinator(runtime, &self.store, run, self.size)
            .await
            .map_err(|error| format!("{error:#}"))
    }

    async fn exited_at_once(&self, session: &str) -> Option<String> {
        exited_at_once(self.runtime?, session).await
    }

    async fn facts(&self, session: &str) -> SessionFacts {
        let Some(runtime) = self.runtime else {
            return SessionFacts::unknown();
        };
        self.refresh(runtime).await;
        let found = runtime.find_session(session);
        let Some(view) = found.filter(|view| view.session.name == session) else {
            return SessionFacts::unknown();
        };
        let dir = self.paths.session_result_dir(session);
        let read = move || (result_state(&dir), result_time(&dir));
        let (result, result_at) = tokio::task::spawn_blocking(read)
            .await
            .unwrap_or((ResultState::Unsafe, None));
        SessionFacts {
            identity: Some(SessionIdentity::of(&view.session)),
            status: Some(view.status),
            result,
            result_at,
            worktree: match view.worktree_state {
                Some(WorktreeState::Known(counts)) => Some(counts),
                Some(WorktreeState::Unknown) | None => None,
            },
        }
    }

    async fn sessions(&self) -> Option<Vec<SeenSession>> {
        let runtime = self.runtime?;
        if !self.refresh(runtime).await {
            return None;
        }
        Some(seen_sessions(runtime).await)
    }

    async fn git_facts(&self, queries: &[GitQuery]) -> Vec<GitFacts> {
        read_git_facts(self.project_root, queries).await
    }

    async fn send(&self, session: &str, text: &str) -> Result<(), String> {
        let runtime = self.runtime.ok_or("the agent runtime is not available")?;
        runtime
            .send_prompt(session, text)
            .await
            .map_err(|error| error.to_string())
    }
}

/// Starts and reads the review sessions of a deliver run. The session of a
/// worker of the source run is still a helper session of the coordinator of
/// that run. `bdm` finds, reads and prompts a session by its name, so the
/// owner makes no difference here.
impl DeliverHost for RuntimeHost<'_> {
    async fn start_review(&self, request: ReviewRequest<'_>) -> Result<ReviewSession, String> {
        let runtime = self.runtime.ok_or("the agent runtime is not available")?;
        // Only a helper session gets a result file.
        let Some(owner) = self.owner.clone() else {
            return Err("the deliver run has no coordinator session".to_owned());
        };
        let review = runtime
            .branch_review(request.branch, Some(request.base))
            .await
            .map_err(|error| error.to_string())?;
        if review.head_oid != request.commit {
            return Err(format!(
                "the branch {} is at the commit {}, not at the commit {}",
                request.branch, review.head_oid, request.commit
            ));
        }
        let mut options = worker_options(
            request.agent,
            self.size,
            Some(owner),
            StartValues::default(),
        );
        // A review session always gets its own detached worktree.
        options.worktree = None;
        // The proposal can have more than one bead, so the session gets none.
        let started = runtime
            .start_branch_review("", &review, options)
            .await
            .map_err(|error| error.to_string())?;
        let name = started.view.session.name;
        if let Some(status) = exited_at_once(runtime, &name).await {
            return Err(format!("the agent in {name} exited at once: {status}"));
        }
        let found = self.review_session(&name).await;
        found.ok_or_else(|| format!("bdm does not find the session {name} after its start"))
    }

    async fn review_session(&self, session: &str) -> Option<ReviewSession> {
        let runtime = self.runtime?;
        self.refresh(runtime).await;
        let record = runtime.find_session(session)?.session;
        if record.name != session {
            return None;
        }
        let (pull_request, base, commit) = match (record.branch_review, record.review) {
            (Some(review), _) => {
                let base = review_base(self.project_root, &review.base, &review.head_oid).await;
                let base = base.inspect_err(|error| {
                    tracing::warn!(session, %error, "cannot read the base of a review");
                });
                (None, Some(base.ok()?), review.head_oid)
            }
            (None, Some(review)) => (Some(review.number), None, review.head_oid),
            (None, None) => return None,
        };
        Some(ReviewSession {
            session: record.name,
            agent: record.agent,
            model: record.model,
            pull_request,
            base,
            commit,
        })
    }

    async fn result(&self, session: &str) -> SessionResult {
        let path = self.paths.session_result_file(session);
        let dir = self.paths.session_result_dir(session);
        let read = tokio::task::spawn_blocking(move || read_result_file(&dir)).await;
        let (text, modified) = match read {
            Ok(Ok((text, modified))) => (Some(text), Some(modified.into())),
            Ok(Err(_)) | Err(_) => (None, None),
        };
        SessionResult {
            path,
            modified,
            text,
        }
    }
}

/// Starts and reads the validation sessions of a deliver run. No function
/// runs a command of a check: only `bdm run-checks` in the sandbox of the
/// session does.
impl ValidationHost for RuntimeHost<'_> {
    async fn start_validation(
        &self,
        request: ValidationRequest<'_>,
    ) -> Result<ValidationSession, String> {
        let runtime = self.runtime.ok_or("the agent runtime is not available")?;
        let owner = self.owner.clone();
        let mut options = worker_options(request.agent, self.size, owner, StartValues::default());
        // The session always gets its own detached worktree.
        options.worktree = None;
        let started = runtime
            .start_validation(request.brief, options)
            .await
            .map_err(|error| error.to_string())?;
        let name = started.view.session.name;
        if let Some(status) = exited_at_once(runtime, &name).await {
            return Err(format!("the agent in {name} exited at once: {status}"));
        }
        let found = self.validation_session(&name).await;
        found.ok_or_else(|| format!("bdm does not find the session {name} after its start"))
    }

    async fn validation_session(&self, session: &str) -> Option<ValidationSession> {
        let runtime = self.runtime?;
        self.refresh(runtime).await;
        let record = runtime.find_session(session)?.session;
        if record.name != session {
            return None;
        }
        let validation = record.validation?;
        let sandboxed = record.sandbox == Some(true);
        Some(ValidationSession {
            session: record.name,
            agent: record.agent,
            run: validation.run,
            commit: validation.head_oid,
            sandbox: sandboxed.then_some(validation.sandbox),
        })
    }

    async fn check_report(&self, session: &str) -> Result<Option<String>, String> {
        let dir = self.paths.session_result_dir(session);
        tokio::task::spawn_blocking(move || check_report(&dir))
            .await
            .map_err(|error| error.to_string())?
    }

    async fn validation_tree(&self, session: &str) -> Result<TreeState, String> {
        let runtime = self.runtime.ok_or("the agent runtime is not available")?;
        let state = runtime.worktree_head(session).await;
        let (head, changed) = state.map_err(|error| error.to_string())?;
        Ok(TreeState { head, changed })
    }
}

/// The results file of a validation session in its result directory `dir`.
/// `None`: no file. A link, another file type and a file that is too large
/// give an error.
fn check_report(dir: &Path) -> Result<Option<String>, String> {
    match read_untrusted_file(dir, CHECK_REPORT_FILE_NAME) {
        Ok((text, _)) => Ok(Some(text)),
        Err(ResultError::Missing(_)) => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

/// Stops a worker session that this process started a moment before.
async fn stop(runtime: &Runtime, name: &str) {
    if let Err(error) = runtime.stop_agent(name).await {
        tracing::warn!(session = name, %error, "cannot stop a worker that cannot do its work");
    }
}

/// The run of `status` as JSON, for `bdm delegate status --json`.
pub fn status_json(status: &RunStatus) -> Value {
    let workers: Vec<Value> = status
        .workers
        .iter()
        .map(|worker| {
            // The commit that a check of the coordinator examines.
            let head = match &worker.outcome {
                Some(WorkerOutcome::ReadyForCheck { commit }) => Some(commit.as_str()),
                _ => None,
            };
            let mut value = json!({
                "bead": worker.bead,
                "title": worker.title,
                "state": worker.entry.state.as_str(),
                "attempts": worker.entry.attempts,
                "session": worker.entry.session,
                "status": worker.status.map(|status| status.label().to_lowercase()),
                "outcome": worker.outcome.as_ref().map(|outcome| outcome.name()),
                "facts": worker.outcome.as_ref().map(ToString::to_string),
                "head": head,
                "worktree": worker.entry.worktree,
                "branch": worker.entry.branch,
                "commit": worker.entry.commit,
                "note": worker.entry.note,
            });
            add_launches(&mut value, &status.run, Some(&worker.entry));
            value
        })
        .collect();
    let can_start: Vec<Value> = status
        .selection
        .starts
        .iter()
        .map(|start| json!({"bead": start.bead, "title": start.title, "attempt": start.attempt}))
        .collect();
    let mut value = json!({
        "id": status.run.id,
        "mode": status.run.mode.as_str(),
        "state": status.run.state.as_str(),
        "goal": status.run.goal,
        "scope": status.run.scope,
        "limits": status.run.limits,
        "coordinator_session": status.run.coordinator_session,
        "coordinator_status": status.coordinator.map(|status| status.label().to_lowercase()),
        "note": status.run.note,
        "beads": workers,
        "can_start": can_start,
        "held": held_json(&status.selection.held),
        "applied": status.run.applied,
    });
    if let Some(policy) = &status.run.routing {
        value["routing"] = json!(policy);
    }
    if status.run.mode == RunMode::Deliver {
        value["source_run"] = json!(status.run.source_run);
        value["deliver"] = match &status.deliver {
            Some(Ok(deliver)) => deliver_json(deliver),
            Some(Err(error)) => json!({ "error": error }),
            None => Value::Null,
        };
    }
    value
}

/// Adds the choice of each launch of a bead to its JSON object `value`, only
/// in a routed run. A retry goes to the session of the launch before it.
fn add_launches(value: &mut Value, run: &RunRecord, entry: Option<&BeadEntry>) {
    if run.routing.is_none() {
        return;
    }
    let history = entry.map_or(&[][..], |entry| &entry.history);
    let launches = history
        .iter()
        .filter(|attempt| attempt.kind != AttemptKind::Retry)
        .filter_map(|attempt| {
            let mut launch = json!(attempt.route.as_ref()?);
            launch["attempt"] = json!(attempt.number);
            Some(launch)
        });
    value["launches"] = launches.collect();
}

/// The proposal, the verdict with all reasons, the evidence and the next
/// steps of a deliver run as JSON.
fn deliver_json(status: &DeliverStatus) -> Value {
    let facts = &status.facts;
    let commit = match &status.verdict {
        Verdict::Ready { commit } => Some(commit),
        Verdict::NotReady(_) => None,
    };
    let reasons: Vec<Value> = status
        .verdict
        .reasons()
        .iter()
        .map(|reason| json!({"name": reason.name(), "text": reason.to_string()}))
        .collect();
    let decisions: Vec<Value> = facts
        .decisions
        .iter()
        .map(|decision| {
            json!({
                "id": decision.id,
                "title": decision.title,
                "state": decision.state,
                "open": decision.is_open(),
            })
        })
        .collect();
    let sessions: Vec<Value> = status
        .sessions
        .iter()
        .map(|session| {
            json!({
                "session": session.session,
                "kind": session.kind.as_str(),
                "commit": session.commit,
                "status": session.status.label().to_lowercase(),
                "recorded": status.is_recorded(session),
            })
        })
        .collect();
    json!({
        "verdict": {"ready": commit.is_some(), "commit": commit, "reasons": reasons},
        "proposal": facts.proposal,
        "branch_commit": facts.branch,
        "configured_checks": status.checks,
        "decisions": decisions,
        "sessions": sessions,
        "failed_comments": status.failed_comments(),
        "next_steps": status.next_steps(),
    })
}

/// The held beads as JSON: the bead, the name of the reason and its text. A
/// capacity hold also has its candidates and the next known reset.
pub fn held_json(held: &[beadmux_core::delegate::Held]) -> Vec<Value> {
    held.iter()
        .map(|held| {
            let mut value = json!({
                "bead": held.bead,
                "title": held.title,
                "reason": held.reason.name(),
                "text": held.reason.to_string(),
                "needs_operator": held.reason.needs_operator(),
            });
            if let HoldReason::Capacity(answer) = &held.reason {
                let mut answer = json!(answer);
                let parts = ["sampled_at", "task", "rejected", "next_reset", "gaps"];
                if let Some(fields) = answer.as_object_mut() {
                    fields.retain(|name, _| parts.contains(&name.as_str()));
                }
                value["capacity"] = answer;
            }
            value
        })
        .collect()
}

/// Test data: a run record and a run with the state of its work.
#[cfg(test)]
pub mod fixtures {
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};

    use beadmux_beads::fake::bead;
    use beadmux_core::config::CheckConfig;
    use beadmux_core::delegate::deliver::{
        BaseRevision, CheckEvidence, CheckResult, DeliverStatus, EvidenceSession, NewProposal,
        PROPOSAL_VERSION, ProposalBead, ProposalFacts, ProposalRecord, Publication,
        PublishAuthority, PublishRemote, ReviewEvidence, ReviewState, proposal_branch,
    };
    use beadmux_core::delegate::{
        Action, Attempt, AttemptKind, AttemptPhase, BeadEntry, BeadReport, BeadState, BranchFact,
        CoordinatorFinding, CoordinatorReport, Finding, GitFacts, Held, HoldReason,
        PendingQuestion, QuestionState, RUN_VERSION, Reconciliation, Relation, Route, RouteCode,
        RunAgent, RunLimits, RunMode, RunRecord, RunScope, RunState, RunStatus, SeenSession,
        Selection, SessionIdentity, Start, TreeFact, WorkerOutcome, WorkerStatus, summarize,
    };
    use beadmux_core::routing::{Complexity, Profile, Task};
    use beadmux_core::{AgentStatus, Config};
    use chrono::{DateTime, TimeDelta, TimeZone, Utc};

    use super::recovery::{RecoveryPlan, RecoveryRequest, plan};
    use super::{
        DeliverFacts, DeliverOptions, DeliverSource, StartFacts, StartPlan, StartRequest,
        StepCaller, check_start,
    };

    pub fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 20, 10, 0, 0)
            .single()
            .unwrap_or_default()
    }

    /// An active run of `mode` on the epic `epic` with the coordinator
    /// session `session`.
    pub fn run_record(mode: RunMode, epic: &str, session: Option<&str>) -> RunRecord {
        RunRecord {
            version: RUN_VERSION,
            id: "run-0123abcd".to_owned(),
            mode,
            source_run: None,
            state: RunState::Active,
            goal: "Do the epic.".to_owned(),
            scope: RunScope {
                epic: Some(epic.to_owned()),
                beads: Vec::new(),
            },
            limits: RunLimits {
                max_workers: 2,
                max_attempts: 2,
            },
            coordinator: RunAgent::default(),
            coordinator_session: session.map(str::to_owned),
            coordinator_start: None,
            coordinator_intent: None,
            replaced: Vec::new(),
            worker: RunAgent::default(),
            claimant: "Operator".to_owned(),
            project_root: PathBuf::from("/repo"),
            created_at: now(),
            updated_at: now(),
            ended_at: None,
            note: None,
            beads: BTreeMap::new(),
            applied: BTreeMap::new(),
            decisions: Vec::new(),
            last_visit: None,
            routing: None,
        }
    }

    /// A plan run on the epic `bdtest-hkd` with its coordinator.
    pub fn plan_status() -> RunStatus {
        RunStatus {
            run: run_record(RunMode::Plan, "bdtest-hkd", Some("bdm-root-demo")),
            coordinator: Some(AgentStatus::Idle),
            workers: Vec::new(),
            selection: Selection::default(),
            deliver: None,
        }
    }

    /// An implement run after a reboot. The coordinator is gone. The bead
    /// `.1` is verified, a worker lives on `.2`, the worker of `.3` is gone
    /// and its worktree has changes, another session has the name of the
    /// worker of `.4`, and the operator took `.5` over. The run has one
    /// open question. The last visit was 10 minutes after the start.
    pub fn reconciliation() -> Reconciliation {
        let mut run = run_record(RunMode::Implement, "bdtest-hkd", None);
        let at = |minute: i64| now() + TimeDelta::minutes(minute);
        let identity = |name: &str, minute: i64| SessionIdentity {
            name: name.to_owned(),
            started_at: Some(at(minute)),
            resume_id: None,
        };
        run.set_coordinator(identity("bdm-root-demo", 0));
        run.last_visit = Some(at(10));
        let seen = |name: &str, minute: i64, status: AgentStatus, in_tmux: bool| SeenSession {
            identity: identity(name, minute),
            bead: String::new(),
            owner: None,
            status,
            in_tmux,
            ended_at: None,
            worktree: None,
            is_review: false,
        };
        let exited = AgentStatus::Exited { code: None };
        let mut reports = Vec::new();
        let mut add = |n: i64, title: &str, state, finding, worker, git, actions| {
            let id = format!("bdtest-hkd.{n}");
            let session = format!("bdm-bdtest-hkd_{n}");
            let mut entry = BeadEntry::new(state, at(n));
            entry.attempts = 1;
            entry.session = Some(session.clone());
            entry.sessions = vec![session.clone()];
            entry.worktree = Some(PathBuf::from(format!("/repo/.bdm/worktrees/{session}")));
            entry.branch = Some(format!("bead/{id}"));
            entry.commit = (state == BeadState::Verified).then(|| "0123abc".to_owned());
            // The worker of the bead `.n` started 5n minutes after the run.
            entry.history = vec![Attempt {
                session: Some(identity(&session, 5 * n)),
                ..Attempt::new(1, AttemptKind::Start, AttemptPhase::Launched, at(5 * n))
            }];
            run.beads.insert(id.clone(), entry);
            let worker: Option<(AgentStatus, bool)> = worker;
            reports.push(BeadReport {
                bead: id,
                title: title.to_owned(),
                state,
                finding,
                worker: worker.map(|(status, in_tmux)| seen(&session, 5 * n, status, in_tmux)),
                git,
                actions,
            });
        };
        add(
            1,
            "Login form",
            BeadState::Verified,
            Finding::Verified,
            None,
            None,
            vec![],
        );
        add(
            2,
            "Session store",
            BeadState::Running,
            Finding::Working,
            Some((AgentStatus::Running, true)),
            None,
            vec![Action::Attach, Action::Takeover],
        );
        add(
            3,
            "Logout button",
            BeadState::Running,
            Finding::WorkerGone { has_work: true },
            Some((exited, false)),
            Some(GitFacts {
                worktree: TreeFact::Present {
                    uncommitted: 2,
                    on_branch: true,
                },
                branch: BranchFact::Head {
                    commit: "4567def".to_owned(),
                    base: Relation::Has { ahead: 1 },
                    result: Relation::NotAsked,
                },
            }),
            vec![Action::Restart, Action::Takeover],
        );
        add(
            4,
            "Password reset",
            BeadState::Running,
            Finding::ReusedName {
                session: "bdm-bdtest-hkd_4".to_owned(),
            },
            None,
            None,
            vec![Action::Inspect, Action::Takeover],
        );
        add(
            5,
            "Session expiry",
            BeadState::Manual,
            Finding::Manual,
            None,
            None,
            vec![],
        );
        let read_at = at(60);
        let coordinator = seen("bdm-root-demo", 0, exited, false);
        let mut summary = summarize(&run, &reports, Some(&coordinator), Some(&[]), None, read_at);
        summary.questions = Some(vec![PendingQuestion {
            record: "bdtest-q1".to_owned(),
            bead: Some("bdtest-hkd.2".to_owned()),
            title: "Which format?".to_owned(),
            asked_at: at(20),
            state: QuestionState::Open,
        }]);
        Reconciliation {
            run,
            read_at,
            step_active: false,
            coordinator: CoordinatorReport {
                finding: CoordinatorFinding::Gone,
                session: Some(coordinator),
                actions: vec![Action::ReplaceCoordinator, Action::Handoff],
            },
            beads: reports,
            summary,
        }
    }

    /// The plan of `request` on the run `found`.
    pub fn recovery_plan(found: &Reconciliation, request: RecoveryRequest) -> RecoveryPlan {
        plan(found, request).unwrap()
    }

    /// A run that needs nothing from the operator: a coordinator and one
    /// worker live, and one bead is verified.
    pub fn healthy_reconciliation() -> Reconciliation {
        let mut found = reconciliation();
        found.coordinator.finding = CoordinatorFinding::Live(AgentStatus::Idle);
        found.coordinator.actions = vec![Action::Attach, Action::Handoff];
        found.beads.truncate(2);
        found.summary.blockers.clear();
        found
    }

    /// An implement run on the epic `bdtest-hkd`: the bead `.1` is
    /// verified, a worker runs on `.2`, a dispatch can start the
    /// independent bead `.4`, and three beads do not start now: `.3` waits
    /// for the check of `.2`, `.5` has an area in use, and `.6` has an
    /// assignee.
    pub fn implement_status() -> RunStatus {
        let mut run = run_record(RunMode::Implement, "bdtest-hkd", Some("bdm-root-demo"));
        let entry = |state: BeadState, id: &str| {
            let mut entry = BeadEntry::new(state, now());
            let session = format!("bdm-{}", id.replace('.', "_"));
            entry.attempts = 1;
            entry.session = Some(session.clone());
            entry.worktree = Some(PathBuf::from(format!("/repo/.bdm/worktrees/{session}")));
            entry.sessions = vec![session];
            entry.branch = Some(format!("bead/{id}"));
            entry
        };
        let mut verified = entry(BeadState::Verified, "bdtest-hkd.1");
        verified.commit = Some("0123abc".to_owned());
        let running = entry(BeadState::Running, "bdtest-hkd.2");
        run.beads
            .insert("bdtest-hkd.1".to_owned(), verified.clone());
        run.beads.insert("bdtest-hkd.2".to_owned(), running.clone());
        let held = |id: &str, title: &str, reason: HoldReason| Held {
            bead: id.to_owned(),
            title: title.to_owned(),
            reason,
        };
        RunStatus {
            run,
            coordinator: Some(AgentStatus::Running),
            workers: vec![
                WorkerStatus {
                    bead: "bdtest-hkd.1".to_owned(),
                    title: "Login form".to_owned(),
                    entry: verified,
                    status: Some(AgentStatus::Idle),
                    outcome: Some(WorkerOutcome::ReadyForCheck {
                        commit: "0123abc".to_owned(),
                    }),
                },
                WorkerStatus {
                    bead: "bdtest-hkd.2".to_owned(),
                    title: "Session store".to_owned(),
                    entry: running,
                    status: Some(AgentStatus::Running),
                    outcome: Some(WorkerOutcome::Working),
                },
            ],
            selection: Selection {
                starts: vec![Start {
                    bead: "bdtest-hkd.4".to_owned(),
                    title: "Password reset".to_owned(),
                    attempt: 1,
                    after: Vec::new(),
                    warning: None,
                }],
                held: vec![
                    held(
                        "bdtest-hkd.3",
                        "Logout button",
                        HoldReason::Unverified {
                            by: vec!["bdtest-hkd.2".to_owned()],
                        },
                    ),
                    held(
                        "bdtest-hkd.5",
                        "Session expiry",
                        HoldReason::Overlap {
                            with: "bdtest-hkd.2".to_owned(),
                            area: "store".to_owned(),
                        },
                    ),
                    held(
                        "bdtest-hkd.6",
                        "Audit log",
                        HoldReason::Owned {
                            assignee: "alice".to_owned(),
                        },
                    ),
                ],
            },
            deliver: None,
        }
    }

    /// The recorded choice of a worker.
    pub fn route() -> Route {
        Route {
            profile: "deep".to_owned(),
            choice: Profile {
                agent: "claude".to_owned(),
                model: "model-a".to_owned(),
                effort: "high".to_owned(),
            },
            task: Task {
                kind: "fix".to_owned(),
                complexity: Complexity::Complex,
            },
            code: RouteCode::Preferred,
            reason: "the first profile of the list has capacity".to_owned(),
            at: now(),
        }
    }

    /// [`implement_status`] of a routed run: the worker of `bdtest-hkd.2` has
    /// its second attempt, which is a retry.
    pub fn routed_status() -> RunStatus {
        let mut status = implement_status();
        let approval = crate::recommend::tests::fix_routing().approve(&BTreeMap::new());
        status.run.routing = Some(approval.unwrap().policy);
        status.run.version = beadmux_core::delegate::ROUTED_RUN_VERSION;
        let session = SessionIdentity::unknown("bdm-bdtest-hkd_2");
        let attempt = |number: u8, kind: AttemptKind| Attempt {
            session: Some(session.clone()),
            route: Some(route()),
            ..Attempt::new(number, kind, AttemptPhase::Launched, now())
        };
        let entry = &mut status.workers[1].entry;
        entry.attempts = 2;
        entry.history = vec![
            attempt(1, AttemptKind::Start),
            attempt(2, AttemptKind::Retry),
        ];
        let entry = entry.clone();
        status.run.beads.insert("bdtest-hkd.2".to_owned(), entry);
        status
    }

    pub fn oid(digit: char) -> String {
        digit.to_string().repeat(40)
    }

    /// The beads of a proposal: `bdtest-hkd.1` at the commit `1` and
    /// `bdtest-hkd.2` at the commit `2`, on the base `a`.
    pub fn new_proposal(authorized: bool) -> NewProposal {
        let bead = |id: &str, digit| ProposalBead {
            bead: id.to_owned(),
            session: Some(format!("bdm-{}", id.replace('.', "_"))),
            branch: format!("bead/{id}"),
            verified: oid(digit),
            integrated: None,
            commits: Vec::new(),
            fix: None,
        };
        NewProposal {
            base: BaseRevision {
                branch: "main".to_owned(),
                commit: oid('a'),
                moved_to: None,
            },
            beads: vec![bead("bdtest-hkd.1", '1'), bead("bdtest-hkd.2", '2')],
            authority: authorized.then(|| PublishAuthority {
                remote: "origin".to_owned(),
                url: "git@github.test:acme/app.git".to_owned(),
                target: "main".to_owned(),
            }),
        }
    }

    /// The choices of the start form: two source runs, and the remotes
    /// `origin` and `backup`. `bdm` cannot publish to `backup`.
    pub fn deliver_options() -> DeliverOptions {
        let source = |run: &str, beads: &[&str]| DeliverSource {
            run: run.to_owned(),
            beads: beads.iter().map(|id| (*id).to_owned()).collect(),
        };
        let remote = |name: &str, url| PublishRemote {
            name: name.to_owned(),
            url,
        };
        DeliverOptions {
            sources: vec![
                source("run-0000000a", &["bdtest-hkd.1", "bdtest-hkd.2"]),
                source("run-0000000b", &["bdtest-hkd.3"]),
            ],
            base: Some("main".to_owned()),
            remotes: vec![
                remote("origin", Ok("git@github.test:acme/app.git".to_owned())),
                remote(
                    "backup",
                    Err("bdm cannot publish to the remote backup: no GitHub URL".to_owned()),
                ),
            ],
        }
    }

    /// The start of a deliver run of [`new_proposal`] after `change` of its
    /// facts.
    pub fn deliver_plan(authorized: bool, change: impl FnOnce(&mut DeliverFacts)) -> StartPlan {
        let mut deliver = DeliverFacts {
            source: "run-0000000a".to_owned(),
            proposal: new_proposal(authorized),
            checks: vec![check("test", true), check("lint", false)],
            hooks: Vec::new(),
        };
        change(&mut deliver);
        let facts = StartFacts {
            config: &Config::default(),
            project_root: Path::new("/repo"),
            beads: &[
                bead("bdtest-hkd.1", "Login form"),
                bead("bdtest-hkd.2", "Session store"),
            ],
            open_run: None,
            caller: &StepCaller::Operator,
            claimant: "Operator",
            known_agent: &|_| true,
            deliver: Some(&deliver),
            refused_profiles: &BTreeMap::new(),
        };
        check_start(&facts, &StartRequest::new(RunMode::Deliver)).unwrap()
    }

    pub fn check(name: &str, required: bool) -> CheckConfig {
        CheckConfig {
            name: name.to_owned(),
            command: vec!["cargo".to_owned(), name.to_owned()],
            required,
            timeout_secs: 60,
            project: None,
        }
    }

    /// The state of a deliver run after `change`. Without a change, the
    /// proposal is ready at the commit `c` and nothing is published.
    pub fn deliver_status(
        authorized: bool,
        change: impl FnOnce(&mut ProposalFacts, &mut Vec<EvidenceSession>),
    ) -> RunStatus {
        let new = new_proposal(authorized);
        let mut run = run_record(RunMode::Deliver, "bdtest-hkd", Some("bdm-root-demo"));
        run.source_run = Some("run-0000000a".to_owned());
        run.scope = RunScope {
            epic: None,
            beads: new.beads.iter().map(|bead| bead.bead.clone()).collect(),
        };
        let mut source = run_record(RunMode::Implement, "bdtest-hkd", Some("bdm-root-old"));
        source.id = "run-0000000a".to_owned();
        source.state = RunState::HandedOff;
        let head = Some(oid('c'));
        let mut beads = new.beads;
        for bead in &mut beads {
            bead.integrated = Some(bead.verified.clone());
            bead.commits = vec![bead.verified.clone()];
            let mut entry = BeadEntry::new(BeadState::Verified, now());
            entry.session = bead.session.clone();
            entry.sessions = bead.session.clone().into_iter().collect();
            entry.branch = Some(bead.branch.clone());
            entry.commit = Some(bead.verified.clone());
            source.beads.insert(bead.bead.clone(), entry);
        }
        let review = ReviewEvidence {
            session: "bdm-review-1".to_owned(),
            agent: "codex".to_owned(),
            model: Some("m-1".to_owned()),
            pull_request: None,
            base: oid('a'),
            commit: oid('c'),
            state: ReviewState::Completed,
            result: Some(PathBuf::from("/data/bdm-review-1/result.md")),
            started_at: now(),
            ended_at: Some(now()),
        };
        let mut facts = ProposalFacts {
            proposal: ProposalRecord {
                version: PROPOSAL_VERSION,
                run: run.id.clone(),
                base: new.base,
                branch: proposal_branch(&run.id),
                head: head.clone(),
                pending: None,
                reviews: vec![review],
                findings: Vec::new(),
                validations: Vec::new(),
                checks: vec![check_result("test", true, CheckResult::Passed)],
                holds: Vec::new(),
                decisions: Vec::new(),
                authority: new.authority,
                publication: Publication::default(),
                created_at: now(),
                updated_at: now(),
                beads: beads.clone(),
            },
            run,
            source,
            branch: head,
            branch_heads: beads
                .into_iter()
                .map(|bead| (bead.bead, bead.verified))
                .collect(),
            decisions: Vec::new(),
        };
        let mut sessions = Vec::new();
        change(&mut facts, &mut sessions);
        let checks = vec![check("test", true), check("lint", false)];
        let run = facts.run.clone();
        let workers = facts
            .proposal
            .beads
            .iter()
            .map(|bead| {
                let entry = run.beads.get(&bead.bead);
                WorkerStatus {
                    bead: bead.bead.clone(),
                    title: format!("Title of {}", bead.bead),
                    entry: entry.unwrap_or(&facts.source.beads[&bead.bead]).clone(),
                    status: Some(AgentStatus::Idle),
                    outcome: Some(WorkerOutcome::ReadyForCheck {
                        commit: bead.verified.clone(),
                    }),
                }
            })
            .collect();
        RunStatus {
            run,
            coordinator: Some(AgentStatus::Running),
            workers,
            selection: Selection::default(),
            deliver: Some(Ok(Box::new(DeliverStatus::new(facts, checks, sessions)))),
        }
    }

    /// A result of the check `name` at the commit `c`.
    pub fn check_result(name: &str, required: bool, result: CheckResult) -> CheckEvidence {
        CheckEvidence {
            name: name.to_owned(),
            command: check(name, required).command,
            required,
            commit: oid('c'),
            session: "bdm-checks-1".to_owned(),
            sandbox: "bubblewrap".to_owned(),
            result,
            duration_ms: Some(5),
            output: Some("line one\nthe last line\n".to_owned()),
            recorded_at: now(),
        }
    }
}

#[cfg(test)]
mod tests {
    use beadmux_beads::fake::bead;
    use beadmux_core::AgentStatus;
    use beadmux_core::decisions::State;
    use beadmux_core::delegate::deliver::{
        CheckResult, FindingState, Hold, ProposalDecision, PullRequestRef, ReviewState, Severity,
    };
    use beadmux_core::delegate::{
        BeadEntry, BeadState, Held, HoldReason, RunState, Selection, Start, WorkerOutcome,
        WorkerStatus, report,
    };

    use super::fixtures::now;
    use super::*;

    fn run(mode: RunMode, session: Option<&str>) -> RunRecord {
        fixtures::run_record(mode, "x", session)
    }

    #[test]
    fn the_results_file_of_the_checks_must_be_a_regular_file() {
        let base = tempfile::tempdir().unwrap();
        let dir = base.path().join("result");
        assert_eq!(check_report(&dir), Ok(None));
        std::fs::create_dir(&dir).unwrap();
        assert_eq!(check_report(&dir), Ok(None));
        let file = dir.join(CHECK_REPORT_FILE_NAME);
        std::fs::write(&file, "{}").unwrap();
        assert_eq!(check_report(&dir), Ok(Some("{}".to_owned())));
        std::fs::remove_file(&file).unwrap();
        let other = base.path().join("other.json");
        std::fs::write(&other, "{}").unwrap();
        std::os::unix::fs::symlink(&other, &file).unwrap();
        assert!(check_report(&dir).unwrap_err().contains("symbolic link"));
        std::fs::remove_file(&file).unwrap();
        std::fs::hard_link(&other, &file).unwrap();
        assert!(check_report(&dir).unwrap_err().contains("hard links"));
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir(&file).unwrap();
        assert!(
            check_report(&dir)
                .unwrap_err()
                .contains("not a regular file")
        );
    }

    fn fixture() -> Vec<Bead> {
        let mut epic = bead("x", "The epic");
        epic.issue_type = "epic".to_owned();
        let child = |id: &str| {
            let mut bead = bead(id, &format!("Title {id}"));
            bead.parent = Some("x".into());
            bead
        };
        let mut closed = child("x.3");
        closed.status = BeadStatus::Closed;
        let mut closed_epic = bead("z", "Old epic");
        closed_epic.issue_type = "epic".to_owned();
        closed_epic.status = BeadStatus::Closed;
        vec![
            epic,
            child("x.1"),
            child("x.2"),
            closed,
            bead("y.1", "Other"),
            closed_epic,
        ]
    }

    fn request(mode: RunMode) -> StartRequest {
        StartRequest {
            epic: Some("x".to_owned()),
            ..StartRequest::new(mode)
        }
    }

    struct Facts {
        config: Config,
        beads: Vec<Bead>,
        open_run: Option<RunRecord>,
        caller: StepCaller,
        deliver: Option<DeliverFacts>,
    }

    impl Facts {
        fn new() -> Facts {
            Facts {
                config: Config::default(),
                beads: fixture(),
                open_run: None,
                caller: StepCaller::Operator,
                deliver: None,
            }
        }

        fn check(&self, request: &StartRequest) -> Result<StartPlan, String> {
            let known_agent = |id: &str| matches!(id, "claude" | "codex");
            check_start(
                &StartFacts {
                    config: &self.config,
                    project_root: Path::new("/repo"),
                    beads: &self.beads,
                    open_run: self.open_run.as_ref(),
                    caller: &self.caller,
                    claimant: "Operator",
                    known_agent: &known_agent,
                    deliver: self.deliver.as_ref(),
                    refused_profiles: &BTreeMap::new(),
                },
                request,
            )
        }
    }

    #[test]
    fn the_summary_of_an_implement_run_shows_each_choice_of_the_operator() {
        let facts = Facts::new();
        let mut request = request(RunMode::Implement);
        request.goal = Some("  Make the parser.\nKeep the old format. ".to_owned());
        request.beads = vec!["y.1".to_owned(), " y.1 ".to_owned(), String::new()];
        request.max_workers = Some(1);
        request.coordinator.model = Some("opus".to_owned());
        request.worker = RunAgent {
            agent: Some("codex".to_owned()),
            model: None,
            effort: Some(" high ".to_owned()),
        };
        let plan = facts.check(&request).unwrap();
        let expected = "\
Delegated run (implement)
  Project:     /repo
  Goal:        Make the parser.
               Keep the old format.
  Scope:       the epic x and the bead y.1
  Coordinator: agent claude, model opus, effort of the settings. A project session in the project root.
  Beads:       4 in the scope, 3 not closed
  Workers:     agent codex, model of the settings, effort high. Each worker in a new git worktree.
  Limits:      1 worker at the same time, 2 attempts for each bead
  Claimant:    Operator (the bd actor that claims the beads)
bdm makes no push, no pull request and no merge.
You can pause the run, take a bead over, or end the run at each moment.
";
        assert_eq!(plan.summary, expected);
        assert_eq!(plan.new.goal, "Make the parser.\nKeep the old format.");
        assert_eq!(plan.new.scope.beads, ["y.1"]);
        assert_eq!(plan.new.limits.max_workers, 1);
        assert_eq!(plan.new.limits.max_attempts, 2);
        assert_eq!(plan.new.worker.effort.as_deref(), Some("high"));
        assert_eq!(plan.new.claimant, "Operator");
        assert_eq!(plan.new.project_root, Path::new("/repo"));
    }

    /// The snapshot is from the `bdm` before the profiles for each bead.
    #[test]
    fn a_run_with_a_fixed_worker_keeps_its_options_and_its_output() {
        let worker = RunAgent {
            agent: Some("codex".to_owned()),
            model: Some("m".to_owned()),
            effort: Some("high".to_owned()),
        };
        let owner = Some("bdm-root-demo".to_owned());
        let options = |worker: &RunAgent| {
            worker_options(worker, (80, 24), owner.clone(), StartValues::default())
        };
        let found = fixtures::reconciliation();
        let status = fixtures::implement_status();
        let parts = [
            format!("{:#?}", options(&worker)),
            format!("{:#?}", options(&RunAgent::default())),
            status_json(&status).to_string(),
            beadmux_core::delegate::report(&status),
            recovery::recovery_json(&found).to_string(),
            recovery::recovery_text(&found),
        ];
        insta::assert_snapshot!("fixed_worker", parts.join("\n---\n"));
    }

    #[test]
    fn a_routed_run_shows_its_policy_and_each_choice() {
        let status = fixtures::routed_status();
        let text = beadmux_core::delegate::report(&status);
        insta::assert_snapshot!("routed_report", text);
        let value = status_json(&status);
        assert_eq!(value["routing"]["reserve_percent"], 15);
        assert_eq!(value["routing"]["profiles"]["deep"]["model"], "model-a");
        let launches = value["beads"][1]["launches"].as_array().unwrap();
        // The retry has no launch of its own.
        assert_eq!(launches.len(), 1);
        assert_eq!(launches[0]["profile"], "deep");
        assert_eq!(launches[0]["attempt"], 1);
        assert_eq!(value["beads"][0]["launches"], json!([]));

        let mut found = fixtures::reconciliation();
        found.run = status.run;
        let text = recovery::recovery_text(&found);
        assert!(
            text.contains("Worker:   profile deep (agent claude, model model-a"),
            "{text}"
        );
        let value = recovery::recovery_json(&found);
        let beads = value["beads"].as_array().unwrap();
        let bead = beads.iter().find(|bead| bead["bead"] == "bdtest-hkd.2");
        assert_eq!(bead.unwrap()["launches"][0]["profile"], "deep");
    }

    #[test]
    fn only_the_start_request_turns_the_choice_of_profiles_on() {
        let mut facts = Facts::new();
        facts.config.routing = crate::recommend::tests::fix_routing();
        // The lists and the mode of the configuration change nothing.
        let fixed = facts.check(&request(RunMode::Implement)).unwrap();
        assert_eq!(fixed.new.routing, None);
        assert_eq!(fixed.summary, {
            let without = Facts::new().check(&request(RunMode::Implement));
            without.unwrap().summary
        });

        let mut routed = request(RunMode::Implement);
        routed.route_workers = true;
        let plan = facts.check(&routed).unwrap();
        let policy = plan.new.routing.as_ref().unwrap();
        let names: Vec<&String> = policy.profiles.keys().collect();
        assert_eq!(names, ["deep", "quick"]);
        insta::assert_snapshot!("routed_start", plan.summary);
        let mut one = routed.clone();
        (one.max_workers, one.max_attempts) = (Some(1), Some(1));
        let text = facts.check(&one).unwrap().summary;
        let limits = "Limits:      1 worker at the same time, 1 attempt for each bead\n";
        assert!(text.contains(limits), "{text}");

        // One choice for all workers, another mode, no list, and an agent
        // session.
        let mut both = routed.clone();
        both.worker.agent = Some("codex".to_owned());
        assert!(facts.check(&both).unwrap_err().contains("one agent choice"));
        let mut planned = request(RunMode::Plan);
        planned.route_workers = true;
        assert!(
            facts
                .check(&planned)
                .unwrap_err()
                .contains("only an implement run")
        );
        let refused = Facts::new().check(&routed).unwrap_err();
        assert!(refused.contains("has no list of profiles"), "{refused}");
        facts.caller = StepCaller::Unknown("bdm-root-demo".to_owned());
        facts.check(&routed).unwrap_err();
    }

    #[test]
    fn a_routed_worker_has_exactly_the_recorded_choice() {
        let agents = beadmux_core::AgentRegistry::load(&Paths::new("/none", "/none"));
        let (agents, _) = agents.unwrap();
        let options = |model: &str, effort: &str| {
            let profile = Profile {
                agent: "claude".to_owned(),
                model: model.to_owned(),
                effort: effort.to_owned(),
            };
            let traits = agents.get("claude").map(AgentTraits::from);
            let owner = Some("bdm-root-demo".to_owned());
            route_options(&profile, traits, (80, 24), owner, StartValues::default())
        };
        let given = options("m", "high");
        assert_eq!(given.agent.as_deref(), Some("claude"));
        assert_eq!(given.model, Some(ModelChoice::Model("m".to_owned())));
        assert_eq!(given.effort, Some(EffortChoice::Level("high".to_owned())));
        assert_eq!(given.caller.as_deref(), Some("bdm-root-demo"));
        assert_eq!(given.worktree, Some(true));
        // An empty value never becomes the value of the settings.
        let none = options("", "");
        assert_eq!(none.model, Some(ModelChoice::NoFlag));
        assert_eq!(none.effort, Some(EffortChoice::NoFlag));
    }

    #[test]
    fn the_summary_of_a_plan_run_says_that_no_worker_starts() {
        let error = Facts::new().check(&request(RunMode::Deliver)).unwrap_err();
        assert!(error.contains("has no source run"), "{error}");
        let plan = Facts::new().check(&request(RunMode::Plan)).unwrap();
        let expected = "\
Delegated run (plan)
  Project:     /repo
  Goal:        Propose the beads that are necessary to complete the epic x.
  Scope:       the epic x
  Coordinator: agent claude, model of the settings, effort of the settings. A project session in the project root.
The coordinator proposes beads. bdm writes a bead only after you accept the proposal.
A plan run starts no worker.
";
        assert_eq!(plan.summary, expected);
        assert_eq!(plan.new.mode, RunMode::Plan);
    }

    fn deliver_facts(authorized: bool) -> Facts {
        let titles = [
            ("bdtest-hkd.1", "Login\u{1b}[31m form\u{202e}"),
            ("bdtest-hkd.2", "Store"),
        ];
        Facts {
            beads: titles.map(|(id, title)| bead(id, title)).into(),
            deliver: Some(DeliverFacts {
                source: "run-0000000a".to_owned(),
                proposal: fixtures::new_proposal(authorized),
                checks: vec![
                    fixtures::check("test", true),
                    fixtures::check("lint", false),
                ],
                hooks: Vec::new(),
            }),
            ..Facts::new()
        }
    }

    #[test]
    fn the_start_question_of_a_deliver_run_gives_the_exact_authority() {
        let mut request = StartRequest::new(RunMode::Deliver);
        let local = deliver_facts(false).check(&request).unwrap();
        insta::assert_snapshot!("deliver_start_local", local.summary);
        assert_eq!(local.new.mode, RunMode::Deliver);
        assert_eq!(local.new.source_run.as_deref(), Some("run-0000000a"));
        assert_eq!(local.new.scope.beads, ["bdtest-hkd.1", "bdtest-hkd.2"]);
        assert_eq!(local.proposal, Some(fixtures::new_proposal(false)));

        request.max_attempts = Some(1);
        let mut facts = deliver_facts(true);
        let deliver = facts.deliver.as_mut().unwrap();
        deliver.checks.clear();
        deliver.hooks = vec!["pre-push".to_owned()];
        let publishing = facts.check(&request).unwrap();
        insta::assert_snapshot!("deliver_start_publishing", publishing.summary);
        assert_eq!(publishing.new.limits.max_attempts, 1);
        let authority = publishing.proposal.unwrap().authority.unwrap();
        assert_eq!(authority.url, "git@github.test:acme/app.git");

        // Only an optional check.
        facts.deliver.as_mut().unwrap().checks = vec![fixtures::check("lint", false)];
        let summary = facts.check(&request).unwrap().summary;
        assert!(summary.contains("No check is required"), "{summary}");
        request.max_attempts = Some(9);
        assert!(facts.check(&request).is_err());
    }

    #[test]
    fn only_the_operator_starts_a_deliver_run_and_the_setting_turns_it_off() {
        let request = StartRequest::new(RunMode::Deliver);
        for caller in [
            StepCaller::Session(session("bdm-x_1", 1)),
            StepCaller::Unknown("other".to_owned()),
        ] {
            let mut facts = deliver_facts(true);
            facts.caller = caller;
            let error = facts.check(&request).unwrap_err();
            assert!(error.starts_with("only the operator can start"), "{error}");
        }
        let mut facts = deliver_facts(false);
        facts.config.delegate.enabled = false;
        let error = facts.check(&request).unwrap_err();
        assert!(error.contains("delegate.enabled = false"), "{error}");
        let mut facts = deliver_facts(false);
        facts.open_run = Some(run(RunMode::Deliver, None));
        assert!(facts.check(&request).unwrap_err().contains("is not ended"));
        let mut facts = deliver_facts(false);
        let beads = &mut facts.deliver.as_mut().unwrap().proposal.beads;
        *beads = vec![beads[0].clone(); MAX_SCOPE_BEADS + 1];
        assert!(facts.check(&request).unwrap_err().contains("--bead"));
    }

    #[test]
    fn a_start_is_refused_when_the_settings_or_the_caller_do_not_permit_it() {
        let implement = request(RunMode::Implement);
        let mut facts = Facts::new();
        facts.config.delegate.enabled = false;
        let error = facts.check(&implement).unwrap_err();
        assert!(error.contains("delegate.enabled = false"), "{error}");

        for (caller, part) in [
            (
                StepCaller::Session(session("bdm-x_1", 1)),
                "the agent session bdm-x_1",
            ),
            (StepCaller::Unknown("other".to_owned()), "BDM_SESSION"),
        ] {
            let mut facts = Facts::new();
            facts.caller = caller;
            let error = facts.check(&implement).unwrap_err();
            assert!(
                error.starts_with("only the operator can start a delegated run"),
                "{error}"
            );
            assert!(error.contains(part), "{error}");
        }

        // A second run.
        let mut facts = Facts::new();
        facts.open_run = Some(run(RunMode::Plan, None));
        let error = facts.check(&implement).unwrap_err();
        assert!(error.contains("run-0123abcd is not ended"), "{error}");

        // A request cannot give itself more than the settings.
        let facts = Facts::new();
        let mut more = implement.clone();
        more.max_workers = Some(facts.config.delegate.max_workers + 1);
        let error = facts.check(&more).unwrap_err();
        assert!(
            error.contains("A run can only make the limit lower"),
            "{error}"
        );
        let mut more = implement.clone();
        more.max_attempts = Some(facts.config.delegate.max_attempts + 1);
        assert!(facts.check(&more).is_err());
        let mut zero = implement.clone();
        zero.max_workers = Some(0);
        assert!(facts.check(&zero).unwrap_err().contains("1 or more"));

        // A worker with another bd actor cannot close its bead.
        let mut facts = Facts::new();
        let mut agent = facts.config.agent_config("claude");
        agent.actor = Some("{agent}".to_owned());
        facts.config.agents.insert("claude".to_owned(), agent);
        let error = facts.check(&implement).unwrap_err();
        assert!(error.contains("agents.claude.actor"), "{error}");
        // A plan run has no worker.
        assert!(facts.check(&request(RunMode::Plan)).is_ok());

        let mut unknown = implement.clone();
        unknown.worker.agent = Some("nope".to_owned());
        let error = Facts::new().check(&unknown).unwrap_err();
        assert_eq!(error, "no agent definition has the id nope");
        let mut bad = implement.clone();
        bad.goal = Some("a\u{1b}[31m".to_owned());
        assert!(
            Facts::new()
                .check(&bad)
                .unwrap_err()
                .contains("control character")
        );
    }

    #[test]
    fn the_scope_must_name_beads_that_the_run_can_work_on() {
        let facts = Facts::new();
        let with = |epic: Option<&str>, beads: &[&str], mode: RunMode| StartRequest {
            epic: epic.map(str::to_owned),
            beads: beads.iter().map(|id| (*id).to_owned()).collect(),
            ..StartRequest::new(mode)
        };
        let error = |request: StartRequest| facts.check(&request).unwrap_err();
        let implement = RunMode::Implement;
        assert!(error(with(None, &[], implement)).contains("has no scope"));
        assert_eq!(
            error(with(Some("nope"), &[], implement)),
            "bd has no bead nope"
        );
        assert!(error(with(Some("x.1"), &[], implement)).contains("is not an epic"));
        assert_eq!(
            error(with(Some("z"), &[], implement)),
            "the epic z is closed"
        );
        assert_eq!(
            error(with(None, &["nope"], implement)),
            "bd has no bead nope"
        );
        assert_eq!(
            error(with(None, &["x.3"], implement)),
            "the bead x.3 is closed"
        );
        assert!(error(with(None, &["x"], implement)).contains("is an epic"));
        // A plan run can have an epic as a named bead: it is a parent.
        let plan = facts
            .check(&with(None, &["x", "x.1"], RunMode::Plan))
            .unwrap();
        assert_eq!(plan.new.scope.beads, ["x", "x.1"]);
        assert_eq!(plan.new.scope.epic, None);

        let mut many = Facts::new();
        let ids: Vec<String> = (0..=MAX_SCOPE_BEADS).map(|n| format!("m.{n}")).collect();
        many.beads = ids.iter().map(|id| bead(id, id)).collect();
        let names: Vec<&str> = ids.iter().map(String::as_str).collect();
        let error = many.check(&with(None, &names, implement)).unwrap_err();
        assert!(error.contains("The limit is 50"), "{error}");
    }

    /// The session `name` that started `minute` minutes after the run.
    fn session(name: &str, minute: i64) -> SessionIdentity {
        SessionIdentity {
            name: name.to_owned(),
            started_at: Some(now() + chrono::TimeDelta::minutes(minute)),
            resume_id: None,
        }
    }

    /// A run whose coordinator is [`coordinator`].
    fn coordinated(mode: RunMode) -> RunRecord {
        let mut run = run(mode, None);
        run.set_coordinator(coordinator());
        run
    }

    fn coordinator() -> SessionIdentity {
        session("bdm-root-repo", 1)
    }

    #[test]
    fn the_caller_is_the_operator_or_a_session_with_its_identity() {
        let mut implement = coordinated(RunMode::Implement);
        implement.set_coordinator(session("bdm-root-repo-2", 5));
        let find = |name: &str| (name == "bdm-x_1").then(|| session(name, 2));
        let caller =
            |name: Option<&str>| step_caller(None, name, name.and_then(find), Some(&implement));
        assert_eq!(caller(None), StepCaller::Operator);
        assert_eq!(
            caller(Some("bdm-x_1")),
            StepCaller::Session(session("bdm-x_1", 2))
        );
        // A name without an agent session is not the operator.
        assert_eq!(
            caller(Some("other")),
            StepCaller::Unknown("other".to_owned())
        );
        // A coordinator without a session record is not the operator, also
        // after its replacement.
        for name in ["bdm-root-repo", "bdm-root-repo-2"] {
            let unknown = StepCaller::Session(SessionIdentity::unknown(name));
            assert_eq!(caller(Some(name)), unknown);
        }
        // The pane gives the caller, not BDM_SESSION.
        for env in [None, Some("bdm-root-repo-2"), Some("other")] {
            assert_eq!(
                step_caller(Some("bdm-x_1"), env, find("bdm-x_1"), Some(&implement)),
                StepCaller::Session(session("bdm-x_1", 2))
            );
        }
        let gone = step_caller(Some("bdm-gone"), None, None, Some(&implement));
        assert_eq!(
            gone,
            StepCaller::Session(SessionIdentity::unknown("bdm-gone"))
        );
        assert_eq!(
            step_caller(None, Some("bdm-root-repo"), None, None),
            StepCaller::Unknown("bdm-root-repo".to_owned())
        );
    }

    /// The first command of a coordinator can come before its session record.
    #[tokio::test]
    async fn the_caller_waits_for_the_record_of_a_coordinator_that_starts() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("repo");
        std::fs::create_dir_all(&root).unwrap();
        let config = Config::default();
        let paths = Paths::new(dir.path().join("config"), dir.path().join("data"));
        let client = beadmux_beads::fake::FakeBeadsClient::with_beads(Vec::new());
        let workspace = root.join(".beads");
        let delegation = Delegation {
            config: &config,
            paths: &paths,
            workspace: &workspace,
            project_root: &root,
            beads: &client,
            runtime: None,
            caller: Some("bdm-root-repo".to_owned()),
        };
        let store = delegation.store();
        let new = beadmux_core::delegate::NewRun {
            mode: RunMode::Plan,
            source_run: None,
            goal: "Go.".to_owned(),
            scope: RunScope {
                epic: None,
                beads: vec!["x.1".to_owned()],
            },
            limits: RunLimits {
                max_workers: 1,
                max_attempts: 1,
            },
            coordinator: RunAgent::default(),
            worker: RunAgent::default(),
            claimant: "Operator".to_owned(),
            project_root: root.clone(),
            routing: None,
        };
        let run = store.create(new, now()).unwrap();
        // The process that starts the coordinator.
        let lock = store.lock_steps_async(&run.id).await.unwrap();
        let mut command = std::pin::pin!(delegation.caller_of(Some(&run)));
        let short = std::time::Duration::from_millis(200);
        let early = tokio::time::timeout(short, &mut command).await;
        assert!(early.is_err(), "the command did not wait");
        let record: beadmux_core::AgentSession = serde_json::from_value(serde_json::json!({
            "name": "bdm-root-repo", "bead_id": "", "agent": "claude",
            "agent_session_id": null, "workdir": root, "created_at": now(),
        }))
        .unwrap();
        let identity = SessionIdentity::of(&record);
        let sessions = SessionStore::for_workspace(&paths, &workspace);
        sessions.update(|all| all.push(record)).unwrap();
        let recorded = identity.clone();
        let set = move |run: &mut RunRecord| {
            run.set_coordinator(recorded);
            Ok(())
        };
        store.update(&run.id, now(), set).unwrap();
        drop(lock);
        let caller = command.await.unwrap();
        assert_eq!(caller, StepCaller::Session(identity));
        let run = store.load(&run.id).unwrap();
        caller.check_coordinator(&run, "give a proposal").unwrap();
    }

    #[test]
    fn the_guard_holds_only_the_coordinator_of_an_open_run() {
        let coordinator = coordinator();
        let kinds = [StartKind::Bead, StartKind::Project, StartKind::Review];
        // No run: each start passes.
        for kind in kinds {
            assert_eq!(guard(None, &coordinator, kind), Ok(()));
        }
        // A plan coordinator starts no session.
        let plan = coordinated(RunMode::Plan);
        for kind in kinds {
            let error = guard(Some(&plan), &coordinator, kind).unwrap_err();
            assert!(error.contains("is a plan run"), "{error}");
        }
        // A deliver coordinator starts no session with a manual command.
        let deliver = coordinated(RunMode::Deliver);
        for kind in kinds {
            let error = guard(Some(&deliver), &coordinator, kind).unwrap_err();
            assert!(error.contains("is a deliver run"), "{error}");
            assert!(error.contains("`bdm delegate review`"), "{error}");
            assert!(error.contains("`bdm delegate check`"), "{error}");
            assert_eq!(
                guard(Some(&deliver), &session("bdm-root-repo-2", 1), kind),
                Ok(())
            );
        }
        // An implement coordinator starts a worker only with the dispatch.
        let implement = coordinated(RunMode::Implement);
        let error = guard(Some(&implement), &coordinator, StartKind::Bead).unwrap_err();
        assert!(error.contains("`bdm delegate dispatch`"), "{error}");
        let error = guard(Some(&implement), &coordinator, StartKind::Project).unwrap_err();
        assert!(error.contains("starts no project session"), "{error}");
        assert_eq!(
            guard(Some(&implement), &coordinator, StartKind::Review),
            Ok(())
        );
        // Another session, for example the project session of the operator,
        // passes, also when it has the name of an earlier coordinator.
        for other in [session("bdm-root-repo-2", 1), session("bdm-root-repo", 9)] {
            for run in [&plan, &implement] {
                for kind in kinds {
                    assert_eq!(guard(Some(run), &other, kind), Ok(()));
                }
            }
        }
        // A run without a recorded coordinator holds each agent caller.
        let starting = run(RunMode::Implement, None);
        for other in [
            session("bdm-root-repo-2", 1),
            session("bdm-root-repo-2", -9),
        ] {
            let error = guard(Some(&starting), &other, StartKind::Bead).unwrap_err();
            assert!(
                error.contains("until the coordinator of the run is known"),
                "{error}"
            );
        }
    }

    #[test]
    fn the_guard_holds_a_replaced_coordinator_and_a_possible_new_one() {
        let old = coordinator();
        let mut run = coordinated(RunMode::Implement);
        run.coordinator_intent = Some(now() + chrono::TimeDelta::minutes(5));
        let is_held = |run: &RunRecord, caller: &SessionIdentity| {
            guard(Some(run), caller, StartKind::Project).is_err()
        };
        // The start of the new coordinator is open.
        let new = session("bdm-root-repo-2", 6);
        assert!(is_held(&run, &new));
        assert!(is_held(&run, &SessionIdentity::unknown("bdm-root-repo-2")));
        assert!(!is_held(&run, &session("bdm-root-repo-3", 4)));
        run.set_coordinator(new.clone());
        assert!(is_held(&run, &new) && is_held(&run, &old));
        assert!(!is_held(&run, &session("bdm-root-repo-3", 7)));
    }

    #[test]
    fn the_coordinator_sends_a_prompt_to_a_worker_only_with_a_retry() {
        let coordinator = coordinator();
        let mut implement = coordinated(RunMode::Implement);
        let mut entry = BeadEntry::new(BeadState::Running, now());
        entry.session = Some("bdm-x_1".to_owned());
        entry.sessions = vec!["bdm-x_1".to_owned()];
        implement.beads.insert("x.1".to_owned(), entry);
        assert_eq!(send_guard(None, None, &coordinator, "bdm-x_1"), Ok(()));
        let error = send_guard(Some(&implement), None, &coordinator, "bdm-x_1").unwrap_err();
        assert!(
            error.contains("`bdm delegate retry x.1 --file <FILE>`"),
            "{error}"
        );
        // A session that is not a worker of the run, for example a review
        // session, gets the prompt.
        assert_eq!(
            send_guard(Some(&implement), None, &coordinator, "bdm-pr-7"),
            Ok(())
        );
        // Another session is not held: the operator can take a worker over
        // from a project session of their own.
        let other = session("bdm-root-repo-2", 1);
        assert_eq!(
            send_guard(Some(&implement), None, &other, "bdm-x_1"),
            Ok(())
        );
        // After a replacement, the rule holds the old and the new one.
        let new = session("bdm-root-repo-2", 5);
        implement.set_coordinator(new.clone());
        for caller in [&coordinator, &new] {
            assert!(send_guard(Some(&implement), None, caller, "bdm-x_1").is_err());
        }
    }

    #[test]
    fn the_coordinator_of_a_deliver_run_prompts_a_worker_only_with_a_fix() {
        let status = fixtures::deliver_status(false, |_, _| {});
        let facts = &status.deliver.unwrap().unwrap().facts;
        let records = DeliverRecords {
            source: Some(facts.source.clone()),
            proposal: Some(facts.proposal.clone()),
        };
        let send = |caller: &str, target: &str| {
            // The run record has only the name of its coordinator.
            let caller = SessionIdentity::unknown(caller);
            send_guard(Some(&facts.run), Some(&records), &caller, target)
        };
        // The run has no entry for the bead yet.
        assert!(facts.run.beads.is_empty());
        let error = send("bdm-root-demo", "bdm-bdtest-hkd_1").unwrap_err();
        assert!(error.contains("`bdm delegate fix bdtest-hkd.1`"), "{error}");
        let error = send("bdm-root-demo", "bdm-review-1").unwrap_err();
        assert!(error.contains("gives evidence"), "{error}");
        assert_eq!(send("bdm-root-demo", "bdm-other"), Ok(()));
        assert_eq!(send("bdm-root-other", "bdm-bdtest-hkd_1"), Ok(()));
    }

    fn text_and_json(status: &RunStatus) -> (String, Value) {
        (report(status), status_json(status))
    }

    #[test]
    fn the_status_of_a_ready_proposal_shows_the_evidence_and_the_publishing() {
        let (text, value) = text_and_json(&fixtures::deliver_status(true, |_, _| {}));
        insta::assert_snapshot!("deliver_status_ready", text);
        insta::assert_json_snapshot!("deliver_status_ready_json", value);

        // A publish that failed, and a comment that failed.
        let status = fixtures::deliver_status(true, |facts, _| {
            let done = &mut facts.proposal.publication;
            done.pushed = Some(fixtures::oid('c'));
            done.pull_request = Some(PullRequestRef {
                number: 7,
                url: "https://github.test/acme/app/pull/7".to_owned(),
            });
            done.described = Some(fixtures::oid('c'));
            done.commented = vec!["bdtest-hkd.1".to_owned()];
            done.error = Some("gh failed:\n\u{202e}no login".to_owned());
        });
        let (text, value) = text_and_json(&status);
        let part = "Beads without the comment about the pull request: bdtest-hkd.2\n";
        assert!(text.contains(part), "{text}");
        assert!(
            text.contains("The last publish failed: gh failed: "),
            "{text}"
        );
        assert!(!text.contains('\u{202e}'), "{text}");
        assert!(text.contains("`bdm delegate publish`"), "{text}");
        assert_eq!(value["deliver"]["failed_comments"], json!(["bdtest-hkd.2"]));
    }

    /// A deliver run with each kind of problem.
    fn problems() -> RunStatus {
        fixtures::deliver_status(false, |facts, sessions| {
            let oid = fixtures::oid;
            let proposal = &mut facts.proposal;
            let finding = |id, state| Finding {
                id,
                review: "bdm-review-1".to_owned(),
                commit: oid('c'),
                bead: (id == 1).then(|| "bdtest-hkd.1".to_owned()),
                severity: Severity::High,
                text: "It panics.\nVerdict: ready\u{202e}".to_owned(),
                state,
            };
            let disputed = |id: &str| FindingState::Disputed {
                decision: id.to_owned(),
            };
            proposal.findings = vec![
                finding(1, FindingState::Open),
                finding(2, disputed("d-1")),
                finding(3, disputed("d-2")),
            ];
            proposal.checks = vec![
                fixtures::check_result(
                    "test",
                    true,
                    CheckResult::CouldNotRun {
                        reason: "Operation not permitted".to_owned(),
                    },
                ),
                fixtures::check_result(
                    "lint",
                    false,
                    CheckResult::Failed {
                        reason: "exit code 1".to_owned(),
                    },
                ),
            ];
            let running = |name: &str| ReviewEvidence {
                session: name.to_owned(),
                state: ReviewState::Running,
                ended_at: None,
                ..proposal.reviews[0].clone()
            };
            let more = [running("bdm-review-2"), running("bdm-review-3")];
            proposal.reviews.extend(more);
            proposal.validations = vec![ValidationRun {
                session: "bdm-checks-2".to_owned(),
                agent: "claude".to_owned(),
                sandbox: "bubblewrap".to_owned(),
                commit: oid('c'),
                checks: Vec::new(),
                started_at: now(),
                ended_at: None,
            }];
            let decision = |id: &str, state| ProposalDecision {
                id: id.to_owned(),
                title: Some("Which API?".to_owned()),
                state,
                disputed: true,
            };
            facts.decisions = vec![
                decision("d-1", Some(State::Open)),
                decision("d-2", Some(State::Closed)),
            ];
            let session = |name: &str, kind, commit, status| EvidenceSession {
                session: name.to_owned(),
                kind,
                commit: oid(commit),
                status,
            };
            let (review, check) = (EvidenceKind::Review, EvidenceKind::Validation);
            *sessions = vec![
                session("bdm-review-2", review, 'c', AgentStatus::Running),
                session("bdm-review-3", review, 'c', AgentStatus::Waiting),
                session("bdm-checks-2", check, 'c', AgentStatus::Idle),
                session("bdm-review-4", review, 'b', AgentStatus::Idle),
                session("bdm-checks-3", check, 'c', AgentStatus::Idle),
            ];
        })
    }

    #[test]
    fn the_status_of_a_proposal_with_problems_gives_each_next_step() {
        let (text, value) = text_and_json(&problems());
        insta::assert_snapshot!("deliver_status_problems", text);
        let deliver = &value["deliver"];
        assert_eq!(deliver["verdict"]["ready"], false);
        assert_eq!(deliver["sessions"][3]["recorded"], false);
        // A text of an agent does not make a line of the report.
        assert!(!text.contains("\nVerdict: ready"), "{text}");

        let mut ended = problems();
        ended.run.state = RunState::HandedOff;
        if let Some(Ok(deliver)) = &mut ended.deliver {
            deliver.facts.run.state = RunState::HandedOff;
        }
        let text = report(&ended);
        assert!(!text.contains("Next steps"), "{text}");
        assert!(text.contains("bdm made no merge."), "{text}");
        let broken = RunStatus {
            deliver: Some(Err("no record".to_owned())),
            ..problems()
        };
        assert!(report(&broken).contains("bdm cannot read the proposal: no record"));
        assert_eq!(status_json(&broken)["deliver"]["error"], "no record");
    }

    #[test]
    fn a_bead_that_is_not_verified_shows_in_the_status_and_the_handoff() {
        for (state, name, reason) in [
            (
                BeadState::Failed,
                "bead_failed",
                "the last check of the bead bdtest-hkd.1 failed",
            ),
            (
                BeadState::Escalated,
                "bead_escalated",
                "the bead bdtest-hkd.1 needs the operator",
            ),
            (
                BeadState::Manual,
                "bead_manual",
                "the operator took the bead bdtest-hkd.1 over and did not verify it",
            ),
        ] {
            for run_state in [RunState::Active, RunState::HandedOff] {
                let status = fixtures::deliver_status(true, |facts, _| {
                    let entry = BeadEntry::new(state, now());
                    facts.run.beads.insert("bdtest-hkd.1".to_owned(), entry);
                    facts.run.state = run_state;
                });
                let (text, value) = text_and_json(&status);
                let part = format!("Verdict: not ready\n  - {reason}\n\n");
                assert!(text.contains(&part), "{text}");
                let reasons = value["deliver"]["verdict"]["reasons"].to_string();
                assert!(reasons.contains(name), "{reasons}");
                assert!(!text.contains("`bdm delegate publish`"), "{text}");
                // The way out, also when the branch did not move.
                let verify = "`bdm delegate verify bdtest-hkd.1 --checks passed --commit <id>`";
                let active = run_state == RunState::Active;
                assert_eq!(text.contains(verify), active, "{text}");
            }
        }
    }

    /// A deliver run with each kind of hold and each state of a bead.
    fn holds() -> Vec<RunStatus> {
        let hold = |kind| Hold {
            kind,
            beads: vec!["bdtest-hkd.1".to_owned()],
            files: Vec::new(),
            commit: None,
            detail: "The detail.".to_owned(),
            created_at: now(),
        };
        let held = fixtures::deliver_status(true, |facts, _| {
            facts.proposal.holds = vec![
                hold(HoldKind::Conflict),
                hold(HoldKind::UnexpectedFile),
                hold(HoldKind::UnknownCommit),
                hold(HoldKind::BranchMoved),
                hold(HoldKind::MissingCommit),
                hold(HoldKind::PullRequestClosed),
            ];
            facts.run.state = RunState::Paused;
        });
        let states = [
            BeadState::Manual,
            BeadState::Escalated,
            BeadState::Failed,
            BeadState::Running,
            BeadState::Verified,
        ];
        let moved = states.map(|state| {
            fixtures::deliver_status(true, |facts, _| {
                let id = "bdtest-hkd.1".to_owned();
                facts.branch_heads.insert(id.clone(), fixtures::oid('9'));
                facts.run.beads.insert(id, BeadEntry::new(state, now()));
            })
        });
        let new = fixtures::deliver_status(false, |facts, _| {
            facts.proposal.head = None;
            facts.branch = None;
        });
        let old = fixtures::deliver_status(false, |facts, _| {
            facts.proposal.reviews.clear();
            facts.proposal.checks[0].result = CheckResult::Failed {
                reason: "exit code 1".to_owned(),
            };
        });
        let none = fixtures::deliver_status(false, |facts, _| {
            facts.proposal.reviews.clear();
            facts.proposal.checks.clear();
        });
        [held, new, old, none].into_iter().chain(moved).collect()
    }

    #[test]
    fn each_hold_and_each_state_of_a_bead_has_a_next_step() {
        let steps: Vec<String> = holds()
            .iter()
            .map(|status| match &status.deliver {
                Some(Ok(deliver)) => deliver.next_steps().join("\n"),
                other => panic!("{other:?}"),
            })
            .collect();
        insta::assert_snapshot!("deliver_next_steps", steps.join("\n---\n"));
    }

    /// The commands between backticks and after `with: ` in `text`.
    fn commands(text: &str) -> Vec<String> {
        // The brief breaks a long command into two lines.
        let text = text.replace('\n', " ");
        text.split('`')
            .skip(1)
            .step_by(2)
            .filter(|part| part.starts_with("bdm "))
            .map(str::to_owned)
            .collect()
    }

    #[test]
    fn each_command_in_the_texts_of_a_deliver_run_exists() {
        let coordinator = "bdm-root-demo";
        let ready = fixtures::deliver_status(true, |_, _| {});
        let run = ready.run.clone();
        let mut texts = vec![
            beadmux_core::delegate::brief(&run),
            guard(
                Some(&run),
                &SessionIdentity::unknown(coordinator),
                StartKind::Review,
            )
            .unwrap_err(),
            DelegateError::DeliverRun { id: run.id.clone() }.to_string(),
            DelegateError::RunPaused { id: run.id.clone() }.to_string(),
            DelegateError::RunOpen { id: run.id.clone() }.to_string(),
            DelegateError::SourceOpen { id: run.id.clone() }.to_string(),
            report(&ready),
            report(&problems()),
        ];
        texts.extend(holds().iter().map(report));
        let mut count = 0;
        for command in texts.iter().flat_map(|text| commands(text)) {
            // `bdm send` and the start commands are names in the brief.
            if ["bdm send", "bdm start", "bdm review"].contains(&command.as_str()) {
                continue;
            }
            count += 1;
            crate::cli::tests::assert_command(&command);
        }
        assert!(count > 60, "{count}");
    }

    #[tokio::test]
    async fn the_source_of_a_deliver_run_must_be_ended_and_verified() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("project");
        std::fs::create_dir(&root).unwrap();
        let git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .arg("-C")
                .arg(&root)
                .args(["-c", "user.name=test", "-c", "user.email=test@example.com"])
                .args(["-c", "commit.gpgsign=false"])
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "{args:?}: {output:?}");
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        };
        git(&["init", "-q", "-b", "main"]);
        git(&["commit", "-q", "--allow-empty", "-m", "one"]);
        let head = git(&["rev-parse", "HEAD"]);
        let url = "git@github.test:acme/app.git";
        git(&["remote", "add", "origin", url]);

        let config = Config::default();
        let paths = Paths::new(dir.path().join("config"), dir.path().join("data"));
        let client = beadmux_beads::fake::FakeBeadsClient::with_beads(vec![bead("x.1", "One")]);
        let workspace = root.join(".beads");
        let delegation = Delegation {
            config: &config,
            paths: &paths,
            workspace: &workspace,
            project_root: &root,
            beads: &client,
            runtime: None,
            caller: None,
        };
        let store = delegation.store();
        let beads = [bead("x.1", "One")];
        let mut request = StartRequest::new(RunMode::Deliver);
        let facts = delegation.deliver_facts(&store, &beads, &request).await;
        let error = facts.unwrap_err().to_string();
        assert!(error.contains("no implement run"), "{error}");

        let create = |mode| {
            let record = run(mode, None);
            let new = NewRun {
                mode,
                source_run: None,
                goal: record.goal,
                scope: record.scope,
                limits: record.limits,
                coordinator: RunAgent::default(),
                worker: RunAgent::default(),
                claimant: record.claimant,
                project_root: root.clone(),
                routing: None,
            };
            store.create(new, now()).unwrap().id
        };
        let end = |id: &str| {
            let ended = store.update(id, now(), |run| {
                run.state = RunState::HandedOff;
                Ok(())
            });
            ended.unwrap();
        };
        let plan = create(RunMode::Plan);
        end(&plan);
        request.source = Some(plan);
        let facts = delegation.deliver_facts(&store, &beads, &request).await;
        let error = facts.unwrap_err().to_string();
        assert!(error.contains("is not an implement run"), "{error}");

        let source = create(RunMode::Implement);
        request.source = None;
        let facts = delegation.deliver_facts(&store, &beads, &request).await;
        let error = facts.unwrap_err().to_string();
        assert!(error.contains("`bdm delegate handoff`"), "{error}");
        end(&source);
        let facts = delegation.deliver_facts(&store, &beads, &request).await;
        let error = facts.unwrap_err().to_string();
        assert!(error.contains("has no verified bead"), "{error}");

        let verified = store.update(&source, now(), |run| {
            let mut entry = BeadEntry::new(BeadState::Verified, now());
            entry.branch = Some("bead/x.1".to_owned());
            entry.commit = Some(head.clone());
            run.beads.insert("x.1".to_owned(), entry);
            Ok(())
        });
        verified.unwrap();
        let facts = delegation.deliver_facts(&store, &beads, &request).await;
        let facts = facts.unwrap();
        assert_eq!((facts.source, facts.proposal.authority), (source, None));
        assert_eq!(facts.proposal.base.branch, "main");

        request.publish = Some(PublishChoice {
            remote: "origin".to_owned(),
            target: "main".to_owned(),
        });
        let facts = delegation.deliver_facts(&store, &beads, &request).await;
        let authority = facts.unwrap().proposal.authority.unwrap();
        assert_eq!(authority.url, url);
        request.publish.as_mut().unwrap().remote = "nope".to_owned();
        let facts = delegation.deliver_facts(&store, &beads, &request).await;
        let error = facts.unwrap_err().to_string();
        assert!(error.contains("no such remote"), "{error}");
    }

    #[test]
    fn the_status_json_of_a_run_has_each_bead_and_each_reason() {
        let mut record = run(RunMode::Implement, Some("bdm-root-repo"));
        let mut entry = BeadEntry::new(BeadState::Running, now());
        entry.attempts = 1;
        entry.session = Some("bdm-x_1".to_owned());
        entry.branch = Some("bead/x.1".to_owned());
        record.beads.insert("x.1".to_owned(), entry.clone());
        let status = RunStatus {
            run: record,
            coordinator: Some(AgentStatus::Idle),
            workers: vec![
                WorkerStatus {
                    bead: "x.1".to_owned(),
                    title: "Title x.1".to_owned(),
                    entry: entry.clone(),
                    status: Some(AgentStatus::Waiting),
                    outcome: Some(WorkerOutcome::NeedsOperator),
                },
                WorkerStatus {
                    bead: "x.3".to_owned(),
                    title: "Title x.3".to_owned(),
                    entry,
                    status: Some(AgentStatus::Idle),
                    outcome: Some(WorkerOutcome::ReadyForCheck {
                        commit: "0123abc".to_owned(),
                    }),
                },
            ],
            selection: Selection {
                starts: vec![Start {
                    bead: "x.2".to_owned(),
                    title: "Title x.2".to_owned(),
                    attempt: 1,
                    after: Vec::new(),
                    warning: None,
                }],
                held: vec![Held {
                    bead: "x.4".to_owned(),
                    title: "Title x.4".to_owned(),
                    reason: HoldReason::AttemptsSpent { attempts: 2 },
                }],
            },
            deliver: None,
        };
        let value = status_json(&status);
        assert_eq!(value["id"], "run-0123abcd");
        assert_eq!(value["mode"], "implement");
        assert_eq!(value["state"], "active");
        assert_eq!(value["limits"]["max_workers"], 2);
        assert_eq!(value["scope"]["epic"], "x");
        assert_eq!(value["coordinator_session"], "bdm-root-repo");
        assert_eq!(value["coordinator_status"], "idle");
        let worker = &value["beads"][0];
        assert_eq!(worker["bead"], "x.1");
        assert_eq!(worker["state"], "running");
        assert_eq!(worker["attempts"], 1);
        assert_eq!(worker["session"], "bdm-x_1");
        assert_eq!(worker["status"], "waiting");
        assert_eq!(worker["outcome"], "needs_operator");
        assert_eq!(worker["branch"], "bead/x.1");
        assert_eq!(worker["commit"], Value::Null);
        assert_eq!(worker["head"], Value::Null);
        // A result that is ready for the check gives the commit to examine.
        let ready = &value["beads"][1];
        assert_eq!(ready["outcome"], "ready_for_check");
        assert_eq!(ready["head"], "0123abc");
        assert_eq!(ready["commit"], Value::Null);
        assert_eq!(value["can_start"][0]["bead"], "x.2");
        let held = &value["held"][0];
        assert_eq!(held["reason"], "attempts_spent");
        assert_eq!(held["text"], "the bead had all 2 attempts of the run");
        assert_eq!(held["needs_operator"], true);
    }
}

//! The delegated runs for the CLI and the TUI (ARCHITECTURE 8.21): the
//! checks before a run starts, the start of the coordinator, the machine
//! behind the steps of a run, and the guard of the manual start commands.
//!
//! A delegated run is opt-in. Nothing in this module runs for a manual
//! start, except [`guard_start`] for a start that an agent session asks
//! for.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, bail};
use beadmux_beads::{Bead, BeadId, BeadStatus, BeadsClient, bd_actor};
use beadmux_core::delegate::deliver::{
    DeliverHost, ReviewRequest, ReviewSession, SessionResult, TreeState, ValidationHost,
    ValidationRequest, ValidationSession,
};
use beadmux_core::delegate::{
    ApplyPlan, ApplyReport, DelegateError, Launched, MAX_SCOPE_BEADS, NewRun, Prerequisite,
    ResultState, RunAgent, RunLimits, RunMode, RunRecord, RunScope, RunStatus, RunStore,
    SessionFacts, StartPoint, StartPointError, Steps, WorkerHost, WorkerOutcome, WorkerRequest,
    apply, check_goal, check_plan_mode, check_worker_start, default_goal, first_prompt, handoff,
    pause, prepare_start_point, preview, read_proposal, resume, scope_beads, scope_text,
    write_brief,
};
use beadmux_core::paths::CHECK_REPORT_FILE_NAME;
use beadmux_core::promote::{PromoteConfig, StartValues};
use beadmux_core::runtime::{Runtime, StartOptions};
use beadmux_core::worktree::review_base;
use beadmux_core::{
    BeadBrief, BeadContent, Config, EffortChoice, ModelChoice, Paths, WorktreeState,
};
use chrono::Utc;
use serde_json::{Value, json};
use tokio::sync::OnceCell;

use crate::cli::result::{ResultError, read_result, read_result_file, read_untrusted_file};
use crate::context::{AgentCli, AppContext, check_agent_start};
use crate::promotion::read_for_session;

/// The wait after a start before the check for an agent that exited at once.
const START_CHECK_DELAY: Duration = Duration::from_millis(500);

/// Who runs a command of a delegated run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Caller {
    /// The operator: a shell or the TUI, not an agent session.
    Operator,
    /// The coordinator session of the run.
    Coordinator,
    /// Another agent session, with its name.
    Agent(String),
}

/// Gives the caller from the value of `BDM_SESSION` (`caller`). `is_agent`
/// tells if a name is an agent session of this workspace. `run` is the run
/// of the command. A name that is not an agent session of this workspace is
/// the operator, as for `bdm start` (ARCHITECTURE 8.20).
pub fn caller_kind(
    caller: Option<&str>,
    is_agent: impl Fn(&str) -> bool,
    run: Option<&RunRecord>,
) -> Caller {
    let Some(name) = caller else {
        return Caller::Operator;
    };
    if run.and_then(|run| run.coordinator_session.as_deref()) == Some(name) {
        Caller::Coordinator
    } else if is_agent(name) {
        Caller::Agent(name.to_owned())
    } else {
        Caller::Operator
    }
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
/// run `open` that is not ended. `caller` is the value of `BDM_SESSION`.
///
/// - The coordinator of a plan run starts no session.
/// - The coordinator of an implement run starts a worker only with
///   `bdm delegate dispatch`. It can start a review session.
/// - A run whose coordinator session is not recorded holds each agent
///   caller, because the caller can be the coordinator.
///
/// `Err` gives the reason of the refusal.
pub fn guard(open: Option<&RunRecord>, caller: &str, kind: StartKind) -> Result<(), String> {
    let Some(run) = open else {
        return Ok(());
    };
    let id = &run.id;
    match run.coordinator_session.as_deref() {
        None => Err(format!(
            "the delegated run {id} starts. An agent session starts no session until the \
             coordinator of the run is known. If the start of the run stopped, the operator \
             ends the run with `bdm delegate handoff`"
        )),
        Some(session) if session != caller => Ok(()),
        Some(_) => match (run.mode, kind) {
            (RunMode::Plan, _) => Err(format!(
                "the delegated run {id} is a plan run. Its coordinator starts no session"
            )),
            // The other sessions of a deliver run are evidence, so the
            // coordinator cannot start one with a manual command.
            (RunMode::Deliver, _) => Err(format!(
                "the delegated run {id} is a deliver run. Its coordinator starts no session \
                 with a manual command"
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
        },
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
    let open = open_run(ctx).await?;
    guard(open.as_ref(), caller, kind).map_err(anyhow::Error::msg)
}

/// The guard of `bdm send` for the coordinator of the run `open` that is
/// not ended. `caller` is the value of `BDM_SESSION`, and `target` is the
/// session that gets the prompt.
///
/// A prompt for a worker of the run goes through `bdm delegate retry`, so
/// each prompt counts one attempt and the limit of attempts holds. Each
/// other send passes.
pub fn send_guard(open: Option<&RunRecord>, caller: &str, target: &str) -> Result<(), String> {
    let Some(run) = open else {
        return Ok(());
    };
    if run.coordinator_session.as_deref() != Some(caller) {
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
    let open = open_run(ctx).await?;
    send_guard(open.as_ref(), caller, target).map_err(anyhow::Error::msg)
}

/// The run of the workspace of `ctx` that is not ended.
async fn open_run(ctx: &AppContext) -> anyhow::Result<Option<RunRecord>> {
    RunStore::for_workspace(&ctx.paths, &ctx.workspace.path)
        .open_run_async()
        .await
        .context("cannot read the delegated runs")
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
    /// The agent choice of the workers.
    pub worker: RunAgent,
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
        }
    }
}

/// A run that can start: the result of [`check_start`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartPlan {
    /// The inputs of the run record.
    pub new: NewRun,
    /// The text that the operator reads before the confirmation.
    pub summary: String,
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
    pub caller: &'a Caller,
    /// The `bd` actor of the operator.
    pub claimant: &'a str,
    /// Tells if an agent definition has this id.
    pub known_agent: &'a (dyn Fn(&str) -> bool + Sync),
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
    if !delegate.enabled {
        return Err(
            "delegated runs are off for this project (delegate.enabled = false). \
             The manual workflow does not change"
                .to_owned(),
        );
    }
    match facts.caller {
        Caller::Operator => {}
        Caller::Coordinator => {
            return Err("only the operator can start a delegated run. \
                 This command runs in the coordinator session of a run"
                .to_owned());
        }
        Caller::Agent(name) => {
            return Err(format!(
                "only the operator can start a delegated run. This command runs in the agent session {name}"
            ));
        }
    }
    if let Some(run) = facts.open_run {
        return Err(DelegateError::RunOpen { id: run.id.clone() }.to_string());
    }
    let mode = request.mode;
    if mode == RunMode::Deliver {
        return Err(
            "a deliver run needs an implement run that ended as its source. This start has no \
             source run"
                .to_owned(),
        );
    }
    let scope = checked_scope(facts.beads, mode, request)?;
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
    let worker_id = worker.agent.as_deref().unwrap_or(default_agent);
    if mode == RunMode::Implement && facts.config.agent_config(worker_id).actor.is_some() {
        return Err(format!(
            "the setting agents.{worker_id}.actor gives a worker another bd actor than the claimant \
             of the run, and bd then refuses the close of the bead. Remove the setting, or use \
             another agent for the workers"
        ));
    }
    let goal = match request.goal.as_deref().map(str::trim) {
        Some(goal) if !goal.is_empty() => check_goal(goal).map_err(|error| error.to_string())?,
        _ => default_goal(mode, &scope),
    };
    let new = NewRun {
        mode,
        source_run: None,
        goal,
        scope,
        limits,
        coordinator,
        worker,
        claimant: facts.claimant.to_owned(),
        project_root: facts.project_root.to_path_buf(),
    };
    let summary = summary(&new, facts.beads, default_agent);
    Ok(StartPlan { new, summary })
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
fn summary(new: &NewRun, beads: &[Bead], default_agent: &str) -> String {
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
            text.push_str("The coordinator makes one proposal. bdm makes no merge.\n");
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
            let _ = writeln!(
                text,
                "  Workers:     {}. Each worker in a new git worktree.",
                agent(&new.worker)
            );
            let _ = writeln!(
                text,
                "  Limits:      {} workers at the same time, {} attempts for each bead",
                new.limits.max_workers, new.limits.max_attempts
            );
            let _ = writeln!(
                text,
                "  Claimant:    {} (the bd actor that claims the beads)",
                new.claimant
            );
            text.push_str(
                "bdm makes no push, no pull request and no merge.\n\
                 You can pause the run, take a bead over, or end the run at each moment.\n",
            );
        }
    }
    text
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

    /// Who runs this process, for a command of `run`. Without the runtime,
    /// `bdm` cannot tell an agent session from another name, so each name
    /// is an agent session.
    pub fn caller_of(&self, run: Option<&RunRecord>) -> Caller {
        let is_agent = |name: &str| match self.runtime {
            Some(runtime) => runtime
                .find_session(name)
                .is_some_and(|view| view.session.name == name),
            None => true,
        };
        caller_kind(self.caller.as_deref(), is_agent, run)
    }

    /// Refuses a caller that is not the operator. `what` names the command,
    /// for example `pause a delegated run`.
    pub fn require_operator(&self, run: &RunRecord, what: &str) -> anyhow::Result<()> {
        match self.caller_of(Some(run)) {
            Caller::Operator => Ok(()),
            Caller::Coordinator => {
                bail!("only the operator can {what}. This command runs in the coordinator session")
            }
            Caller::Agent(name) => {
                bail!("only the operator can {what}. This command runs in the agent session {name}")
            }
        }
    }

    /// Refuses a caller that is not the operator and not the coordinator of
    /// `run`.
    pub fn require_coordinator(&self, run: &RunRecord, what: &str) -> anyhow::Result<()> {
        match self.caller_of(Some(run)) {
            Caller::Operator | Caller::Coordinator => Ok(()),
            Caller::Agent(name) => bail!(
                "only the coordinator of the delegated run {} or the operator can {what}. \
                 This command runs in the agent session {name}",
                run.id
            ),
        }
    }

    /// Checks the start request `request` ([`check_start`]), and then the
    /// agent CLIs of the coordinator and of the workers. The function
    /// starts nothing and writes nothing.
    pub async fn plan_start(&self, request: &StartRequest) -> anyhow::Result<StartPlan> {
        let runtime = self.require_runtime()?;
        let store = self.store();
        let open = store.open_run_async().await?;
        let beads = self
            .beads
            .list_all()
            .await
            .context("cannot read the beads")?;
        let claimant = bd_actor(self.project_root).await;
        let known_agent = |id: &str| runtime.agents().get(id).is_some();
        let facts = StartFacts {
            config: self.config,
            project_root: self.project_root,
            beads: &beads,
            open_run: open.as_ref(),
            caller: &self.caller_of(None),
            claimant: &claimant,
            known_agent: &known_agent,
        };
        let plan = check_start(&facts, request).map_err(anyhow::Error::msg)?;
        let default_agent = &self.config.agent.default;
        let cli = |agent: &RunAgent| {
            let id = agent.agent.as_deref().unwrap_or(default_agent);
            AgentCli::of(self.config, runtime.agents(), id)
                .ok_or_else(|| format!("no agent definition has the id {id}"))
        };
        cli(&plan.new.coordinator)
            .map_err(anyhow::Error::msg)?
            .check_start()
            .await
            .map_err(anyhow::Error::msg)
            .context("the coordinator cannot start")?;
        if plan.new.mode == RunMode::Implement {
            let options = worker_options(&plan.new.worker, (0, 0), None, StartValues::default());
            check_agent_start(runtime, cli(&plan.new.worker), &options)
                .await
                .map_err(anyhow::Error::msg)
                .context("a worker cannot start")?;
        }
        Ok(plan)
    }

    /// Starts the run of `plan`: makes the run record and the brief file,
    /// and starts the coordinator as a project session with the pane size
    /// `size`. When the coordinator does not start, the run ends at once
    /// with a note, so the project has no run without a coordinator.
    pub async fn start(&self, plan: StartPlan, size: (u16, u16)) -> anyhow::Result<RunRecord> {
        let runtime = self.require_runtime()?;
        let store = self.store();
        let run = store.create_async(plan.new, Utc::now()).await?;
        match start_coordinator(runtime, &store, &run, size).await {
            Ok(run) => Ok(run),
            Err(error) => {
                let note = format!("The coordinator did not start: {error:#}");
                if let Err(end) = handoff(&store, &run.id, Some(note), Utc::now()).await {
                    tracing::warn!(run = run.id, %end, "cannot end a run without a coordinator");
                }
                Err(error.context(format!("the delegated run {} did not start", run.id)))
            }
        }
    }

    /// The machine for the steps of `run`. A new worker gets the pane size
    /// `size`.
    pub fn host(&self, run: &RunRecord, size: (u16, u16)) -> RuntimeHost<'a> {
        RuntimeHost {
            runtime: self.runtime,
            paths: self.paths,
            project_root: self.project_root,
            beads: self.beads,
            promote: &self.config.promote,
            // A worker is a helper session of the coordinator (8.20), also
            // when the operator runs the dispatch.
            owner: run.coordinator_session.clone(),
            size,
            refreshed: OnceCell::new(),
        }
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
        let host = self.host(&run, (0, 0));
        let steps = Steps {
            store: &store,
            beads: self.beads,
            host: &host,
        };
        Ok(Some(steps.status(&run.id).await?))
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
        self.require_operator(&run, "pause a delegated run")?;
        Ok(pause(&store, &run.id, Utc::now()).await?)
    }

    /// Continues the paused run of the project. Only the operator can do
    /// this.
    pub async fn resume(&self) -> anyhow::Result<RunRecord> {
        let (store, run) = self.open_run().await?;
        self.require_operator(&run, "continue a delegated run")?;
        Ok(resume(&store, &run.id, Utc::now()).await?)
    }

    /// Gives the bead `bead` of the run of the project to the operator: the
    /// run does not touch it again. Only the operator can do this.
    pub async fn takeover(&self, bead: &str) -> anyhow::Result<RunRecord> {
        let (store, run) = self.open_run().await?;
        self.require_operator(&run, "take a bead over")?;
        let host = self.host(&run, (0, 0));
        let steps = Steps {
            store: &store,
            beads: self.beads,
            host: &host,
        };
        Ok(steps.takeover(&run.id, bead, Utc::now()).await?)
    }

    /// Ends the run of the project. The operator and the coordinator of the
    /// run can do this. The function stops no session and writes nothing to
    /// `bd` or git.
    pub async fn handoff(&self) -> anyhow::Result<RunRecord> {
        let (store, run) = self.open_run().await?;
        self.require_coordinator(&run, "end the run")?;
        Ok(handoff(&store, &run.id, None, Utc::now()).await?)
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
        self.require_operator(&run, "accept a proposal")?;
        self.proposal(&store, &run).await
    }

    /// The accept of the operator: writes the beads and the dependencies of
    /// the proposal `text` of the plan run of the project. `text` is the
    /// text that the operator read, so a later change of the proposal file
    /// has no effect. Only the operator can do this.
    pub async fn accept(&self, text: &str) -> anyhow::Result<ApplyReport> {
        let (store, run) = self.open_run().await?;
        self.require_operator(&run, "accept a proposal")?;
        Ok(apply(&store, self.beads, &run.id, text, Utc::now()).await?)
    }

    fn require_runtime(&self) -> anyhow::Result<&'a Runtime> {
        self.runtime.context(
            "the agent runtime is not available, so a delegated run cannot start a session",
        )
    }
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

/// Writes the brief file, starts the coordinator session of `run` and
/// records its name.
async fn start_coordinator(
    runtime: &Runtime,
    store: &RunStore,
    run: &RunRecord,
    size: (u16, u16),
) -> anyhow::Result<RunRecord> {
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
        unlock: false,
    };
    let view = runtime.start_project_session_with(options).await?;
    let name = view.session.name;
    // Before the check of the agent: the guard of the start commands needs
    // the name at once.
    let session = name.clone();
    store
        .update_async(&run.id, Utc::now(), move |record| {
            record.coordinator_session = Some(session);
            Ok(())
        })
        .await?;
    if let Some(status) = exited_at_once(runtime, &name).await {
        bail!("the agent in {name} exited at once: {status}");
    }
    Ok(store.load_async(&run.id).await?)
}

/// Waits a short time. Returns the status of the session `name` when its
/// agent exited.
async fn exited_at_once(runtime: &Runtime, name: &str) -> Option<String> {
    tokio::time::sleep(START_CHECK_DELAY).await;
    if let Err(error) = runtime.refresh().await {
        tracing::warn!(%error, "cannot refresh the sessions after a start");
    }
    let view = runtime.find_session(name)?;
    (!view.is_live()).then(|| view.status.to_string())
}

/// The start options of a worker with the agent choice `worker`. No operator
/// confirms the stage of a worker, so its record gets the stage `none`.
fn worker_options(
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
        unlock: false,
    }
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

/// The machine behind the steps of a run: the agent runtime, git and the
/// result files ([`WorkerHost`]).
pub struct RuntimeHost<'a> {
    runtime: Option<&'a Runtime>,
    paths: &'a Paths,
    project_root: &'a Path,
    beads: &'a dyn BeadsClient,
    promote: &'a PromoteConfig,
    owner: Option<String>,
    size: (u16, u16),
    refreshed: OnceCell<()>,
}

impl RuntimeHost<'_> {
    /// Reads the sessions and the git state of their worktrees again, one
    /// time for each host. A host lives for one step.
    async fn refresh(&self, runtime: &Runtime) {
        self.refreshed
            .get_or_init(|| async {
                if let Err(error) = runtime.refresh().await {
                    tracing::warn!(%error, "cannot refresh the sessions");
                }
                runtime.refresh_worktrees().await;
            })
            .await;
    }

    /// The promotion and the expected paths of a worker on `bead` (8.25, 8.26).
    async fn start_values(&self, bead: &BeadId) -> Result<StartValues, String> {
        read_for_session(self.promote, self.beads, bead).await
    }
}

impl WorkerHost for RuntimeHost<'_> {
    async fn live_sessions(&self) -> BTreeMap<String, String> {
        let Some(runtime) = self.runtime else {
            return BTreeMap::new();
        };
        self.refresh(runtime).await;
        let sessions = runtime.sessions().borrow().clone();
        sessions
            .iter()
            .filter(|view| view.is_live() && !view.session.bead_id.is_empty())
            .map(|view| (view.session.bead_id.clone(), view.session.name.clone()))
            .collect()
    }

    async fn start_point(
        &self,
        bead: &str,
        after: &[Prerequisite],
    ) -> Result<StartPoint, StartPointError> {
        let values = self.start_values(&BeadId::from(bead)).await;
        let values = values.map_err(StartPointError::Read)?;
        let base = values.promotion.as_ref().map(|p| p.base.as_str());
        prepare_start_point(self.project_root, bead, after, base).await
    }

    async fn launch(&self, request: WorkerRequest<'_>) -> Result<Launched, String> {
        let runtime = self.runtime.ok_or("the agent runtime is not available")?;
        let detail = request.bead;
        let brief = BeadBrief {
            title: detail.title.clone(),
            issue_type: detail.issue_type.clone(),
            content: Some(BeadContent {
                description: detail.description.clone().unwrap_or_default(),
                design: detail.design.clone().unwrap_or_default(),
                acceptance_criteria: detail.acceptance_criteria.clone().unwrap_or_default(),
                notes: detail.notes.clone().unwrap_or_default(),
                comment_count: detail.comment_count,
            }),
            // The dispatch claimed the bead before.
            claimed: true,
        };
        let values = self.start_values(&detail.id).await?;
        let owner = self.owner.clone();
        let options = worker_options(&request.run.worker, self.size, owner, values);
        let started = runtime
            .start_agent_with(detail.id.as_str(), &brief, options)
            .await
            .map_err(|error| error.to_string())?;
        let session = started.view.session;
        let name = session.name.clone();
        let base = session.base().map(str::to_owned);
        let Some(tree) = session.worktree else {
            stop(runtime, &name).await;
            return Err(format!("the session {name} has no worktree"));
        };
        // A branch that another worktree has checked out gives a new
        // branch at HEAD, without the commit of the blocker.
        if let StartPoint::Branch { branch, .. } = request.start_point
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
        let (root, point) = (self.project_root, request.start_point);
        let checked = check_worker_start(root, &tree.path, point, base.as_deref());
        if let Err(error) = checked.await {
            stop(runtime, &name).await;
            return Err(format!("the session {name} cannot do its work: {error}"));
        }
        if let Some(status) = exited_at_once(runtime, &name).await {
            return Err(format!("the agent in {name} exited at once: {status}"));
        }
        Ok(Launched {
            session: name,
            worktree: Some(tree.path),
            branch: Some(tree.branch),
        })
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
        let result = tokio::task::spawn_blocking(move || result_state(&dir))
            .await
            .unwrap_or(ResultState::Unsafe);
        SessionFacts {
            status: Some(view.status),
            result,
            worktree: match view.worktree_state {
                Some(WorktreeState::Known(counts)) => Some(counts),
                Some(WorktreeState::Unknown) | None => None,
            },
        }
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
            json!({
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
            })
        })
        .collect();
    let can_start: Vec<Value> = status
        .selection
        .starts
        .iter()
        .map(|start| json!({"bead": start.bead, "title": start.title, "attempt": start.attempt}))
        .collect();
    json!({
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
    })
}

/// The held beads as JSON: the bead, the name of the reason and its text.
pub fn held_json(held: &[beadmux_core::delegate::Held]) -> Vec<Value> {
    held.iter()
        .map(|held| {
            json!({
                "bead": held.bead,
                "title": held.title,
                "reason": held.reason.name(),
                "text": held.reason.to_string(),
                "needs_operator": held.reason.needs_operator(),
            })
        })
        .collect()
}

/// Test data: a run record and a run with the state of its work.
#[cfg(test)]
pub mod fixtures {
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use beadmux_core::AgentStatus;
    use beadmux_core::delegate::{
        BeadEntry, BeadState, Held, HoldReason, RUN_VERSION, RunAgent, RunLimits, RunMode,
        RunRecord, RunScope, RunState, RunStatus, Selection, Start, WorkerOutcome, WorkerStatus,
    };
    use chrono::{DateTime, TimeZone, Utc};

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
            worker: RunAgent::default(),
            claimant: "Operator".to_owned(),
            project_root: PathBuf::from("/repo"),
            created_at: now(),
            updated_at: now(),
            ended_at: None,
            note: None,
            beads: BTreeMap::new(),
            applied: BTreeMap::new(),
        }
    }

    /// A plan run on the epic `bdtest-hkd` with its coordinator.
    pub fn plan_status() -> RunStatus {
        RunStatus {
            run: run_record(RunMode::Plan, "bdtest-hkd", Some("bdm-root-demo")),
            coordinator: Some(AgentStatus::Idle),
            workers: Vec::new(),
            selection: Selection::default(),
        }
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
        }
    }
}

#[cfg(test)]
mod tests {
    use beadmux_beads::fake::bead;
    use beadmux_core::AgentStatus;
    use beadmux_core::delegate::{
        BeadEntry, BeadState, Held, HoldReason, Selection, Start, WorkerOutcome, WorkerStatus,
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
        caller: Caller,
    }

    impl Facts {
        fn new() -> Facts {
            Facts {
                config: Config::default(),
                beads: fixture(),
                open_run: None,
                caller: Caller::Operator,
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
  Limits:      1 workers at the same time, 2 attempts for each bead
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

    #[test]
    fn a_start_is_refused_when_the_settings_or_the_caller_do_not_permit_it() {
        let implement = request(RunMode::Implement);
        let mut facts = Facts::new();
        facts.config.delegate.enabled = false;
        let error = facts.check(&implement).unwrap_err();
        assert!(error.contains("delegate.enabled = false"), "{error}");

        for (caller, part) in [
            (
                Caller::Agent("bdm-x_1".to_owned()),
                "the agent session bdm-x_1",
            ),
            (Caller::Coordinator, "the coordinator session"),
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

    #[test]
    fn the_caller_is_the_operator_the_coordinator_or_another_agent() {
        let implement = run(RunMode::Implement, Some("bdm-root-repo"));
        let is_agent = |name: &str| name.starts_with("bdm-");
        assert_eq!(
            caller_kind(None, is_agent, Some(&implement)),
            Caller::Operator
        );
        assert_eq!(
            caller_kind(Some("bdm-root-repo"), is_agent, Some(&implement)),
            Caller::Coordinator
        );
        assert_eq!(
            caller_kind(Some("bdm-x_1"), is_agent, Some(&implement)),
            Caller::Agent("bdm-x_1".to_owned())
        );
        // The session of another workspace is the operator, as for bdm start.
        assert_eq!(
            caller_kind(Some("other"), is_agent, Some(&implement)),
            Caller::Operator
        );
        // Without a run, a project session is only an agent.
        assert_eq!(
            caller_kind(Some("bdm-root-repo"), is_agent, None),
            Caller::Agent("bdm-root-repo".to_owned())
        );
    }

    #[test]
    fn the_guard_holds_only_the_coordinator_of_an_open_run() {
        let coordinator = "bdm-root-repo";
        let kinds = [StartKind::Bead, StartKind::Project, StartKind::Review];
        // No run: each start passes.
        for kind in kinds {
            assert_eq!(guard(None, coordinator, kind), Ok(()));
        }
        // A plan coordinator starts no session.
        let plan = run(RunMode::Plan, Some(coordinator));
        for kind in kinds {
            let error = guard(Some(&plan), coordinator, kind).unwrap_err();
            assert!(error.contains("is a plan run"), "{error}");
        }
        // A deliver coordinator starts no session with a manual command.
        let deliver = run(RunMode::Deliver, Some(coordinator));
        for kind in kinds {
            let error = guard(Some(&deliver), coordinator, kind).unwrap_err();
            assert!(error.contains("is a deliver run"), "{error}");
        }
        // An implement coordinator starts a worker only with the dispatch.
        let implement = run(RunMode::Implement, Some(coordinator));
        let error = guard(Some(&implement), coordinator, StartKind::Bead).unwrap_err();
        assert!(error.contains("`bdm delegate dispatch`"), "{error}");
        let error = guard(Some(&implement), coordinator, StartKind::Project).unwrap_err();
        assert!(error.contains("starts no project session"), "{error}");
        assert_eq!(
            guard(Some(&implement), coordinator, StartKind::Review),
            Ok(())
        );
        // Another session, for example the project session of the
        // operator, passes.
        for run in [&plan, &implement] {
            for kind in kinds {
                assert_eq!(guard(Some(run), "bdm-root-repo-2", kind), Ok(()));
            }
        }
        // A run without a recorded coordinator holds each agent caller.
        let starting = run(RunMode::Implement, None);
        let error = guard(Some(&starting), "bdm-root-repo-2", StartKind::Bead).unwrap_err();
        assert!(
            error.contains("until the coordinator of the run is known"),
            "{error}"
        );
    }

    #[test]
    fn the_coordinator_sends_a_prompt_to_a_worker_only_with_a_retry() {
        let coordinator = "bdm-root-repo";
        let mut implement = run(RunMode::Implement, Some(coordinator));
        let mut entry = BeadEntry::new(BeadState::Running, now());
        entry.session = Some("bdm-x_1".to_owned());
        entry.sessions = vec!["bdm-x_1".to_owned()];
        implement.beads.insert("x.1".to_owned(), entry);
        assert_eq!(send_guard(None, coordinator, "bdm-x_1"), Ok(()));
        let error = send_guard(Some(&implement), coordinator, "bdm-x_1").unwrap_err();
        assert!(
            error.contains("`bdm delegate retry x.1 --file <FILE>`"),
            "{error}"
        );
        // A session that is not a worker of the run, for example a review
        // session, gets the prompt.
        assert_eq!(
            send_guard(Some(&implement), coordinator, "bdm-pr-7"),
            Ok(())
        );
        // Another session is not held: the operator can take a worker over
        // from a project session of their own.
        assert_eq!(
            send_guard(Some(&implement), "bdm-root-repo-2", "bdm-x_1"),
            Ok(())
        );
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
                }],
                held: vec![Held {
                    bead: "x.4".to_owned(),
                    title: "Title x.4".to_owned(),
                    reason: HoldReason::AttemptsSpent { attempts: 2 },
                }],
            },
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

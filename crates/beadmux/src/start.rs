//! The one way to start new work (ARCHITECTURE 8.49): the preview of a
//! [`Request`], then its start. The CLI and the TUI use it. An agent alone does
//! not read the workflow library, and a workflow has the driver of
//! [`Runner`].

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::Context as _;
use beadmux_beads::{BeadId, BeadsClient, bd_actor};
use beadmux_core::agent::hook::SESSION_ENV;
use beadmux_core::agent::launch::BD_ENV;
use beadmux_core::course::publish::{Grant, permit};
use beadmux_core::course::runner::{Runner, State, Voyage};
use beadmux_core::course::{CheckedStart, CourseStore, Environment, Fact};
use beadmux_core::delegate::deliver::publish_hooks;
use beadmux_core::delegate::{RunRecord, StepCaller};
use beadmux_core::finish::{AgentWork, Finish};
use beadmux_core::paths::{CONFIG_DIR_ENV, DATA_DIR_ENV};
use beadmux_core::promote::StartValues;
use beadmux_core::promoter::{self, Outlook};
use beadmux_core::pull_request::SystemRunner;
use beadmux_core::runs::session_run;
use beadmux_core::runtime::{Runtime, SessionView, StartOptions};
use beadmux_core::start::{
    AgentPreview, AgentRequest, Consent, How, Mode, Preview, Publishing, Request, StartError, Work,
    WorkflowPreview, WorkflowRequest,
};
use beadmux_core::{Config, CoreError, EffortChoice, ModelChoice};
use beadmux_tmux::NewSession;
use tokio::sync::Mutex;

use crate::brief;
use crate::context::AgentCli;
use crate::course_worker;
use crate::promotion::read_for_session;

/// Starts requests in one project. Make a new one for each command: it checks
/// the CLI of an agent only one time.
pub struct Starter<'a> {
    env: Environment<'a>,
    store: CourseStore,
    beads: &'a dyn BeadsClient,
    /// The runtime, and who asks. `None`: only the preview of a workflow works.
    host: Option<(&'a Runtime, StepCaller)>,
    /// The result of the version check of each agent CLI.
    checked: Mutex<BTreeMap<String, Result<(), String>>>,
}

/// The new run.
#[derive(Debug)]
pub enum Started {
    Agent {
        view: Box<SessionView>,
        /// The problems that did not stop the start.
        warnings: Vec<String>,
    },
    Workflow(Box<Voyage>),
    Coordinated(Box<RunRecord>),
}

impl Started {
    /// The id of the run, as in `bdm run list`.
    pub fn run(&self) -> String {
        match self {
            Self::Agent { view, .. } => session_run(&view.session),
            Self::Workflow(voyage) => voyage.start.id.clone(),
            Self::Coordinated(run) => run.id.clone(),
        }
    }
}

impl<'a> Starter<'a> {
    /// For the preview of a workflow. It needs no tmux.
    pub fn without_runtime(
        env: Environment<'a>,
        store: CourseStore,
        beads: &'a dyn BeadsClient,
    ) -> Self {
        Self {
            env,
            store,
            beads,
            host: None,
            checked: Mutex::default(),
        }
    }

    /// Only the operator can start a workflow, so `caller` decides about it. The
    /// owner of an agent comes from [`StartOptions::caller`].
    pub fn new(
        runtime: &'a Runtime,
        config: &'a Config,
        beads: &'a dyn BeadsClient,
        caller: StepCaller,
    ) -> Self {
        let options = runtime.options();
        let env = Environment {
            agents: runtime.agents(),
            config,
            project_root: &options.project_root,
        };
        let store = CourseStore::for_workspace(runtime.paths(), &options.workspace);
        Self {
            host: Some((runtime, caller)),
            ..Self::without_runtime(env, store, beads)
        }
    }

    /// The caller did the version check of the CLI of `agent` already.
    pub fn with_checked_cli(mut self, agent: &str) -> Self {
        self.checked.get_mut().insert(agent.to_owned(), Ok(()));
        self
    }

    fn host(&self) -> anyhow::Result<&(&'a Runtime, StepCaller)> {
        self.host.as_ref().context("tmux is not available.")
    }

    /// Checks a request. It starts nothing and writes nothing.
    pub async fn preview(&self, request: Request) -> anyhow::Result<Preview> {
        Ok(match request {
            Request::Agent(request) => {
                Preview::Agent(Box::new(self.preview_agent(*request).await?))
            }
            Request::Workflow(request) => {
                Preview::Workflow(Box::new(self.preview_workflow(request).await?))
            }
            Request::Coordinated(request) => {
                Preview::Coordinated(Box::new(self.preview_coordinated(&request).await?))
            }
        })
    }

    async fn preview_agent(&self, request: AgentRequest) -> anyhow::Result<AgentPreview> {
        let (runtime, _) = self.host()?;
        let AgentRequest {
            bead,
            title,
            mut options,
            values,
        } = request;
        self.check_agent(
            options.agent.as_deref(),
            options.model.as_ref(),
            options.effort.as_ref(),
        )
        .await?;
        let (bead, title, detail) = match title {
            Some(title) => (bead, title, None),
            None => {
                let detail = self.beads.show(&bead).await;
                let detail = detail.with_context(|| format!("cannot read bead {bead}"))?;
                (detail.id.clone(), detail.title.clone(), Some(detail))
            }
        };
        runtime.check_voyage(bead.as_str(), None).await?;
        options.stage_confirmed = false;
        match values {
            Some(values) => {
                options.promotion = values.promotion;
                options.paths = values.paths;
                runtime.check_promotion(bead.as_str(), &options).await?;
            }
            None => read_values(runtime, self.env.config, self.beads, &bead, &mut options).await?,
        }
        let finish = self.finish(bead.as_str(), &options).await?;
        Ok(AgentPreview {
            bead,
            title,
            detail,
            options,
            finish,
        })
    }

    /// The plan of an agent, with what can hold the stage of the bead.
    /// It only reads.
    pub async fn finish(&self, bead: &str, options: &StartOptions) -> anyhow::Result<Finish> {
        let (runtime, _) = self.host()?;
        let branch = runtime.planned_branch(bead, options).await?;
        // Without a worktree, no promotion applies.
        let promotion = options.promotion.as_ref().filter(|_| branch.is_some());
        let outlook = match promotion.filter(|found| !found.is_none()) {
            Some(stage) => {
                let runner = SystemRunner::default();
                promoter::outlook(&runner, self.env.project_root, stage).await
            }
            None => Outlook::default(),
        };
        let work = AgentWork {
            bead,
            branch: branch.as_deref(),
            promotion,
            paths: options.paths.as_ref(),
            outlook: &outlook,
        };
        Ok(Finish::of_agent(&self.env.config.promote, &work))
    }

    /// The checks of a start that need no bead: the CLI of the agent, then
    /// [`Runtime::check_bead_start`]. [`Starter::preview`] does them first. A
    /// caller that selects a bead for the request calls it before the selection.
    pub async fn check_agent(
        &self,
        agent: Option<&str>,
        model: Option<&ModelChoice>,
        effort: Option<&EffortChoice>,
    ) -> anyhow::Result<()> {
        let (runtime, _) = self.host()?;
        self.check_cli(agent).await?;
        Ok(runtime.check_bead_start(agent, model, effort)?)
    }

    async fn check_cli(&self, agent: Option<&str>) -> anyhow::Result<()> {
        let id = agent.unwrap_or(&self.env.config.agent.default);
        let mut checked = self.checked.lock().await;
        let result = match checked.get(id) {
            Some(result) => result.clone(),
            None => {
                let cli = AgentCli::of(self.env.config, self.env.agents, id)
                    .ok_or_else(|| CoreError::UnknownAgent(id.to_owned()))?;
                let result = cli.check_start().await;
                checked.insert(id.to_owned(), result.clone());
                result
            }
        };
        result.map_err(anyhow::Error::msg)
    }

    async fn preview_workflow(&self, request: WorkflowRequest) -> anyhow::Result<WorkflowPreview> {
        let start = request.check(&self.store, &self.env)?;
        let (is_simulation, grant) = match request.mode {
            Mode::Simulation => (true, None),
            Mode::Real(grant) => (false, grant),
        };
        let refusal = match is_simulation {
            true => None,
            false => course_worker::check_start(self.env.config, &start).err(),
        };
        let publishing = match grant {
            Some(grant) => Some(self.publishing(&start, grant).await?),
            None => None,
        };
        Ok(WorkflowPreview {
            start,
            is_simulation,
            publishing,
            refusal,
        })
    }

    async fn publishing(&self, start: &CheckedStart, grant: Grant) -> anyhow::Result<Publishing> {
        let (config, root) = (&self.env.config.promote, self.env.project_root);
        let values = match start.inputs().get(&Fact::Bead) {
            Some(bead) => read_for_session(config, self.beads, &bead.as_str().into())
                .await
                .map_err(anyhow::Error::msg)?,
            None => StartValues::default(),
        };
        let runner = SystemRunner::default();
        let permission = permit(&runner, root, config, start, &values, grant).await?;
        Ok(Publishing {
            permission,
            hooks: publish_hooks(&runner, root).await?,
            evaluator: config.evaluator.enabled,
        })
    }

    /// Starts the run of `preview`. `consent` is the yes of the operator to
    /// this preview ([`Preview::asks`]).
    pub async fn start(
        &self,
        preview: Preview,
        consent: Option<&Consent>,
    ) -> anyhow::Result<Started> {
        self.start_as(preview, consent, None).await
    }

    /// [`Starter::start`] for the queued run `run` (ARCHITECTURE 8.30). The run
    /// keeps its id, and an agent does not start without the claim of its bead
    /// ([`StartError::NoClaim`]).
    pub async fn start_queued(
        &self,
        preview: Preview,
        consent: Option<&Consent>,
        run: String,
    ) -> anyhow::Result<Started> {
        self.start_as(preview, consent, Some(run)).await
    }

    async fn start_as(
        &self,
        preview: Preview,
        consent: Option<&Consent>,
        run: Option<String>,
    ) -> anyhow::Result<Started> {
        let (runtime, caller) = self.host()?;
        // A consent is the yes of the operator, so no agent can give one.
        if consent.is_some() {
            caller.check_operator("permit where the work stops")?;
        }
        match preview.authorize(consent)? {
            Work::Agent(plan) => self.start_agent(runtime, *plan, run).await,
            Work::Workflow(start, how) => start_workflow(runtime, caller, start, how, run)
                .await
                .map(|voyage| Started::Workflow(Box::new(voyage))),
            Work::Coordinated(_) if run.is_some() => Err(StartError::NotQueued.into()),
            Work::Coordinated(plan) => {
                let run = self.start_coordinated(*plan).await?;
                Ok(Started::Coordinated(Box::new(run)))
            }
        }
    }

    /// Claims the bead, then starts its agent.
    async fn start_agent(
        &self,
        runtime: &Runtime,
        plan: AgentPreview,
        run: Option<String>,
    ) -> anyhow::Result<Started> {
        let AgentPreview {
            bead,
            title,
            detail,
            mut options,
            ..
        } = plan;
        // A workflow can have taken the bead since the preview.
        runtime.check_voyage(bead.as_str(), None).await?;
        let slot = match options.slot.take() {
            Some(slot) => slot,
            None => runtime.take_slot().await,
        };
        let over = slot.warning();
        options.slot = Some(slot);
        let prepared = match &detail {
            Some(detail) => brief::prepare_detail(self.beads, detail).await,
            None => brief::prepare(self.beads, &bead, &title).await,
        };
        if run.is_some() && !prepared.brief.claimed {
            return Err(StartError::NoClaim(prepared.warnings.join("; ")).into());
        }
        options.run = run;
        let started = runtime
            .start_agent_with(bead.as_str(), &prepared.brief, options)
            .await?;
        let warnings = started.warnings.iter().map(ToString::to_string);
        Ok(Started::Agent {
            view: Box::new(started.view),
            warnings: warnings.chain(prepared.warnings).chain(over).collect(),
        })
    }
}

/// Puts the promotion and the expected paths of `bead` into the options of a
/// start (ARCHITECTURE 8.25, 8.26) and checks them. A start without a worktree
/// has none.
pub async fn read_values(
    runtime: &Runtime,
    config: &Config,
    beads: &dyn BeadsClient,
    bead: &BeadId,
    options: &mut StartOptions,
) -> anyhow::Result<()> {
    if !runtime.uses_worktree(options) {
        return Ok(());
    }
    let values = read_for_session(&config.promote, beads, bead)
        .await
        .map_err(anyhow::Error::msg)?;
    options.promotion = values.promotion;
    options.paths = values.paths;
    Ok(runtime.check_promotion(bead.as_str(), options).await?)
}

/// Records the start and runs its detached driver.
async fn start_workflow(
    runtime: &Runtime,
    caller: &StepCaller,
    start: CheckedStart,
    how: How,
    run: Option<String>,
) -> anyhow::Result<Voyage> {
    caller.check_operator("start a workflow")?;
    let operator = bd_actor(&runtime.options().project_root).await;
    let mut runner = Runner::new(runtime);
    if let Some(run) = run {
        runner = runner.for_run(run);
    }
    let voyage = match how {
        How::Simulation => runner.begin(caller, operator, start).await?,
        How::Local => runner.begin_real(caller, operator, start).await?,
        How::Permitted(permission) => {
            let begun = runner.begin_permitted(caller, operator, start, *permission);
            begun.await?
        }
    };
    launch_driver(runtime, &voyage).await?;
    Ok(voyage)
}

/// Starts the detached driver of a voyage on the tmux server of `bdm`.
pub async fn launch_driver(runtime: &Runtime, voyage: &Voyage) -> anyhow::Result<()> {
    let id = &voyage.start.id;
    runtime
        .start_driver(&driver(runtime, voyage)?)
        .await
        .with_context(|| {
            format!(
                "could not start the driver of {id}. After 30 seconds, run: bdm run resume {id}"
            )
        })
}

fn driver(runtime: &Runtime, voyage: &Voyage) -> anyhow::Result<NewSession> {
    fn text(path: &Path) -> anyhow::Result<String> {
        Ok(path.to_str().context("driver path is not UTF-8")?.into())
    }
    let options = runtime.options();
    let id = &voyage.start.id;
    // The session of the last driver can still end, so each one has its name.
    let name = match voyage.progress.state {
        State::Starting => id.clone(),
        _ => format!("{id}-{}", voyage.progress.updated_at.timestamp_millis()),
    };
    let mut env = vec![
        (DATA_DIR_ENV.into(), text(runtime.paths().data_dir())?),
        (CONFIG_DIR_ENV.into(), text(runtime.paths().config_dir())?),
        (SESSION_ENV.into(), String::new()),
    ];
    // The driver uses the `bd` of the command that started it.
    if let Some(bd) = &options.bd {
        env.push((BD_ENV.into(), bd.clone()));
    }
    Ok(NewSession {
        name,
        cwd: options.project_root.clone(),
        width: 80,
        height: 24,
        env,
        argv: vec![
            text(&options.bdm_exe)?,
            "--socket".into(),
            options.tmux_socket.clone(),
            "course".into(),
            "drive".into(),
            id.into(),
            text(&options.workspace)?,
        ],
        user_options: vec![],
    })
}

mod coordinated;

#[cfg(test)]
pub(crate) mod tests;

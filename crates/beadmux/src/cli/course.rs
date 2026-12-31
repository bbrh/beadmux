//! Guest commands. Reads use workspace discovery only. In particular a preview
//! must never probe the agent CLI, open the runtime or record a start.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, bail, ensure};
use beadmux_beads::{BdCli, bd_actor};
use beadmux_core::ConfigOverrides;
use beadmux_core::agent::hook::SESSION_ENV;
use beadmux_core::agent::launch::BD_ENV;
use beadmux_core::course::catalog::Adapter;
use beadmux_core::course::ci::{CiEntry, Watcher};
use beadmux_core::course::control::{Decided, HoldKind, Woken};
use beadmux_core::course::dispatch::Adapters;
use beadmux_core::course::plan::{CheckedPlan, ScopeChange};
use beadmux_core::course::publish::{Files, Grant, Permission, Publication, Publisher, permit};
use beadmux_core::course::question::{Choice, Place, Question, Revision};
use beadmux_core::course::runner::{
    Actions, Found, Observed, Outcome, Report, Runner, State, Voyage, check_available,
};
use beadmux_core::course::status::{Status, Summary};
use beadmux_core::course::verify::{Entry, Evidence};
use beadmux_core::course::worker::{Worker, WorkerRecord};
use beadmux_core::course::{
    Action, CheckedStart, Course, CourseStore, Environment, Fact, Navpoint, NavpointDef, Response,
    StartInputs, catalog, examples,
};
use beadmux_core::decisions::{Backend, Decisions};
use beadmux_core::delegate::deliver::publish_hooks;
use beadmux_core::delegate::{StepCaller, one_line};
use beadmux_core::paths::{CONFIG_DIR_ENV, DATA_DIR_ENV};
use beadmux_core::promote::StartValues;
use beadmux_core::pull_request::SystemRunner;
use beadmux_core::runtime::{DEFAULT_MONITOR_INTERVAL, Runtime, RuntimeOptions};
use beadmux_core::slots::StartSlot;
use beadmux_core::{AgentRegistry, Config, Paths, worktree};
use beadmux_tmux::NewSession;
use chrono::Utc;
use clap::{Args, Subcommand};
use serde_json::json;
use uuid::Uuid;

use super::delegate::confirm;
use super::{intake, verify};
use crate::context::{LoadOptions, discover, project_root_of, workspace_bd};
use crate::course_worker::{self, ProjectRules, VoyageHost};
use crate::promotion::read_for_session;

#[derive(Debug, Subcommand)]
pub(super) enum CourseCommand {
    /// List built-in, saved and recent courses and standalone navpoints.
    List,
    /// Check inputs and show the steps without starting anything.
    Preview {
        #[command(flatten)]
        plan: Plan,
        #[command(flatten)]
        publish: Publish,
    },
    /// Start a detached voyage. Implement claims the bead and starts a sandboxed
    /// worker. The checks of a commit and of its CI change no bead and no branch.
    /// An action that publishes needs --publish-remote and your answer.
    Start {
        #[command(flatten)]
        plan: Plan,
        #[command(flatten)]
        publish: Publish,
        /// Start without the question about the publishing. This also permits
        /// the publishing that you name with --publish-remote.
        #[arg(long, requires = "publish_remote")]
        yes: bool,
        /// Run fake actions only, without modifying a bead or calling a service.
        #[arg(long)]
        simulate: bool,
    },
    /// Read a voyage, its attempts and its open question.
    Status { id: String },
    /// Start no new action. An action that runs continues.
    Pause {
        id: String,
        #[arg(long)]
        reason: Option<String>,
    },
    /// End a pause, take the answer of the inbox, or reconcile an
    /// interrupted operation.
    Resume { id: String },
    /// Run the action that failed last one more time.
    Retry {
        id: String,
        /// The navpoint of the failed attempt, for example run-tests.
        navpoint: String,
    },
    /// Answer a question that is on the voyage and not in the inbox.
    Answer {
        id: String,
        /// The id of the question, from the status.
        question: String,
        /// retry, take-over or stop.
        #[arg(long)]
        option: String,
        /// A note for the next attempt.
        #[arg(long)]
        text: Option<String>,
    },
    /// Take the remaining work. The session, the branch and the worktree stay.
    TakeOver {
        id: String,
        #[arg(long)]
        reason: Option<String>,
    },
    /// List voyages, newest first.
    History,
    /// Show the running and waiting voyages. It reads only: it starts no work.
    Summary,
    #[command(hide = true)]
    Drive { id: String, workspace: PathBuf },
}

#[derive(Debug, Args)]
pub(super) struct Plan {
    /// Name of a saved or built-in course. Default is Local implementation.
    #[arg(long, group = "selection")]
    course: Option<String>,
    /// Run one action id or named variant alone.
    #[arg(long, group = "selection")]
    navpoint: Option<String>,
    /// Copy the definition of a previous voyage. Supply fresh inputs.
    #[arg(long, group = "selection")]
    reuse: Option<String>,
    /// One local bead id.
    #[arg(long, group = "issue")]
    bead: Option<String>,
    /// One Linear key, for example ENG-123.
    #[arg(long, group = "issue")]
    linear: Option<String>,
    /// Target branch for a course that needs it.
    #[arg(long)]
    target: Option<String>,
    /// An additional fact, for example commit=<full-id>. Repeat as needed.
    #[arg(long, value_name = "FACT=VALUE")]
    input: Vec<String>,
}

/// The permission to publish, for one voyage. A saved course, a voyage that you
/// reuse and a bead cannot give it.
#[derive(Debug, Args)]
pub(super) struct Publish {
    /// Permit this voyage to push the branch of the bead to this remote, and to
    /// open one pull request to --target, when the course has these steps.
    #[arg(long, value_name = "REMOTE")]
    publish_remote: Option<String>,
    /// A file or folder that the voyage can publish. Repeat as needed. Default:
    /// the expected paths of the bead.
    #[arg(long, value_name = "PATH", requires = "publish_remote")]
    publish_path: Vec<String>,
    /// Permit each file outside .github.
    #[arg(long, requires = "publish_remote", conflicts_with = "publish_path")]
    publish_any_path: bool,
    /// Permit a draft pull request before the CI result.
    #[arg(long, requires = "publish_remote")]
    allow_draft: bool,
    /// Permit later commits, for example a correction, to update the remote
    /// branch and its pull request.
    #[arg(long, requires = "publish_remote")]
    allow_updates: bool,
    /// Accept each commit of the start commit that the target does not have.
    /// Necessary without a worker in the course: bdm then does not know the
    /// beads of the commits.
    #[arg(long, requires = "publish_remote")]
    accept_commits: bool,
}

/// A permission with the hooks that will hold each push.
struct Scope {
    permission: Permission,
    hooks: Vec<String>,
    /// `promote.evaluator` is on, and a voyage cannot ask it.
    evaluator: bool,
}

impl Publish {
    /// The permission that the operator can give. `None`: the voyage is local.
    async fn scope(
        self,
        config: &Config,
        root: &Path,
        beads: &BdCli,
        start: &CheckedStart,
    ) -> anyhow::Result<Option<Scope>> {
        let Some(remote) = self.publish_remote else {
            return Ok(None);
        };
        let values = match start.inputs().get(&Fact::Bead) {
            Some(bead) => read_for_session(&config.promote, beads, &bead.as_str().into())
                .await
                .map_err(anyhow::Error::msg)?,
            None => StartValues::default(),
        };
        let grant = Grant {
            remote,
            paths: self.publish_path,
            any_path: self.publish_any_path,
            draft: self.allow_draft,
            update: self.allow_updates,
            accept_commits: self.accept_commits,
        };
        let runner = SystemRunner::default();
        let permission = permit(&runner, root, &config.promote, start, &values, grant).await?;
        let hooks = publish_hooks(&runner, root).await?;
        Ok(Some(Scope {
            permission,
            hooks,
            evaluator: config.promote.evaluator.enabled,
        }))
    }
}

impl Scope {
    fn text(&self) -> String {
        let line = |text: &str| one_line(text, 600);
        let permission = &self.permission;
        let authority = &permission.authority;
        let actions: Vec<&str> = permission.actions.iter().map(String::as_str).collect();
        let yes_no = |is_permitted| if is_permitted { "yes" } else { "no" };
        let files = match &permission.files {
            Files::Only(paths) => paths.join(", "),
            Files::Any => "each file outside .github".to_owned(),
        };
        let source = permission.source.as_deref();
        let mut text = format!(
            "Publishing  YOU PERMIT IT FOR THIS VOYAGE ONLY\n  \
             actions        {}\n  \
             source branch  {}\n  \
             remote         {}  {}\n  \
             target branch  {} (only the target of the pull request)\n  \
             files          {}\n  \
             draft before CI           {}\n  \
             updates by later commits  {}\n  \
             accepted history          {}\n  \
             bdm never forces a push, never writes the target branch and never merges.\n",
            line(&actions.join(", ")),
            line(source.unwrap_or("the branch of the imported bead")),
            line(&authority.remote),
            line(&authority.url),
            line(&authority.target),
            line(&files),
            yes_no(permission.draft),
            yes_no(permission.update),
            line(
                permission
                    .accepted
                    .as_deref()
                    .unwrap_or("only commits of the worker")
            ),
        );
        if !self.hooks.is_empty() {
            text.push_str(&format!(
                "  WARNING: these git hooks hold each push: {}. bdm does not run them.\n",
                line(&self.hooks.join(", "))
            ));
        }
        if self.evaluator {
            text.push_str(
                "  WARNING: promote.evaluator is on. A voyage cannot ask it, so bdm holds each \
                 of these actions.\n",
            );
        }
        text
    }
}

/// A command of the operator on one voyage.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Control {
    Pause {
        reason: Option<String>,
    },
    Resume,
    Retry {
        navpoint: String,
    },
    Answer(Decided),
    TakeOver {
        reason: Option<String>,
    },
    /// New remaining steps, with the scope that the operator permitted.
    Revise(Box<CheckedPlan>, Vec<ScopeChange>),
}

impl Plan {
    fn check(self, store: &CourseStore, env: &Environment<'_>) -> anyhow::Result<CheckedStart> {
        let library = store.load()?;
        let mut course = if let Some(name) = self.navpoint {
            let def = if catalog::find(&name).is_some() {
                NavpointDef::plain(&name)
            } else {
                NavpointDef::built_in()
                    .into_iter()
                    .chain(library.navpoints)
                    .find(|def| def.name == name)
                    .context("unknown navpoint")?
            };
            Course::standalone(def)
        } else if let Some(id) = self.reuse {
            store.snapshot(&id)?.reuse()
        } else {
            let name = self.course.unwrap_or_else(|| examples::local().name);
            examples::all()
                .into_iter()
                .chain(library.courses)
                .find(|course| course.name == name)
                .context("unknown course")?
        };
        let mut inputs = StartInputs::new();
        if let Some(bead) = self.bead {
            course = course.for_bead();
            inputs.insert(Fact::Bead, bead);
        } else if let Some(key) = self.linear {
            course = course.for_linear();
            inputs.insert(Fact::LinearIssue, key.to_ascii_uppercase());
        } else {
            bail!("give one --bead or --linear");
        }
        if let Some(target) = self.target {
            inputs.insert(Fact::Target, target);
        }
        for item in self.input {
            let (name, value) = item.split_once('=').context("use --input FACT=VALUE")?;
            let fact: Fact = serde_json::from_value(json!(name)).context("unknown input")?;
            ensure!(
                !matches!(fact, Fact::Bead | Fact::LinearIssue | Fact::Target),
                "use --bead, --linear or --target for this input"
            );
            ensure!(
                inputs.insert(fact, value.into()).is_none(),
                "duplicate input"
            );
        }
        Ok(course.start(inputs, env)?)
    }
}

pub(super) async fn run(
    options: &LoadOptions,
    command: CourseCommand,
    json: bool,
) -> anyhow::Result<ExitCode> {
    match execute(options, command, json).await {
        Ok(()) => Ok(ExitCode::SUCCESS),
        Err(error) if json => {
            println!("{}", json!({"error": format!("{error:#}")}));
            Ok(ExitCode::FAILURE)
        }
        Err(error) => Err(error),
    }
}

async fn execute(options: &LoadOptions, command: CourseCommand, json: bool) -> anyhow::Result<()> {
    let paths = Paths::from_env()?;
    let overrides = options.overrides();
    let workspace = match &command {
        CourseCommand::Drive { workspace, .. } => workspace.clone(),
        _ => {
            let (global, _) = Config::load(&paths, None, &overrides)?;
            discover(&global, &options.dir).await?.1.path
        }
    };
    let store = CourseStore::for_workspace(&paths, &workspace);
    let project_root = project_root_of(&workspace);
    let load = || -> anyhow::Result<_> {
        let (config, _) = Config::load(&paths, Some(&project_root), &overrides)?;
        let (agents, _) = AgentRegistry::load(&paths)?;
        Ok((config, agents))
    };
    enum Job {
        Start(Box<CheckedStart>, Start),
        Drive(String),
        Control(String, Control),
    }
    let controls = |id, control| -> anyhow::Result<_> {
        let (config, agents) = load()?;
        Ok((Job::Control(id, control), config, agents))
    };
    let (job, config, agents) = match command {
        CourseCommand::List => return list(&store, json),
        CourseCommand::Status { id } => {
            show(
                &store.status(&id)?,
                &Records::load(&store, &id)?,
                json,
                true,
            );
            return Ok(());
        }
        CourseCommand::History => {
            let voyages = store.history()?;
            if json {
                println!("{}", serde_json::to_string(&voyages)?);
            } else if voyages.is_empty() {
                println!("No voyages");
            } else {
                for voyage in voyages {
                    show(&voyage, &Records::default(), false, false);
                }
            }
            return Ok(());
        }
        CourseCommand::Summary => {
            let summary = store.fleet()?.summary(Utc::now());
            if json {
                println!("{}", serde_json::to_string(&summary)?);
            } else {
                print!("{}", summary_text(&summary));
            }
            return Ok(());
        }
        CourseCommand::Preview { plan, publish } => {
            let (config, agents) = load()?;
            let env = Environment {
                config: &config,
                agents: &agents,
                project_root: &project_root,
            };
            let checked = plan.check(&store, &env)?;
            let bd = workspace_bd(&config, &workspace);
            let scope = publish.scope(&config, &project_root, &bd, &checked).await?;
            return preview(&checked, scope.as_ref(), json);
        }
        CourseCommand::Start {
            plan,
            publish,
            yes,
            simulate,
        } => {
            let (config, agents) = load()?;
            let env = Environment {
                config: &config,
                agents: &agents,
                project_root: &project_root,
            };
            let checked = plan.check(&store, &env)?;
            let how = if simulate {
                ensure!(
                    !checked.course().publishes() && publish.publish_remote.is_none(),
                    "a simulation cannot publish"
                );
                Start::Simulation
            } else {
                check_available(checked.course())?;
                course_worker::check_start(&config, &checked).map_err(anyhow::Error::msg)?;
                let bd = workspace_bd(&config, &workspace);
                let scope = publish.scope(&config, &project_root, &bd, &checked).await?;
                ensure!(
                    scope.is_some() || !checked.course().publishes(),
                    "the course writes to a remote service. Permit it for this voyage with \
                     --publish-remote"
                );
                if let Some(scope) = &scope
                    && !yes
                {
                    ensure!(!json, "give --yes with --json to permit the publishing");
                    eprint!("{}", scope.text());
                    if !confirm("Start this voyage and permit this publishing?").await? {
                        bail!("nothing started");
                    }
                }
                Start::Real(scope.map(|scope| Box::new(scope.permission)))
            };
            (Job::Start(Box::new(checked), how), config, agents)
        }
        CourseCommand::Drive { id, .. } => {
            let (config, agents) = load()?;
            (Job::Drive(id), config, agents)
        }
        CourseCommand::Pause { id, reason } => controls(id, Control::Pause { reason })?,
        CourseCommand::Resume { id } => controls(id, Control::Resume)?,
        CourseCommand::Retry { id, navpoint } => controls(id, Control::Retry { navpoint })?,
        CourseCommand::Answer {
            id,
            question,
            option,
            text,
        } => {
            let choice = Choice::parse(&option).context("use --option retry, take-over or stop")?;
            let decided = Decided {
                question: Uuid::parse_str(&question).context("invalid question id")?,
                choice,
                text,
            };
            controls(id, Control::Answer(decided))?
        }
        CourseCommand::TakeOver { id, reason } => controls(id, Control::TakeOver { reason })?,
    };
    let bd = workspace_bd(&config, &workspace);
    let settings = RuntimeOptions {
        tmux_socket: config.tmux.socket.clone(),
        bd: options.bd.clone(),
        bdm_exe: std::env::current_exe()?,
        project_root,
        workspace,
        monitor_interval: DEFAULT_MONITOR_INTERVAL,
        gh: "gh".into(),
        lock_program: None,
    };
    let runtime = Runtime::open(paths, config.clone(), agents, settings).await?;
    let programs = SystemRunner::default();
    match job {
        Job::Start(start, how) => {
            let voyage = start_voyage(&runtime, *start, how).await?;
            show(&voyage, &Records::default(), json, false);
        }
        Job::Drive(id) => {
            let caller = caller(&runtime).await?;
            let runner = Runner::new(&runtime);
            if store.status(&id)?.progress.simulation {
                runner.drive(&caller, &id, &mut Simulation).await?;
            } else {
                let mut actions = adapters(&runtime, &config, &overrides, &store, &bd, &programs);
                let runner = runner.with_inbox(inbox(&runtime, bd.clone()).await);
                runner.drive(&caller, &id, &mut actions).await?;
            }
        }
        Job::Control(id, command) => {
            let (voyage, warning) =
                control_voyage(&runtime, &config, &bd, &store, &id, command).await?;
            if let Some(warning) = warning {
                eprintln!("bdm: warning: {}", one_line(&warning, 600));
            }
            show(&voyage, &Records::load(&store, &id)?, json, true);
        }
    }
    Ok(())
}

/// The real actions of a voyage.
fn adapters<'a>(
    runtime: &'a Runtime,
    config: &'a Config,
    overrides: &ConfigOverrides,
    store: &CourseStore,
    beads: &'a BdCli,
    programs: &'a SystemRunner,
) -> Adapters<
    impl Actions + Send + 'a,
    impl Actions + Send + 'a,
    impl Actions + Send + 'a,
    impl Actions + Send + 'a,
    impl Actions + Send + 'a,
> {
    let host = VoyageHost {
        runtime,
        config,
        beads,
    };
    Adapters {
        intake: intake::adapter(runtime, beads.clone()),
        worker: Worker::new(store.clone(), beads, host),
        verifier: verify::adapter(runtime, store, beads),
        watcher: Watcher::new(
            store.clone(),
            runtime.options().project_root.clone(),
            programs,
            intake::secrets(),
        ),
        publisher: Publisher::new(
            store.clone(),
            runtime.options().project_root.clone(),
            programs,
            beads,
            verify::adapter(runtime, store, beads),
            ProjectRules {
                runtime,
                overrides: overrides.clone(),
                beads,
            },
        ),
    }
}

async fn inbox(runtime: &Runtime, bd: BdCli) -> Decisions<BdCli> {
    Decisions::new(bd, bd_actor(&runtime.options().project_root).await)
}

/// Does a command of the operator, also for the TUI. The text is a warning.
pub(crate) async fn control_voyage(
    runtime: &Runtime,
    config: &Config,
    bd: &BdCli,
    store: &CourseStore,
    id: &str,
    command: Control,
) -> anyhow::Result<(Voyage, Option<String>)> {
    let caller = caller(runtime).await?;
    let runner = Runner::new(runtime);
    caller.check_operator("control a course")?;
    let operator = bd_actor(&runtime.options().project_root).await;
    // A simulation writes no bead, so its questions stay on the voyage.
    if store.status(id)?.progress.simulation {
        let actions = &mut Simulation;
        control(runtime, &runner, &caller, id, operator, command, actions).await
    } else {
        if let Control::Revise(plan, _) = &command {
            course_worker::check_start(config, plan.start()).map_err(anyhow::Error::msg)?;
        }
        let programs = SystemRunner::default();
        // A command launches no action, so it reads no rules of the project.
        let overrides = ConfigOverrides::default();
        let actions = &mut adapters(runtime, config, &overrides, store, bd, &programs);
        let runner = runner.with_inbox(inbox(runtime, bd.clone()).await);
        control(runtime, &runner, &caller, id, operator, command, actions).await
    }
}

async fn control<B: Backend>(
    runtime: &Runtime,
    runner: &Runner<'_, B>,
    caller: &StepCaller,
    id: &str,
    operator: String,
    command: Control,
    actions: &mut impl Actions,
) -> anyhow::Result<(Voyage, Option<String>)> {
    let woken = match command {
        Control::Pause { reason } => {
            return Ok((runner.pause(caller, id, operator, reason).await?, None));
        }
        Control::TakeOver { reason } => {
            return Ok(runner.take_over(caller, id, operator, reason).await?);
        }
        Control::Revise(plan, authorized) => {
            let revised = runner.revise(caller, id, *plan, authorized, operator);
            return Ok((revised.await?, None));
        }
        Control::Resume => runner.resume(caller, id).await?,
        Control::Retry { navpoint } => {
            runner
                .retry(caller, id, &navpoint, operator, actions)
                .await?
        }
        Control::Answer(decided) => {
            runner
                .answer(caller, id, decided, operator, actions)
                .await?
        }
    };
    let Woken {
        voyage,
        needs_driver,
    } = woken;
    if needs_driver {
        launch_driver(runtime, &voyage).await?;
    }
    Ok((voyage, None))
}

async fn launch_driver(runtime: &Runtime, voyage: &Voyage) -> anyhow::Result<()> {
    let id = &voyage.start.id;
    runtime
        .start_driver(&driver(runtime, voyage)?)
        .await
        .with_context(|| {
            format!(
                "could not start the driver of {id}. After 30 seconds, run: bdm course resume {id}"
            )
        })
}

pub(crate) async fn caller(runtime: &Runtime) -> anyhow::Result<StepCaller> {
    let caller = super::find_caller(runtime).await?;
    Ok(caller.map_or(StepCaller::Operator, StepCaller::Unknown))
}

/// [`start_voyage`] for a simulation, also for the TUI.
pub(crate) async fn start_simulation(
    runtime: &Runtime,
    start: CheckedStart,
) -> anyhow::Result<Voyage> {
    start_voyage(runtime, start, Start::Simulation).await
}

/// How a voyage starts.
enum Start {
    Simulation,
    /// With the permission that the operator gave. `None`: it stays local.
    Real(Option<Box<Permission>>),
}

/// Records the start and runs its detached driver.
async fn start_voyage(
    runtime: &Runtime,
    start: CheckedStart,
    how: Start,
) -> anyhow::Result<Voyage> {
    let caller = caller(runtime).await?;
    caller.check_operator("start a course")?;
    let operator = bd_actor(&runtime.options().project_root).await;
    let runner = Runner::new(runtime);
    let voyage = match how {
        Start::Simulation => runner.begin(&caller, operator, start).await?,
        Start::Real(None) => runner.begin_real(&caller, operator, start).await?,
        Start::Real(Some(permission)) => {
            let begun = runner.begin_permitted(&caller, operator, start, *permission);
            begun.await?
        }
    };
    launch_driver(runtime, &voyage).await?;
    Ok(voyage)
}

fn list(store: &CourseStore, json: bool) -> anyhow::Result<()> {
    let library = store.load()?;
    let mut courses = examples::all();
    courses.extend(library.courses);
    let mut navpoints = NavpointDef::built_in();
    navpoints.extend(library.navpoints);
    if json {
        println!(
            "{}",
            json!({"courses": courses, "recent": library.recent, "navpoints": navpoints})
        );
    } else {
        println!("Courses");
        for course in courses {
            println!(
                "  {} ({} steps)",
                one_line(&course.name, 80),
                course.navpoints.len()
            );
        }
        println!("Recent");
        for entry in library.recent {
            println!(
                "  {}  {}",
                entry.started_at,
                one_line(&entry.course.name, 80)
            );
        }
        println!("Navpoints");
        for def in navpoints {
            println!(
                "  {}  {}",
                one_line(&def.action, 80),
                one_line(&def.name, 80)
            );
        }
    }
    Ok(())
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

pub(crate) fn response(rule: &Response) -> String {
    match rule {
        Response::Ask => "ask".into(),
        Response::Stop => "stop".into(),
        Response::Retry { times } => format!("retry up to {} times", times.unwrap_or_default()),
        Response::ReturnTo { navpoint, times } => format!(
            "return to {navpoint} up to {} times",
            times.unwrap_or_default()
        ),
    }
}

fn preview(checked: &CheckedStart, scope: Option<&Scope>, json: bool) -> anyhow::Result<()> {
    let course = checked.course();
    let inputs = checked.inputs();
    let branch = inputs
        .get(&Fact::Bead)
        .map(|id| worktree::default_branch(id));
    if json {
        println!(
            "{}",
            json!({"course": course, "inputs": inputs, "branch": branch,
            "publishes": course.publishes(),
            "ci_order": course.ci_order().map(|order| order.steps),
            "permission": scope.map(|scope| &scope.permission)})
        );
    } else {
        println!(
            "{}  {}  branch {}",
            one_line(&course.name, 80),
            serde_json::to_string(inputs)?,
            branch.as_deref().unwrap_or("after import")
        );
        for (i, step) in course.navpoints.iter().enumerate() {
            let action = step.def.action().context("unknown action")?;
            println!(
                "{}. {}  {}  {:?}  {} min\n   defect → {}, trouble → {}, exhausted → {:?}",
                i + 1,
                step.id,
                one_line(&step.def.name, 80),
                action.effect,
                step.time_limit().unwrap_or_default(),
                response(&step.on_failure.defect),
                response(&step.on_failure.trouble),
                step.on_failure.exhausted
            );
        }
        if let Some(order) = course.ci_order() {
            println!("CI order: {order}\n   {}", order.needs());
        }
        if course.publishes() && scope.is_none() {
            println!("This course publishes, so its start needs --publish-remote.");
        } else {
            println!("This course can run without --simulate.");
            let adapter = |step: &Navpoint| step.def.action().map(Action::adapter);
            if course
                .navpoints
                .iter()
                .any(|step| adapter(step) == Some(Adapter::Worker))
            {
                println!("It claims the bead and starts a worker.");
            }
            if course
                .navpoints
                .iter()
                .any(|step| adapter(step) == Some(Adapter::Verifier))
            {
                println!("It checks the commit in sandboxed sessions, which change no branch.");
            }
            if course
                .navpoints
                .iter()
                .any(|step| adapter(step) == Some(Adapter::Watcher))
            {
                println!("It reads the CI of the commit. The wait uses no agent slot.");
            }
        }
        if let Some(scope) = scope {
            print!("{}", scope.text());
        }
    }
    Ok(())
}

/// What the adapters recorded next to the progress of a voyage.
#[derive(Default)]
struct Records {
    worker: Option<WorkerRecord>,
    evidence: Evidence,
    ci: Vec<CiEntry>,
    permission: Option<Permission>,
    publication: Option<Publication>,
}

impl Records {
    fn load(store: &CourseStore, id: &str) -> anyhow::Result<Self> {
        Ok(Self {
            worker: store.worker(id)?,
            evidence: store.evidence(id)?,
            ci: store.ci(id)?.entries,
            permission: store.permission(id)?,
            publication: store.publication(id)?,
        })
    }
}

fn show(voyage: &Voyage, records: &Records, json: bool, detail: bool) {
    if json {
        let mut value = json!(voyage);
        value["status"] = json!(voyage.status());
        if detail {
            value["steps"] = json!(voyage.steps());
        }
        if let Some(worker) = &records.worker {
            value["worker"] = json!(worker);
        }
        if !records.evidence.entries.is_empty() {
            value["evidence"] = json!(records.evidence.entries);
        }
        if !records.ci.is_empty() {
            value["ci"] = json!(records.ci);
        }
        if let Some(permission) = &records.permission {
            value["permission"] = json!(permission);
        }
        if let Some(publication) = &records.publication {
            value["publication"] = json!(publication);
        }
        println!("{value}");
        return;
    }
    let p = &voyage.progress;
    let status = voyage.status();
    println!(
        "{}",
        one_line(
            &format!(
                "{}  {}  {}  {}  {}  {} attempt {}  next {:?}  {}",
                p.id,
                if p.simulation { "simulation" } else { "real" },
                status.issue.as_deref().unwrap_or("?"),
                status.course,
                p.state,
                p.current,
                p.attempt,
                p.next,
                p.reason.as_deref().unwrap_or_default()
            ),
            600
        )
    );
    if detail {
        for line in status_lines(&status) {
            println!("{}", one_line(&line, 600));
        }
        println!(
            "Operator {}  branch {}",
            one_line(&p.operator, 100),
            one_line(p.branch.as_deref().unwrap_or("-"), 120)
        );
        if let Some(hold) = &voyage.hold {
            let what = match hold.kind {
                HoldKind::Pause => "Pause",
                HoldKind::HandOff => "Handoff",
            };
            let reason = hold.reason.as_deref().unwrap_or("no reason");
            println!(
                "{}",
                one_line(&format!("{what} by {}: {reason}", hold.by), 600)
            );
        }
        if let Some(operation) = p.outstanding {
            let is_running = matches!(p.state, State::Running | State::Waiting);
            let text = if is_running {
                "runs"
            } else {
                "has no certain result"
            };
            println!("Outstanding operation {operation} {text}");
        }
        for a in &p.attempts {
            let result = match &a.outcome {
                None => "pending".into(),
                Some(Outcome::Passed(_)) => "passed".into(),
                Some(Outcome::Waiting(reason)) => format!("waiting for {reason}"),
                Some(Outcome::Failed(kind, reason)) => format!("{kind}  {reason}"),
                Some(Outcome::Dialog(session)) => format!("dialog in {session}"),
                Some(Outcome::Held(reason)) => format!("held  {reason}"),
                Some(Outcome::Rejected(reason)) => format!("rejected  {reason}"),
            };
            let line = format!(
                "{} #{}  {result}  {}  {}",
                a.navpoint,
                a.number,
                a.session.as_deref().unwrap_or_default(),
                a.evidence.join(", ")
            );
            println!("  {}", one_line(&line, 600));
        }
        if let Some(worker) = &records.worker {
            show_worker(worker);
        }
        records.evidence.entries.iter().for_each(show_evidence);
        records.ci.iter().for_each(show_ci);
        if let Some(permission) = &records.permission {
            show_publication(permission, records.publication.as_ref());
        }
        if let Some(question) = &p.question {
            ask(&p.id, question);
        }
    }
}

fn status_lines(status: &Status) -> Vec<String> {
    let mut lines = vec![format!(
        "Status {}  step {} of {}  {}",
        status.label(),
        status.step,
        status.steps,
        status.navpoint
    )];
    lines.push(format!("Next  {}", status.next));
    lines.extend(status.milestone());
    let links = [
        ("Session", &status.session),
        ("Decision", &status.decision),
        ("Tests", &status.tests),
        ("CI", &status.ci),
        ("Pull request", &status.pull_request),
    ];
    let present = links
        .into_iter()
        .filter_map(|(name, value)| Some(format!("{name}  {}", value.as_ref()?)));
    lines.extend(present);
    lines
}

fn summary_text(summary: &Summary) -> String {
    let mut text = String::new();
    for status in &summary.voyages {
        let line = format!(
            "{}  {}  {}  {}/{} {} attempt {}  {}  next: {}",
            status.id,
            status.issue.as_deref().unwrap_or("?"),
            status.course,
            status.step,
            status.steps,
            status.navpoint,
            status.attempt,
            status.label(),
            status.next
        );
        text.push_str(&one_line(&line, 600));
        text.push('\n');
    }
    if summary.voyages.is_empty() {
        text.push_str("No running or waiting voyages\n");
    }
    if summary.more > 0 {
        text.push_str(&format!("{} more\n", summary.more));
    }
    text.push_str(&format!(
        "Last 24 hours: {} finished, {} failed\n",
        summary.finished, summary.failed
    ));
    if summary.unreadable > 0 {
        text.push_str(&format!("{} not readable\n", summary.unreadable));
    }
    text
}

/// The line of work: a closed bead does not end the voyage, so the commit is on
/// a line of its own.
fn show_worker(worker: &WorkerRecord) {
    let or_none = |value: Option<&str>| one_line(value.unwrap_or("-"), 200);
    let worktree = worker.worktree.as_ref().map(|path| path.to_string_lossy());
    println!(
        "Worker {}  branch {}  base {}\n  worktree {}\n  start commit {}\n  result commit {}",
        or_none(worker.session.as_ref().map(|s| s.name.as_str())),
        or_none(worker.branch.as_deref()),
        or_none(worker.base.as_deref()),
        or_none(worktree.as_deref()),
        or_none(worker.start_commit.as_deref()),
        or_none(worker.commit()),
    );
    if let Some(paths) = &worker.expected_paths {
        println!("  expected paths {}", one_line(&paths.join(", "), 600));
    }
}

/// Who examined which commit, and one line for each criterion or check.
fn show_evidence(entry: &Entry) {
    let examiner = entry.examiner.as_ref();
    let line = format!(
        "Evidence {} #{}  {}  {}  commit {}  base {}",
        entry.navpoint,
        entry.attempt,
        examiner.map_or("no session", |e| e.session.name.as_str()),
        examiner.map_or("-", |e| e.agent.as_str()),
        entry.head,
        entry.base
    );
    println!("{}", one_line(&line, 600));
    for line in entry.lines() {
        println!("  {}", one_line(&line, 600));
    }
}

/// The revision and the checks of the last look.
fn show_ci(entry: &CiEntry) {
    let line = format!(
        "CI {} #{}  {}",
        entry.navpoint,
        entry.attempt,
        entry.revision()
    );
    println!("{}", one_line(&line, 600));
    for check in &entry.found.checks {
        println!("  {}", one_line(&check.to_string(), 600));
    }
}

fn show_publication(permission: &Permission, publication: Option<&Publication>) {
    let authority = &permission.authority;
    let or_none = |value: Option<&str>| one_line(value.unwrap_or("-"), 200);
    println!(
        "Permitted by {}  remote {}  {}  target {}\n  pushed commit {}\n  pull request {}",
        one_line(&permission.by, 100),
        one_line(&authority.remote, 100),
        one_line(&authority.url, 200),
        one_line(&authority.target, 200),
        or_none(publication.and_then(|p| p.pushed.as_deref())),
        or_none(publication.and_then(|p| Some(p.pull_request.as_ref()?.url.as_str()))),
    );
}

fn ask(id: &str, question: &Question) {
    println!(
        "Question {}  {}",
        question.id,
        one_line(&question.text, 600)
    );
    for item in &question.evidence {
        println!("  evidence  {}", one_line(item, 600));
    }
    for choice in Choice::ALL {
        println!(
            "  {}  {}. {}.",
            choice.id(),
            choice.label(),
            choice.consequence()
        );
    }
    match &question.place {
        Place::Inbox(record) => println!(
            "Answer with: bdm decisions answer {}\nThen run: bdm course resume {id}",
            one_line(record, 100)
        ),
        Place::Pending | Place::Voyage => println!(
            "Answer with: bdm course answer {id} {} --option <option>",
            question.id
        ),
    }
}

/// No subprocess, network, bead write or real evidence.
struct Simulation;

impl Actions for Simulation {
    async fn launch(
        &mut self,
        voyage: &Voyage,
        action: &Action,
        _slot: Option<StartSlot>,
    ) -> Report {
        if action.kind == beadmux_core::course::ActionKind::CheckCi {
            return Report {
                outcome: Outcome::Waiting("simulated CI".into()),
                evidence: vec![],
                session: None,
            };
        }
        self.poll(voyage, action).await
    }

    async fn poll(&mut self, voyage: &Voyage, action: &Action) -> Report {
        let reference = format!(
            "simulation/{}-{}",
            voyage.start.id,
            voyage.progress.attempts.len()
        );
        let values = action
            .gives
            .iter()
            .map(|&fact| {
                let value = match fact {
                    Fact::Bead => format!("sim-{}", voyage.start.id),
                    Fact::Commit => "0".repeat(40),
                    _ => reference.clone(),
                };
                (fact, value)
            })
            .collect();
        Report {
            outcome: Outcome::Passed(values),
            evidence: vec![reference],
            session: None,
        }
    }

    /// A simulated action has no effect. Only a wait goes on.
    async fn observe(&mut self, voyage: &Voyage, _action: &Action) -> Observed {
        let last = voyage.progress.attempts.last();
        let wait = last
            .and_then(|attempt| attempt.outcome.clone())
            .filter(|outcome| matches!(outcome, Outcome::Waiting(_)));
        Observed {
            session: Found::No,
            effect: Found::No,
            result: wait.map(|outcome| Report {
                outcome,
                evidence: vec![],
                session: None,
            }),
        }
    }

    /// The issue and the commit are only examples.
    async fn revision(&mut self, _voyage: &Voyage) -> Result<Revision, String> {
        Ok(Revision::default())
    }
}

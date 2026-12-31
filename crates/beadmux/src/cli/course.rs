//! Guest commands. Reads use workspace discovery only. In particular a preview
//! must never probe the agent CLI, open the runtime or record a start.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, bail, ensure};
use beadmux_beads::bd_actor;
use beadmux_core::agent::hook::SESSION_ENV;
use beadmux_core::course::runner::{Actions, Outcome, Report, Runner, Voyage};
use beadmux_core::course::{
    Action, CheckedStart, Course, CourseStore, Environment, Fact, NavpointDef, Response,
    StartInputs, catalog, examples,
};
use beadmux_core::delegate::{StepCaller, one_line};
use beadmux_core::paths::{CONFIG_DIR_ENV, DATA_DIR_ENV};
use beadmux_core::runtime::{DEFAULT_MONITOR_INTERVAL, Runtime, RuntimeOptions};
use beadmux_core::slots::StartSlot;
use beadmux_core::{AgentRegistry, Config, Paths, worktree};
use beadmux_tmux::NewSession;
use clap::{Args, Subcommand};
use serde_json::json;

use crate::context::{LoadOptions, discover, project_root_of};

#[derive(Debug, Subcommand)]
pub(super) enum CourseCommand {
    /// List built-in, saved and recent courses and standalone navpoints.
    List,
    /// Check inputs and show the steps without starting anything.
    Preview(Plan),
    /// Start a detached simulation. Real actions are unavailable.
    Start {
        #[command(flatten)]
        plan: Plan,
        /// Run fake actions only, without modifying a bead or calling a service.
        #[arg(long)]
        simulate: bool,
    },
    /// Read a voyage and its attempts.
    Status { id: String },
    /// List voyages, newest first.
    History,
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

impl Plan {
    fn check(self, store: &CourseStore, env: &Environment<'_>) -> anyhow::Result<CheckedStart> {
        let library = store.load()?;
        let standalone = self.navpoint.is_some();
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
            // Some standalone actions need only a revision. The voyage also
            // needs the identity of the issue that owns that revision.
            course.starts_with.insert(Fact::Bead);
            inputs.insert(Fact::Bead, bead);
        } else if let Some(key) = self.linear {
            let single = matches!(course.navpoints.as_slice(), [step] if step.on_failure == beadmux_core::course::FailureRules::stop());
            if !standalone && !single {
                course = course.from_linear();
            }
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
        Start(CheckedStart),
        Drive(String),
    }
    let (job, config, agents) = match command {
        CourseCommand::List => return list(&store, json),
        CourseCommand::Status { id } => {
            show(&store.status(&id)?, json, true);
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
                    show(&voyage, false, false);
                }
            }
            return Ok(());
        }
        CourseCommand::Preview(plan) => {
            let (config, agents) = load()?;
            let env = Environment {
                config: &config,
                agents: &agents,
                project_root: &project_root,
            };
            return preview(&plan.check(&store, &env)?, json);
        }
        CourseCommand::Start { plan, simulate } => {
            ensure!(
                simulate,
                "real actions are unavailable. Use --simulate for fake actions"
            );
            let (config, agents) = load()?;
            let env = Environment {
                config: &config,
                agents: &agents,
                project_root: &project_root,
            };
            let checked = plan.check(&store, &env)?;
            ensure!(!checked.course().publishes(), "publication is unavailable");
            (Job::Start(checked), config, agents)
        }
        CourseCommand::Drive { id, .. } => {
            let (config, agents) = load()?;
            (Job::Drive(id), config, agents)
        }
    };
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
    let runtime = Runtime::open(paths, config, agents, settings).await?;
    let caller = super::find_caller(&runtime)
        .await?
        .map_or(StepCaller::Operator, StepCaller::Unknown);
    let runner = Runner::new(&runtime);
    match job {
        Job::Start(start) => {
            caller.check_operator("start a course")?;
            let operator = bd_actor(&runtime.options().project_root).await;
            let voyage = runner.begin(&caller, operator, start).await?;
            let id = &voyage.start.id;
            runtime
                .start_driver(&driver(&runtime, id)?)
                .await
                .with_context(|| format!("could not start the driver of {id}"))?;
            show(&voyage, json, false);
        }
        Job::Drive(id) => {
            runner.drive(&caller, &id, &mut Simulation).await?;
        }
    }
    Ok(())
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

fn driver(runtime: &Runtime, id: &str) -> anyhow::Result<NewSession> {
    fn text(path: &Path) -> anyhow::Result<String> {
        Ok(path.to_str().context("driver path is not UTF-8")?.into())
    }
    let options = runtime.options();
    Ok(NewSession {
        name: id.into(),
        cwd: options.project_root.clone(),
        width: 80,
        height: 24,
        env: vec![
            (DATA_DIR_ENV.into(), text(runtime.paths().data_dir())?),
            (CONFIG_DIR_ENV.into(), text(runtime.paths().config_dir())?),
            (SESSION_ENV.into(), String::new()),
        ],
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

fn response(rule: &Response) -> String {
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

fn preview(checked: &CheckedStart, json: bool) -> anyhow::Result<()> {
    let course = checked.course();
    let inputs = checked.inputs();
    let branch = inputs
        .get(&Fact::Bead)
        .map(|id| worktree::default_branch(id));
    if json {
        println!(
            "{}",
            json!({"course": course, "inputs": inputs, "branch": branch,
            "publishes": course.publishes(), "simulation_only": true})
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
        println!("Simulation only. Publication is unavailable.");
    }
    Ok(())
}

fn show(voyage: &Voyage, json: bool, detail: bool) {
    if json {
        println!("{}", json!(voyage));
        return;
    }
    let p = &voyage.progress;
    let issue = voyage
        .start
        .inputs
        .get(&Fact::Bead)
        .or_else(|| voyage.start.inputs.get(&Fact::LinearIssue));
    println!(
        "{}",
        one_line(
            &format!(
                "{}  simulation  {}  {}  {:?}  {} attempt {}  next {:?}  {}",
                p.id,
                issue.map_or("?", String::as_str),
                voyage.start.course.name,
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
        println!(
            "Operator {}  branch {}",
            one_line(&p.operator, 100),
            one_line(p.branch.as_deref().unwrap_or("-"), 120)
        );
        if let Some(operation) = p.outstanding {
            println!("Outstanding operation {operation}");
        }
        for a in &p.attempts {
            let result = match &a.outcome {
                None => "pending".into(),
                Some(Outcome::Passed(_)) => "passed".into(),
                Some(Outcome::Waiting(reason)) => format!("waiting for {reason}"),
                Some(Outcome::Failed(kind, reason)) => format!("{kind}  {reason}"),
            };
            let line = format!(
                "{} #{}  {result}  {}",
                a.navpoint,
                a.number,
                a.evidence.join(", ")
            );
            println!("  {}", one_line(&line, 600));
        }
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
        }
    }
}

//! What a command says about the workflow that it starts: the options, the
//! plan and the question to publish. `bdm start --workflow`, `bdm queue add` and
//! the older `bdm course` use it. Also `bdm workflow`, which only reads.

use std::fmt::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, bail, ensure};
use beadmux_beads::BdCli;
use beadmux_core::course::catalog::Adapter;
use beadmux_core::course::publish::{Files, Grant};
use beadmux_core::course::{
    Action, Course, CourseStore, Environment, Fact, Navpoint, NavpointDef, StartInputs, examples,
};
use beadmux_core::decisions::escape_json;
use beadmux_core::delegate::one_line;
use beadmux_core::finish::Finish;
use beadmux_core::runtime::{DEFAULT_MONITOR_INTERVAL, Runtime, RuntimeOptions};
use beadmux_core::start::{
    Ask, Consent, Issue, Mode, Preview, Publishing, Request, StartError, Steps, WorkflowRequest,
};
use beadmux_core::{AgentRegistry, Config, Paths, worktree};
use clap::{Args, Subcommand};
use serde_json::json;

use super::course::{caller, response, show_started};
use super::delegate::confirm;
use crate::context::{LoadOptions, discover, project_root_of, workspace_bd};
use crate::start::{Started, Starter};

/// The commands of `bdm workflow`.
#[derive(Debug, Subcommand)]
pub enum WorkflowCommand {
    /// List the workflows and the single steps that a start can name.
    List {
        /// Write JSON instead of text.
        #[arg(long)]
        json: bool,
    },
    /// Show the steps of a workflow, what it needs and how to start it. It needs
    /// no bead.
    Show {
        /// The name of a workflow, the id of an action or the name of a step.
        name: String,
        /// Write JSON instead of text.
        #[arg(long)]
        json: bool,
    },
}

/// The workflow of a start. Without it, the start is one agent.
#[derive(Debug, Args)]
pub struct Selection {
    /// Run this saved or built-in workflow. See `bdm workflow list`.
    #[arg(
        long,
        value_name = "NAME",
        group = "workflow_or_step",
        conflicts_with = "agent"
    )]
    workflow: Option<String>,
    /// Run one step alone: the id of an action or the name of a saved step.
    #[arg(
        long,
        value_name = "NAME",
        group = "workflow_or_step",
        conflicts_with = "agent"
    )]
    step: Option<String>,
    /// Target branch for a workflow that needs it.
    #[arg(long, requires = "workflow_or_step")]
    target: Option<String>,
    /// An additional fact, for example commit=<full-id>. Repeat as needed.
    #[arg(long, value_name = "FACT=VALUE", requires = "workflow_or_step")]
    input: Vec<String>,
    #[command(flatten)]
    publish: Publish,
}

impl Selection {
    /// The request for `bead`, and what it asks to publish. `None`: one agent.
    pub(super) fn request(
        self,
        bead: &str,
    ) -> anyhow::Result<Option<(WorkflowRequest, Option<Grant>)>> {
        let Some(chosen) = self.chosen(None)? else {
            return Ok(None);
        };
        let wish = chosen.grant.clone();
        let issue = Issue::Bead(bead.to_owned());
        Ok(Some((chosen.request(issue, false)?, wish)))
    }

    /// clap does not ask for the workflow when it conflicts with another
    /// option, so this refuses an option that has no effect without one.
    fn chosen(self, reuse: Option<String>) -> anyhow::Result<Option<Chosen>> {
        let grant = self.publish.grant();
        let steps = match (self.workflow, self.step, reuse) {
            (Some(name), ..) => Steps::Named(name),
            (None, Some(name), _) => Steps::Alone(name),
            (None, None, Some(run)) => Steps::OfRun(run),
            (None, None, None) => {
                ensure!(
                    grant.is_none() && self.target.is_none() && self.input.is_empty(),
                    "use --publish-remote, --target and --input with --workflow or --step"
                );
                return Ok(None);
            }
        };
        Ok(Some(Chosen {
            steps,
            target: self.target,
            input: self.input,
            grant,
        }))
    }
}

/// The options of one workflow start, whatever the names of the options are.
pub(super) struct Chosen {
    pub steps: Steps,
    pub target: Option<String>,
    pub input: Vec<String>,
    pub grant: Option<Grant>,
}

impl Chosen {
    pub fn request(self, issue: Issue, simulate: bool) -> anyhow::Result<WorkflowRequest> {
        let mode = match (simulate, self.grant) {
            (true, Some(_)) => return Err(StartError::SimulatedPublication.into()),
            (true, None) => Mode::Simulation,
            (false, grant) => Mode::Real(grant),
        };
        Ok(WorkflowRequest {
            issue,
            steps: self.steps,
            inputs: inputs(self.target, self.input)?,
            mode,
        })
    }
}

/// How `bdm start` answers.
#[derive(Debug, Clone, Copy)]
pub(super) struct StartOutput {
    pub preview: bool,
    pub yes: bool,
    pub json: bool,
}

/// The options of `bdm start` for a workflow, and its preview.
#[derive(Debug, Args)]
pub struct StartWork {
    #[command(flatten)]
    selection: Selection,
    /// Run the steps of an earlier run again, with new inputs.
    #[arg(long, value_name = "RUN", group = "workflow_or_step")]
    reuse: Option<String>,
    /// Run the workflow on this Linear issue, for example ENG-123.
    #[arg(
        long,
        value_name = "KEY",
        requires = "workflow_or_step",
        conflicts_with = "bead"
    )]
    linear: Option<String>,
    /// Show the plan and where the work stops. It starts nothing and changes
    /// nothing.
    #[arg(long, conflicts_with = "project")]
    pub preview: bool,
    /// Run fake actions only: no bead changes and no agent starts.
    #[arg(long, requires = "workflow_or_step")]
    simulate: bool,
    /// Permit the publishing that you name with --publish-remote without a
    /// question.
    #[arg(long, requires = "publish_remote", conflicts_with = "preview")]
    pub yes: bool,
}

impl StartWork {
    /// The workflow that the operator selected. `None`: one agent.
    pub(super) fn request(self, bead: Option<String>) -> anyhow::Result<Option<WorkflowRequest>> {
        let Some(chosen) = self.selection.chosen(self.reuse)? else {
            // Never a real agent in project of a simulation.
            ensure!(
                !self.simulate && self.linear.is_none() && !self.yes,
                "use --simulate, --linear and --yes with --workflow or --step"
            );
            return Ok(None);
        };
        let issue = match (bead, self.linear) {
            (Some(bead), _) => Issue::Bead(bead),
            (None, Some(key)) => Issue::Linear(key),
            (None, None) => bail!("give a bead id or --linear"),
        };
        chosen.request(issue, self.simulate).map(Some)
    }
}

/// The permission to publish, for one run. A saved workflow, a run that you reuse
/// and a bead cannot give it.
#[derive(Debug, Args)]
pub(super) struct Publish {
    /// Permit this run to push the branch of the bead to this remote, and to
    /// open one pull request to --target, when the workflow has these steps.
    #[arg(long, value_name = "REMOTE")]
    publish_remote: Option<String>,
    /// A file or folder that the run can publish. Repeat as needed. Default:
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
    /// Necessary without a worker in the workflow: bdm then does not know the
    /// beads of the commits.
    #[arg(long, requires = "publish_remote")]
    accept_commits: bool,
}

impl Publish {
    /// The choices of the operator. `None`: the run is local.
    pub(super) fn grant(self) -> Option<Grant> {
        Some(Grant {
            remote: self.publish_remote?,
            paths: self.publish_path,
            any_path: self.publish_any_path,
            draft: self.allow_draft,
            update: self.allow_updates,
            accept_commits: self.accept_commits,
        })
    }
}

/// The values of the start and the plan of a queued workflow, for its approval.
pub(super) fn queued_text(preview: &Preview) -> String {
    let inputs = match preview {
        Preview::Workflow(plan) => Some(plan.start.inputs()),
        _ => None,
    };
    let inputs = inputs.into_iter().flatten();
    let inputs = inputs.map(|(fact, value)| one_line(&format!("{fact}: {value}"), 600));
    let inputs: String = inputs.map(|line| format!("  {line}\n")).collect();
    inputs + &finish_text(&preview.finish())
}

/// Where the run stops, and each step before it.
fn finish_text(finish: &Finish) -> String {
    let lines = finish.lines();
    let lines = lines.iter().map(|line| one_line(line, 600) + "\n");
    lines.collect()
}

/// The permission that the operator can give, as text.
fn publishing_text(publishing: &Publishing) -> String {
    let line = |text: &str| one_line(text, 600);
    let permission = &publishing.permission;
    let authority = &permission.authority;
    let actions: Vec<&str> = permission.actions.iter().map(String::as_str).collect();
    let yes_no = |is_permitted| if is_permitted { "yes" } else { "no" };
    let files = match &permission.files {
        Files::Only(paths) => paths.join(", "),
        Files::Any => "each file outside .github".to_owned(),
    };
    let source = permission.source.as_deref();
    let text = format!(
        "Publishing  YOU PERMIT IT FOR THIS RUN ONLY\n  \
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
    text
}

/// The values of a start from `--target` and `--input`.
fn inputs(target: Option<String>, items: Vec<String>) -> anyhow::Result<StartInputs> {
    let mut inputs = StartInputs::new();
    if let Some(target) = target {
        inputs.insert(Fact::Target, target);
    }
    for item in items {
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
    Ok(inputs)
}

/// Asks the operator for what `preview` needs. An error: nothing starts.
pub(super) async fn consent(
    preview: &Preview,
    yes: bool,
    json: bool,
) -> anyhow::Result<Option<Consent>> {
    preview.check()?;
    let Some(Ask::Publish(publishing)) = preview.asks() else {
        return Ok(None);
    };
    if !yes {
        ensure!(!json, "give --yes with --json to permit the publishing");
        eprint!("{}", finish_text(&preview.finish()));
        eprint!("{}", publishing_text(publishing));
        if !confirm("Start this run and permit this publishing?").await? {
            bail!("nothing started");
        }
    }
    Ok(Some(preview.accept()))
}

/// The project of a command on workflows. It reads the workspace only: no agent
/// CLI, no runtime and no record.
pub(super) struct Project {
    pub paths: Paths,
    pub workspace: PathBuf,
    pub project_root: PathBuf,
    pub store: CourseStore,
}

impl Project {
    pub async fn find(options: &LoadOptions) -> anyhow::Result<Self> {
        let paths = Paths::from_env()?;
        let (global, _) = Config::load(&paths, None, &options.overrides())?;
        let workspace = discover(&global, &options.dir).await?.1.path;
        Ok(Self::of(paths, workspace))
    }

    pub fn of(paths: Paths, workspace: PathBuf) -> Self {
        Self {
            store: CourseStore::for_workspace(&paths, &workspace),
            project_root: project_root_of(&workspace),
            paths,
            workspace,
        }
    }

    pub fn settings(&self, options: &LoadOptions) -> anyhow::Result<ProjectSettings> {
        let overrides = options.overrides();
        let (config, _) = Config::load(&self.paths, Some(&self.project_root), &overrides)?;
        let (agents, _) = AgentRegistry::load(&self.paths)?;
        let bd = workspace_bd(&config, &self.workspace);
        Ok(ProjectSettings { config, agents, bd })
    }

    /// Opens the runtime, for a command that changes something.
    pub async fn open(
        &self,
        options: &LoadOptions,
        settings: &ProjectSettings,
    ) -> anyhow::Result<Runtime> {
        let config = &settings.config;
        let runtime = RuntimeOptions {
            tmux_socket: config.tmux.socket.clone(),
            bd: options.bd.clone(),
            bdm_exe: std::env::current_exe()?,
            project_root: self.project_root.clone(),
            workspace: self.workspace.clone(),
            monitor_interval: DEFAULT_MONITOR_INTERVAL,
            gh: "gh".into(),
            lock_program: None,
        };
        let (paths, agents) = (self.paths.clone(), settings.agents.clone());
        Ok(Runtime::open(paths, config.clone(), agents, runtime).await?)
    }
}

pub(super) struct ProjectSettings {
    pub config: Config,
    pub agents: AgentRegistry,
    pub bd: BdCli,
}

impl ProjectSettings {
    async fn preview(
        &self,
        project: &Project,
        request: WorkflowRequest,
    ) -> anyhow::Result<Preview> {
        let env = Environment {
            config: &self.config,
            agents: &self.agents,
            project_root: &project.project_root,
        };
        let starter = Starter::without_runtime(env, project.store.clone(), &self.bd);
        starter.preview(Request::Workflow(request)).await
    }
}

/// Shows the plan of `request`. It starts nothing and writes nothing.
pub(super) async fn show_plan(
    options: &LoadOptions,
    project: &Project,
    request: WorkflowRequest,
    json: bool,
) -> anyhow::Result<()> {
    let preview = project.settings(options)?.preview(project, request).await?;
    print_plan(&preview, json)
}

/// Starts `request`, after the question for what it publishes. Gives the id of
/// the run.
pub(super) async fn start(
    options: &LoadOptions,
    project: &Project,
    request: WorkflowRequest,
    yes: bool,
    json: bool,
) -> anyhow::Result<String> {
    let settings = project.settings(options)?;
    // Before the runtime opens, so a refused start changes nothing.
    let preview = settings.preview(project, request).await?;
    let consent = consent(&preview, yes, json).await?;
    let runtime = project.open(options, &settings).await?;
    let caller = caller(&runtime).await?;
    let starter = Starter::new(&runtime, &settings.config, &settings.bd, caller);
    let started = starter.start(preview, consent.as_ref()).await?;
    if let Started::Workflow(voyage) = &started {
        show_started(voyage, json);
    }
    Ok(started.run())
}

/// `bdm start --workflow` and its other forms.
pub(super) async fn run_start(
    options: &LoadOptions,
    request: WorkflowRequest,
    StartOutput { preview, yes, json }: StartOutput,
) -> anyhow::Result<ExitCode> {
    let project = Project::find(options).await?;
    if preview {
        show_plan(options, &project, request, json).await?;
    } else {
        let run = start(options, &project, request, yes, json).await?;
        if !json {
            println!("See the run with: bdm run status {run}");
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// `bdm workflow`.
pub(super) async fn run(
    options: &LoadOptions,
    command: WorkflowCommand,
) -> anyhow::Result<ExitCode> {
    let store = Project::find(options).await?.store;
    match command {
        WorkflowCommand::List { json } => list(&store, json)?,
        WorkflowCommand::Show { name, json } => show(&store, &name, json)?,
    }
    Ok(ExitCode::SUCCESS)
}

fn list(store: &CourseStore, json: bool) -> anyhow::Result<()> {
    let library = store.load()?;
    let built_in = examples::all().into_iter().map(|course| (course, true));
    let saved = library.courses.into_iter().map(|course| (course, false));
    let workflows: Vec<(Course, bool)> = built_in.chain(saved).collect();
    let mut steps = NavpointDef::built_in();
    steps.extend(library.navpoints);
    if json {
        let workflows = workflows.iter().map(|(course, is_built_in)| {
            let steps: Vec<&str> = course.navpoints.iter().map(|s| s.id.as_str()).collect();
            json!({"name": course.name, "built_in": is_built_in, "steps": steps,
                "publishes": course.publishes()})
        });
        let workflows: Vec<_> = workflows.collect();
        return print_json(&json!({"workflows": workflows, "steps": steps}));
    }
    println!("Workflows (bdm start <bead> --workflow <name>)");
    for (course, _) in &workflows {
        let names: Vec<&str> = course.navpoints.iter().map(|s| s.id.as_str()).collect();
        let publishes = if course.publishes() {
            "  publishes"
        } else {
            ""
        };
        let (name, names) = (one_line(&course.name, 80), names.join(" → "));
        println!("  {name}: {}{publishes}", one_line(&names, 300));
    }
    println!("Steps (bdm start <bead> --step <name>)");
    for def in &steps {
        // A plain step has the id of its action. A saved step has only its name.
        let plain = def.action().filter(|action| action.title == def.name);
        let name = plain.map_or(def.name.as_str(), |action| action.id);
        let summary = def.action().map_or("", |action| action.summary);
        println!("  {}: {}", one_line(name, 80), one_line(summary, 200));
    }
    Ok(())
}

fn show(store: &CourseStore, name: &str, json: bool) -> anyhow::Result<()> {
    let workflow = match Steps::Named(name.to_owned()).definition(store) {
        Err(StartError::UnknownWorkflow(_)) => None,
        found => Some(found?),
    };
    let option = if workflow.is_some() {
        "--workflow"
    } else {
        "--step"
    };
    let course = match workflow {
        Some(course) => course,
        None => match Steps::Alone(name.to_owned()).definition(store) {
            Err(StartError::UnknownStep(_)) => {
                bail!("no workflow and no step has the name {name:?}. Run `bdm workflow list`")
            }
            found => found?,
        },
    };
    if json {
        return print_json(&json!({
            "name": course.name, "is_step": option == "--step", "needs": course.starts_with,
            "steps": course.navpoints, "publishes": course.publishes(),
            "ci_order": course.ci_order().map(|order| order.steps),
        }));
    }
    println!("{}", one_line(&course.name, 80));
    print!("{}", steps_text(&course)?);
    let needs = serde_json::to_value(&course.starts_with)?;
    let needs = needs.as_array().into_iter().flatten();
    let needs: Vec<&str> = needs.filter_map(|fact| fact.as_str()).collect();
    println!("It needs: {}", needs.join(", "));
    if course.publishes() {
        println!("It publishes, so its start needs --publish-remote and your yes.");
    }
    println!(
        "Preview it with: bdm start <bead> {option} {:?} --preview",
        one_line(name, 80)
    );
    Ok(())
}

fn print_json(value: &serde_json::Value) -> anyhow::Result<()> {
    println!("{}", escape_json(&serde_json::to_string_pretty(value)?));
    Ok(())
}

/// The steps in their order, with the response to each failure.
fn steps_text(course: &Course) -> anyhow::Result<String> {
    let mut text = String::new();
    for (i, step) in course.navpoints.iter().enumerate() {
        let action = step.def.action().context("unknown action")?;
        writeln!(
            text,
            "{}. {}  {}  {:?}  {} min\n   defect → {}, trouble → {}, exhausted → {:?}",
            i + 1,
            step.id,
            one_line(&step.def.name, 80),
            action.effect,
            step.time_limit().unwrap_or_default(),
            response(&step.on_failure.defect),
            response(&step.on_failure.trouble),
            step.on_failure.exhausted
        )?;
    }
    if let Some(order) = course.ci_order() {
        writeln!(text, "CI order: {order}\n   {}", order.needs())?;
    }
    Ok(text)
}

fn print_plan(preview: &Preview, json: bool) -> anyhow::Result<()> {
    let Preview::Workflow(plan) = preview else {
        bail!("this preview has no steps");
    };
    let (course, inputs) = (plan.start.course(), plan.start.inputs());
    let publishing = plan.publishing.as_ref();
    let branch = inputs
        .get(&Fact::Bead)
        .map(|id| worktree::default_branch(id));
    if json {
        println!(
            "{}",
            json!({"course": course, "inputs": inputs, "branch": branch,
            "publishes": course.publishes(),
            "ci_order": course.ci_order().map(|order| order.steps),
            "permission": publishing.map(|publishing| &publishing.permission),
            "finish": preview.finish(),
            "refusal": plan.refusal})
        );
    } else {
        println!(
            "{}  {}  branch {}",
            one_line(&course.name, 80),
            serde_json::to_string(inputs)?,
            branch.as_deref().unwrap_or("after import")
        );
        print!("{}", steps_text(course)?);
        if course.publishes() && publishing.is_none() {
            println!("This workflow publishes, so its start needs --publish-remote.");
        } else if let Some(reason) = &plan.refusal {
            println!("This workflow cannot start now: {}", one_line(reason, 600));
        } else {
            println!("This workflow can run without --simulate.");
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
        print!("{}", finish_text(&preview.finish()));
        if let Some(publishing) = publishing {
            print!("{}", publishing_text(publishing));
        }
    }
    Ok(())
}

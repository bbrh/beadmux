//! The commands that start, attach, stop and resume agents, and remove
//! their worktrees.

use std::fmt;
use std::io::{BufRead as _, IsTerminal as _, Read as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::str::FromStr;
use std::time::Duration;

use anyhow::{Context as _, bail};
use beadmux_beads::{Bead, BeadId};
use beadmux_core::agent::hook::SESSION_ENV;
use beadmux_core::agent::prompt::{PROMPT_LIMIT, PromptProblem, check_prompt};
use beadmux_core::decisions::{clean_line, escape_json};
use beadmux_core::delegate::one_line;
use beadmux_core::finish::{At, Finish};
use beadmux_core::promote::SessionPromotion;
use beadmux_core::routing::{AgentTraits, NotChecked};
use beadmux_core::runs::session_mark;
use beadmux_core::runtime::{BranchOutcome, CaptureRequest, Runtime, SessionView, StartOptions};
use beadmux_core::start::{AgentRequest, Preview, Request};
use beadmux_core::usage::{Feature, Recorder};
use beadmux_core::worktree::{BranchRule, branch_from_text, is_valid_branch_name};
use beadmux_core::{CoreError, EffortChoice, LockState, ModelChoice, session_name_for_bead};
use chrono::Utc;
use serde_json::json;

use super::course::step_caller;
use super::ls;
use crate::context::{AgentCli, AppContext};
use crate::delegate::{StartKind, guard_start};
use crate::promotion;
use crate::start::{Started, Starter};
use crate::usage;

/// The pane size when the terminal size is not known.
const FALLBACK_SIZE: PaneSize = PaneSize {
    cols: 200,
    rows: 50,
};
/// The wait after a start before the check for an agent that exited at once.
const START_CHECK_DELAY: Duration = Duration::from_millis(500);
/// The number of output lines in the message for an agent that exited.
const LAST_LINES: usize = 20;
/// After this time, `tmux attach` works. A `tmux attach` that fails ends sooner.
const ATTACHED_AFTER: Duration = Duration::from_secs(1);

/// A pane size, written `COLSxROWS`, for example `200x50`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaneSize {
    pub cols: u16,
    pub rows: u16,
}

impl PaneSize {
    /// The size of the terminal of the user, else 200x50.
    pub(crate) fn of_terminal() -> PaneSize {
        match crossterm::terminal::size() {
            Ok((cols, rows)) if cols > 0 && rows > 0 => PaneSize { cols, rows },
            _ => FALLBACK_SIZE,
        }
    }
}

impl FromStr for PaneSize {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let error = || format!("invalid size {text:?}: use COLSxROWS, for example 200x50");
        let (cols, rows) = text.split_once(['x', 'X']).ok_or_else(error)?;
        let cols: u16 = cols.trim().parse().map_err(|_| error())?;
        let rows: u16 = rows.trim().parse().map_err(|_| error())?;
        if cols == 0 || rows == 0 {
            return Err(error());
        }
        Ok(PaneSize { cols, rows })
    }
}

impl fmt::Display for PaneSize {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}x{}", self.cols, self.rows)
    }
}

/// What `bdm start` starts an agent on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartTarget {
    /// A bead id.
    Bead(String),
    /// The next ready bead.
    Next,
    /// A project session: the project root, without a bead.
    Project,
}

/// The arguments of `bdm start`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartArgs {
    pub target: StartTarget,
    /// `Some(true)`: a new git worktree. `Some(false)`: the project root.
    /// `None`: the setting `agent.worktree` decides.
    pub worktree: Option<bool>,
    /// Start also when the bead, or the project root, has a live session.
    pub another: bool,
    pub size: Option<PaneSize>,
    /// The agent id. `None`: the setting `agent.default`.
    pub agent: Option<String>,
    /// Start a bead agent without the setting `agent.wrapper`.
    pub no_wrapper: bool,
    /// `None`: the setting `agents.<id>.model`.
    pub model: Option<ModelChoice>,
    /// `None`: the setting `agents.<id>.effort`.
    pub effort: Option<EffortChoice>,
    /// The profile that gives the agent, the model and the effort
    /// ([`with_profile`]). clap refuses it together with one of them.
    pub profile: Option<String>,
    /// The branch of the worktree of a bead agent ([`parse_branch`]).
    /// `None`: the default branch `bead/<id>`.
    pub branch: Option<String>,
    /// Start a bead agent without its first prompt.
    pub no_prompt: bool,
    /// The file with the first prompt of a project session. `-` reads stdin.
    pub prompt_file: Option<PathBuf>,
    /// Start a project session without the lock of the project root.
    pub unlock: bool,
    /// Print the new session as one JSON object.
    pub json: bool,
    /// Show the plan and start nothing.
    pub preview: bool,
}

/// Reads the value of `--branch`. A space becomes `-`, as in the start
/// window of the TUI. A branch that is not valid gives an error before the
/// claim of the bead.
pub fn parse_branch(text: &str) -> Result<String, CoreError> {
    let branch = branch_from_text(text.trim());
    if is_valid_branch_name(&branch) {
        Ok(branch)
    } else {
        Err(CoreError::InvalidBranch {
            name: text.to_owned(),
            rule: BranchRule::Session,
        })
    }
}

/// `bdm start <bead>` starts an agent on a bead. `bdm start --next` starts
/// an agent on the first bead of `bd ready` that [`next_ready`] accepts.
/// Before the start, `bdm` reads and claims the bead for the prompt (see
/// [`crate::brief`]). `bdm start --project` starts a project session. With
/// `args.json`, stdout gets only the new session as one JSON object.
///
/// [`find_caller`] gives the caller, and thus the owner of
/// the new session (ARCHITECTURE 8.20). A helper session as the caller
/// fails before the claim.
pub async fn start(ctx: &AppContext, args: &StartArgs) -> anyhow::Result<ExitCode> {
    let runtime = ctx.require_runtime()?;
    let caller = find_caller(runtime).await?;
    runtime.check_caller(caller.as_deref())?;
    // The coordinator of a delegated run starts a worker only with
    // `bdm delegate dispatch` (8.21). A manual start reads nothing here.
    let kind = match args.target {
        StartTarget::Project => StartKind::Project,
        StartTarget::Bead(_) | StartTarget::Next => StartKind::Bead,
    };
    guard_start(ctx, caller.as_deref(), kind).await?;
    // `--agent` and `--profile` set `agent.default`, so `tools.claude` is
    // the state of this agent.
    let id = &ctx.config.agent.default;
    let cli = AgentCli::of(&ctx.config, runtime.agents(), id)
        .ok_or_else(|| CoreError::UnknownAgent(id.clone()));
    let cli = match &args.profile {
        Some(name) => cli.with_context(|| format!("cannot use the profile {name:?}"))?,
        None => cli?,
    };
    if let Some(error) = cli.start_error(&ctx.tools.claude) {
        bail!(error);
    }
    let of_profile;
    let args = match &args.profile {
        Some(name) => {
            of_profile = with_profile(ctx, runtime, name, args).await?;
            &of_profile
        }
        None => args,
    };
    let beads = ctx.beads.as_ref();
    let starter = Starter::new(runtime, &ctx.config, beads, step_caller(caller.clone()))
        .with_checked_cli(&cli.id);
    let (bead, title) = match &args.target {
        StartTarget::Project => return start_project(runtime, args, caller, &ctx.usage).await,
        StartTarget::Bead(bead) => (BeadId::new(bead), None),
        StartTarget::Next => {
            let (model, effort) = (args.model.as_ref(), args.effort.as_ref());
            let checked = starter.check_agent(args.agent.as_deref(), model, effort);
            checked.await?;
            let ready = beads.ready().await.context("cannot read the ready beads")?;
            let owners = runtime.voyage_owners().await?;
            let bead = next_ready(&ready, |id| {
                has_live_session(runtime, id) || owners.contains_key(id)
            })
            .context(
                "no ready bead to start: each ready bead is an epic, has an assignee \
                     or has a live agent session",
            )?;
            if !args.json {
                println!("Next ready bead: {} {}", bead.id, clean_line(&bead.title));
            }
            (bead.id.clone(), Some(bead.title.clone()))
        }
    };
    let size = args.size.unwrap_or_else(PaneSize::of_terminal);
    let request = request(args, size, bead, title, caller);
    let preview = starter.preview(request).await?;
    if args.preview {
        show_plan(ctx, runtime, &preview, args)?;
        return Ok(ExitCode::SUCCESS);
    }
    let consent = match &preview {
        Preview::Agent(plan)
            if asks_for_stage(&plan.options, !args.json)
                && ask_finish(&plan.bead, &plan.finish).await? =>
        {
            Some(preview.accept())
        }
        _ => None,
    };
    let finish = preview.finish();
    let started = starter.start(preview, consent.as_ref()).await?;
    let run = started.run();
    let Started::Agent { view, warnings } = started else {
        bail!("{run} is not an agent");
    };
    for warning in warnings {
        report!("warning: {warning}");
    }
    if let Some(code) = check_started(runtime, &view.session.name).await? {
        return Ok(code);
    }
    let worktree = view.session.worktree.is_some();
    record_start(&ctx.usage, args, worktree);
    if args.json {
        return print_json(runtime, *view);
    }
    println!(
        "Started agent session {} on bead {} with {} ({size}).",
        view.session.name, view.session.bead_id, view.session.agent
    );
    if let Some(tree) = &view.session.worktree {
        println!("Worktree: {} (branch {})", tree.path.display(), tree.branch);
    }
    if let Some(found) = &view.session.promotion {
        println!("Base branch: {}", found.base);
        // The record has the stage only after the yes of the operator.
        let (at, remains) = match found.is_none() {
            true => (At::Local, At::Local.remains(finish.source.as_deref(), None)),
            false => (finish.at.clone(), finish.remains()),
        };
        println!("Finish at: {at} ({})", promotion::route_of(found));
        if let Some(remains) = remains {
            println!("Then you: {remains}");
        }
    }
    if let Some(paths) = &view.session.paths {
        println!("Expected paths: {}", paths.expected.join(", "));
    }
    println!("Run: {run}");
    println!("Attach with: bdm attach {}", view.session.name);
    Ok(ExitCode::SUCCESS)
}

/// The request of `bdm start` for one agent on `bead`. `caller` is the agent
/// session that runs the command.
pub(super) fn request(
    args: &StartArgs,
    size: PaneSize,
    bead: BeadId,
    title: Option<String>,
    caller: Option<String>,
) -> Request {
    let options = StartOptions {
        size: (size.cols, size.rows),
        worktree: args.worktree,
        allow_more: args.another,
        agent: args.agent.clone(),
        no_wrapper: args.no_wrapper,
        branch: args.branch.clone(),
        no_prompt: args.no_prompt,
        project_prompt: None,
        model: args.model.clone(),
        effort: args.effort.clone(),
        caller,
        promotion: None,
        stage_confirmed: false,
        paths: None,
        no_earlier_work: false,
        unlock: false,
        slot: None,
        voyage: None,
        run: None,
    };
    Request::Agent(Box::new(AgentRequest {
        bead,
        title,
        options,
        values: None,
    }))
}

/// Counts a start. A start with a profile has a feature more.
fn record_start(usage: &Recorder, args: &StartArgs, worktree: bool) {
    usage.record(start_feature(&args.target, worktree));
    if args.profile.is_some() {
        usage.record(Feature::AgentStartProfile);
    }
}

/// The feature of a start, as in the TUI: the directory of the new agent
/// decides, not the option. `--next` is a feature of its own.
fn start_feature(target: &StartTarget, worktree: bool) -> Feature {
    match target {
        StartTarget::Project => Feature::AgentStartProject,
        StartTarget::Next => Feature::AgentStartNext,
        StartTarget::Bead(_) if worktree => Feature::AgentStart,
        StartTarget::Bead(_) => Feature::AgentStartInRoot,
    }
}

/// The arguments `args` with the agent, the model and the effort of the
/// profile `name`, before the claim. It prints the three values, and a
/// warning when `bdm` cannot check them. With `--json`, stdout gets only the
/// session, so the values go to stderr.
async fn with_profile(
    ctx: &AppContext,
    runtime: &Runtime,
    name: &str,
    args: &StartArgs,
) -> anyhow::Result<StartArgs> {
    let profile = ctx.config.routing.resolve(name)?;
    let listed = runtime.list_models(&profile.agent).await;
    let agent = runtime.agents().get(&profile.agent).map(AgentTraits::from);
    let models = listed.as_deref().map_err(NotChecked::from);
    let start = profile.start(name, agent, models)?;
    let line = format!("Profile {name}: {profile}");
    if args.json {
        eprintln!("{line}");
    } else {
        println!("{line}");
    }
    if let Some(reason) = start.not_checked {
        let detail = match &listed {
            Err(err) if reason == NotChecked::ListFailed => {
                format!(" ({})", one_line(&err.to_string(), 300))
            }
            _ => String::new(),
        };
        eprintln!("warning: bdm could not check the profile {name}: {reason}{detail}");
    }
    Ok(StartArgs {
        agent: Some(start.agent),
        model: Some(start.model),
        effort: Some(start.effort),
        ..args.clone()
    })
}

/// Reserves an agent slot for the start, before the claim (ARCHITECTURE
/// 8.33). A machine without room gives a warning, and the start continues.
pub(super) async fn with_slot(runtime: &Runtime, mut options: StartOptions) -> StartOptions {
    let slot = runtime.take_slot().await;
    if let Some(warning) = slot.warning() {
        report!("warning: {warning}");
    }
    options.slot = Some(slot);
    options
}

/// Shows what `bdm start` does with these options. It starts nothing.
fn show_plan(
    ctx: &AppContext,
    runtime: &Runtime,
    preview: &Preview,
    args: &StartArgs,
) -> anyhow::Result<()> {
    let Preview::Agent(plan) = preview else {
        bail!("the preview is not of an agent");
    };
    let bead = plan.bead.as_str();
    // The start refuses it too.
    let mut sessions = runtime.bead_sessions(bead).into_iter();
    if !args.another
        && let Some(view) = sessions.find(SessionView::is_live)
    {
        bail!(CoreError::SessionLive {
            bead_id: bead.to_owned(),
            name: view.session.name,
        });
    }
    let agent = args.agent.as_deref().unwrap_or(&ctx.config.agent.default);
    let settings = ctx.config.agent_config(agent);
    let model = match &args.model {
        Some(ModelChoice::Model(model)) => Some(model.clone()),
        Some(ModelChoice::NoFlag) => None,
        None => settings.model,
    };
    let effort = match &args.effort {
        Some(EffortChoice::Level(level) | EffortChoice::ModelLevel(level)) => Some(level.clone()),
        Some(EffortChoice::NoFlag) => None,
        None => settings.effort,
    };
    if args.json {
        let value = json!({
            "bead_id": bead, "title": plan.title, "agent": agent, "model": model,
            "effort": effort, "finish": plan.finish,
        });
        println!("{}", escape_json(&value.to_string()));
        return Ok(());
    }
    let of_agent = |value: Option<String>| value.unwrap_or_else(|| "its own setting".to_owned());
    println!("Bead: {bead} {}", clean_line(&plan.title));
    println!(
        "Agent: {agent}, model {}, effort {}",
        clean_line(&of_agent(model)),
        clean_line(&of_agent(effort))
    );
    println!("{}", finish_text(&plan.finish));
    println!("Nothing started.");
    Ok(())
}

/// True when the operator is asked for the stage in `options` on the terminal,
/// before the claim (ARCHITECTURE 8.25). A start of an agent session, a start
/// without a terminal, and a start with `may_ask` false (`--json`) ask nothing,
/// so the session gets the stage `none`.
pub(super) fn asks_for_stage(options: &StartOptions, may_ask: bool) -> bool {
    let terminal = may_ask && on_terminal();
    let found = options.promotion.as_ref();
    found.is_some_and(|found| can_ask(found, options.caller.as_deref(), terminal))
}

/// True when the operator can read a plan on stderr and answer on stdin.
pub(super) fn on_terminal() -> bool {
    std::io::stdin().is_terminal() && std::io::stderr().is_terminal()
}

fn can_ask(promotion: &SessionPromotion, caller: Option<&str>, terminal: bool) -> bool {
    !promotion.is_none() && caller.is_none() && terminal
}

/// Shows where the work of `bead` stops, and asks the operator for this plan.
/// The plan has the expected paths: they are a limit of the promotion, and an
/// agent can write them.
pub(super) async fn ask_finish(bead: &BeadId, finish: &Finish) -> anyhow::Result<bool> {
    ask(&finish_question(bead, finish), std::io::stderr()).await
}

fn finish_question(bead: &BeadId, finish: &Finish) -> String {
    format!(
        "{}\nPermit this plan for {bead}? No keeps the work on its own branch.",
        finish_text(finish)
    )
}

fn finish_text(finish: &Finish) -> String {
    let lines = finish.lines();
    let lines = lines.iter().map(|line| one_line(line, 600));
    lines.collect::<Vec<_>>().join("\n")
}

/// `bdm start --project`: an agent in the project root, without a bead.
/// With `args.prompt_file`, the agent gets the text of the file as its first
/// prompt. `caller` is the result of [`find_caller`].
async fn start_project(
    runtime: &Runtime,
    args: &StartArgs,
    caller: Option<String>,
    usage: &Recorder,
) -> anyhow::Result<ExitCode> {
    let project_prompt = match &args.prompt_file {
        Some(file) => Some(read_prompt(file, FIRST_PROMPT).await?),
        None => None,
    };
    let size = args.size.unwrap_or_else(PaneSize::of_terminal);
    let options = StartOptions {
        size: (size.cols, size.rows),
        worktree: None,
        allow_more: args.another,
        agent: args.agent.clone(),
        no_wrapper: false,
        branch: None,
        no_prompt: false,
        project_prompt,
        model: args.model.clone(),
        effort: args.effort.clone(),
        caller,
        promotion: None,
        stage_confirmed: false,
        paths: None,
        no_earlier_work: false,
        unlock: args.unlock,
        slot: None,
        voyage: None,
        run: None,
    };
    // Only a helper session uses a slot.
    let options = match runtime.check_caller(options.caller.as_deref())? {
        Some(_) => with_slot(runtime, options).await,
        None => options,
    };
    let view = runtime.start_project_session_with(options).await?;
    if let Some(code) = check_started(runtime, &view.session.name).await? {
        return Ok(code);
    }
    record_start(usage, args, false);
    if args.unlock {
        usage.record(Feature::SessionUnlock);
    }
    if args.json {
        return print_json(runtime, view);
    }
    println!(
        "Started project session {} with {} in {} ({size}).",
        view.session.name,
        view.session.agent,
        view.session.workdir.display()
    );
    println!("{}", lock_line(&view));
    println!("Attach with: bdm attach {}", view.session.name);
    Ok(ExitCode::SUCCESS)
}

/// The state of the lock of a project session (ARCHITECTURE 8.29).
fn lock_line(view: &SessionView) -> String {
    format!(
        "Project files: {}",
        LockState::label(view.session.root_lock)
    )
}

/// The agent session that runs this `bdm` process (ARCHITECTURE 8.20): the
/// session of the agent pane, else the value of `BDM_SESSION`, which an agent
/// can remove or change. `None`: the operator. A search that fails is an error,
/// so a command that calls this function never takes such a caller as the
/// operator. The runtime decides what the caller can do
/// ([`Runtime::check_caller`]).
pub(crate) async fn find_caller(runtime: &Runtime) -> anyhow::Result<Option<String>> {
    let pane = runtime.session_of_this_process().await;
    Ok(pane.context(NO_CALLER)?.or_else(caller))
}

/// The value of `BDM_SESSION`. `None` without the variable, or with an empty
/// value or a value that is not UTF-8. A caller check uses [`find_caller`].
pub(crate) fn caller() -> Option<String> {
    super::variable(SESSION_ENV)
}

/// Prints the new session as one JSON object with the fields of one row of
/// `bdm ls --json`. The status is the status of the last monitor tick. The
/// git state of a worktree is `null`, because no worktree check ran.
pub(super) fn print_json(runtime: &Runtime, view: SessionView) -> anyhow::Result<ExitCode> {
    let view = runtime.find_session(&view.session.name).unwrap_or(view);
    println!("{}", ls::render_json_row(&view, Utc::now())?);
    Ok(ExitCode::SUCCESS)
}

/// The error of a command that cannot find its caller.
pub(crate) const NO_CALLER: &str = "cannot find the caller of this command";

/// The value of `--prompt-file` and of `--file` that reads stdin.
const STDIN_FILE: &str = "-";

/// A kind of prompt that the caller gives in a file: its size limit and its
/// check.
#[derive(Debug, Clone, Copy)]
pub(super) struct PromptRule {
    /// The maximum length in bytes.
    pub limit: usize,
    /// The check of the text, for example [`check_prompt`].
    pub check: fn(&str) -> Result<(), CoreError>,
}

/// The first prompt of a project session (`bdm start --prompt-file`).
const FIRST_PROMPT: PromptRule = PromptRule {
    limit: PROMPT_LIMIT,
    check: check_prompt,
};

/// Reads a prompt from `file`, or from stdin for `-`. It reads at most one
/// byte more than the limit of `rule`. A file that `bdm` cannot read gives
/// an error, and so does a text that [`prompt_text`] refuses.
pub(super) async fn read_prompt(file: &Path, rule: PromptRule) -> anyhow::Result<String> {
    let stdin = file == Path::new(STDIN_FILE);
    let source = if stdin {
        "the prompt from stdin".to_owned()
    } else {
        format!("the prompt file {}", file.display())
    };
    let path = file.to_path_buf();
    let bytes = tokio::task::spawn_blocking(move || -> std::io::Result<Vec<u8>> {
        let limit = rule.limit as u64 + 1;
        let mut bytes = Vec::new();
        if stdin {
            std::io::stdin()
                .lock()
                .take(limit)
                .read_to_end(&mut bytes)?;
        } else {
            std::fs::File::open(&path)?
                .take(limit)
                .read_to_end(&mut bytes)?;
        }
        Ok(bytes)
    })
    .await
    .context("the read of the prompt stopped")?
    .with_context(|| format!("cannot read {source}"))?;
    prompt_text(bytes, rule).with_context(|| format!("cannot use {source}"))
}

/// The text of the prompt bytes `bytes`. More bytes than the limit of
/// `rule`, bytes that are not UTF-8, and a text that the check of `rule`
/// refuses give [`CoreError::InvalidPrompt`].
fn prompt_text(bytes: Vec<u8>, rule: PromptRule) -> Result<String, CoreError> {
    if bytes.len() > rule.limit {
        let problem = PromptProblem::TooLarge { limit: rule.limit };
        return Err(CoreError::InvalidPrompt(problem));
    }
    let text =
        String::from_utf8(bytes).map_err(|_| CoreError::InvalidPrompt(PromptProblem::NotUtf8))?;
    (rule.check)(&text)?;
    Ok(text)
}

/// Where a session works, for a message: `on bead <id>`, `in the project
/// root` for a project session, `on the pull request #<n>` for a review
/// session, or `on the branch <branch>` for a branch review session.
pub(super) fn place(view: &SessionView) -> String {
    let session = &view.session;
    match (&session.review, &session.branch_review) {
        (Some(review), _) => format!("on the pull request #{}", review.number),
        (None, Some(review)) => format!("on the branch {}", review.branch),
        (None, None) if session.is_project() => "in the project root".to_owned(),
        (None, None) if session.is_validation() => "with the checks of a deliver run".to_owned(),
        (None, None) => format!("on bead {}", session.bead_id),
    }
}

/// The first ready bead, in the order of `bd ready`, that is not an epic,
/// is not a decision record, has no assignee and has no live session.
/// `bd ready` also gives epics, open decision records and beads with an
/// assignee, but the agent cannot claim a bead that has a different
/// assignee, and only the operator answers a decision record.
fn next_ready(ready: &[Bead], has_live: impl Fn(&str) -> bool) -> Option<&Bead> {
    ready.iter().find(|bead| {
        bead.issue_type != "epic"
            && !beadmux_core::decisions::is_record(bead)
            && bead.assignee.as_deref().is_none_or(str::is_empty)
            && !has_live(bead.id.as_str())
    })
}

fn has_live_session(runtime: &Runtime, bead_id: &str) -> bool {
    runtime
        .bead_sessions(bead_id)
        .iter()
        .any(SessionView::is_live)
}

/// `bdm attach <bead|session>`: runs `tmux attach` with the terminal of the
/// user and returns its exit status.
pub async fn attach(ctx: &AppContext, target: &str) -> anyhow::Result<ExitCode> {
    let runtime = ctx.require_runtime()?;
    let view = resolve(runtime, target, Want::Live)?;
    if !view.is_live() {
        bail!(
            "the agent session {} exited. Run `bdm resume {}` to start it again",
            view.session.name,
            view.session.name
        );
    }
    let mut command = tokio::process::Command::from(runtime.attach_command(&view.session.name));
    let mut child = command.spawn().context("cannot run tmux attach")?;
    let ended = tokio::time::timeout(ATTACHED_AFTER, child.wait()).await;
    let attached = ended.is_err();
    if attached {
        // The end of the terminal window also ends this process, so the use
        // cannot wait for the detach.
        ctx.usage.record(Feature::SessionAttach);
        usage::save(&ctx.usage);
    }
    let status = match ended {
        Ok(status) => status,
        Err(_) => child.wait().await,
    };
    let status = status.context("cannot run tmux attach")?;
    if !attached && status.success() {
        ctx.usage.record(Feature::SessionAttach);
    }
    Ok(exit_code(status.code()))
}

/// Refuses a command that the operator gave for another start of the session
/// `view`. `None`: the command names no start.
pub fn check_attempt(view: &SessionView, seen: Option<&str>) -> anyhow::Result<()> {
    let name = &view.session.name;
    match seen {
        Some(seen) if seen != session_mark(&view.session) => bail!(
            "the agent session {name} started again after you looked at it. Nothing changed. \
             Look at it again with `bdm run status {name}`"
        ),
        _ => Ok(()),
    }
}

/// `bdm stop <bead|session>`.
pub async fn stop(
    ctx: &AppContext,
    target: &str,
    attempt: Option<&str>,
) -> anyhow::Result<ExitCode> {
    let runtime = ctx.require_runtime()?;
    runtime.check_caller(find_caller(runtime).await?.as_deref())?;
    let view = resolve(runtime, target, Want::Live)?;
    check_attempt(&view, attempt)?;
    let was_live = view.is_live();
    runtime.stop_agent(&view.session.name).await?;
    if was_live {
        ctx.usage.record(Feature::SessionStop);
        println!(
            "Stopped agent session {} {}.",
            view.session.name,
            place(&view)
        );
    } else {
        println!("The agent session {} exited before.", view.session.name);
    }
    Ok(ExitCode::SUCCESS)
}

/// `bdm resume <bead|session>`.
pub async fn resume(
    ctx: &AppContext,
    target: &str,
    attempt: Option<&str>,
    unlock: bool,
    size: Option<PaneSize>,
) -> anyhow::Result<ExitCode> {
    let runtime = ctx.require_runtime()?;
    let view = resolve(runtime, target, Want::Exited)?;
    check_attempt(&view, attempt)?;
    let was_live = view.is_live();
    let size = size.unwrap_or_else(PaneSize::of_terminal);
    let (name, size_of_pane) = (&view.session.name, (size.cols, size.rows));
    let caller = find_caller(runtime).await?;
    // A project session without an owner uses no slot.
    let slot = if view.session.is_project() && !view.session.is_helper() {
        None
    } else {
        with_slot(runtime, StartOptions::default()).await.slot
    };
    let view = if unlock {
        runtime
            .unlock_session(name, size_of_pane, caller.as_deref())
            .await?
    } else {
        runtime
            .resume_agent(name, size_of_pane, caller.as_deref())
            .await?
    };
    drop(slot);
    if let Some(code) = check_started(runtime, &view.session.name).await? {
        return Ok(code);
    }
    for feature in resume_features(unlock, was_live) {
        ctx.usage.record(*feature);
    }
    println!(
        "Resumed agent session {} {} ({size}).",
        view.session.name,
        place(&view)
    );
    if view.session.is_project() {
        println!("{}", lock_line(&view));
    }
    Ok(ExitCode::SUCCESS)
}

/// The features of a resume, as in the TUI. A live session stops and starts
/// again only for the unlock.
fn resume_features(unlock: bool, was_live: bool) -> &'static [Feature] {
    match (unlock, was_live) {
        (false, _) => &[Feature::SessionResume],
        (true, false) => &[Feature::SessionResume, Feature::SessionUnlock],
        (true, true) => &[Feature::SessionUnlock],
    }
}

/// `bdm remove <bead|session>`: removes the worktree and the record of an
/// exited session after a confirmation, and with `delete_branch` also its
/// branch.
pub async fn remove(
    ctx: &AppContext,
    target: &str,
    attempt: Option<&str>,
    delete_branch: bool,
    yes: bool,
) -> anyhow::Result<ExitCode> {
    let runtime = ctx.require_runtime()?;
    runtime.check_caller(find_caller(runtime).await?.as_deref())?;
    let view = resolve(runtime, target, Want::Exited)?;
    check_attempt(&view, attempt)?;
    let name = view.session.name.clone();
    if view.is_live() {
        bail!("the agent session {name} runs. Stop it with `bdm stop {name}` first");
    }
    let Some(tree) = view.session.worktree.clone() else {
        return forget(ctx, runtime, &view, delete_branch, yes).await;
    };
    println!("Agent session: {name} {}", place(&view));
    println!("Worktree: {}", tree.path.display());
    if tree.branch.is_empty() {
        println!("Branch: none (the worktree of a review is detached)");
    } else if delete_branch {
        println!("Branch: {} (git branch -d deletes it)", tree.branch);
    } else {
        println!("Branch: {} (stays)", tree.branch);
    }
    if !yes && !confirm(&format!("Remove the worktree and the record of {name}?")).await? {
        println!("Nothing changed.");
        return Ok(ExitCode::SUCCESS);
    }
    let removed = runtime
        .remove_worktree(&name, delete_branch)
        .await
        .with_context(|| format!("cannot remove the worktree of {name}"))?;
    ctx.usage.record(Feature::SessionRemove);
    println!("Removed the worktree and the record of {name}.");
    match removed.terminals {
        0 => {}
        1 => println!("Stopped the terminal in the worktree."),
        n => println!("Stopped the {n} terminals in the worktree."),
    }
    let branch = &removed.worktree.branch;
    match removed.branch {
        // A detached worktree has no branch to keep.
        BranchOutcome::Kept if branch.is_empty() => {}
        BranchOutcome::Kept => {
            println!("The branch {branch} stays. Delete it with `git branch -d {branch}`.");
        }
        BranchOutcome::Deleted => println!("Deleted the branch {branch}."),
        BranchOutcome::NotDeleted(error) => {
            report!("bdm: the branch {branch} stays: {error}");
            return Ok(ExitCode::FAILURE);
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// `bdm remove` for an exited session without a worktree: removes only its
/// record, after a confirmation. Such a session has no branch to delete.
async fn forget(
    ctx: &AppContext,
    runtime: &Runtime,
    view: &SessionView,
    delete_branch: bool,
    yes: bool,
) -> anyhow::Result<ExitCode> {
    let name = &view.session.name;
    println!("Agent session: {name} {}", place(view));
    println!(
        "Worktree: none (the agent ran in {})",
        view.session.workdir.display()
    );
    if delete_branch {
        println!("Branch: none (--delete-branch has no effect)");
    }
    if !yes && !confirm(&format!("Remove the record of {name}?")).await? {
        println!("Nothing changed.");
        return Ok(ExitCode::SUCCESS);
    }
    runtime
        .forget_session(name)
        .await
        .with_context(|| format!("cannot remove the record of {name}"))?;
    ctx.usage.record(Feature::SessionRemove);
    println!("Removed the record of {name}.");
    Ok(ExitCode::SUCCESS)
}

/// Asks a yes or no question on the terminal. Without a terminal, gives an
/// error that asks for `--yes`.
async fn confirm(question: &str) -> anyhow::Result<bool> {
    if !std::io::stdin().is_terminal() {
        bail!(
            "stdin is not a terminal, so bdm cannot ask. Give --yes to remove without a question"
        );
    }
    ask(question, std::io::stdout()).await
}

/// Writes a yes or no question to `out` and reads the answer from stdin.
pub(super) async fn ask(
    question: &str,
    mut out: impl std::io::Write + Send + 'static,
) -> anyhow::Result<bool> {
    let question = format!("{} [y/N] ", super::safe_text(question));
    let answer = tokio::task::spawn_blocking(move || -> std::io::Result<String> {
        out.write_all(question.as_bytes())?;
        out.flush()?;
        let mut line = String::new();
        std::io::stdin().lock().read_line(&mut line)?;
        Ok(line)
    })
    .await
    .context("the question stopped")?
    .context("cannot read the answer")?;
    Ok(is_yes(&answer))
}

pub(super) fn is_yes(answer: &str) -> bool {
    matches!(answer.trim().to_lowercase().as_str(), "y" | "yes")
}

/// The kind of session that a command needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Want {
    /// `attach`, `stop`, `wait`, `result` and `send`.
    Live,
    /// `resume` and `remove`.
    Exited,
}

/// Finds a session by session name or bead id.
pub(super) fn resolve(runtime: &Runtime, target: &str, want: Want) -> anyhow::Result<SessionView> {
    let found = runtime
        .find_session(target)
        .filter(|view| view.session.name == target);
    if let Some(view) = found {
        return Ok(view);
    }
    let sessions = runtime.bead_sessions(target);
    if sessions.is_empty() {
        return runtime
            .find_session(&session_name_for_bead(target))
            .with_context(|| {
                format!("no agent session for {target}. Run `bdm ls` to see the sessions")
            });
    }
    Ok(pick(target, sessions, want)?)
}

/// Picks the session of a bead that a command needs. More than one match
/// is an error that names the sessions. Without a match, the newest session
/// comes back, so the command can tell why it cannot run.
fn pick(
    bead_id: &str,
    mut sessions: Vec<SessionView>,
    want: Want,
) -> Result<SessionView, CoreError> {
    let wanted: Vec<&SessionView> = sessions
        .iter()
        .filter(|view| view.is_live() == (want == Want::Live))
        .collect();
    match wanted.as_slice() {
        [one] => Ok((*one).clone()),
        [] if !sessions.is_empty() => Ok(sessions.swap_remove(0)),
        [] => Err(CoreError::UnknownSession(bead_id.to_owned())),
        many => Err(CoreError::AmbiguousSession {
            bead_id: bead_id.to_owned(),
            names: many.iter().map(|view| view.session.name.clone()).collect(),
        }),
    }
}

/// Waits a short time and reports an agent that exited at once, with its
/// last output. Returns the exit code of the command in that case.
pub(super) async fn check_started(
    runtime: &Runtime,
    name: &str,
) -> anyhow::Result<Option<ExitCode>> {
    tokio::time::sleep(START_CHECK_DELAY).await;
    runtime.refresh().await?;
    let Some(view) = runtime.find_session(name) else {
        return Ok(None);
    };
    if view.is_live() {
        return Ok(None);
    }
    let output = runtime
        .capture(
            name,
            CaptureRequest {
                ansi: false,
                scrollback: 200,
            },
        )
        .await
        .unwrap_or_default();
    report!("bdm: the agent in {name} exited at once: {}", view.status);
    let last = last_lines(&output, LAST_LINES);
    if !last.is_empty() {
        report!("Last output:\n{last}");
    }
    Ok(Some(ExitCode::FAILURE))
}

/// The last `count` lines that are not empty.
fn last_lines(text: &str, count: usize) -> String {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim_end)
        .filter(|line| !line.is_empty())
        .collect();
    lines[lines.len().saturating_sub(count)..].join("\n")
}

fn exit_code(code: Option<i32>) -> ExitCode {
    match code.map(u8::try_from) {
        Some(Ok(code)) => ExitCode::from(code),
        _ => ExitCode::FAILURE,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use beadmux_core::{AgentSession, AgentStatus};
    use chrono::{TimeDelta, TimeZone, Utc};

    #[test]
    fn a_start_and_a_resume_count_as_in_the_tui() {
        let bead = StartTarget::Bead("x-1".to_owned());
        for (target, worktree, expected) in [
            (&bead, true, Feature::AgentStart),
            (&bead, false, Feature::AgentStartInRoot),
            (&StartTarget::Next, true, Feature::AgentStartNext),
            (&StartTarget::Next, false, Feature::AgentStartNext),
            (&StartTarget::Project, false, Feature::AgentStartProject),
        ] {
            assert_eq!(start_feature(target, worktree), expected, "{target:?}");
        }
        let (resume, unlock) = (Feature::SessionResume, Feature::SessionUnlock);
        assert_eq!(resume_features(false, false), [resume]);
        assert_eq!(resume_features(true, false), [resume, unlock]);
        assert_eq!(resume_features(true, true), [unlock]);
    }

    #[test]
    fn only_the_operator_at_a_terminal_confirms_a_stage() {
        let promotion = SessionPromotion {
            base: "develop".to_owned(),
            to: "main".to_owned(),
            route: Vec::new(),
        };
        assert!(can_ask(&promotion, None, true));
        assert!(!can_ask(&promotion, None, false));
        assert!(!can_ask(&promotion, Some("bdm-root-x"), true));
        assert!(!can_ask(&promotion.without_stage(), None, true));
    }

    #[test]
    fn a_branch_changes_a_space_and_needs_a_prefix() {
        assert_eq!(parse_branch("bug/abc-123").unwrap(), "bug/abc-123");
        assert_eq!(
            parse_branch(" bug/fix the login ").unwrap(),
            "bug/fix-the-login"
        );
        for bad in ["", " ", "main", "fix the login", "a/b/c", "bug/a~1"] {
            assert!(
                matches!(parse_branch(bad), Err(CoreError::InvalidBranch { name, .. }) if name == bad),
                "{bad:?}"
            );
        }
    }

    fn view(name: &str, status: AgentStatus, minute: u32) -> SessionView {
        let created_at = Utc.with_ymd_and_hms(2026, 12, 4, 10, minute, 0).unwrap();
        SessionView {
            session: AgentSession {
                name: name.to_owned(),
                bead_id: "x.1".to_owned(),
                agent: "claude".to_owned(),
                workdir: "/repo".into(),
                agent_session_id: None,
                created_at,
                resumed_at: None,
                start_prompt: false,
                ended_at: None,
                exit_code: None,
                review: None,
                branch_review: None,
                validation: None,
                reading: None,
                worktree: None,
                wrapper: Some(Vec::new()),
                sandbox: None,
                model: None,
                effort: None,
                custom_name: None,
                owner: None,
                promotion: None,
                paths: None,
                start_commit: None,
                root_start: None,
                root_lock: None,
                run: None,
            },
            status,
            attached: false,
            last_activity: created_at,
            worktree_state: None,
            root_changes: None,
            pane_title: None,
        }
    }

    fn names(result: Result<SessionView, CoreError>) -> Result<String, Vec<String>> {
        match result {
            Ok(view) => Ok(view.session.name),
            Err(CoreError::AmbiguousSession { names, .. }) => Err(names),
            Err(other) => panic!("{other:?}"),
        }
    }

    const EXITED: AgentStatus = AgentStatus::Exited { code: Some(0) };

    #[test]
    fn a_bead_with_many_live_sessions_needs_a_session_name() {
        let sessions = vec![
            view("bdm-x_1", AgentStatus::Running, 1),
            view("bdm-x_1-2", AgentStatus::Idle, 2),
            view("bdm-x_1-3", EXITED, 3),
        ];
        assert_eq!(
            names(pick("x.1", sessions.clone(), Want::Live)),
            Err(vec!["bdm-x_1".to_owned(), "bdm-x_1-2".to_owned()])
        );
        assert_eq!(
            names(pick("x.1", sessions, Want::Exited)),
            Ok("bdm-x_1-3".to_owned())
        );
        let err = CoreError::AmbiguousSession {
            bead_id: "x.1".to_owned(),
            names: vec!["bdm-x_1".to_owned(), "bdm-x_1-2".to_owned()],
        };
        assert!(err.to_string().contains("(bdm-x_1, bdm-x_1-2)"), "{err}");
    }

    #[test]
    fn a_command_for_an_earlier_start_of_a_session_is_refused() {
        let first = view("bdm-x_1", AgentStatus::Running, 1);
        let seen = session_mark(&first.session);
        assert!(check_attempt(&first, Some(&seen)).is_ok());
        let mut resumed = first.clone();
        resumed.session.resumed_at = Some(first.session.created_at + TimeDelta::minutes(5));
        // A removed session gives its name to a new one.
        let reused = view("bdm-x_1", AgentStatus::Running, 9);
        for newer in [resumed, reused] {
            let error = check_attempt(&newer, Some(&seen)).unwrap_err().to_string();
            assert!(error.contains("Nothing changed"), "{error}");
            assert!(check_attempt(&newer, None).is_ok(), "the old form");
        }
    }

    #[test]
    fn without_a_match_the_first_session_comes_back() {
        let live = vec![view("bdm-x_1", AgentStatus::Running, 1)];
        assert_eq!(
            names(pick("x.1", live.clone(), Want::Live)),
            Ok("bdm-x_1".to_owned())
        );
        assert_eq!(
            names(pick("x.1", live, Want::Exited)),
            Ok("bdm-x_1".to_owned())
        );
        let exited = vec![view("bdm-x_1-2", EXITED, 2), view("bdm-x_1", EXITED, 1)];
        assert_eq!(
            names(pick("x.1", exited.clone(), Want::Live)),
            Ok("bdm-x_1-2".to_owned())
        );
        assert_eq!(
            names(pick("x.1", exited, Want::Exited)),
            Err(vec!["bdm-x_1-2".to_owned(), "bdm-x_1".to_owned()])
        );
        assert!(matches!(
            pick("x.1", Vec::new(), Want::Live),
            Err(CoreError::UnknownSession(_))
        ));
    }

    #[test]
    fn next_ready_skips_live_sessions_epics_and_assigned_beads() {
        let bead = |id: &str, kind: &str, assignee: Option<&str>| -> Bead {
            serde_json::from_value(serde_json::json!({
                "id": id, "title": format!("title {id}"), "status": "open",
                "priority": 2, "issue_type": kind, "assignee": assignee,
                "created_at": "2026-12-04T10:00:00Z", "updated_at": "2026-12-04T10:00:00Z"
            }))
            .unwrap()
        };
        let mut question = bead("a.0", "decision", None);
        question.labels = vec!["bdm-decision".to_owned(), "human".to_owned()];
        let ready = vec![
            question,
            bead("a.1", "task", None),
            bead("a", "epic", None),
            bead("a.2", "bug", Some("alice")),
            bead("a.3", "task", Some("")),
            bead("a.4", "feature", None),
        ];
        let next = |live: &[&str]| {
            next_ready(&ready, |id| live.contains(&id)).map(|bead| bead.id.as_str().to_owned())
        };
        assert_eq!(next(&[]).as_deref(), Some("a.1"));
        assert_eq!(next(&["a.1"]).as_deref(), Some("a.3"));
        assert_eq!(next(&["a.1", "a.3"]).as_deref(), Some("a.4"));
        assert_eq!(next(&["a.1", "a.3", "a.4"]), None);
        assert!(next_ready(&[], |_| false).is_none());
    }

    #[test]
    fn sizes_parse_and_print() {
        assert_eq!(
            "200x50".parse::<PaneSize>(),
            Ok(PaneSize {
                cols: 200,
                rows: 50
            })
        );
        assert_eq!(
            "80X24".parse::<PaneSize>().map(|s| s.to_string()),
            Ok("80x24".to_owned())
        );
        for bad in ["", "200", "x50", "0x10", "10x0", "-1x5", "70000x10", "axb"] {
            assert!(bad.parse::<PaneSize>().is_err(), "{bad}");
        }
    }

    #[test]
    fn only_y_and_yes_confirm() {
        for answer in ["y\n", "Y", " yes \n", "YES"] {
            assert!(is_yes(answer), "{answer:?}");
        }
        for answer in ["", "\n", "n", "no", "yep", "y es"] {
            assert!(!is_yes(answer), "{answer:?}");
        }
    }

    #[test]
    fn last_lines_skips_empty_lines() {
        let text = "a\n\nb\nc  \n\n\n";
        assert_eq!(last_lines(text, 2), "b\nc");
        assert_eq!(last_lines(text, 10), "a\nb\nc");
        assert_eq!(last_lines("", 3), "");
    }

    fn problem(bytes: Vec<u8>) -> PromptProblem {
        match prompt_text(bytes, FIRST_PROMPT) {
            Err(CoreError::InvalidPrompt(problem)) => problem,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_prompt_text_is_utf8_not_empty_and_not_too_large() {
        let text = prompt_text(b"Do it.\n".to_vec(), FIRST_PROMPT).unwrap();
        assert_eq!(text, "Do it.\n");
        let largest = prompt_text(vec![b'x'; PROMPT_LIMIT], FIRST_PROMPT).unwrap();
        assert_eq!(largest.len(), PROMPT_LIMIT);
        assert_eq!(problem(Vec::new()), PromptProblem::Empty);
        assert_eq!(problem(b" \n\t".to_vec()), PromptProblem::Empty);
        assert_eq!(problem(vec![b'a', 0xff, 0xfe]), PromptProblem::NotUtf8);
        assert_eq!(problem(b"a\0b".to_vec()), PromptProblem::Nul);
        let too_large = PromptProblem::TooLarge {
            limit: PROMPT_LIMIT,
        };
        assert_eq!(problem(vec![b'x'; PROMPT_LIMIT + 1]), too_large);
        // The read stops after one byte more than the limit, also in the
        // middle of a character.
        let mut cut = "ü".repeat(PROMPT_LIMIT / 2).into_bytes();
        cut.push(0xc3);
        assert_eq!(problem(cut), too_large);
    }

    #[tokio::test]
    async fn read_prompt_names_the_file_in_its_errors() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("task.md");
        std::fs::write(&file, "Review {id}.\n").unwrap();
        let read = |path: PathBuf| async move { read_prompt(&path, FIRST_PROMPT).await };
        assert_eq!(read(file.clone()).await.unwrap(), "Review {id}.\n");

        let missing = dir.path().join("missing.md");
        let err = format!("{:#}", read(missing.clone()).await.unwrap_err());
        let expected = format!("cannot read the prompt file {}: ", missing.display());
        assert!(err.starts_with(&expected), "{err}");
        let err = format!("{:#}", read(dir.path().to_owned()).await.unwrap_err());
        let expected = format!("cannot read the prompt file {}: ", dir.path().display());
        assert!(err.starts_with(&expected), "{err}");

        std::fs::write(&file, "").unwrap();
        let err = format!("{:#}", read(file.clone()).await.unwrap_err());
        let expected = format!(
            "cannot use the prompt file {}: the prompt is empty",
            file.display()
        );
        assert_eq!(err, expected);
        std::fs::write(&file, "x".repeat(3 * PROMPT_LIMIT)).unwrap();
        let err = format!("{:#}", read(file).await.unwrap_err());
        assert!(err.contains("the prompt has more than 8192 bytes"), "{err}");
    }

    #[test]
    fn exit_codes_map_to_process_codes() {
        assert_eq!(exit_code(Some(0)), ExitCode::from(0));
        assert_eq!(exit_code(Some(3)), ExitCode::from(3));
        assert_eq!(exit_code(None), ExitCode::FAILURE);
        assert_eq!(exit_code(Some(-1)), ExitCode::FAILURE);
    }
}

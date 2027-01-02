//! `bdm run`: all work of the workspace in one list (ARCHITECTURE 8.47), and
//! the actions on one run. The reads start nothing and write no record, and they
//! are not in the log. An action runs the command of its
//! [`Action`] in this process, so that command does all its checks.

use std::fmt::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context as _, bail, ensure};
use beadmux_beads::BeadsClient as _;
use beadmux_core::decisions::{clean_line, escape_json};
use beadmux_core::runs::{
    Action, ActionKind, Agent, Attention, BeadWork, Confirm, Run, Runs, Scope, Source, StepState,
    Summary, Unavailable, Unit, Work,
};
use beadmux_core::runtime::{DEFAULT_MONITOR_INTERVAL, Runtime, RuntimeOptions};
use beadmux_core::{AgentRegistry, Config, Paths};
use chrono::{DateTime, SecondsFormat, Utc};
use clap::{Args, Subcommand};
use serde::Serialize;

use super::delegate::{DelegateCommand, confirm};
use super::ls::aligned;
use super::{Command, parse, run_as};
use crate::context::{LoadOptions, discover, project_root_of};

/// The longest reason in the table, in characters.
const CELL: usize = 60;

#[derive(Debug, Subcommand)]
pub enum RunCommand {
    /// List each run one time: agents, queued beads, workflows and delegated
    /// runs. The finished runs are the newest 20.
    List {
        /// All finished runs.
        #[arg(long)]
        all: bool,
        #[arg(long)]
        json: bool,
    },
    /// Show the steps, the agents, the reason and the possible actions of one
    /// run.
    Status {
        /// The id of a run. Also the name of a session, or a bead that has
        /// only one run.
        run: String,
        #[arg(long)]
        json: bool,
    },
    /// Show each thing that waits for you one time: dialogs, questions,
    /// approvals and stops, with the run, the agent and the commands.
    Attention {
        #[arg(long)]
        json: bool,
    },
    /// Show the number of runs in each group, and the runs that are not
    /// finished.
    Summary {
        #[arg(long)]
        json: bool,
    },
    /// Answer the open question of a run. Without --option and --text, show the
    /// question and its options. Only the operator answers.
    Answer {
        #[command(flatten)]
        target: Target,
        /// The id of the question, when the run has more than one.
        #[arg(long, value_name = "ID")]
        question: Option<String>,
        /// The id of the option that you choose.
        #[arg(long, value_name = "ID")]
        option: Option<String>,
        /// A note with the option, or a free text answer.
        #[arg(long, value_name = "TEXT")]
        text: Option<String>,
    },
    /// Show the plan of a run that waits for you, and permit it. On a terminal,
    /// bdm asks before it approves a workflow, a publishing or a proposal.
    /// Without one, it approves an entry of the queue without a question, a
    /// proposal needs --yes, and a publishing is not possible.
    Approve {
        #[command(flatten)]
        target: Target,
        #[command(flatten)]
        sure: Sure,
    },
    /// Start nothing new in this run. The work that runs continues.
    Pause {
        #[command(flatten)]
        target: Target,
    },
    /// Continue a run that is paused, answered or interrupted, or the
    /// conversation of an agent that exited.
    Resume {
        #[command(flatten)]
        target: Target,
        #[command(flatten)]
        seen: Seen,
        #[command(flatten)]
        sure: Sure,
    },
    /// Run the step that failed last one more time.
    Retry {
        #[command(flatten)]
        target: Target,
        #[command(flatten)]
        seen: Seen,
        #[command(flatten)]
        sure: Sure,
    },
    /// Show what is left of a run after a stop, and how to repair it.
    Recover {
        #[command(flatten)]
        target: Target,
    },
    /// Continue manually: the run starts nothing more, and all its work stays.
    TakeOver {
        #[command(flatten)]
        target: Target,
        #[command(flatten)]
        sure: Sure,
    },
    /// Remove a queued run, or the worktree and the record of an agent that
    /// exited. The branch stays.
    Remove {
        #[command(flatten)]
        target: Target,
        #[command(flatten)]
        seen: Seen,
        #[command(flatten)]
        sure: Sure,
    },
}

/// The run of an action.
#[derive(Debug, Args)]
pub struct Target {
    /// The id of a run. Also the name of a session, or a bead that has only one
    /// run.
    run: String,
}

/// What the operator saw.
#[derive(Debug, Args)]
pub struct Seen {
    /// The mark of the attempt that you saw (`bdm run status`). Another attempt
    /// gives an error, and nothing changes.
    #[arg(long, value_name = "MARK")]
    attempt: Option<String>,
}

#[derive(Debug, Args)]
pub struct Sure {
    /// Do it without a question. Without a terminal, bdm asks for this option.
    #[arg(short, long)]
    yes: bool,
}

/// What the operator asks from one run.
struct Order {
    run: String,
    kind: ActionKind,
    attempt: Option<String>,
    yes: bool,
}

impl RunCommand {
    /// True for a command that changes nothing.
    pub(super) fn only_reads(&self) -> bool {
        match self {
            Self::List { .. }
            | Self::Status { .. }
            | Self::Attention { .. }
            | Self::Summary { .. } => true,
            Self::Answer { option, text, .. } => option.is_none() && text.is_none(),
            _ => false,
        }
    }
}

/// Runs the command. It does not use [`crate::context::AppContext`], because
/// that opens the agent runtime, which writes the session records.
pub async fn run(options: &LoadOptions, command: RunCommand) -> anyhow::Result<ExitCode> {
    let order = |kind, target: Target, seen: Option<Seen>, yes| Order {
        run: target.run,
        kind,
        attempt: seen.and_then(|seen| seen.attempt),
        yes,
    };
    let order = match command {
        RunCommand::Answer {
            target,
            question,
            option,
            text,
        } => return answer(options, &target.run, question, option, text).await,
        RunCommand::Approve { target, sure } => order(ActionKind::Approve, target, None, sure.yes),
        RunCommand::Pause { target } => order(ActionKind::Pause, target, None, false),
        RunCommand::Resume { target, seen, sure } => {
            order(ActionKind::Resume, target, Some(seen), sure.yes)
        }
        RunCommand::Retry { target, seen, sure } => {
            order(ActionKind::Retry, target, Some(seen), sure.yes)
        }
        RunCommand::Recover { target } => order(ActionKind::Recover, target, None, false),
        RunCommand::TakeOver { target, sure } => {
            order(ActionKind::TakeOver, target, None, sure.yes)
        }
        RunCommand::Remove { target, seen, sure } => {
            order(ActionKind::Remove, target, Some(seen), sure.yes)
        }
        command => return show(options, command).await,
    };
    act(options, order).await
}

async fn show(options: &LoadOptions, command: RunCommand) -> anyhow::Result<ExitCode> {
    let runs = read(options).await?;
    let is_json = match command {
        RunCommand::List { all, json: true } => print_json(&runs.list(all))?,
        RunCommand::List { all, json: false } => {
            print!("{}", list_text(&runs, all));
            false
        }
        RunCommand::Status { run, json } => {
            let run = runs.find(&run)?;
            if json {
                print_json(&runs.single(run))?
            } else {
                print!("{}", run_text(run));
                false
            }
        }
        RunCommand::Attention { json } => {
            if json {
                print_json(&runs.attention_list())?
            } else {
                print!("{}", attention_text(&runs.attention()));
                false
            }
        }
        RunCommand::Summary { json } => {
            let summary = runs.summary(Utc::now());
            if json {
                print_json(&summary)?
            } else {
                print!("{}", summary_text(&summary));
                false
            }
        }
        _ => bail!("this command does not only read"),
    };
    if !is_json {
        for problem in &runs.problems {
            let source = problem.run.as_deref().unwrap_or(problem.source);
            report!("bdm cannot read {source}: {}", problem.text);
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// Runs the command of an action that the run has now. The question comes here
/// only when the command does not ask itself.
async fn act(options: &LoadOptions, order: Order) -> anyhow::Result<ExitCode> {
    let runs = read(options).await?;
    let run = runs.find(&order.run)?;
    let action = run.action(order.kind);
    let action = action.map_err(|other| anyhow::anyhow!(clean_line(&refusal_text(&other))))?;
    if let Some(seen) = &order.attempt {
        ensure!(
            action.attempt.as_ref() == Some(seen),
            "{} has another attempt now. Nothing changed. Look at it again with `bdm run status {}`",
            run.id,
            run.id
        );
    }
    let mut command = parse(&action.command)?;
    let asks_itself = match &mut command {
        Command::Remove { yes, .. }
        | Command::Delegate {
            command: DelegateCommand::Apply { yes, .. },
        } => {
            *yes = order.yes;
            true
        }
        _ => false,
    };
    ensure!(
        order.kind != ActionKind::Approve || asks_itself || !order.yes,
        "read the plan of this run on a terminal: its approval takes no --yes"
    );
    if action.confirm == Confirm::Question && !asks_itself && !order.yes {
        let question = format!("{} {}: {}.", action.kind.label(), run.id, action.effect);
        if !confirm(&format!("{}\nContinue?", clean_line(&question))).await? {
            println!("Nothing changed.");
            return Ok(ExitCode::SUCCESS);
        }
    }
    run_as(options, command).await
}

/// Shows an open question of a run, or sends the answer to it.
async fn answer(
    options: &LoadOptions,
    target: &str,
    question: Option<String>,
    option: Option<String>,
    text: Option<String>,
) -> anyhow::Result<ExitCode> {
    let runs = read(options).await?;
    let run = runs.find(target)?;
    // For a run without a question, the reason.
    let first = run.action(ActionKind::Answer);
    let first = first.map_err(|other| anyhow::anyhow!(clean_line(&refusal_text(&other))))?;
    let all = run.actions.iter();
    let all: Vec<&Action> = all.filter(|a| a.kind == ActionKind::Answer).collect();
    let action = match &question {
        Some(id) => *all
            .iter()
            .find(|action| question_id(action) == Some(id.as_str()))
            .with_context(|| format!("{} has no open question {id}", run.id))?,
        None => {
            let ids: Vec<&str> = all
                .iter()
                .filter_map(|action| question_id(action))
                .collect();
            ensure!(
                all.len() == 1,
                "{} has more than one question. Give --question with one of: {}",
                run.id,
                ids.join(", ")
            );
            first
        }
    };
    if option.is_none() && text.is_none() {
        let shown = run_as(options, parse(&action.command)?).await?;
        println!(
            "Answer with: {} --option <option>",
            shown_command(&run.id, action)
        );
        return Ok(shown);
    }
    let argv = answer_command(&run.id, action, option, text)?;
    let code = run_as(options, parse(&argv)?).await?;
    let is_recorded = code == ExitCode::SUCCESS && action.decision.is_some();
    if is_recorded && run.source == Source::Voyage {
        println!("Continue the run with: bdm run resume {}", run.id);
    }
    Ok(code)
}

fn question_id(action: &Action) -> Option<&str> {
    action.question.as_deref().or(action.decision.as_deref())
}

/// The command that sends an answer. The id goes after `--`, and each value is
/// in the argument of its option, so no value can be an option.
pub(super) fn answer_command(
    run: &str,
    action: &Action,
    option: Option<String>,
    text: Option<String>,
) -> anyhow::Result<Vec<String>> {
    let mut argv: Vec<String> = vec!["bdm".into()];
    let ids = match (&action.question, &action.decision) {
        (Some(question), _) => {
            let option = option.context("this question needs --option")?;
            argv.extend([
                "course".into(),
                "answer".into(),
                format!("--option={option}"),
            ]);
            argv.extend(text.map(|text| format!("--text={text}")));
            vec![run.to_owned(), question.clone()]
        }
        (None, Some(decision)) => {
            argv.extend(["decisions".into(), "answer".into()]);
            let note = if option.is_some() {
                "--reason"
            } else {
                "--text"
            };
            argv.extend(option.map(|option| format!("--option={option}")));
            argv.extend(text.map(|text| format!("{note}={text}")));
            vec![decision.clone()]
        }
        (None, None) => bail!("this action has no question"),
    };
    argv.push("--".into());
    argv.extend(ids);
    Ok(argv)
}

/// The command for the operator: `bdm run` for each action on a run. An agent
/// has its own commands.
fn shown_command(run: &str, action: &Action) -> String {
    let verb = match action.kind {
        ActionKind::Attach | ActionKind::Stop | ActionKind::Inspect => {
            return action.command.join(" ");
        }
        ActionKind::Answer => "answer",
        ActionKind::Approve => "approve",
        ActionKind::Pause => "pause",
        ActionKind::Resume => "resume",
        ActionKind::Retry => "retry",
        ActionKind::Recover => "recover",
        ActionKind::TakeOver => "take-over",
        ActionKind::Remove => "remove",
    };
    let mut text = format!("bdm run {verb} {run}");
    if let Some(id) = question_id(action) {
        text.push_str(&format!(" --question {id}"));
    }
    if let Some(mark) = &action.attempt {
        text.push_str(&format!(" --attempt {mark}"));
    }
    text
}

async fn read(options: &LoadOptions) -> anyhow::Result<Runs> {
    let paths = Paths::from_env()?;
    let overrides = options.overrides();
    // Only the global file can set the path of bd.
    let (global, _) = Config::load(&paths, None, &overrides)?;
    let (bd, workspace) = discover(&global, &options.dir).await?;
    let project_root = project_root_of(&workspace.path);
    let (config, _) = Config::load(&paths, Some(&project_root), &overrides)?;
    let (agents, _) = AgentRegistry::load(&paths)?;
    let workspace = workspace.path;
    let runtime = RuntimeOptions {
        tmux_socket: config.tmux.socket.clone(),
        bd: None,
        // No agent starts here, so no hook uses this path.
        bdm_exe: PathBuf::from("bdm"),
        project_root,
        workspace: workspace.clone(),
        monitor_interval: DEFAULT_MONITOR_INTERVAL,
        gh: PathBuf::from("gh"),
        lock_program: None,
    };
    let (sessions, beads) = tokio::join!(
        Runtime::look(paths.clone(), config, agents, runtime),
        bd.list_all()
    );
    let sessions = sessions.map_err(|error| error.to_string());
    let beads = beads.map_err(|error| error.to_string());
    let work = move || Work::read(&paths, &workspace, sessions, beads).runs();
    Ok(tokio::task::spawn_blocking(work).await?)
}

/// Prints `value`. Gives true: the output is JSON.
fn print_json(value: &impl Serialize) -> anyhow::Result<bool> {
    let text = serde_json::to_string_pretty(value)?;
    println!("{}", escape_json(&text));
    Ok(true)
}

fn short(text: &str) -> String {
    let text = clean_line(text);
    match text.char_indices().nth(CELL) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text,
    }
}

fn time(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// What the run works on, in one cell.
pub fn work_cell(scope: &Scope) -> String {
    let beads = scope.beads.as_slice();
    match (&scope.epic, beads) {
        (Some(epic), _) => format!("{epic} (epic)"),
        (None, [bead]) => bead.id.clone(),
        (None, [first, rest @ ..]) => format!("{} +{}", first.id, rest.len()),
        (None, []) => match (&scope.issue, scope.pull_request, &scope.branch) {
            (Some(issue), _, _) => clean_line(issue),
            (None, Some(number), _) => format!("PR #{number}"),
            (None, None, Some(branch)) => clean_line(branch),
            (None, None, None) if scope.project => "(project)".to_owned(),
            (None, None, None) => "-".to_owned(),
        },
    }
}

fn state_cell(run: &Run) -> String {
    let mark = if run.simulation { " (simulation)" } else { "" };
    format!("{}{mark}", run.label())
}

/// How much is done, for example `1/3 steps`.
pub fn progress_cell(run: &Run) -> String {
    let total = run.progress.total;
    let total = total.map_or_else(|| "?".to_owned(), |total| total.to_string());
    let unit = match run.progress.unit {
        Unit::Steps => "steps",
        Unit::Beads => "beads",
    };
    format!("{}/{total} {unit}", run.progress.done)
}

fn list_text(runs: &Runs, all: bool) -> String {
    let list = runs.list(all);
    if list.runs.is_empty() {
        return "no runs\n".to_owned();
    }
    let mut rows = vec![
        [
            "RUN", "GROUP", "STATE", "WORK", "WORKFLOW", "STEP", "DONE", "REASON",
        ]
        .map(str::to_owned)
        .to_vec(),
    ];
    rows.extend(list.runs.iter().map(|run| {
        let step = run.current.as_ref().map(|step| clean_line(&step.name));
        vec![
            run.id.clone(),
            run.group.label().to_owned(),
            state_cell(run),
            work_cell(&run.scope),
            clean_line(&run.title),
            step.unwrap_or_else(|| "-".to_owned()),
            progress_cell(run),
            run.reason.as_deref().map_or_else(|| "-".to_owned(), short),
        ]
    }));
    let mut out = aligned(&rows);
    if list.more > 0 {
        let _ = writeln!(out, "{} older finished runs: bdm run list --all", list.more);
    }
    out
}

fn run_text(run: &Run) -> String {
    let mut out = String::new();
    let mut line = |name: &str, value: String| {
        let _ = writeln!(out, "{name:<10} {value}");
    };
    line("Run", run.id.clone());
    line("Workflow", clean_line(&run.title));
    line(
        "State",
        format!("{} ({})", state_cell(run), run.group.label()),
    );
    line("Work", work_cell(&run.scope));
    for bead in &run.scope.beads {
        let title = bead.title.as_deref().map(clean_line);
        let title = title.unwrap_or_else(|| "(no title)".to_owned());
        let status = bead.status.unwrap_or("unknown");
        line("  bead", format!("{} [{status}] {title}", bead.id));
    }
    if let Some(reason) = &run.reason {
        line("Reason", clean_line(reason));
    }
    if let Some(next) = &run.next {
        line("Next", clean_line(next));
    }
    for request in &run.requests {
        let text = clean_line(&request.text);
        line("Attention", format!("{}: {text}", request.need.label()));
    }
    if let Some(queue) = &run.queue {
        let pause = if queue.is_paused { ", paused" } else { "" };
        line("Queue", format!("position {}{pause}", queue.position));
    }
    line("Progress", progress_cell(run));
    for step in &run.steps {
        let mark = match step.state {
            StepState::Done => "done",
            StepState::Current => "current",
            StepState::Again => "again",
            StepState::Ahead => "ahead",
        };
        let attempts = match step.attempts {
            0 | 1 => String::new(),
            count => format!(", {count} attempts"),
        };
        line(
            "  step",
            format!("{} [{mark}{attempts}]", clean_line(&step.name)),
        );
    }
    for work in &run.work {
        line("  result", clean_line(&work_text(work)));
    }
    if let Some(combined) = &run.combined {
        line("Combined", clean_line(&combined.to_string()));
    }
    for agent in &run.agents {
        line("Agent", agent_text(agent));
    }
    if let Some(parent) = &run.parent {
        line("Parent", parent.clone());
    }
    if let Some(url) = &run.pull_request {
        line("PR", clean_line(url));
    }
    line("Started", time(run.started_at));
    line("Updated", time(run.updated_at));
    if let Some(at) = run.ended_at {
        line("Ended", time(at));
    }
    for action in &run.actions {
        let command = clean_line(&shown_command(&run.id, action));
        line("Action", format!("{}: {command}", action.kind.label()));
    }
    for other in &run.unavailable {
        line("Not now", clean_line(&refusal_text(other)));
    }
    out
}

/// Why an action is not possible, and the safe one.
pub fn refusal_text(other: &Unavailable) -> String {
    let next = other.next.as_deref();
    let next = next.map_or_else(String::new, |next| format!(". Instead: {next}"));
    format!("{}: {}{next}", other.kind.label(), other.reason)
}

fn attention_text(items: &[Attention]) -> String {
    if items.is_empty() {
        return "nothing waits for you\n".to_owned();
    }
    let mut out = String::new();
    for item in items {
        let run = item.run.as_deref().unwrap_or("no run");
        let mut place = vec![run.to_owned()];
        place.extend(item.step.as_ref().map(|step| clean_line(&step.name)));
        place.extend(item.bead.clone());
        place.extend(item.session.as_deref().map(clean_line));
        place.extend(item.attempt.map(|number| format!("attempt {number}")));
        let (need, text) = (item.need.label(), clean_line(&item.text));
        let _ = writeln!(out, "{need}: {text}\n  {}", place.join(" · "));
        for action in &item.actions {
            let command = match &item.run {
                Some(run) => shown_command(run, action),
                None => action.command.join(" "),
            };
            let command = clean_line(&command);
            let _ = writeln!(out, "  {}: {command}", action.kind.label());
        }
        for other in &item.unavailable {
            let _ = writeln!(out, "  not now: {}", clean_line(&refusal_text(other)));
        }
    }
    out
}

/// The state of one bead of a coordinated run.
pub fn work_text(work: &BeadWork) -> String {
    let attempts = match work.attempts {
        0 => String::new(),
        1 => ", 1 attempt".to_owned(),
        count => format!(", {count} attempts"),
    };
    let commit = work.commit.as_deref().and_then(|commit| commit.get(..12));
    let commit = commit.map_or_else(String::new, |commit| format!(" at {commit}"));
    let reason = work.reason.as_deref();
    let reason = reason.map_or_else(String::new, |reason| format!(": {reason}"));
    format!("{} [{}{attempts}]{commit}{reason}", work.bead, work.label())
}

fn agent_text(agent: &Agent) -> String {
    let status = match agent.status {
        Some(status) => status.label().to_lowercase(),
        None => "gone".to_owned(),
    };
    let bead = agent.bead.as_deref();
    let bead = bead.map_or_else(String::new, |bead| format!(" on {bead}"));
    let session = clean_line(&agent.session);
    format!("{session} ({}{bead}): {status}", agent.role.label())
}

fn summary_text(summary: &Summary) -> String {
    let (counts, recent) = (summary.counts, summary.recent);
    let mut out = format!(
        "needs attention {}, running {}, queued {}, finished {}\n\
         last 24 hours: completed {}, ended {}, failed {}, handed off {}\n",
        counts.needs_attention,
        counts.running,
        counts.queued,
        counts.finished,
        recent.completed,
        recent.ended,
        recent.failed,
        recent.handed_off,
    );
    for run in &summary.runs {
        let beads = run.beads.join(", ");
        let more = match run.more_beads {
            0 => String::new(),
            more => format!(" +{more}"),
        };
        let reason = run.reason.as_deref().map(short);
        let reason = reason.map_or_else(String::new, |reason| format!(" — {reason}"));
        let (title, group) = (clean_line(&run.title), run.group.label());
        let _ = writeln!(out, "{}  {group}  {title}  {beads}{more}{reason}", run.id);
    }
    if summary.more > 0 {
        let _ = writeln!(out, "{} more: bdm run list", summary.more);
    }
    out
}

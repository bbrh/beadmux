//! `bdm run`: all work of the workspace in one list (ARCHITECTURE 8.47). It
//! only reads: it starts nothing and writes no record, and a run of it is not
//! in the log.

use std::fmt::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;

use beadmux_beads::BeadsClient as _;
use beadmux_core::decisions::{clean_line, escape_json};
use beadmux_core::runs::{
    Agent, Attention, BeadWork, Run, Runs, Scope, StepState, Summary, Unavailable, Unit, Work,
};
use beadmux_core::runtime::{DEFAULT_MONITOR_INTERVAL, Runtime, RuntimeOptions};
use beadmux_core::{AgentRegistry, Config, Paths};
use chrono::{DateTime, SecondsFormat, Utc};
use clap::Subcommand;
use serde::Serialize;

use super::ls::aligned;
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
}

/// Runs the command. It does not use [`crate::context::AppContext`], because
/// that opens the agent runtime, which writes the session records.
pub async fn run(options: &LoadOptions, command: RunCommand) -> anyhow::Result<ExitCode> {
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
    };
    if !is_json {
        for problem in &runs.problems {
            let source = problem.run.as_deref().unwrap_or(problem.source);
            report!("bdm cannot read {source}: {}", problem.text);
        }
    }
    Ok(ExitCode::SUCCESS)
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
        let command = clean_line(&action.command.join(" "));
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
            let command = clean_line(&action.command.join(" "));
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

//! `bdm delegate`: the opt-in delegated runs (ARCHITECTURE 8.21).
//!
//! The operator starts and controls a run: `plan`, `implement`, `status`,
//! `pause`, `resume`, `takeover`, `handoff`, `proposal` and `apply`. The
//! coordinator session of the run does its steps: `propose`, `dispatch`,
//! `verify`, `retry`, `escalate` and `handoff`. `BDM_SESSION` of this
//! process gives the caller. An agent session cannot run a command of the
//! operator, and only the coordinator of the run can run its steps.
//!
//! Text for an agent comes from a file or from stdin, never from an
//! argument, as for `bdm send`.

use std::io::{IsTerminal as _, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context as _, bail};
use beadmux_core::agent::prompt::check_send_prompt;
use beadmux_core::delegate::{
    ApplyReport, BeadState, Checks, DispatchReport, GOAL_LIMIT, MAX_PROPOSAL_BYTES, RetryReport,
    RunAgent, RunMode, RunStore, Steps, one_line, propose, report,
};
use chrono::Utc;
use clap::{Args, Subcommand, ValueEnum};
use serde_json::json;

use super::agent::{PaneSize, PromptRule, caller, read_prompt};
use super::result::write_result;
use super::send;
use crate::context::AppContext;
use crate::delegate::{Delegation, RuntimeHost, StartRequest, held_json, status_json};

/// The largest note of a check and the largest reason of an escalation,
/// in bytes.
const NOTE_LIMIT: usize = 4000;

/// The longest reason that one line of the dispatch output shows, in
/// characters.
const REASON_CHARS: usize = 300;

/// A note of the coordinator: the reason of a failed check or of an
/// escalation.
const NOTE: PromptRule = PromptRule {
    limit: NOTE_LIMIT,
    check: check_send_prompt,
};

/// The goal of a run from a file.
const GOAL: PromptRule = PromptRule {
    limit: GOAL_LIMIT,
    check: check_send_prompt,
};

/// The options of `bdm delegate plan` and `bdm delegate implement`.
#[derive(Debug, Clone, Args)]
pub struct RunArgs {
    /// The epic of the run. An implement run works on its descendants that
    /// are not epics. A plan run proposes children for it.
    #[arg(long, value_name = "ID", required_unless_present = "beads")]
    epic: Option<String>,
    /// A bead of the run. Give the option one time for each bead.
    #[arg(long = "bead", value_name = "ID")]
    beads: Vec<String>,
    /// The goal: the outcome that you want. The default names the scope.
    #[arg(long, value_name = "TEXT", conflicts_with = "goal_file")]
    goal: Option<String>,
    /// The goal from a UTF-8 text file. `-` reads stdin. The limit is 2000
    /// bytes.
    #[arg(long, value_name = "FILE")]
    goal_file: Option<PathBuf>,
    /// The agent of the coordinator: the id of an agent definition. The
    /// default is the setting `agent.default`.
    #[arg(long, value_name = "ID")]
    agent: Option<String>,
    /// The model of the coordinator. The default is the setting
    /// `agents.<id>.model`.
    #[arg(long, value_name = "MODEL")]
    model: Option<String>,
    /// The effort level of the coordinator. The default is the setting
    /// `agents.<id>.effort`.
    #[arg(long, value_name = "LEVEL")]
    effort: Option<String>,
    /// The pane size of the coordinator, COLUMNSxROWS. The default is the
    /// terminal size.
    #[arg(long, value_name = "COLSxROWS")]
    size: Option<PaneSize>,
    /// Start the run without a question.
    #[arg(short, long)]
    yes: bool,
    /// Print the new run as one JSON object. Needs --yes.
    #[arg(long, requires = "yes")]
    json: bool,
}

/// The result of the check of the coordinator, for `--checks`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ChecksArg {
    /// The change does the work of the bead, and the tests pass.
    Passed,
    /// The change or the tests have a problem.
    Failed,
}

/// The commands of `bdm delegate`.
#[derive(Debug, Subcommand)]
pub enum DelegateCommand {
    /// Start a plan run: a coordinator proposes beads, and bdm writes them
    /// only after you accept the proposal. A plan run starts no worker.
    Plan(RunArgs),
    /// Start an implement run: a coordinator starts workers on the beads of
    /// the scope, each in its own git worktree, and checks their results.
    Implement {
        #[command(flatten)]
        run: RunArgs,
        /// The limit of workers at the same time. It cannot be more than
        /// the setting `delegate.max_workers`.
        #[arg(long, value_name = "N")]
        max_workers: Option<u8>,
        /// The limit of attempts for each bead. It cannot be more than the
        /// setting `delegate.max_attempts`.
        #[arg(long, value_name = "N")]
        max_attempts: Option<u8>,
        /// The agent of the workers. The default is the setting
        /// `agent.default`.
        #[arg(long, value_name = "ID")]
        worker_agent: Option<String>,
        /// The model of the workers.
        #[arg(long, value_name = "MODEL")]
        worker_model: Option<String>,
        /// The effort level of the workers.
        #[arg(long, value_name = "LEVEL")]
        worker_effort: Option<String>,
    },
    /// Show a run: its beads, their workers, and what holds each other
    /// bead. Without an id: the run that is not ended, else the newest run.
    Status {
        /// The run id, for example run-0123abcd.
        run: Option<String>,
        /// Print one JSON object.
        #[arg(long)]
        json: bool,
    },
    /// Pause the run: it starts no worker and sends no retry. The workers
    /// that run continue.
    Pause,
    /// Continue the paused run.
    Resume,
    /// Take a bead of the run over. The run does not touch it again. Its
    /// session, its worktree and its claim stay.
    Takeover {
        /// The bead id.
        bead: String,
    },
    /// End the run and print its report. bdm stops no session, removes no
    /// worktree, and makes no push, no pull request and no merge.
    Handoff {
        /// Print one JSON object.
        #[arg(long)]
        json: bool,
    },
    /// Show the proposal of the plan run and what an accept writes.
    Proposal {
        /// Print only the path of the proposal file. You can change the
        /// file before the accept.
        #[arg(long)]
        path: bool,
    },
    /// Accept the proposal of the plan run: write its beads and
    /// dependencies. A second accept writes no bead two times.
    Apply {
        /// Write the beads without a question.
        #[arg(short, long)]
        yes: bool,
    },
    /// Coordinator: give the proposal of the plan run from a TOML file. `-`
    /// reads stdin. bdm checks it and writes no bead.
    Propose {
        /// The proposal file.
        #[arg(long, value_name = "FILE")]
        file: PathBuf,
    },
    /// Coordinator: start workers on the beads that can start now. With
    /// bead ids, only these beads start.
    Dispatch {
        /// The beads to start. The default is each bead of the scope.
        beads: Vec<String>,
        /// The pane size of a worker, COLUMNSxROWS.
        #[arg(long, value_name = "COLSxROWS")]
        size: Option<PaneSize>,
        /// Print one JSON object.
        #[arg(long)]
        json: bool,
    },
    /// Coordinator: record your check of the result of a worker. `passed`
    /// needs a complete result: bdm reads the facts itself.
    Verify {
        /// The bead id.
        bead: String,
        /// The result of your check of the change and of the tests.
        #[arg(long, value_enum)]
        checks: ChecksArg,
        /// The full id of the commit that you examined. `--checks passed`
        /// needs it: the branch of the bead must be at this commit.
        #[arg(long, value_name = "ID", required_if_eq("checks", "passed"))]
        commit: Option<String>,
        /// The reason, from a UTF-8 text file. `-` reads stdin.
        #[arg(long, value_name = "FILE")]
        note_file: Option<PathBuf>,
    },
    /// Coordinator: send the idle worker of a bead a follow-up prompt. Each
    /// retry counts one attempt.
    Retry {
        /// The bead id.
        bead: String,
        /// The prompt, from a UTF-8 text file. `-` reads stdin.
        #[arg(long, value_name = "FILE")]
        file: PathBuf,
    },
    /// Coordinator: give a bead to the operator, with the reason.
    Escalate {
        /// The bead id.
        bead: String,
        /// The reason, from a UTF-8 text file. `-` reads stdin.
        #[arg(long, value_name = "FILE")]
        file: PathBuf,
    },
}

/// Runs a command of `bdm delegate`.
pub async fn run(ctx: &AppContext, command: DelegateCommand) -> anyhow::Result<ExitCode> {
    let delegation = Delegation::of(ctx, caller());
    match command {
        DelegateCommand::Plan(run) => {
            let request = request(RunMode::Plan, &run).await?;
            start(&delegation, &run, request).await
        }
        DelegateCommand::Implement {
            run,
            max_workers,
            max_attempts,
            worker_agent,
            worker_model,
            worker_effort,
        } => {
            let mut request = request(RunMode::Implement, &run).await?;
            request.max_workers = max_workers;
            request.max_attempts = max_attempts;
            request.worker = RunAgent {
                agent: worker_agent,
                model: worker_model,
                effort: worker_effort,
            };
            start(&delegation, &run, request).await
        }
        DelegateCommand::Status { run, json } => status(&delegation, run.as_deref(), json).await,
        DelegateCommand::Pause => {
            let run = delegation.pause().await?;
            println!(
                "The delegated run {} is paused. It starts no worker and sends no retry.\n\
                 The workers that run continue. Continue the run with `bdm delegate resume`.",
                run.id
            );
            Ok(ExitCode::SUCCESS)
        }
        DelegateCommand::Resume => {
            let run = delegation.resume().await?;
            println!("The delegated run {} is active again.", run.id);
            Ok(ExitCode::SUCCESS)
        }
        DelegateCommand::Takeover { bead } => {
            let run = delegation.takeover(&bead).await?;
            println!("The bead {bead} is now yours. The run does not touch it again.");
            match run
                .beads
                .get(&bead)
                .and_then(|entry| entry.session.as_deref())
            {
                Some(session) => println!(
                    "Its session {session}, its worktree and its claim stay. \
                     Attach with: bdm attach {session}"
                ),
                None => println!("The run started no worker on it."),
            }
            Ok(ExitCode::SUCCESS)
        }
        DelegateCommand::Handoff { json } => {
            let run = delegation.handoff().await?;
            status(&delegation, Some(&run.id), json).await
        }
        DelegateCommand::Proposal { path } => proposal(&delegation, path).await,
        DelegateCommand::Apply { yes } => accept(&delegation, yes).await,
        DelegateCommand::Propose { file } => {
            let text = read_proposal_file(&file).await?;
            let (store, run) = delegation.open_run().await?;
            delegation.require_coordinator(&run, "give a proposal")?;
            let plan = propose(&store, delegation.beads, &run.id, &text).await?;
            println!("bdm has the proposal. It wrote no bead.");
            print_untrusted(&plan.summary())?;
            println!("The operator accepts the proposal with `bdm delegate apply`.");
            Ok(ExitCode::SUCCESS)
        }
        DelegateCommand::Dispatch { beads, size, json } => {
            let (store, run) = delegation.open_run().await?;
            delegation.require_coordinator(&run, "start workers")?;
            let size = size.unwrap_or_else(PaneSize::of_terminal);
            let host = delegation.host(&run, (size.cols, size.rows));
            let steps = steps(&delegation, &store, &host);
            let report = steps.dispatch(&run.id, &beads, Utc::now()).await?;
            if json {
                println!("{}", serde_json::to_string(&dispatch_json(&report))?);
            } else {
                print_untrusted(&dispatch_text(&report))?;
            }
            Ok(ExitCode::SUCCESS)
        }
        DelegateCommand::Verify {
            bead,
            checks,
            commit,
            note_file,
        } => {
            let checks = match (checks, commit) {
                (ChecksArg::Passed, Some(commit)) => Checks::Passed { commit },
                (ChecksArg::Passed, None) => {
                    bail!("`--checks passed` needs `--commit <ID>`: the commit that you examined")
                }
                (ChecksArg::Failed, _) => Checks::Failed,
            };
            let note = match note_file {
                Some(file) => Some(read_prompt(&file, NOTE).await?),
                None => None,
            };
            verify(&delegation, &bead, checks, note).await
        }
        DelegateCommand::Retry { bead, file } => {
            let text = send::read_text(&file).await?;
            retry(&delegation, &bead, &text).await
        }
        DelegateCommand::Escalate { bead, file } => {
            let reason = read_prompt(&file, NOTE).await?;
            let (store, run) = delegation.open_run().await?;
            delegation.require_coordinator(&run, "escalate a bead")?;
            let host = delegation.host(&run, (0, 0));
            let steps = steps(&delegation, &store, &host);
            steps.escalate(&run.id, &bead, reason, Utc::now()).await?;
            println!(
                "The bead {bead} now needs the operator. The run does not start or retry it again.\n\
                 Tell the operator the reason in your terminal."
            );
            Ok(ExitCode::SUCCESS)
        }
    }
}

fn steps<'s>(
    delegation: &Delegation<'s>,
    store: &'s RunStore,
    host: &'s RuntimeHost<'s>,
) -> Steps<'s, RuntimeHost<'s>> {
    Steps {
        store,
        beads: delegation.beads,
        host,
    }
}

/// The start request of `args` for a run of `mode`, with the limits and
/// the workers of the settings.
async fn request(mode: RunMode, args: &RunArgs) -> anyhow::Result<StartRequest> {
    let goal = match (&args.goal, &args.goal_file) {
        (Some(goal), _) => Some(goal.clone()),
        (None, Some(file)) => Some(read_prompt(file, GOAL).await?),
        (None, None) => None,
    };
    Ok(StartRequest {
        goal,
        epic: args.epic.clone(),
        beads: args.beads.clone(),
        coordinator: RunAgent {
            agent: args.agent.clone(),
            model: args.model.clone(),
            effort: args.effort.clone(),
        },
        ..StartRequest::new(mode)
    })
}

/// `bdm delegate plan` and `bdm delegate implement`: shows the run, asks
/// for the confirmation, and starts the coordinator.
async fn start(
    delegation: &Delegation<'_>,
    args: &RunArgs,
    request: StartRequest,
) -> anyhow::Result<ExitCode> {
    let plan = delegation.plan_start(&request).await?;
    if !args.json {
        print!("{}", plan.summary);
    }
    if !args.yes && !confirm("Start this run?").await? {
        println!("Nothing changed.");
        return Ok(ExitCode::SUCCESS);
    }
    let size = args.size.unwrap_or_else(PaneSize::of_terminal);
    let run = delegation.start(plan, (size.cols, size.rows)).await?;
    if args.json {
        println!("{}", serde_json::to_string(&run)?);
        return Ok(ExitCode::SUCCESS);
    }
    let session = run.coordinator_session.as_deref().unwrap_or_default();
    println!(
        "Started the delegated run {} with the coordinator session {session}.",
        run.id
    );
    println!("Attach with: bdm attach {session}");
    println!("See the run with: bdm delegate status");
    Ok(ExitCode::SUCCESS)
}

/// `bdm delegate status`.
async fn status(
    delegation: &Delegation<'_>,
    run: Option<&str>,
    json: bool,
) -> anyhow::Result<ExitCode> {
    let Some(status) = delegation.status(run).await? else {
        if json {
            println!("null");
        } else {
            println!("This project has no delegated run.");
        }
        return Ok(ExitCode::SUCCESS);
    };
    if json {
        println!("{}", serde_json::to_string(&status_json(&status))?);
    } else {
        print_untrusted(&report(&status))?;
    }
    Ok(ExitCode::SUCCESS)
}

/// `bdm delegate proposal`.
async fn proposal(delegation: &Delegation<'_>, path: bool) -> anyhow::Result<ExitCode> {
    let (store, run) = delegation.open_run().await?;
    if path {
        println!("{}", store.proposal_file(&run.id)?.display());
        return Ok(ExitCode::SUCCESS);
    }
    let (text, plan) = delegation.proposal(&store, &run).await?;
    print_untrusted(&text)?;
    println!();
    print_untrusted(&plan.summary())?;
    println!("Accept the proposal with: bdm delegate apply");
    Ok(ExitCode::SUCCESS)
}

/// `bdm delegate apply`: the accept of the operator. The command reads
/// the proposal file one time, shows what it writes, and then writes this
/// text, so a later change of the file has no effect.
async fn accept(delegation: &Delegation<'_>, yes: bool) -> anyhow::Result<ExitCode> {
    let (text, plan) = delegation.proposal_to_accept().await?;
    print_untrusted(&plan.summary())?;
    if !yes && !confirm("Write these beads and dependencies?").await? {
        println!("Nothing changed.");
        return Ok(ExitCode::SUCCESS);
    }
    let report = delegation.accept(&text).await?;
    print_untrusted(&apply_text(&report))?;
    Ok(ExitCode::SUCCESS)
}

/// The result of an accept as text.
fn apply_text(report: &ApplyReport) -> String {
    let mut text = format!("Made {} beads.\n", report.created.len());
    for (key, id) in &report.created {
        text.push_str(&format!("  {id} (key {key})\n"));
    }
    for reused in &report.reused {
        let why = if reused.duplicate {
            "a bead with the same title exists. bdm did not change it"
        } else {
            "an earlier accept made it"
        };
        text.push_str(&format!("  {} (key {}): {why}\n", reused.id, reused.key));
    }
    if !report.dependencies.is_empty() {
        text.push_str(&format!("Dependencies: {}\n", report.dependencies.len()));
        for (bead, blocker) in &report.dependencies {
            text.push_str(&format!("  {bead} waits for {blocker}\n"));
        }
    }
    if !report.questions.is_empty() {
        text.push_str(&format!(
            "The proposal has {} questions without an answer.\n",
            report.questions.len()
        ));
    }
    text.push_str("The accept started no session. End the plan run with `bdm delegate handoff`.\n");
    text
}

/// `bdm delegate verify`.
async fn verify(
    delegation: &Delegation<'_>,
    bead: &str,
    checks: Checks,
    note: Option<String>,
) -> anyhow::Result<ExitCode> {
    let (store, run) = delegation.open_run().await?;
    delegation.require_coordinator(&run, "record a check")?;
    let host = delegation.host(&run, (0, 0));
    let steps = steps(delegation, &store, &host);
    let report = steps
        .verify(&run.id, bead, checks, note, Utc::now())
        .await?;
    match (report.state, &report.commit) {
        (BeadState::Verified, Some(commit)) => {
            println!("The bead {bead} is verified at the commit {commit}.");
        }
        _ => println!(
            "The check of the bead {bead} failed, and bd shows the bead as in progress.\n\
             Send the worker what to correct with `bdm delegate retry {bead} --file <file>`, \
             or give the bead to the operator with `bdm delegate escalate`."
        ),
    }
    Ok(ExitCode::SUCCESS)
}

/// `bdm delegate retry`.
async fn retry(delegation: &Delegation<'_>, bead: &str, text: &str) -> anyhow::Result<ExitCode> {
    let (store, run) = delegation.open_run().await?;
    delegation.require_coordinator(&run, "send a retry")?;
    let host = delegation.host(&run, (0, 0));
    let steps = steps(delegation, &store, &host);
    match steps.retry(&run.id, bead, text, Utc::now()).await? {
        RetryReport::Sent { session, attempt } => println!(
            "Sent the prompt to the worker session {session}. This is attempt {attempt} of {}.\n\
             Wait for it with: bdm wait {session} --json",
            run.limits.max_attempts
        ),
        RetryReport::Escalated { attempts } => println!(
            "The bead {bead} had all {attempts} attempts of the run. The worker got no prompt.\n\
             The bead now needs the operator. Tell the operator in your terminal."
        ),
    }
    Ok(ExitCode::SUCCESS)
}

/// The result of a dispatch as text. A reason has parts from `bd`, from git
/// and from an agent, so each reason is on one line.
fn dispatch_text(report: &DispatchReport) -> String {
    let mut text = format!("Started {} workers.\n", report.started.len());
    for started in &report.started {
        let worker = &started.worker;
        text.push_str(&format!(
            "  {}: session {}, attempt {}",
            started.bead, worker.session, started.attempt
        ));
        if let Some(branch) = &worker.branch {
            text.push_str(&format!(", branch {branch}"));
        }
        if let Some(worktree) = &worker.worktree {
            text.push_str(&format!(", worktree {}", worktree.display()));
        }
        text.push('\n');
    }
    if !report.failed.is_empty() {
        text.push_str("A launch failed, and each failure counts one attempt:\n");
        for bead in &report.failed {
            let reason = one_line(&bead.reason, REASON_CHARS);
            text.push_str(&format!("  {}: {reason}\n", bead.bead));
        }
    }
    if !report.skipped.is_empty() {
        text.push_str("No worker started on these beads:\n");
        for bead in &report.skipped {
            let reason = one_line(&bead.reason, REASON_CHARS);
            text.push_str(&format!("  {}: {reason}\n", bead.bead));
        }
    }
    if !report.held.is_empty() {
        text.push_str("These beads do not start now:\n");
        for held in &report.held {
            let reason = one_line(&held.reason.to_string(), REASON_CHARS);
            text.push_str(&format!("  {}: {reason}\n", held.bead));
        }
    }
    text
}

/// The result of a dispatch as JSON.
fn dispatch_json(report: &DispatchReport) -> serde_json::Value {
    let started: Vec<_> = report
        .started
        .iter()
        .map(|started| {
            json!({
                "bead": started.bead,
                "attempt": started.attempt,
                "session": started.worker.session,
                "worktree": started.worker.worktree,
                "branch": started.worker.branch,
            })
        })
        .collect();
    let not_started = |beads: &[beadmux_core::delegate::NotStarted]| -> Vec<_> {
        beads
            .iter()
            .map(|bead| json!({"bead": bead.bead, "reason": bead.reason}))
            .collect()
    };
    json!({
        "run": report.run.id,
        "state": report.run.state.as_str(),
        "running": report.run.running(),
        "max_workers": report.run.limits.max_workers,
        "started": started,
        "failed": not_started(&report.failed),
        "skipped": not_started(&report.skipped),
        "held": held_json(&report.held),
    })
}

/// Prints a text that has parts from `bd` or from an agent: without escape
/// sequences and without control characters other than the line break and
/// the tab.
fn print_untrusted(text: &str) -> anyhow::Result<()> {
    let mut stdout = std::io::stdout().lock();
    write_result(&mut stdout, text)?;
    stdout.flush()?;
    Ok(())
}

/// Reads the proposal of `bdm delegate propose` from `file`, or from stdin
/// for `-`. It reads at most one byte more than the limit of a proposal.
async fn read_proposal_file(file: &Path) -> anyhow::Result<String> {
    let stdin = file == Path::new("-");
    let source = if stdin {
        "the proposal from stdin".to_owned()
    } else {
        format!("the proposal file {}", file.display())
    };
    let path = file.to_path_buf();
    let bytes = tokio::task::spawn_blocking(move || -> std::io::Result<Vec<u8>> {
        let limit = MAX_PROPOSAL_BYTES as u64 + 1;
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
    .context("the read of the proposal stopped")?
    .with_context(|| format!("cannot read {source}"))?;
    proposal_text(bytes).with_context(|| format!("cannot use {source}"))
}

/// The text of the proposal bytes `bytes`.
fn proposal_text(bytes: Vec<u8>) -> anyhow::Result<String> {
    if bytes.len() > MAX_PROPOSAL_BYTES {
        bail!("the proposal has more than {MAX_PROPOSAL_BYTES} bytes");
    }
    String::from_utf8(bytes).map_err(|_| anyhow::anyhow!("the proposal is not UTF-8 text"))
}

/// Asks a yes or no question on the terminal. Without a terminal, gives an
/// error that asks for `--yes`.
async fn confirm(question: &str) -> anyhow::Result<bool> {
    if !std::io::stdin().is_terminal() {
        bail!(
            "stdin is not a terminal, so bdm cannot ask. Give --yes to continue without a question"
        );
    }
    let question = format!("{question} [y/N] ");
    let answer = tokio::task::spawn_blocking(move || -> std::io::Result<String> {
        let mut stdout = std::io::stdout();
        stdout.write_all(question.as_bytes())?;
        stdout.flush()?;
        let mut line = String::new();
        std::io::stdin().read_line(&mut line)?;
        Ok(line)
    })
    .await
    .context("the question stopped")?
    .context("cannot read the answer")?;
    Ok(matches!(answer.trim().to_lowercase().as_str(), "y" | "yes"))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use beadmux_core::delegate::{
        Held, HoldReason, Launched, NotStarted, RUN_VERSION, Reused, RunLimits, RunRecord,
        RunScope, RunState, Started,
    };
    use chrono::TimeZone;
    use clap::Parser;

    use super::super::{Cli, Command};
    use super::*;

    fn parse(args: &[&str]) -> Result<DelegateCommand, clap::Error> {
        let args = ["bdm", "delegate"].iter().chain(args);
        match Cli::try_parse_from(args)?.command {
            Some(Command::Delegate { command }) => Ok(command),
            other => panic!("{other:?}"),
        }
    }

    fn usage_error(args: &[&str]) {
        assert!(parse(args).is_err(), "{args:?}");
    }

    #[test]
    fn plan_and_implement_take_the_scope_the_goal_and_the_agents() {
        let command = parse(&[
            "plan", "--epic", "x", "--goal", "Plan it.", "--agent", "codex", "--model", "m",
            "--effort", "high", "--size", "120x40", "--yes", "--json",
        ]);
        match command.unwrap() {
            DelegateCommand::Plan(run) => {
                assert_eq!(run.epic.as_deref(), Some("x"));
                assert!(run.beads.is_empty());
                assert_eq!(run.goal.as_deref(), Some("Plan it."));
                assert_eq!(run.goal_file, None);
                assert_eq!(run.agent.as_deref(), Some("codex"));
                assert_eq!(run.model.as_deref(), Some("m"));
                assert_eq!(run.effort.as_deref(), Some("high"));
                assert_eq!(
                    run.size,
                    Some(PaneSize {
                        cols: 120,
                        rows: 40
                    })
                );
                assert!(run.yes && run.json);
            }
            other => panic!("{other:?}"),
        }
        let command = parse(&[
            "implement",
            "--bead",
            "a",
            "--bead",
            "b",
            "--goal-file",
            "-",
            "--max-workers",
            "1",
            "--max-attempts",
            "3",
            "--worker-agent",
            "codex",
            "--worker-model",
            "m2",
            "--worker-effort",
            "low",
        ]);
        match command.unwrap() {
            DelegateCommand::Implement {
                run,
                max_workers,
                max_attempts,
                worker_agent,
                worker_model,
                worker_effort,
            } => {
                assert_eq!(run.epic, None);
                assert_eq!(run.beads, ["a", "b"]);
                assert_eq!(run.goal_file, Some(PathBuf::from("-")));
                assert!(!run.yes && !run.json);
                assert_eq!((max_workers, max_attempts), (Some(1), Some(3)));
                assert_eq!(worker_agent.as_deref(), Some("codex"));
                assert_eq!(worker_model.as_deref(), Some("m2"));
                assert_eq!(worker_effort.as_deref(), Some("low"));
            }
            other => panic!("{other:?}"),
        }
        // A run needs a scope. A plan run has no worker options.
        usage_error(&["plan"]);
        usage_error(&["implement", "--goal", "g"]);
        usage_error(&["plan", "--epic", "x", "--max-workers", "2"]);
        usage_error(&["plan", "--epic", "x", "--worker-agent", "codex"]);
        usage_error(&["plan", "--epic", "x", "--goal", "g", "--goal-file", "f"]);
        usage_error(&["plan", "--epic", "x", "--json"]);
        usage_error(&["implement", "--epic", "x", "--max-workers", "many"]);
        usage_error(&["implement", "--epic", "x", "--size", "0x0"]);
    }

    #[tokio::test]
    async fn the_request_of_a_run_has_the_settings_for_each_option_that_is_not_given() {
        let Ok(DelegateCommand::Implement { run, .. }) = parse(&["implement", "--epic", "x"])
        else {
            panic!("no implement command");
        };
        let made = request(RunMode::Implement, &run).await.unwrap();
        let expected = StartRequest {
            epic: Some("x".to_owned()),
            ..StartRequest::new(RunMode::Implement)
        };
        assert_eq!(made, expected);
        assert_eq!(made.goal, None);
        assert_eq!((made.max_workers, made.max_attempts), (None, None));

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("goal.md");
        std::fs::write(&file, "Make the parser.\n").unwrap();
        let path = file.to_string_lossy().into_owned();
        let Ok(DelegateCommand::Plan(run)) = parse(&["plan", "--bead", "a", "--goal-file", &path])
        else {
            panic!("no plan command");
        };
        let made = request(RunMode::Plan, &run).await.unwrap();
        assert_eq!(made.goal.as_deref(), Some("Make the parser.\n"));
        assert_eq!(made.beads, ["a"]);
        std::fs::write(&file, "g".repeat(GOAL_LIMIT + 1)).unwrap();
        assert!(request(RunMode::Plan, &run).await.is_err());
    }

    #[test]
    fn the_commands_of_the_operator_parse() {
        assert!(matches!(
            parse(&["status"]).unwrap(),
            DelegateCommand::Status {
                run: None,
                json: false
            }
        ));
        match parse(&["status", "run-0123abcd", "--json"]).unwrap() {
            DelegateCommand::Status { run, json } => {
                assert_eq!(run.as_deref(), Some("run-0123abcd"));
                assert!(json);
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(parse(&["pause"]).unwrap(), DelegateCommand::Pause));
        assert!(matches!(
            parse(&["resume"]).unwrap(),
            DelegateCommand::Resume
        ));
        match parse(&["takeover", "x.1"]).unwrap() {
            DelegateCommand::Takeover { bead } => assert_eq!(bead, "x.1"),
            other => panic!("{other:?}"),
        }
        assert!(matches!(
            parse(&["handoff", "--json"]).unwrap(),
            DelegateCommand::Handoff { json: true }
        ));
        assert!(matches!(
            parse(&["proposal", "--path"]).unwrap(),
            DelegateCommand::Proposal { path: true }
        ));
        assert!(matches!(
            parse(&["apply", "-y"]).unwrap(),
            DelegateCommand::Apply { yes: true }
        ));
        assert!(matches!(
            parse(&["apply"]).unwrap(),
            DelegateCommand::Apply { yes: false }
        ));
        usage_error(&["takeover"]);
        usage_error(&["pause", "run-0123abcd"]);
        usage_error(&["nope"]);
        usage_error(&[]);
    }

    #[test]
    fn the_commands_of_the_coordinator_parse() {
        match parse(&["dispatch", "x.1", "x.2", "--json", "--size", "100x30"]).unwrap() {
            DelegateCommand::Dispatch { beads, size, json } => {
                assert_eq!(beads, ["x.1", "x.2"]);
                assert_eq!(
                    size,
                    Some(PaneSize {
                        cols: 100,
                        rows: 30
                    })
                );
                assert!(json);
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(
            parse(&["dispatch"]).unwrap(),
            DelegateCommand::Dispatch { beads, size: None, json: false } if beads.is_empty()
        ));
        let passed = ["verify", "x.1", "--checks", "passed", "--commit", "0123abc"];
        match parse(&passed).unwrap() {
            DelegateCommand::Verify {
                bead,
                checks,
                commit,
                note_file,
            } => {
                assert_eq!(bead, "x.1");
                assert_eq!(checks, ChecksArg::Passed);
                assert_eq!(commit.as_deref(), Some("0123abc"));
                assert_eq!(note_file, None);
            }
            other => panic!("{other:?}"),
        }
        // A passed check needs the commit that the coordinator examined.
        let error = parse(&["verify", "x.1", "--checks", "passed"]).unwrap_err();
        assert_eq!(
            error.kind(),
            clap::error::ErrorKind::MissingRequiredArgument
        );
        match parse(&["verify", "x.1", "--checks", "failed", "--note-file", "n.md"]).unwrap() {
            DelegateCommand::Verify {
                checks,
                commit,
                note_file,
                ..
            } => {
                assert_eq!(checks, ChecksArg::Failed);
                assert_eq!(commit, None);
                assert_eq!(note_file, Some(PathBuf::from("n.md")));
            }
            other => panic!("{other:?}"),
        }
        match parse(&["retry", "x.1", "--file", "-"]).unwrap() {
            DelegateCommand::Retry { bead, file } => {
                assert_eq!((bead.as_str(), file), ("x.1", PathBuf::from("-")));
            }
            other => panic!("{other:?}"),
        }
        match parse(&["escalate", "x.1", "--file", "why.md"]).unwrap() {
            DelegateCommand::Escalate { bead, file } => {
                assert_eq!((bead.as_str(), file), ("x.1", PathBuf::from("why.md")));
            }
            other => panic!("{other:?}"),
        }
        match parse(&["propose", "--file", "p.toml"]).unwrap() {
            DelegateCommand::Propose { file } => assert_eq!(file, PathBuf::from("p.toml")),
            other => panic!("{other:?}"),
        }
        // The text never comes from an argument.
        usage_error(&["verify", "x.1"]);
        usage_error(&["verify", "x.1", "--checks", "maybe"]);
        usage_error(&["verify", "x.1", "--checks", "failed", "--note", "text"]);
        usage_error(&["retry", "x.1"]);
        usage_error(&["retry", "x.1", "Fix it."]);
        usage_error(&["escalate", "x.1"]);
        usage_error(&["propose"]);
    }

    fn record() -> RunRecord {
        let now = Utc.with_ymd_and_hms(2026, 12, 20, 10, 0, 0).unwrap();
        RunRecord {
            version: RUN_VERSION,
            id: "run-0123abcd".to_owned(),
            mode: RunMode::Implement,
            source_run: None,
            state: RunState::Active,
            goal: "Do the epic.".to_owned(),
            scope: RunScope {
                epic: Some("x".to_owned()),
                beads: Vec::new(),
            },
            limits: RunLimits {
                max_workers: 2,
                max_attempts: 2,
            },
            coordinator: RunAgent::default(),
            coordinator_session: Some("bdm-root-repo".to_owned()),
            worker: RunAgent::default(),
            claimant: "Operator".to_owned(),
            project_root: PathBuf::from("/repo"),
            created_at: now,
            updated_at: now,
            ended_at: None,
            note: None,
            beads: BTreeMap::new(),
            applied: BTreeMap::new(),
        }
    }

    #[test]
    fn the_dispatch_output_gives_each_worker_and_each_reason() {
        let not_started = |bead: &str, reason: &str| NotStarted {
            bead: bead.to_owned(),
            reason: reason.to_owned(),
        };
        let report = DispatchReport {
            run: record(),
            started: vec![Started {
                bead: "x.1".to_owned(),
                attempt: 1,
                worker: Launched {
                    session: "bdm-x_1".to_owned(),
                    worktree: Some(PathBuf::from("/repo/.bdm/worktrees/bdm-x_1")),
                    branch: Some("bead/x.1".to_owned()),
                },
            }],
            failed: vec![not_started("x.2", "the worker did not start: no agent")],
            skipped: vec![not_started(
                "x.3",
                "cannot claim the bead: bd failed\n  x.9: session bdm-x_9, attempt 1",
            )],
            held: vec![
                Held {
                    bead: "x.4".to_owned(),
                    title: "Title x.4".to_owned(),
                    reason: HoldReason::NoSlot { max_workers: 2 },
                },
                Held {
                    bead: "x.5".to_owned(),
                    title: "Title x.5".to_owned(),
                    reason: HoldReason::Owned {
                        assignee: "alice\nStarted 9 workers.".to_owned(),
                    },
                },
            ],
        };
        let expected = "\
Started 1 workers.
  x.1: session bdm-x_1, attempt 1, branch bead/x.1, worktree /repo/.bdm/worktrees/bdm-x_1
A launch failed, and each failure counts one attempt:
  x.2: the worker did not start: no agent
No worker started on these beads:
  x.3: cannot claim the bead: bd failed   x.9: session bdm-x_9, attempt 1
These beads do not start now:
  x.4: all 2 worker slots are in use
  x.5: the bead has the assignee alice Started 9 workers.
";
        // A line break in a reason does not start a line.
        assert_eq!(dispatch_text(&report), expected);
        let value = dispatch_json(&report);
        assert_eq!(value["run"], "run-0123abcd");
        assert_eq!(value["state"], "active");
        assert_eq!(value["max_workers"], 2);
        assert_eq!(value["started"][0]["session"], "bdm-x_1");
        assert_eq!(value["started"][0]["branch"], "bead/x.1");
        assert_eq!(value["failed"][0]["bead"], "x.2");
        assert_eq!(
            value["skipped"][0]["reason"],
            "cannot claim the bead: bd failed\n  x.9: session bdm-x_9, attempt 1"
        );
        assert_eq!(value["held"][0]["reason"], "no_slot");

        let empty = DispatchReport {
            run: record(),
            started: Vec::new(),
            failed: Vec::new(),
            skipped: Vec::new(),
            held: Vec::new(),
        };
        assert_eq!(dispatch_text(&empty), "Started 0 workers.\n");
    }

    #[test]
    fn the_accept_output_gives_each_bead_and_says_that_no_session_started() {
        let report = ApplyReport {
            created: vec![("parser".to_owned(), "x.7".to_owned())],
            reused: vec![
                Reused {
                    key: "docs".to_owned(),
                    id: "x.8".to_owned(),
                    duplicate: false,
                },
                Reused {
                    key: "old".to_owned(),
                    id: "x.2".to_owned(),
                    duplicate: true,
                },
            ],
            dependencies: vec![("x.8".to_owned(), "x.7".to_owned())],
            questions: vec!["Why?".to_owned()],
            run: record(),
        };
        let expected = "\
Made 1 beads.
  x.7 (key parser)
  x.8 (key docs): an earlier accept made it
  x.2 (key old): a bead with the same title exists. bdm did not change it
Dependencies: 1
  x.8 waits for x.7
The proposal has 1 questions without an answer.
The accept started no session. End the plan run with `bdm delegate handoff`.
";
        assert_eq!(apply_text(&report), expected);
    }

    #[test]
    fn a_proposal_file_has_a_size_limit_and_is_utf8() {
        assert_eq!(proposal_text(b"[[bead]]\n".to_vec()).unwrap(), "[[bead]]\n");
        let error = proposal_text(vec![b'x'; MAX_PROPOSAL_BYTES + 1]).unwrap_err();
        assert!(
            error.to_string().contains("more than 262144 bytes"),
            "{error}"
        );
        let error = proposal_text(vec![b'a', 0xff]).unwrap_err();
        assert_eq!(error.to_string(), "the proposal is not UTF-8 text");
    }
}

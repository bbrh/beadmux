//! `bdm decisions`: the decision inbox on the command line (ARCHITECTURE
//! 8.22). An agent or a coordinator asks and takes the answer. The operator
//! lists, answers, defers, rejects and takes over.
//!
//! No command sends keys to a session. The list shows a session that waits
//! at a dialog as a link: only the operator answers a dialog, in the session.

use std::path::PathBuf;
use std::process::ExitCode;

use beadmux_beads::{BeadId, BeadStatus, bd_actor};
use beadmux_core::decisions::{
    Answer, Backend, Choice, Closure, DecisionError, DecisionOption, Decisions, Deferral,
    DeliveryState, ErrorClass, Inspection, Kind, Question, Receiver, Record, Reply, Resolution,
    State, clean_block, clean_line, escape_json, one_line, printable, sessions,
};
use beadmux_core::delegate::{DecisionRef, RunStore};
use beadmux_core::runtime::SessionView;
use chrono::{DateTime, Utc};
use clap::{Args, Subcommand, ValueEnum};
use serde::Serialize;

use super::agent::{NO_CALLER, caller, find_caller};
use super::ls::aligned;
use crate::context::{AppContext, project_root_of, workspace_bd};

/// The exit code when the change was made before: a second answer or a
/// second delivery. Nothing changed.
const DONE_CODE: u8 = 3;
/// The exit code when the answer is stale or the caller is not the
/// receiver.
const STALE_CODE: u8 = 4;
/// The exit code when the record has no answer yet.
const NOT_ANSWERED_CODE: u8 = 5;
/// The limit of a `--context-file`, in bytes.
const CONTEXT_FILE_LIMIT: u64 = 65_536;
const NONE_CELL: &str = "-";

/// The records that `bdm decisions list` shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum StateFilter {
    /// The open and the deferred records, the answers that wait for their
    /// receiver, and the answers of the last 7 days.
    #[default]
    Current,
    /// The records that wait for the operator.
    Open,
    /// The records that the operator deferred.
    Deferred,
    /// The records with an answer.
    Answered,
    /// The records that are closed without an answer.
    Closed,
    /// All records.
    All,
}

/// The arguments of `bdm decisions ask`.
#[derive(Debug, Args)]
pub struct AskArgs {
    /// Why you ask: intent (the intent is not clear), trade_off,
    /// scope_change, risky_action, or budget (a budget or a retry limit
    /// is used up). Decide routine implementation choices yourself.
    #[arg(long, value_name = "KIND")]
    kind: String,
    /// The question, on one line.
    #[arg(long, value_name = "TEXT")]
    title: String,
    /// Why the question matters.
    #[arg(long, value_name = "TEXT", conflicts_with = "context_file")]
    context: Option<String>,
    /// A file with the text of --context.
    #[arg(long, value_name = "FILE")]
    context_file: Option<PathBuf>,
    /// The affected bead.
    #[arg(long, value_name = "BEAD")]
    target: Option<String>,
    /// A bead that waits for the answer. bd ready does not show it
    /// until the operator answers. Give the flag again for each bead.
    #[arg(long, value_name = "BEAD")]
    blocks: Vec<String>,
    /// One option: `<id>=<text>` or `<id>=<text>::<consequence>`. Give
    /// two or more options.
    #[arg(long = "option", value_name = "ID=TEXT")]
    options: Vec<String>,
    /// The id of the option that you recommend.
    #[arg(long, value_name = "ID")]
    recommend: String,
    /// Why you recommend the option.
    #[arg(long, value_name = "TEXT")]
    rationale: String,
    /// The work that can continue without the answer.
    #[arg(long, value_name = "TEXT")]
    proceed: Option<String>,
    /// One evidence item: a file, a command or a result. Give the flag
    /// again for each item.
    #[arg(long, value_name = "TEXT")]
    evidence: Vec<String>,
    /// The key of the question. The default is the kind for a question
    /// with a target.
    #[arg(long, value_name = "KEY")]
    key: Option<String>,
    /// An opaque reference to the run that asks.
    #[arg(long, value_name = "REF")]
    run: Option<String>,
    /// An opaque reference to the session that asks. The default is
    /// the agent session that runs the command.
    #[arg(long, value_name = "REF")]
    session: Option<String>,
    /// An opaque token of your scope. `deliver` compares it.
    #[arg(long, value_name = "TOKEN")]
    scope: Option<String>,
    /// The decision record that this question replaces.
    #[arg(long, value_name = "ID")]
    supersedes: Option<String>,
    /// Write JSON.
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Subcommand)]
pub enum DecisionsCommand {
    /// List the decision records, and the agent sessions that wait for the
    /// operator at a dialog.
    List {
        /// The records to list.
        #[arg(long, value_enum, default_value_t)]
        state: StateFilter,
        /// List only the records of this bead.
        #[arg(long, value_name = "BEAD")]
        target: Option<String>,
        /// List only the records with this run reference.
        #[arg(long, value_name = "REF")]
        run: Option<String>,
        /// List only the records with this session reference.
        #[arg(long, value_name = "REF")]
        session: Option<String>,
        /// Write JSON instead of tables.
        #[arg(long)]
        json: bool,
    },
    /// Show one decision record with its options, its blocked beads and
    /// its answer.
    Show {
        /// The id of the decision record.
        id: String,
        /// Write JSON.
        #[arg(long)]
        json: bool,
    },
    /// Ask the operator a question. An agent or a coordinator runs this
    /// command. It is safe to repeat: one asker has one live question for
    /// one target and one key.
    Ask(Box<AskArgs>),
    /// Answer a decision record. Only the operator runs this command. The
    /// answer closes only the decision record.
    Answer {
        /// The id of the decision record.
        id: String,
        /// The id of the option that you choose.
        #[arg(long, value_name = "ID", required_unless_present = "text")]
        option: Option<String>,
        /// A free text answer.
        #[arg(long, value_name = "TEXT", conflicts_with = "option")]
        text: Option<String>,
        /// The reason.
        #[arg(long, value_name = "TEXT")]
        reason: Option<String>,
        /// Write JSON.
        #[arg(long)]
        json: bool,
    },
    /// Defer a decision record: you answer later. The record stays open
    /// and still blocks its beads. Only the operator runs this command.
    Defer {
        /// The id of the decision record.
        id: String,
        /// The reason.
        #[arg(long, value_name = "TEXT")]
        reason: Option<String>,
        /// Write JSON.
        #[arg(long)]
        json: bool,
    },
    /// End the deferral of a decision record. Only the operator runs this
    /// command.
    Resume {
        /// The id of the decision record.
        id: String,
        /// Write JSON.
        #[arg(long)]
        json: bool,
    },
    /// Refuse the proposal of a decision record. Only the operator runs
    /// this command.
    Reject {
        /// The id of the decision record.
        id: String,
        /// The reason.
        #[arg(long, value_name = "TEXT")]
        reason: String,
        /// Write JSON.
        #[arg(long)]
        json: bool,
    },
    /// Tell the asker that you do the work. bdm stops no session and
    /// changes no bead of the work. Only the operator runs this command.
    TakeOver {
        /// The id of the decision record.
        id: String,
        /// The reason.
        #[arg(long, value_name = "TEXT")]
        reason: Option<String>,
        /// Write JSON.
        #[arg(long)]
        json: bool,
    },
    /// Take the answer of a decision record, one time. The asker runs this
    /// command. bdm checks the receiver, the target and the scope again.
    /// Exit codes: 0 the answer, 3 a receiver took the answer before,
    /// 4 the answer is stale or is for a different receiver, 5 no answer
    /// yet.
    Deliver {
        /// The id of the decision record.
        id: String,
        /// Your run reference.
        #[arg(long, value_name = "REF")]
        run: Option<String>,
        /// Your session reference. The default is the agent session that
        /// runs the command.
        #[arg(long, value_name = "REF")]
        session: Option<String>,
        /// The token of your scope now.
        #[arg(long, value_name = "TOKEN")]
        scope: Option<String>,
        /// Write JSON.
        #[arg(long)]
        json: bool,
    },
    /// Close a question that no longer applies, without an answer.
    Withdraw {
        /// The id of the decision record.
        id: String,
        /// The reason.
        #[arg(long, value_name = "TEXT")]
        reason: Option<String>,
        /// Write JSON.
        #[arg(long)]
        json: bool,
    },
}

impl Default for DecisionsCommand {
    fn default() -> Self {
        Self::List {
            state: StateFilter::default(),
            target: None,
            run: None,
            session: None,
            json: false,
        }
    }
}

/// What the command knows about its caller and the agent sessions.
struct Env {
    /// The agent session that runs the command ([`find_caller`]).
    caller: Option<String>,
    /// Why `bdm` cannot look for the agent pane. `caller` then has only the
    /// value of `BDM_SESSION`, and nobody is the operator.
    unproven: Option<String>,
    /// The agent sessions. `None`: tmux is not available.
    sessions: Option<Vec<SessionView>>,
    /// The time of the command.
    now: DateTime<Utc>,
    /// The delegated runs of the workspace (ARCHITECTURE 8.21).
    runs: RunStore,
}

/// The texts and the exit code of a command.
#[derive(Debug, Default, PartialEq, Eq)]
struct Output {
    stdout: String,
    stderr: String,
    code: u8,
}

impl Output {
    fn text(stdout: String) -> Self {
        Self {
            stdout,
            ..Self::default()
        }
    }

    /// The JSON text of `value`. A control character or a hidden character
    /// of a string is an escape, so the terminal shows it and the value
    /// does not change.
    fn json(value: &impl Serialize) -> Self {
        match serde_json::to_string_pretty(value) {
            Ok(text) => Self::text(format!("{}\n", escape_json(&text))),
            Err(error) => Self::failed(format!("bdm cannot write the JSON output: {error}")),
        }
    }

    fn failed(message: impl AsRef<str>) -> Self {
        Self {
            stdout: String::new(),
            stderr: format!("bdm: {}\n", message.as_ref()),
            code: 1,
        }
    }

    /// The output without control characters and without the characters
    /// that a terminal does not show, for example a direction mark. A line
    /// end stays, and a tab becomes a space. The text of a bead and of its
    /// metadata is not trusted, and an error can contain it.
    fn printable(self) -> Self {
        Self {
            stdout: printable(&self.stdout),
            stderr: printable(&self.stderr),
            code: self.code,
        }
    }

    fn with_warnings(mut self, warnings: &[String]) -> Self {
        for warning in warnings {
            self.stderr.push_str(&format!("bdm: warning: {warning}\n"));
        }
        self
    }
}

/// Runs the command.
pub async fn run(ctx: &AppContext, command: DecisionsCommand) -> anyhow::Result<ExitCode> {
    // The record commands run `bd` also when the beads backend is `bd serve`.
    let bd = workspace_bd(&ctx.config, &ctx.workspace.path);
    let actor = bd_actor(&project_root_of(&ctx.workspace.path)).await;
    let decisions = Decisions::new(bd, actor);
    let sessions = match &ctx.runtime {
        Some(runtime) => {
            if let Err(error) = runtime.refresh().await {
                tracing::warn!(%error, "cannot refresh the agent sessions");
            }
            Some(runtime.sessions().borrow().to_vec())
        }
        None => None,
    };
    let found = match ctx.require_runtime() {
        Ok(runtime) => find_caller(runtime).await,
        Err(error) => Err(error.context(NO_CALLER)),
    };
    let (caller, unproven) = match found {
        Ok(caller) => (caller, None),
        Err(error) => (caller(), Some(format!("{error:#}"))),
    };
    let env = Env {
        caller,
        unproven,
        sessions,
        now: Utc::now(),
        runs: RunStore::for_workspace(&ctx.paths, &ctx.workspace.path),
    };
    let command = match read_context_file(command).await {
        Ok(command) => command,
        Err(message) => {
            eprintln!("bdm: {}", printable(&message));
            return Ok(ExitCode::FAILURE);
        }
    };
    let output = execute(&decisions, &env, command).await;
    print!("{}", output.stdout);
    eprint!("{}", output.stderr);
    Ok(ExitCode::from(output.code))
}

/// Puts the text of `--context-file` into the context of `ask`.
async fn read_context_file(mut command: DecisionsCommand) -> Result<DecisionsCommand, String> {
    if let DecisionsCommand::Ask(args) = &mut command
        && let Some(file) = args.context_file.take()
    {
        let error = |text: String| format!("cannot read the file {}: {text}", file.display());
        let size = tokio::fs::metadata(&file)
            .await
            .map_err(|e| error(e.to_string()))?
            .len();
        if size > CONTEXT_FILE_LIMIT {
            return Err(error(format!(
                "it has {size} bytes, and the limit is {CONTEXT_FILE_LIMIT}"
            )));
        }
        let text = tokio::fs::read_to_string(&file)
            .await
            .map_err(|e| error(e.to_string()))?;
        args.context = Some(text);
    }
    Ok(command)
}

/// Runs one command. No control character and no hidden character of a
/// bead goes to the terminal.
async fn execute<B: Backend>(
    decisions: &Decisions<B>,
    env: &Env,
    command: DecisionsCommand,
) -> Output {
    dispatch(decisions, env, command).await.printable()
}

async fn dispatch<B: Backend>(
    decisions: &Decisions<B>,
    env: &Env,
    command: DecisionsCommand,
) -> Output {
    match command {
        DecisionsCommand::List {
            state,
            target,
            run,
            session,
            json,
        } => {
            let filter = Filter {
                state,
                target,
                run,
                session,
            };
            list(decisions, env, &filter, json).await
        }
        DecisionsCommand::Show { id, json } => {
            let id = BeadId::new(id.trim());
            match decisions.inspect(&id).await {
                Ok(inspection) if json => Output::json(&JsonDecision::of(&inspection, env)),
                Ok(inspection) => Output::text(render_detail(&inspection, env)),
                Err(error) => error_output(&id, &error, json),
            }
        }
        DecisionsCommand::Ask(args) => {
            let AskArgs {
                kind,
                title,
                context,
                context_file: _,
                target,
                blocks,
                options,
                recommend,
                rationale,
                proceed,
                evidence,
                key,
                run,
                session,
                scope,
                supersedes,
                json,
            } = *args;
            let Some(kind) = Kind::parse(&kind) else {
                let kinds: Vec<&str> = Kind::ASKABLE.iter().map(|k| k.as_str()).collect();
                return Output::failed(format!(
                    "`{}` is not a kind. The kinds are: {}",
                    clean_line(&kind),
                    kinds.join(", ")
                ));
            };
            let options = match options.iter().map(|o| parse_option(o)).collect() {
                Ok(options) => options,
                Err(message) => return Output::failed(message),
            };
            let question = Question {
                kind,
                title,
                context: context.unwrap_or_default(),
                target: target.map(|id| BeadId::new(id.trim())),
                blocks: blocks.iter().map(|id| BeadId::new(id.trim())).collect(),
                options,
                recommended: recommend,
                rationale,
                proceed: proceed.unwrap_or_default(),
                evidence,
                key,
                run,
                session: session.or_else(|| env.caller.clone()),
                scope_token: scope,
                supersedes: supersedes.map(|id| BeadId::new(id.trim())),
            };
            ask(decisions, env, &question, json).await
        }
        DecisionsCommand::Answer {
            id,
            option,
            text,
            reason,
            json,
        } => {
            let choice = match (option, text) {
                (Some(option), _) => Choice::Option(option),
                (None, Some(text)) => Choice::Text(text),
                (None, None) => return Output::failed("give --option or --text"),
            };
            answer(
                decisions,
                env,
                "answer",
                &id,
                Reply { choice, reason },
                json,
            )
            .await
        }
        DecisionsCommand::Reject { id, reason, json } => {
            let reply = Reply {
                choice: Choice::Reject,
                reason: Some(reason),
            };
            answer(decisions, env, "reject", &id, reply, json).await
        }
        DecisionsCommand::TakeOver { id, reason, json } => {
            let reply = Reply {
                choice: Choice::TakeOver,
                reason,
            };
            answer(decisions, env, "take-over", &id, reply, json).await
        }
        DecisionsCommand::Defer { id, reason, json } => {
            if let Some(refused) = operator_only(env, "defer") {
                return refused;
            }
            let id = BeadId::new(id.trim());
            match decisions.defer(&id, reason.as_deref()).await {
                Ok(record) => {
                    let mut text = format!("Deferred the decision {id}. It stays open");
                    match blocked_ids(&record).as_str() {
                        "" => text.push_str(".\n"),
                        blocked => text.push_str(&format!(" and still blocks: {blocked}.\n")),
                    }
                    changed(decisions, env, &record, text, json).await
                }
                Err(error) => error_output(&id, &error, json),
            }
        }
        DecisionsCommand::Resume { id, json } => {
            if let Some(refused) = operator_only(env, "resume") {
                return refused;
            }
            let id = BeadId::new(id.trim());
            match decisions.resume(&id).await {
                Ok(record) => {
                    let text = format!("The decision {id} is open again.\n");
                    changed(decisions, env, &record, text, json).await
                }
                Err(error) => error_output(&id, &error, json),
            }
        }
        DecisionsCommand::Deliver {
            id,
            run,
            session,
            scope,
            json,
        } => {
            let id = BeadId::new(id.trim());
            let session = session.or_else(|| env.caller.clone());
            let started_at = session
                .as_deref()
                .and_then(|name| find_session(env, name))
                .map(|view| view.session.created_at);
            let receiver = Receiver {
                session,
                run,
                scope_token: scope,
                started_at,
            };
            match decisions.deliver(&id, &receiver).await {
                Ok(record) => {
                    let text = render_delivery(&record);
                    changed(decisions, env, &record, text, json).await
                }
                Err(error) => error_output(&id, &error, json),
            }
        }
        DecisionsCommand::Withdraw { id, reason, json } => {
            let id = BeadId::new(id.trim());
            match decisions.withdraw(&id, reason.as_deref()).await {
                Ok(record) => {
                    let text = format!("Withdrew the decision {id}.\n");
                    changed(decisions, env, &record, text, json).await
                }
                Err(error) => error_output(&id, &error, json),
            }
        }
    }
}

/// One option of `bdm decisions ask`: `<id>=<text>` or
/// `<id>=<text>::<consequence>`.
fn parse_option(text: &str) -> Result<DecisionOption, String> {
    let Some((id, rest)) = text.split_once('=') else {
        return Err(format!(
            "`{}` is not an option. Write `<id>=<text>` or `<id>=<text>::<consequence>`",
            clean_line(text)
        ));
    };
    let (label, consequence) = match rest.split_once("::") {
        Some((label, consequence)) => (label, Some(consequence.trim().to_owned())),
        None => (rest, None),
    };
    Ok(DecisionOption {
        id: id.trim().to_owned(),
        label: label.trim().to_owned(),
        consequence: consequence.filter(|c| !c.is_empty()),
    })
}

/// Refuses an operator command in an agent session, and when `bdm` cannot find
/// its caller. This is a guard against a mistake of an agent, not a security
/// limit.
fn operator_only(env: &Env, command: &str) -> Option<Output> {
    let Some(caller) = env.caller.as_deref() else {
        let reason = env.unproven.as_deref()?;
        return Some(Output::failed(format!(
            "only the operator answers a decision. `bdm decisions {command}` changed nothing: \
             {reason}"
        )));
    };
    Some(Output::failed(format!(
        "only the operator answers a decision. `bdm decisions {command}` does not run in the agent session {}",
        clean_line(caller)
    )))
}

async fn ask<B: Backend>(
    decisions: &Decisions<B>,
    env: &Env,
    question: &Question,
    json: bool,
) -> Output {
    let asked = match decisions.ask(question).await {
        Ok(asked) => asked,
        Err(error) => return failure(&error),
    };
    let record = &asked.record;
    let id = &record.id;
    refer_to_run(env, record).await;
    let output = if json {
        let inspection = inspect(decisions, record).await;
        Output::json(&JsonAsked {
            id: id.as_str(),
            created: asked.created,
            decision: JsonDecision::of(&inspection, env),
        })
    } else {
        let mut text = if asked.created {
            format!("Asked the operator: decision {id}.\n")
        } else {
            format!(
                "The decision {id} has this question already. Its state is {}.\n",
                record.state()
            )
        };
        match blocked_ids(record).as_str() {
            "" => {}
            blocked => text.push_str(&format!("It blocks: {blocked}.\n")),
        }
        text.push_str(&format!(
            "Take the answer with: bdm decisions deliver {id}\n"
        ));
        Output::text(text)
    };
    output.with_warnings(&asked.warnings)
}

/// Adds the record to the delegated run that asked. A question of another
/// asker changes nothing. The question is in Beads, so an error is not an
/// error of the command: the sandbox of a worker can refuse the write.
async fn refer_to_run(env: &Env, record: &Record) {
    let (run, session) = (record.data.run.as_deref(), record.data.session.as_deref());
    if run.is_none() && session.is_none() {
        return;
    }
    let question = DecisionRef {
        record: record.id.to_string(),
        bead: record.data.target.as_ref().map(ToString::to_string),
        asked_at: record.created_at,
    };
    let stored = env
        .runs
        .refer_decision_async(run, session, question, env.now);
    if let Err(error) = stored.await {
        tracing::warn!(record = %record.id, %error, "cannot add the question to its delegated run");
    }
}

async fn answer<B: Backend>(
    decisions: &Decisions<B>,
    env: &Env,
    command: &str,
    id: &str,
    reply: Reply,
    json: bool,
) -> Output {
    if let Some(refused) = operator_only(env, command) {
        return refused;
    }
    let id = BeadId::new(id.trim());
    let answered = match decisions.answer(&id, &reply).await {
        Ok(answered) => answered,
        Err(error) => return error_output(&id, &error, json),
    };
    let record = &answered.record;
    let summary = record
        .answer()
        .map(|a| a.summary(&record.data.options))
        .unwrap_or_default();
    let mut text = format!("Answered the decision {id}: {}.\n", one_line(&summary));
    match blocked_ids(record).as_str() {
        "" => {}
        blocked => text.push_str(&format!("These beads do not wait for it now: {blocked}.\n")),
    }
    if let (DeliveryState::Pending, Some(receiver)) = (record.delivery(), record.receiver()) {
        text.push_str(&format!(
            "{} takes the answer with: bdm decisions deliver {id}\n",
            clean_line(receiver)
        ));
    }
    changed(decisions, env, record, text, json)
        .await
        .with_warnings(&answered.warnings)
}

/// The output of a command that changed a record: the text, or the record
/// as JSON.
async fn changed<B: Backend>(
    decisions: &Decisions<B>,
    env: &Env,
    record: &Record,
    text: String,
    json: bool,
) -> Output {
    if !json {
        return Output::text(text);
    }
    let inspection = inspect(decisions, record).await;
    Output::json(&JsonDecision::of(&inspection, env))
}

/// The record with its target and its blocked beads. When the read fails,
/// the result has the record only.
async fn inspect<B: Backend>(decisions: &Decisions<B>, record: &Record) -> Inspection {
    let found = decisions.inspect_all(vec![record.clone()]).await;
    let first = found.ok().and_then(|mut list| list.pop());
    first.unwrap_or_else(|| Inspection {
        record: record.clone(),
        target: None,
        blocked: Vec::new(),
        flags: Vec::new(),
        response: None,
    })
}

fn blocked_ids(record: &Record) -> String {
    let ids: Vec<&str> = record.data.blocked.iter().map(BeadId::as_str).collect();
    ids.join(", ")
}

/// The output of an error that has no exit code of its own.
fn failure(error: &DecisionError) -> Output {
    Output::failed(error.to_string())
}

/// The output of an error. A second answer, a second delivery, a stale
/// answer and a record without an answer have their own exit codes, and
/// `--json` gives them as an object.
fn error_output(id: &BeadId, error: &DecisionError, json: bool) -> Output {
    let code = match error.class() {
        ErrorClass::Done => DONE_CODE,
        ErrorClass::Stale => STALE_CODE,
        ErrorClass::NotAnswered => NOT_ANSWERED_CODE,
        ErrorClass::Failed => return failure(error),
    };
    let mut output = Output::failed(error.to_string());
    output.code = code;
    if json {
        let name = match error {
            DecisionError::AlreadyAnswered { .. } => "already_answered",
            DecisionError::AlreadyDelivered { .. } => "already_delivered",
            DecisionError::Closed { .. } => "closed",
            DecisionError::Stale { .. } => "stale",
            DecisionError::WrongReceiver { .. } => "wrong_receiver",
            DecisionError::NotAnswered { .. } => "not_answered",
            DecisionError::Beads(_)
            | DecisionError::NotARecord(_)
            | DecisionError::Invalid(_)
            | DecisionError::Conflict(_) => "failed",
        };
        let body = JsonError {
            id: id.as_str(),
            error: name,
            message: error.to_string(),
        };
        output.stdout = Output::json(&body).stdout;
    }
    output
}

struct Filter {
    state: StateFilter,
    target: Option<String>,
    run: Option<String>,
    session: Option<String>,
}

impl Filter {
    fn accepts(&self, record: &Record, now: DateTime<Utc>) -> bool {
        let state = record.state();
        let by_state = match self.state {
            StateFilter::All => true,
            StateFilter::Open => state == State::Open,
            StateFilter::Deferred => state == State::Deferred,
            StateFilter::Answered => state == State::Answered,
            StateFilter::Closed => state == State::Closed,
            StateFilter::Current => record.is_current(now),
        };
        let same = |wanted: &Option<String>, value: Option<&str>| {
            wanted.as_deref().is_none_or(|w| value == Some(w.trim()))
        };
        by_state
            && same(
                &self.target,
                record.data.target.as_ref().map(BeadId::as_str),
            )
            && same(&self.run, record.data.run.as_deref())
            && same(&self.session, record.data.session.as_deref())
    }

    /// The list shows the sessions that wait for the operator only with
    /// the records that wait for the operator: the default, `open` and
    /// `all`, without a reference. A session at a dialog is not deferred,
    /// answered or closed, and a reference selects records.
    fn shows_sessions(&self) -> bool {
        matches!(
            self.state,
            StateFilter::Current | StateFilter::Open | StateFilter::All
        ) && !self.has_reference()
    }

    /// The filter names a target, a run or a session.
    fn has_reference(&self) -> bool {
        self.target.is_some() || self.run.is_some() || self.session.is_some()
    }
}

async fn list<B: Backend>(
    decisions: &Decisions<B>,
    env: &Env,
    filter: &Filter,
    json: bool,
) -> Output {
    let records = match decisions.list().await {
        Ok(records) => records,
        Err(error) => return failure(&error),
    };
    let records: Vec<Record> = records
        .into_iter()
        .filter(|record| filter.accepts(record, env.now))
        .collect();
    let mut inspections = match decisions.inspect_all(records).await {
        Ok(inspections) => inspections,
        Err(error) => return failure(&error),
    };
    inspections.sort_by_key(|inspection| inspection.record.list_order());
    let waiting: Option<Vec<&SessionView>> = match (&env.sessions, filter.shows_sessions()) {
        (Some(sessions), true) => Some(sessions::waiting(sessions)),
        _ => None,
    };
    if json {
        return Output::json(&JsonList {
            decisions: inspections
                .iter()
                .map(|inspection| JsonDecision::of(inspection, env))
                .collect(),
            waiting_sessions: waiting.map(|sessions| {
                let rows = sessions.iter().map(|view| JsonWaiting::of(view, env.now));
                rows.collect()
            }),
        });
    }
    Output::text(render_list(&inspections, waiting.as_deref(), env, filter))
}

/// A short age: `45s`, `12m`, `3h` or `2d`.
fn age(from: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let seconds = (now - from).num_seconds().max(0);
    match seconds {
        0..60 => format!("{seconds}s"),
        60..3600 => format!("{}m", seconds / 60),
        3600..86_400 => format!("{}h", seconds / 3600),
        _ => format!("{}d", seconds / 86_400),
    }
}

fn time(at: DateTime<Utc>) -> String {
    at.format("%Y-%m-%d %H:%M UTC").to_string()
}

fn cell(text: Option<&str>) -> String {
    match text.map(clean_line) {
        Some(text) if !text.is_empty() => text,
        _ => NONE_CELL.to_owned(),
    }
}

fn find_session<'a>(env: &'a Env, name: &str) -> Option<&'a SessionView> {
    let sessions = env.sessions.as_deref()?;
    sessions.iter().find(|view| view.session.name == name)
}

/// The agent session that a record names, when `bdm` has a session with
/// that name. `replaced`: the session started after the question, so it is
/// not the session that asked.
struct SessionLink<'a> {
    view: &'a SessionView,
    replaced: bool,
}

fn session_link<'a>(record: &Record, env: &'a Env) -> Option<SessionLink<'a>> {
    let view = find_session(env, record.data.session.as_deref()?)?;
    Some(SessionLink {
        view,
        replaced: !record.can_be_asker(view.session.created_at),
    })
}

/// The flags of a record as one text.
fn flag_text(inspection: &Inspection, env: &Env) -> String {
    let mut flags: Vec<&str> = inspection.flags.iter().map(|flag| flag.text()).collect();
    if inspection.record.is_live()
        && session_link(&inspection.record, env).is_some_and(|link| link.replaced)
    {
        flags.push("a newer session has the name of the session that asked");
    }
    flags.join("; ")
}

fn kind_cell(record: &Record) -> String {
    record.data.kind.map_or(NONE_CELL, Kind::label).to_owned()
}

fn target_cell(record: &Record) -> String {
    cell(record.data.target.as_ref().map(BeadId::as_str))
}

fn delivery_cell(record: &Record) -> String {
    let to = record
        .data
        .delivery
        .as_ref()
        .map(|d| d.to.as_str())
        .or(record.assignee.as_deref())
        .or(record.receiver());
    match (record.delivery(), to) {
        (DeliveryState::None, _) => NONE_CELL.to_owned(),
        (state, Some(to)) => format!("{} ({})", state.as_str(), clean_line(to)),
        (state, None) => state.as_str().to_owned(),
    }
}

fn render_list(
    inspections: &[Inspection],
    waiting: Option<&[&SessionView]>,
    env: &Env,
    filter: &Filter,
) -> String {
    let mut out = String::new();
    let mut section = |title: &str, table: Vec<Vec<String>>| {
        if table.len() < 2 {
            return;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&format!("{title} ({})\n", table.len() - 1));
        out.push_str(&aligned(&table));
    };
    let header =
        |cells: &[&str]| -> Vec<String> { cells.iter().map(|c| (*c).to_owned()).collect() };
    let of_state = |state: State| {
        inspections
            .iter()
            .filter(move |i| i.record.state() == state)
    };

    for (state, title) in [(State::Open, "Open"), (State::Deferred, "Deferred")] {
        let mut table = vec![header(&[
            "ID", "KIND", "TARGET", "AGE", "BLOCKS", "FLAGS", "QUESTION",
        ])];
        for inspection in of_state(state) {
            let record = &inspection.record;
            table.push(vec![
                record.id.to_string(),
                kind_cell(record),
                target_cell(record),
                age(record.created_at, env.now),
                record.data.blocked.len().to_string(),
                cell(Some(&flag_text(inspection, env))),
                clean_line(&record.title),
            ]);
        }
        section(title, table);
    }

    let mut table = vec![header(&[
        "ID", "TARGET", "AGE", "ANSWER", "DELIVERY", "FLAGS", "QUESTION",
    ])];
    for inspection in of_state(State::Answered) {
        let record = &inspection.record;
        let answer = record.answer();
        let summary = answer.as_ref().map(|a| a.summary(&record.data.options));
        let at = answer.map_or(record.updated_at, |a| a.at);
        table.push(vec![
            record.id.to_string(),
            target_cell(record),
            age(at, env.now),
            cell(summary.as_deref().map(one_line).as_deref()),
            delivery_cell(record),
            cell(Some(&flag_text(inspection, env))),
            clean_line(&record.title),
        ]);
    }
    section("Answered", table);

    let mut table = vec![header(&["ID", "TARGET", "AGE", "CLOSED", "QUESTION"])];
    for inspection in of_state(State::Closed) {
        let record = &inspection.record;
        let closure = record.data.closure.as_ref();
        table.push(vec![
            record.id.to_string(),
            target_cell(record),
            age(closure.map_or(record.updated_at, |c| c.at), env.now),
            closure.map_or(NONE_CELL.to_owned(), |c| c.outcome.to_string()),
            clean_line(&record.title),
        ]);
    }
    section("Closed without an answer", table);

    if let Some(waiting) = waiting.filter(|w| !w.is_empty()) {
        let mut table = vec![header(&["SESSION", "BEAD", "WAITS", "OPEN WITH"])];
        for view in waiting {
            table.push(vec![
                clean_line(&view.session.name),
                cell(Some(&view.session.bead_id)),
                age(view.last_activity, env.now),
                format!("bdm attach {}", clean_line(&view.session.name)),
            ]);
        }
        section("Sessions that wait for the operator", table);
        out.push_str(
            "A session in this list shows a dialog. Only the operator answers a dialog, in the session.\n",
        );
    }

    if out.is_empty() {
        let text = match (filter.state, filter.has_reference()) {
            (StateFilter::Current, false) => "No decision waits for the operator.\n",
            (StateFilter::All, false) => "No decision records.\n",
            _ => "No decision record matches the filter.\n",
        };
        return text.to_owned();
    }
    out
}

fn status_cell(status: Option<BeadStatus>) -> &'static str {
    status.map_or("not found", BeadStatus::as_str)
}

fn render_detail(inspection: &Inspection, env: &Env) -> String {
    let record = &inspection.record;
    let data = &record.data;
    let mut out = format!("{}  {}\n", record.id, clean_line(&record.title));
    let mut line = |name: &str, value: String| out.push_str(&format!("{name}: {value}\n"));

    line(
        "State",
        format!("{}, asked {}", record.state(), time(record.created_at)),
    );
    if let Some(kind) = data.kind {
        line("Kind", kind.label().to_owned());
    }
    if let Some(target) = &data.target {
        let bead = inspection.target.as_ref();
        line(
            "Target",
            format!(
                "{target} [{}] {}",
                status_cell(bead.map(|b| b.status)),
                bead.map(|b| clean_line(&b.title)).unwrap_or_default()
            )
            .trim_end()
            .to_owned(),
        );
    }
    if let Some(session) = &data.session {
        let state = match session_link(record, env) {
            Some(link) if link.replaced => " (a newer session has this name)".to_owned(),
            Some(link) => format!(
                " [{}], open with: bdm attach {}",
                link.view.status.label().to_lowercase(),
                clean_line(session)
            ),
            None => String::new(),
        };
        line("Session", format!("{}{state}", clean_line(session)));
    }
    if let Some(run) = &data.run {
        line("Run", clean_line(run));
    }
    match flag_text(inspection, env).as_str() {
        "" => {}
        flags => line("Flags", flags.to_owned()),
    }
    if let Some(error) = &record.data_error {
        line("Problem", clean_line(error));
    }

    let body = match (&data.context, data.v) {
        (Some(context), _) => Some(clean_block(context)),
        // A record that was made with bd only has its text in the description.
        (None, 0) => record.description.as_deref().map(clean_block),
        (None, _) => None,
    };
    if let Some(body) = body.filter(|b| !b.is_empty()) {
        out.push_str(&format!("\n{body}\n"));
    }

    if !data.options.is_empty() {
        out.push_str("\nOptions:\n");
        let width = data.options.iter().map(|o| o.id.len()).max().unwrap_or(0);
        for option in &data.options {
            let mark = match data.recommended.as_deref() == Some(option.id.as_str()) {
                true => " (recommended)",
                false => "",
            };
            out.push_str(&format!(
                "  {:<width$}  {}{mark}\n",
                clean_line(&option.id),
                clean_line(&option.label)
            ));
            if let Some(consequence) = &option.consequence {
                out.push_str(&format!(
                    "  {:<width$}  Consequence: {}\n",
                    "",
                    clean_line(consequence)
                ));
            }
        }
    }
    if let Some(rationale) = &data.rationale {
        let recommended = data.recommended.as_deref().unwrap_or_default();
        out.push_str(&format!(
            "Recommendation: {}. {}\n",
            clean_line(recommended),
            clean_block(rationale)
        ));
    }
    if !inspection.blocked.is_empty() {
        // A record that is closed blocks no bead.
        out.push_str(match record.status {
            BeadStatus::Closed => "\nWork that waited for this decision:\n",
            _ => "\nBlocked work:\n",
        });
        for bead in &inspection.blocked {
            let title = bead.title.as_deref().map(clean_line).unwrap_or_default();
            let row = format!("  {} [{}] {title}", bead.id, status_cell(bead.status));
            out.push_str(row.trim_end());
            out.push('\n');
        }
    }
    if let Some(proceed) = &data.proceed {
        out.push_str(&format!(
            "Work that can continue: {}\n",
            clean_block(proceed)
        ));
    }
    if !data.evidence.is_empty() {
        out.push_str("\nEvidence:\n");
        for item in &data.evidence {
            out.push_str(&format!("  - {}\n", clean_line(item)));
        }
    }

    let mut tail = String::new();
    if let Some(deferral) = &data.deferred {
        tail.push_str(&format!(
            "Deferred: {} by {}{}\n",
            time(deferral.at),
            cell(Some(&deferral.by)),
            reason_text(deferral.reason.as_deref())
        ));
    }
    if let Some(answer) = record.answer() {
        tail.push_str(&format!(
            "Answer: {} ({}, {})\n",
            clean_line(&answer.summary(&data.options)),
            cell(Some(&answer.by)),
            time(answer.at)
        ));
        if let Some(text) = answer.text.as_deref().filter(|t| t.contains('\n')) {
            tail.push_str(&format!("{}\n", clean_block(text)));
        }
        if let Some(reason) = &answer.reason {
            tail.push_str(&format!("Reason: {}\n", clean_block(reason)));
        }
        if let Some(response) = &inspection.response {
            tail.push_str(&format!("Last comment: {}\n", clean_block(response)));
        }
        let delivery = match (&data.delivery, record.delivery()) {
            (Some(delivery), DeliveryState::Stale) => Some(format!(
                "stale, not delivered ({})",
                delivery.reason.map(|r| r.to_string()).unwrap_or_default()
            )),
            (Some(delivery), _) => Some(format!(
                "delivered to {} at {}",
                clean_line(&delivery.to),
                time(delivery.at)
            )),
            (None, DeliveryState::Pending) => Some(format!(
                "pending: {} takes the answer with `bdm decisions deliver {}`",
                cell(record.receiver()),
                record.id
            )),
            (None, DeliveryState::Delivered) => {
                Some(format!("taken by {}", cell(record.assignee.as_deref())))
            }
            (None, _) => None,
        };
        if let Some(delivery) = delivery {
            tail.push_str(&format!("Delivery: {delivery}\n"));
        }
    }
    if let Some(closure) = &data.closure {
        let other = closure.superseded_by.as_ref();
        tail.push_str(&format!(
            "Closed: {} at {} by {}{}{}\n",
            closure.outcome,
            time(closure.at),
            cell(Some(&closure.by)),
            other.map(|id| format!(", see {id}")).unwrap_or_default(),
            reason_text(closure.reason.as_deref())
        ));
    }
    if !tail.is_empty() {
        out.push('\n');
        out.push_str(&tail);
    }
    if matches!(record.state(), State::Open | State::Deferred) {
        out.push_str(&format!(
            "\nAnswer with: bdm decisions answer {} --option <id> (or --text <text>)\n",
            record.id
        ));
    }
    out
}

fn reason_text(reason: Option<&str>) -> String {
    match reason {
        Some(reason) => format!(". Reason: {}", clean_block(reason)),
        None => String::new(),
    }
}

/// The text of a delivery for the asker: the answer, and what the asker
/// must do after a rejection or a take-over.
fn render_delivery(record: &Record) -> String {
    let mut out = format!("Decision {}: {}\n", record.id, clean_line(&record.title));
    let Some(answer) = record.answer() else {
        return out;
    };
    out.push_str(&format!(
        "Answer: {}\n",
        clean_line(&answer.summary(&record.data.options))
    ));
    if let Some(text) = answer.text.as_deref().filter(|t| t.contains('\n')) {
        out.push_str(&format!("{}\n", clean_block(text)));
    }
    if let Some(reason) = &answer.reason {
        out.push_str(&format!("Reason: {}\n", clean_block(reason)));
    }
    match answer.resolution {
        Resolution::Rejected => {
            out.push_str("The operator refused the proposal. Do not do it.\n");
        }
        Resolution::TakenOver => {
            let target = record.data.target.as_ref().map(BeadId::as_str);
            out.push_str(&format!(
                "The operator does the work. Stop your work on {}.\n",
                target.unwrap_or("this question")
            ));
        }
        Resolution::External => {
            out.push_str(&format!(
                "The record was closed without bdm. Read its comments: bd comments {}\n",
                record.id
            ));
        }
        Resolution::Option | Resolution::Text | Resolution::Other => {}
    }
    out
}

#[derive(Debug, Serialize)]
struct JsonError<'a> {
    id: &'a str,
    error: &'static str,
    message: String,
}

#[derive(Debug, Serialize)]
struct JsonAsked<'a> {
    id: &'a str,
    created: bool,
    decision: JsonDecision,
}

#[derive(Debug, Serialize)]
struct JsonList {
    decisions: Vec<JsonDecision>,
    /// `null`: the list has a filter, or tmux is not available.
    waiting_sessions: Option<Vec<JsonWaiting>>,
}

/// One session that shows a dialog. It is a link, not a record.
#[derive(Debug, Serialize)]
struct JsonWaiting {
    session: String,
    bead_id: Option<String>,
    waits_secs: i64,
    attach: String,
}

impl JsonWaiting {
    fn of(view: &SessionView, now: DateTime<Utc>) -> Self {
        let name = clean_line(&view.session.name);
        Self {
            bead_id: Some(view.session.bead_id.clone()).filter(|id| !id.is_empty()),
            waits_secs: (now - view.last_activity).num_seconds().max(0),
            attach: format!("bdm attach {name}"),
            session: name,
        }
    }
}

#[derive(Debug, Serialize)]
struct JsonBead {
    id: String,
    title: Option<String>,
    /// `null`: bd does not know the bead.
    status: Option<&'static str>,
}

#[derive(Debug, Serialize)]
struct JsonSession {
    name: String,
    /// The status of the bdm agent session with this name. `null`: bdm has
    /// no session with this name, or tmux is not available.
    status: Option<String>,
    /// True: the session started after the question, so it did not ask.
    replaced: bool,
}

#[derive(Debug, Serialize)]
struct JsonAnswer {
    #[serde(flatten)]
    answer: Answer,
    summary: String,
}

#[derive(Debug, Serialize)]
struct JsonDelivery {
    state: &'static str,
    to: Option<String>,
    at: Option<DateTime<Utc>>,
    reason: Option<String>,
}

/// One record in the JSON output. A missing value is `null`.
#[derive(Debug, Serialize)]
struct JsonDecision {
    id: String,
    title: String,
    state: &'static str,
    kind: Option<&'static str>,
    key: Option<String>,
    priority: u8,
    target: Option<JsonBead>,
    run: Option<String>,
    session: Option<JsonSession>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    context: Option<String>,
    options: Vec<DecisionOption>,
    recommended: Option<String>,
    rationale: Option<String>,
    blocked: Vec<JsonBead>,
    proceed: Option<String>,
    evidence: Vec<String>,
    flags: Vec<&'static str>,
    deferred: Option<Deferral>,
    answer: Option<JsonAnswer>,
    delivery: JsonDelivery,
    closure: Option<Closure>,
    supersedes: Option<String>,
    /// The last comment of a record that was closed without bdm.
    response: Option<String>,
    /// The description of a record that was made with bd only.
    description: Option<String>,
    data_error: Option<String>,
}

impl JsonDecision {
    fn of(inspection: &Inspection, env: &Env) -> Self {
        let record = &inspection.record;
        let data = &record.data;
        let link = session_link(record, env);
        let mut flags: Vec<&'static str> = inspection.flags.iter().map(|f| f.as_str()).collect();
        if record.is_live() && link.as_ref().is_some_and(|l| l.replaced) {
            flags.push("session_replaced");
        }
        let delivery = data.delivery.as_ref();
        Self {
            id: record.id.to_string(),
            title: clean_line(&record.title),
            state: record.state().as_str(),
            kind: data.kind.map(Kind::as_str),
            key: data.key.clone(),
            priority: record.priority,
            target: data.target.as_ref().map(|id| {
                let bead = inspection.target.as_ref();
                JsonBead {
                    id: id.to_string(),
                    title: bead.map(|b| clean_line(&b.title)),
                    status: bead.map(|b| b.status.as_str()),
                }
            }),
            run: data.run.clone(),
            session: data.session.as_ref().map(|name| JsonSession {
                name: clean_line(name),
                status: link.as_ref().map(|l| l.view.status.label().to_lowercase()),
                replaced: link.as_ref().is_some_and(|l| l.replaced),
            }),
            created_at: record.created_at,
            updated_at: record.updated_at,
            context: data.context.as_deref().map(clean_block),
            options: data.options.clone(),
            recommended: data.recommended.clone(),
            rationale: data.rationale.clone(),
            blocked: inspection
                .blocked
                .iter()
                .map(|bead| JsonBead {
                    id: bead.id.to_string(),
                    title: bead.title.as_deref().map(clean_line),
                    status: bead.status.map(BeadStatus::as_str),
                })
                .collect(),
            proceed: data.proceed.clone(),
            evidence: data.evidence.clone(),
            flags,
            deferred: data.deferred.clone(),
            answer: record.answer().map(|answer| JsonAnswer {
                summary: clean_line(&answer.summary(&data.options)),
                answer,
            }),
            delivery: JsonDelivery {
                state: record.delivery().as_str(),
                to: delivery
                    .map(|d| d.to.clone())
                    .or_else(|| record.assignee.clone())
                    .filter(|_| record.state() == State::Answered),
                at: delivery.map(|d| d.at),
                reason: delivery.and_then(|d| d.reason).map(|r| r.to_string()),
            },
            closure: data.closure.clone(),
            supersedes: data.supersedes.as_ref().map(BeadId::to_string),
            response: inspection.response.clone(),
            description: match data.v {
                0 => record.description.as_deref().map(clean_block),
                _ => None,
            },
            data_error: record.data_error.clone(),
        }
    }
}

#[cfg(test)]
mod tests;

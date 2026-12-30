//! `bdm queue`: the beads to start next (ARCHITECTURE 8.30). The operator and
//! the project sessions share the list. No command here starts an agent: the TUI
//! does it ([`crate::queue_starter`]).

use std::process::ExitCode;

use anyhow::Context as _;
use beadmux_beads::{Bead, BeadId};
use beadmux_core::agent::root_lock::check_operator;
use beadmux_core::decisions::{clean_line, escape_json};
use beadmux_core::delegate::StepCaller;
use beadmux_core::queue::{
    self, Adder, ConfirmedStage, QueueEntry, QueueRecord, QueueStore, WaitReason, all_reasons,
};
use beadmux_core::runtime::{Runtime, StartOptions};
use beadmux_core::slots::Full;
use beadmux_core::usage::Feature;
use chrono::{DateTime, Utc};
use clap::Subcommand;
use serde::Serialize;

use super::agent::{caller, with_promotion};
use super::ls::aligned;
use crate::context::AppContext;
use crate::delegate::Delegation;

/// The commands of `bdm queue`.
#[derive(Debug, Subcommand)]
pub enum QueueCommand {
    /// List the queue, the next bead first, with the reasons why each bead
    /// waits.
    List {
        /// Write JSON instead of a table.
        #[arg(long)]
        json: bool,
    },
    /// Add a bead at the end of the queue. On a terminal, bdm asks the
    /// operator to confirm the promotion stage of the bead. The entry of a
    /// project session waits for the approval of the operator. Other agent
    /// sessions cannot add a bead.
    Add {
        /// The bead id. The bead can be blocked.
        bead: String,
        /// The agent id, for example codex. The default is the setting
        /// agent.default at the start of the agent.
        #[arg(long, value_name = "ID")]
        agent: Option<String>,
    },
    /// Move a bead to another position. Only the operator can do this.
    Move {
        /// The bead id.
        bead: String,
        /// The new position. 1 is the next bead. A position after the end is
        /// the end.
        #[arg(value_parser = clap::value_parser!(u32).range(1..))]
        position: u32,
    },
    /// Remove a bead from the queue. An agent session can remove only a bead
    /// that it added.
    #[command(visible_alias = "rm")]
    Remove {
        /// The bead id.
        bead: String,
    },
    /// Approve entries of agent sessions. On a terminal, bdm asks for the
    /// promotion stage of each bead. Only the operator can do this.
    Approve {
        /// The bead ids.
        #[arg(required = true, value_name = "BEAD")]
        beads: Vec<String>,
    },
    /// Pause the queue. Only the operator can do this.
    Pause,
    /// Continue a paused queue. Only the operator can do this.
    Resume,
}

/// Runs the command.
pub async fn run(ctx: &AppContext, command: QueueCommand) -> anyhow::Result<ExitCode> {
    let store = QueueStore::for_workspace(&ctx.paths, &ctx.workspace.path);
    match command {
        QueueCommand::List { json } => list(ctx, &store, json).await?,
        QueueCommand::Add { bead, agent } => add(ctx, &store, bead, agent).await?,
        QueueCommand::Move { bead, position } => {
            let caller = caller_of(ctx, queue::MOVE).await?;
            let index = usize::try_from(position)?;
            let id = bead.clone();
            let position = store.run(move |s| s.move_to(&caller, &id, index)).await?;
            println!("Moved {bead} to position {position}.");
        }
        QueueCommand::Remove { bead } => {
            let caller = caller_of(ctx, "remove a bead from the queue").await?;
            let id = bead.clone();
            store.run(move |s| s.remove(&caller, &id)).await?;
            println!("Removed {bead} from the queue.");
        }
        QueueCommand::Approve { beads } => return approve_all(ctx, &store, &beads).await,
        QueueCommand::Pause => {
            let caller = caller_of(ctx, queue::PAUSE).await?;
            let changed = store.run(move |s| s.set_paused(&caller, true)).await?;
            if changed {
                ctx.usage.record(Feature::QueuePause);
            }
            println!("The queue {} paused.", if changed { "is" } else { "was" });
        }
        QueueCommand::Resume => {
            let caller = caller_of(ctx, queue::RESUME).await?;
            let changed = store.run(move |s| s.set_paused(&caller, false)).await?;
            if changed {
                ctx.usage.record(Feature::QueueResume);
            }
            let text = if changed {
                "continues"
            } else {
                "was not paused"
            };
            println!("The queue {text}.");
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// The caller of a change of the queue, with the rule of `bdm delegate`
/// ([`Delegation::caller_of`]). `what` names the change.
///
/// Without the runtime, `bdm` cannot look for the agent pane, for example
/// when it cannot read the session records. Then nobody is proven to be the
/// operator, and the command stops.
async fn caller_of(ctx: &AppContext, what: &'static str) -> anyhow::Result<StepCaller> {
    ctx.require_runtime()
        .context("cannot find the caller of this command")?;
    let caller = Delegation::of(ctx, caller()).caller_of(None).await?;
    if caller == StepCaller::Operator {
        check_operator(&ctx.project_root, None, what).await?;
    }
    Ok(caller)
}

async fn add(
    ctx: &AppContext,
    store: &QueueStore,
    id: String,
    agent: Option<String>,
) -> anyhow::Result<()> {
    let caller = caller_of(ctx, "add a bead to the queue").await?;
    let runtime = ctx.require_runtime()?;
    let record = match &caller {
        StepCaller::Session(session) => runtime.find_session(&session.name),
        _ => None,
    };
    let added_by = Adder::of(&caller, record.as_ref().map(|view| &view.session))?;
    if agent.is_some() {
        runtime.check_bead_start(agent.as_deref(), None, None)?;
    }
    let bead_id = BeadId::from(id.as_str());
    let found = ctx.beads.list_some(std::slice::from_ref(&bead_id)).await;
    let found = found.with_context(|| format!("cannot read the bead {id}"))?;
    let bead = found.iter().find(|bead| bead.id == bead_id);
    queue::check_bead(&id, bead, live_session(runtime, &id).as_deref())?;
    // Before the question. The store checks it again with its lock.
    store.run(QueueStore::load).await?.check_new(&id)?;

    let waits = added_by != Adder::Operator;
    let confirmed = confirm_stage(ctx, runtime, &bead_id, &caller).await;
    let bead = id.clone();
    let position = store
        .run(move |s| s.add(added_by, &bead, agent, confirmed, Utc::now()))
        .await?;
    println!("Added {id} to the queue at position {position}.");
    if waits {
        println!("It waits for the approval of the operator: bdm queue approve {id}");
    }
    Ok(())
}

/// Approves each entry with its own question. An entry that bdm cannot approve
/// does not stop the others.
async fn approve_all(
    ctx: &AppContext,
    store: &QueueStore,
    beads: &[String],
) -> anyhow::Result<ExitCode> {
    if let [bead] = beads {
        approve(ctx, store, bead).await?;
        ctx.usage.record(Feature::QueueApprove);
        return Ok(ExitCode::SUCCESS);
    }
    let mut code = ExitCode::SUCCESS;
    let mut approved = false;
    for bead in beads {
        match approve(ctx, store, bead).await {
            Ok(()) => approved = true,
            Err(error) => {
                eprintln!("bdm: {error:#}");
                code = ExitCode::FAILURE;
            }
        }
    }
    // One use for the command, not for each bead.
    if approved {
        ctx.usage.record(Feature::QueueApprove);
    }
    Ok(code)
}

async fn approve(ctx: &AppContext, store: &QueueStore, id: &str) -> anyhow::Result<()> {
    let caller = caller_of(ctx, queue::APPROVE).await?;
    caller.check_operator(queue::APPROVE)?;
    let runtime = ctx.require_runtime()?;
    let seen = store.run(QueueStore::load).await?.entry(id)?.clone();
    if seen.approved_at.is_some() {
        return Err(queue::QueueError::Approved(id.to_owned()).into());
    }
    // The operator sees the choices of the agent before the question.
    println!(
        "{id}: added by {}, agent {}.",
        adder_text(&seen.added_by),
        agent_text(&seen)
    );
    let confirmed = confirm_stage(ctx, runtime, &BeadId::from(id), &caller).await;
    store
        .run(move |s| s.approve(&caller, &seen, confirmed, Utc::now()))
        .await?;
    println!("Approved {id}.");
    Ok(())
}

/// Asks the operator for the stage of the bead `id`, as `bdm start` does. An
/// agent session gets no question. Without a confirmation, the entry has the
/// stage `none`, and a warning says why.
async fn confirm_stage(
    ctx: &AppContext,
    runtime: &Runtime,
    id: &BeadId,
    caller: &StepCaller,
) -> Option<ConfirmedStage> {
    let options = StartOptions {
        caller: match caller {
            StepCaller::Operator => None,
            StepCaller::Session(session) => Some(session.name.clone()),
            StepCaller::Unknown(name) => Some(name.clone()),
        },
        ..StartOptions::default()
    };
    let options = match with_promotion(ctx, runtime, id, options, true).await {
        Ok(options) => options,
        Err(error) => {
            eprintln!("warning: the entry of {id} gets the stage none: {error:#}");
            return None;
        }
    };
    let promotion = options.promotion.filter(|found| !found.is_none())?;
    if !options.stage_confirmed {
        eprintln!(
            "warning: nobody confirmed the stage {} for the entry of {id}, so its work stays on \
             the session branch",
            promotion.to
        );
        return None;
    }
    Some(ConfirmedStage {
        promotion,
        paths: options.paths,
    })
}

/// The live agent session of the bead `id`.
fn live_session(runtime: &Runtime, id: &str) -> Option<String> {
    let sessions = runtime.bead_sessions(id);
    let live = sessions.into_iter().find(|view| view.is_live());
    live.map(|view| view.session.name)
}

async fn list(ctx: &AppContext, store: &QueueStore, json: bool) -> anyhow::Result<()> {
    let record = store.run(QueueStore::load).await?;
    let beads = if record.entries.is_empty() {
        Vec::new()
    } else {
        ctx.beads
            .list_all()
            .await
            .context("cannot read the beads")?
    };
    if ctx.runtime.is_none() {
        eprintln!("warning: bdm cannot read the agent sessions, so the list does not show them");
    }
    let live = |id: &str| live_session(ctx.runtime.as_ref()?, id);
    let full = if record.entries.iter().any(|e| e.approved_at.is_some()) {
        match Delegation::of(ctx, caller()).room().await {
            Ok(room) => room.and_then(|room| room.full()),
            Err(error) => Some(Full::Unknown {
                error: format!("{error:#}"),
            }),
        }
    } else {
        None
    };
    let rows = rows(&record, &beads, live, full.as_ref());
    if json {
        println!("{}", render_json(record.paused, &rows)?);
    } else {
        print!("{}", render_table(record.paused, &rows));
    }
    Ok(())
}

/// An entry with the facts about its bead.
struct Row<'a> {
    entry: &'a QueueEntry,
    bead: Option<&'a Bead>,
    reasons: Vec<WaitReason>,
}

fn rows<'a>(
    record: &'a QueueRecord,
    beads: &'a [Bead],
    live: impl Fn(&str) -> Option<String>,
    full: Option<&Full>,
) -> Vec<Row<'a>> {
    let row = |entry: &'a QueueEntry| Row {
        entry,
        bead: beads.iter().find(|bead| bead.id.as_str() == entry.bead),
        reasons: all_reasons(entry, beads, live(&entry.bead).as_deref(), full),
    };
    record.entries.iter().map(row).collect()
}

/// One entry in the JSON output.
#[derive(Debug, Serialize)]
struct JsonEntry<'a> {
    /// The position, from 1.
    position: usize,
    bead_id: &'a str,
    /// `null` when `bd` does not know the bead.
    title: Option<&'a str>,
    /// `null` when `bd` does not know the bead.
    status: Option<&'static str>,
    /// `null`: the setting `agent.default` at the start decides.
    agent: Option<&'a str>,
    /// `operator` or `session`.
    added_by: &'static str,
    /// The session that added the entry, else `null`.
    session: Option<&'a str>,
    added_at: DateTime<Utc>,
    approved: bool,
    approved_at: Option<DateTime<Utc>>,
    /// The stage that the operator confirmed, else `none`.
    promote: &'a str,
    /// The reasons why the entry waits. Empty: the bead can start.
    waits_for: &'a [WaitReason],
}

impl<'a> JsonEntry<'a> {
    fn of(position: usize, row: &'a Row<'_>) -> Self {
        let entry = row.entry;
        let (added_by, session) = match &entry.added_by {
            Adder::Operator => ("operator", None),
            Adder::Session(session) => ("session", Some(session.name.as_str())),
        };
        Self {
            position,
            bead_id: &entry.bead,
            title: row.bead.map(|bead| bead.title.as_str()),
            status: row.bead.map(|bead| bead.status.as_str()),
            agent: entry.agent.as_deref(),
            added_by,
            session,
            added_at: entry.added_at,
            approved: entry.approved_at.is_some(),
            approved_at: entry.approved_at,
            promote: entry.stage(),
            waits_for: &row.reasons,
        }
    }
}

/// The JSON output of `bdm queue list`.
#[derive(Debug, Serialize)]
struct JsonQueue<'a> {
    paused: bool,
    entries: Vec<JsonEntry<'a>>,
}

fn render_json(paused: bool, rows: &[Row<'_>]) -> serde_json::Result<String> {
    let entries = (1..).zip(rows).map(|(n, row)| JsonEntry::of(n, row));
    let queue = JsonQueue {
        paused,
        entries: entries.collect(),
    };
    Ok(escape_json(&serde_json::to_string_pretty(&queue)?))
}

fn adder_text(adder: &Adder) -> &str {
    match adder {
        Adder::Operator => "the operator",
        Adder::Session(session) => &session.name,
    }
}

fn agent_text(entry: &QueueEntry) -> &str {
    entry.agent.as_deref().unwrap_or("default")
}

fn render_table(paused: bool, rows: &[Row<'_>]) -> String {
    let mut out = String::new();
    if paused {
        out.push_str("The queue is paused.\n");
    }
    if rows.is_empty() {
        out.push_str("The queue is empty.\n");
        return out;
    }
    let header = [
        "POS",
        "BEAD",
        "AGENT",
        "ADDED BY",
        "PROMOTE",
        "WAITS FOR",
        "TITLE",
    ];
    let mut table = vec![header.map(str::to_owned).to_vec()];
    for (position, row) in (1_usize..).zip(rows) {
        let position = position.to_string();
        let reasons: Vec<String> = row.reasons.iter().map(ToString::to_string).collect();
        let reasons = if reasons.is_empty() {
            "-".to_owned()
        } else {
            reasons.join("; ")
        };
        let cells = [
            position.as_str(),
            row.entry.bead.as_str(),
            agent_text(row.entry),
            adder_text(&row.entry.added_by),
            row.entry.stage(),
            &reasons,
            row.bead.map_or("", |bead| bead.title.as_str()),
        ];
        // An agent can write the title and the ids.
        table.push(cells.map(clean_line).to_vec());
    }
    out.push_str(&aligned(&table));
    out
}

#[cfg(test)]
mod tests {
    use beadmux_beads::fake::bead;
    use beadmux_core::delegate::SessionIdentity;
    use serde_json::{Value, json};

    use super::*;

    #[test]
    fn the_list_shows_each_entry_with_its_reasons_and_no_hidden_text() {
        let now = Utc::now();
        let entry = |id: &str, added_by| QueueEntry {
            bead: id.to_owned(),
            agent: None,
            approved_at: (added_by == Adder::Operator).then_some(now),
            added_by,
            added_at: now,
            confirmed: None,
            start: None,
        };
        let session = Adder::Session(SessionIdentity::unknown("bdm-root-app"));
        let record = QueueRecord {
            entries: vec![entry("x-1", Adder::Operator), entry("x-2", session)],
            ..QueueRecord::default()
        };
        let beads = [bead("x-1", "One\u{1b}[2J\u{202e}"), bead("x-2", "Two")];
        let live = |id: &str| (id == "x-2").then(|| "bdm-x-2".to_owned());
        let rows = rows(&record, &beads, live, None);
        insta::assert_snapshot!(render_table(true, &rows), @r"
        The queue is paused.
        POS  BEAD  AGENT    ADDED BY      PROMOTE  WAITS FOR                                       TITLE
        1    x-1   default  the operator  none     -                                               One [2J
        2    x-2   default  bdm-root-app  none     approval of the operator; live session bdm-x-2  Two
        ");
        let text = render_json(false, &rows).unwrap();
        assert!(!text.contains('\u{202e}'), "{text}");
        let value: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["paused"], false);
        assert_eq!(value["entries"][0]["waits_for"], json!([]));
        assert_eq!(value["entries"][1]["session"], "bdm-root-app");
        assert_eq!(
            value["entries"][1]["waits_for"],
            json!([{"reason": "approval"}, {"reason": "live", "session": "bdm-x-2"}])
        );
        assert_eq!(render_table(false, &[]), "The queue is empty.\n");
    }
}

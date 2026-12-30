//! `bdm slots`: if the machine has room for one more agent (ARCHITECTURE
//! 8.33). An agent session asks it before a start.

use std::fmt::Write as _;
use std::process::ExitCode;

use anyhow::Context as _;
use beadmux_core::decisions::{clean_line, escape_json};
use beadmux_core::slots::{Full, Room};
use serde::Serialize;

use super::agent::caller;
use crate::context::AppContext;
use crate::delegate::Delegation;

/// Runs the command.
pub async fn run(ctx: &AppContext, json: bool) -> anyhow::Result<ExitCode> {
    ctx.require_runtime()?;
    let room = Delegation::of(ctx, caller()).room().await?;
    let room = room.context("the agent runtime is not available")?;
    if json {
        let text = serde_json::to_string_pretty(&JsonRoom::of(&room))?;
        println!("{}", escape_json(&text));
    } else {
        print!("{}", render_text(&room));
    }
    Ok(ExitCode::SUCCESS)
}

/// The JSON output.
#[derive(Debug, Serialize)]
struct JsonRoom<'a> {
    /// `start`: start the agent now. `queue`: add the bead to the queue.
    advice: &'static str,
    /// Why the advice is `queue`, else `null`.
    reason: Option<Full>,
    /// `reason` as text.
    reason_text: Option<String>,
    /// The used slots of the machine, with `starting`.
    used: usize,
    /// The recommended number of agents.
    limit: u8,
    /// The starts that are not complete.
    starting: usize,
    /// The used slots of this project.
    project_used: usize,
    /// The number of the project file, else `null`.
    project_limit: Option<u8>,
    /// The beads that the delegated run of this project can start now.
    run_starts: usize,
    /// `null`: this system does not give the free memory.
    free_mib: Option<u64>,
    /// The memory that one start needs. 0: no check.
    need_mib: u32,
    /// The memory that must stay free.
    reserve_mib: u32,
    /// The load average of the last minute, else `null`.
    load: Option<f64>,
    agents: Vec<JsonAgent<'a>>,
}

/// An agent that uses a slot.
#[derive(Debug, Serialize)]
struct JsonAgent<'a> {
    session: &'a str,
    project: &'a str,
}

impl<'a> JsonRoom<'a> {
    fn of(room: &'a Room) -> Self {
        let reason = room.full();
        let agent = |user: &'a beadmux_core::slots::SlotUser| JsonAgent {
            session: &user.session,
            project: &user.project,
        };
        Self {
            advice: if reason.is_some() { "queue" } else { "start" },
            reason_text: reason.as_ref().map(ToString::to_string),
            reason,
            used: room.used(),
            limit: room.limit,
            starting: room.starting,
            project_used: room.project_used(),
            project_limit: room.project_limit,
            run_starts: room.run_starts,
            free_mib: room.free.as_ref().map(|free| free.mib()),
            need_mib: room.need_mib,
            reserve_mib: room.reserve_mib,
            load: room.load,
            agents: room.agents.iter().map(agent).collect(),
        }
    }
}

/// The used slots of the machine and their recommended number.
pub(crate) fn used_text(room: &Room) -> String {
    format!("Agent slots: {} of {} in use", room.used(), room.limit)
}

fn render_text(room: &Room) -> String {
    let mut out = used_text(room);
    if room.starting > 0 {
        let _ = write!(out, ", {} of them start now", room.starting);
    }
    out.push('\n');
    if let Some(limit) = room.project_limit {
        let _ = writeln!(out, "This project: {} of {limit}", room.project_used());
    }
    let free = room.free.as_ref();
    let free = free.map_or("not known".to_owned(), |free| format!("{} MiB", free.mib()));
    let _ = write!(out, "Free memory: {free}");
    if room.need_mib > 0 {
        let (need, reserve) = (room.need_mib, room.reserve_mib);
        let _ = write!(
            out,
            " (a start needs {need} MiB and a reserve of {reserve} MiB)"
        );
    }
    out.push('\n');
    if let Some(load) = room.load {
        let _ = writeln!(out, "Load: {load}");
    }
    for agent in &room.agents {
        let (session, project) = (clean_line(&agent.session), clean_line(&agent.project));
        let _ = writeln!(out, "  {session}  {project}");
    }
    let _ = match room.full() {
        None => writeln!(out, "Advice: start the agent now."),
        Some(full) => writeln!(out, "Advice: add the bead to the queue, because {full}."),
    };
    out
}

#[cfg(test)]
mod tests {
    use beadmux_core::memory::FreeMemory;
    use beadmux_core::slots::SlotUser;
    use serde_json::json;

    use super::*;

    #[test]
    fn the_output_gives_the_use_and_the_advice() {
        let mut room = Room {
            agents: vec![SlotUser {
                session: "bdm-x-1".to_owned(),
                project: "/p/.beads".to_owned(),
                agent: "claude".to_owned(),
            }],
            project: "/p/.beads".to_owned(),
            starting: 1,
            project_starting: 0,
            run_starts: 0,
            limit: 3,
            project_limit: Some(2),
            free: Some(FreeMemory {
                bytes: 4096 << 20,
                cgroup: None,
            }),
            need_mib: 512,
            reserve_mib: 1024,
            load: Some(1.5),
        };
        insta::assert_snapshot!(render_text(&room), @r"
        Agent slots: 2 of 3 in use, 1 of them start now
        This project: 1 of 2
        Free memory: 4096 MiB (a start needs 512 MiB and a reserve of 1024 MiB)
        Load: 1.5
          bdm-x-1  /p/.beads
        Advice: start the agent now.
        ");
        let value = serde_json::to_value(JsonRoom::of(&room)).unwrap();
        assert_eq!(
            (&value["advice"], &value["reason"]),
            (&json!("start"), &json!(null))
        );

        room.limit = 2;
        let value = serde_json::to_value(JsonRoom::of(&room)).unwrap();
        assert_eq!(value["advice"], "queue");
        assert_eq!(
            value["reason"],
            json!({"kind": "machine", "used": 2, "limit": 2})
        );
        assert!(render_text(&room).contains("Advice: add the bead to the queue, because 2 agents"));
    }
}

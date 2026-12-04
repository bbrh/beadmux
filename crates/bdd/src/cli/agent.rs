//! The commands that start, attach, stop and resume agents.

use std::fmt;
use std::process::ExitCode;
use std::str::FromStr;
use std::time::Duration;

use anyhow::{Context as _, bail};
use bdd_beads::BeadId;
use bdd_core::runtime::{CaptureRequest, Runtime, SessionView};
use bdd_core::session_name_for_bead;

use crate::context::{AppContext, ToolState};

/// The pane size when the terminal size is not known.
const FALLBACK_SIZE: PaneSize = PaneSize {
    cols: 200,
    rows: 50,
};
/// The wait after a start before the check for an agent that exited at once.
const START_CHECK_DELAY: Duration = Duration::from_millis(500);
/// The number of output lines in the message for an agent that exited.
const LAST_LINES: usize = 20;

/// A pane size, written `COLSxROWS`, for example `200x50`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaneSize {
    pub cols: u16,
    pub rows: u16,
}

impl PaneSize {
    /// The size of the terminal of the user, else 200x50.
    fn of_terminal() -> PaneSize {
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

/// `bdd start <bead>`: starts an agent with the title from `bd show`.
pub async fn start(
    ctx: &AppContext,
    bead: &str,
    size: Option<PaneSize>,
) -> anyhow::Result<ExitCode> {
    let runtime = ctx.require_runtime()?;
    match &ctx.tools.claude {
        ToolState::Ok(_) => {}
        ToolState::Missing(hint) => bail!("the agent CLI is not installed: {hint}"),
        ToolState::Error(err) => bail!("the agent CLI does not work: {err}"),
    }
    let detail = ctx
        .beads
        .show(&BeadId::new(bead))
        .await
        .with_context(|| format!("cannot read bead {bead}"))?;
    let size = size.unwrap_or_else(PaneSize::of_terminal);
    let view = runtime
        .start_agent(detail.id.as_str(), &detail.title, (size.cols, size.rows))
        .await?;
    if let Some(code) = check_started(runtime, &view.session.name).await? {
        return Ok(code);
    }
    println!(
        "Started agent session {} on bead {} ({size}).",
        view.session.name, view.session.bead_id
    );
    println!("Attach with: bdd attach {}", view.session.bead_id);
    Ok(ExitCode::SUCCESS)
}

/// `bdd attach <bead|session>`: runs `tmux attach` with the terminal of the
/// user and returns its exit status.
pub async fn attach(ctx: &AppContext, target: &str) -> anyhow::Result<ExitCode> {
    let runtime = ctx.require_runtime()?;
    let view = resolve(runtime, target)?;
    if !view.is_live() {
        bail!(
            "the agent session {} exited. Run `bdd resume {}` to start it again",
            view.session.name,
            view.session.bead_id
        );
    }
    let mut command = tokio::process::Command::from(runtime.attach_command(&view.session.name));
    let status = command.status().await.context("cannot run tmux attach")?;
    Ok(exit_code(status.code()))
}

/// `bdd stop <bead|session>`.
pub async fn stop(ctx: &AppContext, target: &str) -> anyhow::Result<ExitCode> {
    let runtime = ctx.require_runtime()?;
    let view = resolve(runtime, target)?;
    let was_live = view.is_live();
    runtime.stop_agent(&view.session.name).await?;
    if was_live {
        println!(
            "Stopped agent session {} on bead {}.",
            view.session.name, view.session.bead_id
        );
    } else {
        println!("The agent session {} exited before.", view.session.name);
    }
    Ok(ExitCode::SUCCESS)
}

/// `bdd resume <bead|session>`.
pub async fn resume(
    ctx: &AppContext,
    target: &str,
    size: Option<PaneSize>,
) -> anyhow::Result<ExitCode> {
    let runtime = ctx.require_runtime()?;
    let view = resolve(runtime, target)?;
    let size = size.unwrap_or_else(PaneSize::of_terminal);
    let view = runtime
        .resume_agent(&view.session.name, (size.cols, size.rows))
        .await?;
    if let Some(code) = check_started(runtime, &view.session.name).await? {
        return Ok(code);
    }
    println!(
        "Resumed agent session {} on bead {} ({size}).",
        view.session.name, view.session.bead_id
    );
    Ok(ExitCode::SUCCESS)
}

/// Finds a session by session name or bead id.
fn resolve(runtime: &Runtime, target: &str) -> anyhow::Result<SessionView> {
    runtime
        .find_session(target)
        .or_else(|| runtime.find_session(&session_name_for_bead(target)))
        .with_context(|| format!("no agent session for {target}. Run `bdd ls` to see the sessions"))
}

/// Waits a short time and reports an agent that exited at once, with its
/// last output. Returns the exit code of the command in that case.
async fn check_started(runtime: &Runtime, name: &str) -> anyhow::Result<Option<ExitCode>> {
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
    eprintln!("bdd: the agent in {name} exited at once: {}", view.status);
    let last = last_lines(&output, LAST_LINES);
    if !last.is_empty() {
        eprintln!("Last output:\n{last}");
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
    fn last_lines_skips_empty_lines() {
        let text = "a\n\nb\nc  \n\n\n";
        assert_eq!(last_lines(text, 2), "b\nc");
        assert_eq!(last_lines(text, 10), "a\nb\nc");
        assert_eq!(last_lines("", 3), "");
    }

    #[test]
    fn exit_codes_map_to_process_codes() {
        assert_eq!(exit_code(Some(0)), ExitCode::from(0));
        assert_eq!(exit_code(Some(3)), ExitCode::from(3));
        assert_eq!(exit_code(None), ExitCode::FAILURE);
        assert_eq!(exit_code(Some(-1)), ExitCode::FAILURE);
    }
}

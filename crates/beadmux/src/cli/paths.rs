//! `bdm paths <bead|session> [--accept]`: the expected paths of an agent
//! session, and the changed files outside them (ARCHITECTURE 8.26).

use std::io::IsTerminal;
use std::process::ExitCode;

use beadmux_core::expected::{PathState, SessionPaths, shown};
use beadmux_core::usage::Feature;

use super::agent::{ask, find_caller};
use super::pr::pick;
use crate::context::AppContext;

/// Runs the command. With `accept`, it asks the operator on the terminal to
/// accept the changes that it shows. There is no option that accepts without
/// the question.
pub async fn run(ctx: &AppContext, target: &str, accept: bool) -> anyhow::Result<ExitCode> {
    let runtime = ctx.require_runtime()?;
    runtime.refresh_worktrees().await;
    let view = pick(runtime, target)?;
    let name = &view.session.name;
    let state = view.path_state();
    for line in lines(name, view.session.paths.as_ref(), &state) {
        println!("{line}");
    }
    if !accept {
        if view.session.paths.is_some() {
            ctx.usage.record(Feature::PathsShow);
        }
        return Ok(ExitCode::SUCCESS);
    }
    match state {
        PathState::NotSet | PathState::Inside => Ok(ExitCode::SUCCESS),
        PathState::Unknown => anyhow::bail!("bdm cannot accept changes that it does not know"),
        PathState::Outside(outside) => {
            let caller = find_caller(runtime).await?;
            // The runtime refuses an agent session. A question to an agent
            // has no use.
            if caller.is_none() {
                if !(std::io::stdin().is_terminal() && std::io::stderr().is_terminal()) {
                    anyhow::bail!("--accept needs a terminal: only the operator can accept");
                }
                let question = format!("Accept the {} shown changes of {name}?", outside.len());
                if !ask(&question, std::io::stderr()).await? {
                    println!("Nothing changed.");
                    return Ok(ExitCode::FAILURE);
                }
            }
            runtime
                .accept_paths(name, &outside, caller.as_deref())
                .await?;
            ctx.usage.record(Feature::PathsAccept);
            println!("Accepted the changes of {name}.");
            Ok(ExitCode::SUCCESS)
        }
    }
}

/// The report for the operator, line by line.
fn lines(name: &str, paths: Option<&SessionPaths>, state: &PathState) -> Vec<String> {
    let Some(paths) = paths else {
        return vec![format!("The agent session {name} has no expected paths.")];
    };
    let list = |paths: &[String]| paths.iter().map(|p| shown(p)).collect::<Vec<_>>();
    let mut lines = vec![format!("Expected: {}", list(&paths.expected).join(", "))];
    if !paths.accepted.is_empty() {
        lines.push(format!("Accepted: {}", list(&paths.accepted).join(", ")));
    }
    match state {
        PathState::NotSet => {}
        PathState::Inside => lines.push("No change outside is open.".to_owned()),
        PathState::Unknown => lines.push(
            "bdm cannot compare the changed files with the expected paths. The state is unknown."
                .to_owned(),
        ),
        PathState::Outside(outside) => {
            lines.push("Changed outside, not accepted:".to_owned());
            lines.extend(outside.iter().map(|path| format!("  {}", shown(path))));
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_report_gives_each_open_change() {
        let mut paths = SessionPaths::new(vec!["src/a".to_owned(), "docs".to_owned()]);
        assert_eq!(
            lines("bdm-x", None, &PathState::NotSet),
            ["The agent session bdm-x has no expected paths."]
        );
        assert_eq!(
            lines("bdm-x", Some(&paths), &PathState::Inside),
            ["Expected: src/a, docs", "No change outside is open."]
        );
        paths.accepted = vec!["README.md".to_owned()];
        let state = PathState::Outside(vec!["a\u{1b}[2J".to_owned()]);
        assert_eq!(
            lines("bdm-x", Some(&paths), &state),
            [
                "Expected: src/a, docs",
                "Accepted: README.md",
                "Changed outside, not accepted:",
                "  \"a\\u{1b}[2J\"",
            ]
        );
        let unknown = lines("bdm-x", Some(&paths), &PathState::Unknown);
        assert!(unknown[2].contains("unknown"), "{unknown:?}");
    }
}

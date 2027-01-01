//! `bdm promote <bead|session> [--json]`: checks the finished work of an agent
//! session and moves it one stage (ARCHITECTURE 8.27).

use std::io::IsTerminal;
use std::process::ExitCode;

use beadmux_core::finish;
use beadmux_core::promoter::{Hold, Outcome, Report, Wait};
use beadmux_core::runtime::SessionView;
use beadmux_core::usage::Feature;
use serde::Serialize;

use super::agent::{ask, find_caller};
use super::pr::pick;
use crate::context::{AppContext, workspace_bd};
use crate::promoter::{promote, summary};

/// The exit status when the work waits, and when it is held.
const WAITS: u8 = 2;
const HELD: u8 = 3;

/// Runs the command. On a terminal, it asks the operator to release the holds
/// that it shows. With `json`, and in an agent session, it never asks.
pub async fn run(ctx: &AppContext, target: &str, json: bool) -> anyhow::Result<ExitCode> {
    let runtime = ctx.require_runtime()?;
    let view = pick(runtime, target)?;
    let caller = find_caller(runtime).await?;
    let caller = caller.as_deref();
    let beads = ctx.beads.as_ref();
    let bd = workspace_bd(&ctx.config, &ctx.workspace.path);
    let mut report = promote(runtime, beads, &bd, &view, None, caller).await?;
    let name = &view.session.name;
    if json {
        let row = Row::of(
            name,
            &view.session.bead_id,
            &report,
            next_of(&view, &report),
        );
        println!("{}", serde_json::to_string_pretty(&row)?);
        return Ok(end(ctx, &report));
    }
    print(&view, &report);
    let terminal = std::io::stdin().is_terminal() && std::io::stderr().is_terminal();
    let mut next = report.release().filter(|_| caller.is_none() && terminal);
    while let Some(release) = next {
        let question = "Release these holds for this commit and continue?";
        if !ask(question, std::io::stderr()).await? {
            break;
        }
        report = promote(runtime, beads, &bd, &view, Some(&release), None).await?;
        print(&view, &report);
        next = report.release_after(&release);
    }
    Ok(end(ctx, &report))
}

/// The exit status. Only work that moved is a use.
fn end(ctx: &AppContext, report: &Report) -> ExitCode {
    if moved(&report.outcome) {
        ctx.usage.record(Feature::WorkPromote);
    }
    exit_code(report)
}

fn moved(outcome: &Outcome) -> bool {
    matches!(outcome, Outcome::Merged(_) | Outcome::PullRequest(_))
}

fn next_of(view: &SessionView, report: &Report) -> Option<String> {
    finish::next(&view.session.name, view.session.promotion.as_ref(), report)
}

fn print(view: &SessionView, report: &Report) {
    println!("{}", summary(&view.session.name, report));
    if let Outcome::Held(holds) = &report.outcome {
        for hold in holds {
            println!("{}", hold_line(hold));
        }
    }
    if let Some(next) = next_of(view, report) {
        println!("Next, you: {next}");
    }
}

fn hold_line(hold: &Hold) -> String {
    let note = if hold.is_releasable() {
        " (the operator can release it)"
    } else {
        ""
    };
    format!("  - {hold}{note}")
}

fn exit_code(report: &Report) -> ExitCode {
    match report.outcome {
        Outcome::Merged(_) | Outcome::PullRequest(_) | Outcome::Finished(_) => ExitCode::SUCCESS,
        Outcome::Waits(_) => ExitCode::from(WAITS),
        Outcome::Held(_) => ExitCode::from(HELD),
    }
}

/// The JSON output.
#[derive(Serialize)]
struct Row<'a> {
    session: &'a str,
    bead_id: &'a str,
    /// `moved`, `waits`, `held` or `finished`.
    outcome: &'static str,
    source: Option<&'a str>,
    target: Option<&'a str>,
    /// The commit of the source that the checks are for.
    commit: Option<&'a str>,
    /// The new head of the local target branch after a merge.
    merged: Option<&'a str>,
    /// The new pull request, or the open one that the work waits for.
    pull_request: Option<&'a str>,
    /// Why the work waits: `checks` or `pull_request`.
    waits_for: Option<&'static str>,
    holds: Vec<HoldRow>,
    /// What the operator does now. `null`: nothing.
    next: Option<String>,
}

#[derive(Serialize)]
struct HoldRow {
    kind: &'static str,
    text: String,
    releasable: bool,
}

impl<'a> Row<'a> {
    fn of(session: &'a str, bead_id: &'a str, report: &'a Report, next: Option<String>) -> Self {
        let step = report.step.as_ref();
        let mut row = Self {
            session,
            bead_id,
            outcome: "moved",
            source: step.map(|step| step.source.as_str()),
            target: step.map(|step| step.target.as_str()),
            commit: step.map(|step| step.commit.as_str()),
            merged: None,
            pull_request: None,
            waits_for: None,
            holds: Vec::new(),
            next,
        };
        match &report.outcome {
            Outcome::Merged(commit) => row.merged = Some(commit),
            Outcome::PullRequest(url) => row.pull_request = Some(url),
            Outcome::Waits(Wait::Checks) => {
                (row.outcome, row.waits_for) = ("waits", Some("checks"));
            }
            Outcome::Waits(Wait::PullRequest(url)) => {
                (row.outcome, row.waits_for) = ("waits", Some("pull_request"));
                row.pull_request = Some(url);
            }
            Outcome::Held(holds) => {
                row.outcome = "held";
                let of = |hold: &Hold| HoldRow {
                    kind: hold.kind(),
                    text: hold.to_string(),
                    releasable: hold.is_releasable(),
                };
                row.holds = holds.iter().map(of).collect();
            }
            Outcome::Finished(branch) => {
                (row.outcome, row.source) = ("finished", Some(branch.as_str()));
            }
        }
        row
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_json_output_has_the_outcome_and_each_hold() {
        let report = Report {
            step: None,
            outcome: Outcome::Held(vec![Hold::BeadOpen, Hold::NoChecks]),
        };
        let row = serde_json::to_value(Row::of("bdm-x", "x", &report, None)).unwrap();
        assert_eq!(row["outcome"], "held");
        assert_eq!(row["target"], serde_json::Value::Null);
        assert_eq!(row["holds"][0]["kind"], "bead_open");
        assert_eq!(row["holds"][0]["releasable"], false);
        assert_eq!(row["holds"][1]["releasable"], true);
        assert_eq!(exit_code(&report), ExitCode::from(HELD));
        assert!(!moved(&report.outcome));
        assert!(hold_line(&Hold::NoChecks).ends_with("(the operator can release it)"));

        let url = "https://example.test/pull/1".to_owned();
        let report = Report {
            step: None,
            outcome: Outcome::Waits(Wait::PullRequest(url.clone())),
        };
        let row = serde_json::to_value(Row::of("bdm-x", "x", &report, Some("go on".to_owned())));
        let row = row.unwrap();
        assert_eq!(row["next"], "go on");
        assert_eq!(
            (&row["outcome"], &row["waits_for"]),
            (&"waits".into(), &"pull_request".into())
        );
        assert_eq!(row["pull_request"], url.as_str());
        assert_eq!(exit_code(&report), ExitCode::from(WAITS));
        assert!(!moved(&report.outcome));
        assert!(!moved(&Outcome::Finished("main".to_owned())));
        assert!(moved(&Outcome::Merged("abc".to_owned())));
        assert!(moved(&Outcome::PullRequest(url)));
    }
}

//! The run of `bdm promote` for the CLI and the TUI (ARCHITECTURE 8.27): the
//! facts of the bead, the bead comment of a new pull request, and the report
//! as text. The checks are in `beadmux_core::promoter`.

use anyhow::Context as _;
use beadmux_beads::{BdCli, BeadId, BeadStatus, BeadsClient};
use beadmux_core::finish;
use beadmux_core::promote::SessionPromotion;
use beadmux_core::promoter::{BeadFacts, Outcome, Release, Report};
use beadmux_core::runtime::{Runtime, SessionView};

use crate::pull_request::{self, CommentOutcome};

/// Reads the bead of the session, then checks the work and moves it one stage
/// ([`Runtime::promote`]).
pub async fn promote(
    runtime: &Runtime,
    beads: &dyn BeadsClient,
    bd: &BdCli,
    view: &SessionView,
    release: Option<&Release>,
    caller: Option<&str>,
) -> anyhow::Result<Report> {
    let session = &view.session;
    // The runtime refuses a session without a bead.
    let bead = if session.bead_id.is_empty() {
        BeadFacts::default()
    } else {
        facts(beads, &BeadId::new(session.bead_id.as_str())).await?
    };
    let report = runtime
        .promote(&session.name, beads, bead, release, caller)
        .await?;
    comment(beads, bd, view, &report).await;
    Ok(report)
}

/// Adds the bead comment of a new pull request (ARCHITECTURE 8.15). The pull
/// request stays without it.
async fn comment(beads: &dyn BeadsClient, bd: &BdCli, view: &SessionView, report: &Report) {
    let Outcome::PullRequest(url) = &report.outcome else {
        return;
    };
    let bead = BeadId::new(view.session.bead_id.as_str());
    if let CommentOutcome::Failed(err) = pull_request::comment(beads, bd, &bead, url).await {
        tracing::warn!(%bead, %err, "cannot add the comment of the pull request");
    }
}

/// [`promote`] at the end of an agent, without a release (the setting
/// `promote.on_finish`). `None`: the bead is not closed, so the agent only
/// ended a turn, and no check runs.
pub async fn promote_finished(
    runtime: &Runtime,
    beads: &dyn BeadsClient,
    bd: &BdCli,
    view: &SessionView,
) -> anyhow::Result<Option<Report>> {
    let session = &view.session;
    let bead = facts(beads, &BeadId::new(session.bead_id.as_str())).await?;
    if !bead.closed {
        return Ok(None);
    }
    let report = runtime
        .promote(&session.name, beads, bead, None, None)
        .await?;
    comment(beads, bd, view, &report).await;
    Ok(Some(report))
}

async fn facts(beads: &dyn BeadsClient, id: &BeadId) -> anyhow::Result<BeadFacts> {
    let bead = beads
        .show(id)
        .await
        .with_context(|| format!("cannot read bead {id}"))?;
    Ok(BeadFacts {
        closed: bead.status == BeadStatus::Closed,
        title: bead.title,
        description: bead.description.unwrap_or_default(),
    })
}

/// The report of the session `name` in one sentence. The holds are not in it.
pub fn summary(name: &str, report: &Report) -> String {
    let target = report.step.as_ref().map(|step| step.target.as_str());
    let to = target.map(|to| format!(" to {to}")).unwrap_or_default();
    match &report.outcome {
        Outcome::Merged(commit) => {
            let commit = commit.get(..10).unwrap_or(commit);
            format!("Merged the work of {name}{to} (commit {commit}).")
        }
        Outcome::PullRequest(url) => {
            format!("Opened a pull request for the work of {name}{to}: {url}")
        }
        Outcome::Waits(wait) => format!("The promotion of {name}{to} waits: {wait}."),
        Outcome::Held(_) => format!("The promotion of {name}{to} is held."),
        Outcome::Finished(branch) => format!(
            "The work of {name} is in {branch}, the last stage that the operator permitted."
        ),
    }
}

/// The report as one message for the status bar, with the next action of the
/// operator. `Err`: the work is held, and the message has the first reason.
pub fn message(
    name: &str,
    promotion: Option<&SessionPromotion>,
    report: &Report,
) -> Result<String, String> {
    let text = summary(name, report);
    match &report.outcome {
        Outcome::Held(holds) => {
            let first = holds.first().map(ToString::to_string).unwrap_or_default();
            Err(format!("{text} {first}. Run bdm promote {name}"))
        }
        _ => Ok(match finish::next(name, promotion, report) {
            Some(next) => format!("{text} Next, you: {next}"),
            None => text,
        }),
    }
}

#[cfg(test)]
mod tests {
    use beadmux_beads::fake::{FakeBeadsClient, bead};
    use beadmux_core::promote::Via;
    use beadmux_core::promoter::{Hold, Step, Wait};

    use super::*;

    #[tokio::test]
    async fn only_a_closed_bead_is_closed() {
        let mut done = bead("x-1", "Done");
        done.status = BeadStatus::Closed;
        let mut other = bead("x-2", "Other");
        other.status = BeadStatus::Other;
        let beads = FakeBeadsClient::with_beads(vec![done, other]);
        let read = async |id: &str| facts(&beads, &BeadId::from(id)).await;
        let found = read("x-1").await.unwrap();
        assert_eq!((found.closed, found.title.as_str()), (true, "Done"));
        assert!(!read("x-2").await.unwrap().closed);
        assert!(read("x-9").await.is_err());
    }

    #[test]
    fn the_summary_names_the_target() {
        let text = |outcome| {
            let step = Step {
                source: "bead/x".to_owned(),
                target: "develop".to_owned(),
                via: Via::Merge,
                commit: "a".repeat(40),
            };
            let step = Some(step);
            summary("bdm-x", &Report { step, outcome })
        };
        assert_eq!(
            text(Outcome::Waits(Wait::Checks)),
            "The promotion of bdm-x to develop waits: the checks on GitHub did not finish."
        );
        assert_eq!(
            text(Outcome::Merged("b".repeat(40))),
            "Merged the work of bdm-x to develop (commit bbbbbbbbbb)."
        );
        let held = text(Outcome::Held(vec![Hold::BeadOpen]));
        assert_eq!(held, "The promotion of bdm-x to develop is held.");
        let report = Report {
            step: None,
            outcome: Outcome::Held(vec![Hold::BeadOpen, Hold::NoChecks]),
        };
        let text = message("bdm-x", None, &report).unwrap_err();
        assert!(text.ends_with("the bead is not closed. Run bdm promote bdm-x"));
        let url = "https://example.test/pull/1".to_owned();
        let report = Report {
            step: None,
            outcome: Outcome::PullRequest(url),
        };
        let text = message("bdm-x", None, &report).unwrap();
        assert!(text.ends_with("Next, you: merge https://example.test/pull/1"));
    }
}

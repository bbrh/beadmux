//! Reads and claims a bead before an agent starts on it (ARCHITECTURE 8.4).
//!
//! The first prompt then gives the bead content and the claim result, so the
//! agent does not need `bd show` and `bd update --claim`. The bead type from
//! `bd show` selects the epic prompt for an epic. A failure of `bd`
//! does not stop the start: the prompt then tells the agent to read or claim
//! the bead itself, and the result has a warning.

use beadmux_beads::{BeadDetail, BeadId, BeadsClient};
use beadmux_core::{BeadBrief, BeadContent};

/// The prompt data for a new bead agent session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prepared {
    pub brief: BeadBrief,
    /// The problems that did not stop the preparation.
    pub warnings: Vec<String>,
}

/// Reads the bead with `bd show` and claims it. When `bd show` fails, the
/// brief has only `title`, so an epic gets the prompt of a task.
pub async fn prepare(beads: &dyn BeadsClient, id: &BeadId, title: &str) -> Prepared {
    match beads.show(id).await {
        Ok(detail) => prepare_detail(beads, &detail).await,
        Err(error) => {
            let mut prepared = claim(beads, id, BeadBrief::title_only(title)).await;
            let warning = format!("cannot read the bead: {error}");
            prepared.warnings.insert(0, warning);
            prepared
        }
    }
}

/// Claims the bead of a detail that the caller read with `bd show`.
pub async fn prepare_detail(beads: &dyn BeadsClient, detail: &BeadDetail) -> Prepared {
    let content = BeadContent {
        description: detail.description.clone().unwrap_or_default(),
        design: detail.design.clone().unwrap_or_default(),
        acceptance_criteria: detail.acceptance_criteria.clone().unwrap_or_default(),
        notes: detail.notes.clone().unwrap_or_default(),
        comment_count: detail.comment_count,
    };
    let brief = BeadBrief {
        title: detail.title.clone(),
        issue_type: detail.issue_type.clone(),
        content: Some(content),
        claimed: false,
        earlier_work: false,
        note: None,
    };
    claim(beads, &detail.id, brief).await
}

async fn claim(beads: &dyn BeadsClient, id: &BeadId, mut brief: BeadBrief) -> Prepared {
    let mut warnings = Vec::new();
    match beads.claim(id).await {
        Ok(()) => brief.claimed = true,
        Err(error) => warnings.push(format!("cannot claim the bead: {error}")),
    }
    Prepared { brief, warnings }
}

#[cfg(test)]
mod tests {
    use beadmux_beads::fake::{FAKE_USER, FakeBeadsClient, FakeOp, bead};
    use beadmux_beads::{BeadStatus, BeadsError};

    use super::*;

    fn client() -> FakeBeadsClient {
        let mut one = bead("x-1", "One");
        one.description = Some("Do it.".to_owned());
        one.acceptance_criteria = Some("It works.".to_owned());
        one.comment_count = 2;
        FakeBeadsClient::with_beads(vec![one])
    }

    #[tokio::test]
    async fn prepare_reads_and_claims_the_bead() {
        let client = client();
        let id = BeadId::from("x-1");
        let prepared = prepare(&client, &id, "Old title").await;
        assert_eq!(prepared.warnings, Vec::<String>::new());
        let expected = BeadBrief {
            title: "One".to_owned(),
            issue_type: "task".to_owned(),
            content: Some(BeadContent {
                description: "Do it.".to_owned(),
                acceptance_criteria: "It works.".to_owned(),
                comment_count: 2,
                ..BeadContent::default()
            }),
            claimed: true,
            earlier_work: false,
            note: None,
        };
        assert_eq!(prepared.brief, expected);
        let detail = client.show(&id).await.expect("show");
        assert_eq!(detail.status, BeadStatus::InProgress);
        assert_eq!(detail.assignee.as_deref(), Some(FAKE_USER));
    }

    #[tokio::test]
    async fn an_epic_brief_has_the_epic_type() {
        let mut epic = bead("x-2", "Epic");
        epic.issue_type = "epic".to_owned();
        let client = FakeBeadsClient::with_beads(vec![epic]);
        let id = BeadId::from("x-2");
        let detail = client.show(&id).await.expect("show");
        let prepared = prepare_detail(&client, &detail).await;
        assert!(prepared.brief.is_epic(), "{:?}", prepared.brief);
        assert!(prepared.brief.claimed);
        let prepared = prepare(&client, &id, "Epic").await;
        assert!(prepared.brief.is_epic());
    }

    #[tokio::test]
    async fn a_failed_claim_gives_a_warning() {
        let client = client();
        let error = BeadsError::NotFound(BeadId::from("x-1"));
        client.fail_next(FakeOp::Claim, error.clone());
        let prepared = prepare(&client, &BeadId::from("x-1"), "One").await;
        assert!(!prepared.brief.claimed);
        assert!(prepared.brief.content.is_some());
        assert_eq!(
            prepared.warnings,
            vec![format!("cannot claim the bead: {error}")]
        );
    }

    #[tokio::test]
    async fn a_failed_show_keeps_the_title_and_still_claims() {
        let client = client();
        let error = BeadsError::Closed;
        client.fail_next(FakeOp::Show, error.clone());
        let prepared = prepare(&client, &BeadId::from("x-1"), "Old title").await;
        assert_eq!(
            prepared.brief,
            BeadBrief {
                title: "Old title".to_owned(),
                issue_type: String::new(),
                content: None,
                claimed: true,
                earlier_work: false,
                note: None,
            }
        );
        assert_eq!(
            prepared.warnings,
            vec![format!("cannot read the bead: {error}")]
        );
    }
}

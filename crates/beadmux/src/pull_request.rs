//! The pull request of a session branch for `bdm pr` and the `u` key
//! (ARCHITECTURE 8.15). `beadmux_core::pull_request` pushes the branch and
//! opens the pull request. This module reads the bead for the title and the
//! body, and adds the comment `PR: <url>` to the bead with `bd comments
//! add`, once for each URL.

use std::path::Path;

use anyhow::Context as _;
use beadmux_beads::{BdCli, BeadId, BeadsClient};
use beadmux_core::pull_request::{self, Opened, PullRequest, Runner};

/// What to push and where the pull request goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub bead: BeadId,
    /// The session branch.
    pub branch: String,
    /// The base branch on `origin`.
    pub base: String,
}

/// The result of [`open`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Done {
    pub opened: Opened,
    pub comment: CommentOutcome,
}

/// What happened to the bead comment `PR: <url>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommentOutcome {
    /// `bd comments add` added the comment.
    Added,
    /// The bead has the comment already.
    Present,
    /// `bd comments add` failed. The text is the error. The pull request
    /// stays.
    Failed(String),
}

/// The text of the bead comment for the pull request `url`.
pub fn comment_text(url: &str) -> String {
    format!("PR: {url}")
}

/// Pushes the session branch, opens the pull request or finds the open one,
/// and adds the bead comment. `bd` adds the comment, also when `beads` is
/// the `bd serve` client.
pub async fn open<R: Runner>(
    runner: &R,
    beads: &dyn BeadsClient,
    bd: &BdCli,
    project_root: &Path,
    target: &Target,
) -> anyhow::Result<Done> {
    let request = request(beads, project_root, target).await?;
    let opened = pull_request::open(runner, &request).await?;
    let comment = comment(beads, bd, &target.bead, &opened.url).await;
    Ok(Done { opened, comment })
}

/// Adds the comment `PR: <url>` to the bead when the bead does not have it.
pub async fn comment(
    beads: &dyn BeadsClient,
    bd: &BdCli,
    bead: &BeadId,
    url: &str,
) -> CommentOutcome {
    let text = comment_text(url);
    if has_comment(beads, bead, &text).await {
        return CommentOutcome::Present;
    }
    match bd.add_comment(bead, &text).await {
        Ok(()) => CommentOutcome::Added,
        Err(err) => CommentOutcome::Failed(err.to_string()),
    }
}

/// The inputs of the core steps, with the title and the description of the
/// bead.
async fn request(
    beads: &dyn BeadsClient,
    project_root: &Path,
    target: &Target,
) -> anyhow::Result<PullRequest> {
    let detail = beads
        .show(&target.bead)
        .await
        .with_context(|| format!("cannot read bead {}", target.bead))?;
    Ok(PullRequest {
        project_root: project_root.to_path_buf(),
        branch: target.branch.clone(),
        base: target.base.clone(),
        bead_id: target.bead.as_str().to_owned(),
        title: detail.title,
        description: detail.description.unwrap_or_default(),
    })
}

/// True when the bead has a comment with the text `text`. A read error
/// gives false: a second comment is better than none.
async fn has_comment(beads: &dyn BeadsClient, bead: &BeadId, text: &str) -> bool {
    match beads.comments(bead).await {
        Ok(comments) => comments.iter().any(|comment| comment.text.trim() == text),
        Err(err) => {
            tracing::warn!(%bead, %err, "cannot read the comments before the PR comment");
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use beadmux_beads::BeadsError;
    use beadmux_beads::Comment;
    use beadmux_beads::fake::{FakeBeadsClient, FakeOp, bead};

    fn comment(text: &str) -> Comment {
        serde_json::from_value(serde_json::json!({
            "id": "c1",
            "issue_id": "x-1",
            "author": "op",
            "text": text,
            "created_at": "2026-12-05T10:00:00Z",
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn the_request_has_the_title_and_the_description_of_the_bead() {
        let mut one = bead("x-1", "Fix the parser");
        one.description = Some("The parser fails.".to_owned());
        let beads = FakeBeadsClient::with_beads(vec![one]);
        let target = Target {
            bead: BeadId::from("x-1"),
            branch: "bead/x-1".to_owned(),
            base: "main".to_owned(),
        };
        let made = request(&beads, Path::new("/repo"), &target).await.unwrap();
        assert_eq!(
            made,
            PullRequest {
                project_root: "/repo".into(),
                branch: "bead/x-1".to_owned(),
                base: "main".to_owned(),
                bead_id: "x-1".to_owned(),
                title: "Fix the parser".to_owned(),
                description: "The parser fails.".to_owned(),
            }
        );
        let missing = Target {
            bead: BeadId::from("x-9"),
            ..target
        };
        let err = request(&beads, Path::new("/repo"), &missing)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("cannot read bead x-9"), "{err}");
    }

    #[tokio::test]
    async fn the_comment_of_a_url_comes_only_once() {
        let beads = FakeBeadsClient::with_beads(vec![bead("x-1", "One")]);
        let id = BeadId::from("x-1");
        let text = comment_text("https://example.test/pull/1");
        assert_eq!(text, "PR: https://example.test/pull/1");
        assert!(!has_comment(&beads, &id, &text).await);
        beads.set_comments(
            id.clone(),
            vec![comment("PR: https://example.test/pull/1\n")],
        );
        assert!(has_comment(&beads, &id, &text).await);
        assert!(!has_comment(&beads, &id, "PR: https://example.test/pull/2").await);
        beads.fail_next(FakeOp::Comments, BeadsError::Closed);
        assert!(!has_comment(&beads, &id, &text).await);
    }
}

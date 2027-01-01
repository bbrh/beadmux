//! `bdm pr <bead|session> [--base <branch>]`: pushes the branch of an agent
//! session and opens a pull request with `gh` (ARCHITECTURE 8.15). The URL
//! goes to stdout, the other messages to stderr.

use std::process::ExitCode;

use beadmux_beads::BeadId;
use beadmux_core::merged::host_branch;
use beadmux_core::pull_request::SystemRunner;
use beadmux_core::runtime::{Runtime, SessionView};
use beadmux_core::{CoreError, WorktreeState};

use crate::context::{AppContext, workspace_bd};
use crate::pull_request::{self, CommentOutcome, Target, comment_text};

/// Runs the command.
pub async fn run(ctx: &AppContext, target: &str, base: Option<String>) -> anyhow::Result<ExitCode> {
    let runtime = ctx.require_runtime()?;
    // The check of the files that are not committed must be fresh.
    runtime.refresh_worktrees().await;
    let view = pick(runtime, target)?;
    let name = &view.session.name;
    let tree = view
        .session
        .worktree
        .clone()
        .ok_or_else(|| CoreError::NoWorktree(name.clone()))?;
    if tree.branch.is_empty() {
        if view.session.is_validation() {
            anyhow::bail!(
                "the agent session {name} runs checks in a worktree without \
                 a branch, so it has no branch for a pull request"
            );
        }
        if view.session.is_reading() {
            anyhow::bail!(
                "the agent session {name} only reads a bead or a change in a worktree without a branch, so it has \
                 no branch for a pull request"
            );
        }
        let review = match &view.session.branch_review {
            Some(review) => format!("the branch {}", review.branch),
            None => "a pull request".to_owned(),
        };
        anyhow::bail!(
            "the agent session {name} reviews {review} in a worktree without a branch, so it \
             has no branch for a pull request"
        );
    }
    // The base in the record comes before the setting, never the present
    // metadata of the bead (8.25).
    let recorded = view.session.base().map(host_branch);
    let base = runtime.base_branch(base.as_deref().or(recorded)).await?;
    if let Some(WorktreeState::Known(counts)) = &view.worktree_state
        && counts.uncommitted() > 0
    {
        report!(
            "warning: {} files in {} have changes that are not committed. \
             The pull request does not contain them.",
            counts.uncommitted(),
            tree.path.display()
        );
    }
    report!(
        "Pushing {} to origin and opening a pull request to {base}…",
        tree.branch
    );
    let target = Target {
        bead: BeadId::new(view.session.bead_id.as_str()),
        branch: tree.branch.clone(),
        base,
    };
    let bd = workspace_bd(&ctx.config, &ctx.workspace.path);
    let runner = SystemRunner::default();
    let done =
        pull_request::open(&runner, ctx.beads.as_ref(), &bd, &ctx.project_root, &target).await?;
    if done.opened.created {
        report!("Opened a pull request to {}.", target.base);
    } else {
        eprintln!("The branch has an open pull request. The push updated it.");
    }
    println!("{}", done.opened.url);
    if let CommentOutcome::Failed(error) = done.comment {
        eprintln!(
            "warning: cannot add the comment \"{}\" to {}: {error}",
            comment_text(&done.opened.url),
            target.bead
        );
    }
    Ok(ExitCode::SUCCESS)
}

/// The session of `target`: the session with this name, else the session
/// of the bead `target` with a worktree. A bead with more than one session
/// with a worktree needs the session name.
pub(super) fn pick(runtime: &Runtime, target: &str) -> anyhow::Result<SessionView> {
    if let Some(view) = runtime
        .find_session(target)
        .filter(|view| view.session.name == target)
    {
        return Ok(view);
    }
    let sessions = runtime.bead_sessions(target);
    Ok(pick_worktree_session(target, sessions)?)
}

/// The one session of `sessions` with a worktree. Without one, the newest
/// session comes back, so the caller can tell that it has no worktree.
fn pick_worktree_session(
    bead_id: &str,
    mut sessions: Vec<SessionView>,
) -> Result<SessionView, CoreError> {
    let with_tree: Vec<&SessionView> = sessions
        .iter()
        .filter(|view| view.session.worktree.is_some())
        .collect();
    match with_tree.as_slice() {
        [one] => Ok((*one).clone()),
        [] if !sessions.is_empty() => Ok(sessions.swap_remove(0)),
        [] => Err(CoreError::UnknownSession(bead_id.to_owned())),
        many => Err(CoreError::AmbiguousSession {
            bead_id: bead_id.to_owned(),
            names: many.iter().map(|view| view.session.name.clone()).collect(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use beadmux_core::{AgentSession, AgentStatus, Worktree};
    use chrono::{TimeZone, Utc};

    fn view(name: &str, worktree: bool) -> SessionView {
        let at = Utc.with_ymd_and_hms(2026, 12, 5, 10, 0, 0).unwrap();
        SessionView {
            session: AgentSession {
                name: name.to_owned(),
                bead_id: "x-1".to_owned(),
                agent: "claude".to_owned(),
                workdir: "/repo".into(),
                agent_session_id: None,
                created_at: at,
                resumed_at: None,
                start_prompt: false,
                ended_at: None,
                exit_code: None,
                review: None,
                branch_review: None,
                validation: None,
                reading: None,
                worktree: worktree.then(|| Worktree {
                    path: format!("/repo/.bdm/worktrees/{name}").into(),
                    branch: format!("bead/{name}"),
                    chosen: false,
                }),
                wrapper: None,
                sandbox: None,
                model: None,
                effort: None,
                custom_name: None,
                owner: None,
                promotion: None,
                paths: None,
                start_commit: None,
                root_start: None,
                root_lock: None,
                run: None,
            },
            status: AgentStatus::Exited { code: Some(0) },
            attached: false,
            last_activity: at,
            worktree_state: None,
            root_changes: None,
            pane_title: None,
        }
    }

    fn names(result: Result<SessionView, CoreError>) -> Result<String, String> {
        result
            .map(|view| view.session.name)
            .map_err(|err| err.to_string())
    }

    #[test]
    fn the_session_with_a_worktree_is_picked() {
        let one = vec![view("bdm-x-1", false), view("bdm-x-1-2", true)];
        assert_eq!(
            names(pick_worktree_session("x-1", one)),
            Ok("bdm-x-1-2".to_owned())
        );
        // Without a worktree, the newest session comes back for the error.
        let none = vec![view("bdm-x-1-2", false), view("bdm-x-1", false)];
        assert_eq!(
            names(pick_worktree_session("x-1", none)),
            Ok("bdm-x-1-2".to_owned())
        );
        assert!(matches!(
            pick_worktree_session("x-1", Vec::new()),
            Err(CoreError::UnknownSession(_))
        ));
        let two = vec![view("bdm-x-1", true), view("bdm-x-1-2", true)];
        let err = names(pick_worktree_session("x-1", two)).unwrap_err();
        assert!(
            err.contains("bdm-x-1") && err.contains("bdm-x-1-2"),
            "{err}"
        );
    }
}

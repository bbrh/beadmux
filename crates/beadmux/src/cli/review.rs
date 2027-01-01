//! `bdm review <number>`: starts a review agent on an open pull request,
//! without the TUI (ARCHITECTURE 8.17). The session is the review session of
//! `w` in the TUI: a new detached worktree at the head commit, the sandbox
//! of a bead session, the review prompt and the review system prompt.
//!
//! `bdm review --branch <branch>` starts a branch review session: the same
//! review of a local branch without a pull request, with the branch review
//! prompt. It needs no `gh` and runs no `git fetch`.

use std::process::ExitCode;

use beadmux_beads::{BeadId, BeadsClient};
use beadmux_core::pr_list;
use beadmux_core::pull_request::{PullRequestError, SystemRunner};
use beadmux_core::runtime::{Runtime, SessionView, StartOptions, Started};
use beadmux_core::{CoreError, EffortChoice, ModelChoice};

use super::agent::{self, PaneSize};
use crate::context::{AgentCli, AppContext, check_agent_start};
use crate::delegate::{StartKind, guard_start};

/// The characters of the head commit in the text output, as in the Agent
/// view of the TUI.
const SHORT_COMMIT: usize = 7;

/// What `bdm review` reviews.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReviewSubject {
    /// The open pull request with this number.
    PullRequest(u64),
    /// A branch without a pull request (`--branch`).
    Branch {
        /// The branch, as the operator gives it. The runtime checks it.
        branch: String,
        /// The base branch of `--base`. `None`: the base in the record of the
        /// session of the branch, else the setting `agent.base_branch`, else
        /// the branch of the main worktree.
        base: Option<String>,
    },
}

/// The arguments of `bdm review`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewArgs {
    /// The pull request or the branch.
    pub subject: ReviewSubject,
    pub size: Option<PaneSize>,
    /// The agent id. `None`: the setting `agent.default`.
    pub agent: Option<String>,
    /// `None`: the setting `agents.<id>.model`.
    pub model: Option<ModelChoice>,
    /// `None`: the setting `agents.<id>.effort`.
    pub effort: Option<EffortChoice>,
    /// Print the new session as one JSON object.
    pub json: bool,
}

/// Runs the command: the caller check, the checks of the agent (as in the
/// TUI), `gh pr view`, the bead of the pull request, then
/// [`beadmux_core::runtime::Runtime::start_review`]. A refused start makes no
/// worktree and no session, and a start that fails later removes the
/// worktree that it made. With `args.json`, stdout gets only the new
/// session as one JSON object.
///
/// With `--branch`, the checks of the branch
/// ([`beadmux_core::runtime::Runtime::branch_review`]) replace `gh pr
/// view`, and [`beadmux_core::runtime::Runtime::start_branch_review`]
/// starts the session.
///
/// [`agent::find_caller`] gives the caller, and thus the owner of
/// the new session (ARCHITECTURE 8.20). A helper session as the caller
/// fails before `gh` and git run.
pub async fn run(ctx: &AppContext, args: &ReviewArgs) -> anyhow::Result<ExitCode> {
    let runtime = ctx.require_runtime()?;
    let size = args.size.unwrap_or_else(PaneSize::of_terminal);
    let options = checked_options(ctx, runtime, args, size).await?;
    let (started, commit) = match &args.subject {
        ReviewSubject::PullRequest(number) => {
            // The setting `ui.pull_requests` does not apply: the operator
            // asks for this pull request, as with `bdm pr`.
            let pr = pr_list::view(&SystemRunner::default(), &ctx.project_root, *number)
                .await
                .map_err(|err| view_error(*number, err))?;
            let sessions = runtime.sessions().borrow().clone();
            let bead = match pr.session_branch() {
                Some(branch) => bead_of(ctx.beads.as_ref(), &sessions, branch).await,
                None => None,
            };
            let options = agent::with_slot(runtime, options).await;
            let started = runtime
                .start_review(
                    bead.as_deref().unwrap_or_default(),
                    &pr.review_brief(),
                    options,
                )
                .await?;
            (started, pr.head_oid)
        }
        ReviewSubject::Branch { branch, base } => {
            let review = runtime.branch_review(branch, base.as_deref()).await?;
            let sessions = runtime.sessions().borrow().clone();
            let bead = bead_of(ctx.beads.as_ref(), &sessions, &review.branch).await;
            let bead_id = bead.as_deref().unwrap_or_default();
            let options = agent::with_slot(runtime, options).await;
            let started = runtime
                .start_branch_review(bead_id, &review, options)
                .await?;
            (started, review.head_oid)
        }
    };
    report(runtime, started, size, &commit, args.json).await
}

/// The start options of `args` after the caller check and the checks of the
/// agent. These checks need no `gh`.
async fn checked_options(
    ctx: &AppContext,
    runtime: &Runtime,
    args: &ReviewArgs,
    size: PaneSize,
) -> anyhow::Result<StartOptions> {
    let caller = agent::find_caller(runtime).await?;
    runtime.check_caller(caller.as_deref())?;
    // The coordinator of a plan run starts no session (8.21).
    guard_start(ctx, caller.as_deref(), StartKind::Review).await?;
    // `start_review` ignores `allow_more`, `worktree` and `branch`: each
    // review gets its own session and worktree.
    let options = StartOptions {
        size: (size.cols, size.rows),
        worktree: None,
        allow_more: false,
        agent: args.agent.clone(),
        no_wrapper: false,
        branch: None,
        no_prompt: false,
        project_prompt: None,
        model: args.model.clone(),
        effort: args.effort.clone(),
        no_earlier_work: false,
        unlock: false,
        caller,
        promotion: None,
        stage_confirmed: false,
        paths: None,
        slot: None,
        voyage: None,
        run: None,
    };
    let id = options
        .agent
        .as_deref()
        .unwrap_or(&ctx.config.agent.default);
    let cli = AgentCli::of(&ctx.config, runtime.agents(), id)
        .ok_or_else(|| CoreError::UnknownAgent(id.to_owned()).to_string());
    check_agent_start(runtime, cli, &options)
        .await
        .map_err(anyhow::Error::msg)?;
    Ok(options)
}

/// Reports the new review session as `bdm start` does: an agent that exited
/// at once gives the exit status 1. With `json`, stdout gets one JSON
/// object. Else it gets the session, the worktree at the head commit
/// `commit`, and the attach command.
async fn report(
    runtime: &Runtime,
    started: Started,
    size: PaneSize,
    commit: &str,
    json: bool,
) -> anyhow::Result<ExitCode> {
    let view = started.view;
    for warning in started.warnings {
        report!("warning: {warning}");
    }
    let name = view.session.name.clone();
    if let Some(code) = agent::check_started(runtime, &name).await? {
        return Ok(code);
    }
    if json {
        return agent::print_json(runtime, view);
    }
    println!(
        "Started agent session {name} {} with {} ({size}).",
        agent::place(&view),
        view.session.agent
    );
    if let Some(tree) = &view.session.worktree {
        let commit: String = commit.chars().take(SHORT_COMMIT).collect();
        println!("Worktree: {} (detached at {commit})", tree.path.display());
    }
    println!("Attach with: bdm attach {name}");
    Ok(ExitCode::SUCCESS)
}

/// The error of `gh pr view` for the pull request `number`. A missing `gh`
/// and a repository without a remote on a GitHub host
/// ([`pr_list::is_unavailable`]) get a clear message.
fn view_error(number: u64, err: PullRequestError) -> anyhow::Error {
    let reason = match &err {
        PullRequestError::NotOpen { .. } | PullRequestError::UnknownPullRequest(_) => {
            return err.into();
        }
        PullRequestError::NotInstalled(_) => {
            "gh is not installed. bdm review reads the pull request with the GitHub CLI (gh)"
                .to_owned()
        }
        _ if pr_list::is_unavailable(&err) => {
            "the project root is not in a git repository with a remote on a GitHub host".to_owned()
        }
        _ => err.to_string(),
    };
    anyhow::anyhow!("cannot read the pull request #{number}: {reason}")
}

/// The bead of the branch `branch` of a review (ARCHITECTURE 8.16,
/// `pr_list::linked_bead`): the bead of the session record with the
/// branch, else the bead of the branch name `bead/<id>` or `bead/<id>-<n>`
/// when `bd` has it. A pull request from a fork has no bead, so the caller
/// gives no branch for it ([`pr_list::OpenPullRequest::session_branch`]). When `bd`
/// fails, a warning goes to stderr and the review has no bead.
async fn bead_of(
    beads: &dyn BeadsClient,
    sessions: &[SessionView],
    branch: &str,
) -> Option<String> {
    if let Some(id) = pr_list::linked_bead(branch, sessions, |_| None) {
        return Some(id.to_owned());
    }
    let ids: Vec<BeadId> = pr_list::branch_bead_ids(branch)
        .into_iter()
        .map(BeadId::from)
        .collect();
    if ids.is_empty() {
        return None;
    }
    let known = match beads.list_some(&ids).await {
        Ok(known) => known,
        Err(err) => {
            report!(
                "warning: cannot read the bead of the branch {branch}, so the review has no \
                 bead: {err}"
            );
            return None;
        }
    };
    pr_list::bead_of_branch(branch, |part| {
        known
            .iter()
            .find(|bead| bead.id.as_str() == part)
            .map(|bead| bead.id.as_str().to_owned())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use beadmux_beads::BeadsError;
    use beadmux_beads::fake::{FakeBeadsClient, FakeOp, bead};
    use beadmux_core::pr_list::OpenPullRequest;
    use beadmux_core::{AgentSession, AgentStatus, Worktree};
    use chrono::{TimeZone, Utc};

    fn pr(head: &str, cross_repository: bool) -> OpenPullRequest {
        let at = Utc.with_ymd_and_hms(2026, 12, 5, 10, 0, 0).unwrap();
        OpenPullRequest {
            number: 7,
            title: "Fix the parser".to_owned(),
            url: "https://example.test/pull/7".to_owned(),
            head: head.to_owned(),
            head_oid: "a".repeat(40),
            base: "main".to_owned(),
            author: "me".to_owned(),
            draft: false,
            cross_repository,
            review: None,
            checks: None,
            updated_at: at,
            created_at: at,
        }
    }

    /// An exited session of the bead `bead_id` with a worktree on `branch`.
    fn session(bead_id: &str, branch: &str) -> SessionView {
        let at = Utc.with_ymd_and_hms(2026, 12, 5, 10, 0, 0).unwrap();
        SessionView {
            session: AgentSession {
                name: "bdm-fix".to_owned(),
                bead_id: bead_id.to_owned(),
                agent: "claude".to_owned(),
                workdir: "/repo/.bdm/worktrees/bdm-fix".into(),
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
                worktree: Some(Worktree {
                    path: "/repo/.bdm/worktrees/bdm-fix".into(),
                    branch: branch.to_owned(),
                    chosen: true,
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

    #[tokio::test]
    async fn the_bead_comes_from_a_session_record_then_from_the_branch_name() {
        let beads = FakeBeadsClient::with_beads(vec![bead("x-1", "One"), bead("y", "Two")]);
        let records = [session("y", "bug/fix")];
        let of = |head: &str, fork: bool| {
            let pr = pr(head, fork);
            let beads = &beads;
            let records = &records;
            async move {
                let branch = pr.session_branch()?;
                bead_of(beads, records, branch).await
            }
        };
        // The session record wins, and `bd` gets no call.
        assert_eq!(of("bug/fix", false).await.as_deref(), Some("y"));
        assert_eq!(beads.calls(FakeOp::ListSome), 0);
        // A branch outside `bead/` and a fork have no bead.
        assert_eq!(of("feature/x-1", false).await, None);
        assert_eq!(of("bead/x-1", true).await, None);
        assert_eq!(beads.calls(FakeOp::ListSome), 0);
        // The full part wins. `bd` gets one call for both parts.
        assert_eq!(of("bead/x-1-2", false).await.as_deref(), Some("x-1"));
        assert_eq!(
            beads.list_some_calls(),
            [vec![BeadId::from("x-1-2"), BeadId::from("x-1")]]
        );
        assert_eq!(of("bead/x-1", false).await.as_deref(), Some("x-1"));
        assert_eq!(of("bead/z", false).await, None);

        let error = BeadsError::NotInstalled {
            program: "bd".to_owned(),
        };
        beads.fail_next(FakeOp::ListSome, error);
        assert_eq!(of("bead/x-1", false).await, None);
    }

    #[test]
    fn a_missing_gh_and_a_pull_request_that_is_not_open_give_clear_errors() {
        let text = |err| format!("{:#}", view_error(7, err));
        assert_eq!(
            text(PullRequestError::NotInstalled("gh")),
            "cannot read the pull request #7: gh is not installed. bdm review reads the pull \
             request with the GitHub CLI (gh)"
        );
        let no_remote = PullRequestError::Failed {
            command: "gh pr view 7".to_owned(),
            message: "no git remotes found".to_owned(),
        };
        assert_eq!(
            text(no_remote),
            "cannot read the pull request #7: the project root is not in a git repository with \
             a remote on a GitHub host"
        );
        let login = PullRequestError::Failed {
            command: "gh pr view 7".to_owned(),
            message: "HTTP 401: Bad credentials".to_owned(),
        };
        assert_eq!(
            text(login),
            "cannot read the pull request #7: `gh pr view 7` failed: HTTP 401: Bad credentials"
        );
        let closed = PullRequestError::NotOpen {
            number: 7,
            state: "closed".to_owned(),
        };
        assert_eq!(text(closed), "the pull request #7 is closed, not open");
        assert_eq!(
            text(PullRequestError::UnknownPullRequest(7)),
            "the repository has no pull request #7"
        );
    }
}

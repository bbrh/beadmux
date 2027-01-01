//! `bdm prs`: the open pull requests of the repository with their beads and
//! agent sessions, as a table or as JSON (ARCHITECTURE 8.16). The command
//! runs `gh pr list` at each run, so an agent gets this data without `gh`.
//! It changes no bead and no pull request. The runtime updates the session
//! records as for `bdm ls`.

use std::collections::{BTreeSet, HashSet};
use std::path::Path;
use std::process::ExitCode;

use anyhow::Context as _;
use beadmux_beads::{BeadId, BeadsClient};
use beadmux_core::config::PrScope;
use beadmux_core::pr_list::{self, Checks, OpenPullRequest, ReviewDecision};
use beadmux_core::pull_request::{PullRequestError, Runner, SystemRunner};
use beadmux_core::runtime::SessionView;
use chrono::{DateTime, Utc};
use serde::Serialize;

use super::ls::aligned;
use crate::context::AppContext;

/// A cell without a value.
const NONE_CELL: &str = "-";

/// Runs the command.
pub async fn run(ctx: &AppContext, json: bool, all: bool) -> anyhow::Result<ExitCode> {
    let runtime = ctx.require_runtime()?;
    let scope = scope(ctx.config.ui.pull_requests, all);
    let runner = SystemRunner::default();
    let (prs, beads) = load(&runner, ctx.beads.as_ref(), &ctx.project_root, scope).await?;
    let sessions = runtime.sessions().borrow().clone();
    let linked = link(&prs, &sessions, &beads);
    if json {
        println!("{}", render_json(&linked)?);
    } else {
        print!("{}", render_table(&linked, scope));
    }
    Ok(ExitCode::SUCCESS)
}

/// The pull requests of all authors with `--all` or with
/// `ui.pull_requests = "all"`, else the pull requests of the `gh` user.
/// The setting `off` turns off only the list of the TUI.
fn scope(setting: PrScope, all: bool) -> PrScope {
    if all || setting == PrScope::All {
        PrScope::All
    } else {
        PrScope::Mine
    }
}

/// The open pull requests of `scope`, and the ids of their beads that `bd`
/// knows. One `bd` call looks up all parts of the head branches that
/// [`pr_list::bead_of_branch`] can use.
async fn load(
    runner: &impl Runner,
    beads: &dyn BeadsClient,
    root: &Path,
    scope: PrScope,
) -> anyhow::Result<(Vec<OpenPullRequest>, HashSet<String>)> {
    let prs = pr_list::list(runner, root, scope)
        .await
        .map_err(list_error)?;
    let parts: BTreeSet<&str> = prs
        .iter()
        .filter_map(OpenPullRequest::session_branch)
        .flat_map(pr_list::branch_bead_ids)
        .collect();
    let ids: Vec<BeadId> = parts.into_iter().map(BeadId::from).collect();
    let known = beads
        .list_some(&ids)
        .await
        .context("cannot read the beads of the pull requests")?;
    let known = known.into_iter().map(|bead| bead.id.0).collect();
    Ok((prs, known))
}

/// The error of the list. A missing `gh` and a project without a GitHub
/// remote ([`pr_list::is_unavailable`]) get a message that tells the cause.
fn list_error(err: PullRequestError) -> anyhow::Error {
    if !pr_list::is_unavailable(&err) {
        return anyhow::Error::new(err).context("cannot list the pull requests");
    }
    let reason = match err {
        PullRequestError::Failed { message, .. } => format!(
            "the project root is not a git repository with a remote on a GitHub host ({message})"
        ),
        other => format!("{other}. Install gh and run `gh auth login`"),
    };
    anyhow::anyhow!("cannot list the pull requests: {reason}")
}

/// One open pull request with its bead and its agent sessions.
struct Linked<'a> {
    pr: &'a OpenPullRequest,
    bead: Option<&'a str>,
    /// The session whose worktree has the head branch.
    session: Option<&'a SessionView>,
    /// The review sessions, the oldest first.
    reviews: Vec<&'a SessionView>,
}

/// Links each pull request to its bead and its sessions with the functions
/// of the TUI (ARCHITECTURE 8.16, 8.17). `beads` has the bead ids that `bd`
/// knows.
fn link<'a>(
    prs: &'a [OpenPullRequest],
    sessions: &'a [SessionView],
    beads: &'a HashSet<String>,
) -> Vec<Linked<'a>> {
    prs.iter()
        .map(|pr| {
            let mut reviews: Vec<&SessionView> = sessions
                .iter()
                .filter(|view| pr_list::is_review_of(&view.session, pr.number))
                .collect();
            reviews.sort_by(|a, b| {
                (a.session.created_at, &a.session.name)
                    .cmp(&(b.session.created_at, &b.session.name))
            });
            Linked {
                pr,
                bead: pr_list::pr_bead(pr, sessions, |part| beads.get(part).map(String::as_str)),
                session: pr_list::pr_session(pr, sessions),
                reviews,
            }
        })
        .collect()
}

/// The status of a session in the output: `starting`, `running`,
/// `waiting`, `idle`, `exited` or `unknown`.
fn status(view: &SessionView) -> String {
    view.status.label().to_lowercase()
}

/// One pull request in the JSON output.
#[derive(Debug, Serialize)]
struct JsonPr<'a> {
    number: u64,
    title: &'a str,
    url: &'a str,
    head: &'a str,
    head_oid: &'a str,
    base: &'a str,
    author: &'a str,
    draft: bool,
    cross_repository: bool,
    /// `approved`, `changes_requested`, `review_required`, or `null` when
    /// the repository needs no review.
    review_decision: Option<ReviewDecision>,
    /// `passing`, `failing`, `pending`, `none_passed`, or `null` without
    /// checks.
    checks: Option<Checks>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    /// `null` for a pull request without a bead, and for a fork.
    bead_id: Option<&'a str>,
    /// The agent session whose worktree has the head branch, else `null`.
    session: Option<&'a str>,
    review_sessions: Vec<JsonReview<'a>>,
}

/// One review session of a pull request in the JSON output.
#[derive(Debug, Serialize)]
struct JsonReview<'a> {
    session: &'a str,
    agent: &'a str,
    status: String,
}

fn render_json(prs: &[Linked<'_>]) -> serde_json::Result<String> {
    let rows: Vec<JsonPr<'_>> = prs
        .iter()
        .map(|linked| {
            let pr = linked.pr;
            JsonPr {
                number: pr.number,
                title: &pr.title,
                url: &pr.url,
                head: &pr.head,
                head_oid: &pr.head_oid,
                base: &pr.base,
                author: &pr.author,
                draft: pr.draft,
                cross_repository: pr.cross_repository,
                review_decision: pr.review,
                checks: pr.checks,
                created_at: pr.created_at,
                updated_at: pr.updated_at,
                bead_id: linked.bead,
                session: linked.session.map(|view| view.session.name.as_str()),
                review_sessions: linked
                    .reviews
                    .iter()
                    .map(|view| JsonReview {
                        session: &view.session.name,
                        agent: &view.session.agent,
                        status: status(view),
                    })
                    .collect(),
            }
        })
        .collect();
    serde_json::to_string_pretty(&rows)
}

fn render_table(prs: &[Linked<'_>], scope: PrScope) -> String {
    if prs.is_empty() {
        let text = match scope {
            PrScope::All => "No open pull requests.\n",
            _ => "No open pull requests of the gh user. Give --all for all authors.\n",
        };
        return text.to_owned();
    }
    let header = ["#", "CHECKS", "REVIEW", "BEAD", "AGENTS", "TITLE"].map(str::to_owned);
    let mut table = vec![Vec::from(header)];
    table.extend(prs.iter().map(|linked| {
        let pr = linked.pr;
        let checks = match pr.checks {
            Some(Checks::Passing) => "passing",
            Some(Checks::Failing) => "failing",
            Some(Checks::Pending) => "pending",
            Some(Checks::NonePassed) => "none passed",
            None => NONE_CELL,
        };
        let review = match pr.review {
            _ if pr.draft => "draft",
            Some(ReviewDecision::Approved) => "approved",
            Some(ReviewDecision::ChangesRequested) => "changes",
            Some(ReviewDecision::ReviewRequired) => "required",
            None => NONE_CELL,
        };
        let agents: Vec<String> = linked
            .session
            .into_iter()
            .chain(linked.reviews.iter().copied())
            .map(|view| format!("{} ({})", view.session.name, status(view)))
            .collect();
        let agents = if agents.is_empty() {
            NONE_CELL.to_owned()
        } else {
            agents.join(", ")
        };
        vec![
            format!("#{}", pr.number),
            checks.to_owned(),
            review.to_owned(),
            linked.bead.unwrap_or(NONE_CELL).to_owned(),
            agents,
            pr.title.clone(),
        ]
    }));
    aligned(&table)
}

#[cfg(test)]
mod tests {
    use super::*;
    use beadmux_beads::fake::{FakeBeadsClient, FakeOp, bead};
    use beadmux_core::pull_request::{Call, Finished};
    use beadmux_core::{AgentSession, AgentStatus, Review, Worktree};
    use std::sync::Mutex;

    /// A fake `gh`: gives one answer to each call, or `None` as a missing
    /// `gh`, and keeps the command lines.
    struct FakeGh {
        answer: Option<Finished>,
        calls: Mutex<Vec<String>>,
    }

    impl FakeGh {
        fn new(success: bool, stdout: &str, stderr: &str) -> Self {
            Self {
                answer: Some(Finished {
                    success,
                    stdout: stdout.to_owned(),
                    stderr: stderr.to_owned(),
                    ..Finished::default()
                }),
                calls: Mutex::new(Vec::new()),
            }
        }

        fn missing() -> Self {
            Self {
                answer: None,
                calls: Mutex::new(Vec::new()),
            }
        }

        fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl Runner for FakeGh {
        async fn run(&self, call: &Call) -> Result<Finished, PullRequestError> {
            self.calls.lock().unwrap().push(call.shown());
            self.answer
                .clone()
                .ok_or(PullRequestError::NotInstalled("gh"))
        }
    }

    /// The output of `gh pr list`, not in the order of the changes: a
    /// branch of a bead, a branch that the operator chose, a fork with the
    /// same branch, and a branch of a bead that `bd` does not know.
    const OUTPUT: &str = r#"[
      {"number": 7, "title": "Fix the parser", "url": "https://example.test/pull/7",
       "headRefName": "bead/x.1", "headRefOid": "abc", "baseRefName": "main",
       "isDraft": false, "isCrossRepository": false, "author": {"login": "me"},
       "reviewDecision": "REVIEW_REQUIRED", "statusCheckRollup": [{"status": "IN_PROGRESS"}],
       "updatedAt": "2026-12-05T10:00:00Z", "createdAt": "2026-12-04T08:15:00Z"},
      {"number": 8, "title": "Invoice\u001b[31m export", "url": "https://example.test/pull/8",
       "headRefName": "bug/invoice", "headRefOid": "def", "baseRefName": "main",
       "isDraft": false, "isCrossRepository": false, "author": {"login": "me"},
       "reviewDecision": "APPROVED",
       "statusCheckRollup": [{"status": "COMPLETED", "conclusion": "SUCCESS"}],
       "updatedAt": "2026-12-05T12:00:00Z", "createdAt": "2026-12-05T09:00:00Z"},
      {"number": 9, "title": "From a fork", "url": "https://example.test/pull/9",
       "headRefName": "bug/invoice", "headRefOid": "123", "baseRefName": "main",
       "isDraft": true, "isCrossRepository": true, "author": {"login": "octocat"},
       "reviewDecision": "", "statusCheckRollup": [],
       "updatedAt": "2026-12-05T11:00:00Z", "createdAt": "2026-12-05T11:00:00Z"},
      {"number": 10, "title": "Old work", "url": "https://example.test/pull/10",
       "headRefName": "bead/gone.1-2", "headRefOid": "456", "baseRefName": "main",
       "isDraft": false, "isCrossRepository": false, "author": {"login": "me"},
       "reviewDecision": "CHANGES_REQUESTED", "statusCheckRollup": [{"state": "FAILURE"}],
       "updatedAt": "2026-12-01T10:00:00Z", "createdAt": "2026-12-01T09:00:00Z"}
    ]"#;

    /// A session record. `branch` gives a worktree, and `review` makes a
    /// review session in a detached worktree.
    fn view(
        name: &str,
        bead: &str,
        branch: Option<&str>,
        review: Option<u64>,
        status: AgentStatus,
        created: &str,
    ) -> SessionView {
        let created_at = created.parse().unwrap();
        let branch = if review.is_some() { Some("") } else { branch };
        SessionView {
            session: AgentSession {
                name: name.to_owned(),
                bead_id: bead.to_owned(),
                agent: "claude".to_owned(),
                workdir: "/repo".into(),
                agent_session_id: None,
                created_at,
                resumed_at: None,
                start_prompt: false,
                ended_at: None,
                exit_code: None,
                review: review.map(|number| Review {
                    number,
                    url: format!("https://example.test/pull/{number}"),
                    head_oid: "abc".to_owned(),
                }),
                branch_review: None,
                validation: None,
                reading: None,
                worktree: branch.map(|branch| Worktree {
                    path: format!("/repo/.bdm/worktrees/{name}").into(),
                    branch: branch.to_owned(),
                    chosen: !branch.starts_with("bead/"),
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
            status,
            attached: false,
            last_activity: created_at,
            worktree_state: None,
            root_changes: None,
            pane_title: None,
        }
    }

    /// The session of the chosen branch, two review sessions of #7 (the
    /// newer one first) and a project session.
    fn sessions() -> Vec<SessionView> {
        vec![
            view(
                "bdm-bug-invoice",
                "x.2",
                Some("bug/invoice"),
                None,
                AgentStatus::Idle,
                "2026-12-05T08:00:00Z",
            ),
            view(
                "bdm-pr7-repo-2",
                "x.1",
                None,
                Some(7),
                AgentStatus::Running,
                "2026-12-05T10:30:00Z",
            ),
            view(
                "bdm-pr7-repo",
                "x.1",
                None,
                Some(7),
                AgentStatus::Exited { code: Some(0) },
                "2026-12-05T10:10:00Z",
            ),
            view(
                "bdm-root-repo",
                "",
                None,
                None,
                AgentStatus::Idle,
                "2026-12-05T07:00:00Z",
            ),
        ]
    }

    fn fake_beads() -> FakeBeadsClient {
        FakeBeadsClient::with_beads(vec![bead("x.1", "Parser"), bead("y.1", "Other")])
    }

    #[test]
    fn the_scope_is_mine_unless_all_is_asked() {
        assert_eq!(scope(PrScope::Mine, false), PrScope::Mine);
        assert_eq!(scope(PrScope::Off, false), PrScope::Mine);
        assert_eq!(scope(PrScope::All, false), PrScope::All);
        assert_eq!(scope(PrScope::Mine, true), PrScope::All);
        assert_eq!(scope(PrScope::Off, true), PrScope::All);
    }

    #[tokio::test]
    async fn the_json_has_the_fields_the_links_and_the_newest_change_first() {
        let gh = FakeGh::new(true, OUTPUT, "");
        let beads = fake_beads();
        let (prs, known) = load(&gh, &beads, Path::new("/repo"), PrScope::Mine)
            .await
            .unwrap();
        assert!(gh.calls()[0].ends_with(" --author @me"), "{:?}", gh.calls());
        // One `bd` call with the parts of the branches that are not forks.
        let asked: Vec<Vec<BeadId>> =
            vec![["gone.1", "gone.1-2", "x.1"].map(BeadId::from).to_vec()];
        assert_eq!(beads.list_some_calls(), asked);

        let sessions = sessions();
        let value: serde_json::Value =
            serde_json::from_str(&render_json(&link(&prs, &sessions, &known)).unwrap()).unwrap();
        let numbers: Vec<u64> = value
            .as_array()
            .unwrap()
            .iter()
            .map(|pr| pr["number"].as_u64().unwrap())
            .collect();
        assert_eq!(numbers, [8, 9, 7, 10]);
        let mut keys: Vec<&str> = value[0]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        let mut expected = [
            "number",
            "title",
            "url",
            "head",
            "head_oid",
            "base",
            "author",
            "draft",
            "cross_repository",
            "review_decision",
            "checks",
            "created_at",
            "updated_at",
            "bead_id",
            "session",
            "review_sessions",
        ];
        expected.sort_unstable();
        assert_eq!(keys, expected);

        // A branch that the operator chose: the session record gives the
        // bead and the session. The control characters are gone.
        let chosen = &value[0];
        assert_eq!(chosen["title"], "Invoice [31m export");
        assert_eq!(chosen["url"], "https://example.test/pull/8");
        assert_eq!(chosen["head"], "bug/invoice");
        assert_eq!(chosen["head_oid"], "def");
        assert_eq!(chosen["base"], "main");
        assert_eq!(chosen["author"], "me");
        assert_eq!(chosen["draft"], false);
        assert_eq!(chosen["cross_repository"], false);
        assert_eq!(chosen["review_decision"], "approved");
        assert_eq!(chosen["checks"], "passing");
        assert_eq!(chosen["created_at"], "2026-12-05T09:00:00Z");
        assert_eq!(chosen["updated_at"], "2026-12-05T12:00:00Z");
        assert_eq!(chosen["bead_id"], "x.2");
        assert_eq!(chosen["session"], "bdm-bug-invoice");
        assert_eq!(chosen["review_sessions"], serde_json::json!([]));

        // A fork never links, also with the branch of a session.
        let null = serde_json::Value::Null;
        let fork = &value[1];
        assert_eq!(fork["cross_repository"], true);
        assert_eq!(fork["draft"], true);
        assert_eq!(fork["review_decision"], null);
        assert_eq!(fork["checks"], null);
        assert_eq!(fork["bead_id"], null);
        assert_eq!(fork["session"], null);

        // The branch bead/<id> of a bead that bd knows gives the bead. The
        // review sessions come the oldest first, with their status.
        let reviewed = &value[2];
        assert_eq!(reviewed["bead_id"], "x.1");
        assert_eq!(reviewed["session"], null);
        assert_eq!(reviewed["review_decision"], "review_required");
        assert_eq!(reviewed["checks"], "pending");
        assert_eq!(
            reviewed["review_sessions"],
            serde_json::json!([
                {"session": "bdm-pr7-repo", "agent": "claude", "status": "exited"},
                {"session": "bdm-pr7-repo-2", "agent": "claude", "status": "running"},
            ])
        );

        // bd does not know the bead of the branch.
        let unknown = &value[3];
        assert_eq!(unknown["bead_id"], null);
        assert_eq!(unknown["review_decision"], "changes_requested");
        assert_eq!(unknown["checks"], "failing");

        assert_eq!(render_json(&[]).unwrap(), "[]");
    }

    #[tokio::test]
    async fn the_table_has_the_checks_the_review_the_bead_and_the_agents() {
        let gh = FakeGh::new(true, OUTPUT, "");
        let beads = fake_beads();
        let (prs, known) = load(&gh, &beads, Path::new("/repo"), PrScope::All)
            .await
            .unwrap();
        assert!(!gh.calls()[0].contains("--author"), "{:?}", gh.calls());
        let sessions = sessions();
        let expected = "\
#    CHECKS   REVIEW    BEAD  AGENTS                                           TITLE
#8   passing  approved  x.2   bdm-bug-invoice (idle)                           Invoice [31m export
#9   -        draft     -     -                                                From a fork
#7   pending  required  x.1   bdm-pr7-repo (exited), bdm-pr7-repo-2 (running)  Fix the parser
#10  failing  changes   -     -                                                Old work
";
        let table = render_table(&link(&prs, &sessions, &known), PrScope::All);
        assert_eq!(table, expected);
        assert_eq!(render_table(&[], PrScope::All), "No open pull requests.\n");
        assert!(render_table(&[], PrScope::Mine).contains("--all"));
    }

    #[tokio::test]
    async fn skipped_checks_alone_do_not_show_as_passing() {
        let output = OUTPUT.replace(r#""conclusion": "SUCCESS""#, r#""conclusion": "SKIPPED""#);
        let gh = FakeGh::new(true, &output, "");
        let (prs, known) = load(&gh, &fake_beads(), Path::new("/repo"), PrScope::All)
            .await
            .unwrap();
        let linked = link(&prs, &[], &known);
        let value: serde_json::Value =
            serde_json::from_str(&render_json(&linked).unwrap()).unwrap();
        assert_eq!(value[0]["checks"], "none_passed");
        let table = render_table(&linked, PrScope::All);
        assert!(table.contains("#8   none passed  approved"), "{table}");
        assert!(!table.contains("passing"), "{table}");
    }

    #[tokio::test]
    async fn the_table_and_the_json_have_no_hidden_character() {
        use beadmux_core::{NORMAL, SAMPLES};
        let title = |raw: String| async move {
            let output = OUTPUT.replace("Fix the parser", &raw);
            let gh = FakeGh::new(true, &output, "");
            let (prs, known) = load(&gh, &fake_beads(), Path::new("/repo"), PrScope::All)
                .await
                .unwrap();
            let linked = link(&prs, &[], &known);
            let json = render_json(&linked).unwrap();
            let rows: serde_json::Value = serde_json::from_str(&json).unwrap();
            let row = rows.as_array().unwrap().iter().find(|r| r["number"] == 7);
            let title = row.unwrap()["title"].as_str().unwrap().to_owned();
            (title, render_table(&linked, PrScope::All))
        };
        for c in SAMPLES {
            let separator = matches!(c, '\u{2028}' | '\u{2029}');
            let clean = if separator { "Fix  it" } else { "Fix it" };
            let (json, table) = title(format!("Fix {c}it")).await;
            assert_eq!(json, clean, "{c:?}");
            assert!(table.contains(&format!("  {clean}\n")), "{c:?}\n{table}");
            assert!(!table.contains(c), "{c:?}\n{table}");
        }
        let (json, table) = title(NORMAL.to_owned()).await;
        assert_eq!(json, NORMAL);
        assert!(table.contains(NORMAL), "{table}");
    }

    #[tokio::test]
    async fn a_missing_gh_and_a_project_without_github_give_a_clear_error() {
        let beads = fake_beads();
        let dir = Path::new("/repo");
        let message = |err: anyhow::Error| format!("{err:#}");

        let err = load(&FakeGh::missing(), &beads, dir, PrScope::Mine)
            .await
            .unwrap_err();
        assert_eq!(
            message(err),
            "cannot list the pull requests: gh is not installed. \
             Install gh and run `gh auth login`"
        );

        let stderr = "none of the git remotes configured for this repository point to a \
                      known GitHub host. To tell gh about a new GitHub host, please use \
                      `gh auth login`\n";
        let gh = FakeGh::new(false, "", stderr);
        let err = load(&gh, &beads, dir, PrScope::Mine).await.unwrap_err();
        assert_eq!(
            message(err),
            format!(
                "cannot list the pull requests: the project root is not a git repository \
                 with a remote on a GitHub host ({})",
                stderr.trim()
            )
        );

        // Other errors keep the command line of gh.
        let gh = FakeGh::new(false, "", "HTTP 401: Bad credentials\n");
        let err = message(load(&gh, &beads, dir, PrScope::Mine).await.unwrap_err());
        assert!(
            err.starts_with("cannot list the pull requests: `gh pr list --state open"),
            "{err}"
        );
        assert!(err.ends_with("failed: HTTP 401: Bad credentials"), "{err}");
        assert_eq!(beads.calls(FakeOp::ListSome), 0);

        // A failed bd call is an error too.
        beads.fail_next(FakeOp::ListSome, beadmux_beads::BeadsError::Closed);
        let gh = FakeGh::new(true, OUTPUT, "");
        let err = message(load(&gh, &beads, dir, PrScope::Mine).await.unwrap_err());
        assert_eq!(
            err,
            "cannot read the beads of the pull requests: the beads client stopped"
        );
    }
}

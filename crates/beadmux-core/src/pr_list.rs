//! The open and merged pull requests of the repository (ARCHITECTURE 8.16).
//!
//! [`list`] runs `gh pr list` in the project root with the `gh` login of the
//! user, and [`view`] runs `gh pr view` for one pull request. The head
//! branch links a pull request to its bead: the branch of a session record,
//! else a branch `bead/<id>` or `bead/<id>-<n>` ([`pr_bead`],
//! [`bead_of_branch`]). The review session records link it to their review
//! agents ([`is_review_of`], 8.17). The TUI and `bdm prs` both use
//! [`pr_bead`] and [`is_review_of`]. Only `bdm prs` uses [`pr_session`]: the
//! agent session of the head branch. The title, the author and the branch
//! names come from the git host, so they are untrusted text: [`list`] and
//! [`view`] remove the control characters.

use std::path::Path;

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::agent::prompt::ReviewBrief;
use crate::config::PrScope;
use crate::github::{self, CheckState, PullFacts, PullState, RawCheck};
use crate::hidden::{plain_line, plain_name};
use crate::pull_request::{Call, Program, PullRequestError, Runner};
use crate::runtime::SessionView;
use crate::session::model::AgentSession;
use crate::worktree::BRANCH_PREFIX;

/// The most pull requests in the list.
pub const LIST_LIMIT: u32 = 50;

/// The most merged pull requests in the list. Without `--limit`, `gh` gives
/// only 30.
pub const MERGED_LIMIT: usize = 200;

/// The fields of `gh pr list --json`.
const FIELDS: &str = "number,title,url,headRefName,headRefOid,baseRefName,isDraft,\
                      isCrossRepository,author,reviewDecision,statusCheckRollup,updatedAt,createdAt";
const MERGED_FIELDS: &str = "number,title,url,mergedAt,author,headRefName,isCrossRepository";

/// The field of [`FIELDS`] with the checks.
const CHECKS_FIELD: &str = ",statusCheckRollup";

/// The texts of `gh` for a token that cannot read the checks. A fine-grained
/// token cannot read the check runs of a private repository.
const CHECKS_DENIED: [&str; 2] = [
    "Resource not accessible by personal access token",
    "statusCheckRollup",
];

/// The text of `gh pr view <number>` for a number without a pull request.
const UNKNOWN_NUMBER: &str = "Could not resolve to a PullRequest";

/// The texts of `gh` for a directory without a repository on a GitHub host.
const NOT_GITHUB: [&str; 3] = [
    "none of the git remotes configured for this repository point to a known GitHub host",
    "no git remotes found",
    "not a git repository",
];

/// The review decision of a pull request. JSON: `approved`,
/// `changes_requested` or `review_required`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewDecision {
    Approved,
    ChangesRequested,
    ReviewRequired,
}

/// The summary of the checks of the head commit, only for the display. It is
/// no evidence: `gh pr list` does not tell if it gives all checks, and the
/// summary does not know the required ones. A promotion and a publish read the
/// checks of the exact commit themselves. JSON: `passing`, `failing`,
/// `pending` or `none_passed`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Checks {
    /// A check passed, and each other one passed or was skipped.
    Passing,
    /// A check failed, or ended without a result: cancelled, timed out, stale.
    Failing,
    /// A check did not finish, and no check failed.
    Pending,
    /// All checks were skipped or neutral.
    NonePassed,
}

/// One open pull request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenPullRequest {
    pub number: u64,
    pub title: String,
    pub url: String,
    /// The head branch, for example `bead/x`.
    pub head: String,
    /// The commit of the head branch.
    pub head_oid: String,
    /// The base branch, for example `main`.
    pub base: String,
    /// The login of the author, for example `octocat` or `app/dependabot`.
    pub author: String,
    pub draft: bool,
    /// The head branch is in a fork. It never links to a bead.
    pub cross_repository: bool,
    /// `None` when the repository needs no review.
    pub review: Option<ReviewDecision>,
    /// `None` when the head commit has no checks.
    pub checks: Option<Checks>,
    pub updated_at: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
}

/// One pull request that the repository merged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergedPullRequest {
    pub number: u64,
    pub title: String,
    pub url: String,
    pub merged_at: DateTime<Utc>,
    pub author: String,
    pub head: String,
    pub cross_repository: bool,
}

impl OpenPullRequest {
    /// The head branch when it can be a session branch: a branch of the
    /// repository, not of a fork. A session can have a branch that the
    /// operator chose, so the branch can be outside `bead/`.
    pub fn session_branch(&self) -> Option<&str> {
        (!self.cross_repository).then_some(self.head.as_str())
    }

    /// The data of the pull request for the prompt of a review agent (8.17).
    /// The TUI and `bdm review` use it.
    pub fn review_brief(&self) -> ReviewBrief {
        ReviewBrief {
            number: self.number,
            title: self.title.clone(),
            url: self.url.clone(),
            head: self.head.clone(),
            base: self.base.clone(),
            head_oid: self.head_oid.clone(),
        }
    }
}

/// The open pull requests of the repository in `dir`, the newest change
/// first. [`PrScope::Mine`] gives only the pull requests of the `gh` user.
/// [`PrScope::Off`] gives an empty list and runs nothing. When the token
/// cannot read the checks, the pull requests have no checks.
pub async fn list<R: Runner>(
    runner: &R,
    dir: &Path,
    scope: PrScope,
) -> Result<Vec<OpenPullRequest>, PullRequestError> {
    let limit = LIST_LIMIT.to_string();
    let args = |fields| {
        vec![
            "pr", "list", "--state", "open", "--limit", &limit, "--json", fields,
        ]
    };
    let raw: Vec<RawPullRequest> = match query(runner, dir, scope, args(FIELDS)).await {
        Err(PullRequestError::Failed { message, .. }) if checks_denied(&message) => {
            let fields = FIELDS.replace(CHECKS_FIELD, "");
            query(runner, dir, scope, args(&fields)).await?
        }
        other => other?,
    };
    let mut list: Vec<_> = raw.into_iter().map(RawPullRequest::into_open).collect();
    list.sort_by(|a, b| (b.updated_at, b.number).cmp(&(a.updated_at, a.number)));
    Ok(list)
}

/// The open pull request `number` of the repository in `dir`: `gh pr view
/// <number> --json` with the fields of [`list`] and `state`, with the same
/// runner, environment and time limit. A pull request of each author
/// counts, and the setting `ui.pull_requests` does not apply: the operator
/// asks for this pull request. A closed or merged pull request gives
/// [`PullRequestError::NotOpen`], and a number without a pull request gives
/// [`PullRequestError::UnknownPullRequest`].
pub async fn view<R: Runner>(
    runner: &R,
    dir: &Path,
    number: u64,
) -> Result<OpenPullRequest, PullRequestError> {
    let text = number.to_string();
    let fields = format!("{FIELDS},state");
    let mut call = Call::new(Program::Gh, dir, &["pr", "view", &text, "--json", &fields]);
    let mut finished = runner.run(&call).await?;
    if !finished.success && checks_denied(&finished.stderr) {
        let fields = fields.replace(CHECKS_FIELD, "");
        call = Call::new(Program::Gh, dir, &["pr", "view", &text, "--json", &fields]);
        finished = runner.run(&call).await?;
    }
    if !finished.success {
        if finished.stderr.contains(UNKNOWN_NUMBER) {
            return Err(PullRequestError::UnknownPullRequest(number));
        }
        return Err(call.failed(&finished));
    }
    let raw: RawPullRequest =
        github::json(&finished.stdout).map_err(|err| call.unexpected(err.to_string()))?;
    match raw.facts.state() {
        Ok(PullState::Open) => Ok(raw.into_open()),
        Ok(state) => Err(PullRequestError::NotOpen {
            number,
            state: state.word().to_owned(),
        }),
        Err(err) => Err(call.unexpected(err.to_string())),
    }
}

/// Pull requests merged on or after `since` (UTC), at most [`MERGED_LIMIT`].
/// A list with this length can be incomplete.
pub async fn list_merged<R: Runner>(
    runner: &R,
    dir: &Path,
    scope: PrScope,
    since: NaiveDate,
) -> Result<Vec<MergedPullRequest>, PullRequestError> {
    let search = format!("merged:>={since}");
    let limit = MERGED_LIMIT.to_string();
    let args = vec![
        "pr",
        "list",
        "--state",
        "merged",
        "--limit",
        &limit,
        "--search",
        &search,
        "--json",
        MERGED_FIELDS,
    ];
    let raw: Vec<RawMerged> = query(runner, dir, scope, args).await?;
    Ok(raw
        .into_iter()
        .map(|pr| MergedPullRequest {
            number: pr.number,
            title: clean(&pr.title),
            url: clean(&pr.url),
            merged_at: pr.merged_at,
            author: pr.author.map(|a| clean(&a.login)).unwrap_or_default(),
            head: plain_name(&pr.facts.head_ref_name),
            cross_repository: pr.facts.is_cross_repository,
        })
        .collect())
}

async fn query<T: DeserializeOwned>(
    runner: &impl Runner,
    dir: &Path,
    scope: PrScope,
    mut args: Vec<&str>,
) -> Result<Vec<T>, PullRequestError> {
    match scope {
        PrScope::Off => return Ok(Vec::new()),
        PrScope::Mine => args.extend(["--author", "@me"]),
        PrScope::All => {}
    }
    let call = Call::new(Program::Gh, dir, &args);
    let finished = runner.run(&call).await?;
    if !finished.success {
        return Err(call.failed(&finished));
    }
    github::json(&finished.stdout).map_err(|err| call.unexpected(err.to_string()))
}

/// True when `stderr` of `gh` tells that the token cannot read the checks.
/// The command then runs again without the checks: a pull request without
/// its checks is better than no pull request.
fn checks_denied(stderr: &str) -> bool {
    CHECKS_DENIED.iter().all(|text| stderr.contains(text))
}

/// True when the error tells that the directory has no pull requests to
/// list: `gh` is not installed, or the repository has no remote on a GitHub
/// host. Other errors, for example a missing login, are problems to show.
pub fn is_unavailable(err: &PullRequestError) -> bool {
    match err {
        PullRequestError::NotInstalled(_) => true,
        PullRequestError::Failed { message, .. } => {
            NOT_GITHUB.iter().any(|text| message.contains(text))
        }
        _ => false,
    }
}

/// The bead of an open pull request: [`linked_bead`] of its head branch.
/// A pull request from a fork has no bead.
pub fn pr_bead<'a>(
    pr: &OpenPullRequest,
    sessions: &'a [SessionView],
    lookup: impl Fn(&str) -> Option<&'a str>,
) -> Option<&'a str> {
    linked_bead(pr.session_branch()?, sessions, lookup)
}

/// The agent session of an open pull request: the session of a bead whose
/// worktree has the head branch. A pull request from a fork has no
/// session.
pub fn pr_session<'a>(
    pr: &OpenPullRequest,
    sessions: &'a [SessionView],
) -> Option<&'a SessionView> {
    branch_session(pr.session_branch()?, sessions)
}

/// True when `session` is a review session of the pull request `number`
/// (ARCHITECTURE 8.17).
pub fn is_review_of(session: &AgentSession, number: u64) -> bool {
    session
        .review
        .as_ref()
        .is_some_and(|review| review.number == number)
}

/// A session record takes priority over a bead id in the branch name.
pub fn linked_bead<'a>(
    branch: &str,
    sessions: &'a [SessionView],
    lookup: impl Fn(&str) -> Option<&'a str>,
) -> Option<&'a str> {
    branch_session(branch, sessions)
        .map(|view| view.session.bead_id.as_str())
        .or_else(|| bead_of_branch(branch, lookup))
}

/// The session of a bead whose worktree has `branch`. The worktree of a
/// review session has no branch, so an empty branch has no session.
fn branch_session<'a>(branch: &str, sessions: &'a [SessionView]) -> Option<&'a SessionView> {
    if branch.is_empty() {
        return None;
    }
    sessions.iter().find(|view| {
        let session = &view.session;
        !session.bead_id.is_empty()
            && session
                .worktree
                .as_ref()
                .is_some_and(|w| w.branch == branch)
    })
}

/// The bead id of a session branch `bead/<part>` or `bead/<part>-<n>`.
/// `lookup` gives the bead id of a branch part (8.9: a bead id becomes a
/// valid branch part). The full part wins over a shorter part with the
/// suffix `-<n>`, because a bead id can end with `-<digits>`.
pub fn bead_of_branch<T>(branch: &str, lookup: impl Fn(&str) -> Option<T>) -> Option<T> {
    branch_bead_ids(branch).into_iter().find_map(lookup)
}

/// The parts of a session branch that [`bead_of_branch`] looks up, the
/// full part first: `bead/<part>` gives `<part>`, and `bead/<part>-<n>`
/// also gives the part without `-<n>`. A branch outside `bead/` gives none.
/// A caller that asks `bd` for the beads asks for these ids.
pub fn branch_bead_ids(branch: &str) -> Vec<&str> {
    let Some(part) = branch.strip_prefix(BRANCH_PREFIX) else {
        return Vec::new();
    };
    let mut ids = vec![part];
    if let Some((short, n)) = part.rsplit_once('-')
        && !n.is_empty()
        && n.bytes().all(|b| b.is_ascii_digit())
    {
        ids.push(short);
    }
    ids.retain(|id| !id.is_empty());
    ids
}

/// The output of `gh pr view --json`, and one element of `gh pr list --json`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawPullRequest {
    number: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    url: String,
    #[serde(flatten)]
    facts: PullFacts,
    #[serde(default)]
    author: Option<RawAuthor>,
    #[serde(default)]
    review_decision: Option<String>,
    #[serde(default)]
    status_check_rollup: Option<Vec<RawCheck>>,
    updated_at: DateTime<Utc>,
    created_at: DateTime<Utc>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawMerged {
    number: u64,
    title: String,
    url: String,
    merged_at: DateTime<Utc>,
    author: Option<RawAuthor>,
    #[serde(flatten)]
    facts: PullFacts,
}

#[derive(Deserialize)]
struct RawAuthor {
    #[serde(default)]
    login: String,
}

impl RawPullRequest {
    fn into_open(self) -> OpenPullRequest {
        let facts = self.facts;
        let name = |name: Option<String>| plain_name(&name.unwrap_or_default());
        OpenPullRequest {
            number: self.number,
            title: clean(&self.title),
            url: clean(&self.url),
            head: plain_name(&facts.head_ref_name),
            head_oid: name(facts.head_ref_oid),
            base: name(facts.base_ref_name),
            author: self.author.map(|a| clean(&a.login)).unwrap_or_default(),
            draft: facts.is_draft.unwrap_or_default(),
            cross_repository: facts.is_cross_repository,
            review: match self.review_decision.as_deref() {
                Some("APPROVED") => Some(ReviewDecision::Approved),
                Some("CHANGES_REQUESTED") => Some(ReviewDecision::ChangesRequested),
                Some("REVIEW_REQUIRED") => Some(ReviewDecision::ReviewRequired),
                _ => None,
            },
            checks: summary(self.status_check_rollup.as_deref().unwrap_or_default()),
            updated_at: self.updated_at,
            created_at: self.created_at,
        }
    }
}

/// The summary of the checks: a failure wins, then a check that did not
/// finish.
fn summary(checks: &[RawCheck]) -> Option<Checks> {
    let states: Vec<CheckState> = checks.iter().map(RawCheck::state).collect();
    let has = |state| states.contains(&state);
    if states.is_empty() {
        None
    } else if has(CheckState::Failed) || has(CheckState::Unclear) {
        Some(Checks::Failing)
    } else if has(CheckState::Pending) {
        Some(Checks::Pending)
    } else if has(CheckState::Passed) {
        Some(Checks::Passing)
    } else {
        Some(Checks::NonePassed)
    }
}

/// Untrusted text without control characters and without hidden characters
/// ([`plain_line`]).
pub(crate) fn clean(text: &str) -> String {
    plain_line(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::github::fixtures::{self, Answer};
    use crate::pull_request::Finished;
    use std::sync::Mutex;

    /// Gives the answers in sequence, then the last answer again, and keeps
    /// the calls.
    struct Fake {
        answers: Vec<Finished>,
        calls: Mutex<Vec<Call>>,
    }

    impl Fake {
        fn new(success: bool, stdout: &str, stderr: &str) -> Self {
            Self {
                answers: Vec::new(),
                calls: Mutex::new(Vec::new()),
            }
            .then(success, stdout, stderr)
        }

        fn then(mut self, success: bool, stdout: &str, stderr: &str) -> Self {
            self.answers.push(Finished {
                success,
                stdout: stdout.to_owned(),
                stderr: stderr.to_owned(),
                ..Finished::default()
            });
            self
        }

        fn lines(&self) -> Vec<String> {
            self.calls.lock().unwrap().iter().map(Call::shown).collect()
        }
    }

    impl Runner for Fake {
        async fn run(&self, call: &Call) -> Result<Finished, PullRequestError> {
            let mut calls = self.calls.lock().unwrap();
            let answer = &self.answers[calls.len().min(self.answers.len() - 1)];
            calls.push(call.clone());
            Ok(answer.clone())
        }
    }

    const OUTPUT: &str = r#"[
      {"number": 7, "title": "Fix\tthe\u001b[31m parser", "url": "https://example.test/pull/7",
       "headRefName": "bead/x.1", "headRefOid": "abc", "baseRefName": "main",
       "isDraft": false, "isCrossRepository": false, "author": {"login": "me", "is_bot": false},
       "reviewDecision": "REVIEW_REQUIRED",
       "statusCheckRollup": [
         {"__typename": "CheckRun", "status": "COMPLETED", "conclusion": "SUCCESS"},
         {"__typename": "StatusContext", "state": "PENDING"}
       ],
       "updatedAt": "2026-12-05T10:00:00Z", "createdAt": "2026-12-04T08:15:00Z"},
      {"number": 9, "title": "Bump tokio", "url": "https://example.test/pull/9",
       "headRefName": "bead/x.1", "headRefOid": "def", "baseRefName": "main",
       "isDraft": true, "isCrossRepository": true, "author": {"login": "app/dependabot"},
       "reviewDecision": "", "statusCheckRollup": [],
       "updatedAt": "2026-12-05T11:00:00Z", "createdAt": "2026-12-05T11:00:00Z"}
    ]"#;

    #[tokio::test]
    async fn the_list_has_the_fields_and_the_newest_change_first() {
        let fake = Fake::new(true, OUTPUT, "");
        let prs = list(&fake, Path::new("/repo"), PrScope::Mine)
            .await
            .unwrap();
        assert_eq!(
            fake.lines(),
            [format!(
                "gh pr list --state open --limit 50 --json {FIELDS} --author @me"
            )]
        );
        assert_eq!(prs.iter().map(|p| p.number).collect::<Vec<_>>(), [9, 7]);
        let mine = &prs[1];
        assert_eq!(
            mine.created_at,
            "2026-12-04T08:15:00Z".parse::<DateTime<Utc>>().unwrap()
        );
        assert_eq!(mine.title, "Fix the [31m parser");
        assert_eq!(mine.head, "bead/x.1");
        assert_eq!(mine.head_oid, "abc");
        assert_eq!(mine.author, "me");
        assert_eq!(mine.review, Some(ReviewDecision::ReviewRequired));
        assert_eq!(mine.checks, Some(Checks::Pending));
        assert_eq!(mine.session_branch(), Some("bead/x.1"));
        let fork = &prs[0];
        assert!(fork.draft);
        assert_eq!(fork.review, None);
        assert_eq!(fork.checks, None);
        assert_eq!(fork.session_branch(), None, "a fork never links");

        let fake = Fake::new(true, "[]", "");
        assert!(
            list(&fake, Path::new("/repo"), PrScope::All)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(!fake.lines()[0].contains("--author"));

        let fake = Fake::new(true, "[]", "");
        assert!(
            list(&fake, Path::new("/repo"), PrScope::Off)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(fake.lines().is_empty());
    }

    const DENIED: &str = "GraphQL: Resource not accessible by personal access token \
        (search.nodes.0.statusCheckRollup.nodes.0.commit.statusCheckRollup.contexts.nodes.0)";

    #[tokio::test]
    async fn a_token_without_the_checks_gives_the_pull_requests_without_checks() {
        let fields = FIELDS.replace(CHECKS_FIELD, "");
        assert!(!fields.contains("statusCheckRollup"));
        let without = r#"[{"number": 7, "headRefName": "bead/x.1", "isCrossRepository": false,
            "updatedAt": "2026-12-05T10:00:00Z", "createdAt": "2026-12-04T08:15:00Z"}]"#;

        let fake = Fake::new(false, "", DENIED).then(true, without, "");
        let prs = list(&fake, Path::new("/repo"), PrScope::All).await.unwrap();
        assert_eq!(
            fake.lines(),
            [
                format!("gh pr list --state open --limit 50 --json {FIELDS}"),
                format!("gh pr list --state open --limit 50 --json {fields}"),
            ]
        );
        assert_eq!(prs.len(), 1);
        assert_eq!(prs[0].checks, None);

        let one = r#"{"number": 7, "state": "OPEN", "headRefName": "bead/x.1",
            "isCrossRepository": false,
            "updatedAt": "2026-12-05T10:00:00Z", "createdAt": "2026-12-04T08:15:00Z"}"#;
        let fake = Fake::new(false, "", DENIED).then(true, one, "");
        let pr = view(&fake, Path::new("/repo"), 7).await.unwrap();
        assert_eq!(pr.checks, None);
        assert_eq!(
            fake.lines(),
            [
                format!("gh pr view 7 --json {FIELDS},state"),
                format!("gh pr view 7 --json {fields},state"),
            ]
        );

        // Another failure does not run the command again.
        let fake = Fake::new(false, "", "HTTP 401: Bad credentials");
        assert!(list(&fake, Path::new("/repo"), PrScope::All).await.is_err());
        assert_eq!(fake.lines().len(), 1);
    }

    #[tokio::test]
    async fn merged_since_uses_the_scope_and_cleans_the_text() {
        let output = r#"[{
            "number": 12, "title": "Fix\ntests", "url": "https://example.test/\t12",
            "mergedAt": "2026-12-05T19:00:00Z", "author": {"login": "a\rb"},
            "headRefName": "bead/x\u001b", "isCrossRepository": true
        }]"#;
        let dir = Path::new("/repo");
        let since = NaiveDate::from_ymd_opt(2026, 12, 4).unwrap();
        let fake = Fake::new(true, output, "");
        assert!(
            list_merged(&fake, dir, PrScope::Off, since)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(fake.lines().is_empty());

        let merged = list_merged(&fake, dir, PrScope::Mine, since).await.unwrap();
        assert_eq!(
            merged,
            [MergedPullRequest {
                number: 12,
                title: "Fix tests".into(),
                url: "https://example.test/ 12".into(),
                merged_at: "2026-12-05T19:00:00Z".parse().unwrap(),
                author: "a b".into(),
                head: "bead/x ".into(),
                cross_repository: true,
            }]
        );
        list_merged(&fake, dir, PrScope::All, since).await.unwrap();
        let mut args = vec![
            "pr",
            "list",
            "--state",
            "merged",
            "--limit",
            "200",
            "--search",
            "merged:>=2026-12-04",
            "--json",
            "number,title,url,mergedAt,author,headRefName,isCrossRepository",
        ];
        let all = Call::new(Program::Gh, dir, &args);
        args.extend(["--author", "@me"]);
        let mine = Call::new(Program::Gh, dir, &args);
        assert_eq!(*fake.calls.lock().unwrap(), [mine, all]);
    }

    #[tokio::test]
    async fn the_text_has_no_hidden_character_and_a_branch_shows_it() {
        use crate::hidden::{NORMAL, SAMPLES};
        let read = async |text: &str, head: &str| {
            let output = serde_json::json!([{
                "number": 7, "title": text, "url": text,
                "headRefName": head, "headRefOid": "abc", "baseRefName": head,
                "isDraft": false, "isCrossRepository": false, "author": {"login": text},
                "reviewDecision": "", "statusCheckRollup": [],
                "updatedAt": "2026-12-05T10:00:00Z", "createdAt": "2026-12-04T08:15:00Z"
            }]);
            let fake = Fake::new(true, &output.to_string(), "");
            let list = list(&fake, Path::new("/repo"), PrScope::All).await;
            list.unwrap().remove(0)
        };
        for c in SAMPLES {
            let pr = read(&format!("a {c}b"), &format!("bead/x{c}")).await;
            let separator = matches!(c, '\u{2028}' | '\u{2029}');
            let text = if separator { "a  b" } else { "a b" };
            assert_eq!([&pr.title, &pr.url, &pr.author], [text; 3], "{c:?}");
            // The name must not become the name of the branch `bead/x`.
            let head = if separator {
                "bead/x ".to_owned()
            } else {
                format!("bead/x{}", c.escape_unicode())
            };
            assert_eq!([&pr.head, &pr.base], [&head; 2], "{c:?}");
        }
        let pr = read(NORMAL, NORMAL).await;
        assert_eq!([&pr.title, &pr.author, &pr.head], [NORMAL; 3]);
    }

    #[tokio::test]
    async fn errors_tell_an_unavailable_list_from_a_problem() {
        let fake = Fake::new(
            false,
            "",
            "none of the git remotes configured for this repository point to a known \
             GitHub host. To tell gh about a new GitHub host, please use `gh auth login`\n",
        );
        let err = list(&fake, Path::new("/repo"), PrScope::Mine)
            .await
            .unwrap_err();
        assert!(is_unavailable(&err), "{err}");
        assert!(is_unavailable(&PullRequestError::NotInstalled("gh")));

        let fake = Fake::new(false, "", "HTTP 401: Bad credentials\n");
        let err = list(&fake, Path::new("/repo"), PrScope::Mine)
            .await
            .unwrap_err();
        assert!(!is_unavailable(&err));
        assert!(
            err.to_string()
                .ends_with("failed: HTTP 401: Bad credentials")
        );

        let fake = Fake::new(true, "{", "");
        let err = list(&fake, Path::new("/repo"), PrScope::Mine)
            .await
            .unwrap_err();
        assert!(matches!(err, PullRequestError::Output { .. }), "{err:?}");
    }

    #[tokio::test]
    async fn the_summary_tells_when_no_check_passed() {
        for fixture in fixtures::checks() {
            let expected = match fixture.name {
                // gh does not tell that the list is not complete.
                "success" | "success and skipped" | "partial" => Some(Checks::Passing),
                "queued" | "expected" => Some(Checks::Pending),
                "failure" | "failure and queued" | "stale" | "cancelled" | "error"
                | "malformed" => Some(Checks::Failing),
                "skipped only" => Some(Checks::NonePassed),
                "absent" => None,
                name => panic!("no decision for {name}"),
            };
            let shown = fixtures::shown(&fixture.nodes).await;
            assert_eq!(shown, expected, "{}", fixture.name);
        }
    }

    #[tokio::test]
    async fn the_display_has_the_facts_of_an_open_pull_request() {
        let dir = Path::new("/repo");
        for fixture in fixtures::pulls() {
            let name = fixture.name;
            let found = view(&Answer::new(&fixture.json), dir, 7).await;
            if matches!(name, "closed" | "merged") {
                let is_known = matches!(&found, Err(PullRequestError::NotOpen { number: 7, state })
                    if state == name);
                assert!(is_known, "{name}: {found:?}");
                continue;
            }
            let pr = found.unwrap();
            assert_eq!(pr.draft, name == "draft", "{name}");
            let own = (name != "fork").then_some(fixtures::BRANCH);
            assert_eq!(pr.session_branch(), own, "{name}");
            // The display shows the commit of GitHub, and compares nothing.
            let is_commit = pr.head_oid == fixtures::COMMIT;
            assert_eq!(is_commit, name != "wrong commit", "{name}");
        }
        let mut pull = fixtures::pull("open");
        pull["state"] = "NEW_WORD".into();
        let found = view(&Answer::new(&pull), dir, 7).await;
        assert!(matches!(found, Err(PullRequestError::Output { .. })));
    }

    #[test]
    fn a_session_branch_gives_its_bead() {
        let beads = ["x.1", "x-12", "x"];
        let lookup = |part: &str| beads.iter().find(|id| **id == part).copied();
        assert_eq!(bead_of_branch("bead/x.1", lookup), Some("x.1"));
        assert_eq!(bead_of_branch("bead/x.1-2", lookup), Some("x.1"));
        assert_eq!(bead_of_branch("bead/x-12", lookup), Some("x-12"));
        assert_eq!(bead_of_branch("bead/x-12-3", lookup), Some("x-12"));
        assert_eq!(bead_of_branch("bead/x.1-a", lookup), None);
        assert_eq!(bead_of_branch("bead/y", lookup), None);
        assert_eq!(bead_of_branch("feature/x.1", lookup), None);
        assert_eq!(branch_bead_ids("bead/x-12-3"), ["x-12-3", "x-12"]);
        assert_eq!(branch_bead_ids("bead/x.1"), ["x.1"]);
        assert_eq!(branch_bead_ids("bead/x.1-a"), ["x.1-a"]);
        assert_eq!(branch_bead_ids("bead/x-"), ["x-"]);
        assert_eq!(branch_bead_ids("bead/-3"), ["-3"]);
        assert!(branch_bead_ids("bead/").is_empty());
        assert!(branch_bead_ids("feature/x.1").is_empty());
    }

    /// The output of `gh pr view` for the pull request #7 with `state`.
    fn viewed(state: &str) -> String {
        format!(
            r#"{{"number": 7, "title": "Fix\u001b[31m it", "url": "https://example.test/pull/7",
               "headRefName": "bead/x.1", "headRefOid": "abc", "baseRefName": "main",
               "isDraft": false, "isCrossRepository": false, "author": {{"login": "me"}},
               "reviewDecision": "APPROVED", "statusCheckRollup": [],
               "updatedAt": "2026-12-05T10:00:00Z", "createdAt": "2026-12-04T08:15:00Z",
               "state": "{state}"}}"#
        )
    }

    #[tokio::test]
    async fn view_gives_one_open_pull_request() {
        let dir = Path::new("/repo");
        let fake = Fake::new(true, &viewed("OPEN"), "");
        let pr = view(&fake, dir, 7).await.unwrap();
        assert_eq!(
            fake.lines(),
            [format!("gh pr view 7 --json {FIELDS},state")]
        );
        assert_eq!(pr.title, "Fix [31m it");
        assert_eq!(pr.review, Some(ReviewDecision::Approved));
        assert_eq!(
            pr.review_brief(),
            ReviewBrief {
                number: 7,
                title: "Fix [31m it".to_owned(),
                url: "https://example.test/pull/7".to_owned(),
                head: "bead/x.1".to_owned(),
                base: "main".to_owned(),
                head_oid: "abc".to_owned(),
            }
        );

        for (state, text) in [("CLOSED", "closed"), ("MERGED", "merged")] {
            let fake = Fake::new(true, &viewed(state), "");
            let err = view(&fake, dir, 7).await.unwrap_err();
            assert_eq!(
                err.to_string(),
                format!("the pull request #7 is {text}, not open")
            );
            assert!(matches!(err, PullRequestError::NotOpen { number: 7, .. }));
        }

        let fake = Fake::new(true, r#"{"number": 7, "title": "x"}"#, "");
        let err = view(&fake, dir, 7).await.unwrap_err();
        assert!(matches!(err, PullRequestError::Output { .. }), "{err:?}");
    }

    #[tokio::test]
    async fn view_tells_an_unknown_number_from_an_unavailable_gh() {
        let dir = Path::new("/repo");
        let stderr = "GraphQL: Could not resolve to a PullRequest with the number of 9. \
                      (repository.pullRequest)\n";
        let fake = Fake::new(false, "", stderr);
        let err = view(&fake, dir, 9).await.unwrap_err();
        assert!(matches!(err, PullRequestError::UnknownPullRequest(9)));
        assert_eq!(err.to_string(), "the repository has no pull request #9");
        assert!(!is_unavailable(&err));

        let fake = Fake::new(false, "", "no git remotes found\n");
        let err = view(&fake, dir, 9).await.unwrap_err();
        assert!(is_unavailable(&err), "{err}");

        let fake = Fake::new(false, "", "HTTP 401: Bad credentials\n");
        let err = view(&fake, dir, 9).await.unwrap_err();
        assert!(!is_unavailable(&err));
        assert!(
            err.to_string()
                .ends_with("failed: HTTP 401: Bad credentials")
        );
    }

    /// A session record with a worktree on `branch`, or a review session
    /// of the pull request `review`.
    fn session_view(
        name: &str,
        bead: &str,
        branch: Option<&str>,
        review: Option<u64>,
    ) -> SessionView {
        let mut record = serde_json::json!({
            "name": name, "agent": "claude", "workdir": "/repo", "bead_id": bead,
            "created_at": "2026-12-05T10:00:00Z"
        });
        if let Some(branch) = branch {
            record["worktree"] = serde_json::json!({"path": "/w", "branch": branch});
        }
        if let Some(number) = review {
            record["review"] = serde_json::json!({"number": number, "url": "", "head_oid": "abc"});
        }
        SessionView {
            session: serde_json::from_value(record).unwrap(),
            status: crate::AgentStatus::Idle,
            attached: false,
            last_activity: "2026-12-05T10:00:00Z".parse().unwrap(),
            worktree_state: None,
            root_changes: None,
            pane_title: None,
        }
    }

    #[tokio::test]
    async fn a_pull_request_links_to_its_bead_its_session_and_its_reviews() {
        let prs = list(
            &Fake::new(true, OUTPUT, ""),
            Path::new("/repo"),
            PrScope::All,
        )
        .await
        .unwrap();
        let (fork, mine) = (&prs[0], &prs[1]);
        let mut empty = mine.clone();
        empty.head = String::new();
        let sessions = [
            session_view("bdm-pr9", "x.1", Some(""), Some(9)),
            session_view("bdm-root", "", None, None),
            session_view("bdm-x_1", "x.2", Some("bead/x.1"), None),
        ];
        let beads = ["x.1"];
        let lookup = |part: &str| beads.iter().find(|id| **id == part).copied();

        // The session record wins over the branch name.
        assert_eq!(pr_bead(mine, &sessions, lookup), Some("x.2"));
        assert_eq!(pr_bead(mine, &sessions[..2], lookup), Some("x.1"));
        assert_eq!(pr_bead(fork, &sessions, lookup), None, "a fork never links");
        let session = pr_session(mine, &sessions).map(|view| view.session.name.as_str());
        assert_eq!(session, Some("bdm-x_1"));
        assert!(pr_session(fork, &sessions).is_none());
        // The detached worktree of a review session has no branch.
        assert!(pr_session(&empty, &sessions).is_none());
        assert_eq!(pr_bead(&empty, &sessions, lookup), None);

        assert!(is_review_of(&sessions[0].session, 9));
        assert!(!is_review_of(&sessions[0].session, 7));
        assert!(!is_review_of(&sessions[2].session, 9));
    }
}

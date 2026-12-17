//! The open and merged pull requests of the repository (ARCHITECTURE 8.16).
//!
//! [`list`] runs `gh pr list` in the project root with the `gh` login of the
//! user. The head branch links a pull request to its bead: the branch of a
//! session record, else a branch `bead/<id>` or `bead/<id>-<n>`
//! ([`bead_of_branch`]). The title, the author and the branch names
//! come from the git host, so they are untrusted text: [`list`] removes the
//! control characters.

use std::path::Path;

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, de::DeserializeOwned};

use crate::config::PrScope;
use crate::pull_request::{Call, Program, PullRequestError, Runner};
use crate::runtime::SessionView;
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

/// The texts of `gh` for a directory without a repository on a GitHub host.
const NOT_GITHUB: [&str; 3] = [
    "none of the git remotes configured for this repository point to a known GitHub host",
    "no git remotes found",
    "not a git repository",
];

/// The review decision of a pull request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewDecision {
    Approved,
    ChangesRequested,
    ReviewRequired,
}

/// The summary of the checks of the head commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Checks {
    /// All checks passed or were skipped.
    Passing,
    /// A check failed, was cancelled or timed out.
    Failing,
    /// A check did not finish, and no check failed.
    Pending,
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
}

/// The open pull requests of the repository in `dir`, the newest change
/// first. [`PrScope::Mine`] gives only the pull requests of the `gh` user.
/// [`PrScope::Off`] gives an empty list and runs nothing.
pub async fn list<R: Runner>(
    runner: &R,
    dir: &Path,
    scope: PrScope,
) -> Result<Vec<OpenPullRequest>, PullRequestError> {
    let limit = LIST_LIMIT.to_string();
    let args = vec![
        "pr", "list", "--state", "open", "--limit", &limit, "--json", FIELDS,
    ];
    let raw: Vec<RawPullRequest> = query(runner, dir, scope, args).await?;
    let mut list: Vec<_> = raw.into_iter().map(RawPullRequest::into_open).collect();
    list.sort_by(|a, b| (b.updated_at, b.number).cmp(&(a.updated_at, a.number)));
    Ok(list)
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
            head: clean(&pr.head_ref_name),
            cross_repository: pr.is_cross_repository,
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
    serde_json::from_str(finished.stdout.trim())
        .map_err(|err| call.unexpected(format!("invalid JSON: {err}")))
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

/// A session record takes priority over a bead id in the branch name.
pub fn linked_bead<'a>(
    branch: &str,
    sessions: &'a [SessionView],
    lookup: impl Fn(&str) -> Option<&'a str>,
) -> Option<&'a str> {
    sessions
        .iter()
        .find(|view| {
            let session = &view.session;
            !session.bead_id.is_empty()
                && session
                    .worktree
                    .as_ref()
                    .is_some_and(|w| w.branch == branch)
        })
        .map(|view| view.session.bead_id.as_str())
        .or_else(|| bead_of_branch(branch, lookup))
}

/// The bead id of a session branch `bead/<part>` or `bead/<part>-<n>`.
/// `lookup` gives the bead id of a branch part (8.9: a bead id becomes a
/// valid branch part). The full part wins over a shorter part with the
/// suffix `-<n>`, because a bead id can end with `-<digits>`.
pub fn bead_of_branch<T>(branch: &str, lookup: impl Fn(&str) -> Option<T>) -> Option<T> {
    let part = branch.strip_prefix(BRANCH_PREFIX)?;
    if let Some(id) = lookup(part) {
        return Some(id);
    }
    let (part, n) = part.rsplit_once('-')?;
    if n.is_empty() || !n.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    lookup(part)
}

/// One element of the output of `gh pr list --json`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawPullRequest {
    number: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    head_ref_name: String,
    #[serde(default)]
    head_ref_oid: String,
    #[serde(default)]
    base_ref_name: String,
    #[serde(default)]
    is_draft: bool,
    #[serde(default)]
    is_cross_repository: bool,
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
    head_ref_name: String,
    is_cross_repository: bool,
}

#[derive(Deserialize)]
struct RawAuthor {
    #[serde(default)]
    login: String,
}

/// A check run (`status` and `conclusion`) or a commit status (`state`).
#[derive(Deserialize)]
struct RawCheck {
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    conclusion: Option<String>,
    #[serde(default)]
    state: Option<String>,
}

impl RawPullRequest {
    fn into_open(self) -> OpenPullRequest {
        OpenPullRequest {
            number: self.number,
            title: clean(&self.title),
            url: clean(&self.url),
            head: clean(&self.head_ref_name),
            head_oid: clean(&self.head_ref_oid),
            base: clean(&self.base_ref_name),
            author: self.author.map(|a| clean(&a.login)).unwrap_or_default(),
            draft: self.is_draft,
            cross_repository: self.is_cross_repository,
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
    let mut result = None;
    for check in checks {
        let one = match (check.state.as_deref(), check.status.as_deref()) {
            (Some(state), _) => match state {
                "SUCCESS" => Checks::Passing,
                "PENDING" | "EXPECTED" => Checks::Pending,
                _ => Checks::Failing,
            },
            (None, Some(status)) if status != "COMPLETED" => Checks::Pending,
            (None, _) => match check.conclusion.as_deref() {
                Some("SUCCESS" | "NEUTRAL" | "SKIPPED" | "STALE") => Checks::Passing,
                _ => Checks::Failing,
            },
        };
        result = Some(match (result, one) {
            (_, Checks::Failing) | (Some(Checks::Failing), _) => Checks::Failing,
            (_, Checks::Pending) | (Some(Checks::Pending), _) => Checks::Pending,
            _ => Checks::Passing,
        });
    }
    result
}

/// Untrusted text without control characters.
fn clean(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pull_request::Finished;
    use std::sync::Mutex;

    /// Gives one answer to each call and keeps the calls.
    struct Fake {
        answer: Finished,
        calls: Mutex<Vec<Call>>,
    }

    impl Fake {
        fn new(success: bool, stdout: &str, stderr: &str) -> Self {
            Self {
                answer: Finished {
                    success,
                    stdout: stdout.to_owned(),
                    stderr: stderr.to_owned(),
                },
                calls: Mutex::new(Vec::new()),
            }
        }

        fn lines(&self) -> Vec<String> {
            self.calls.lock().unwrap().iter().map(Call::shown).collect()
        }
    }

    impl Runner for Fake {
        async fn run(&self, call: &Call) -> Result<Finished, PullRequestError> {
            self.calls.lock().unwrap().push(call.clone());
            Ok(self.answer.clone())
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

    #[test]
    fn a_failure_wins_over_a_pending_check() {
        let check =
            |status: Option<&str>, conclusion: Option<&str>, state: Option<&str>| RawCheck {
                status: status.map(str::to_owned),
                conclusion: conclusion.map(str::to_owned),
                state: state.map(str::to_owned),
            };
        let passed = check(Some("COMPLETED"), Some("SKIPPED"), None);
        let running = check(Some("IN_PROGRESS"), None, None);
        let failed = check(Some("COMPLETED"), Some("TIMED_OUT"), None);
        let error = check(None, None, Some("ERROR"));
        assert_eq!(summary(&[]), None);
        assert_eq!(
            summary(std::slice::from_ref(&passed)),
            Some(Checks::Passing)
        );
        assert_eq!(
            summary(&[check(Some("COMPLETED"), Some("SUCCESS"), None), running]),
            Some(Checks::Pending)
        );
        assert_eq!(
            summary(&[check(Some("QUEUED"), None, None), failed, passed]),
            Some(Checks::Failing)
        );
        assert_eq!(summary(&[error]), Some(Checks::Failing));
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
    }
}

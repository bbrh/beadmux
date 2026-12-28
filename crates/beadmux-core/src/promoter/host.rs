//! The `gh` calls of a promotion: the checks of one commit, and the pull
//! requests between two branches. The output is untrusted.

use std::path::Path;

use serde::Deserialize;

use crate::pr_list::clean;
use crate::pull_request::{Call, Program, PullRequestError, Runner};
use crate::worktree::is_commit_id;

/// The most checks that one call reads. More checks are unreadable.
const CHECK_LIMIT: usize = 100;
/// The most pull requests that one call reads, the newest first.
const PULL_LIMIT: &str = "100";
const PULL_FIELDS: &str =
    "url,state,headRefName,headRefOid,baseRefName,isCrossRepository,mergeCommit";
const CHECKS_QUERY: &str = "query($owner:String!,$name:String!,$oid:GitObjectID!){\
    repository(owner:$owner,name:$name){object(oid:$oid){... on Commit{oid \
    statusCheckRollup{contexts(first:100){totalCount nodes{__typename \
    ... on CheckRun{status conclusion} ... on StatusContext{state}}}}}}}}";

/// The checks of one commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum CommitChecks {
    /// A check passed, and each other one passed or did not apply.
    Passing,
    Pending,
    Failing,
    /// No check ran.
    Missing,
    Unreadable(String),
}

#[derive(Deserialize)]
struct Response {
    data: Data,
}

#[derive(Deserialize)]
struct Data {
    repository: Repository,
}

#[derive(Deserialize)]
struct Repository {
    object: Option<Commit>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Commit {
    #[serde(default)]
    oid: String,
    #[serde(default)]
    status_check_rollup: Option<Rollup>,
}

#[derive(Deserialize)]
struct Rollup {
    contexts: Contexts,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Contexts {
    total_count: usize,
    nodes: Vec<Check>,
}

#[derive(Deserialize)]
struct Check {
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    conclusion: Option<String>,
    #[serde(default)]
    state: Option<String>,
}

/// Reads the checks of the commit `oid`, never of a branch.
pub(super) async fn checks<R: Runner>(runner: &R, root: &Path, oid: &str) -> CommitChecks {
    let query = format!("query={CHECKS_QUERY}");
    let oid_arg = format!("oid={oid}");
    let args = [
        "api",
        "graphql",
        // `gh` puts the repository of the directory into {owner} and {repo}.
        "-F",
        "owner={owner}",
        "-F",
        "name={repo}",
        "-f",
        &oid_arg,
        "-f",
        &query,
    ];
    let call = Call::new(Program::Gh, root, &args);
    let finished = match runner.run(&call).await {
        Ok(finished) => finished,
        Err(err) => return CommitChecks::Unreadable(clean(&err.to_string())),
    };
    if !finished.success {
        let text = finished.stderr.trim();
        return CommitChecks::Unreadable(clean(if text.is_empty() { "gh failed" } else { text }));
    }
    read_checks(&finished.stdout, oid)
}

fn read_checks(text: &str, oid: &str) -> CommitChecks {
    let unreadable = |reason: &str| CommitChecks::Unreadable(reason.to_owned());
    let Ok(response) = serde_json::from_str::<Response>(text.trim()) else {
        return unreadable("the answer of gh is not valid");
    };
    let Some(commit) = response.data.repository.object.filter(|c| c.oid == oid) else {
        return unreadable("GitHub does not have the commit");
    };
    let Some(rollup) = commit.status_check_rollup else {
        return CommitChecks::Missing;
    };
    let Contexts { total_count, nodes } = rollup.contexts;
    if total_count != nodes.len() || total_count > CHECK_LIMIT {
        return unreadable("the commit has more checks than bdm reads");
    }
    let mut passed = false;
    let mut pending = false;
    for check in &nodes {
        match (
            check.state.as_deref(),
            check.status.as_deref(),
            check.conclusion.as_deref(),
        ) {
            (Some("SUCCESS"), ..) | (None, Some("COMPLETED"), Some("SUCCESS")) => passed = true,
            (Some("PENDING" | "EXPECTED"), ..) => pending = true,
            (None, Some("COMPLETED"), Some("NEUTRAL" | "SKIPPED")) => {}
            (None, Some(status), _) if status != "COMPLETED" => pending = true,
            _ => return CommitChecks::Failing,
        }
    }
    match (pending, passed) {
        (true, _) => CommitChecks::Pending,
        (false, true) => CommitChecks::Passing,
        (false, false) => CommitChecks::Missing,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PullState {
    Open,
    Closed,
    Merged,
}

/// A pull request of the repository, not of a fork.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Pull {
    pub url: String,
    pub state: PullState,
    pub source: String,
    pub head: String,
    /// The commit on the target branch that the merge made.
    pub merge: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawPull {
    url: String,
    state: String,
    head_ref_name: String,
    head_ref_oid: String,
    base_ref_name: String,
    is_cross_repository: bool,
    merge_commit: Option<RawOid>,
}

#[derive(Deserialize)]
struct RawOid {
    oid: String,
}

/// The pull requests to `target`, the newest first. With `source`, only from
/// this branch and in each state, else only the merged ones.
pub(super) async fn pulls<R: Runner>(
    runner: &R,
    root: &Path,
    source: Option<&str>,
    target: &str,
) -> Result<Vec<Pull>, PullRequestError> {
    let base = format!("--base={target}");
    let head = source.map(|source| format!("--head={source}"));
    let state = if source.is_some() { "all" } else { "merged" };
    let mut args = vec!["pr", "list", "--state", state, &base];
    args.extend(head.as_deref());
    args.extend(["--limit", PULL_LIMIT, "--json", PULL_FIELDS]);
    let call = Call::new(Program::Gh, root, &args);
    let finished = runner.run(&call).await?;
    if !finished.success {
        return Err(call.failed(&finished));
    }
    let raw: Vec<RawPull> = serde_json::from_str(finished.stdout.trim())
        .map_err(|err| call.unexpected(format!("invalid JSON: {err}")))?;
    let same = |pull: &RawPull| {
        !pull.is_cross_repository
            && pull.base_ref_name == target
            && source.is_none_or(|source| pull.head_ref_name == source)
    };
    let mut out = Vec::new();
    for pull in raw.into_iter().filter(same) {
        let state = match pull.state.as_str() {
            "OPEN" => PullState::Open,
            "CLOSED" => PullState::Closed,
            "MERGED" => PullState::Merged,
            _ => return Err(call.unexpected("an unknown state of a pull request")),
        };
        // git gets these ids as arguments.
        let merge = pull.merge_commit.map(|commit| commit.oid);
        if !is_commit_id(&pull.head_ref_oid) || merge.as_ref().is_some_and(|id| !is_commit_id(id)) {
            return Err(call.unexpected("a pull request without a valid commit id"));
        }
        out.push(Pull {
            url: clean(&pull.url),
            state,
            source: pull.head_ref_name,
            head: pull.head_ref_oid,
            merge,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(total: usize, nodes: &str) -> CommitChecks {
        let text = format!(
            r#"{{"data":{{"repository":{{"object":{{"oid":"a1","statusCheckRollup":{{"contexts":{{"totalCount":{total},"nodes":[{nodes}]}}}}}}}}}}}}"#
        );
        read_checks(&text, "a1")
    }

    #[test]
    fn only_a_check_that_passed_gives_passing() {
        let run = |status: &str, conclusion: &str| {
            format!(r#"{{"status":"{status}","conclusion":{conclusion}}}"#)
        };
        let ok = run("COMPLETED", r#""SUCCESS""#);
        let skipped = run("COMPLETED", r#""SKIPPED""#);
        let stale = run("COMPLETED", r#""STALE""#);
        let running = run("IN_PROGRESS", "null");
        let status = |state: &str| format!(r#"{{"state":"{state}"}}"#);
        let both = |a: &str, b: &str| read(2, &format!("{a},{b}"));
        assert_eq!(both(&ok, &skipped), CommitChecks::Passing);
        assert_eq!(both(&ok, &status("SUCCESS")), CommitChecks::Passing);
        assert_eq!(both(&ok, &running), CommitChecks::Pending);
        assert_eq!(both(&ok, &status("EXPECTED")), CommitChecks::Pending);
        assert_eq!(both(&running, &status("ERROR")), CommitChecks::Failing);
        assert_eq!(both(&ok, &stale), CommitChecks::Failing);
        assert_eq!(both(&ok, "{}"), CommitChecks::Failing);
        // Skipped checks tell nothing about the commit.
        assert_eq!(read(1, &skipped), CommitChecks::Missing);
        assert_eq!(read(0, ""), CommitChecks::Missing);
        assert!(matches!(read(101, &ok), CommitChecks::Unreadable(_)));
    }

    #[test]
    fn an_answer_for_another_commit_is_not_readable() {
        let none = r#"{"data":{"repository":{"object":null}}}"#;
        let other = r#"{"data":{"repository":{"object":{"oid":"b2","statusCheckRollup":null}}}}"#;
        let same = r#"{"data":{"repository":{"object":{"oid":"a1","statusCheckRollup":null}}}}"#;
        for text in [none, other, "{}", "", "[]"] {
            let found = read_checks(text, "a1");
            assert!(matches!(found, CommitChecks::Unreadable(_)), "{text}");
        }
        assert_eq!(read_checks(same, "a1"), CommitChecks::Missing);
    }
}

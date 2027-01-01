//! The `gh` calls of a promotion: the checks of one commit, and the pull
//! requests between two branches. The output is untrusted.

use std::path::Path;

use serde::Deserialize;

pub(super) use crate::github::PullState;
use crate::github::{self, CheckState, Invalid, PullFacts, RawCheck, Rollup};
use crate::pr_list::clean;
use crate::pull_request::{Call, Program, PullRequestError, Runner};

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
        .unwrap_or_else(|err| CommitChecks::Unreadable(clean(&err.to_string())))
}

fn read_checks(text: &str, oid: &str) -> Result<CommitChecks, Invalid> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Fields {
        status_check_rollup: Option<Rollup<RawCheck>>,
    }
    let fields: Fields = github::commit(text, oid)?;
    let checks = match fields.status_check_rollup {
        Some(rollup) => rollup.contexts.whole()?,
        None => Vec::new(),
    };
    let states: Vec<CheckState> = checks.iter().map(RawCheck::state).collect();
    let has = |state| states.contains(&state);
    // A check that did not judge the work is no evidence, so it holds too.
    Ok(if has(CheckState::Failed) || has(CheckState::Unclear) {
        CommitChecks::Failing
    } else if has(CheckState::Pending) {
        CommitChecks::Pending
    } else if has(CheckState::Passed) {
        CommitChecks::Passing
    } else {
        CommitChecks::Missing
    })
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
struct RawPull {
    url: String,
    #[serde(flatten)]
    facts: PullFacts,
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
    read_pulls(&finished.stdout, source, target).map_err(|err| call.unexpected(err.to_string()))
}

/// Each pull request here can prove a merge, so each one needs valid commits.
fn read_pulls(text: &str, source: Option<&str>, target: &str) -> Result<Vec<Pull>, Invalid> {
    let raw: Vec<RawPull> = github::json(text)?;
    let mut out = Vec::new();
    for RawPull { url, facts } in raw {
        if facts.base()? != target || !facts.is_from(source.unwrap_or(&facts.head_ref_name)) {
            continue;
        }
        out.push(Pull {
            url: clean(&url),
            state: facts.state()?,
            head: facts.head()?.to_owned(),
            merge: facts.merge()?.map(str::to_owned),
            source: facts.head_ref_name,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::github::fixtures::{self, Answer, BRANCH, COMMIT, MERGE, OTHER_COMMIT, TARGET};

    fn read(total: usize, nodes: &str) -> CommitChecks {
        let text = format!(
            r#"{{"data":{{"repository":{{"object":{{"oid":"a1","statusCheckRollup":{{"contexts":{{"totalCount":{total},"nodes":[{nodes}]}}}}}}}}}}}}"#
        );
        read_checks(&text, "a1").unwrap()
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
    }

    #[test]
    fn an_answer_for_another_commit_is_not_readable() {
        let none = r#"{"data":{"repository":{"object":null}}}"#;
        let other = r#"{"data":{"repository":{"object":{"oid":"b2","statusCheckRollup":null}}}}"#;
        let same = r#"{"data":{"repository":{"object":{"oid":"a1","statusCheckRollup":null}}}}"#;
        for text in [none, other, "{}", "", "[]"] {
            assert!(read_checks(text, "a1").is_err(), "{text}");
        }
        assert_eq!(read_checks(same, "a1").unwrap(), CommitChecks::Missing);
    }

    #[tokio::test]
    async fn a_promotion_needs_a_check_of_the_commit_that_passed() {
        let root = Path::new("/repo");
        for fixture in fixtures::checks() {
            let name = fixture.name;
            let gh = Answer::new(&fixture.answer(COMMIT));
            let found = checks(&gh, root, COMMIT).await;
            let expected = match name {
                "success" | "success and skipped" => CommitChecks::Passing,
                "queued" | "expected" => CommitChecks::Pending,
                "skipped only" | "absent" => CommitChecks::Missing,
                "failure" | "failure and queued" | "stale" | "cancelled" | "error"
                | "malformed" => CommitChecks::Failing,
                "partial" => {
                    CommitChecks::Unreadable("the commit has more checks than bdm reads".into())
                }
                _ => panic!("no decision for {name}"),
            };
            assert_eq!(found, expected, "{name}");
            // The checks of another commit are never evidence.
            let other = Answer::new(&fixture.answer(OTHER_COMMIT));
            let other = checks(&other, root, COMMIT).await;
            assert!(matches!(other, CommitChecks::Unreadable(_)), "{name}");
        }
    }

    #[tokio::test]
    async fn a_promotion_reads_only_pull_requests_of_the_repository_with_commits() {
        let root = Path::new("/repo");
        for fixture in fixtures::pulls() {
            let name = fixture.name;
            let gh = Answer::new(&serde_json::json!([fixture.json]));
            let found = pulls(&gh, root, Some(BRANCH), TARGET).await.unwrap();
            let state = match name {
                // The caller compares the commit, and the state tells no draft.
                "open" | "draft" | "wrong commit" => PullState::Open,
                "closed" => PullState::Closed,
                "merged" => PullState::Merged,
                "fork" => {
                    assert_eq!(found, [], "{name}");
                    continue;
                }
                _ => panic!("no decision for {name}"),
            };
            assert_eq!(found[0].state, state, "{name}");
            assert_eq!(found[0].head == COMMIT, name != "wrong commit", "{name}");
            let merge = (name == "merged").then_some(MERGE);
            assert_eq!(found[0].merge.as_deref(), merge, "{name}");
            for (source, target) in [("other", TARGET), (BRANCH, "other")] {
                let none = pulls(&gh, root, Some(source), target).await.unwrap();
                assert_eq!(none, [], "{name}");
            }
        }
        for (key, value) in [("state", "NEW_WORD"), ("headRefOid", "--exec=x")] {
            let mut pull = fixtures::pull("open");
            pull[key] = value.into();
            let gh = Answer::new(&serde_json::json!([pull]));
            let found = pulls(&gh, root, Some(BRANCH), TARGET).await;
            assert!(found.is_err(), "{key}");
        }
    }
}

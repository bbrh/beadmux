//! The `gh` calls of a promotion: the checks of one commit, and the pull
//! requests between two branches. The output is untrusted.

use std::path::Path;

use serde::Deserialize;

pub(super) use crate::github::PullState;
use crate::github::pulls::{self, Select};
use crate::github::{self, CheckState, Invalid, RawCheck, Rollup};
use crate::pr_list::clean;
use crate::pull_request::{PullRequestError, Runner};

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
    let found = github::read_commit(runner, root, None, oid, CHECKS_QUERY, state_of).await;
    found.unwrap_or_else(|err| {
        // The command line has the complete query.
        let text = match err {
            PullRequestError::Failed { message, .. } => message,
            PullRequestError::Output { reason, .. } => reason,
            err => err.to_string(),
        };
        CommitChecks::Unreadable(clean(&text))
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Fields {
    status_check_rollup: Option<Rollup<RawCheck>>,
}

fn state_of(fields: Fields) -> Result<CommitChecks, Invalid> {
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

/// The pull requests to `target`, the newest first. With `source`, only from
/// this branch and in each state, else only the merged ones. Each one can prove
/// a merge, so each one needs a valid commit.
pub(super) async fn pulls<R: Runner>(
    runner: &R,
    root: &Path,
    source: Option<&str>,
    target: &str,
) -> Result<Vec<Pull>, PullRequestError> {
    let select = source.map_or(Select::MergedTo(target), Select::Branch);
    let found = pulls::pulls(runner, root, None, select).await?;
    let found = found.into_iter().filter(|pull| pull.base == target);
    found
        .map(|pull| {
            Ok(Pull {
                url: pull.pull.url,
                state: pull.state,
                source: pull.source,
                head: pull.head.ok_or_else(|| PullRequestError::Output {
                    command: "gh pr list".to_owned(),
                    reason: Invalid::CommitId.to_string(),
                })?,
                merge: pull.merge,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::github::fixtures::{self, Answer, BRANCH, COMMIT, MERGE, OTHER_COMMIT, TARGET};

    fn read_checks(text: &str) -> Result<CommitChecks, Invalid> {
        github::commit(text, "a1").and_then(state_of)
    }

    fn read(total: usize, nodes: &str) -> CommitChecks {
        let text = format!(
            r#"{{"data":{{"repository":{{"object":{{"oid":"a1","statusCheckRollup":{{"contexts":{{"totalCount":{total},"nodes":[{nodes}]}}}}}}}}}}}}"#
        );
        read_checks(&text).unwrap()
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
            assert!(read_checks(text).is_err(), "{text}");
        }
        assert_eq!(read_checks(same).unwrap(), CommitChecks::Missing);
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

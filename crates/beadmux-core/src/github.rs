//! The facts that GitHub gives about checks and pull requests (ARCHITECTURE
//! 8.16). The list of the pull requests, the promotion, Check CI and the
//! publishing read them here.
//!
//! This module tells what GitHub reported. It does not tell if this is
//! sufficient: each consumer selects its fields and makes its own decision.
//! All text here is untrusted.

pub(crate) mod pulls;

use std::path::Path;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::pull_request::{Call, Program, PullRequestError, Runner};
use crate::worktree::is_commit_id;
use pulls::Repository;

/// The most entries that one call reads. `bdm` must not judge a part of a
/// longer list.
pub(crate) const LIST_LIMIT: usize = 100;

/// An answer of GitHub that gives no facts.
#[derive(Debug, thiserror::Error)]
pub(crate) enum Invalid {
    #[error("invalid JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("GitHub does not have the commit")]
    NoCommit,
    #[error("the commit has more checks than bdm reads")]
    Partial,
    #[error("an unknown state of a pull request")]
    State,
    #[error("a pull request without a target branch")]
    Base,
    #[error("a pull request without a valid commit id")]
    CommitId,
}

pub(crate) fn json<T: DeserializeOwned>(text: &str) -> Result<T, Invalid> {
    Ok(serde_json::from_str(text.trim())?)
}

/// The observed state of one check run, commit status or workflow run.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CheckState {
    Passed,
    /// It did not apply, which tells nothing about the commit.
    Skipped,
    Pending,
    Failed,
    /// It ended without a judgment of the work, for example `cancelled` or
    /// `stale`, or GitHub gives no known result.
    Unclear,
}

impl CheckState {
    /// The state of a check run, a check suite or a workflow run.
    pub(crate) fn of_run(status: &str, conclusion: Option<&str>) -> Self {
        match (status, conclusion) {
            ("COMPLETED", Some("SUCCESS")) => Self::Passed,
            ("COMPLETED", Some("NEUTRAL" | "SKIPPED")) => Self::Skipped,
            ("COMPLETED", Some("FAILURE")) => Self::Failed,
            ("COMPLETED", _) => Self::Unclear,
            _ => Self::Pending,
        }
    }

    /// The state of a commit status.
    pub(crate) fn of_status(state: &str) -> Self {
        match state {
            "SUCCESS" => Self::Passed,
            "PENDING" | "EXPECTED" => Self::Pending,
            "FAILURE" => Self::Failed,
            _ => Self::Unclear,
        }
    }
}

/// A check run (`status` and `conclusion`) or a commit status (`state`),
/// without its name.
#[derive(Debug, Deserialize)]
pub(crate) struct RawCheck {
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    conclusion: Option<String>,
    #[serde(default)]
    state: Option<String>,
}

impl RawCheck {
    pub fn state(&self) -> CheckState {
        match (&self.state, &self.status) {
            (Some(state), _) => CheckState::of_status(state),
            (None, Some(status)) => CheckState::of_run(status, self.conclusion.as_deref()),
            (None, None) => CheckState::Unclear,
        }
    }
}

/// A list of GraphQL with the number of all its entries.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct List<T> {
    total_count: usize,
    nodes: Vec<T>,
}

impl<T> List<T> {
    /// The entries, when the answer has all of them.
    pub fn whole(self) -> Result<Vec<T>, Invalid> {
        if self.total_count != self.nodes.len() || self.total_count > LIST_LIMIT {
            return Err(Invalid::Partial);
        }
        Ok(self.nodes)
    }
}

/// The `statusCheckRollup` of a commit.
#[derive(Debug, Deserialize)]
pub(crate) struct Rollup<T> {
    pub contexts: List<T>,
}

/// The fields `T` of the commit `oid` in the answer of a GraphQL query for
/// `repository.object`. An answer for another commit gives no facts.
pub(crate) fn commit<T: DeserializeOwned>(text: &str, oid: &str) -> Result<T, Invalid> {
    #[derive(Deserialize)]
    struct Answer<T> {
        data: Data<T>,
    }
    #[derive(Deserialize)]
    struct Data<T> {
        repository: Option<Repository<T>>,
    }
    #[derive(Deserialize)]
    struct Repository<T> {
        object: Option<Commit<T>>,
    }
    #[derive(Deserialize)]
    struct Commit<T> {
        #[serde(default)]
        oid: String,
        #[serde(flatten)]
        fields: T,
    }
    let answer: Answer<T> = json(text)?;
    let object = answer.data.repository.and_then(|found| found.object);
    let object = object.filter(|object| object.oid == oid);
    object.map(|object| object.fields).ok_or(Invalid::NoCommit)
}

/// Asks GitHub with the GraphQL text `query` for the commit `oid`, never for a
/// branch. `read` makes the result from the fields of the commit. `repository`
/// is `None` for the repository that `gh` finds in `dir`.
pub(crate) async fn read_commit<R: Runner, T: DeserializeOwned, U>(
    runner: &R,
    dir: &Path,
    repository: Option<&Repository>,
    oid: &str,
    query: &str,
    read: impl FnOnce(T) -> Result<U, Invalid>,
) -> Result<U, PullRequestError> {
    let place = match repository {
        Some(repository) => vec![
            format!("--hostname={}", repository.host),
            "-f".to_owned(),
            format!("owner={}", repository.owner),
            "-f".to_owned(),
            format!("name={}", repository.name),
        ],
        // `gh` puts the repository of the directory into {owner} and {repo}.
        None => ["-F", "owner={owner}", "-F", "name={repo}"]
            .map(str::to_owned)
            .to_vec(),
    };
    let (oid_arg, query) = (format!("oid={oid}"), format!("query={query}"));
    let mut args = vec!["api", "graphql"];
    args.extend(place.iter().map(String::as_str));
    args.extend(["-f", &oid_arg, "-f", &query]);
    let call = Call::new(Program::Gh, dir, &args);
    let finished = runner.run(&call).await?;
    if !finished.success {
        return Err(call.failed(&finished));
    }
    let found = commit(&finished.stdout, oid).and_then(read);
    found.map_err(|err| call.unexpected(err.to_string()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PullState {
    Open,
    Closed,
    Merged,
}

impl PullState {
    pub fn word(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Closed => "closed",
            Self::Merged => "merged",
        }
    }
}

/// The state, the branches and the commits of a pull request in the JSON of
/// `gh pr`. A field that the query did not ask for is `None`. The methods
/// give validated values.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PullFacts {
    pub head_ref_name: String,
    /// The head branch is in a fork. Its name tells nothing about a branch of
    /// the repository.
    pub is_cross_repository: bool,
    #[serde(default)]
    pub base_ref_name: Option<String>,
    #[serde(default)]
    pub head_ref_oid: Option<String>,
    #[serde(default)]
    pub is_draft: Option<bool>,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    merge_commit: Option<Oid>,
}

#[derive(Debug, Deserialize)]
struct Oid {
    oid: String,
}

impl PullFacts {
    pub fn state(&self) -> Result<PullState, Invalid> {
        match self.state.as_deref() {
            Some("OPEN") => Ok(PullState::Open),
            Some("CLOSED") => Ok(PullState::Closed),
            Some("MERGED") => Ok(PullState::Merged),
            _ => Err(Invalid::State),
        }
    }

    /// True when the head is the branch `branch` of the repository itself.
    pub fn is_from(&self, branch: &str) -> bool {
        !self.is_cross_repository && self.head_ref_name == branch
    }

    pub fn base(&self) -> Result<&str, Invalid> {
        self.base_ref_name.as_deref().ok_or(Invalid::Base)
    }

    /// The head commit. git gets this id as an argument.
    pub fn head(&self) -> Result<&str, Invalid> {
        let head = self.head_ref_oid.as_deref();
        head.filter(|oid| is_commit_id(oid))
            .ok_or(Invalid::CommitId)
    }

    /// The commit on the target branch that the merge made, when there is one.
    pub fn merge(&self) -> Result<Option<&str>, Invalid> {
        match &self.merge_commit {
            Some(merge) if !is_commit_id(&merge.oid) => Err(Invalid::CommitId),
            merge => Ok(merge.as_ref().map(|merge| merge.oid.as_str())),
        }
    }
}

#[cfg(test)]
pub(crate) mod fixtures;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_word_of_github_gives_one_state() {
        use CheckState::{Failed, Passed, Pending, Skipped, Unclear};
        for (conclusion, state) in [
            ("SUCCESS", Passed),
            ("NEUTRAL", Skipped),
            ("SKIPPED", Skipped),
            ("FAILURE", Failed),
            ("CANCELLED", Unclear),
            ("STALE", Unclear),
            ("TIMED_OUT", Unclear),
            ("NEW_WORD", Unclear),
        ] {
            let found = CheckState::of_run("COMPLETED", Some(conclusion));
            assert_eq!(found, state, "{conclusion}");
            // An old conclusion does not count while the check runs again.
            let again = CheckState::of_run("QUEUED", Some(conclusion));
            assert_eq!(again, Pending, "{conclusion}");
        }
        assert_eq!(CheckState::of_run("COMPLETED", None), Unclear);
        for (word, state) in [
            ("SUCCESS", Passed),
            ("PENDING", Pending),
            ("EXPECTED", Pending),
            ("FAILURE", Failed),
            ("ERROR", Unclear),
        ] {
            assert_eq!(CheckState::of_status(word), state, "{word}");
        }
        // A conclusion without a status is not a result.
        let check: RawCheck = json(r#"{"conclusion": "SUCCESS"}"#).unwrap();
        assert_eq!(check.state(), Unclear);
    }

    #[test]
    fn the_facts_of_a_pull_request_are_validated() {
        let facts = |pull: &serde_json::Value| json::<PullFacts>(&pull.to_string()).unwrap();
        for fixture in fixtures::pulls() {
            let pull = facts(&fixture.json);
            let state = match fixture.name {
                "closed" => PullState::Closed,
                "merged" => PullState::Merged,
                _ => PullState::Open,
            };
            let name = fixture.name;
            assert_eq!(pull.state().unwrap(), state, "{name}");
            assert_eq!(pull.is_from(fixtures::BRANCH), name != "fork", "{name}");
            assert!(!pull.is_from("other"), "{name}");
            assert_eq!(pull.is_draft, Some(name == "draft"), "{name}");
            let is_commit = pull.head().unwrap() == fixtures::COMMIT;
            assert_eq!(is_commit, name != "wrong commit", "{name}");
            let merge = (name == "merged").then_some(fixtures::MERGE);
            assert_eq!(pull.merge().unwrap(), merge, "{name}");
        }
        let broken = |key: &str, value: serde_json::Value| {
            let mut pull = fixtures::pull("open");
            pull[key] = value;
            facts(&pull)
        };
        for state in ["open", "NEW_WORD", ""] {
            assert!(broken("state", state.into()).state().is_err(), "{state}");
        }
        for oid in ["--exec=x", "a1", ""] {
            assert!(broken("headRefOid", oid.into()).head().is_err(), "{oid}");
            let merge = serde_json::json!({ "oid": oid });
            assert!(broken("mergeCommit", merge).merge().is_err(), "{oid}");
        }
        assert!(broken("baseRefName", ().into()).base().is_err());
        // Without this fact, a fork could pass as a branch of the repository.
        let mut pull = fixtures::pull("open");
        pull.as_object_mut().unwrap().remove("isCrossRepository");
        assert!(json::<PullFacts>(&pull.to_string()).is_err());
    }
}

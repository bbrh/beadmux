//! The pull request operations of the promotion, of a voyage and of a deliver
//! run. The output of `gh` is untrusted.
//!
//! This module reads and writes, and each caller decides. A voyage and a
//! deliver run name the repository of the authorized URL, so no default of
//! `gh`, no remote of the project and no variable selects another one.

use std::ffi::OsString;
use std::path::Path;

use serde::Deserialize;

use crate::delegate::deliver::record::PullRequestRef;
use crate::delegate::deliver::summary::Summary;
use crate::delegate::text::clean_line;
use crate::github::{self, Invalid, PullFacts, PullState};
use crate::pull_request::{
    self, Call, Program, PullRequest, PullRequestError, Runner, remove_temp, temp_file,
};

type Result<T> = std::result::Result<T, PullRequestError>;

/// The most pull requests that one call reads, the newest first.
const PULL_LIMIT: &str = "100";
const PULL_FIELDS: &str = "number,url,state,headRefName,headRefOid,baseRefName,\
    isCrossRepository,isDraft,mergeCommit,title,body";

/// A repository on GitHub or on a GitHub Enterprise server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Repository {
    pub host: String,
    pub owner: String,
    pub name: String,
}

impl Repository {
    /// The repository of a push URL: `https://<host>/<owner>/<name>`,
    /// `ssh://[<user>@]<host>[:<port>]/<owner>/<name>` or
    /// `[<user>@]<host>:<owner>/<name>`, each also with `.git`. `Err` gives
    /// the reason why the URL is not usable.
    pub fn of(url: &str) -> std::result::Result<Self, &'static str> {
        const FORM: &str = "its push URL is not the HTTPS or SSH address of a GitHub repository";
        let (host, path) = if let Some(rest) = url.strip_prefix("https://") {
            let (host, path) = rest.split_once('/').ok_or(FORM)?;
            if host.contains('@') {
                // The record and the messages show the URL.
                return Err("its push URL contains a login. Use a credential helper of git");
            }
            (host, path)
        } else if let Some(rest) = url.strip_prefix("ssh://") {
            let (host, path) = rest.split_once('/').ok_or(FORM)?;
            let host = host.rsplit_once('@').map_or(host, |(_, host)| host);
            let host = host.split_once(':').map_or(host, |(host, _)| host);
            (host, path)
        } else if !url.contains("://") {
            let (host, path) = url.split_once(':').ok_or(FORM)?;
            (
                host.rsplit_once('@').map_or(host, |(_, host)| host),
                path.strip_prefix('/').unwrap_or(path),
            )
        } else {
            return Err(FORM);
        };
        let path = path.strip_suffix('/').unwrap_or(path);
        let path = path.strip_suffix(".git").unwrap_or(path);
        let (owner, name) = path.split_once('/').ok_or(FORM)?;
        let valid = |part: &str| {
            !part.is_empty()
                && !part.starts_with(['-', '.'])
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        };
        // GitHub permits names such as `.github`.
        let valid_name = valid(name.strip_prefix('.').unwrap_or(name));
        if !valid(host) || !valid(owner) || !valid_name {
            return Err(FORM);
        }
        let host = host.to_ascii_lowercase();
        let host = match host.as_str() {
            "ssh.github.com" | "www.github.com" => "github.com".to_owned(),
            _ => host,
        };
        Ok(Self {
            host,
            owner: owner.to_owned(),
            name: name.to_owned(),
        })
    }

    /// The value of `gh --repo`.
    pub fn full(&self) -> String {
        format!("{}/{}/{}", self.host, self.owner, self.name)
    }
}

/// A pull request of the repository, not of a fork.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Pull {
    pub pull: PullRequestRef,
    pub state: PullState,
    pub source: String,
    /// The target branch.
    pub base: String,
    /// The head commit on GitHub, when `gh` gives it.
    pub head: Option<String>,
    /// The commit on the target branch that the merge made.
    pub merge: Option<String>,
    /// `None`: `gh` does not tell.
    pub is_draft: Option<bool>,
    /// The untrusted title and text as GitHub has them, when `gh` gives them.
    pub text: Option<Summary>,
}

#[derive(Deserialize)]
struct RawPull {
    number: u64,
    url: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(flatten)]
    facts: PullFacts,
}

/// Which pull requests [`pulls`] reads.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Select<'a> {
    /// Those of this branch, in each state.
    Branch(&'a str),
    /// The merged ones to this target, from each branch.
    MergedTo(&'a str),
}

/// The pull requests, the newest first. `repository` is `None` for the
/// repository that `gh` finds in `dir`.
pub(crate) async fn pulls<R: Runner>(
    runner: &R,
    dir: &Path,
    repository: Option<&Repository>,
    select: Select<'_>,
) -> Result<Vec<Pull>> {
    let (filter, state) = match select {
        Select::Branch(branch) => (format!("--head={branch}"), "--state=all"),
        Select::MergedTo(target) => (format!("--base={target}"), "--state=merged"),
    };
    let args = [
        "pr",
        "list",
        &filter,
        state,
        "--limit",
        PULL_LIMIT,
        "--json",
        PULL_FIELDS,
    ];
    let mut call = Call::new(Program::Gh, dir, &args);
    let repository = repository.map(|name| OsString::from(format!("--repo={}", name.full())));
    call.args.extend(repository);
    let finished = runner.run(&call).await?;
    if !finished.success {
        return Err(call.failed(&finished));
    }
    let unexpected = |err: Invalid| call.unexpected(err.to_string());
    let raw: Vec<RawPull> = github::json(&finished.stdout).map_err(unexpected)?;
    let mut out = Vec::new();
    for pull in raw {
        let base = clean_line(pull.facts.base().map_err(unexpected)?);
        let is_selected = match select {
            Select::Branch(branch) => pull.facts.is_from(branch),
            Select::MergedTo(target) => !pull.facts.is_cross_repository && base == target,
        };
        if !is_selected {
            continue;
        }
        out.push(Pull {
            pull: PullRequestRef {
                number: pull.number,
                url: web_address(&pull.url)
                    .ok_or_else(|| call.unexpected("a pull request without a web address"))?,
            },
            state: pull.facts.state().map_err(unexpected)?,
            base,
            // A caller that needs the commit refuses a pull request without one.
            head: pull.facts.head().ok().map(str::to_owned),
            merge: pull.facts.merge().map_err(unexpected)?.map(str::to_owned),
            is_draft: pull.facts.is_draft,
            text: pull
                .title
                .zip(pull.body)
                .map(|(title, body)| Summary { title, body }),
            source: pull.facts.head_ref_name,
        });
    }
    Ok(out)
}

/// Opens the pull request of the branch, as a draft or as ready.
pub(crate) async fn open<R: Runner>(
    runner: &R,
    dir: &Path,
    repository: &Repository,
    branch: &str,
    target: &str,
    summary: &Summary,
    draft: bool,
) -> Result<PullRequestRef> {
    let pr = PullRequest {
        project_root: dir.to_path_buf(),
        branch: branch.to_owned(),
        base: target.to_owned(),
        bead_id: String::new(),
        title: summary.title.clone(),
        description: String::new(),
    };
    let body = summary.body.clone();
    let url = pull_request::create(runner, &pr, Some(&repository.full()), body, draft).await?;
    let number = url.rsplit('/').next().and_then(|last| last.parse().ok());
    match (web_address(&url), number) {
        (Some(url), Some(number)) => Ok(PullRequestRef { number, url }),
        _ => Err(PullRequestError::Output {
            command: "gh pr create".to_owned(),
            reason: "no pull request number in the URL".to_owned(),
        }),
    }
}

/// Replaces the title and the text of the pull request `number`. It uses
/// the REST API: `gh pr edit` also reads the classic projects, and GitHub
/// refuses this for an old `gh`.
pub(crate) async fn edit<R: Runner>(
    runner: &R,
    dir: &Path,
    repository: &Repository,
    number: u64,
    summary: &Summary,
) -> Result<()> {
    let text = serde_json::json!({"title": summary.title, "body": summary.body}).to_string();
    let file = temp_file(".json", text).await?;
    let mut call = Call::new(
        Program::Gh,
        dir,
        &[
            "api",
            "--method=PATCH",
            "--silent",
            &format!("--hostname={}", repository.host),
            &format!(
                "repos/{}/{}/pulls/{number}",
                repository.owner, repository.name
            ),
        ],
    );
    let mut input = OsString::from("--input=");
    input.push(&file);
    call.args.push(input);
    let finished = runner.run(&call).await;
    remove_temp(file).await?;
    let finished = finished?;
    if finished.success {
        Ok(())
    } else {
        Err(call.failed(&finished))
    }
}

/// Marks the draft pull request `number` as ready.
pub(crate) async fn mark_ready<R: Runner>(
    runner: &R,
    dir: &Path,
    repository: &Repository,
    number: u64,
) -> Result<()> {
    let repo = format!("--repo={}", repository.full());
    let call = Call::new(
        Program::Gh,
        dir,
        &["pr", "ready", &number.to_string(), &repo],
    );
    let finished = runner.run(&call).await?;
    if finished.success {
        Ok(())
    } else {
        Err(call.failed(&finished))
    }
}

/// The web address `text` when it is one.
pub(crate) fn web_address(text: &str) -> Option<String> {
    let url = clean_line(text);
    let valid =
        url.starts_with("https://") && !url.contains(|c: char| c.is_whitespace() || c.is_control());
    valid.then_some(url)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::github::fixtures::{self, Answer, BRANCH, COMMIT, TARGET};

    #[test]
    fn a_push_url_gives_the_repository_for_gh() {
        for url in [
            "https://github.com/acme/app",
            "https://github.com/acme/app.git",
            "https://www.github.com/acme/app.git/",
            "ssh://git@github.com/acme/app.git",
            "ssh://git@ssh.github.com:443/acme/app.git",
            "git@github.com:acme/app.git",
            "GitHub.com:/acme/app",
        ] {
            let found = Repository::of(url).unwrap().full();
            assert_eq!(found, "github.com/acme/app", "{url}");
        }
        let found = Repository::of("https://git.corp.test/a-b/.github").unwrap();
        assert_eq!(found.full(), "git.corp.test/a-b/.github");
        for url in [
            "/srv/repo.git",
            "../repo",
            "file:///srv/a/b",
            "http://github.com/acme/app",
            "https://token@github.com/acme/app",
            "https://user:secret@github.com/acme/app",
            "https://git.corp.test:8443/acme/app",
            "https://github.com/acme",
            "https://github.com/acme/app/more",
            "https://github.com/acme/..",
            "https://github.com/acme/app?x=1",
            "ext::sh -c x/y",
            "git@-oProxyCommand=x:acme/app",
            "",
        ] {
            assert!(Repository::of(url).is_err(), "{url}");
        }
    }

    #[tokio::test]
    async fn a_publish_gets_the_facts_of_its_own_branch_only() {
        let (dir, repository) = (Path::new("/repo"), "https://github.test/acme/app");
        let repository = Repository::of(repository).unwrap();
        let read = async |json: &serde_json::Value| {
            let gh = Answer::new(&serde_json::json!([json]));
            pulls(&gh, dir, Some(&repository), Select::Branch(BRANCH)).await
        };
        for fixture in fixtures::pulls() {
            let name = fixture.name;
            let found = read(&fixture.json).await.unwrap();
            let state = match name {
                "open" | "draft" | "wrong commit" => PullState::Open,
                "closed" => PullState::Closed,
                "merged" => PullState::Merged,
                "fork" => {
                    assert_eq!(found, [], "{name}");
                    continue;
                }
                _ => panic!("no decision for {name}"),
            };
            let pull = &found[0];
            assert_eq!((pull.state, pull.base.as_str()), (state, TARGET), "{name}");
            assert_eq!(pull.is_draft, Some(name == "draft"), "{name}");
            let is_commit = pull.head.as_deref() == Some(COMMIT);
            assert_eq!(is_commit, name != "wrong commit", "{name}");
        }
        let mut pull = fixtures::pull("open");
        pull["headRefOid"] = "--exec=x".into();
        assert_eq!(read(&pull).await.unwrap()[0].head, None);
        pull["state"] = "NEW_WORD".into();
        assert!(read(&pull).await.is_err());
    }
}

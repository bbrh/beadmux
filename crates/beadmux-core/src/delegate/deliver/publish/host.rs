//! The pull requests of a proposal on GitHub. Each `gh` call names the
//! repository of the authorized URL, so no default of `gh`, no remote of
//! the project and no variable selects another one. The output is
//! untrusted.

use std::ffi::OsString;
use std::path::Path;

use serde::Deserialize;

use crate::delegate::deliver::record::PullRequestRef;
use crate::delegate::deliver::summary::Summary;
use crate::delegate::text::clean_line;
use crate::pull_request::{
    self, Call, Program, PullRequest, PullRequestError, Runner, remove_temp, temp_file,
};
use crate::worktree::is_commit_id;

type Result<T> = std::result::Result<T, PullRequestError>;

/// The most pull requests that one call reads, the newest first.
const PULL_LIMIT: &str = "100";
const PULL_FIELDS: &str =
    "number,url,state,headRefName,headRefOid,baseRefName,isCrossRepository,isDraft,title,body";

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PullState {
    Open,
    Closed,
    Merged,
}

/// A pull request of the proposal branch, not of a fork.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Pull {
    pub pull: PullRequestRef,
    pub state: PullState,
    /// The target branch.
    pub base: String,
    /// The head commit on GitHub, when `gh` gives it.
    pub head: Option<String>,
    /// `None`: `gh` does not tell.
    pub is_draft: Option<bool>,
    /// The untrusted title and text as GitHub has them, when `gh` gives them.
    pub text: Option<Summary>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawPull {
    number: u64,
    url: String,
    state: String,
    head_ref_name: String,
    base_ref_name: String,
    is_cross_repository: bool,
    #[serde(default)]
    head_ref_oid: Option<String>,
    #[serde(default)]
    is_draft: Option<bool>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    body: Option<String>,
}

/// All pull requests of the branch `branch`, the newest first.
pub(crate) async fn pulls<R: Runner>(
    runner: &R,
    dir: &Path,
    repository: &Repository,
    branch: &str,
) -> Result<Vec<Pull>> {
    let call = Call::new(
        Program::Gh,
        dir,
        &[
            "pr",
            "list",
            &format!("--repo={}", repository.full()),
            &format!("--head={branch}"),
            "--state=all",
            "--limit",
            PULL_LIMIT,
            "--json",
            PULL_FIELDS,
        ],
    );
    let finished = runner.run(&call).await?;
    if !finished.success {
        return Err(call.failed(&finished));
    }
    let raw: Vec<RawPull> = serde_json::from_str(finished.stdout.trim())
        .map_err(|err| call.unexpected(format!("invalid JSON: {err}")))?;
    let mut out = Vec::new();
    for pull in raw {
        if pull.is_cross_repository || pull.head_ref_name != branch {
            continue;
        }
        let state = match pull.state.as_str() {
            "OPEN" => PullState::Open,
            "CLOSED" => PullState::Closed,
            "MERGED" => PullState::Merged,
            _ => return Err(call.unexpected("an unknown state of a pull request")),
        };
        out.push(Pull {
            pull: PullRequestRef {
                number: pull.number,
                url: web_address(&pull.url)
                    .ok_or_else(|| call.unexpected("a pull request without a web address"))?,
            },
            state,
            base: clean_line(&pull.base_ref_name),
            head: pull.head_ref_oid.filter(|oid| is_commit_id(oid)),
            is_draft: pull.is_draft,
            text: pull
                .title
                .zip(pull.body)
                .map(|(title, body)| Summary { title, body }),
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
}

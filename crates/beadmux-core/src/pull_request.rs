//! Pull requests for the branch of an agent session (ARCHITECTURE 8.15).
//!
//! The agent does not push and does not open the pull request: its sandbox
//! gives it no network access to the git host and no credentials. `bdm`
//! does these steps on the host, with the git and `gh` credentials of the
//! user ([`open`]):
//!
//! 1. It refuses a branch without commits that are not in the base branch.
//! 2. `git push -u origin <branch>` in the project root.
//! 3. `gh pr view <branch> --json url,state`. When the branch has an open
//!    pull request, the push updated it, and `bdm` makes no second one.
//! 4. Else `gh pr create` with the bead title and a body file.
//!
//! The caller checks the files with changes that are not committed, and
//! adds the bead comment. All calls use argv elements, never a shell. The
//! bead description goes into a temporary body file, and the title into one
//! `--title=<title>` element, so bead text never becomes a flag. A
//! [`Runner`] runs the commands, so tests can replace git and `gh`.

use std::ffi::OsString;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use beadmux_beads::{BeadId, BeadsError};
use serde::Deserialize;
use tempfile::TempPath;
use tokio::process::Command;

use crate::decisions::Backend;
use crate::error::{CoreError, io_err};
use crate::fsutil::blocking;
use crate::worktree::{GIT_REPO_ENV, REMOTE};

/// The time limit of `git push`: it sends the commits and runs the
/// `pre-push` hook.
pub(crate) const PUSH_TIMEOUT: Duration = Duration::from_secs(300);
/// The time limit of the other calls.
const CALL_TIMEOUT: Duration = Duration::from_secs(60);
/// The most characters of the bead description in the body.
pub const DESCRIPTION_LIMIT: usize = 4000;
/// The most commit subjects in the body.
pub const SUBJECT_LIMIT: usize = 50;
/// The start of the error of `gh pr view` for a branch without a pull
/// request.
const NO_PULL_REQUEST: &str = "no pull requests found";

/// An error of [`open`] and of the calls of [`crate::pr_list`].
#[derive(Debug, thiserror::Error)]
pub enum PullRequestError {
    /// The branch has no commits that are not in the base branch.
    #[error("the branch {branch} has no commits that are not in {base}, so bdm pushed nothing")]
    NoCommits {
        /// The session branch.
        branch: String,
        /// The base branch.
        base: String,
    },
    /// The base branch is not a local branch and not a branch of `origin`
    /// that git knows.
    #[error(
        "the base branch {0} is not a local branch and not a branch of origin. \
         Run git fetch, or select another base branch"
    )]
    UnknownBase(String),
    /// The program is not on the `PATH`.
    #[error("{0} is not installed")]
    NotInstalled(&'static str),
    /// The program did not finish in its time limit.
    #[error("`{command}` did not finish in {secs}s")]
    Timeout {
        /// The command line, for the message.
        command: String,
        /// The time limit.
        secs: u64,
    },
    /// The program did not start.
    #[error("cannot run `{command}`: {source}")]
    Spawn {
        /// The command line, for the message.
        command: String,
        /// The cause.
        #[source]
        source: std::io::Error,
    },
    /// The program failed. The message is its stderr.
    #[error("`{command}` failed: {message}")]
    Failed {
        /// The command line, for the message.
        command: String,
        /// The stderr of the program, or its exit status.
        message: String,
    },
    /// The repository has no pull request with this number.
    #[error("the repository has no pull request #{0}")]
    UnknownPullRequest(u64),
    /// The pull request is closed or merged.
    #[error("the pull request #{number} is {state}, not open")]
    NotOpen {
        /// The number of the pull request.
        number: u64,
        /// The state from `gh` in lowercase, for example `merged`.
        state: String,
    },
    /// The output of the program does not have the expected form.
    #[error("`{command}` gave an unexpected result: {reason}")]
    Output {
        /// The command line, for the message.
        command: String,
        /// What is wrong.
        reason: String,
    },
    /// The body file cannot be written or removed.
    #[error(transparent)]
    Core(#[from] CoreError),
}

/// A program that a [`Runner`] starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Program {
    Git,
    Gh,
    /// The Vercel CLI, for the deployment list ([`crate::vercel`]).
    Vercel,
}

impl Program {
    /// The name of the program, for the messages.
    pub fn name(self) -> &'static str {
        match self {
            Self::Git => "git",
            Self::Gh => "gh",
            Self::Vercel => "vercel",
        }
    }
}

/// One command that a [`Runner`] runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Call {
    pub program: Program,
    pub args: Vec<OsString>,
    /// The current directory: the project root. For the Vercel CLI, it is
    /// the private directory of the call ([`crate::vercel`]).
    pub dir: PathBuf,
    pub timeout: Duration,
}

impl Call {
    pub(crate) fn new(program: Program, dir: &Path, args: &[&str]) -> Self {
        Self {
            program,
            args: args.iter().map(OsString::from).collect(),
            dir: dir.to_path_buf(),
            timeout: CALL_TIMEOUT,
        }
    }

    /// The command line, for the messages and the log.
    pub fn shown(&self) -> String {
        let mut line = self.program.name().to_owned();
        for arg in &self.args {
            line.push(' ');
            line.push_str(&arg.to_string_lossy());
        }
        line
    }

    pub(crate) fn failed(&self, finished: &Finished) -> PullRequestError {
        let stderr = finished.stderr.trim();
        PullRequestError::Failed {
            command: self.shown(),
            message: if stderr.is_empty() {
                "the exit status is not 0".to_owned()
            } else {
                stderr.to_owned()
            },
        }
    }

    pub(crate) fn unexpected(&self, reason: impl Into<String>) -> PullRequestError {
        PullRequestError::Output {
            command: self.shown(),
            reason: reason.into(),
        }
    }
}

/// The result of a command that ran.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Finished {
    /// The exit status is 0.
    pub success: bool,
    /// The exit status. `None`: a signal stopped the program.
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

/// Runs the commands of the pull request steps, and the commands of the
/// other modules that read from git, `gh` or the Vercel CLI.
pub trait Runner: Sync {
    /// Runs `call` and returns its output, also when its exit status is not
    /// 0. An error means that the command did not run to its end.
    fn run(&self, call: &Call) -> impl Future<Output = Result<Finished, PullRequestError>> + Send;
}

/// The [`Runner`] that starts git, `gh` and the Vercel CLI. The stdin of
/// each program is `/dev/null`. git and `gh` never ask on the terminal: a
/// missing credential gives an error.
#[derive(Debug, Clone)]
pub struct SystemRunner {
    /// The `gh` program: a name on the `PATH` or a path.
    gh: PathBuf,
    /// The Vercel CLI: a name on the `PATH` or a path.
    vercel: PathBuf,
}

impl Default for SystemRunner {
    fn default() -> Self {
        Self {
            gh: PathBuf::from("gh"),
            vercel: PathBuf::from("vercel"),
        }
    }
}

impl SystemRunner {
    /// A runner with the `gh` program `gh`.
    pub fn with_gh(gh: impl Into<PathBuf>) -> Self {
        Self {
            gh: gh.into(),
            ..Self::default()
        }
    }

    /// A runner with the Vercel CLI `vercel`.
    pub fn with_vercel(vercel: impl Into<PathBuf>) -> Self {
        Self {
            vercel: vercel.into(),
            ..Self::default()
        }
    }
}

impl Runner for SystemRunner {
    async fn run(&self, call: &Call) -> Result<Finished, PullRequestError> {
        let mut command = match call.program {
            Program::Git => Command::new("git"),
            Program::Gh => Command::new(&self.gh),
            Program::Vercel => Command::new(&self.vercel),
        };
        command
            .args(&call.args)
            .current_dir(&call.dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .env("GIT_TERMINAL_PROMPT", "0");
        if call.program == Program::Gh {
            command
                .env("GH_PROMPT_DISABLED", "1")
                .env("GH_NO_UPDATE_NOTIFIER", "1");
        }
        if call.program == Program::Vercel {
            // `PWD` of `bdm` can name the project root. The Vercel CLI
            // runs in a private directory ([`crate::vercel`]).
            command.env("PWD", &call.dir);
        }
        for key in GIT_REPO_ENV {
            command.env_remove(key);
        }
        let output = match tokio::time::timeout(call.timeout, command.output()).await {
            Err(_) => {
                return Err(PullRequestError::Timeout {
                    command: call.shown(),
                    secs: call.timeout.as_secs(),
                });
            }
            Ok(Err(err)) if err.kind() == std::io::ErrorKind::NotFound => {
                return Err(PullRequestError::NotInstalled(call.program.name()));
            }
            Ok(Err(source)) => {
                return Err(PullRequestError::Spawn {
                    command: call.shown(),
                    source,
                });
            }
            Ok(Ok(output)) => output,
        };
        tracing::debug!(command = %call.shown(), status = ?output.status.code(), "pull request step");
        Ok(Finished {
            success: output.status.success(),
            code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }
}

/// The inputs of [`open`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullRequest {
    /// The directory where git and `gh` run.
    pub project_root: PathBuf,
    /// The session branch, without `refs/heads/`.
    pub branch: String,
    /// The base branch on `origin`, for example `main`.
    pub base: String,
    pub bead_id: String,
    /// The bead title: the title of the pull request.
    pub title: String,
    /// The bead description, for the body.
    pub description: String,
}

/// The result of [`open`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Opened {
    /// The URL of the pull request.
    pub url: String,
    /// True when `bdm` made the pull request. False when the branch had an
    /// open pull request already: the push updated it.
    pub created: bool,
    /// The commits of the branch that are not in the base branch.
    pub commits: u32,
}

/// Pushes the session branch and opens a pull request to the base branch,
/// or finds the open pull request of the branch. See the module text for
/// the steps.
pub async fn open<R: Runner>(runner: &R, pr: &PullRequest) -> Result<Opened, PullRequestError> {
    let root = pr.project_root.as_path();
    let base = resolve_base(runner, pr).await?;
    let range = format!("{base}..refs/heads/{}", pr.branch);
    let count = Call::new(
        Program::Git,
        root,
        &["rev-list", "--count", "--end-of-options", &range, "--"],
    );
    let text = stdout_of(runner, &count).await?;
    let commits: u32 = text
        .trim()
        .parse()
        .map_err(|_| count.unexpected(format!("{:?} is not a number", text.trim())))?;
    if commits == 0 {
        return Err(PullRequestError::NoCommits {
            branch: pr.branch.clone(),
            base: pr.base.clone(),
        });
    }
    let log = Call::new(
        Program::Git,
        root,
        &[
            "log",
            "--reverse",
            "--format=%s",
            "--end-of-options",
            &range,
            "--",
        ],
    );
    let subjects = stdout_of(runner, &log).await?;
    let push = Call {
        timeout: PUSH_TIMEOUT,
        ..Call::new(Program::Git, root, &["push", "-u", REMOTE, &pr.branch])
    };
    stdout_of(runner, &push).await?;
    if let Some(url) = open_pull_request(runner, pr).await? {
        return Ok(Opened {
            url,
            created: false,
            commits,
        });
    }
    let text = body(&pr.bead_id, &pr.description, subjects.lines());
    Ok(Opened {
        url: create(runner, pr, None, text, false).await?,
        created: true,
        commits,
    })
}

/// Opens a pull request with the body `text` for a branch that the remote
/// has, and returns its URL. `repository` is `<host>/<owner>/<name>`.
/// `None`: `gh` selects the repository from the remotes of the project.
pub(crate) async fn create<R: Runner>(
    runner: &R,
    pr: &PullRequest,
    repository: Option<&str>,
    text: String,
    draft: bool,
) -> Result<String, PullRequestError> {
    let file = temp_file(".md", text).await?;
    let url = run_create(runner, pr, repository, &file, draft).await;
    remove_temp(file).await?;
    url
}

/// The text of the bead comment for the pull request `url`.
pub fn comment_text(url: &str) -> String {
    format!("PR: {url}")
}

/// Adds the comment of the pull request `url` to the bead one time. After a
/// read error, a second comment is better than none.
pub(crate) async fn link(beads: &impl Backend, bead: &BeadId, url: &str) -> Result<(), BeadsError> {
    let text = comment_text(url);
    let comments = beads.comments(bead).await.unwrap_or_default();
    if comments.iter().any(|comment| comment.text.trim() == text) {
        return Ok(());
    }
    beads.comment(bead, &text).await
}

/// Writes `text` to a new temporary file with the mode 0600.
pub(crate) async fn temp_file(suffix: &'static str, text: String) -> Result<TempPath, CoreError> {
    blocking(move || {
        let mut file = tempfile::Builder::new()
            .prefix("bdm-pr-")
            .suffix(suffix)
            .tempfile()
            .map_err(io_err("create", std::env::temp_dir()))?;
        std::io::Write::write_all(&mut file, text.as_bytes())
            .map_err(io_err("write", file.path()))?;
        Ok(file.into_temp_path())
    })
    .await
}

/// Removes a file of [`temp_file`].
pub(crate) async fn remove_temp(file: TempPath) -> Result<(), CoreError> {
    blocking(move || {
        let path = file.to_path_buf();
        file.close().map_err(io_err("remove", path))
    })
    .await
}

/// The ref of the base branch for the commit count: the local branch, else
/// the branch of `origin`.
async fn resolve_base<R: Runner>(runner: &R, pr: &PullRequest) -> Result<String, PullRequestError> {
    if pr.base.is_empty() {
        return Err(PullRequestError::UnknownBase(pr.base.clone()));
    }
    let local = format!("refs/heads/{}", pr.base);
    let remote = format!("refs/remotes/{REMOTE}/{}", pr.base);
    let call = Call::new(
        Program::Git,
        &pr.project_root,
        &["for-each-ref", "--format=%(refname)", &local, &remote],
    );
    let text = stdout_of(runner, &call).await?;
    // A pattern of `for-each-ref` also gives the refs below it.
    [local, remote]
        .into_iter()
        .find(|name| text.lines().any(|line| line == name))
        .ok_or_else(|| PullRequestError::UnknownBase(pr.base.clone()))
}

/// The URL of the open pull request of the session branch, if any.
async fn open_pull_request<R: Runner>(
    runner: &R,
    pr: &PullRequest,
) -> Result<Option<String>, PullRequestError> {
    #[derive(Deserialize)]
    struct View {
        url: String,
        state: String,
    }
    let call = Call::new(
        Program::Gh,
        &pr.project_root,
        &["pr", "view", &pr.branch, "--json", "url,state"],
    );
    let finished = runner.run(&call).await?;
    if !finished.success {
        if finished.stderr.contains(NO_PULL_REQUEST) {
            return Ok(None);
        }
        return Err(call.failed(&finished));
    }
    let view: View = serde_json::from_str(finished.stdout.trim())
        .map_err(|err| call.unexpected(format!("invalid JSON: {err}")))?;
    // A closed or merged pull request does not take new commits.
    Ok((view.state == "OPEN").then_some(view.url))
}

/// Runs `gh pr create` with the body file `body` and returns the URL of the
/// new pull request.
async fn run_create<R: Runner>(
    runner: &R,
    pr: &PullRequest,
    repository: Option<&str>,
    body: &Path,
    draft: bool,
) -> Result<String, PullRequestError> {
    let title = match pr.title.trim() {
        "" => pr.bead_id.as_str(),
        title => title,
    };
    // One element for each flag and its value, so a value that starts with
    // `-` stays a value.
    let mut call = Call::new(
        Program::Gh,
        &pr.project_root,
        &[
            "pr",
            "create",
            &format!("--base={}", pr.base),
            &format!("--head={}", pr.branch),
            &format!("--title={title}"),
        ],
    );
    let mut body_arg = OsString::from("--body-file=");
    body_arg.push(body);
    call.args.push(body_arg);
    call.args.extend(draft.then(|| OsString::from("--draft")));
    call.args
        .extend(repository.map(|name| OsString::from(format!("--repo={name}"))));
    let stdout = stdout_of(runner, &call).await?;
    stdout
        .lines()
        .map(str::trim)
        .rfind(|line| line.starts_with("https://") || line.starts_with("http://"))
        .map(str::to_owned)
        .ok_or_else(|| call.unexpected("no URL in the output"))
}

/// Runs `call` and returns its stdout. An exit status other than 0 gives
/// [`PullRequestError::Failed`] with the stderr.
async fn stdout_of<R: Runner>(runner: &R, call: &Call) -> Result<String, PullRequestError> {
    let finished = runner.run(call).await?;
    if finished.success {
        Ok(finished.stdout)
    } else {
        Err(call.failed(&finished))
    }
}

/// The body of a pull request: the bead id, the bead description (cut to
/// [`DESCRIPTION_LIMIT`] characters) and the commit subjects (at most
/// [`SUBJECT_LIMIT`]).
pub fn body<'a>(
    bead_id: &str,
    description: &str,
    subjects: impl Iterator<Item = &'a str>,
) -> String {
    let mut out = format!("Bead: {bead_id}\n");
    let description = description.trim();
    if !description.is_empty() {
        out.push('\n');
        let mut chars = description.chars();
        out.extend(chars.by_ref().take(DESCRIPTION_LIMIT));
        if chars.next().is_some() {
            out.push_str("\n\n(bdm cut the description. The bead has the full text.)");
        }
        out.push('\n');
    }
    let subjects: Vec<&str> = subjects.filter(|line| !line.trim().is_empty()).collect();
    if !subjects.is_empty() {
        out.push_str("\nCommits:\n\n");
        for subject in subjects.iter().take(SUBJECT_LIMIT) {
            out.push_str(&format!("- {subject}\n"));
        }
        if subjects.len() > SUBJECT_LIMIT {
            let more = subjects.len() - SUBJECT_LIMIT;
            out.push_str(&format!("- and {more} more\n"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// The state of the remote for the fake runner.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Remote {
        /// The branch has no pull request.
        Empty,
        /// The branch has a pull request with this state.
        Pr(&'static str),
    }

    /// Answers git and `gh` like a repository with the branches `main` and
    /// `bead/x`, and `commits` commits on `bead/x` that are not in `main`.
    struct Fake {
        commits: u32,
        remote: Remote,
        calls: Mutex<Vec<Call>>,
        /// The content of the body file at `gh pr create`.
        body: Mutex<Option<String>>,
    }

    impl Fake {
        fn new(commits: u32, remote: Remote) -> Self {
            Self {
                commits,
                remote,
                calls: Mutex::new(Vec::new()),
                body: Mutex::new(None),
            }
        }

        /// Each call as one line.
        fn lines(&self) -> Vec<String> {
            self.calls.lock().unwrap().iter().map(Call::shown).collect()
        }
    }

    fn ok(stdout: &str) -> Finished {
        Finished {
            success: true,
            stdout: stdout.to_owned(),
            stderr: String::new(),
            ..Finished::default()
        }
    }

    fn fail(stderr: &str) -> Finished {
        Finished {
            success: false,
            stdout: String::new(),
            stderr: stderr.to_owned(),
            ..Finished::default()
        }
    }

    impl Runner for Fake {
        async fn run(&self, call: &Call) -> Result<Finished, PullRequestError> {
            self.calls.lock().unwrap().push(call.clone());
            let args: Vec<String> = call
                .args
                .iter()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect();
            let first = |n: usize| args.iter().take(n).map(String::as_str).collect::<Vec<_>>();
            Ok(match (call.program, first(2).as_slice()) {
                (Program::Git, ["for-each-ref", _]) => {
                    ok("refs/heads/main\nrefs/remotes/origin/main\nrefs/heads/main/old\n")
                }
                (Program::Git, ["rev-list", _]) => ok(&format!("{}\n", self.commits)),
                (Program::Git, ["log", _]) => ok("Add the parser\nTest the parser\n"),
                (Program::Git, ["push", _]) => ok(""),
                (Program::Gh, ["pr", "view"]) => match self.remote {
                    Remote::Empty => fail("no pull requests found for branch \"bead/x\"\n"),
                    Remote::Pr(state) => ok(&format!(
                        "{{\"state\":\"{state}\",\"url\":\"https://example.test/pull/3\"}}\n"
                    )),
                },
                (Program::Gh, ["pr", "create"]) => {
                    let file = args
                        .iter()
                        .find_map(|arg| arg.strip_prefix("--body-file="))
                        .unwrap();
                    *self.body.lock().unwrap() = Some(std::fs::read_to_string(file).unwrap());
                    ok("Warning: 1 uncommitted change\nhttps://example.test/pull/4\n")
                }
                _ => fail(&format!("unexpected call {}", call.shown())),
            })
        }
    }

    fn request() -> PullRequest {
        PullRequest {
            project_root: PathBuf::from("/repo"),
            branch: "bead/x".to_owned(),
            base: "main".to_owned(),
            bead_id: "x".to_owned(),
            title: "-Fix the parser".to_owned(),
            description: "The parser fails on --flags.".to_owned(),
        }
    }

    #[tokio::test]
    async fn a_new_pull_request_gets_the_push_the_title_and_a_body_file() {
        let fake = Fake::new(2, Remote::Empty);
        let opened = open(&fake, &request()).await.unwrap();
        assert_eq!(
            opened,
            Opened {
                url: "https://example.test/pull/4".to_owned(),
                created: true,
                commits: 2,
            }
        );
        let lines = fake.lines();
        assert_eq!(
            lines[..5],
            [
                "git for-each-ref --format=%(refname) refs/heads/main refs/remotes/origin/main",
                "git rev-list --count --end-of-options refs/heads/main..refs/heads/bead/x --",
                "git log --reverse --format=%s --end-of-options \
                 refs/heads/main..refs/heads/bead/x --",
                "git push -u origin bead/x",
                "gh pr view bead/x --json url,state",
            ]
        );
        let calls = fake.calls.lock().unwrap().clone();
        let create = calls.last().unwrap();
        let args: Vec<String> = create
            .args
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            args[..5],
            [
                "pr",
                "create",
                "--base=main",
                "--head=bead/x",
                "--title=-Fix the parser"
            ]
        );
        let body_file = args[5].strip_prefix("--body-file=").unwrap();
        assert_eq!(args.len(), 6);
        assert!(!Path::new(body_file).exists(), "the body file stays");
        assert!(calls.iter().all(|call| call.dir == Path::new("/repo")));
        assert_eq!(calls[3].timeout, PUSH_TIMEOUT);
        assert_eq!(
            fake.body.lock().unwrap().as_deref(),
            Some(
                "Bead: x\n\nThe parser fails on --flags.\n\nCommits:\n\n\
                 - Add the parser\n- Test the parser\n"
            )
        );
    }

    #[tokio::test]
    async fn a_branch_without_commits_is_not_pushed() {
        let fake = Fake::new(0, Remote::Empty);
        let err = open(&fake, &request()).await.unwrap_err();
        assert!(
            matches!(&err, PullRequestError::NoCommits { branch, base }
                if branch == "bead/x" && base == "main"),
            "{err:?}"
        );
        assert!(fake.lines().iter().all(|line| !line.contains("push")));
    }

    #[tokio::test]
    async fn an_open_pull_request_gets_the_push_and_no_second_pull_request() {
        let fake = Fake::new(1, Remote::Pr("OPEN"));
        let opened = open(&fake, &request()).await.unwrap();
        assert_eq!(opened.url, "https://example.test/pull/3");
        assert!(!opened.created);
        let lines = fake.lines();
        assert!(lines.contains(&"git push -u origin bead/x".to_owned()));
        assert!(lines.iter().all(|line| !line.contains("pr create")));

        // A merged pull request takes no new commits: a new one opens.
        let fake = Fake::new(1, Remote::Pr("MERGED"));
        let opened = open(&fake, &request()).await.unwrap();
        assert!(opened.created);
        assert_eq!(opened.url, "https://example.test/pull/4");
    }

    #[tokio::test]
    async fn an_unknown_base_and_a_failed_step_give_errors() {
        let fake = Fake::new(1, Remote::Empty);
        let pr = PullRequest {
            base: "release".to_owned(),
            ..request()
        };
        let err = open(&fake, &pr).await.unwrap_err();
        assert!(matches!(err, PullRequestError::UnknownBase(ref b) if b == "release"));
        assert_eq!(fake.lines().len(), 1);

        // The local branch comes first. Without it, the branch of origin.
        let fake = Fake::new(1, Remote::Empty);
        assert_eq!(
            resolve_base(&fake, &request()).await.unwrap(),
            "refs/heads/main"
        );

        let call = Call::new(Program::Gh, Path::new("/repo"), &["pr", "view", "x"]);
        let err = call.failed(&fail("HTTP 401: Bad credentials\n"));
        assert_eq!(
            err.to_string(),
            "`gh pr view x` failed: HTTP 401: Bad credentials"
        );
    }

    #[test]
    fn the_body_cuts_a_long_description_and_many_subjects() {
        let long = "d".repeat(DESCRIPTION_LIMIT + 10);
        let subjects: Vec<String> = (1..=SUBJECT_LIMIT + 2).map(|n| format!("c{n}")).collect();
        let text = body("x", &long, subjects.iter().map(String::as_str));
        assert!(text.contains(&format!("{}\n\n(bdm cut", "d".repeat(DESCRIPTION_LIMIT))));
        assert!(!text.contains(&"d".repeat(DESCRIPTION_LIMIT + 1)));
        assert!(text.contains(&format!("- c{SUBJECT_LIMIT}\n- and 2 more\n")));
        assert_eq!(body("x", "  ", std::iter::empty()), "Bead: x\n");
    }

    /// Runs git in `dir`. The test fails when git fails.
    fn git(dir: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "user.email=test@example.com",
                "-c",
                "user.name=test",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    }

    /// A `gh` that writes its arguments to `gh.log`, keeps a copy of the
    /// body file, and has one open pull request after `pr create`.
    const FAKE_GH: &str = r#"#!/bin/sh
dir="$(dirname "$0")"
printf '%s\n' "$*" >> "$dir/gh.log"
case "$1 $2" in
  "pr view")
    if [ -f "$dir/open" ]; then
      echo '{"url":"https://example.test/pull/1","state":"OPEN"}'
    else
      echo "no pull requests found for branch \"$3\"" >&2
      exit 1
    fi ;;
  "pr create")
    for arg in "$@"; do
      case "$arg" in --body-file=*) cp "${arg#--body-file=}" "$dir/body.md" ;; esac
    done
    touch "$dir/open"
    echo "https://example.test/pull/1" ;;
  *) echo "fake gh: unknown command $*" >&2; exit 1 ;;
esac
"#;

    #[tokio::test]
    async fn the_system_runner_pushes_to_a_bare_origin_and_runs_gh() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let root = base.join("project");
        std::fs::create_dir(&root).unwrap();
        git(&root, &["init", "-q", "-b", "main"]);
        std::fs::write(root.join("README.md"), "test\n").unwrap();
        git(&root, &["add", "README.md"]);
        git(&root, &["commit", "-q", "-m", "init"]);
        let origin = base.join("origin.git");
        git(&base, &["init", "-q", "--bare", origin.to_str().unwrap()]);
        git(
            &root,
            &["remote", "add", "origin", origin.to_str().unwrap()],
        );
        git(&root, &["push", "-q", "origin", "main"]);
        git(&root, &["switch", "-q", "-c", "bead/x"]);
        std::fs::write(root.join("README.md"), "work\n").unwrap();
        git(&root, &["commit", "-q", "-a", "-m", "Do the work"]);
        git(&root, &["switch", "-q", "main"]);
        let gh = base.join("gh");
        beadmux_testutil::write_executable(&gh, FAKE_GH);
        let runner = SystemRunner::with_gh(&gh);
        let pr = PullRequest {
            project_root: root.clone(),
            branch: "bead/x".to_owned(),
            base: "main".to_owned(),
            bead_id: "x".to_owned(),
            title: "The work".to_owned(),
            description: "Do it.".to_owned(),
        };

        let opened = open(&runner, &pr).await.unwrap();
        assert!(opened.created);
        assert_eq!(opened.url, "https://example.test/pull/1");
        assert_eq!(
            git(&origin, &["rev-parse", "refs/heads/bead/x"]),
            git(&root, &["rev-parse", "refs/heads/bead/x"])
        );
        assert_eq!(git(&root, &["config", "branch.bead/x.remote"]), "origin\n");
        assert_eq!(
            std::fs::read_to_string(base.join("body.md")).unwrap(),
            "Bead: x\n\nDo it.\n\nCommits:\n\n- Do the work\n"
        );

        // A second run pushes again and finds the open pull request.
        git(&root, &["switch", "-q", "bead/x"]);
        std::fs::write(root.join("README.md"), "more\n").unwrap();
        git(&root, &["commit", "-q", "-a", "-m", "More work"]);
        let opened = open(&runner, &pr).await.unwrap();
        assert!(!opened.created);
        assert_eq!(opened.commits, 2);
        assert_eq!(
            git(&origin, &["rev-parse", "refs/heads/bead/x"]),
            git(&root, &["rev-parse", "HEAD"])
        );
        let log = std::fs::read_to_string(base.join("gh.log")).unwrap();
        assert_eq!(
            log.lines()
                .filter(|line| line.starts_with("pr create"))
                .count(),
            1,
            "{log}"
        );

        // A branch that is merged has nothing to push.
        git(&root, &["switch", "-q", "main"]);
        git(&root, &["merge", "-q", "--ff-only", "bead/x"]);
        let err = open(&runner, &pr).await.unwrap_err();
        assert!(matches!(err, PullRequestError::NoCommits { .. }), "{err:?}");

        // A missing gh.
        git(&root, &["switch", "-q", "bead/x"]);
        std::fs::write(root.join("README.md"), "again\n").unwrap();
        git(&root, &["commit", "-q", "-a", "-m", "Again"]);
        let missing = SystemRunner::with_gh(base.join("no-gh"));
        let err = open(&missing, &pr).await.unwrap_err();
        assert!(
            matches!(err, PullRequestError::NotInstalled("gh")),
            "{err:?}"
        );
    }
}

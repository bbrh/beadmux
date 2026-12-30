//! The request of an agent for `git pull --ff-only` in the project root
//! (ARCHITECTURE 8.29). A locked project session cannot run the command,
//! because it changes files. `bdm pull-root` writes a request, the operator
//! approves it in the TUI, and the TUI runs the command outside the lock.
//!
//! The files are in `<data>/projects/<hash>/pull/`:
//!
//! - `tui.lock`: each TUI holds a shared lock, so the command knows if a TUI
//!   runs.
//! - `request.lock`: the command holds it while it waits. A request without
//!   this lock is stale.
//! - `request.json`: the request. The TUI removes it before it runs the
//!   command, so one approval gives one run.
//! - `answer.json`: the answer to the request with the same id.
//!
//! An agent can write these files. Thus the approval is not a file: it is a
//! call of [`RootPullFiles::approve`] in the process of the TUI. The request
//! contains no command and no path, and the TUI reads the git state itself.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use uuid::Uuid;

use crate::agent::root_lock::check_operator;
use crate::error::{CoreError, Result, io_err};
use crate::flock::Flock;
use crate::fsutil::{atomic_write, blocking, read_optional, remove_optional};
use crate::paths::Paths;
use crate::worktree::{pull_ff_only, pull_state};

/// The time limit of `git pull --ff-only`.
pub const PULL_TIMEOUT: Duration = Duration::from_secs(120);
/// The time between two checks for an answer.
const POLL: Duration = Duration::from_millis(250);

/// A request that waits for the operator.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RootPullRequest {
    /// A new id for each run of `bdm pull-root`.
    pub id: Uuid,
    /// The agent session that asks: from its pane or from `BDM_SESSION`.
    /// The agent can write any text.
    pub session: Option<String>,
    /// The end of the request.
    pub until: DateTime<Utc>,
}

/// The git state of the project root that the operator sees. The pull runs
/// only in this state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RootPullState {
    /// The branch, for example `main`.
    pub branch: String,
    /// The commit id of `HEAD`.
    pub head: String,
    /// The upstream branch, for example `origin/main`.
    pub upstream: String,
}

/// A request and the state of the project root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RootPullOffer {
    /// The request.
    pub request: RootPullRequest,
    /// The state, or why git cannot pull.
    pub state: std::result::Result<RootPullState, String>,
}

/// The answer of the operator.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RootPullAnswer {
    /// The pull ended. The text is the output of git.
    Done(String),
    /// The pull failed. The text is the error.
    Failed(String),
    /// The operator said no.
    Refused,
}

/// The end of [`RootPullFiles::ask`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RootPullOutcome {
    /// The operator answered.
    Answer(RootPullAnswer),
    /// No answer before the time limit. The request is gone.
    TimedOut,
}

#[derive(Serialize, Deserialize)]
struct AnswerFile {
    id: Uuid,
    answer: RootPullAnswer,
}

/// A lock on a file of [`RootPullFiles`]. Drop releases it.
#[derive(Debug)]
pub struct RootPullLock {
    _lock: Flock,
}

/// The request files of one workspace.
#[derive(Debug, Clone)]
pub struct RootPullFiles {
    dir: PathBuf,
    root: PathBuf,
}

impl RootPullFiles {
    /// The files of `workspace`. `root` is its project root.
    pub fn new(paths: &Paths, workspace: &Path, root: &Path) -> Self {
        Self {
            dir: paths.root_pull_dir(workspace),
            root: root.to_path_buf(),
        }
    }

    fn request_file(&self) -> PathBuf {
        self.dir.join("request.json")
    }

    fn answer_file(&self) -> PathBuf {
        self.dir.join("answer.json")
    }

    fn open_lock(&self, name: &str) -> Result<(File, PathBuf)> {
        fs::create_dir_all(&self.dir).map_err(io_err("create directory", &self.dir))?;
        let path = self.dir.join(name);
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&path)
            .map_err(io_err("open", &path))?;
        Ok((file, path))
    }

    /// Takes a lock without a wait. `None`: another process holds it.
    fn try_lock(&self, name: &str, shared: bool) -> Result<Option<RootPullLock>> {
        let (file, path) = self.open_lock(name)?;
        let result = if shared {
            file.try_lock_shared()
        } else {
            file.try_lock()
        };
        match result {
            Ok(()) => Ok(Some(RootPullLock {
                _lock: Flock::new(file),
            })),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(err)) => Err(io_err("lock", path)(err)),
        }
    }

    /// Shows the agents that a TUI runs, until the drop of the result.
    /// `None`: a check of `bdm pull-root` holds the lock for a moment, so
    /// the TUI must try again. It blocks the thread.
    pub fn announce_tui(&self) -> Result<Option<RootPullLock>> {
        self.try_lock("tui.lock", true)
    }

    /// True when a TUI runs.
    pub(crate) fn is_tui_open(&self) -> Result<bool> {
        Ok(self.try_lock("tui.lock", false)?.is_none())
    }

    /// Writes a request and waits for the answer of the operator, at most
    /// `limit`. It fails at once when git cannot pull, when no TUI runs, and
    /// when another request waits.
    pub async fn ask(&self, session: Option<String>, limit: Duration) -> Result<RootPullOutcome> {
        pull_state(&self.root).await?;
        let files = self.clone();
        let until = Utc::now() + TimeDelta::from_std(limit).unwrap_or(TimeDelta::MAX / 2);
        let request = RootPullRequest {
            id: Uuid::new_v4(),
            session,
            until,
        };
        let id = request.id;
        let _lock = blocking(move || {
            if !files.is_tui_open()? {
                return Err(CoreError::RootPull(format!(
                    "no TUI of bdm runs for this project, so nobody can approve the request. Ask \
                     the operator to open bdm, or to run git pull --ff-only in {}",
                    files.root.display()
                )));
            }
            let lock = files.try_lock("request.lock", false)?.ok_or_else(|| {
                CoreError::RootPull("another request waits for the operator".to_owned())
            })?;
            remove_optional(&files.answer_file())?;
            write_json(&files.request_file(), &request)?;
            Ok(lock)
        })
        .await?;
        let guard = RemoveRequest(self.request_file());
        let mut end = tokio::time::Instant::now() + limit;
        let mut running = false;
        loop {
            let path = self.answer_file();
            let answer = blocking(move || read_json::<AnswerFile>(&path)).await?;
            if let Some(answer) = answer.filter(|answer| answer.id == id) {
                remove_optional(&self.answer_file())?;
                return Ok(RootPullOutcome::Answer(answer.answer));
            }
            if tokio::time::Instant::now() >= end {
                if running {
                    return Err(CoreError::RootPull(
                        "the operator approved the request, but bdm gave no result".to_owned(),
                    ));
                }
                // The TUI removes the file before it runs git. Only one side
                // can remove it, so a request that ended cannot run later.
                if guard.remove()? {
                    return Ok(RootPullOutcome::TimedOut);
                }
                running = true;
                end += PULL_TIMEOUT + Duration::from_secs(10);
            }
            tokio::time::sleep(POLL).await;
        }
    }

    /// The request that waits now, with the git state of the project root.
    /// A file that is not a request, a request after its end, and a request
    /// without its `bdm pull-root` give `None`.
    pub async fn offer(&self) -> Result<Option<RootPullOffer>> {
        let files = self.clone();
        let Some(request) = blocking(move || files.pending()).await? else {
            return Ok(None);
        };
        let state = pull_state(&self.root).await.map_err(|err| err.to_string());
        Ok(Some(RootPullOffer { request, state }))
    }

    fn pending(&self) -> Result<Option<RootPullRequest>> {
        // Most checks end here.
        if !self.request_file().exists() {
            return Ok(None);
        }
        let request = match read_json::<RootPullRequest>(&self.request_file()) {
            Ok(Some(request)) => request,
            Ok(None) => return Ok(None),
            Err(err) => {
                tracing::warn!(%err, "the request for a pull is not valid");
                return Ok(None);
            }
        };
        let waits = self.try_lock("request.lock", false)?.is_none();
        Ok((waits && Utc::now() < request.until).then_some(request))
    }

    /// Takes the request `id`, so that nobody can take it again.
    fn take(&self, id: Uuid) -> Result<()> {
        let gone = || CoreError::RootPull("the request does not wait any more".to_owned());
        if self.pending()?.is_none_or(|request| request.id != id) {
            return Err(gone());
        }
        match fs::remove_file(self.request_file()) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == ErrorKind::NotFound => Err(gone()),
            Err(err) => Err(io_err("delete", self.request_file())(err)),
        }
    }

    /// The operator said yes to `offer`: runs `git pull --ff-only` in the
    /// project root, one time. Nothing runs when the request does not wait
    /// any more, when the project root has another branch, commit or upstream
    /// than the operator saw, or when this process is not of the operator
    /// ([`check_operator`]). `caller` is the agent session that asks.
    pub async fn approve(&self, offer: &RootPullOffer, caller: Option<&str>) -> Result<String> {
        check_operator(&self.root, caller, "approve a pull of the project root").await?;
        let (files, id) = (self.clone(), offer.request.id);
        blocking(move || files.take(id)).await?;
        let result = self.pull(offer).await;
        let answer = match &result {
            Ok(text) => RootPullAnswer::Done(text.clone()),
            Err(err) => RootPullAnswer::Failed(err.to_string()),
        };
        self.answer(id, answer).await?;
        result
    }

    async fn pull(&self, offer: &RootPullOffer) -> Result<String> {
        let shown = offer.state.clone().map_err(CoreError::RootPull)?;
        if pull_state(&self.root).await? != shown {
            return Err(CoreError::RootPull(
                "the branch or the commit of the project root changed after the request was shown"
                    .to_owned(),
            ));
        }
        let output = pull_ff_only(&self.root, PULL_TIMEOUT).await?;
        Ok(output.trim().to_owned())
    }

    /// The operator said no to the request `id`.
    pub async fn refuse(&self, id: Uuid) -> Result<()> {
        let files = self.clone();
        blocking(move || files.take(id)).await?;
        self.answer(id, RootPullAnswer::Refused).await
    }

    async fn answer(&self, id: Uuid, answer: RootPullAnswer) -> Result<()> {
        let path = self.answer_file();
        blocking(move || write_json(&path, &AnswerFile { id, answer })).await
    }
}

/// Removes the request at the end of the wait, also when the wait stops
/// early.
struct RemoveRequest(PathBuf);

impl RemoveRequest {
    /// Returns false when the file does not exist.
    fn remove(&self) -> Result<bool> {
        match fs::remove_file(&self.0) {
            Ok(()) => Ok(true),
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(false),
            Err(err) => Err(io_err("delete", &self.0)(err)),
        }
    }
}

impl Drop for RemoveRequest {
    fn drop(&mut self) {
        // A file that stays is stale without its lock.
        let _ = self.remove();
    }
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let bytes = serde_json::to_vec(value).map_err(|source| CoreError::Json {
        path: path.to_path_buf(),
        source,
    })?;
    atomic_write(path, &bytes)
}

fn read_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    let Some(bytes) = read_optional(path)? else {
        return Ok(None);
    };
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|source| CoreError::Json {
            path: path.to_path_buf(),
            source,
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    use beadmux_testutil::{until_free, until_free_async};

    fn git(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(args)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    /// A project root on `main`, one commit behind its upstream.
    struct Fixture {
        _dir: tempfile::TempDir,
        root: PathBuf,
        next: String,
        files: RootPullFiles,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let base = fs::canonicalize(dir.path()).unwrap();
            let (origin, root) = (base.join("origin"), base.join("root"));
            fs::create_dir(&origin).unwrap();
            git(&origin, &["init", "-q", "-b", "main"]);
            git(&origin, &["commit", "-q", "--allow-empty", "-m", "one"]);
            git(&base, &["clone", "-q", "origin", "root"]);
            fs::write(origin.join("new.txt"), "new").unwrap();
            git(&origin, &["add", "new.txt"]);
            git(&origin, &["commit", "-q", "-m", "two"]);
            let next = git(&origin, &["rev-parse", "HEAD"]);
            let paths = Paths::new(base.join("config"), base.join("data"));
            let files = RootPullFiles::new(&paths, &root.join(".beads"), &root);
            Self {
                _dir: dir,
                root,
                next,
                files,
            }
        }

        fn ask(&self, limit: Duration) -> tokio::task::JoinHandle<Result<RootPullOutcome>> {
            let files = self.files.clone();
            tokio::spawn(async move { files.ask(Some("bdm-root-x".into()), limit).await })
        }

        async fn offer(&self) -> RootPullOffer {
            for _ in 0..200 {
                if let Some(offer) = self.files.offer().await.unwrap() {
                    return offer;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            panic!("no offer");
        }

        fn head(&self) -> String {
            git(&self.root, &["rev-parse", "HEAD"])
        }
    }

    const LONG: Duration = Duration::from_secs(60);

    #[tokio::test]
    async fn an_approval_runs_the_pull_one_time() {
        let fx = Fixture::new();
        let _tui = fx.files.announce_tui().unwrap().unwrap();
        let ask = fx.ask(LONG);
        let offer = fx.offer().await;
        assert_eq!(offer.request.session.as_deref(), Some("bdm-root-x"));
        let state = offer.state.clone().unwrap();
        assert_eq!(
            (state.branch.as_str(), state.upstream.as_str()),
            ("main", "origin/main")
        );
        assert_ne!(fx.head(), fx.next);
        fx.files.approve(&offer, None).await.unwrap();
        assert_eq!(fx.head(), fx.next);
        assert!(matches!(
            ask.await.unwrap().unwrap(),
            RootPullOutcome::Answer(RootPullAnswer::Done(_))
        ));
        // The approval does not apply again.
        let err = fx.files.approve(&offer, None).await.unwrap_err();
        assert!(err.to_string().contains("does not wait any more"), "{err}");
        assert_eq!(fx.files.offer().await.unwrap(), None);
    }

    #[tokio::test]
    async fn a_refusal_and_the_time_limit_run_nothing() {
        let fx = Fixture::new();
        let _tui = fx.files.announce_tui().unwrap().unwrap();
        let head = fx.head();
        let ask = fx.ask(LONG);
        let offer = fx.offer().await;
        // Only one request can wait.
        let err = fx.files.ask(None, LONG).await.unwrap_err();
        assert!(err.to_string().contains("another request"), "{err}");
        fx.files.refuse(offer.request.id).await.unwrap();
        assert_eq!(
            ask.await.unwrap().unwrap(),
            RootPullOutcome::Answer(RootPullAnswer::Refused)
        );

        // The first request released its lock.
        let outcome =
            until_free_async(
                async || match fx.ask(Duration::from_millis(50)).await.unwrap() {
                    Err(err) if err.to_string().contains("another request") => None,
                    result => Some(result.unwrap()),
                },
            );
        assert_eq!(outcome.await, RootPullOutcome::TimedOut);
        assert_eq!(fx.files.offer().await.unwrap(), None);
        assert_eq!(fx.head(), head);
    }

    #[tokio::test]
    async fn a_request_fails_at_once_without_a_tui_or_an_upstream() {
        let fx = Fixture::new();
        let err = fx.files.ask(None, LONG).await.unwrap_err();
        assert!(err.to_string().contains("no TUI of bdm runs"), "{err}");
        // The request locked the file of the TUI for a moment.
        let _tui = until_free(|| fx.files.announce_tui().unwrap());
        git(&fx.root, &["checkout", "-q", "-b", "alone"]);
        let err = fx.files.ask(None, LONG).await.unwrap_err();
        assert!(err.to_string().contains("no upstream"), "{err}");
        git(&fx.root, &["checkout", "-q", "--detach"]);
        let err = fx.files.ask(None, LONG).await.unwrap_err();
        assert!(err.to_string().contains("no branch"), "{err}");
    }

    #[tokio::test]
    async fn a_changed_root_and_an_agent_cannot_pull() {
        let fx = Fixture::new();
        let _tui = fx.files.announce_tui().unwrap().unwrap();
        let ask = fx.ask(LONG);
        let offer = fx.offer().await;
        // An agent does not use up the request.
        let err = fx
            .files
            .approve(&offer, Some("bdm-root-x"))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("only the operator can"), "{err}");
        git(&fx.root, &["commit", "-q", "--allow-empty", "-m", "local"]);
        let head = fx.head();
        let err = fx.files.approve(&offer, None).await.unwrap_err();
        assert!(err.to_string().contains("changed after"), "{err}");
        assert_eq!(fx.head(), head);
        assert!(matches!(
            ask.await.unwrap().unwrap(),
            RootPullOutcome::Answer(RootPullAnswer::Failed(_))
        ));
    }

    #[tokio::test]
    async fn a_request_without_its_command_is_stale() {
        let fx = Fixture::new();
        let request = RootPullRequest {
            id: Uuid::new_v4(),
            session: None,
            until: Utc::now() + TimeDelta::hours(1),
        };
        write_json(&fx.files.request_file(), &request).unwrap();
        assert_eq!(fx.files.offer().await.unwrap(), None);
        fs::write(fx.files.request_file(), "no json").unwrap();
        assert_eq!(fx.files.offer().await.unwrap(), None);
    }
}

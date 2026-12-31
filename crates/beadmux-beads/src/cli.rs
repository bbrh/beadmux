//! [`BdCli`]: the [`BeadsClient`] that runs the `bd` CLI.

use std::io::ErrorKind;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde::de::DeserializeOwned;
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot};

use crate::client::{BeadsClient, Done, check_write, checked_assignee};
use crate::error::BeadsError;
use crate::journal::{Journal, JournalRecord};
use crate::model::{
    Bead, BeadDetail, BeadEdit, BeadId, BeadStatus, Comment, CreatedBead, NewBead, VersionInfo,
    WhereInfo,
};

mod linear;
mod record;

pub use linear::{ExternalBead, LinearPull};
pub use record::{Guard, Guarded, MetaBead, NewRecord, RecordUpdate};

const LIST_ARGS: [&str; 5] = ["list", "--all", "--limit", "0", "--json"];
const EXCERPT_CHARS: usize = 200;
const MESSAGE_CHARS: usize = 500;
/// The exit code of `bd update` when an `--if-assignee` or `--if-status`
/// condition is false. `bd` then wrote nothing.
const CONDITION_FAILED_CODE: i32 = 13;

/// The settings of a [`BdCli`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BdCliConfig {
    /// The `bd` program: a name on the `PATH` or a path.
    pub program: PathBuf,
    /// The workspace path. `BdCli` puts it in `BEADS_DIR` for each `bd` process.
    pub beads_dir: Option<PathBuf>,
    /// The current directory of each `bd` process.
    pub working_dir: Option<PathBuf>,
    /// The time limit of one `bd` process.
    pub timeout: Duration,
    /// The waits before each retry after a lock error.
    pub lock_retry_delays: Vec<Duration>,
}

impl Default for BdCliConfig {
    fn default() -> Self {
        Self {
            program: PathBuf::from("bd"),
            beads_dir: None,
            working_dir: None,
            timeout: Duration::from_secs(15),
            lock_retry_delays: [200, 400, 800]
                .into_iter()
                .map(Duration::from_millis)
                .collect(),
        }
    }
}

type Output = Result<Arc<Vec<u8>>, BeadsError>;
type Waiter = oneshot::Sender<Output>;
type PendingList = Arc<Mutex<Option<Vec<Waiter>>>>;

enum Job {
    Run { args: Vec<String>, reply: Waiter },
    ListAll,
}

/// Runs `bd` commands, one process at a time.
///
/// A background task owns a queue of commands. A `list_all` call joins a
/// `list_all` that waits in the queue, so a burst of reloads runs `bd list`
/// once. A lock error causes a retry after each delay of
/// [`BdCliConfig::lock_retry_delays`]. Clones share the same queue.
///
/// When a write times out, the client reads the bead to find out if the
/// change is in place. The methods of [`BeadsClient`] tell the check.
///
/// A write of more than one bead is one `bd` process with all ids, so the
/// beads of one action do not compete for the database.
///
/// The background task starts at the first call, so the first call must run
/// inside a tokio runtime. The task stops when all clones are dropped.
#[derive(Debug, Clone)]
pub struct BdCli {
    inner: Arc<Inner>,
}

#[derive(Debug)]
struct Inner {
    config: Arc<BdCliConfig>,
    jobs: OnceLock<mpsc::UnboundedSender<Job>>,
    pending_list: PendingList,
}

impl BdCli {
    /// Makes a client. No process starts here.
    pub fn new(config: BdCliConfig) -> Self {
        Self {
            inner: Arc::new(Inner {
                config: Arc::new(config),
                jobs: OnceLock::new(),
                pending_list: Arc::new(Mutex::new(None)),
            }),
        }
    }

    /// Runs `bd where --json` with `config`, then makes a client with
    /// `beads_dir` set to the workspace path.
    pub async fn discover(config: BdCliConfig) -> Result<(Self, WhereInfo), BeadsError> {
        let info = Self::new(config.clone()).where_info().await?;
        let client = Self::new(BdCliConfig {
            beads_dir: Some(info.path.clone()),
            ..config
        });
        Ok((client, info))
    }

    /// Returns the settings.
    pub fn config(&self) -> &BdCliConfig {
        &self.inner.config
    }

    /// Runs `bd comments add -- <id> <text>`. `bdm` adds the comment with
    /// the CLI also when the TUI uses `bd serve`. No write check: after a
    /// [`BeadsError::Timeout`], the comment can exist.
    pub async fn add_comment(&self, id: &BeadId, text: &str) -> Result<(), BeadsError> {
        // After `--`, a text that starts with `-` stays a value.
        let args = argv(&["comments", "add", "--", id.as_str(), text]);
        self.run(args)
            .await
            .map(|_| ())
            .map_err(|e| not_found(e, id))
    }

    fn jobs(&self) -> &mpsc::UnboundedSender<Job> {
        self.inner.jobs.get_or_init(|| {
            let (tx, rx) = mpsc::unbounded_channel();
            tokio::spawn(run_queue(
                Arc::clone(&self.inner.config),
                Arc::clone(&self.inner.pending_list),
                rx,
            ));
            tx
        })
    }

    async fn run(&self, args: Vec<String>) -> Output {
        let (reply, rx) = oneshot::channel();
        self.jobs()
            .send(Job::Run { args, reply })
            .map_err(|_| BeadsError::Closed)?;
        rx.await.map_err(|_| BeadsError::Closed)?
    }

    /// Runs one `bd` write on the beads of `ids`: `args`, then `--` and the
    /// ids, so an id that starts with `-` stays a value. After a timeout, it
    /// reads the beads and returns `Ok(())` when `done` is true for all of
    /// them. Without ids, no `bd` process runs.
    async fn write(
        &self,
        ids: &[BeadId],
        mut args: Vec<String>,
        done: Done,
    ) -> Result<(), BeadsError> {
        if ids.is_empty() {
            return Ok(());
        }
        args.push("--".to_owned());
        args.extend(ids.iter().map(|id| id.as_str().to_owned()));
        let result = self.run(args).await.map(|_| ());
        let result = match ids {
            [id] => result.map_err(|e| not_found(e, id)),
            // The message of `bd` names each failed id.
            _ => result,
        };
        check_write(self, ids, result, &done).await
    }

    async fn run_list(&self) -> Output {
        let (reply, rx) = oneshot::channel();
        let first = {
            let mut pending = lock(&self.inner.pending_list);
            match pending.as_mut() {
                Some(waiters) => {
                    waiters.push(reply);
                    false
                }
                None => {
                    *pending = Some(vec![reply]);
                    true
                }
            }
        };
        if first && self.jobs().send(Job::ListAll).is_err() {
            for waiter in lock(&self.inner.pending_list).take().unwrap_or_default() {
                let _ = waiter.send(Err(BeadsError::Closed));
            }
        }
        rx.await.map_err(|_| BeadsError::Closed)?
    }
}

#[async_trait]
impl BeadsClient for BdCli {
    async fn where_info(&self) -> Result<WhereInfo, BeadsError> {
        let args = argv(&["where", "--json"]);
        let command = args.join(" ");
        parse(&command, &self.run(args).await?)
    }

    async fn version(&self) -> Result<VersionInfo, BeadsError> {
        let args = argv(&["version", "--json"]);
        let command = args.join(" ");
        parse(&command, &self.run(args).await?)
    }

    async fn list_all(&self) -> Result<Vec<Bead>, BeadsError> {
        let out = self.run_list().await?;
        parse(&LIST_ARGS.join(" "), &out)
    }

    async fn list_some(&self, ids: &[BeadId]) -> Result<Vec<Bead>, BeadsError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let ids: Vec<&str> = ids.iter().map(BeadId::as_str).collect();
        let mut args = argv(&LIST_ARGS[..4]);
        // One element, so an id that starts with `-` stays a value.
        args.push(format!("--id={}", ids.join(",")));
        args.push("--json".to_owned());
        let command = args.join(" ");
        parse(&command, &self.run(args).await?)
    }

    fn follow_journal(&self, after: Option<JournalRecord>) -> Journal {
        crate::journal::follow_bd(Arc::clone(&self.inner.config), after)
    }

    async fn show(&self, id: &BeadId) -> Result<BeadDetail, BeadsError> {
        let args = argv(&["show", "--json", "--", id.as_str()]);
        let command = args.join(" ");
        let out = self.run(args).await.map_err(|e| not_found(e, id))?;
        let details: Vec<BeadDetail> = parse(&command, &out)?;
        details
            .into_iter()
            .find(|d| &d.id == id)
            .ok_or_else(|| BeadsError::NotFound(id.clone()))
    }

    async fn comments(&self, id: &BeadId) -> Result<Vec<Comment>, BeadsError> {
        let args = argv(&["comments", "--json", "--", id.as_str()]);
        let command = args.join(" ");
        let out = self.run(args).await.map_err(|e| not_found(e, id))?;
        parse(&command, &out)
    }

    async fn ready(&self) -> Result<Vec<Bead>, BeadsError> {
        let args = argv(&["ready", "--limit", "0", "--json"]);
        let command = args.join(" ");
        parse(&command, &self.run(args).await?)
    }

    async fn claim_all(&self, ids: &[BeadId]) -> Result<(), BeadsError> {
        let args = argv(&["update", "--claim"]);
        self.write(ids, args, Done::Claimed).await
    }

    async fn set_status_all(&self, ids: &[BeadId], status: BeadStatus) -> Result<(), BeadsError> {
        if !status.is_settable() {
            return Err(BeadsError::StatusNotAllowed(status));
        }
        let args = argv(&["update", "--status", status.as_str()]);
        self.write(ids, args, Done::Status(status)).await
    }

    async fn close_all(&self, ids: &[BeadId], reason: &str) -> Result<(), BeadsError> {
        let reason = reason.trim();
        let mut args = argv(&["close"]);
        if !reason.is_empty() {
            // One element, so a reason that starts with `-` stays a value.
            args.push(format!("--reason={reason}"));
        }
        self.write(ids, args, Done::Closed).await
    }

    async fn reopen_all(&self, ids: &[BeadId]) -> Result<(), BeadsError> {
        self.write(ids, argv(&["reopen"]), Done::Reopened).await
    }

    async fn create(&self, bead: &NewBead) -> Result<BeadId, BeadsError> {
        let bead = bead.checked()?;
        // One element for each flag and its value, so a value that starts
        // with `-` stays a value.
        let mut args = vec![
            "create".to_owned(),
            format!("--title={}", bead.title),
            format!("--type={}", bead.issue_type),
            format!("--priority={}", bead.priority),
        ];
        if let Some(parent) = &bead.parent {
            args.push(format!("--parent={parent}"));
        }
        let texts = [
            ("description", &bead.description),
            ("design", &bead.design),
            ("acceptance", &bead.acceptance_criteria),
            ("notes", &bead.notes),
            ("assignee", &bead.assignee),
        ];
        for (flag, text) in texts {
            if !text.is_empty() {
                args.push(format!("--{flag}={text}"));
            }
        }
        args.extend(bead.labels.iter().map(|l| label_flag("labels", l)));
        if !bead.metadata.is_empty() {
            args.push(format!("--metadata={}", serde_json::json!(bead.metadata)));
        }
        args.push("--json".to_owned());
        let command = args.join(" ");
        let out = self.run(args).await.map_err(|e| match &bead.parent {
            Some(parent) => not_found(e, parent),
            None => e,
        })?;
        let created: CreatedBead = parse(&command, &out)?;
        Ok(created.id)
    }

    async fn edit(&self, id: &BeadId, edit: &BeadEdit) -> Result<(), BeadsError> {
        let edit = edit.checked()?;
        // One element for each flag and its value, as for `bd create`.
        let mut args = vec!["update".to_owned()];
        if let Some(title) = &edit.title {
            args.push(format!("--title={title}"));
        }
        if let Some(issue_type) = &edit.issue_type {
            args.push(format!("--type={issue_type}"));
        }
        if let Some(status) = edit.status {
            args.push(format!("--status={}", status.as_str()));
        }
        if let Some(priority) = edit.priority {
            args.push(format!("--priority={priority}"));
        }
        if let Some(parent) = &edit.parent {
            let parent = parent.as_ref().map_or("", BeadId::as_str);
            args.push(format!("--parent={parent}"));
        }
        let texts = [
            ("description", &edit.description),
            ("design", &edit.design),
            ("acceptance", &edit.acceptance_criteria),
            ("notes", &edit.notes),
            ("assignee", &edit.assignee),
        ];
        for (flag, text) in texts {
            if let Some(text) = text {
                args.push(format!("--{flag}={text}"));
            }
        }
        match edit.labels.as_deref() {
            Some([]) => args.push("--set-labels=".to_owned()),
            Some(labels) => args.extend(labels.iter().map(|l| label_flag("set-labels", l))),
            None => {}
        }
        args.extend(edit.metadata.iter().map(|(key, value)| match value {
            Some(value) => format!("--set-metadata={key}={value}"),
            None => format!("--unset-metadata={key}"),
        }));
        let parent = edit.parent.clone().flatten();
        let ids = std::slice::from_ref(id);
        self.write(ids, args, Done::Edited(Box::new(edit)))
            .await
            .map_err(|e| match &parent {
                Some(parent) => not_found(e, parent),
                None => e,
            })
    }

    async fn claim_unassigned(&self, id: &BeadId, assignee: &str) -> Result<bool, BeadsError> {
        let assignee = checked_assignee(assignee)?;
        // The empty string is the value of `--if-assignee`: no assignee.
        let args = argv(&[
            "update",
            "--if-assignee",
            "",
            "--if-status",
            "open",
            "--assignee",
            assignee,
            "--status",
            "in_progress",
        ]);
        let done = Done::ClaimedBy(assignee.to_owned());
        condition_result(self.write(std::slice::from_ref(id), args, done).await)
    }

    async fn release_claim(&self, id: &BeadId, assignee: &str) -> Result<bool, BeadsError> {
        let assignee = checked_assignee(assignee)?;
        let args = vec![
            "update".to_owned(),
            format!("--if-assignee={assignee}"),
            "--if-status=in_progress".to_owned(),
            "--assignee=".to_owned(),
            "--status=open".to_owned(),
        ];
        condition_result(
            self.write(std::slice::from_ref(id), args, Done::Released)
                .await,
        )
    }

    async fn set_in_progress(
        &self,
        id: &BeadId,
        from: BeadStatus,
        assignee: Option<&str>,
    ) -> Result<bool, BeadsError> {
        let assignee = assignee.unwrap_or_default();
        let args = vec![
            "update".to_owned(),
            format!("--if-assignee={assignee}"),
            format!("--if-status={}", from.as_str()),
            "--status=in_progress".to_owned(),
        ];
        let done = Done::InProgressFor(assignee.to_owned());
        condition_result(self.write(std::slice::from_ref(id), args, done).await)
    }

    async fn add_dependency(&self, bead: &BeadId, blocker: &BeadId) -> Result<(), BeadsError> {
        // `bd dep add` 1.3.4 stores a dependency on an id that it does not know.
        self.show(blocker).await?;
        // After `--`, an id that starts with `-` stays a value.
        let args = argv(&["dep", "add", "--", bead.as_str(), blocker.as_str()]);
        let result = self
            .run(args)
            .await
            .map(|_| ())
            .map_err(|e| not_found(e, bead));
        let done = Done::DependsOn(blocker.clone());
        check_write(self, std::slice::from_ref(bead), result, &done).await
    }
}

/// The result of a write with conditions: `false` when a condition did not
/// hold, and `bd` wrote nothing.
fn condition_result(result: Result<(), BeadsError>) -> Result<bool, BeadsError> {
    match result {
        Ok(()) => Ok(true),
        Err(BeadsError::Failed {
            code: Some(CONDITION_FAILED_CODE),
            ..
        }) => Ok(false),
        Err(error) => Err(error),
    }
}

/// One label flag. `bd` reads the value of a label flag as CSV, so the
/// value is a quoted CSV field: a comma or a quote stays part of the label.
fn label_flag(flag: &str, label: &str) -> String {
    format!("--{flag}=\"{}\"", label.replace('"', "\"\""))
}

fn argv(args: &[&str]) -> Vec<String> {
    args.iter().map(|s| (*s).to_owned()).collect()
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

async fn run_queue(
    config: Arc<BdCliConfig>,
    pending_list: PendingList,
    mut jobs: mpsc::UnboundedReceiver<Job>,
) {
    while let Some(job) = jobs.recv().await {
        match job {
            Job::Run { args, reply } => {
                if reply.is_closed() {
                    continue;
                }
                let _ = reply.send(run_with_retry(&config, &args).await);
            }
            Job::ListAll => {
                // Requests that come after this point join the next run, because
                // this run can miss their change.
                let waiters: Vec<Waiter> = lock(&pending_list)
                    .take()
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|w| !w.is_closed())
                    .collect();
                if waiters.is_empty() {
                    continue;
                }
                let result = run_with_retry(&config, &argv(&LIST_ARGS)).await;
                for waiter in waiters {
                    let _ = waiter.send(result.clone());
                }
            }
        }
    }
}

/// Runs `bd` once, and again after each lock error, as
/// [`BdCliConfig::lock_retry_delays`] tells. The run does not use the queue.
pub(crate) async fn run_with_retry(config: &BdCliConfig, args: &[String]) -> Output {
    let mut delays = config.lock_retry_delays.iter();
    loop {
        let result = run_once(config, args).await;
        match (&result, delays.next()) {
            (Err(BeadsError::Locked { message, .. }), Some(delay)) => {
                tracing::debug!(?args, %message, ?delay, "bd lock error, retry");
                tokio::time::sleep(*delay).await;
            }
            _ => return result,
        }
    }
}

/// Makes a `bd` process with `args`, `BEADS_DIR` and the working directory
/// of `config`. Its stdout and stderr are pipes, and a drop kills it.
pub(crate) fn bd_command(config: &BdCliConfig, args: &[String]) -> Command {
    let mut cmd = Command::new(&config.program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(dir) = &config.beads_dir {
        cmd.env("BEADS_DIR", dir);
    }
    if let Some(dir) = &config.working_dir {
        cmd.current_dir(dir);
    }
    cmd
}

/// The error of a `bd` process that cannot start.
pub(crate) fn spawn_error(config: &BdCliConfig, command: &str, e: &std::io::Error) -> BeadsError {
    let cwd_ok = config.working_dir.as_ref().is_none_or(|d| d.is_dir());
    if e.kind() == ErrorKind::NotFound && cwd_ok {
        BeadsError::NotInstalled {
            program: config.program.display().to_string(),
        }
    } else {
        BeadsError::Io {
            command: command.to_owned(),
            message: e.to_string(),
        }
    }
}

async fn run_once(config: &BdCliConfig, args: &[String]) -> Output {
    let command = args.join(" ");
    let started = Instant::now();
    let child = bd_command(config, args)
        .spawn()
        .map_err(|e| spawn_error(config, &command, &e))?;
    // On timeout the child is dropped, and `kill_on_drop` stops it.
    let output = match tokio::time::timeout(config.timeout, child.wait_with_output()).await {
        Err(_) => {
            tracing::warn!(?args, timeout = ?config.timeout, "bd timed out");
            return Err(BeadsError::Timeout {
                command,
                timeout: config.timeout,
            });
        }
        Ok(Err(e)) => {
            return Err(BeadsError::Io {
                command,
                message: e.to_string(),
            });
        }
        Ok(Ok(output)) => output,
    };
    tracing::debug!(
        program = %config.program.display(),
        ?args,
        elapsed_ms = started.elapsed().as_millis() as u64,
        code = ?output.status.code(),
        "bd finished"
    );
    if output.status.success() {
        Ok(Arc::new(output.stdout))
    } else {
        Err(classify_failure(
            command,
            output.status.code(),
            &output.stdout,
            &output.stderr,
        ))
    }
}

/// Makes an error from a failed `bd` process.
fn classify_failure(
    command: String,
    code: Option<i32>,
    stdout: &[u8],
    stderr: &[u8],
) -> BeadsError {
    let stderr = String::from_utf8_lossy(stderr).into_owned();
    let json: Option<serde_json::Value> = serde_json::from_slice(stdout).ok();
    let field = |name: &str| {
        json.as_ref()
            .and_then(|v| v.get(name))
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
    };
    let error_code = field("error");
    let message = field("message")
        .or_else(|| summarize_stderr(&stderr))
        .or_else(|| error_code.clone())
        .unwrap_or_else(|| "no error message".to_owned());
    let message = truncate(&message, MESSAGE_CHARS);

    let stderr_lower = stderr.to_lowercase();
    if error_code.as_deref() == Some("no_beads_directory")
        || stderr_lower.contains("no beads database found")
        || stderr_lower.contains("no active beads workspace")
    {
        return BeadsError::NoWorkspace { message };
    }
    if is_lock_error(&stderr_lower) || is_lock_error(&message.to_lowercase()) {
        return BeadsError::Locked { command, message };
    }
    BeadsError::Failed {
        command,
        code,
        message,
        stderr,
    }
}

/// Returns true for a database lock error. `text` must be lowercase.
///
/// `bd` 1.0.5 and `bd` 1.3.4 in embedded mode print no lock error: a second
/// process waits for the lock. These messages come from the server mode
/// (MySQL errors) and from other `bd` versions.
fn is_lock_error(text: &str) -> bool {
    const PATTERNS: [&str; 6] = [
        "database is locked",
        "locked by another dolt process",
        "holds the exclusive lock",
        "noms lock",
        "lock wait timeout exceeded",
        "deadlock found",
    ];
    PATTERNS.iter().any(|p| text.contains(p))
}

/// Removes the warning blocks of `bd` from stderr and joins the other lines.
/// The text from the first `Error:` line comes first, so that [`truncate`]
/// cuts the other text before the error.
fn summarize_stderr(stderr: &str) -> Option<String> {
    let mut lines = Vec::new();
    let mut in_warning = false;
    for line in stderr.lines() {
        if line.trim().is_empty() {
            continue;
        }
        if is_warning(line) {
            in_warning = true;
            continue;
        }
        if in_warning && line.starts_with(char::is_whitespace) {
            continue;
        }
        in_warning = false;
        lines.push(line.trim());
    }
    if let Some(error) = lines.iter().position(|line| line.starts_with("Error:")) {
        lines.rotate_left(error);
    }
    (!lines.is_empty()).then(|| lines.join(" "))
}

/// Returns true for the first line of a warning block. `bd` 1.3.4 writes
/// `warning:` and `Warning:`.
fn is_warning(line: &str) -> bool {
    const PREFIX: &str = "warning:";
    line.get(..PREFIX.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(PREFIX))
}

/// Maps the error of `bd` for an id that `bd` does not know to
/// [`BeadsError::NotFound`]. `bd` 1.0.5, and the writes and `bd comments` of
/// `bd` 1.3.4, print `no issue found matching "<id>"`. `bd show` of `bd` 1.3.4
/// prints `Issue <id> not found`, `bd create` prints
/// `parent issue <id> not found`, and `bd update --parent=<id>` prints
/// `issue <id> not found`.
fn not_found(error: BeadsError, id: &BeadId) -> BeadsError {
    match &error {
        BeadsError::Failed { message, .. } => {
            let lower = message.to_lowercase();
            let issue_not_found = format!("issue {} not found", id.as_str().to_lowercase());
            if lower.contains("no issue found")
                || lower.contains("no issues found")
                || lower.contains(&issue_not_found)
            {
                BeadsError::NotFound(id.clone())
            } else {
                error
            }
        }
        _ => error,
    }
}

fn parse<T: DeserializeOwned>(command: &str, stdout: &[u8]) -> Result<T, BeadsError> {
    serde_json::from_slice(stdout).map_err(|e| BeadsError::Parse {
        command: command.to_owned(),
        error: e.to_string(),
        excerpt: truncate(String::from_utf8_lossy(stdout).trim(), EXCERPT_CHARS),
    })
}

fn truncate(text: &str, max_chars: usize) -> String {
    match text.char_indices().nth(max_chars) {
        Some((end, _)) => format!("{}...", &text[..end]),
        None => text.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WARNING: &str = "warning: beads.role not configured (GH#2950).\n  Fix: git config beads.role maintainer\n  Or:  git config beads.role contributor\n";

    #[test]
    fn missing_bead_error_uses_stderr_message() {
        let stdout = include_bytes!("../tests/fixtures/show_missing.json");
        let stderr = include_bytes!("../tests/fixtures/show_missing.stderr");
        let err = classify_failure("show".into(), Some(1), stdout, stderr);
        let BeadsError::Failed { message, code, .. } = &err else {
            panic!("unexpected {err:?}");
        };
        assert_eq!(*code, Some(1));
        assert_eq!(
            message,
            "Error fetching ws1-nope: no issue found matching \"ws1-nope\""
        );
        assert_eq!(
            not_found(err, &BeadId::from("ws1-nope")),
            BeadsError::NotFound(BeadId::from("ws1-nope"))
        );
    }

    #[test]
    fn missing_bead_error_of_bd_1_3_is_not_found() {
        let stdout = include_bytes!("../tests/fixtures/show_missing_v1_3.json");
        let stderr = include_bytes!("../tests/fixtures/show_missing_v1_3.stderr");
        let err = classify_failure("show".into(), Some(1), stdout, stderr);
        let BeadsError::Failed { message, .. } = &err else {
            panic!("unexpected {err:?}");
        };
        assert!(
            message.starts_with("Issue ws1-nope not found Hint:"),
            "{message}"
        );
        let id = BeadId::from("ws1-nope");
        assert_eq!(
            not_found(err.clone(), &id),
            BeadsError::NotFound(id.clone())
        );
        assert_eq!(
            not_found(err.clone(), &BeadId::from("nope")),
            err,
            "the text names a different id"
        );
        let parent = classify_failure(
            "create".into(),
            Some(1),
            b"",
            b"Error: parent issue WS1-NOPE not found\n",
        );
        assert_eq!(not_found(parent, &id), BeadsError::NotFound(id));
    }

    #[test]
    fn no_workspace_is_detected() {
        let stdout = include_bytes!("../tests/fixtures/where_no_workspace.json");
        let err = classify_failure("where --json".into(), Some(1), stdout, b"");
        assert_eq!(
            err,
            BeadsError::NoWorkspace {
                message: "No active beads workspace found.".into()
            }
        );
        let err = classify_failure(
            "list".into(),
            Some(1),
            b"",
            b"Error: no beads database found\nHint: run 'bd where'\n",
        );
        assert!(matches!(err, BeadsError::NoWorkspace { .. }));
    }

    #[test]
    fn lock_errors_are_detected() {
        let stderr = format!("{WARNING}Error: database is locked\n");
        let err = classify_failure("list".into(), Some(1), b"", stderr.as_bytes());
        assert_eq!(
            err,
            BeadsError::Locked {
                command: "list".into(),
                message: "Error: database is locked".into()
            }
        );
        let json =
            br#"{"error": "Error 1205: Lock wait timeout exceeded; try restarting transaction"}"#;
        let err = classify_failure("list".into(), Some(1), json, WARNING.as_bytes());
        assert!(matches!(err, BeadsError::Locked { .. }));
        let err = classify_failure("list".into(), Some(2), b"", b"boom\n");
        assert!(matches!(err, BeadsError::Failed { code: Some(2), .. }));
    }

    #[test]
    fn stderr_summary_drops_warnings() {
        let upper = "Warning: refusing to auto-apply 2 pending schema migrations\n  detail\n";
        for warning in [WARNING, upper] {
            assert_eq!(summarize_stderr(warning), None);
            assert_eq!(
                summarize_stderr(&format!("{warning}Error: x\n  detail\n")),
                Some("Error: x detail".into())
            );
            assert_eq!(
                summarize_stderr(&format!("{warning}Issue x not found\nHint: y\n")),
                Some("Issue x not found Hint: y".into()),
                "no Error: line"
            );
        }
        assert_eq!(
            summarize_stderr("note\nError: x\n  detail\n"),
            Some("Error: x detail note".into()),
            "the Error: line comes first"
        );
    }

    #[test]
    fn error_line_comes_before_a_long_warning() {
        let stderr = include_bytes!("../tests/fixtures/list_pending_migrations_v1_3.stderr");
        let err = classify_failure("list".into(), Some(1), b"", stderr);
        let BeadsError::Failed { message, .. } = &err else {
            panic!("unexpected {err:?}");
        };
        assert!(
            message.starts_with("Error: search count issues: Error 1146: table not found: leases"),
            "{message}"
        );
    }

    #[test]
    fn parse_error_has_an_excerpt() {
        let long = "x".repeat(500);
        let err = parse::<Vec<Bead>>("list", long.as_bytes()).unwrap_err();
        let BeadsError::Parse { excerpt, .. } = err else {
            panic!("unexpected {err:?}");
        };
        assert_eq!(excerpt.chars().count(), EXCERPT_CHARS + 3);
    }
}

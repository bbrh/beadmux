//! The Vercel source of the deployments ([`crate::deployments`]).
//!
//! [`detect`] reads the link file `.vercel/project.json` of the project
//! root. It uses no network. [`list`] runs `vercel list --json`, and
//! [`custom_environments`] runs `vercel environments list --json`, with
//! the Vercel login of the user. The Vercel CLI gives only the data of the
//! linked project. `bdm` does not read the token of the Vercel CLI and
//! does not call the Vercel API.
//!
//! A repository controls the files of the project root, and the Vercel CLI
//! reads files of its working directory, for example `vercel.json`. So
//! `bdm` does not run the Vercel CLI in the project root. Each call gets
//! a new private directory below `<data>/vercel`
//! ([`crate::Paths::vercel_dir`]). The private directory has only a new
//! link file with the checked values of the link. Only the user can read
//! and write the private directory, and `bdm` removes it after the
//! call. Thus no state stays between two calls.
//!
//! The private directory is not in the temporary directory of the system:
//! the sandbox of an agent session can write `$TMPDIR` and `/tmp`
//! (ARCHITECTURE 8.13). An agent that can write the working directory of
//! the Vercel CLI controls what the Vercel CLI reads outside the sandbox.
//! With the default settings, no write path of the sandbox contains
//! `<data>/vercel`.
//!
//! A [`Runner`] runs the Vercel CLI, as it runs `gh` for
//! [`crate::pr_list`]: with argv elements, with stdin from `/dev/null` and
//! with a time limit of 60 seconds. So tests can replace the Vercel CLI.
//!
//! The link file is in the project root only: a git worktree of the project
//! has no `.vercel/project.json`. The text of a deployment comes from
//! Vercel, so it is untrusted text: [`list`] removes the control characters.
//! The name of a custom environment becomes an argument of the Vercel CLI,
//! so `bdm` uses only a name that agrees with a strict rule.

use std::fs::{DirBuilder, OpenOptions, Permissions};
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::serde::{ts_milliseconds, ts_milliseconds_option};
use chrono::{DateTime, Utc};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tempfile::TempDir;

use crate::deployments::{Deployment, DeploymentState, Environment};
use crate::pull_request::{Call, Finished, Program, PullRequestError, Runner};

/// The most deployments in the list of all environments.
pub const LIST_LIMIT: u32 = 50;

/// The most deployments in the list of one environment.
pub const ENVIRONMENT_LIST_LIMIT: u32 = 10;

/// The name of the production environment.
const PRODUCTION: &str = "production";

/// The ids of the standard environments. Each other environment is a
/// custom environment.
const STANDARD_ENVIRONMENTS: [&str; 3] = [PRODUCTION, "preview", "development"];

/// The most characters of the name of a custom environment.
const ENVIRONMENT_NAME_LIMIT: usize = 64;

/// The directory of the link file, from the project root.
const LINK_DIR: &str = ".vercel";

/// The link file, from the project root.
const LINK_FILE: &str = ".vercel/project.json";

/// The most bytes that [`detect`] reads from the link file.
const LINK_FILE_LIMIT: u64 = 64 * 1024;

/// The most characters of `projectId` and of `orgId`.
const ID_LIMIT: usize = 128;

/// The most characters of `projectName`.
const NAME_LIMIT: usize = 100;

/// The start of the name of a private directory.
const PRIVATE_DIR_PREFIX: &str = "call-";

/// A private directory with this age is old: its call did not end,
/// because `bdm` stopped during the call. A call has a time limit of 60
/// seconds, so the directory of a call that runs is much newer.
const OLD_DIR_AGE: Duration = Duration::from_secs(60 * 60);

/// The text of a Vercel CLI that has no `vercel list --json`, for example
/// version 48.12.1.
const NO_JSON: &str = "unknown or unexpected option: --json";

/// The reason of [`VercelError::PrivateDir`] for a data directory of `bdm`
/// that is in the project root.
const IN_PROJECT_ROOT: &str = "the directory is in the project root. Set BDM_DATA_DIR to a \
                               directory outside the project";

/// The link of a project root to a Vercel project: the checked values of
/// the link file. Its JSON form is the link file of a private directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VercelLink {
    /// ASCII letters, ASCII digits, `_` and `-`.
    pub project_id: String,
    /// The id of the team or of the user that owns the project. It has the
    /// characters of `project_id`.
    pub org_id: String,
    /// ASCII letters, ASCII digits, `.`, `_` and `-`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_name: Option<String>,
}

/// The environment of a [`list`] call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListEnvironment<'a> {
    Production,
    /// A custom environment, with its name.
    Custom(&'a str),
}

/// An error of [`list`] and of [`custom_environments`].
#[derive(Debug, thiserror::Error)]
pub enum VercelError {
    /// The Vercel CLI is not on the `PATH`.
    #[error("the Vercel CLI (`vercel`) is not installed")]
    NotInstalled,
    /// The Vercel CLI is too old.
    #[error("the Vercel CLI is too old: it has no `vercel list --json`. Update the Vercel CLI")]
    NoJson,
    /// The name of a custom environment is not valid.
    #[error("the name of the Vercel environment is not valid: {0:?}")]
    EnvironmentName(String),
    /// The project root has no valid link file at the time of the call.
    #[error("the project root has no valid link file `.vercel/project.json`")]
    NoLink,
    /// `bdm` cannot make the private directory of the call, or cannot write
    /// the link file into it. The text has no random name, so the text of
    /// two equal failures is equal.
    #[error("cannot make a private directory for the Vercel CLI in {}: {reason}", dir.display())]
    PrivateDir {
        /// The directory of `bdm` for the private directories.
        dir: PathBuf,
        /// What is wrong.
        reason: String,
    },
    /// The Vercel CLI failed. The message is the key `message` of its JSON
    /// answer, else its stderr.
    #[error("`{command}` failed: {message}")]
    Failed {
        /// The command line, for the message.
        command: String,
        /// The message of the Vercel CLI, or its exit status.
        message: String,
    },
    /// The output of the Vercel CLI does not have the expected form.
    #[error("`{command}` gave an unexpected result: {reason}")]
    Output {
        /// The command line, for the message.
        command: String,
        /// What is wrong.
        reason: String,
    },
    /// The Vercel CLI did not finish in its time limit.
    #[error("`{command}` did not finish in {secs}s")]
    Timeout {
        /// The command line, for the message.
        command: String,
        /// The time limit.
        secs: u64,
    },
    /// The Vercel CLI did not start, for a cause other than a missing
    /// program.
    #[error(transparent)]
    Run(PullRequestError),
}

impl From<PullRequestError> for VercelError {
    fn from(err: PullRequestError) -> Self {
        match err {
            PullRequestError::NotInstalled(_) => Self::NotInstalled,
            PullRequestError::Timeout { command, secs } => Self::Timeout { command, secs },
            other => Self::Run(other),
        }
    }
}

/// The link of `project_root` to a Vercel project: the checked values of
/// `<project_root>/.vercel/project.json`. A missing file gives `None`, and
/// so does a file that is not valid. The function does no network I/O.
pub fn detect(project_root: &Path) -> Option<VercelLink> {
    let path = project_root.join(LINK_FILE);
    // A repository can contain the file, so it is untrusted: read only a
    // regular file, and only its start.
    if !std::fs::metadata(&path).ok()?.is_file() {
        return None;
    }
    let mut text = String::new();
    let link = std::fs::File::open(&path)
        .ok()?
        .take(LINK_FILE_LIMIT)
        .read_to_string(&mut text)
        .ok()
        .and_then(|_| parse_link(&text));
    if link.is_none() {
        tracing::warn!(path = %path.display(), "bdm ignores the Vercel link file: it is not valid");
    }
    link
}

/// The link of the text of a link file. An id that is not valid gives no
/// link. A project name that is not valid gives a link without the name.
fn parse_link(text: &str) -> Option<VercelLink> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct RawLink {
        project_id: String,
        org_id: String,
        #[serde(default)]
        project_name: serde_json::Value,
    }
    let raw: RawLink = serde_json::from_str(text).ok()?;
    // The Vercel CLI puts the ids into its API requests.
    let is_id = |id: &str| is_word(id, ID_LIMIT, "_-");
    if !is_id(&raw.project_id) || !is_id(&raw.org_id) {
        return None;
    }
    let project_name = raw
        .project_name
        .as_str()
        .filter(|name| is_word(name, NAME_LIMIT, "._-"))
        .map(str::to_owned);
    Some(VercelLink {
        project_id: raw.project_id,
        org_id: raw.org_id,
        project_name,
    })
}

/// True when `text` has 1 to `limit` characters, and each character is an
/// ASCII letter, an ASCII digit or a character of `marks`.
fn is_word(text: &str, limit: usize, marks: &str) -> bool {
    (1..=limit).contains(&text.len())
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || marks.contains(c))
}

/// True when `name` can be the name of a custom environment. The first
/// character is not `-`, so the Vercel CLI cannot read the name as an
/// option.
fn is_environment_name(name: &str) -> bool {
    is_word(name, ENVIRONMENT_NAME_LIMIT, "_-") && name.starts_with(|c: char| c.is_alphanumeric())
}

/// The deployments of the Vercel project that `project_root` links, the
/// newest first. Without an `environment`, the list has the deployments of
/// all environments, at most [`LIST_LIMIT`]. With an `environment`, it has
/// at most [`ENVIRONMENT_LIST_LIMIT`] deployments of this environment. A
/// name that is not valid gives an error and starts no program.
///
/// Each call reads the link file again with [`detect`], and runs the
/// Vercel CLI in a new private directory, not in the project root. `base`
/// is the directory of `bdm` for the private directories
/// ([`crate::Paths::vercel_dir`]). [`list`] makes `base` when it is
/// missing, and gives it the mode 0700. The sandbox of an agent session
/// must not have a write path that contains `base`.
pub async fn list<R: Runner>(
    runner: &R,
    project_root: &Path,
    base: &Path,
    environment: Option<ListEnvironment<'_>>,
) -> Result<Vec<Deployment>, VercelError> {
    let name = match environment {
        None => None,
        Some(ListEnvironment::Production) => Some(PRODUCTION),
        Some(ListEnvironment::Custom(name)) if is_environment_name(name) => Some(name),
        Some(ListEnvironment::Custom(name)) => {
            return Err(VercelError::EnvironmentName(name.to_owned()));
        }
    };
    let limit = match name {
        None => LIST_LIMIT,
        Some(_) => ENVIRONMENT_LIST_LIMIT,
    }
    .to_string();
    let mut args = vec!["list", "--json", "--limit", &limit];
    if let Some(name) = name {
        args.extend(["--environment", name]);
    }
    let raw: RawList = run(runner, project_root, base, &args).await?;
    let mut list: Vec<_> = raw
        .deployments
        .into_iter()
        .map(RawDeployment::into_deployment)
        .collect();
    list.sort_by_key(|deployment| std::cmp::Reverse(deployment.created_at));
    Ok(list)
}

/// The names of the custom environments of the Vercel project that
/// `project_root` links, in the order of the Vercel CLI. A name that is
/// not valid stays out. The call has the rules of [`list`].
pub async fn custom_environments<R: Runner>(
    runner: &R,
    project_root: &Path,
    base: &Path,
) -> Result<Vec<String>, VercelError> {
    let args = ["environments", "list", "--json"];
    let raw: RawTargets = run(runner, project_root, base, &args).await?;
    Ok(raw
        .targets
        .into_iter()
        .filter_map(RawTarget::into_custom_name)
        .collect())
}

/// Runs the Vercel CLI in a new private directory and reads the JSON of
/// its stdout.
async fn run<R: Runner, T: DeserializeOwned>(
    runner: &R,
    project_root: &Path,
    base: &Path,
    args: &[&str],
) -> Result<T, VercelError> {
    let dir = new_private_dir(project_root, base).await?;
    let call = Call::new(Program::Vercel, dir.path(), args);
    // The private directory stays until the Vercel CLI ends, or until the
    // runner stops the Vercel CLI at the time limit.
    let finished = runner.run(&call).await;
    remove(dir).await;
    let finished = finished?;
    if !finished.success {
        return Err(failure(&call, &finished));
    }
    serde_json::from_str(finished.stdout.trim()).map_err(|err| VercelError::Output {
        command: call.shown(),
        reason: format!("invalid JSON: {err}"),
    })
}

/// Makes the private directory of one call, off the async threads.
async fn new_private_dir(project_root: &Path, base: &Path) -> Result<TempDir, VercelError> {
    let (root, dir) = (project_root.to_path_buf(), base.to_path_buf());
    let task = tokio::task::spawn_blocking(move || private_dir(&root, &dir));
    task.await.unwrap_or_else(|err| {
        Err(VercelError::PrivateDir {
            dir: base.to_path_buf(),
            reason: err.to_string(),
        })
    })
}

/// Makes the private directory of one call in the directory `base`. The
/// private directory has only the link file. The drop of the result
/// removes the private directory.
fn private_dir(project_root: &Path, base: &Path) -> Result<TempDir, VercelError> {
    let link = detect(project_root).ok_or(VercelError::NoLink)?;
    write_private_dir(project_root, base, &link).map_err(|reason| VercelError::PrivateDir {
        dir: base.to_path_buf(),
        reason,
    })
}

/// Makes the private directory of `link` in `base`, or gives the reason
/// of the failure. Only the user can read and write the directory and the
/// link file. The link file has the checked values of `link` from a JSON
/// serializer, not the bytes of the file of the repository.
fn write_private_dir(
    project_root: &Path,
    base: &Path,
    link: &VercelLink,
) -> Result<TempDir, String> {
    let root = project_root
        .canonicalize()
        .map_err(|err| format!("cannot find the project root: {err}"))?;
    let base = private_base(&root, base)?;
    remove_old_dirs(&base, OLD_DIR_AGE);
    let dir = tempfile::Builder::new()
        .prefix(PRIVATE_DIR_PREFIX)
        .permissions(Permissions::from_mode(0o700))
        .tempdir_in(&base)
        // The text of this error has the random name of the directory.
        .map_err(|err| err.kind().to_string())?;
    let failed = |err: std::io::Error| format!("cannot write the link file: {err}");
    DirBuilder::new()
        .mode(0o700)
        .create(dir.path().join(LINK_DIR))
        .map_err(failed)?;
    let text = serde_json::to_vec(link).map_err(|err| failed(err.into()))?;
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(dir.path().join(LINK_FILE))
        .and_then(|mut file| file.write_all(&text))
        .map_err(failed)?;
    Ok(dir)
}

/// Makes the directory `base` when it is missing, and gives its real
/// path. Only the user can read and write `base`. A `base` in the project
/// root `root` is refused, because a repository controls the project root.
/// `root` is a real path.
fn private_base(root: &Path, base: &Path) -> Result<PathBuf, String> {
    let failed = |err: std::io::Error| err.to_string();
    // The real paths show a `base` that a symbolic link puts into the
    // project root.
    let refuse_in_root = |dir: &Path| match dir.canonicalize() {
        Ok(dir) if dir.starts_with(root) => Err(IN_PROJECT_ROOT.to_owned()),
        Ok(dir) => Ok(dir),
        Err(err) => Err(failed(err)),
    };
    let base = std::path::absolute(base).map_err(failed)?;
    // `bdm` makes no directory in the project root. Thus the first check
    // is on the first parent of `base` that exists.
    if let Some(parent) = base.ancestors().find(|dir| dir.exists()) {
        refuse_in_root(parent)?;
    }
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&base)
        .map_err(failed)?;
    let base = refuse_in_root(&base)?;
    let mode = std::fs::metadata(&base)
        .map_err(failed)?
        .permissions()
        .mode();
    if mode & 0o777 != 0o700 {
        std::fs::set_permissions(&base, Permissions::from_mode(0o700)).map_err(failed)?;
    }
    Ok(base)
}

/// Removes the private directories of `base` that are older than `age`.
/// Such a directory stayed because `bdm` stopped during its call. A newer
/// directory stays: another `bdm` can run its call now. An entry that is
/// not a directory stays, and the function does not follow a symbolic
/// link.
fn remove_old_dirs(base: &Path, age: Duration) {
    let Ok(entries) = std::fs::read_dir(base) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if !name.to_string_lossy().starts_with(PRIVATE_DIR_PREFIX) {
            continue;
        }
        // The metadata of an entry is the metadata of a symbolic link, not
        // of its target.
        let old = entry
            .metadata()
            .ok()
            .filter(std::fs::Metadata::is_dir)
            .and_then(|meta| meta.modified().ok())
            .and_then(|modified| modified.elapsed().ok())
            .is_some_and(|elapsed| elapsed > age);
        if !old {
            continue;
        }
        let path = entry.path();
        // The removal removes a symbolic link in the directory, not the
        // target of the symbolic link.
        if let Err(err) = std::fs::remove_dir_all(&path) {
            tracing::warn!(
                path = %path.display(),
                %err,
                "bdm cannot remove an old private directory of the Vercel CLI"
            );
        }
    }
}

/// Removes the private directory of a call that ended, off the async
/// threads.
async fn remove(dir: TempDir) {
    let path = dir.path().to_path_buf();
    let removed = tokio::task::spawn_blocking(move || dir.close()).await;
    if !matches!(removed, Ok(Ok(()))) {
        tracing::warn!(
            path = %path.display(),
            ?removed,
            "bdm cannot remove the private directory of the Vercel CLI"
        );
    }
}

/// True when the error tells that `bdm` cannot list the deployments until
/// the user changes the Vercel CLI: the Vercel CLI is not installed, or it
/// has no `vercel list --json`. Other errors are problems to show, for
/// example a missing login, a link file that is not valid now, or a
/// private directory that `bdm` cannot make. The next load can be a
/// success after such an error.
pub fn is_unavailable(err: &VercelError) -> bool {
    matches!(err, VercelError::NotInstalled | VercelError::NoJson)
}

/// The error of a Vercel CLI that ran and failed.
fn failure(call: &Call, finished: &Finished) -> VercelError {
    // `NoJson` is about `vercel list` only. A Vercel CLI without the JSON
    // output of another command can still list the deployments.
    let is_list = call.args.first().is_some_and(|arg| arg == "list");
    if is_list && finished.stderr.contains(NO_JSON) {
        return VercelError::NoJson;
    }
    let stderr = finished.stderr.trim();
    let message = match problem_message(&finished.stdout) {
        Some(message) => message,
        None if stderr.is_empty() => "the exit status is not 0".to_owned(),
        None => stderr.to_owned(),
    };
    VercelError::Failed {
        command: call.shown(),
        message,
    }
}

/// The key `message` of a stdout that is a JSON object with `status` and
/// `message`. The Vercel CLI writes such an object when it cannot do the
/// command, for example in a directory without a link.
fn problem_message(stdout: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(stdout.trim()).ok()?;
    let object = value.as_object()?;
    object.get("status")?;
    text_of(object.get("message")?.as_str())
}

/// The output of `vercel environments list --json`.
#[derive(Deserialize)]
struct RawTargets {
    targets: Vec<RawTarget>,
}

/// One element of `targets`. The values have no fixed type, so that one bad
/// element does not make the full call fail.
#[derive(Deserialize)]
struct RawTarget {
    #[serde(default)]
    id: serde_json::Value,
    /// The name of the environment.
    #[serde(default)]
    slug: serde_json::Value,
}

impl RawTarget {
    /// The name of a custom environment. A standard environment gives
    /// `None`, and so does a name that is not valid.
    fn into_custom_name(self) -> Option<String> {
        if STANDARD_ENVIRONMENTS.iter().any(|id| self.id == *id) {
            return None;
        }
        let name = self.slug.as_str().filter(|name| is_environment_name(name));
        if name.is_none() {
            tracing::warn!(
                slug = %self.slug,
                "bdm ignores a custom environment of Vercel: its name is not valid"
            );
        }
        name.map(str::to_owned)
    }
}

/// The output of `vercel list --json`.
#[derive(Deserialize)]
struct RawList {
    deployments: Vec<RawDeployment>,
}

/// One element of `deployments`. The times are milliseconds since the Unix
/// epoch.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawDeployment {
    #[serde(default)]
    id: String,
    /// The host name, without a scheme.
    #[serde(default)]
    url: String,
    /// The project name.
    #[serde(default)]
    name: String,
    #[serde(default)]
    state: String,
    /// `production` or null.
    #[serde(default)]
    target: Option<String>,
    #[serde(default)]
    current: bool,
    #[serde(default)]
    custom_environment: Option<RawEnvironment>,
    #[serde(with = "ts_milliseconds")]
    created_at: DateTime<Utc>,
    #[serde(default, with = "ts_milliseconds_option")]
    building_at: Option<DateTime<Utc>>,
    #[serde(default, with = "ts_milliseconds_option")]
    ready: Option<DateTime<Utc>>,
    #[serde(default)]
    creator: Option<RawCreator>,
    #[serde(default)]
    meta: Option<RawMeta>,
}

#[derive(Deserialize)]
struct RawEnvironment {
    /// The name of the custom environment.
    #[serde(default)]
    slug: String,
}

#[derive(Deserialize)]
struct RawCreator {
    #[serde(default)]
    username: Option<String>,
}

/// The git data of a deployment. Each key is optional.
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct RawMeta {
    #[serde(default)]
    github_commit_ref: Option<String>,
    #[serde(default)]
    github_commit_sha: Option<String>,
    #[serde(default)]
    github_commit_message: Option<String>,
    /// The number of the pull request, as text.
    #[serde(default)]
    github_pr_id: Option<String>,
    /// The host name of the URL of the branch, without a scheme.
    #[serde(default)]
    branch_alias: Option<String>,
}

impl RawDeployment {
    fn into_deployment(self) -> Deployment {
        let meta = self.meta.unwrap_or_default();
        let custom = self
            .custom_environment
            .and_then(|custom| text_of(Some(&custom.slug)));
        let environment = match (self.target.as_deref(), custom) {
            (Some("production"), _) => Environment::Production,
            (_, Some(name)) => Environment::Custom(name),
            (_, None) => Environment::Preview,
        };
        let subject = meta
            .github_commit_message
            .as_deref()
            .and_then(|message| message.lines().next());
        Deployment {
            id: clean(&self.id),
            url: url(&self.url),
            project: clean(&self.name),
            state: state(&self.state),
            environment,
            current: self.current,
            created_at: self.created_at,
            building_at: self.building_at,
            ready_at: self.ready,
            branch: text_of(meta.github_commit_ref.as_deref()),
            branch_url: meta
                .branch_alias
                .map(|host| url(&host))
                .filter(|url| !url.is_empty()),
            commit: text_of(meta.github_commit_sha.as_deref()),
            commit_subject: text_of(subject),
            pull_request: meta
                .github_pr_id
                .and_then(|number| number.trim().parse().ok()),
            creator: self
                .creator
                .and_then(|creator| text_of(creator.username.as_deref())),
        }
    }
}

fn state(text: &str) -> DeploymentState {
    match text {
        "QUEUED" => DeploymentState::Queued,
        "INITIALIZING" => DeploymentState::Initializing,
        "BUILDING" => DeploymentState::Building,
        "READY" => DeploymentState::Ready,
        "ERROR" => DeploymentState::Error,
        "CANCELED" => DeploymentState::Cancelled,
        other => DeploymentState::Other(clean(other)),
    }
}

/// The URL of a deployment or of a branch. The Vercel CLI gives the host
/// name without a scheme.
fn url(host: &str) -> String {
    let host = clean(host);
    let host = host.trim();
    if host.is_empty() || host.starts_with("https://") || host.starts_with("http://") {
        host.to_owned()
    } else {
        format!("https://{host}")
    }
}

/// Optional untrusted text without control characters. Empty text gives
/// `None`.
fn text_of(text: Option<&str>) -> Option<String> {
    let text = clean(text?);
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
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
    use crate::pull_request::SystemRunner;
    use std::sync::Mutex;

    const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/vercel");

    fn fixture(name: &str) -> String {
        std::fs::read_to_string(format!("{FIXTURES}/{name}")).unwrap()
    }

    /// A link file of the project `webapp`. Its bytes are not the bytes of
    /// [`PRIVATE_LINK_TEXT`].
    const LINK_TEXT: &str = r#"{
  "projectId": "prj_Example",
  "orgId": "team_Example",
  "projectName": "webapp"
}
"#;

    /// The link file that `bdm` writes from [`LINK_TEXT`].
    const PRIVATE_LINK_TEXT: &str =
        r#"{"projectId":"prj_Example","orgId":"team_Example","projectName":"webapp"}"#;

    fn link_file(root: &Path, text: &str) {
        std::fs::create_dir_all(root.join(LINK_DIR)).unwrap();
        std::fs::write(root.join(LINK_FILE), text).unwrap();
    }

    /// A project root with the link file [`LINK_TEXT`].
    fn project() -> TempDir {
        let dir = tempfile::tempdir().unwrap();
        link_file(dir.path(), LINK_TEXT);
        dir
    }

    fn mode(path: &Path) -> u32 {
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    /// The working directory of a call, as the program sees it during the
    /// call.
    #[derive(Debug, Clone, PartialEq, Eq)]
    struct Seen {
        dir: PathBuf,
        /// The mode of `dir`.
        mode: u32,
        /// Each path below `dir` with its mode, in the order of the paths.
        files: Vec<(String, u32)>,
        /// The text of the link file.
        link: String,
    }

    impl Seen {
        fn of(dir: &Path) -> Self {
            fn walk(dir: &Path, prefix: &str, files: &mut Vec<(String, u32)>) {
                for entry in std::fs::read_dir(dir).unwrap() {
                    let entry = entry.unwrap();
                    let name = format!("{prefix}{}", entry.file_name().to_string_lossy());
                    files.push((name.clone(), mode(&entry.path())));
                    if entry.file_type().unwrap().is_dir() {
                        walk(&entry.path(), &format!("{name}/"), files);
                    }
                }
            }
            let mut files = Vec::new();
            walk(dir, "", &mut files);
            files.sort();
            Self {
                dir: dir.to_path_buf(),
                mode: mode(dir),
                files,
                link: std::fs::read_to_string(dir.join(LINK_FILE)).unwrap(),
            }
        }
    }

    /// Gives one answer to each call. Keeps the calls and the working
    /// directory of each call.
    struct Fake {
        answer: Finished,
        calls: Mutex<Vec<Call>>,
        seen: Mutex<Vec<Seen>>,
    }

    impl Fake {
        fn new(success: bool, stdout: &str, stderr: &str) -> Self {
            Self {
                answer: Finished {
                    success,
                    stdout: stdout.to_owned(),
                    stderr: stderr.to_owned(),
                    ..Finished::default()
                },
                calls: Mutex::new(Vec::new()),
                seen: Mutex::new(Vec::new()),
            }
        }

        fn seen(&self) -> Vec<Seen> {
            self.seen.lock().unwrap().clone()
        }
    }

    impl Runner for Fake {
        async fn run(&self, call: &Call) -> Result<Finished, PullRequestError> {
            self.calls.lock().unwrap().push(call.clone());
            self.seen.lock().unwrap().push(Seen::of(&call.dir));
            Ok(self.answer.clone())
        }
    }

    /// A runner whose program is not installed, or does not finish. Keeps
    /// the working directory of each call.
    struct Broken {
        error: fn() -> PullRequestError,
        seen: Mutex<Vec<Seen>>,
    }

    impl Broken {
        fn new(error: fn() -> PullRequestError) -> Self {
            Self {
                error,
                seen: Mutex::new(Vec::new()),
            }
        }
    }

    impl Runner for Broken {
        async fn run(&self, call: &Call) -> Result<Finished, PullRequestError> {
            self.seen.lock().unwrap().push(Seen::of(&call.dir));
            Err((self.error)())
        }
    }

    /// Lists the deployments of a new project root with a link file. The
    /// private directory of the call is in a new directory.
    async fn listed<R: Runner>(runner: &R) -> Result<Vec<Deployment>, VercelError> {
        let data = tempfile::tempdir().unwrap();
        list(runner, project().path(), &data.path().join("vercel"), None).await
    }

    /// The custom environments of a new project root, as [`listed`].
    async fn environments<R: Runner>(runner: &R) -> Result<Vec<String>, VercelError> {
        let data = tempfile::tempdir().unwrap();
        custom_environments(runner, project().path(), &data.path().join("vercel")).await
    }

    fn time(millis: i64) -> DateTime<Utc> {
        DateTime::from_timestamp_millis(millis).unwrap()
    }

    /// The stdout of `vercel list --json` with one row for each state. The
    /// row `n` has the id `dpl_<n>` and is newer than the row `n - 1`.
    fn rows(states: &[&str]) -> String {
        let rows: Vec<serde_json::Value> = states
            .iter()
            .zip(0_i64..)
            .map(|(state, n)| {
                serde_json::json!({
                    "id": format!("dpl_{n}"),
                    "url": format!("webapp-{n}-example-team.vercel.app"),
                    "name": "webapp",
                    "state": state,
                    "target": null,
                    "current": false,
                    "createdAt": 1_798_000_000_000_i64 + n,
                    "meta": { "githubCommitRef": "main" }
                })
            })
            .collect();
        serde_json::json!({ "deployments": rows }).to_string()
    }

    async fn parsed(stdout: &str) -> Vec<Deployment> {
        listed(&Fake::new(true, stdout, "")).await.unwrap()
    }

    /// The fixture is the cleaned output of Vercel CLI 69.8.0 on a linked
    /// project, recorded on 2026-12-23. The names and the ids are examples.
    /// The structure and the types are real. The fixture has four rows of
    /// the recorded list, so its rows do not have the newest first.
    #[tokio::test]
    async fn the_recorded_list_gives_the_deployments_with_the_newest_first() {
        let fake = Fake::new(true, &fixture("list.json"), "");
        let deployments = listed(&fake).await.unwrap();
        let calls = fake.calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].shown(), "vercel list --json --limit 50");
        assert_eq!(calls[0].program, Program::Vercel);
        assert_eq!(
            deployments
                .iter()
                .map(|d| d.id.as_str())
                .collect::<Vec<_>>(),
            [
                "dpl_Example3",
                "dpl_Example2",
                "dpl_Example1",
                "dpl_Example4"
            ]
        );

        // The production row with `current`.
        assert_eq!(
            deployments[2],
            Deployment {
                id: "dpl_Example1".to_owned(),
                url: "https://webapp-ex1-example-team.vercel.app".to_owned(),
                project: "webapp".to_owned(),
                state: DeploymentState::Ready,
                environment: Environment::Production,
                current: true,
                created_at: time(1_797_700_442_805),
                building_at: Some(time(1_797_700_443_963)),
                ready_at: Some(time(1_797_700_495_246)),
                branch: Some("main".to_owned()),
                branch_url: Some("https://webapp-git-example-example-team.vercel.app".to_owned()),
                commit: Some("1111111111111111111111111111111111111111".to_owned()),
                commit_subject: Some("Example commit 1".to_owned()),
                pull_request: None,
                creator: Some("alice".to_owned()),
            }
        );

        // The preview row with a pull request number.
        let preview = &deployments[1];
        assert_eq!(preview.environment, Environment::Preview);
        assert!(!preview.current);
        assert_eq!(preview.branch.as_deref(), Some("bead/bdtest-a91"));
        assert_eq!(preview.pull_request, Some(57));
        assert_eq!(preview.commit_subject.as_deref(), Some("Example commit 2"));

        // The row of a custom environment.
        let custom = &deployments[0];
        assert_eq!(custom.environment, Environment::Custom("dev".to_owned()));
        assert_eq!(custom.branch.as_deref(), Some("dev"));
        // The row has no key `branchAlias`.
        assert_eq!(custom.branch_url, None);
        assert_eq!(custom.pull_request, None);
        assert_eq!(custom.commit_subject.as_deref(), Some("Example commit 3"));

        // The BLOCKED row has no `buildingAt`, and `bdm` does not know the
        // state.
        let blocked = &deployments[3];
        assert_eq!(blocked.state, DeploymentState::Other("BLOCKED".to_owned()));
        assert!(!blocked.state.in_progress());
        assert_eq!(blocked.environment, Environment::Preview);
        assert_eq!(blocked.building_at, None);
        assert_eq!(blocked.ready_at, Some(time(1_788_785_543_120)));
        assert_eq!(blocked.created_at, time(1_788_785_543_120));
    }

    /// These rows are made by hand. No build ran during the recording of
    /// the fixture, so the states come from the help text of the Vercel CLI
    /// and from the Vercel documentation.
    #[tokio::test]
    async fn rows_made_by_hand_give_the_states_that_are_not_recorded() {
        let stdout = rows(&["QUEUED", "INITIALIZING", "BUILDING", "ERROR", "CANCELED"]);
        let list = parsed(&stdout).await;
        // The newest row is first.
        assert_eq!(
            list.iter().map(|d| d.state.clone()).collect::<Vec<_>>(),
            [
                DeploymentState::Cancelled,
                DeploymentState::Error,
                DeploymentState::Building,
                DeploymentState::Initializing,
                DeploymentState::Queued,
            ]
        );
        assert_eq!(
            list.iter()
                .map(|d| d.state.in_progress())
                .collect::<Vec<_>>(),
            [false, false, true, true, true]
        );
        // A build in progress has no build start and no ready time.
        let queued = &list[4];
        assert_eq!(queued.id, "dpl_0");
        assert_eq!((queued.building_at, queued.ready_at), (None, None));
        assert_eq!(queued.created_at, time(1_798_000_000_000));
        assert_eq!(queued.creator, None);
        assert_eq!(queued.commit, None);
    }

    /// These rows are made by hand.
    #[tokio::test]
    async fn the_text_of_a_deployment_has_no_control_characters() {
        let stdout = r#"{"deployments": [
            {"id": "dpl\u001b_1", "url": "a\tb.vercel.app", "name": "web\napp",
             "state": "NEW\u0007STATE", "target": "production",
             "customEnvironment": {"id": "env_1", "slug": "dev"},
             "createdAt": 2, "buildingAt": null, "ready": null,
             "creator": {"uid": "u", "username": "al\rice"},
             "meta": {"githubCommitMessage": "Fix\u001b[31m it\r\nBody",
                      "githubCommitRef": "feat/\u0000x", "githubCommitSha": "abc\u007f",
                      "githubPrId": " 12 ", "branchAlias": "web\u001bapp.vercel.app",
                      "otherKey": {"a": 1}}},
            {"id": "dpl_2", "url": "https://c.vercel.app", "createdAt": 1,
             "customEnvironment": {"id": "env_2", "slug": "\u0000"},
             "creator": {"uid": "u"},
             "meta": {"githubCommitMessage": "\nBody", "githubCommitRef": "",
                      "githubPrId": "x", "branchAlias": "\u0000"}},
            {"createdAt": 0, "meta": null}
        ]}"#;
        let list = parsed(stdout).await;
        let first = &list[0];
        assert_eq!(first.id, "dpl _1");
        assert_eq!(first.url, "https://a b.vercel.app");
        assert_eq!(first.project, "web app");
        assert_eq!(first.state, DeploymentState::Other("NEW STATE".to_owned()));
        // `production` wins over a custom environment.
        assert_eq!(first.environment, Environment::Production);
        assert_eq!((first.building_at, first.ready_at), (None, None));
        assert_eq!(first.creator.as_deref(), Some("al ice"));
        assert_eq!(first.commit_subject.as_deref(), Some("Fix [31m it"));
        assert_eq!(first.branch.as_deref(), Some("feat/ x"));
        assert_eq!(
            first.branch_url.as_deref(),
            Some("https://web app.vercel.app")
        );
        assert_eq!(first.commit.as_deref(), Some("abc"));
        assert_eq!(first.pull_request, Some(12));

        // Empty text gives no value, and a URL with a scheme stays.
        let second = &list[1];
        assert_eq!(second.url, "https://c.vercel.app");
        assert_eq!(second.environment, Environment::Preview);
        assert_eq!(second.creator, None);
        assert_eq!(second.commit_subject, None);
        assert_eq!(second.branch, None);
        assert_eq!(second.branch_url, None);
        assert_eq!(second.pull_request, None);

        // A row with only the creation time.
        let third = &list[2];
        assert_eq!(third.url, "");
        assert_eq!(third.state, DeploymentState::Other(String::new()));
        assert_eq!(third.environment, Environment::Preview);
        assert!(!third.current);

        assert!(parsed(r#"{"deployments": []}"#).await.is_empty());
    }

    #[tokio::test]
    async fn the_list_of_one_environment_names_the_environment() {
        let data = tempfile::tempdir().unwrap();
        let base = data.path().join("vercel");
        let root = project();
        let fake = Fake::new(true, &fixture("list.json"), "");
        let longest = "a".repeat(ENVIRONMENT_NAME_LIMIT);
        for (environment, args) in [
            (None, "--limit 50".to_owned()),
            (
                Some(ListEnvironment::Production),
                "--limit 10 --environment production".to_owned(),
            ),
            (
                Some(ListEnvironment::Custom("dev")),
                "--limit 10 --environment dev".to_owned(),
            ),
            (
                Some(ListEnvironment::Custom("2_qa-EU")),
                "--limit 10 --environment 2_qa-EU".to_owned(),
            ),
            (
                Some(ListEnvironment::Custom(&longest)),
                format!("--limit 10 --environment {longest}"),
            ),
        ] {
            let deployments = list(&fake, root.path(), &base, environment).await.unwrap();
            assert_eq!(deployments.len(), 4);
            let call = fake.calls.lock().unwrap().last().unwrap().clone();
            assert_eq!(call.shown(), format!("vercel list --json {args}"));
            // The name is one argv element.
            assert_eq!(call.args.len(), args.split(' ').count() + 2);
        }
        for seen in fake.seen() {
            assert_eq!(seen.link, PRIVATE_LINK_TEXT);
            assert!(!seen.dir.exists());
        }
    }

    #[tokio::test]
    async fn an_environment_name_that_is_not_valid_starts_no_program() {
        let data = tempfile::tempdir().unwrap();
        let base = data.path().join("vercel");
        let root = project();
        let fake = Fake::new(true, &fixture("list.json"), "");
        let too_long = "a".repeat(ENVIRONMENT_NAME_LIMIT + 1);
        for name in ["", "-dev", "--prod", "_dev", "a b", "a=b", "dév", &too_long] {
            let environment = Some(ListEnvironment::Custom(name));
            let err = list(&fake, root.path(), &base, environment)
                .await
                .unwrap_err();
            assert!(
                matches!(&err, VercelError::EnvironmentName(found) if found == name),
                "{name}: {err:?}"
            );
            assert!(!is_unavailable(&err));
        }
        // The text of the error has no control characters.
        let environment = Some(ListEnvironment::Custom("a\u{1b}b"));
        let err = list(&fake, root.path(), &base, environment)
            .await
            .unwrap_err();
        assert_eq!(
            err.to_string(),
            r#"the name of the Vercel environment is not valid: "a\u{1b}b""#
        );
        assert!(fake.calls.lock().unwrap().is_empty());
        assert!(!base.exists());
    }

    /// The fixture is the output of a linked project, recorded on
    /// 2026-12-31. The id and the times of the custom environment are
    /// examples.
    #[tokio::test]
    async fn the_recorded_environments_give_the_custom_environment() {
        let data = tempfile::tempdir().unwrap();
        let base = data.path().canonicalize().unwrap().join("vercel");
        let fake = Fake::new(true, &fixture("environments.json"), "");
        let names = custom_environments(&fake, project().path(), &base)
            .await
            .unwrap();
        assert_eq!(names, ["dev"]);

        let calls = fake.calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].program, Program::Vercel);
        assert_eq!(calls[0].args, ["environments", "list", "--json"]);
        let seen = &fake.seen()[0];
        assert_eq!(calls[0].dir, seen.dir);
        assert_eq!(seen.dir.parent(), Some(base.as_path()));
        assert_eq!(seen.mode, 0o700);
        assert_eq!(
            seen.files,
            [
                (".vercel".to_owned(), 0o700),
                (".vercel/project.json".to_owned(), 0o600)
            ]
        );
        assert_eq!(seen.link, PRIVATE_LINK_TEXT);
        assert!(!seen.dir.exists());
    }

    /// These elements are made by hand.
    #[tokio::test]
    async fn an_environment_with_a_name_that_is_not_valid_gives_no_name() {
        let longest = "a".repeat(ENVIRONMENT_NAME_LIMIT);
        let targets = serde_json::json!({
            "otherKey": 1,
            "targets": [
                {"id": "env_1", "slug": "staging", "otherKey": {"a": 1}},
                {"id": "env_2", "slug": "--prod"},
                {"id": "env_3", "slug": "_qa"},
                {"id": "env_4", "slug": ""},
                {"id": "env_5", "slug": "a b"},
                {"id": "env_6", "slug": "a\u{1b}b"},
                {"id": "env_7", "slug": "d\u{e9}v"},
                {"id": "env_8", "slug": format!("{longest}a")},
                {"id": "env_9", "slug": 7},
                {"id": "env_10"},
                {"id": "production", "slug": "live"},
                {"id": "env_11", "slug": longest},
                {"id": "env_12", "slug": "2_qa-EU"}
            ]
        });
        let fake = Fake::new(true, &targets.to_string(), "");
        assert_eq!(
            environments(&fake).await.unwrap(),
            ["staging", longest.as_str(), "2_qa-EU"]
        );

        let none = Fake::new(true, r#"{"targets": []}"#, "");
        assert!(environments(&none).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_failed_call_for_the_environments_gives_an_error() {
        let command = "vercel environments list --json";
        // Also for a missing option `--json`: this Vercel CLI can still
        // have `vercel list --json`, so the loads of the list do not stop.
        for stderr in [
            "Error: No existing credentials found.",
            "Error: unknown or unexpected option: --json",
        ] {
            let fake = Fake::new(false, "", stderr);
            let err = environments(&fake).await.unwrap_err();
            assert_eq!(err.to_string(), format!("`{command}` failed: {stderr}"));
            assert!(!is_unavailable(&err));
            assert!(!fake.seen()[0].dir.exists());
        }

        for stdout in ["", "[]", "{}", r#"{"targets": {}}"#] {
            let fake = Fake::new(true, stdout, "");
            let err = environments(&fake).await.unwrap_err();
            assert!(
                matches!(&err, VercelError::Output { command: found, .. } if found == command),
                "{stdout}: {err:?}"
            );
        }

        let missing = Broken::new(|| PullRequestError::NotInstalled("vercel"));
        let err = environments(&missing).await.unwrap_err();
        assert!(matches!(err, VercelError::NotInstalled), "{err:?}");

        let slow = Broken::new(|| PullRequestError::Timeout {
            command: "vercel environments list --json".to_owned(),
            secs: 60,
        });
        let err = environments(&slow).await.unwrap_err();
        assert!(matches!(err, VercelError::Timeout { .. }), "{err:?}");

        // No link file: no call.
        let unlinked = tempfile::tempdir().unwrap();
        let fake = Fake::new(true, &fixture("environments.json"), "");
        let base = unlinked.path().join("vercel");
        let err = custom_environments(&fake, unlinked.path(), &base)
            .await
            .unwrap_err();
        assert!(matches!(err, VercelError::NoLink), "{err:?}");
        assert!(fake.calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn an_old_vercel_cli_gives_an_error_that_stops_the_loads() {
        // Vercel CLI 48.12.1: the exit status 1 and an empty stdout.
        let fake = Fake::new(false, "", "Error: unknown or unexpected option: --json\n");
        let err = listed(&fake).await.unwrap_err();
        assert!(matches!(err, VercelError::NoJson), "{err:?}");
        assert!(is_unavailable(&err));
        assert_eq!(
            err.to_string(),
            "the Vercel CLI is too old: it has no `vercel list --json`. Update the Vercel CLI"
        );
    }

    /// The Vercel CLI gives the exit status 1 and this JSON object in a
    /// directory without a link. The keys `status`, `reason` and `message`
    /// and the values of `status` and `reason` are recorded. The text of
    /// `message` and the key `next` are made by hand.
    #[tokio::test]
    async fn a_failed_command_gives_the_message_of_its_json_object() {
        let stdout = r#"{
            "status": "action_required",
            "reason": "missing_scope",
            "message": "Example message:\u001b[1m select a scope.",
            "next": []
        }"#;
        let fake = Fake::new(false, stdout, "Error: other text\n");
        let err = listed(&fake).await.unwrap_err();
        assert!(
            matches!(&err, VercelError::Failed { message, .. }
                if message == "Example message: [1m select a scope."),
            "{err:?}"
        );
        assert!(!is_unavailable(&err));
        assert_eq!(
            err.to_string(),
            "`vercel list --json --limit 50` failed: Example message: [1m select a scope."
        );

        // Without such an object, the message is the stderr.
        for stdout in ["", "not JSON", r#"{"message": "no status"}"#, "[]"] {
            let fake = Fake::new(false, stdout, "Error: No existing credentials found.\n");
            let err = listed(&fake).await.unwrap_err();
            assert!(
                matches!(&err, VercelError::Failed { message, .. }
                    if message == "Error: No existing credentials found."),
                "{stdout}: {err:?}"
            );
            assert!(!is_unavailable(&err));
        }

        let fake = Fake::new(false, "", "");
        let err = listed(&fake).await.unwrap_err();
        assert!(
            err.to_string()
                .ends_with("failed: the exit status is not 0"),
            "{err}"
        );
    }

    #[tokio::test]
    async fn output_that_is_not_valid_gives_an_error() {
        for stdout in [
            "",
            "<html>",
            "[]",
            "{}",
            r#"{"deployments": [{"id": "dpl_1"}]}"#,
            r#"{"deployments": [{"createdAt": "today"}]}"#,
        ] {
            let fake = Fake::new(true, stdout, "");
            let err = listed(&fake).await.unwrap_err();
            assert!(
                matches!(&err, VercelError::Output { command, reason }
                    if command == "vercel list --json --limit 50"
                        && reason.starts_with("invalid JSON: ")),
                "{stdout}: {err:?}"
            );
            assert!(!is_unavailable(&err), "{stdout}");
        }
    }

    #[tokio::test]
    async fn a_missing_program_and_a_time_limit_give_typed_errors() {
        let missing = Broken::new(|| PullRequestError::NotInstalled("vercel"));
        let err = listed(&missing).await.unwrap_err();
        assert!(matches!(err, VercelError::NotInstalled), "{err:?}");
        assert!(is_unavailable(&err));
        assert_eq!(
            err.to_string(),
            "the Vercel CLI (`vercel`) is not installed"
        );

        let slow = Broken::new(|| PullRequestError::Timeout {
            command: "vercel list --json --limit 50".to_owned(),
            secs: 60,
        });
        let err = listed(&slow).await.unwrap_err();
        assert!(
            matches!(err, VercelError::Timeout { secs: 60, .. }),
            "{err:?}"
        );
        assert!(!is_unavailable(&err));
        assert_eq!(
            err.to_string(),
            "`vercel list --json --limit 50` did not finish in 60s"
        );

        let denied = Broken::new(|| PullRequestError::Spawn {
            command: "vercel list --json --limit 50".to_owned(),
            source: std::io::Error::from(std::io::ErrorKind::PermissionDenied),
        });
        let err = listed(&denied).await.unwrap_err();
        assert!(matches!(err, VercelError::Run(_)), "{err:?}");
        assert!(!is_unavailable(&err));
        assert!(
            err.to_string()
                .starts_with("cannot run `vercel list --json --limit 50`: "),
            "{err}"
        );

        // The private directory is there during each call, also for a
        // call that ends at the time limit. It goes away after the call.
        for runner in [missing, slow, denied] {
            let seen = runner.seen.lock().unwrap().clone();
            assert_eq!(seen.len(), 1);
            assert_eq!(seen[0].link, PRIVATE_LINK_TEXT);
            assert!(!seen[0].dir.exists(), "{}", seen[0].dir.display());
        }
    }

    /// A program that writes one line to `vercel.log`: its arguments, its
    /// directory, its stdin, the paths below its directory and the link
    /// file of its directory. With the file `answer` in the directory of
    /// the program, it prints the file and gives the exit status 0. Else
    /// it gives the answer of a directory without a link.
    const FAKE_VERCEL: &str = r#"#!/bin/sh
dir="$(dirname "$0")"
printf '%s|%s|%s|%s|%s\n' "$*" "$(pwd -P)" "$(cat)" \
  "$(find . | sort | tr '\n' ' ')" "$(cat .vercel/project.json)" >> "$dir/vercel.log"
if [ -f "$dir/answer" ]; then
  cat "$dir/answer"
else
  echo '{"status":"action_required","reason":"missing_scope","message":"Example message."}'
  exit 1
fi
"#;

    #[tokio::test]
    async fn the_system_runner_starts_the_program_in_a_private_directory() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let root = base.join("project");
        link_file(&root, LINK_TEXT);
        std::fs::write(root.join("vercel.json"), "not JSON").unwrap();
        let program = base.join("fake-vercel");
        beadmux_testutil::write_executable(&program, FAKE_VERCEL);
        let runner = SystemRunner::with_vercel(&program);
        let vercel_dir = base.join("data").join("vercel");

        // The exit status 1 with a JSON object on stdout.
        let err = list(&runner, &root, &vercel_dir, None).await.unwrap_err();
        assert!(
            matches!(&err, VercelError::Failed { message, .. } if message == "Example message."),
            "{err:?}"
        );

        std::fs::write(base.join("answer"), fixture("list.json")).unwrap();
        let deployments = list(&runner, &root, &vercel_dir, None).await.unwrap();
        assert_eq!(deployments.len(), 4);
        assert_eq!(deployments[0].id, "dpl_Example3");

        let log = std::fs::read_to_string(base.join("vercel.log")).unwrap();
        let lines: Vec<Vec<&str>> = log.lines().map(|l| l.splitn(5, '|').collect()).collect();
        assert_eq!(lines.len(), 2, "{log}");
        for line in &lines {
            // The argv elements, and an empty stdin.
            assert_eq!(line[0], "list --json --limit 50");
            assert_eq!(line[2], "");
            // A private directory in the directory of `bdm`, not the
            // project root.
            let cwd = Path::new(line[1]);
            assert_eq!(cwd.parent(), Some(vercel_dir.as_path()), "{log}");
            assert!(!cwd.starts_with(&root), "{log}");
            assert!(!cwd.exists(), "{log}");
            // Only the new link file: no `vercel.json` of the project root.
            assert_eq!(line[3], ". ./.vercel ./.vercel/project.json ");
            assert_eq!(line[4], PRIVATE_LINK_TEXT);
        }
        // Each call has its own directory.
        assert_ne!(lines[0][1], lines[1][1]);

        let missing = SystemRunner::with_vercel(base.join("no-vercel"));
        let err = list(&missing, &root, &vercel_dir, None).await.unwrap_err();
        assert!(matches!(err, VercelError::NotInstalled), "{err:?}");
        assert!(is_unavailable(&err));
    }

    /// `env` prints its environment. The variable `PWD` of the Vercel CLI
    /// names its working directory, not the directory of the caller.
    #[tokio::test]
    async fn the_system_runner_gives_the_working_directory_as_pwd() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path().canonicalize().unwrap();
        let runner = SystemRunner::with_vercel("/usr/bin/env");
        let call = Call::new(Program::Vercel, &dir, &[]);
        let finished = runner.run(&call).await.unwrap();
        assert!(finished.success, "{finished:?}");
        let pwd = format!("PWD={}", dir.display());
        let found: Vec<&str> = finished
            .stdout
            .lines()
            .filter(|line| line.starts_with("PWD="))
            .collect();
        assert_eq!(found, [pwd.as_str()]);
    }

    #[tokio::test]
    async fn the_call_runs_in_a_private_directory_with_only_a_new_link_file() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        // The link file of the repository has more keys and other bytes.
        let text = r#"{
            "settings": {"buildCommand": "example"},
            "orgId": "team_Example",
            "projectName": "webapp",
            "projectId": "prj_Example",
            "extra": "\u001b[31m"
        }"#;
        link_file(&root, text);
        std::fs::write(root.join(LINK_DIR).join("repo.json"), "{}").unwrap();
        std::fs::write(root.join("vercel.json"), "not JSON").unwrap();
        std::fs::write(root.join("vercel.ts"), "throw new Error()").unwrap();
        std::fs::write(root.join(".env"), "KEY=value").unwrap();
        // `bdm` makes its directory of the private directories.
        let data = tempfile::tempdir().unwrap();
        let base = data.path().canonicalize().unwrap().join("vercel");

        let fake = Fake::new(true, r#"{"deployments": []}"#, "");
        assert!(list(&fake, &root, &base, None).await.unwrap().is_empty());
        assert!(list(&fake, &root, &base, None).await.unwrap().is_empty());
        let calls = fake.calls.lock().unwrap().clone();
        let seen = fake.seen();
        assert_eq!(seen.len(), 2);
        let temp = std::env::temp_dir().canonicalize().unwrap();
        for (call, seen) in calls.iter().zip(&seen) {
            // Not the project root, and not below the project root.
            assert_eq!(call.dir, seen.dir);
            assert_ne!(seen.dir, root);
            assert!(!seen.dir.starts_with(&root), "{}", seen.dir.display());
            // In the directory of `bdm`, not in the temporary directory
            // of the system.
            assert_eq!(seen.dir.parent(), Some(base.as_path()));
            assert_ne!(seen.dir.parent(), Some(temp.as_path()));
            let name = seen.dir.file_name().unwrap().to_string_lossy();
            assert!(name.starts_with(PRIVATE_DIR_PREFIX), "{name}");
            // Only the user can read and write the directory and the file.
            assert_eq!(seen.mode, 0o700);
            assert_eq!(
                seen.files,
                [
                    (".vercel".to_owned(), 0o700),
                    (".vercel/project.json".to_owned(), 0o600)
                ]
            );
            // Only the checked values, from the serializer.
            assert_eq!(seen.link, PRIVATE_LINK_TEXT);
            // The directory does not stay after the call.
            assert!(!seen.dir.exists(), "{}", seen.dir.display());
        }
        // Each call has its own directory.
        assert_ne!(seen[0].dir, seen[1].dir);
        // Only the user can read and write the directory of `bdm`. It is
        // empty after the calls.
        assert_eq!(mode(&base), 0o700);
        assert_eq!(std::fs::read_dir(&base).unwrap().count(), 0);
        // The project root did not change.
        assert_eq!(std::fs::read_to_string(root.join(LINK_FILE)).unwrap(), text);

        // Each call reads the link file again. A link without a valid
        // project name gives a link file without the name.
        link_file(
            &root,
            r#"{"projectId": "prj_Other", "orgId": "user-1", "projectName": "web app"}"#,
        );
        list(&fake, &root, &base, None).await.unwrap();
        assert_eq!(
            fake.seen()[2].link,
            r#"{"projectId":"prj_Other","orgId":"user-1"}"#
        );
    }

    #[tokio::test]
    async fn the_private_directory_goes_away_after_a_command_that_failed() {
        for (success, stdout) in [(false, ""), (true, "not JSON"), (true, "{}")] {
            let fake = Fake::new(success, stdout, "Error: example\n");
            listed(&fake).await.unwrap_err();
            let seen = fake.seen();
            assert_eq!(seen.len(), 1);
            assert!(!seen[0].dir.exists(), "{stdout}");
        }
    }

    #[tokio::test]
    async fn a_project_root_without_a_valid_link_file_gives_an_error_and_no_call() {
        let dir = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let base = data.path().join("vercel");
        let fake = Fake::new(true, r#"{"deployments": []}"#, "");
        for text in [
            None,
            Some("not JSON"),
            Some(r#"{"projectId": "prj_NoCall/..", "orgId": "x"}"#),
        ] {
            if let Some(text) = text {
                link_file(dir.path(), text);
            }
            let err = list(&fake, dir.path(), &base, None).await.unwrap_err();
            assert!(matches!(err, VercelError::NoLink), "{text:?}: {err:?}");
            assert!(!is_unavailable(&err));
            assert_eq!(
                err.to_string(),
                "the project root has no valid link file `.vercel/project.json`"
            );
        }
        assert!(fake.calls.lock().unwrap().is_empty());
        // `bdm` made no directory.
        assert!(!base.exists());
    }

    /// Sets the time of the last change of `path` to `secs` seconds before
    /// now.
    fn set_age(path: &Path, secs: u64) {
        let time = std::time::SystemTime::now() - Duration::from_secs(secs);
        let file = std::fs::File::open(path).unwrap();
        file.set_modified(time).unwrap();
    }

    #[tokio::test]
    async fn a_call_removes_the_old_private_directories_and_keeps_the_new_ones() {
        let data = tempfile::tempdir().unwrap();
        let base = data.path().join("vercel");
        let outside = data.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("keep"), "").unwrap();
        let private = |name: &str| {
            let path = base.join(name);
            link_file(&path, PRIVATE_LINK_TEXT);
            path
        };
        // `bdm` stopped during the call of this directory, 2 hours ago.
        let old = private("call-old");
        std::os::unix::fs::symlink(&outside, old.join("link")).unwrap();
        set_age(&old, 2 * 60 * 60);
        // Another `bdm` can run the call of this directory now.
        let new = private("call-new");
        set_age(&new, 30 * 60);
        // Not private directories of `bdm`: another name, a file and a
        // symbolic link.
        let other = private("other");
        set_age(&other, 2 * 60 * 60);
        let file = base.join("call-file");
        std::fs::write(&file, "").unwrap();
        set_age(&file, 2 * 60 * 60);
        let link = base.join("call-link");
        std::os::unix::fs::symlink(&outside, &link).unwrap();

        let fake = Fake::new(true, r#"{"deployments": []}"#, "");
        list(&fake, project().path(), &base, None).await.unwrap();
        assert!(!old.exists());
        assert_eq!(Seen::of(&new).link, PRIVATE_LINK_TEXT);
        let kept = |paths: &[&Path]| {
            for path in paths {
                assert!(path.symlink_metadata().is_ok(), "{}", path.display());
            }
            // The removal did not follow a symbolic link.
            assert!(outside.join("keep").exists());
        };
        kept(&[&other, &file, &link]);
        let names = |dir: &Path| {
            let mut names: Vec<_> = std::fs::read_dir(dir)
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect();
            names.sort();
            names
        };
        assert_eq!(
            names(&base),
            ["call-file", "call-link", "call-new", "other"]
        );

        // Without an age limit, each private directory goes away. A file
        // and a symbolic link with the name of a private directory stay.
        remove_old_dirs(&base, Duration::ZERO);
        kept(&[&other, &file, &link]);
        assert_eq!(names(&base), ["call-file", "call-link", "other"]);
    }

    #[test]
    fn a_directory_that_bdm_cannot_use_gives_an_error() {
        let root = project();
        let outside = tempfile::tempdir().unwrap();
        let reason = |base: &Path| {
            let err = private_dir(root.path(), base).unwrap_err();
            assert!(!is_unavailable(&err));
            let text = err.to_string();
            match err {
                VercelError::PrivateDir { dir, reason } => {
                    assert_eq!(dir, base);
                    let start = format!(
                        "cannot make a private directory for the Vercel CLI in {}: ",
                        base.display()
                    );
                    assert_eq!(text, format!("{start}{reason}"));
                    reason
                }
                other => panic!("unexpected error {other:?}"),
            }
        };

        // A directory in the project root is not private: a repository
        // controls the project root.
        let inside = root.path().join("data");
        std::fs::create_dir(&inside).unwrap();
        let in_project = "the directory is in the project root. Set BDM_DATA_DIR to a directory \
                          outside the project";
        assert_eq!(reason(root.path()), in_project);
        assert_eq!(reason(&inside), in_project);
        // `bdm` does not make a missing directory in the project root.
        assert_eq!(reason(&inside.join("bdm").join("vercel")), in_project);
        // Also through a symbolic link.
        let link = outside.path().join("link");
        std::os::unix::fs::symlink(&inside, &link).unwrap();
        assert_eq!(reason(&link), in_project);
        assert_eq!(reason(&link.join("vercel")), in_project);
        assert_eq!(std::fs::read_dir(&inside).unwrap().count(), 0);

        // A file, and a directory below a file. The text has no random
        // name.
        let file = outside.path().join("file");
        std::fs::write(&file, "").unwrap();
        assert!(reason(&file).starts_with("File exists"));
        assert!(reason(&file.join("vercel")).starts_with("Not a directory"));

        // `bdm` makes a missing directory outside the project root. Only
        // the user can read and write it.
        let base = outside.path().join("data").join("vercel");
        let dir = private_dir(root.path(), &base).unwrap();
        assert_eq!(mode(&base), 0o700);
        let real = base.canonicalize().unwrap();
        assert_eq!(dir.path().parent(), Some(real.as_path()));
        assert_eq!(Seen::of(dir.path()).link, PRIVATE_LINK_TEXT);
        drop(dir);
        // A directory with another mode gets the mode 0700.
        std::fs::set_permissions(&base, Permissions::from_mode(0o755)).unwrap();
        drop(private_dir(root.path(), &base).unwrap());
        assert_eq!(mode(&base), 0o700);
        // No link file: no private directory.
        let unlinked = tempfile::tempdir().unwrap();
        let err = private_dir(unlinked.path(), &base).unwrap_err();
        assert!(matches!(err, VercelError::NoLink), "{err:?}");
        assert_eq!(std::fs::read_dir(&base).unwrap().count(), 0);
    }

    #[test]
    fn detect_reads_a_valid_link_file() {
        let dir = tempfile::tempdir().unwrap();
        link_file(dir.path(), LINK_TEXT);
        assert_eq!(
            detect(dir.path()),
            Some(VercelLink {
                project_id: "prj_Example".to_owned(),
                org_id: "team_Example".to_owned(),
                project_name: Some("webapp".to_owned()),
            })
        );

        // The project name is optional. Keys that `bdm` does not know stay
        // out. The id of a personal account has no prefix.
        let long = "a".repeat(ID_LIMIT);
        link_file(
            dir.path(),
            &format!(r#"{{"projectId": "{long}", "orgId": "Ab3_x-9", "settings": {{}}}}"#),
        );
        assert_eq!(
            detect(dir.path()),
            Some(VercelLink {
                project_id: long,
                org_id: "Ab3_x-9".to_owned(),
                project_name: None,
            })
        );
    }

    #[test]
    fn a_project_name_that_is_not_valid_gives_a_link_without_the_name() {
        let dir = tempfile::tempdir().unwrap();
        let name_of = |name: &str| {
            let text = format!(
                r#"{{"projectId": "prj_Example", "orgId": "team_Example", "projectName": {name}}}"#
            );
            link_file(dir.path(), &text);
            let link = detect(dir.path()).unwrap_or_else(|| panic!("{name}"));
            assert_eq!(link.project_id, "prj_Example");
            assert_eq!(link.org_id, "team_Example");
            link.project_name
        };
        let longest = "a".repeat(NAME_LIMIT);
        assert_eq!(
            name_of(r#""my.web_app-2""#).as_deref(),
            Some("my.web_app-2")
        );
        assert_eq!(name_of(&format!("\"{longest}\"")), Some(longest.clone()));
        for name in [
            "null",
            "7",
            "[\"webapp\"]",
            "\"\"",
            "\" webapp\"",
            "\"web app\"",
            "\"web/app\"",
            "\"web\\u001bapp\"",
            "\"web\\\"app\"",
            "\"wéb\"",
            &format!("\"{longest}a\""),
        ] {
            assert_eq!(name_of(name), None, "{name}");
        }
    }

    #[test]
    fn detect_gives_nothing_without_a_link_file() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(detect(dir.path()), None);
        // The directory `.vercel` without the file.
        std::fs::create_dir(dir.path().join(".vercel")).unwrap();
        assert_eq!(detect(dir.path()), None);
        assert_eq!(detect(&dir.path().join("missing")), None);
    }

    #[test]
    fn detect_gives_nothing_for_a_link_file_that_is_not_valid() {
        let dir = tempfile::tempdir().unwrap();
        for text in [
            "",
            "not JSON",
            "[]",
            r#"{"projectId": "prj_Example"}"#,
            r#"{"orgId": "team_Example"}"#,
            r#"{"projectId": "", "orgId": "team_Example"}"#,
            r#"{"projectId": "prj_Example", "orgId": " "}"#,
            r#"{"projectId": 1, "orgId": "team_Example"}"#,
        ] {
            link_file(dir.path(), text);
            assert_eq!(detect(dir.path()), None, "{text}");
        }
        // A file that is too long is cut, so it is not valid JSON.
        let long = format!(
            r#"{{"projectId": "prj_Example", "orgId": "team_Example", "projectName": "{}"}}"#,
            "a".repeat(LINK_FILE_LIMIT as usize)
        );
        link_file(dir.path(), &long);
        assert_eq!(detect(dir.path()), None);

        // A directory with the name of the link file.
        let other = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(other.path().join(LINK_FILE)).unwrap();
        assert_eq!(detect(other.path()), None);
    }

    #[test]
    fn detect_gives_nothing_for_an_id_that_is_not_valid() {
        let dir = tempfile::tempdir().unwrap();
        let too_long = "a".repeat(ID_LIMIT + 1);
        for id in [
            " prj_Example",
            "prj_Example ",
            "prj Example",
            "prj_Example\\n",
            "prj_\\u001bExample",
            "prj_\\u0000",
            "../prj_Example",
            "prj_Example/..",
            "prj_Example?teamId=team_Other",
            "prj_Example&x=1",
            "prj_Example#x",
            "prj%5FExample",
            "prj.Example",
            "prj_Exämple",
            "prj_Example\\\"",
            too_long.as_str(),
        ] {
            for text in [
                format!(r#"{{"projectId": "{id}", "orgId": "team_Example"}}"#),
                format!(r#"{{"projectId": "prj_Example", "orgId": "{id}"}}"#),
            ] {
                link_file(dir.path(), &text);
                assert_eq!(detect(dir.path()), None, "{text}");
            }
        }
    }
}

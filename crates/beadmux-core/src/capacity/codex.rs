//! The limits of Codex, from `account/rateLimits/read` of `codex app-server`
//! (<https://learn.chatgpt.com/docs/app-server>).
//!
//! The probe starts the app server without a project, asks `account/read` for
//! the type of the login, then asks for the limits, and stops the server. It
//! sends no prompt and changes no login. The answers have the email and the
//! id of the account. The code does not read these fields, and gives no part
//! of an answer to an error or to a log.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

use chrono::{DateTime, TimeDelta, Utc};
use rustix::process::{Pid, Signal, kill_process_group};
use serde::Deserialize;
use serde::de::{DeserializeOwned, IgnoredAny};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader, Take};
use tokio::process::{ChildStdin, ChildStdout, Command};

use super::cache::{self, CachedLimit, CachedWindow, Record, Sample};
use super::{Provider, Reason, Source, WindowKind, check_writable, reset_time};
use crate::agent::def::AgentRegistry;
use crate::agent::prompt::clean_line;
use crate::config::Config;
use crate::error::Result;
use crate::fsutil::{blocking, create_private_dir};
use crate::paths::Paths;

/// The shortest time between two probes, also after a failure.
pub const MIN_INTERVAL: TimeDelta = TimeDelta::seconds(60);
/// The time limit of one probe.
const PROBE_LIMIT: Duration = Duration::from_secs(20);
/// The time that the server gets to stop itself after the answer.
const GRACE: Duration = Duration::from_secs(2);
/// The largest output of one probe.
const MAX_OUTPUT: u64 = 1 << 20;
/// The longest wait for the probe of another process.
const LOCK_WAIT: Duration = Duration::from_secs(25);
const LOCK_POLL: Duration = Duration::from_millis(100);
/// The id of the one limit in the older form of the answer.
const LEGACY_ID: &str = "codex";
/// The most characters of the id and of the name of a limit.
const MAX_TEXT: usize = 64;

/// What [`refresh`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refresh {
    /// A probe ran. The cache has its sample or its problem.
    Done,
    /// The last probe is not older than [`MIN_INTERVAL`].
    Recent,
    /// The probe of another process did not end in time.
    Busy,
}

/// The program that the probe runs.
#[derive(Debug, Clone)]
struct Tool {
    command: String,
    args: Vec<String>,
}

/// Asks Codex for its limits, when the last read is old enough, and stores the
/// result. At most one process probes at a time. The program comes from the
/// agent definition or from `agents.codex.command` of the global
/// configuration. A project cannot set it.
///
/// An error means that `bdm` cannot write its data directory, for example in
/// a sandbox. No probe runs then, because its result would not be the limits
/// of the host. [`super::snapshot`] still works.
pub async fn refresh(
    paths: &Paths,
    agents: &AgentRegistry,
    config: &Config,
    now: DateTime<Utc>,
) -> Result<Refresh> {
    let id = Provider::Codex.id();
    let tool = agents.get(id).and_then(|def| {
        let capacity = def.capacity.as_ref()?;
        (capacity.source == Source::CodexAppServer).then(|| Tool {
            command: config
                .agent_config(id)
                .command
                .unwrap_or_else(|| def.command.clone()),
            args: capacity.args.clone(),
        })
    });
    refresh_with(paths, tool, now, PROBE_LIMIT, LOCK_WAIT).await
}

async fn refresh_with(
    paths: &Paths,
    tool: Option<Tool>,
    now: DateTime<Utc>,
    limit: Duration,
    lock_wait: Duration,
) -> Result<Refresh> {
    let start = Instant::now();
    check_writable(paths).await?;
    let time = move || now + TimeDelta::from_std(start.elapsed()).unwrap_or_default();
    if last_record(paths).await?.is_some_and(|r| recent(&r, now)) {
        return Ok(Refresh::Recent);
    }
    let lock = loop {
        let paths = paths.clone();
        let lock = blocking(move || cache::try_lock(&paths, Provider::Codex)).await?;
        if let Some(lock) = lock {
            break lock;
        }
        if start.elapsed() >= lock_wait {
            return Ok(Refresh::Busy);
        }
        tokio::time::sleep(LOCK_POLL).await;
    };
    // The process that held the lock can have the answer.
    let old = last_record(paths).await?.unwrap_or_default();
    if recent(&old, time()) {
        return Ok(Refresh::Recent);
    }
    let result = match tool {
        Some(tool) => {
            // An empty directory, so that no project configuration loads.
            let dir = paths.capacity_work_dir().join("empty");
            create_private_dir(&dir)?;
            probe(&tool, &dir, limit).await
        }
        None => Err(Reason::NoSource),
    };
    let now = time();
    let result = result.and_then(|answer| sample(answer, now));
    match &result {
        Ok(_) => tracing::debug!("codex gave its limits"),
        Err(reason) => tracing::debug!(%reason, "no limits of codex"),
    }
    let (sample, problem) = match result {
        Ok(sample) => (Some(sample), None),
        // The old limits belong to a login that Codex does not use now.
        Err(reason @ (Reason::NotLoggedIn | Reason::UnsupportedLogin)) => (None, Some(reason)),
        Err(reason) => (old.sample, Some(reason)),
    };
    let record = Record {
        checked_at: Some(now),
        problem,
        sample,
    };
    let paths = paths.clone();
    blocking(move || {
        let stored = cache::store(&paths, Provider::Codex, record);
        drop(lock);
        stored
    })
    .await?;
    Ok(Refresh::Done)
}

/// A file that is not readable counts as no record: the probe replaces it.
async fn last_record(paths: &Paths) -> Result<Option<Record>> {
    let paths = paths.clone();
    blocking(move || Ok(cache::load(&paths, Provider::Codex).ok().flatten())).await
}

/// A time in the future is not recent: the clock changed.
fn recent(record: &Record, now: DateTime<Utc>) -> bool {
    record
        .checked_at
        .is_some_and(|at| at <= now && now - at < MIN_INTERVAL)
}

/// Kills the process group of the server, also when the caller stops the
/// probe. The server can start other programs.
struct Group(Option<Pid>);

impl Drop for Group {
    fn drop(&mut self) {
        if let Some(group) = self.0 {
            let _ = kill_process_group(group, Signal::KILL);
        }
    }
}

async fn probe(
    tool: &Tool,
    dir: &Path,
    limit: Duration,
) -> std::result::Result<RateLimits, Reason> {
    let mut child = Command::new(&tool.command)
        .args(&tool.args)
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
        .map_err(|err| match err.kind() {
            std::io::ErrorKind::NotFound => Reason::ToolNotInstalled,
            _ => Reason::ToolError,
        })?;
    // The guard drops before `child`, so the process id is still valid.
    let group = Group(
        child
            .id()
            .and_then(|id| i32::try_from(id).ok())
            .and_then(Pid::from_raw),
    );
    let (Some(input), Some(output)) = (child.stdin.take(), child.stdout.take()) else {
        return Err(Reason::ToolError);
    };
    let mut server = Server {
        input,
        output: BufReader::new(output.take(MAX_OUTPUT)),
    };
    let answer = tokio::time::timeout(limit, server.read_limits())
        .await
        .unwrap_or(Err(Reason::TimedOut));
    if answer.is_ok() {
        // The server stops at the end of its input. The end of its output
        // shows that it did.
        let Server { input, mut output } = server;
        drop(input);
        let mut sink = tokio::io::sink();
        let rest = tokio::io::copy(&mut output, &mut sink);
        let _ = tokio::time::timeout(GRACE, rest).await;
    }
    drop(group);
    let _ = child.wait().await;
    answer
}

/// The connection to the app server: one JSON object on each line.
struct Server {
    input: ChildStdin,
    output: BufReader<Take<ChildStdout>>,
}

/// The fields that tell which message a line is.
#[derive(Deserialize)]
struct Envelope {
    id: Option<Value>,
    method: Option<IgnoredAny>,
    error: Option<IgnoredAny>,
}

#[derive(Deserialize)]
struct Answer<T> {
    result: T,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AccountRead {
    account: Option<Account>,
    #[serde(default)]
    requires_openai_auth: bool,
}

#[derive(Deserialize)]
struct Account {
    #[serde(rename = "type")]
    kind: String,
}

impl Server {
    async fn read_limits(&mut self) -> std::result::Result<RateLimits, Reason> {
        let client = json!({
            "name": "bdm",
            "title": "beadmux",
            "version": env!("CARGO_PKG_VERSION"),
        });
        let _: IgnoredAny = self
            .request(1, "initialize", json!({ "clientInfo": client }))
            .await?;
        self.send(&json!({ "method": "initialized" })).await?;
        let login: AccountRead = self
            .request(2, "account/read", json!({ "refreshToken": false }))
            .await?;
        match login.account {
            Some(account) if account.kind == "chatgpt" => {}
            None if login.requires_openai_auth => return Err(Reason::NotLoggedIn),
            _ => return Err(Reason::UnsupportedLogin),
        }
        // Not `supportsLunaReserve`: it lets the provider record an
        // experiment for the account.
        let params = json!({ "excludeResetCreditDetails": true });
        self.request(3, "account/rateLimits/read", params).await
    }

    async fn send(&mut self, message: &Value) -> std::result::Result<(), Reason> {
        let line = format!("{message}\n");
        let sent = self.input.write_all(line.as_bytes()).await;
        sent.map_err(|_| Reason::ToolError)
    }

    /// Sends a request and waits for its answer. Other messages go out.
    async fn request<T: DeserializeOwned>(
        &mut self,
        id: u64,
        method: &str,
        params: Value,
    ) -> std::result::Result<T, Reason> {
        self.send(&json!({ "id": id, "method": method, "params": params }))
            .await?;
        let mut line = Vec::new();
        loop {
            line.clear();
            let read = self.output.read_until(b'\n', &mut line).await;
            if read.map_err(|_| Reason::ToolError)? == 0 {
                return Err(match self.output.get_ref().limit() {
                    0 => Reason::Malformed,
                    _ => Reason::ToolError,
                });
            }
            let envelope: Envelope =
                serde_json::from_slice(&line).map_err(|_| Reason::Malformed)?;
            // A request of the server also has an id.
            if envelope.method.is_some() || envelope.id != Some(Value::from(id)) {
                continue;
            }
            if envelope.error.is_some() {
                return Err(Reason::ToolError);
            }
            return serde_json::from_slice::<Answer<T>>(&line)
                .map(|answer| answer.result)
                .map_err(|_| Reason::Malformed);
        }
    }
}

/// The answer of `account/rateLimits/read`, without the fields that the
/// capacity does not need.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RateLimits {
    /// The older form: one limit. It repeats a limit of the map.
    rate_limits: Limit,
    rate_limits_by_limit_id: Option<BTreeMap<String, Limit>>,
    ordinary_usage_allowed: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Limit {
    limit_id: Option<String>,
    limit_name: Option<String>,
    primary: Option<LimitWindow>,
    secondary: Option<LimitWindow>,
    individual_limit: Option<SpendLimit>,
    rate_limit_reached_type: Option<IgnoredAny>,
    spend_control_reached: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LimitWindow {
    used_percent: f64,
    window_duration_mins: Option<i64>,
    resets_at: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SpendLimit {
    limit: String,
    remaining_percent: f64,
    resets_at: i64,
}

fn sample(answer: RateLimits, now: DateTime<Utc>) -> std::result::Result<Sample, Reason> {
    let limits: Vec<(String, Limit)> = match answer.rate_limits_by_limit_id {
        Some(limits) => limits.into_iter().collect(),
        None => {
            let limit = answer.rate_limits;
            let id = limit.limit_id.clone();
            vec![(id.unwrap_or_else(|| LEGACY_ID.to_owned()), limit)]
        }
    };
    Ok(Sample {
        observed_at: Some(now),
        ordinary_usage_allowed: answer.ordinary_usage_allowed,
        limits: limits
            .into_iter()
            .map(|(id, limit)| cached(id, limit, now))
            .collect::<std::result::Result<_, _>>()?,
    })
}

fn cached(
    id: String,
    limit: Limit,
    now: DateTime<Utc>,
) -> std::result::Result<CachedLimit, Reason> {
    let is_id = !id.is_empty()
        && id.len() <= MAX_TEXT
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-.:".contains(&b));
    if !is_id {
        return Err(Reason::Malformed);
    }
    let mut windows = Vec::new();
    for (position, window) in [
        (WindowKind::Primary, limit.primary),
        (WindowKind::Secondary, limit.secondary),
    ] {
        let Some(window) = window else { continue };
        if window.used_percent < 0.0 {
            return Err(Reason::Malformed);
        }
        let duration_minutes = window
            .window_duration_mins
            .and_then(|minutes| u64::try_from(minutes).ok())
            .filter(|minutes| *minutes > 0);
        // A login can have only a weekly window, and it is then the primary
        // one.
        let kind = match duration_minutes {
            Some(300) => WindowKind::FiveHour,
            Some(10_080) => WindowKind::SevenDay,
            _ => position,
        };
        // Each kind is there one time, because its name is a path.
        let is_used = windows.iter().any(|w: &CachedWindow| w.kind == kind);
        let kind = if is_used { position } else { kind };
        windows.push(CachedWindow {
            kind,
            observed_at: now,
            undated: false,
            used_percent: window.used_percent,
            duration_minutes,
            resets_at: window.resets_at.and_then(|time| reset_time(time, now)),
        });
    }
    if let Some(spend) = limit.individual_limit.filter(|s| s.limit != "unlimited") {
        windows.push(CachedWindow {
            kind: WindowKind::Spend,
            observed_at: now,
            undated: false,
            used_percent: (100.0 - spend.remaining_percent).max(0.0),
            duration_minutes: None,
            resets_at: reset_time(spend.resets_at, now),
        });
    }
    let name = limit.limit_name.as_deref().map(clean_line);
    let name: String = name
        .unwrap_or_default()
        .trim()
        .chars()
        .take(MAX_TEXT)
        .collect();
    Ok(CachedLimit {
        name: if name.is_empty() { id.clone() } else { name },
        id,
        reached: limit.rate_limit_reached_type.is_some()
            || limit.spend_control_reached == Some(true),
        windows,
    })
}

#[cfg(test)]
mod tests;

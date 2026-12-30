//! The capacity of the agent providers: how much of each usage limit is used,
//! and when it resets (ARCHITECTURE 8.35).
//!
//! | Part | Content |
//! | --- | --- |
//! | [`claude`] | The status line input of Claude Code: parse, and the rule for a new observation. |
//! | [`status_line`] | The setting that makes Claude Code run `bdm status-line`. |
//! | [`codex`] | The answer of `codex app-server`: parse, and the bounded probe. |
//! | `cache` | The files. |
//! | `report` | The snapshot with the agents that work now. |
//!
//! [`snapshot`] only reads the cache, so it also works where no provider and
//! no login is available. [`refresh`] asks Codex. Nothing asks Claude Code:
//! its sessions record their own samples.
//!
//! The cache has no account data. A [`Reason`] is a fixed text of `bdm`,
//! never a text of a provider. The functions get the time as a parameter.

pub(crate) mod cache;
pub mod claude;
pub mod codex;
mod report;
pub mod status_line;

use std::fmt;

use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize, Serializer};

use crate::error::Result as CoreResult;
use crate::fsutil::blocking;
use crate::paths::Paths;
use crate::resources::{time_text, utc_seconds};
use cache::{CachedLimit, CachedWindow, Record, Sample};
pub use codex::{Refresh, refresh};
pub use report::{Report, WorkerCount, Workers};

/// The version of the JSON form. A new field does not change it. A removed
/// field or a new meaning does.
pub const VERSION: u32 = 1;

/// After this time without a new observation, a value is
/// [`WindowState::Stale`].
pub const STALE_AFTER: TimeDelta = TimeDelta::minutes(15);

/// A sample from a time that is later than now by more than this is stale: the
/// clock changed.
const CLOCK_SKEW: TimeDelta = TimeDelta::minutes(1);

/// A provider with a source of its limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    Claude,
    Codex,
}

impl Provider {
    pub const ALL: [Provider; 2] = [Provider::Claude, Provider::Codex];

    /// The id of the agent definition of the provider. Another definition,
    /// also with the same program, can use another account, so its sessions
    /// give no samples.
    pub fn id(self) -> &'static str {
        match self {
            Provider::Claude => "claude",
            Provider::Codex => "codex",
        }
    }
}

/// How `bdm` gets the limits of an agent (`capacity.source` of an agent
/// definition).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Source {
    /// The JSON that Claude Code gives to its status line command.
    ClaudeStatusLine,
    /// `account/rateLimits/read` of the Codex app server.
    CodexAppServer,
}

/// Why a value is not known.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    /// The agent definition has no `[capacity]` source.
    NoSource,
    ToolNotInstalled,
    NotLoggedIn,
    /// The login has no usage limits, for example an API key.
    UnsupportedLogin,
    NoData,
    /// The provider gave limits, but not this window.
    WindowMissing,
    /// The window reset after the last observation.
    WindowReset,
    /// The provider gave the value, but not the time of its observation.
    UnknownAge,
    /// The provider did not give this field.
    NotGiven,
    TimedOut,
    Malformed,
    ToolError,
    CacheUnreadable,
    /// The agents that work: the directory has no beads workspace.
    NoProject,
    /// The agents that work: tmux does not work.
    NoTmux,
    /// The agents that work: the process cannot write the data directory, so
    /// it cannot take the lock of the count.
    NoAccess,
    /// The agents that work: another error of the count.
    CountFailed,
}

impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NoSource => "the agent definition has no source of the limits",
            Self::ToolNotInstalled => "the agent program is not installed",
            Self::NotLoggedIn => "the agent is not logged in",
            Self::UnsupportedLogin => "this login gives no usage limits",
            Self::NoData => "no agent gave its limits yet",
            Self::WindowMissing => "the provider did not give this window",
            Self::WindowReset => "the window reset, and there is no newer observation",
            Self::UnknownAge => "the agent gave a value that can be old, without its time",
            Self::NotGiven => "the provider did not give the value",
            Self::TimedOut => "the agent program did not answer in time",
            Self::Malformed => "bdm cannot read the answer of the agent program",
            Self::ToolError => "the agent program failed",
            Self::CacheUnreadable => "bdm cannot read its stored limits",
            Self::NoProject => "bdm found no beads workspace here",
            Self::NoTmux => "tmux does not work",
            Self::NoAccess => {
                "bdm cannot write its data directory here, for example in the sandbox of an agent"
            }
            Self::CountFailed => "bdm cannot count the agents",
        })
    }
}

/// The name of a usage window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowKind {
    FiveHour,
    SevenDay,
    /// Codex: the first window of a limit, when its length has no name here.
    /// The position tells nothing about the length: `duration_minutes` has it.
    Primary,
    /// Codex: the same for the second window.
    Secondary,
    /// The spend limit of an organization.
    Spend,
}

impl WindowKind {
    pub fn id(self) -> &'static str {
        match self {
            Self::FiveHour => "five_hour",
            Self::SevenDay => "seven_day",
            Self::Primary => "primary",
            Self::Secondary => "secondary",
            Self::Spend => "spend",
        }
    }
}

/// How good the values of a window are.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowState {
    /// The observation is not older than [`STALE_AFTER`].
    Current,
    /// The values are the last good ones, but they are old.
    Stale,
    /// The age of the values is not known, and they can be old. There is no
    /// value with a time. This is never a fresh value.
    Undated,
    /// The window reset after the observation, so its use is not known. This
    /// does not mean that capacity is available.
    Reset,
    /// Claude Code did not give the window. Its use is not known.
    Missing,
}

/// The limits of all providers at one time.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Snapshot {
    pub version: u32,
    #[serde(serialize_with = "utc_seconds")]
    pub sampled_at: DateTime<Utc>,
    pub providers: Vec<ProviderCapacity>,
}

impl Snapshot {
    pub fn provider(&self, provider: Provider) -> Option<&ProviderCapacity> {
        self.providers.iter().find(|p| p.provider == provider)
    }
}

/// The limits of one provider. The providers do not depend on each other.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProviderCapacity {
    pub provider: Provider,
    /// The time of the last read, also when it failed.
    #[serde(serialize_with = "optional_utc_seconds")]
    pub checked_at: Option<DateTime<Utc>>,
    /// Why the last read gave no sample. `None`: it gave one. An older sample
    /// can still be in `sample`.
    pub problem: Option<Problem>,
    /// The last good sample.
    pub sample: Option<Observed>,
    /// Each unknown value with its reason.
    pub unavailable: Vec<Unavailable>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Problem {
    pub code: Reason,
    #[serde(serialize_with = "as_text")]
    pub reason: Reason,
}

impl From<Reason> for Problem {
    fn from(reason: Reason) -> Self {
        Self {
            code: reason,
            reason,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Unavailable {
    /// The path of the field, for example `limits[codex].primary.used_percent`.
    pub metric: String,
    #[serde(flatten)]
    pub why: Problem,
}

/// A good sample of one provider.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Observed {
    /// `None` when all windows are [`WindowState::Undated`].
    #[serde(serialize_with = "optional_utc_seconds")]
    pub observed_at: Option<DateTime<Utc>>,
    pub age_seconds: Option<u64>,
    /// Whether the provider permits the use that the plan includes. `false`
    /// stays until a new sample: a reset time does not change it.
    pub ordinary_usage_allowed: Option<bool>,
    pub limits: Vec<LimitGroup>,
}

/// One usage limit. Models with the same provider and the same `id` share it,
/// so nobody can add their capacity.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LimitGroup {
    pub id: String,
    /// The display name. The id, when the provider gives no name.
    pub name: String,
    /// The provider said that this limit is reached. `false`: it did not say
    /// so.
    pub reported_reached: bool,
    /// By the last sample, nothing is left: `reported_reached`, or a window
    /// with all of its use. `false` does not mean that capacity is available.
    pub exhausted: bool,
    /// For Codex, only the windows in its answer. Nothing is known about
    /// another window: this is no error, and no free capacity.
    pub windows: Vec<Window>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Window {
    pub kind: WindowKind,
    pub state: WindowState,
    /// `None` after a reset. A spend limit can be above 100.
    pub used_percent: Option<f64>,
    /// 100 less `used_percent`, and not below 0. As good as `used_percent`:
    /// look at `state`.
    pub remaining_percent: Option<f64>,
    pub duration_minutes: Option<u64>,
    /// In the past for [`WindowState::Reset`].
    #[serde(serialize_with = "optional_utc_seconds")]
    pub resets_at: Option<DateTime<Utc>>,
    /// Can be older than the sample: Claude Code does not give each window
    /// each time. `None` for a value without a time.
    #[serde(serialize_with = "optional_utc_seconds")]
    pub observed_at: Option<DateTime<Utc>>,
    pub age_seconds: Option<u64>,
}

impl Window {
    /// The last value says that nothing is left. Not known after a reset.
    pub fn exhausted(&self) -> bool {
        self.used_percent.is_some_and(|used| used >= 100.0)
    }

    /// The name for the operator, for example `5-hour window`.
    pub fn name(&self) -> String {
        let length = |minutes: u64| match minutes {
            m if m > 0 && m % 1440 == 0 => format!("{}-day window", m / 1440),
            m if m > 0 && m % 60 == 0 => format!("{}-hour window", m / 60),
            m => format!("{m}-minute window"),
        };
        match (self.kind, self.duration_minutes) {
            (WindowKind::FiveHour, _) => length(300),
            (WindowKind::SevenDay, _) => length(10080),
            (WindowKind::Spend, _) => "spend limit".to_owned(),
            (_, Some(minutes)) => length(minutes),
            (WindowKind::Primary, None) => "primary window".to_owned(),
            (WindowKind::Secondary, None) => "secondary window".to_owned(),
        }
    }
}

/// A remaining part with one decimal. It goes down, so the text never shows too
/// much capacity.
pub fn left_text(percent: f64) -> String {
    // The margin keeps 23.4 from 23.399999999999999.
    format!("{}%", (percent * 10.0 + 1e-6).floor() / 10.0)
}

/// Fails when this process cannot store limits, for example in the sandbox of
/// an agent. Then [`refresh`] cannot work, and nobody can count the agents
/// ([`crate::slots`]): use only [`snapshot`].
pub async fn check_writable(paths: &Paths) -> CoreResult<()> {
    let paths = paths.clone();
    blocking(move || cache::check_writable(&paths)).await
}

/// The stored limits of all providers at the time `now`. It starts no program
/// and takes no lock.
pub fn snapshot(paths: &Paths, now: DateTime<Utc>) -> Snapshot {
    Snapshot {
        version: VERSION,
        sampled_at: now,
        providers: Provider::ALL
            .into_iter()
            .map(|provider| view(provider, cache::load(paths, provider), now))
            .collect(),
    }
}

/// `record`: `Ok(None)` when no file exists, `Err` when it is not readable.
fn view(
    provider: Provider,
    record: Result<Option<Record>, Reason>,
    now: DateTime<Utc>,
) -> ProviderCapacity {
    let (record, no_record) = match record {
        Ok(Some(record)) => (record, Reason::NoData),
        Ok(None) => (Record::default(), Reason::NoData),
        Err(reason) => (
            Record {
                problem: Some(reason),
                ..Record::default()
            },
            reason,
        ),
    };
    let mut missing = Missing(Vec::new());
    if record.checked_at.is_none() {
        missing.add("checked_at", no_record);
    }
    let sample = record
        .sample
        .map(|sample| observed(provider, sample, now, &mut missing));
    if sample.is_none() {
        missing.add("sample", record.problem.unwrap_or(no_record));
    }
    ProviderCapacity {
        provider,
        checked_at: record.checked_at,
        problem: record.problem.map(Problem::from),
        sample,
        unavailable: missing.0,
    }
}

struct Missing(Vec<Unavailable>);

impl Missing {
    fn add(&mut self, metric: impl Into<String>, reason: Reason) {
        self.0.push(Unavailable {
            metric: metric.into(),
            why: reason.into(),
        });
    }
}

fn observed(
    provider: Provider,
    sample: Sample,
    now: DateTime<Utc>,
    missing: &mut Missing,
) -> Observed {
    if sample.ordinary_usage_allowed.is_none() {
        missing.add("sample.ordinary_usage_allowed", Reason::NotGiven);
    }
    if sample.limits.is_empty() {
        missing.add("sample.limits", Reason::NotGiven);
    }
    if sample.observed_at.is_none() {
        missing.add("sample.observed_at", Reason::UnknownAge);
        missing.add("sample.age_seconds", Reason::UnknownAge);
    }
    Observed {
        observed_at: sample.observed_at,
        age_seconds: sample.observed_at.map(|time| age(time, now)),
        ordinary_usage_allowed: sample.ordinary_usage_allowed,
        limits: sample
            .limits
            .into_iter()
            .map(|limit| group(provider, limit, now, missing))
            .collect(),
    }
}

fn group(
    provider: Provider,
    limit: CachedLimit,
    now: DateTime<Utc>,
    missing: &mut Missing,
) -> LimitGroup {
    let has = |kind| limit.windows.iter().any(|window| window.kind == kind);
    let expected: &[WindowKind] = match provider {
        // A gateway has only a spend limit.
        Provider::Claude if limit.windows.len() == 1 && has(WindowKind::Spend) => &[],
        Provider::Claude => &[WindowKind::FiveHour, WindowKind::SevenDay],
        // The answer is complete, and the windows depend on the login.
        Provider::Codex => &[],
    };
    if limit.windows.is_empty() && expected.is_empty() {
        missing.add(format!("limits[{}].windows", limit.id), Reason::NotGiven);
    }
    let absent: Vec<_> = expected
        .iter()
        .copied()
        .filter(|kind| !has(*kind))
        .collect();
    let mut windows: Vec<Window> = limit
        .windows
        .iter()
        .map(|cached| {
            let path = format!("limits[{}].{}", limit.id, cached.kind.id());
            window(cached, now, &path, missing)
        })
        .collect();
    for kind in absent {
        missing.add(
            format!("limits[{}].{}", limit.id, kind.id()),
            Reason::WindowMissing,
        );
        windows.push(Window {
            kind,
            state: WindowState::Missing,
            used_percent: None,
            remaining_percent: None,
            duration_minutes: None,
            resets_at: None,
            observed_at: None,
            age_seconds: None,
        });
    }
    LimitGroup {
        id: limit.id,
        name: limit.name,
        reported_reached: limit.reached,
        exhausted: limit.reached || windows.iter().any(Window::exhausted),
        windows,
    }
}

fn window(cached: &CachedWindow, now: DateTime<Utc>, path: &str, missing: &mut Missing) -> Window {
    let state = if cached.ended(now) {
        WindowState::Reset
    } else if cached.undated {
        WindowState::Undated
    } else if now - cached.observed_at > STALE_AFTER || cached.observed_at - now > CLOCK_SKEW {
        WindowState::Stale
    } else {
        WindowState::Current
    };
    if state == WindowState::Reset {
        missing.add(format!("{path}.used_percent"), Reason::WindowReset);
        missing.add(format!("{path}.remaining_percent"), Reason::WindowReset);
    }
    if cached.duration_minutes.is_none() {
        missing.add(format!("{path}.duration_minutes"), Reason::NotGiven);
    }
    if cached.resets_at.is_none() {
        missing.add(format!("{path}.resets_at"), Reason::NotGiven);
    }
    let observed_at = (!cached.undated).then_some(cached.observed_at);
    if observed_at.is_none() {
        missing.add(format!("{path}.observed_at"), Reason::UnknownAge);
        missing.add(format!("{path}.age_seconds"), Reason::UnknownAge);
    }
    let used_percent = (state != WindowState::Reset).then_some(cached.used_percent);
    Window {
        kind: cached.kind,
        state,
        used_percent,
        remaining_percent: used_percent.map(remaining),
        duration_minutes: cached.duration_minutes,
        resets_at: cached.resets_at,
        observed_at,
        age_seconds: observed_at.map(|time| age(time, now)),
    }
}

/// Rounded, so that 100 - 99.7 gives 0.3.
fn remaining(used: f64) -> f64 {
    ((100.0 - used).max(0.0) * 1e6).round() / 1e6
}

fn age(from: DateTime<Utc>, now: DateTime<Utc>) -> u64 {
    (now - from).num_seconds().try_into().unwrap_or(0)
}

/// The time of a reset from Unix seconds. `None` for a value that is not a
/// possible reset time, for example milliseconds.
fn reset_time(seconds: i64, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    DateTime::from_timestamp(seconds, 0)
        .filter(|time| seconds > 0 && *time < now + TimeDelta::days(400))
}

fn as_text<S: Serializer>(reason: &Reason, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_str(reason)
}

fn optional_utc_seconds<S: Serializer>(
    time: &Option<DateTime<Utc>>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    time.as_ref().map(time_text).serialize(serializer)
}

#[cfg(test)]
mod tests;

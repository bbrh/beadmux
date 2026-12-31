//! The usage limits of the agent providers, from the reply of
//! `bdm capacity --json` (docs/capacity.md) of each machine, and one view of
//! the machines that share an account.
//!
//! A guest measures the ages with its own clock. The bridge uses only the
//! differences to `sampled_at` of the same reply, so a wrong clock in a guest
//! does not change which value is the latest.

use std::collections::BTreeMap;
use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use serde::Deserialize;

use crate::config::{AccountName, Machine, Provider};
use crate::summary::InvalidReply;

/// The version of the JSON form that the bridge knows.
const VERSION: u32 = 1;

/// The age after which a value is stale, as in `bdm capacity`. A value also
/// gets old between two checks and while a machine does not answer.
pub const STALE_AFTER: Duration = Duration::from_secs(15 * 60);

/// Two reset times of one window can differ by this much, because a provider
/// can give the time until the reset in rounded form.
const RESET_TOLERANCE: TimeDelta = TimeDelta::minutes(5);

/// An older value of one window can be larger by this much, because a provider
/// can round it.
const USED_TOLERANCE: f64 = 1.0;

/// The reply of one machine. All other fields stay in the reply.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Capacity {
    version: u32,
    sampled_at: DateTime<Utc>,
    providers: Vec<ProviderReply>,
    workers: Option<Workers>,
    #[serde(default)]
    unavailable: Vec<Unavailable>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
struct ProviderReply {
    provider: String,
    problem: Option<Problem>,
    sample: Option<Sample>,
    #[serde(default)]
    unavailable: Vec<Unavailable>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
struct Problem {
    code: Reason,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
struct Unavailable {
    metric: String,
    code: Reason,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
struct Sample {
    observed_at: Option<DateTime<Utc>>,
    age_seconds: Option<u64>,
    ordinary_usage_allowed: Option<bool>,
    limits: Vec<Limit>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
struct Limit {
    id: String,
    name: String,
    reported_reached: bool,
    windows: Vec<Window>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
struct Window {
    kind: String,
    state: WindowState,
    used_percent: Option<f64>,
    duration_minutes: Option<u64>,
    resets_at: Option<DateTime<Utc>>,
    observed_at: Option<DateTime<Utc>>,
    age_seconds: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
struct Workers {
    machine: WorkerCount,
}

/// The agent sessions of all projects of a machine that work now, without the
/// project sessions.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct WorkerCount {
    pub used: u64,
    /// The starts whose agent is not known yet.
    pub starting: u64,
    /// The other sessions by the id of their agent, which is text of the
    /// guest.
    pub by_agent: BTreeMap<String, u64>,
}

/// How good the value of a window is. docs/capacity.md gives the meaning.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowState {
    Current,
    Stale,
    /// The value has no time and can be old.
    Undated,
    /// The use since the reset is not known.
    Reset,
    Missing,
    /// A state that this version of the bridge does not know.
    #[serde(other)]
    Unknown,
}

/// Why a guest does not know a value. The text is that of the bridge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, thiserror::Error)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    #[error("no agent gave its limits yet")]
    NoData,
    #[error("the agent definition has no source of the limits")]
    NoSource,
    #[error("the agent is not logged in")]
    NotLoggedIn,
    #[error("the login gives no usage limits")]
    UnsupportedLogin,
    #[error("the agent program is not installed")]
    ToolNotInstalled,
    #[error("the agent program did not answer in time")]
    TimedOut,
    #[error("the agent program failed")]
    ToolError,
    #[error("bdm cannot read the answer of the agent program")]
    Malformed,
    #[error("bdm cannot read its stored limits")]
    CacheUnreadable,
    #[error("no beads workspace in the directory of the target")]
    NoProject,
    #[error("tmux does not work")]
    NoTmux,
    #[error("bdm cannot write its data directory")]
    NoAccess,
    #[error("bdm cannot count the agents")]
    CountFailed,
    #[error("the reason is not known")]
    #[serde(other)]
    Unknown,
}

impl Capacity {
    /// Reads `reply`, the output of `bdm capacity --json`.
    pub fn parse(reply: &[u8]) -> Result<Self, InvalidReply> {
        serde_json::from_slice(reply)
            .ok()
            .filter(|capacity: &Self| capacity.version == VERSION)
            .ok_or(InvalidReply::Capacity)
    }

    /// The agents that work, or the reason why the guest cannot count them.
    pub fn workers(&self) -> Result<&WorkerCount, Reason> {
        match &self.workers {
            Some(workers) => Ok(&workers.machine),
            None => Err(reason_of(&self.unavailable, "workers")),
        }
    }

    fn provider(&self, provider: Provider) -> Option<&ProviderReply> {
        let mut replies = self.providers.iter();
        replies.find(|reply| reply.provider == provider.id())
    }

    /// The guest has the login of `provider`, as far as the last read tells.
    pub fn can_ask(&self, provider: Provider) -> bool {
        !matches!(
            self.problem(provider),
            Some(
                Reason::NoSource
                    | Reason::NotLoggedIn
                    | Reason::UnsupportedLogin
                    | Reason::ToolNotInstalled
            )
        )
    }

    /// The guest has values of `provider`, perhaps old ones.
    pub fn has_sample(&self, provider: Provider) -> bool {
        let reply = self.provider(provider);
        reply.is_some_and(|reply| reply.sample.is_some())
    }

    /// Why the last read of `provider` in the guest gave no new values.
    pub fn problem(&self, provider: Provider) -> Option<Reason> {
        let Some(reply) = self.provider(provider) else {
            return Some(Reason::Unknown);
        };
        match (&reply.problem, &reply.sample) {
            (Some(problem), _) => Some(problem.code),
            (None, None) => Some(reason_of(&reply.unavailable, "sample")),
            (None, Some(_)) => None,
        }
    }
}

fn reason_of(unavailable: &[Unavailable], metric: &str) -> Reason {
    let mut found = unavailable.iter().filter(|value| value.metric == metric);
    found.next().map_or(Reason::Unknown, |value| value.code)
}

/// One provider account: the machines that the operator put into it, or one
/// machine without an account in the configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account<'a> {
    pub provider: Provider,
    /// `None`: nobody knows whether another machine has the same account.
    pub name: Option<&'a AccountName>,
    /// The indexes of the machines.
    pub machines: Vec<usize>,
}

/// The accounts of `provider`, in the order of their first machine. Only the
/// configuration puts two machines into one account: equal values prove
/// nothing.
pub fn accounts<'a>(
    provider: Provider,
    names: impl Iterator<Item = Option<&'a AccountName>>,
) -> Vec<Account<'a>> {
    let mut accounts: Vec<Account<'a>> = Vec::new();
    for (index, name) in names.enumerate() {
        let known = accounts
            .iter_mut()
            .find(|account| name.is_some() && account.name == name);
        match known {
            Some(account) => account.machines.push(index),
            None => accounts.push(Account {
                provider,
                name,
                machines: vec![index],
            }),
        }
    }
    accounts
}

/// The last good reply of one machine of an account.
#[derive(Debug, Clone, Copy)]
pub struct Source<'a> {
    pub machine: &'a Machine,
    pub capacity: &'a Capacity,
    /// The time since the reply.
    pub since: Duration,
}

/// The limits of one account.
#[derive(Debug, Clone, PartialEq)]
pub struct Shared<'a> {
    /// The provider permits no more use of the plan.
    pub refused: Option<Said>,
    /// One machine or more has a sample.
    pub has_sample: bool,
    pub limits: Vec<SharedLimit<'a>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SharedLimit<'a> {
    /// Text of the guest.
    pub id: &'a str,
    /// Text of the guest.
    pub name: &'a str,
    /// The provider said that this limit is reached.
    pub reached: Option<Said>,
    pub windows: Vec<SharedWindow<'a>>,
}

/// A statement of the provider in the latest sample. It has no end time, so an
/// old one can be wrong after a reset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Said {
    pub at: Option<DateTime<Utc>>,
    pub is_fresh: bool,
}

/// One window of an account. Its values are those of one machine, and never a
/// sum or an average.
#[derive(Debug, Clone, PartialEq)]
pub struct SharedWindow<'a> {
    pub value: Value<'a>,
    /// The other values that cannot be of the same account and window, when
    /// `value` is right.
    pub conflicts: Vec<Value<'a>>,
}

/// The value of a window from one machine, at the time of the merge.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Value<'a> {
    pub machine: &'a Machine,
    pub state: WindowState,
    pub used_percent: Option<f64>,
    pub resets_at: Option<DateTime<Utc>>,
    /// The time of the value, by the clock of the guest. `None` when it is
    /// not known.
    pub observed_at: Option<DateTime<Utc>>,
    age: Option<Duration>,
    kind: &'a str,
    duration_minutes: Option<u64>,
    /// The time until the reset. It does not depend on the clock of the guest.
    resets_in: Option<TimeDelta>,
}

impl Shared<'_> {
    /// Nothing is left of the plan or of a limit, by the latest values.
    pub fn is_exhausted(&self) -> bool {
        self.refused.is_some_and(|said| said.is_fresh)
            || self.limits.iter().any(SharedLimit::is_exhausted)
    }
}

impl SharedLimit<'_> {
    fn is_exhausted(&self) -> bool {
        self.reached.is_some_and(|said| said.is_fresh)
            || self.windows.iter().any(|w| w.value.is_exhausted())
    }
}

/// Merges the replies of the machines of one account. For each window, the
/// latest value with a known age wins.
pub fn merge<'a>(provider: Provider, sources: &[Source<'a>]) -> Shared<'a> {
    let mut samples: Vec<(Source<'a>, &'a Sample)> = sources
        .iter()
        .filter_map(|source| {
            let reply = source.capacity.provider(provider)?;
            Some((*source, reply.sample.as_ref()?))
        })
        .collect();
    // The latest first, and those without an age last.
    samples.sort_by_key(|(source, sample)| {
        let age = age(sample.age_seconds, source.since);
        age.unwrap_or(Duration::MAX)
    });
    let said = |(source, sample): &(Source<'a>, &'a Sample)| Said {
        at: sample.observed_at,
        is_fresh: age(sample.age_seconds, source.since).is_some_and(|age| age <= STALE_AFTER),
    };
    let allowed = samples
        .iter()
        .find(|(_, sample)| sample.ordinary_usage_allowed.is_some());
    let refused = allowed.filter(|(_, sample)| sample.ordinary_usage_allowed == Some(false));

    let mut limits: Vec<SharedLimit<'a>> = Vec::new();
    for entry in &samples {
        for limit in &entry.1.limits {
            // The first sample with a limit is the latest one.
            if !limits.iter().any(|known| known.id == limit.id) {
                limits.push(SharedLimit {
                    id: &limit.id,
                    name: &limit.name,
                    reached: limit.reported_reached.then(|| said(entry)),
                    windows: windows(&samples, &limit.id),
                });
            }
        }
    }
    Shared {
        refused: refused.map(said),
        has_sample: !samples.is_empty(),
        limits,
    }
}

fn windows<'a>(samples: &[(Source<'a>, &'a Sample)], id: &str) -> Vec<SharedWindow<'a>> {
    let mut groups: Vec<Vec<Value<'a>>> = Vec::new();
    for (source, sample) in samples {
        let limits = sample.limits.iter().filter(|limit| limit.id == id);
        for window in limits.flat_map(|limit| &limit.windows) {
            let value = Value::new(*source, window);
            match groups.iter_mut().find(|g| g[0].key() == value.key()) {
                Some(group) => group.push(value),
                None => groups.push(vec![value]),
            }
        }
    }
    groups.into_iter().filter_map(SharedWindow::new).collect()
}

impl<'a> SharedWindow<'a> {
    /// `None` without a value.
    fn new(mut values: Vec<Value<'a>>) -> Option<Self> {
        values.sort_by(|a, b| {
            let used = |value: &Value<'_>| value.used_percent.unwrap_or(0.0);
            a.rank()
                .cmp(&b.rank())
                // Nobody knows which one is later: show the least capacity.
                .then_with(|| used(b).total_cmp(&used(a)))
        });
        let mut values = values.into_iter();
        let value = values.next()?;
        Some(Self {
            conflicts: values.filter(|other| value.contradicts(other)).collect(),
            value,
        })
    }
}

impl<'a> Value<'a> {
    fn new(source: Source<'a>, window: &'a Window) -> Self {
        let resets_in = window.resets_at.map(|at| {
            let since = TimeDelta::from_std(source.since).unwrap_or(TimeDelta::MAX);
            (at - source.capacity.sampled_at)
                .checked_sub(&since)
                .unwrap_or(TimeDelta::MIN)
        });
        let old = age(window.age_seconds, source.since);
        let is_over = resets_in.is_some_and(|time| time <= TimeDelta::zero());
        let state = match window.state {
            WindowState::Current | WindowState::Stale | WindowState::Undated if is_over => {
                WindowState::Reset
            }
            WindowState::Current | WindowState::Stale => match old {
                // The clock of the guest went back: the age is wrong.
                Some(old) if window.state == WindowState::Stale && old <= STALE_AFTER => {
                    WindowState::Undated
                }
                Some(old) if old > STALE_AFTER => WindowState::Stale,
                Some(_) => WindowState::Current,
                None => WindowState::Undated,
            },
            state => state,
        };
        let is_known = matches!(
            state,
            WindowState::Current | WindowState::Stale | WindowState::Undated
        );
        Self {
            machine: source.machine,
            state,
            used_percent: window.used_percent.filter(|_| is_known),
            resets_at: window.resets_at,
            observed_at: window.observed_at.filter(|_| state != WindowState::Undated),
            age: old.filter(|_| state != WindowState::Undated),
            kind: &window.kind,
            duration_minutes: window.duration_minutes,
            resets_in,
        }
    }

    /// The same key for the same window of an account. A window without a
    /// name in `bdm` can have a different length in a different plan.
    fn key(&self) -> (&'a str, Option<u64>) {
        let has_name = matches!(self.kind, "five_hour" | "seven_day" | "spend");
        let length = self.duration_minutes.filter(|_| !has_name);
        (self.kind, length)
    }

    /// The best value has the lowest rank: the latest with a known age, then
    /// one without an age, then none.
    fn rank(&self) -> (u8, Duration) {
        match (self.state, self.age) {
            (WindowState::Current | WindowState::Stale | WindowState::Reset, Some(age)) => (0, age),
            (WindowState::Undated, _) => (1, Duration::ZERO),
            (WindowState::Reset, None) => (2, Duration::ZERO),
            _ => (3, Duration::ZERO),
        }
    }

    pub fn is_exhausted(&self) -> bool {
        self.used_percent.is_some_and(|used| used >= 100.0)
    }

    /// `other` cannot be an earlier value of the same window: it resets at a
    /// different time, or it shows more use.
    fn contradicts(&self, other: &Self) -> bool {
        let Some(other_used) = other.used_percent else {
            // A window that reset before is a usual earlier value.
            return false;
        };
        // A window without use can start later, so its reset time can move.
        let is_used = other_used > 0.0 && self.used_percent != Some(0.0);
        let resets_differ = self.resets_in.zip(other.resets_in).is_some_and(|(a, b)| {
            a.checked_sub(&b)
                .is_none_or(|difference| difference.abs() > RESET_TOLERANCE)
        });
        let is_later = self.age.is_some() && other.age.is_some();
        let shows_less = self
            .used_percent
            .is_some_and(|used| other_used > used + USED_TOLERANCE);
        (is_used && resets_differ) || (is_later && shows_less)
    }

    /// The name for the operator, for example `5-hour window`.
    pub fn name(&self) -> String {
        let length = |minutes: u64| match minutes {
            m if m > 0 && m % 1440 == 0 => format!("{}-day window", m / 1440),
            m if m > 0 && m % 60 == 0 => format!("{}-hour window", m / 60),
            m => format!("{m}-minute window"),
        };
        match (self.kind, self.duration_minutes) {
            ("five_hour", _) => length(300),
            ("seven_day", _) => length(10080),
            ("spend", _) => "spend limit".to_owned(),
            (_, Some(minutes)) => length(minutes),
            (_, None) => "window of unknown length".to_owned(),
        }
    }
}

/// The age now of a value that had `seconds` in a reply before `since`.
fn age(seconds: Option<u64>, since: Duration) -> Option<Duration> {
    Some(Duration::from_secs(seconds?).saturating_add(since))
}

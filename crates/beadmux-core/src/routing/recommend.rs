//! The recommendation of a profile (ARCHITECTURE 8.37): which profile of the
//! operator's list fits a task now, and why each other one does not.
//!
//! [`recommend`] is a pure function: the same [`Request`] always gives the same
//! [`Recommendation`]. The clock is the time of the report, because the states
//! of its windows are for that time. The function starts nothing and reserves
//! nothing.
//!
//! The text of each reason comes from the `Display` of its type. The command,
//! its JSON and the start window use the same texts.

use std::collections::BTreeMap;
use std::fmt;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize, Serializer};

use super::{
    ListSource, NotChecked, Profile, ProfileCheck, ProfileError, ProfileProblem, RoutingConfig,
    RoutingMode, Unsupported,
};
use crate::capacity::{
    LimitGroup, Observed, Provider, Reason, Report, Window, WindowState, left_text,
};
use crate::decisions::clean_line;
use crate::resources::{time_text, utc_seconds};

/// The version of the JSON form. A new field does not change it. A removed
/// field or a new meaning does.
pub const VERSION: u32 = 1;

/// How much judgment a task needs. It does not depend on the type of the task.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum Complexity {
    #[default]
    Routine,
    Complex,
}

impl Complexity {
    pub const ALL: [Complexity; 2] = [Complexity::Routine, Complexity::Complex];

    pub fn id(self) -> &'static str {
        match self {
            Self::Routine => "routine",
            Self::Complex => "complex",
        }
    }
}

impl fmt::Display for Complexity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.id())
    }
}

/// The classification of a task. The caller gives it: `bdm` asks no model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Task {
    /// A name of the operator, for example `implementation`.
    #[serde(rename = "type")]
    pub kind: String,
    pub complexity: Complexity,
}

impl fmt::Display for Task {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({})", self.kind, self.complexity)
    }
}

/// The input of [`recommend`].
#[derive(Clone, Copy)]
pub struct Request<'a> {
    pub routing: &'a RoutingConfig,
    pub report: &'a Report,
    pub task: &'a Task,
    /// The name of the profile that the caller selected. It always wins.
    pub pin: Option<&'a str>,
    /// The result of [`Profile::check`].
    pub check: &'a dyn Fn(&Profile) -> ProfileCheck,
    /// The workers that the caller starts and that `report` does not count, by
    /// the id of the agent definition.
    pub started: &'a BTreeMap<String, usize>,
}

/// The answer for one task.
#[derive(Debug, Clone, PartialEq)]
pub struct Recommendation {
    pub sampled_at: DateTime<Utc>,
    pub task: Task,
    /// `None`: `bdm` cannot read the global configuration.
    pub settings: Option<Settings>,
    /// The list with the candidates.
    pub list: Option<ListSource>,
    pub outcome: Outcome,
    /// The candidates before the recommended one, in the order of the list.
    pub rejected: Vec<Rejected>,
    pub gaps: Vec<Gap>,
}

/// The settings that the answer used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settings {
    pub mode: RoutingMode,
    pub reserve_percent: u8,
    pub worker_margin_percent: u8,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    /// The first profile of the list that qualifies.
    Recommended(Choice),
    /// The profile that the caller selected, with what speaks against it.
    Pinned {
        choice: Choice,
        warnings: Vec<Rejection>,
    },
    /// No profile. The task waits, or the operator selects by hand.
    Hold {
        reason: HoldReason,
        next_reset: Option<NextReset>,
    },
}

/// A profile with the numbers of its provider.
#[derive(Debug, Clone, PartialEq)]
pub struct Choice {
    pub name: String,
    pub profile: Profile,
    pub needed: Needed,
    /// The current window with the least capacity.
    pub tightest: Option<Tightest>,
}

/// What must be left in each window of a provider. More than `percent` is
/// necessary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Needed {
    /// The reserve and the margin of the workers.
    pub percent: usize,
    /// The workers of the provider, with the ones of [`Request::started`].
    /// `None`: not known. Then `percent` has only the margin of the started
    /// ones.
    pub workers: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Tightest {
    pub limit: String,
    pub window: String,
    pub remaining_percent: f64,
    #[serde(serialize_with = "optional_time")]
    pub resets_at: Option<DateTime<Utc>>,
}

/// The first time at which a known reset can make a candidate free. This is an
/// observation: nobody knows the use after the reset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NextReset {
    #[serde(serialize_with = "utc_seconds")]
    pub at: DateTime<Utc>,
    pub profile: String,
}

/// A candidate that does not qualify.
#[derive(Debug, Clone, PartialEq)]
pub struct Rejected {
    pub name: String,
    /// `None`: no valid definition.
    pub profile: Option<Profile>,
    pub reasons: Vec<Rejection>,
    /// After this time, the known limits do not stop the candidate. `None`:
    /// not known, or a reset does not help.
    pub next_reset: Option<DateTime<Utc>>,
}

/// Why a candidate does not qualify.
#[derive(Debug, Clone, PartialEq)]
pub enum Rejection {
    UnknownProfile,
    NotAllowed,
    Invalid(ProfileProblem),
    Unsupported(Unsupported),
    /// `bdm` reads no limits of this agent.
    NoSource {
        agent: String,
    },
    NoSample(Reason),
    /// The last read failed. The older values can be wrong now.
    ProviderProblem(Reason),
    UseNotAllowed,
    NoLimits,
    LimitReached {
        limit: String,
    },
    NoWindows {
        limit: String,
    },
    Window {
        limit: String,
        window: String,
        cause: WindowCause,
        remaining_percent: Option<f64>,
        resets_at: Option<DateTime<Utc>>,
    },
}

/// Why a window stops a candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowCause {
    /// Nothing is left. The value can be old: until the reset, the use cannot
    /// go down.
    Exhausted,
    /// Fresh, but not more than [`Needed::percent`] is left.
    BelowReserve {
        needed_percent: usize,
    },
    Stale,
    Undated,
    Reset,
    Missing,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HoldReason {
    ConfigNotReadable,
    /// The configuration has no list for the task. `types` have one.
    NoList {
        types: Vec<String>,
    },
    EmptyList,
    NoneQualifies {
        /// New values or a reset can change the answer.
        can_change: bool,
    },
}

/// What the operator or the coordinator can do after a hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Advice {
    WaitOrChoose,
    Choose,
    AskOperator,
}

/// A thing that is not known and that did not stop the recommendation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gap {
    WorkersUnknown(Reason),
    /// The last read failed, and the values of the read before it are still
    /// current.
    LastReadFailed(Provider, Reason),
    NotChecked(NotChecked),
}

/// Recommends a profile for the task. The error is only for a pin that no start
/// can use: `bdm start --profile` gives the same one.
pub fn recommend(request: &Request<'_>) -> Result<Recommendation, ProfileError> {
    let Some(name) = request.pin else {
        return Ok(recommend_from_list(request));
    };
    let mut answer = request.empty();
    let profile = request.routing.resolve(name)?;
    let warnings = match (request.check)(profile) {
        ProfileCheck::Unsupported(reason) => vec![Rejection::Unsupported(reason)],
        ProfileCheck::NotChecked(reason) => {
            answer.gaps.push(Gap::NotChecked(reason));
            Vec::new()
        }
        ProfileCheck::Supported => Vec::new(),
    };
    answer.gaps.extend(request.workers_gap());
    answer.gaps.extend(request.read_gap(&profile.agent));
    let choice = request.choice(name, profile);
    let warnings = [warnings, request.capacity(profile)].concat();
    answer.outcome = Outcome::Pinned { choice, warnings };
    Ok(answer)
}

/// The answer of [`recommend`] without a pin: the first profile of the list
/// that qualifies. It ignores [`Request::pin`].
pub fn recommend_from_list(request: &Request<'_>) -> Recommendation {
    let Request { routing, task, .. } = *request;
    let mut answer = request.empty();
    let Some((source, names)) = routing.list(task) else {
        let types = routing.task_types().into_iter().map(str::to_owned);
        answer.outcome = hold(HoldReason::NoList {
            types: types.collect(),
        });
        return answer;
    };
    answer.list = Some(source);
    if names.is_empty() {
        return answer;
    }
    answer.gaps.extend(request.workers_gap());
    for (index, name) in names.iter().enumerate() {
        if names[..index].contains(name) {
            continue;
        }
        if let Ok(profile) = routing.resolve(name)
            && let Some(gap) = request.read_gap(&profile.agent)
            && !answer.gaps.contains(&gap)
        {
            answer.gaps.push(gap);
        }
        match request.examine(name) {
            Ok((profile, not_checked)) => {
                answer.gaps.extend(not_checked.map(Gap::NotChecked));
                answer.outcome = Outcome::Recommended(request.choice(name, profile));
                return answer;
            }
            Err(rejected) => answer.rejected.push(*rejected),
        }
    }
    let changes = |r: &Rejected| r.reasons.iter().all(Rejection::can_change);
    let can_change = answer.rejected.iter().any(changes);
    let resets = answer.rejected.iter().filter_map(|rejected| {
        Some(NextReset {
            at: rejected.next_reset?,
            profile: rejected.name.clone(),
        })
    });
    answer.outcome = Outcome::Hold {
        reason: HoldReason::NoneQualifies { can_change },
        // The first one of the list for equal times.
        next_reset: resets.min_by_key(|reset| reset.at),
    };
    answer
}

fn hold(reason: HoldReason) -> Outcome {
    Outcome::Hold {
        reason,
        next_reset: None,
    }
}

impl<'a> Request<'a> {
    /// The answer before the examination of a profile.
    fn empty(&self) -> Recommendation {
        Recommendation {
            sampled_at: self.report.snapshot.sampled_at,
            task: self.task.clone(),
            settings: Some(Settings {
                mode: self.routing.mode,
                reserve_percent: self.routing.reserve_percent,
                worker_margin_percent: self.routing.worker_margin_percent,
            }),
            list: None,
            outcome: hold(HoldReason::EmptyList),
            rejected: Vec::new(),
            gaps: Vec::new(),
        }
    }

    fn workers_gap(&self) -> Option<Gap> {
        if self.report.workers.is_some() {
            return None;
        }
        let mut missing = self.report.unavailable.iter();
        let why = missing.find(|m| m.metric == "workers");
        Some(Gap::WorkersUnknown(
            why.map_or(Reason::CountFailed, |m| m.why.code),
        ))
    }

    /// The profile of a candidate that qualifies, or why it does not.
    fn examine(&self, name: &str) -> Result<(&'a Profile, Option<NotChecked>), Box<Rejected>> {
        let rejected = |profile: Option<&Profile>, reasons: Vec<Rejection>| {
            Box::new(Rejected {
                name: name.to_owned(),
                profile: profile.cloned(),
                next_reset: known_reset(&reasons),
                reasons,
            })
        };
        let profile = self
            .routing
            .resolve(name)
            .map_err(|error| rejected(None, vec![Rejection::from(error)]))?;
        let not_checked = match (self.check)(profile) {
            ProfileCheck::Supported => None,
            ProfileCheck::NotChecked(reason) => Some(reason),
            ProfileCheck::Unsupported(reason) => {
                let reasons = vec![Rejection::Unsupported(reason)];
                return Err(rejected(Some(profile), reasons));
            }
        };
        let reasons = self.capacity(profile);
        if reasons.is_empty() {
            Ok((profile, not_checked))
        } else {
            Err(rejected(Some(profile), reasons))
        }
    }

    /// A start with an unknown agent can be of this agent, so it counts for
    /// each one. The limits are of the account, so the workers of all projects
    /// count.
    fn needed(&self, agent: &str) -> Needed {
        let started = self.started.get(agent).copied().unwrap_or(0);
        let workers = self.report.workers.as_ref().map(|workers| {
            let known = workers.machine.by_agent.get(agent).copied().unwrap_or(0);
            known + workers.machine.starting + started
        });
        let margin = usize::from(self.routing.worker_margin_percent);
        let margin = margin.saturating_mul(workers.unwrap_or(started));
        Needed {
            percent: margin.saturating_add(usize::from(self.routing.reserve_percent)),
            workers,
        }
    }

    fn sample(&self, agent: &str) -> Option<&'a Observed> {
        let provider = Provider::ALL.into_iter().find(|p| p.id() == agent)?;
        self.report.snapshot.provider(provider)?.sample.as_ref()
    }

    /// A failed read whose provider still has current values. A failure of
    /// the login is not one: the values can belong to another login.
    fn read_gap(&self, agent: &str) -> Option<Gap> {
        let provider = Provider::ALL.into_iter().find(|p| p.id() == agent)?;
        let reason = self.report.snapshot.provider(provider)?.problem?.code;
        if matches!(reason, Reason::NotLoggedIn | Reason::UnsupportedLogin) {
            return None;
        }
        let mut windows = self.sample(agent)?.limits.iter().flat_map(|l| &l.windows);
        let all_current = windows.clone().all(|w| w.state == WindowState::Current);
        (windows.next().is_some() && all_current).then_some(Gap::LastReadFailed(provider, reason))
    }

    fn choice(&self, name: &str, profile: &Profile) -> Choice {
        let limits = self.sample(&profile.agent).map(|sample| &sample.limits);
        let windows = limits.into_iter().flatten().flat_map(|limit| {
            let current = |w: &&Window| w.state == WindowState::Current;
            limit.windows.iter().filter(current).filter_map(|window| {
                Some(Tightest {
                    limit: clean_line(&limit.id),
                    window: window.name(),
                    remaining_percent: window.remaining_percent?,
                    resets_at: window.resets_at,
                })
            })
        });
        Choice {
            name: name.to_owned(),
            profile: profile.clone(),
            needed: self.needed(&profile.agent),
            tightest: windows.min_by(|a, b| a.remaining_percent.total_cmp(&b.remaining_percent)),
        }
    }

    /// What the limits of the provider have against a start. Empty: each known
    /// window is fresh and has more than the necessary part. No source tells
    /// which limit a model uses, so each limit applies to each model.
    fn capacity(&self, profile: &Profile) -> Vec<Rejection> {
        let agent = &profile.agent;
        let provider = Provider::ALL.into_iter().find(|p| p.id() == agent);
        let Some(provider) = provider.and_then(|p| self.report.snapshot.provider(p)) else {
            return vec![Rejection::NoSource {
                agent: agent.clone(),
            }];
        };
        let Some(sample) = &provider.sample else {
            let reason = provider.problem.map_or(Reason::NoData, |p| p.code);
            return vec![Rejection::NoSample(reason)];
        };
        let mut found = Vec::new();
        if let Some(problem) = provider.problem
            && self.read_gap(agent).is_none()
        {
            found.push(Rejection::ProviderProblem(problem.code));
        }
        if sample.ordinary_usage_allowed == Some(false) {
            found.push(Rejection::UseNotAllowed);
        }
        if sample.limits.is_empty() {
            found.push(Rejection::NoLimits);
        }
        let needed = self.needed(agent).percent;
        for limit in &sample.limits {
            limit_rejections(limit, needed, &mut found);
        }
        found
    }
}

fn limit_rejections(group: &LimitGroup, needed_percent: usize, found: &mut Vec<Rejection>) {
    let limit = clean_line(&group.id);
    if group.windows.is_empty() {
        found.push(Rejection::NoWindows {
            limit: limit.clone(),
        });
    }
    let reset = |window: &Window| window.state == WindowState::Reset;
    let ended = !group.windows.is_empty() && group.windows.iter().all(reset);
    if group.reported_reached && !ended {
        found.push(Rejection::LimitReached {
            limit: limit.clone(),
        });
    }
    for window in &group.windows {
        let enough = |left: f64| left > needed_percent as f64;
        let cause = match window.state {
            _ if window.exhausted() => WindowCause::Exhausted,
            WindowState::Current if window.remaining_percent.is_some_and(enough) => continue,
            WindowState::Current => WindowCause::BelowReserve { needed_percent },
            WindowState::Stale => WindowCause::Stale,
            WindowState::Undated => WindowCause::Undated,
            WindowState::Reset => WindowCause::Reset,
            WindowState::Missing => WindowCause::Missing,
        };
        found.push(Rejection::Window {
            limit: limit.clone(),
            window: window.name(),
            cause,
            remaining_percent: window.remaining_percent,
            // The reset that already passed is no time to wait for.
            resets_at: window.resets_at.filter(|_| !reset(window)),
        });
    }
}

/// The time after which no known limit stops the candidate: the last reset of
/// the windows without sufficient capacity. `None` also when the provider said
/// that a limit is reached and no window without anything left tells the time.
fn known_reset(reasons: &[Rejection]) -> Option<DateTime<Utc>> {
    let exhausted = |of: Option<&String>| {
        reasons.iter().any(|reason| {
            matches!(reason, Rejection::Window { limit, cause: WindowCause::Exhausted, .. }
                if of.is_none_or(|of| of == limit))
        })
    };
    let mut last = None;
    for reason in reasons {
        match reason {
            Rejection::UseNotAllowed if !exhausted(None) => return None,
            Rejection::LimitReached { limit } if !exhausted(Some(limit)) => return None,
            Rejection::Window {
                cause: WindowCause::Exhausted | WindowCause::BelowReserve { .. },
                resets_at,
                ..
            } => last = last.max(Some((*resets_at)?)),
            other if !other.can_change() => return None,
            _ => {}
        }
    }
    last
}

impl From<ProfileError> for Rejection {
    fn from(error: ProfileError) -> Self {
        match error {
            ProfileError::Unknown { .. } => Self::UnknownProfile,
            ProfileError::NotAllowed { .. } => Self::NotAllowed,
            ProfileError::Invalid { problem, .. } => Self::Invalid(problem),
            ProfileError::Unsupported { reason, .. } => Self::Unsupported(reason),
        }
    }
}

impl Rejection {
    /// The stable code for programs.
    pub fn code(&self) -> &'static str {
        match self {
            Self::UnknownProfile => "unknown_profile",
            Self::NotAllowed => "not_allowed",
            Self::Invalid(_) => "invalid_profile",
            Self::Unsupported(_) => "unsupported",
            Self::NoSource { .. } => "no_source",
            Self::NoSample(_) => "no_sample",
            Self::ProviderProblem(_) => "provider_problem",
            Self::UseNotAllowed => "use_not_allowed",
            Self::NoLimits => "no_limits",
            Self::LimitReached { .. } => "limit_reached",
            Self::NoWindows { .. } => "no_windows",
            Self::Window { cause, .. } => match cause {
                WindowCause::Exhausted => "window_exhausted",
                WindowCause::BelowReserve { .. } => "below_reserve",
                WindowCause::Stale => "window_stale",
                WindowCause::Undated => "window_undated",
                WindowCause::Reset => "window_reset",
                WindowCause::Missing => "window_missing",
            },
        }
    }

    /// New values or a reset can remove the reason. Else only a change of the
    /// configuration or of the agent CLI can.
    fn can_change(&self) -> bool {
        !matches!(
            self,
            Self::UnknownProfile
                | Self::NotAllowed
                | Self::Invalid(_)
                | Self::Unsupported(_)
                | Self::NoSource { .. }
        )
    }
}

impl fmt::Display for Rejection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownProfile => {
                f.write_str("the global configuration file does not define this profile")
            }
            Self::NotAllowed => f.write_str(
                "routing.allowed_profiles in the .bdm.toml of the project does not permit it",
            ),
            Self::Invalid(problem) => write!(f, "its definition is not valid: {problem}"),
            Self::Unsupported(reason) => write!(f, "not supported: {reason}"),
            Self::NoSource { agent } => {
                write!(f, "bdm reads no usage limits of the agent {agent}")
            }
            Self::NoSample(reason) => write!(f, "the usage limits are not known: {reason}"),
            Self::ProviderProblem(reason) => {
                write!(f, "the last read of the usage limits failed: {reason}")
            }
            Self::UseNotAllowed => f.write_str("the provider permits no more use of the plan"),
            Self::NoLimits => f.write_str("the provider gave no limits"),
            Self::LimitReached { limit } => {
                write!(f, "limit {limit}: the provider said that it is reached")
            }
            Self::NoWindows { limit } => write!(f, "limit {limit}: the provider gave no window"),
            Self::Window {
                limit,
                window,
                cause,
                remaining_percent,
                resets_at,
            } => {
                write!(f, "limit {limit}, {window}: ")?;
                match cause {
                    WindowCause::Exhausted => f.write_str("nothing is left")?,
                    WindowCause::BelowReserve { needed_percent } => {
                        let left = remaining_percent.map_or("not known".to_owned(), left_text);
                        write!(f, "{left} left, more than {needed_percent}% is necessary")?;
                    }
                    WindowCause::Stale => f.write_str("the last value is too old")?,
                    WindowCause::Undated => f.write_str("the age of the value is not known")?,
                    WindowCause::Reset => {
                        f.write_str("it reset, and there is no newer value")?;
                    }
                    WindowCause::Missing => f.write_str("the provider did not give it")?,
                }
                match resets_at {
                    Some(at) => write!(f, ", resets at {}", time_text(at)),
                    None => Ok(()),
                }
            }
        }
    }
}

impl HoldReason {
    pub fn code(&self) -> &'static str {
        match self {
            Self::ConfigNotReadable => "config_not_readable",
            Self::NoList { .. } => "no_list",
            Self::EmptyList => "empty_list",
            Self::NoneQualifies { .. } => "none_qualifies",
        }
    }

    pub fn advice(&self) -> Advice {
        match self {
            Self::ConfigNotReadable => Advice::AskOperator,
            Self::NoList { .. } | Self::EmptyList | Self::NoneQualifies { can_change: false } => {
                Advice::Choose
            }
            Self::NoneQualifies { can_change: true } => Advice::WaitOrChoose,
        }
    }
}

impl fmt::Display for HoldReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ConfigNotReadable => f.write_str(
                "bdm cannot read the global configuration file here, for example in the sandbox \
                 of an agent, so it does not know the profiles",
            ),
            Self::NoList { types } if types.is_empty() => f.write_str(
                "the global configuration file has no list of profiles for a type of task",
            ),
            Self::NoList { types } => write!(
                f,
                "the global configuration file has no list of profiles for this task: the types \
                 with a list are {}",
                types.join(", ")
            ),
            Self::EmptyList => f.write_str("the list of profiles for this task is empty"),
            Self::NoneQualifies { .. } => {
                f.write_str("no profile of the list for this task qualifies now")
            }
        }
    }
}

impl fmt::Display for Advice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::WaitOrChoose => "wait for a reset or for new values, or choose by hand",
            Self::Choose => "choose by hand, or correct the global configuration file",
            Self::AskOperator => {
                "ask the operator, or run the command in a session without this sandbox"
            }
        })
    }
}

impl Gap {
    pub fn code(&self) -> &'static str {
        match self {
            Self::WorkersUnknown(_) => "workers_unknown",
            Self::LastReadFailed(..) => "last_read_failed",
            Self::NotChecked(_) => "not_checked",
        }
    }
}

impl fmt::Display for Gap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WorkersUnknown(reason) => write!(
                f,
                "the number of agents that work is not known, so they add no margin: {reason}"
            ),
            Self::LastReadFailed(provider, reason) => write!(
                f,
                "the use of {} after its last good read, so bdm uses the values of that read: \
                 {reason}",
                provider.id()
            ),
            Self::NotChecked(reason) => write!(f, "bdm could not check the profile: {reason}"),
        }
    }
}

impl Recommendation {
    /// The answer of a process that cannot read the global configuration.
    pub fn config_not_readable(task: Task, now: DateTime<Utc>) -> Self {
        Self {
            sampled_at: now,
            task,
            settings: None,
            list: None,
            outcome: hold(HoldReason::ConfigNotReadable),
            rejected: Vec::new(),
            gaps: Vec::new(),
        }
    }

    /// The profile of the answer. `None`: a hold.
    pub fn choice(&self) -> Option<&Choice> {
        match &self.outcome {
            Outcome::Recommended(choice) | Outcome::Pinned { choice, .. } => Some(choice),
            Outcome::Hold { .. } => None,
        }
    }

    pub fn status(&self) -> &'static str {
        match &self.outcome {
            Outcome::Recommended(_) => "recommended",
            Outcome::Pinned { .. } => "pinned",
            Outcome::Hold { .. } => "hold",
        }
    }

    /// The reason of the answer as text.
    pub fn reason(&self) -> String {
        match &self.outcome {
            Outcome::Recommended(choice) => format!(
                "the first profile of the list that qualifies: more than {}% is left in each \
                 known window",
                choice.needed.percent
            ),
            Outcome::Pinned { .. } => {
                "the caller selected this profile, so bdm examined no other one".to_owned()
            }
            Outcome::Hold { reason, .. } => reason.to_string(),
        }
    }

    fn code(&self) -> &'static str {
        match &self.outcome {
            Outcome::Recommended(_) => "first_qualified",
            Outcome::Pinned { .. } => "pinned",
            Outcome::Hold { reason, .. } => reason.code(),
        }
    }
}

/// The JSON form (docs/routing.md).
impl Serialize for Recommendation {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let settings = self.settings;
        let choice = self.choice().map(|choice| JsonChoice {
            profile: JsonProfile::of(&choice.name, Some(&choice.profile)),
            needed_percent: choice.needed.percent,
            workers: choice.needed.workers,
            tightest: choice.tightest.as_ref(),
            warnings: match &self.outcome {
                Outcome::Pinned { warnings, .. } => warnings.iter().map(JsonReason::of).collect(),
                _ => Vec::new(),
            },
        });
        let (next_reset, advice) = match &self.outcome {
            Outcome::Hold { reason, next_reset } => (next_reset.as_ref(), Some(reason.advice())),
            _ => (None, None),
        };
        let gap = |gap: &Gap| JsonGap {
            code: gap.code(),
            detail: match gap {
                Gap::WorkersUnknown(reason) | Gap::LastReadFailed(_, reason) => {
                    Detail::Capacity(*reason)
                }
                Gap::NotChecked(reason) => Detail::NotChecked(*reason),
            },
            reason: gap.to_string(),
        };
        let json = Json {
            version: VERSION,
            sampled_at: self.sampled_at,
            task: &self.task,
            mode: settings.map(|s| s.mode),
            reserve_percent: settings.map(|s| s.reserve_percent),
            worker_margin_percent: settings.map(|s| s.worker_margin_percent),
            list: self.list,
            status: self.status(),
            code: self.code(),
            reason: self.reason(),
            choice,
            rejected: self
                .rejected
                .iter()
                .map(|rejected| JsonRejected {
                    profile: JsonProfile::of(&rejected.name, rejected.profile.as_ref()),
                    reasons: rejected.reasons.iter().map(JsonReason::of).collect(),
                    next_reset: rejected.next_reset,
                })
                .collect(),
            next_reset,
            advice: advice.map(|advice| JsonAdvice {
                code: advice,
                reason: advice.to_string(),
            }),
            gaps: self.gaps.iter().map(gap).collect(),
        };
        json.serialize(serializer)
    }
}

#[derive(Serialize)]
struct Json<'a> {
    version: u32,
    #[serde(serialize_with = "utc_seconds")]
    sampled_at: DateTime<Utc>,
    task: &'a Task,
    mode: Option<RoutingMode>,
    reserve_percent: Option<u8>,
    worker_margin_percent: Option<u8>,
    list: Option<ListSource>,
    status: &'static str,
    code: &'static str,
    reason: String,
    choice: Option<JsonChoice<'a>>,
    rejected: Vec<JsonRejected<'a>>,
    next_reset: Option<&'a NextReset>,
    advice: Option<JsonAdvice>,
    gaps: Vec<JsonGap>,
}

#[derive(Serialize)]
struct JsonProfile<'a> {
    profile: &'a str,
    agent: Option<&'a str>,
    model: Option<&'a str>,
    effort: Option<&'a str>,
}

impl<'a> JsonProfile<'a> {
    fn of(name: &'a str, profile: Option<&'a Profile>) -> Self {
        Self {
            profile: name,
            agent: profile.map(|p| p.agent.as_str()),
            model: profile.map(|p| p.model.as_str()),
            effort: profile.map(|p| p.effort.as_str()),
        }
    }
}

#[derive(Serialize)]
struct JsonChoice<'a> {
    #[serde(flatten)]
    profile: JsonProfile<'a>,
    needed_percent: usize,
    workers: Option<usize>,
    tightest: Option<&'a Tightest>,
    warnings: Vec<JsonReason<'a>>,
}

#[derive(Serialize)]
struct JsonRejected<'a> {
    #[serde(flatten)]
    profile: JsonProfile<'a>,
    reasons: Vec<JsonReason<'a>>,
    #[serde(serialize_with = "optional_time")]
    next_reset: Option<DateTime<Utc>>,
}

/// The code of the cause below another code.
#[derive(Serialize)]
#[serde(untagged)]
enum Detail {
    Capacity(Reason),
    Unsupported(Unsupported),
    NotChecked(NotChecked),
}

#[derive(Serialize)]
struct JsonReason<'a> {
    code: &'static str,
    detail: Option<Detail>,
    reason: String,
    limit: Option<&'a str>,
    window: Option<&'a str>,
    remaining_percent: Option<f64>,
    needed_percent: Option<usize>,
    #[serde(serialize_with = "optional_time")]
    resets_at: Option<DateTime<Utc>>,
}

impl<'a> JsonReason<'a> {
    fn of(rejection: &'a Rejection) -> Self {
        let mut json = Self {
            code: rejection.code(),
            detail: match rejection {
                Rejection::Unsupported(reason) => Some(Detail::Unsupported(*reason)),
                Rejection::NoSample(reason) | Rejection::ProviderProblem(reason) => {
                    Some(Detail::Capacity(*reason))
                }
                _ => None,
            },
            reason: rejection.to_string(),
            limit: None,
            window: None,
            remaining_percent: None,
            needed_percent: None,
            resets_at: None,
        };
        match rejection {
            Rejection::LimitReached { limit } | Rejection::NoWindows { limit } => {
                json.limit = Some(limit);
            }
            Rejection::Window {
                limit,
                window,
                cause,
                remaining_percent,
                resets_at,
            } => {
                json.limit = Some(limit);
                json.window = Some(window);
                json.remaining_percent = *remaining_percent;
                json.resets_at = *resets_at;
                if let WindowCause::BelowReserve { needed_percent } = cause {
                    json.needed_percent = Some(*needed_percent);
                }
            }
            _ => {}
        }
        json
    }
}

#[derive(Serialize)]
struct JsonAdvice {
    code: Advice,
    reason: String,
}

#[derive(Serialize)]
struct JsonGap {
    code: &'static str,
    detail: Detail,
    reason: String,
}

fn optional_time<S: Serializer>(
    time: &Option<DateTime<Utc>>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    time.as_ref().map(time_text).serialize(serializer)
}

#[cfg(test)]
pub(crate) mod tests;

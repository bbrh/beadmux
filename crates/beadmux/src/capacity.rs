//! The usage limits for `bdm capacity` and for the Capacity window
//! (ARCHITECTURE 8.35): the reads, and the text that both show.
//!
//! [`view`] is the only place that makes text from a [`Report`]. Each state is
//! a word: the [`Tone`] only adds a color.

use beadmux_core::capacity::{
    self, LimitGroup, Observed, Provider, ProviderCapacity, Reason, Report, Window, WindowKind,
    WindowState, WorkerCount, Workers,
};
use beadmux_core::decisions::clean_line;
use beadmux_core::resources::time_text;
use beadmux_core::runtime::Runtime;
use beadmux_core::{AgentRegistry, Config, Paths};
use chrono::{DateTime, TimeDelta, Utc};

use crate::tui::text::age;

/// The mark of a limit without anything left.
const REACHED: &str = "LIMIT REACHED";

/// Asks the providers for new limits, at most one time in a minute. A provider
/// that gives none has its reason in the next [`read`].
pub async fn refresh(paths: &Paths, config: &Config) {
    let result = match AgentRegistry::load(paths) {
        Ok((agents, _)) => capacity::refresh(paths, &agents, config, Utc::now()).await,
        Err(error) => Err(error),
    };
    if let Err(error) = result {
        tracing::warn!(%error, "cannot ask for the usage limits");
    }
}

/// The agents that work now, from the count of `bdm slots`.
pub async fn workers(runtime: Option<&Runtime>) -> Result<Workers, Reason> {
    let runtime = runtime.ok_or(Reason::NoTmux)?;
    // The beads that a run can start are not in the counts.
    let room = runtime.room(0).await.map_err(|error| {
        tracing::warn!(%error, "cannot count the agents");
        Reason::CountFailed
    })?;
    Ok(Workers::from(&room))
}

/// The stored limits with the agents that work. It starts no program.
pub async fn read(paths: &Paths, workers: Result<Workers, Reason>) -> anyhow::Result<Report> {
    let paths = paths.clone();
    let read = move || Report::read(&paths, workers, Utc::now());
    Ok(tokio::task::spawn_blocking(read).await?)
}

/// The weight of a line, for its color.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Heading,
    Plain,
    Dim,
    /// A value that is not fresh or not known.
    Warn,
    /// Nothing is left.
    Alert,
}

/// One line of the view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewLine {
    /// The columns before the text.
    pub indent: usize,
    pub tone: Tone,
    /// Empty for a blank line.
    pub text: String,
}

fn line(indent: usize, tone: Tone, text: impl Into<String>) -> ViewLine {
    let text = text.into();
    ViewLine { indent, tone, text }
}

/// The lines of a report.
pub fn view(report: &Report) -> Vec<ViewLine> {
    let now = report.snapshot.sampled_at;
    let mut lines = vec![line(
        0,
        Tone::Dim,
        format!("Sampled at {}", time_text(&now)),
    )];
    for provider in &report.snapshot.providers {
        lines.push(line(0, Tone::Plain, ""));
        provider_lines(provider, now, &mut lines);
    }
    lines.push(line(0, Tone::Plain, ""));
    lines.push(line(0, Tone::Heading, "Agent sessions that work now"));
    match &report.workers {
        Some(workers) => {
            let row = |name, count| line(2, Tone::Plain, format!("{name}: {}", sessions(count)));
            lines.push(row("this project", &workers.project));
            lines.push(row("all projects of this machine", &workers.machine));
        }
        None => {
            let missing = report.unavailable.iter().find(|m| m.metric == "workers");
            let why = missing.map_or(String::new(), |m| format!(": {}", m.why.reason));
            lines.push(line(2, Tone::Warn, format!("not known{why}")));
        }
    }
    lines.push(line(0, Tone::Plain, ""));
    lines.push(line(
        0,
        Tone::Dim,
        "The limits are for the full account of each login: other projects and machines use \
         them too. The sessions are a count, not a part of the limits.",
    ));
    lines
}

/// The view as text for a terminal of any width.
pub fn plain_text(report: &Report) -> String {
    let mut out = String::new();
    for line in view(report) {
        out.push_str(&" ".repeat(line.indent));
        out.push_str(&line.text);
        out.push('\n');
    }
    out
}

fn provider_lines(provider: &ProviderCapacity, now: DateTime<Utc>, lines: &mut Vec<ViewLine>) {
    let name = match provider.provider {
        Provider::Claude => "Claude Code",
        Provider::Codex => "Codex",
    };
    lines.push(line(0, Tone::Heading, name));
    let read = match provider.checked_at {
        Some(at) => format!("last read {} ago", span(now - at)),
        None => "never read".to_owned(),
    };
    let Some(sample) = &provider.sample else {
        let missing = provider.unavailable.iter().find(|m| m.metric == "sample");
        let why = missing.map_or(String::new(), |m| format!(": {}", m.why.reason));
        lines.push(line(2, Tone::Warn, format!("no values{why} ({read})")));
        return;
    };
    lines.push(match &provider.problem {
        Some(problem) => {
            let text = format!(
                "{read}, without new values: {}. The values below are from before.",
                problem.reason
            );
            line(2, Tone::Warn, text)
        }
        None => line(2, Tone::Dim, read),
    });
    if sample.ordinary_usage_allowed == Some(false) {
        let text = format!(
            "{REACHED}: the provider permits no more use of the plan (it said so {})",
            seen(sample.age_seconds)
        );
        lines.push(line(2, Tone::Alert, text));
    }
    if sample.limits.is_empty() {
        lines.push(line(2, Tone::Warn, "the provider gave no limits"));
    }
    for limit in &sample.limits {
        limit_lines(limit, sample, now, lines);
    }
}

fn limit_lines(
    limit: &LimitGroup,
    sample: &Observed,
    now: DateTime<Utc>,
    lines: &mut Vec<ViewLine>,
) {
    let (id, name) = (clean_line(&limit.id), clean_line(&limit.name));
    let mut title = if id == name {
        format!("limit {id}")
    } else {
        format!("limit {name} ({id})")
    };
    let mut tone = Tone::Plain;
    if limit.reported_reached {
        let seen = seen(sample.age_seconds);
        title.push_str(&format!(": {REACHED} (the provider said so {seen})"));
        tone = Tone::Alert;
    }
    lines.push(line(2, tone, title));
    if limit.windows.is_empty() {
        lines.push(line(4, Tone::Warn, "the provider gave no window"));
    }
    for window in &limit.windows {
        lines.push(window_line(window, now));
    }
}

/// The state comes before the numbers, so nobody reads an old number as fresh.
fn window_line(window: &Window, now: DateTime<Utc>) -> ViewLine {
    let name = window_name(window);
    let old = window
        .age_seconds
        .map(|age| format!("{} old", seconds(age)))
        .unwrap_or_default();
    let (mut tone, state) = match window.state {
        WindowState::Current => (Tone::Plain, format!("current, {old}")),
        WindowState::Stale => (Tone::Warn, format!("STALE, {old}")),
        WindowState::Undated => (Tone::Warn, "AGE NOT KNOWN, can be old".to_owned()),
        WindowState::Reset => {
            let ago = match window.resets_at {
                Some(at) => format!(" {} ago", span(now - at)),
                None => String::new(),
            };
            let text = format!("{name}: RESET{ago}, the use since then is not known");
            return line(4, Tone::Warn, text);
        }
        WindowState::Missing => {
            let text = format!("{name}: MISSING, the provider did not give this window");
            return line(4, Tone::Warn, text);
        }
    };
    let mut text = format!("{name}: ");
    if window.exhausted() {
        tone = Tone::Alert;
        text.push_str(&format!("{REACHED}, "));
    }
    let (used, left) = percents(window);
    text.push_str(&format!("{state}: {used} used, {left} left, "));
    text.push_str(&match window.resets_at {
        Some(at) => format!("resets in {} ({})", span(at - now), time_text(&at)),
        None => "reset time not known".to_owned(),
    });
    line(4, tone, text)
}

fn window_name(window: &Window) -> String {
    let length = |minutes: u64| match minutes {
        m if m > 0 && m % 1440 == 0 => format!("{}-day window", m / 1440),
        m if m > 0 && m % 60 == 0 => format!("{}-hour window", m / 60),
        m => format!("{m}-minute window"),
    };
    match (window.kind, window.duration_minutes) {
        (WindowKind::FiveHour, _) => length(300),
        (WindowKind::SevenDay, _) => length(10080),
        (WindowKind::Spend, _) => "spend limit".to_owned(),
        (_, Some(minutes)) => length(minutes),
        (WindowKind::Primary, None) => "primary window".to_owned(),
        (WindowKind::Secondary, None) => "secondary window".to_owned(),
    }
}

/// The used and the remaining part with one decimal. The used part goes up and
/// the remaining part goes down, so the text never shows too much capacity.
fn percents(window: &Window) -> (String, String) {
    let text = |value: Option<f64>, round: fn(f64) -> f64, margin: f64| match value {
        // The margin keeps 23.4 from 23.400000000000002.
        Some(value) => format!("{}%", round(value * 10.0 + margin) / 10.0),
        None => "not known".to_owned(),
    };
    (
        text(window.used_percent, f64::ceil, -1e-6),
        text(window.remaining_percent, f64::floor, 1e-6),
    )
}

/// The sessions with their agents: `3 (2 claude, 1 starting)`.
fn sessions(count: &WorkerCount) -> String {
    let agents = count.by_agent.iter();
    let mut parts: Vec<String> = agents
        .map(|(agent, count)| format!("{count} {}", clean_line(agent)))
        .collect();
    if count.starting > 0 {
        parts.push(format!("{} starting", count.starting));
    }
    if parts.is_empty() {
        return count.used.to_string();
    }
    format!("{} ({})", count.used, parts.join(", "))
}

fn seen(age: Option<u64>) -> String {
    match age {
        Some(age) => format!("{} ago", seconds(age)),
        None => "at a time that is not known".to_owned(),
    }
}

fn seconds(seconds: u64) -> String {
    span(TimeDelta::seconds(i64::try_from(seconds).unwrap_or(0)))
}

/// A time span. A clock that changed gives no negative one.
fn span(delta: TimeDelta) -> String {
    age(delta.max(TimeDelta::zero()))
}

#[cfg(test)]
pub(crate) mod tests;

//! The Capacity view: the usage limits of each account one time, and the
//! agents that work on each machine. Each state is a word, and the color only
//! repeats it.

use std::cell::Cell;

use chrono::{DateTime, Utc};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::Line;

use super::{ACCENT, AMBER, RED, UNRESPONSIVE, dim, height, wrap};
use crate::capacity::{Account, Said, Shared, SharedLimit, SharedWindow, Value, WindowState};
use crate::config::Provider;
use crate::overview::{CheckError, CheckState, Condition, MachineRow, Overview};
use crate::transport::StatusError;

const REACHED: &str = "LIMIT REACHED";

/// The longest text of a guest on the screen.
const MAX_GUEST_TEXT: usize = 40;

/// A line with its indent. A long one breaks.
struct Text {
    indent: usize,
    text: String,
    style: Style,
}

fn warn() -> Style {
    Style::new().fg(AMBER)
}

fn alert() -> Style {
    Style::new().fg(RED).bold()
}

/// The number of accounts without anything left, by their latest values.
pub(super) fn exhausted(overview: &Overview) -> usize {
    let accounts = Provider::ALL.into_iter().flat_map(|p| overview.accounts(p));
    accounts
        .filter(|account| overview.limits(account).is_exhausted())
        .count()
}

/// Draws the text from the line `first`, and corrects `first` when the text is
/// shorter.
pub(super) fn draw(overview: &Overview, first: &Cell<usize>, area: Rect, buf: &mut Buffer) {
    let width = usize::from(area.width);
    let lines: Vec<Line<'static>> = texts(overview)
        .into_iter()
        .flat_map(
            |Text {
                 indent,
                 text,
                 style,
             }| {
                wrap(&text, width.saturating_sub(indent))
                    .into_iter()
                    .map(move |part| Line::styled(format!("{:indent$}{part}", ""), style))
            },
        )
        .collect();
    let visible = usize::from(area.height);
    let start = first.get().min(lines.len().saturating_sub(visible));
    first.set(start);
    for (y, line) in (area.y..area.bottom()).zip(&lines[start..]) {
        buf.set_line(area.x, y, line, area.width);
    }
    let below = lines.len().saturating_sub(start + visible);
    if start + below > 0 {
        let more = Line::styled(format!(" ↑ {start} · ↓ {below} more "), dim());
        let x = area.right().saturating_sub(height(more.width()));
        buf.set_line(x, area.bottom(), &more, area.width);
    }
}

fn texts(overview: &Overview) -> Vec<Text> {
    let mut texts = Vec::new();
    let mut add = |indent, text: String, style| {
        texts.push(Text {
            indent,
            text,
            style,
        });
    };
    let heading = Style::new().fg(ACCENT).bold();
    for provider in Provider::ALL {
        let name = match provider {
            Provider::Claude => "Claude Code",
            Provider::Codex => "Codex",
        };
        add(0, name.to_owned(), heading);
        for account in overview.accounts(provider) {
            account_texts(overview, &account, &mut add);
        }
        add(0, String::new(), dim());
    }
    add(0, "Agent sessions that work now".to_owned(), heading);
    for machine in overview.machines() {
        let (text, style) = workers(machine);
        add(2, format!("{}: {text}", machine.machine()), style);
    }
    add(0, String::new(), dim());
    add(
        0,
        "Each limit is for the full account of a login. bdm-bridge shows the latest value of \
         one machine, and never a sum. While this view is open, one machine of each account asks Codex \
         for new values. Claude Code gives new values while its sessions work."
            .to_owned(),
        dim(),
    );
    texts
}

fn account_texts(
    overview: &Overview,
    account: &Account<'_>,
    add: &mut impl FnMut(usize, String, Style),
) {
    let machines: Vec<&MachineRow> = account
        .machines
        .iter()
        .map(|index| &overview.machines()[*index])
        .collect();
    let names: Vec<_> = machines.iter().map(|m| m.machine().to_string()).collect();
    let names = names.join(", ");
    let limits = overview.limits(account);
    match account.name {
        Some(name) => add(2, format!("account {name}: {names}"), Style::new().bold()),
        None => {
            add(2, names, Style::new().bold());
            if limits.has_sample && overview.machines().len() > 1 {
                let text = "account not known: another machine can use the same limits";
                add(4, text.to_owned(), dim());
            }
        }
    }
    limit_texts(overview, &limits, add);
    // Without this, old values look as if nothing occurs. For current values, the
    // text would only move the screen each minute.
    let is_old = |window: &SharedWindow<'_>| window.value.state != WindowState::Current;
    let mut windows = limits.limits.iter().flat_map(|limit| &limit.windows);
    let wants_new = !limits.has_sample || windows.any(is_old);
    let asks = machines.iter().any(|machine| {
        let good = machine.capacity().last_good();
        machine.is_asking() && good.is_some_and(|good| good.value.can_ask(account.provider))
    });
    if account.provider == Provider::Codex && asks && wants_new {
        add(4, "asking Codex for new values…".to_owned(), dim());
    }
    for machine in machines {
        for (text, style) in notes(machine, account.provider) {
            add(4, format!("{}: {text}", machine.machine()), style);
        }
    }
}

fn limit_texts(
    overview: &Overview,
    limits: &Shared<'_>,
    add: &mut impl FnMut(usize, String, Style),
) {
    if let Some(said) = limits.refused {
        let said = said_text(overview, said);
        let text = format!("{REACHED}: the provider permits no more use of the plan, {said}");
        add(4, text, alert());
    }
    if limits.limits.is_empty() && limits.has_sample {
        add(4, "the provider gave no limits".to_owned(), warn());
    }
    // One limit without a name of its own needs no title.
    let is_plain = |limit: &SharedLimit<'_>| limit.id == "account" || limit.id == "codex";
    for limit in &limits.limits {
        let mut indent = 4;
        if !is_plain(limit) || limit.reached.is_some() {
            let mut title = format!("limit {}", guest_text(limit.name));
            let mut style = Style::new();
            if let Some(said) = limit.reached {
                title.push_str(&format!(": {REACHED}, {}", said_text(overview, said)));
                style = alert();
            }
            add(4, title, style);
            indent = 6;
        }
        if limit.windows.is_empty() {
            let text = "the provider gave no window";
            add(indent, text.to_owned(), warn());
        }
        for window in &limit.windows {
            window_texts(overview, window, indent, add);
        }
    }
}

fn window_texts(
    overview: &Overview,
    window: &SharedWindow<'_>,
    indent: usize,
    add: &mut impl FnMut(usize, String, Style),
) {
    let value = &window.value;
    let (text, style) = value_text(overview, value);
    add(indent, format!("{}: {text}", value.name()), style);
    if !window.conflicts.is_empty() {
        let values: Vec<_> = std::iter::once(value)
            .chain(&window.conflicts)
            .map(|value| format!("{} {}", value.machine, value_text(overview, value).0))
            .collect();
        let text = format!(
            "SAMPLES DIFFER, perhaps from different accounts: {}",
            values.join(" · ")
        );
        add(indent + 2, text, warn());
    }
}

/// The state is before the numbers, so nobody reads an old number as fresh.
fn value_text(overview: &Overview, value: &Value<'_>) -> (String, Style) {
    let at = |time| local_text(overview, time);
    let (word, mut style) = match value.state {
        WindowState::Current => (String::new(), Style::new()),
        WindowState::Stale => {
            let seen = value.observed_at.map(|time| format!("seen {}, ", at(time)));
            (format!("STALE, {}", seen.unwrap_or_default()), warn())
        }
        WindowState::Undated => ("AGE NOT KNOWN, can be old, ".to_owned(), warn()),
        WindowState::Reset => {
            let time = value
                .resets_at
                .map_or(String::new(), |t| format!(" {}", at(t)));
            let text = format!("RESET{time}, the use since then is not known");
            return (text, warn());
        }
        WindowState::Missing => {
            let text = "MISSING, the provider did not give this window";
            return (text.to_owned(), warn());
        }
        WindowState::Unknown => return ("not known".to_owned(), warn()),
    };
    let reached = if value.is_exhausted() {
        style = alert();
        format!("{REACHED}, ")
    } else {
        String::new()
    };
    let numbers = value
        .used_percent
        .map_or("use not known".to_owned(), percents);
    let reset = value
        .resets_at
        .map_or("reset time not known".to_owned(), |t| {
            format!("resets {}", at(t))
        });
    (format!("{reached}{word}{numbers}, {reset}"), style)
}

/// When the provider said something.
fn said_text(overview: &Overview, said: Said) -> String {
    match said.at {
        Some(time) => format!("it said so {}", local_text(overview, time)),
        None => "it said so at a time that is not known".to_owned(),
    }
}

/// The date and the time in the time zone of the host.
fn local_text(overview: &Overview, time: DateTime<Utc>) -> String {
    let local = (overview.clock().local)(time);
    local.format("%b %-d %H:%M").to_string()
}

/// The used part goes up and the remaining part goes down, so the text never
/// shows too much capacity.
fn percents(used: f64) -> String {
    // The margin keeps 23.4 from 23.400000000000002.
    let shown = (used * 10.0 - 1e-6).ceil() / 10.0;
    let left = ((100.0 - used).max(0.0) * 10.0 + 1e-6).floor() / 10.0;
    format!("{shown}% used, {left}% left")
}

/// Why a machine gives no new values.
fn notes(machine: &MachineRow, provider: Provider) -> Vec<(String, Style)> {
    let state = machine.capacity();
    let good = state.last_good();
    let mut notes = Vec::new();
    let none = match good {
        Some(good) if good.value.has_sample(provider) => "no new values",
        _ => "no values",
    };
    // The resources have more checks than the limits, so they tell first that
    // a machine does not answer.
    match (state, machine.reading().condition) {
        (CheckState::Failed { error, .. }, _) => {
            notes.push((format!("{none}: {error}"), warn()));
        }
        (_, Condition::Failed(error @ CheckError::Status(StatusError::Stopped))) => {
            notes.push((format!("{none}: {error}"), warn()));
        }
        (_, Condition::Unresponsive) => notes.push((format!("{none}: {UNRESPONSIVE}"), warn())),
        (CheckState::NotChecked, _) => notes.push(("not checked yet".to_owned(), dim())),
        _ => {}
    }
    if let Some(reason) = good.and_then(|good| good.value.problem(provider)) {
        notes.push((format!("{none}: {reason}"), warn()));
    }
    notes
}

/// The agents that work on a machine: `3 (2 claude, 1 starting)`.
fn workers(machine: &MachineRow) -> (String, Style) {
    let Some(good) = machine.capacity().last_good() else {
        return ("not known".to_owned(), dim());
    };
    let count = match good.value.workers() {
        Ok(count) => count,
        Err(reason) => return (format!("not known: {reason}"), dim()),
    };
    let agents = count.by_agent.iter();
    let mut parts: Vec<String> = agents
        .map(|(agent, count)| format!("{count} {}", guest_text(agent)))
        .collect();
    if count.starting > 0 {
        parts.push(format!("{} starting", count.starting));
    }
    let mut text = count.used.to_string();
    if !parts.is_empty() {
        text.push_str(&format!(" ({})", parts.join(", ")));
    }
    if machine.is_count_current() {
        (text, Style::new())
    } else {
        (format!("last: {text}"), dim())
    }
}

/// A name from the guest: short, and without a character that can change the
/// screen or that does not show.
fn guest_text(text: &str) -> String {
    let safe = |c: char| {
        if c == ' ' || c.is_ascii_graphic() {
            c
        } else {
            '?'
        }
    };
    let mut short: String = text.chars().take(MAX_GUEST_TEXT).map(safe).collect();
    if text.chars().count() > MAX_GUEST_TEXT {
        short.push('…');
    }
    short
}

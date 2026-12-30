//! Draws the overview. The colors, the frame and the marks of the agents are
//! those of the TUI of `bdm`.

use std::time::Duration;

use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Widget};

use super::Selector;
use crate::overview::{CheckError, Counted, Row, TargetState};
use crate::summary::AgentCounts;
use crate::transport::StatusError;

const ACCENT: Color = Color::Indexed(172);
const BORDER: Color = Color::Indexed(239);
const DIM: Color = Color::Indexed(245);
const GREEN: Color = Color::Indexed(71);
const AMBER: Color = Color::Indexed(214);
const RED: Color = Color::Indexed(167);
const TEAL: Color = Color::Indexed(73);
const SELECTION_BG: Color = Color::Indexed(236);

/// The smallest screen with the overview: it has space for `2 waiting` and for
/// the first three keys.
const MIN_SIZE: (u16, u16) = (28, 8);

/// The keys, with the most important first: a narrow screen drops the last.
const HINTS: &[(&str, &str)] = &[
    ("⏎", "bdm"),
    ("t", "shell"),
    ("q", "quit"),
    ("r", "refresh"),
    ("↑↓/jk", "select"),
];

/// The space between two columns.
const GAP: usize = 2;
/// The selection mark and the state mark, each with a space.
const MARKS: usize = 4;
/// The width of `checking…` and of the longest age.
const CHECKED: usize = 9;
const TRANSPORT: usize = 3;
const MAX_MACHINE: usize = 16;
/// A directory with less space shows only below the list.
const MIN_DIRECTORY: usize = 8;

type Text = Vec<Span<'static>>;

pub(super) fn render(rows: &[Row], selector: &Selector, frame: &mut Frame<'_>) {
    let area = frame.area();
    let buf = frame.buffer_mut();
    if area.width < MIN_SIZE.0 || area.height < MIN_SIZE.1 {
        let text = "The terminal is too small. q quits.";
        for (y, line) in (area.y..area.bottom()).zip(wrap(text, usize::from(area.width))) {
            buf.set_string(area.x, y, line, dim());
        }
        return;
    }
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(BORDER))
        .render(area, buf);
    let title_width = usize::from(area.width - 4);
    buf.set_line(
        area.x + 1,
        area.y,
        &fit(title(rows), title_width),
        area.width,
    );

    let inner = Rect::new(area.x + 2, area.y + 1, area.width - 4, area.height - 2);
    let width = usize::from(inner.width);
    let hints = inner.bottom() - 1;
    buf.set_line(inner.x, hints, &fit(key_hints(width), width), inner.width);
    rule(area, hints - 1, buf);

    // Two rules and the keys are not for the list and the details.
    let free = usize::from(inner.height - 3);
    let max_details = if selector.failure.is_some() {
        free - 1
    } else {
        free / 2
    };
    let details = details(rows, selector, width, max_details);
    let mut y = hints - 1 - height(details.len());
    let list = Rect {
        height: y - 1 - inner.y,
        ..inner
    };
    rule(area, y - 1, buf);
    for line in details {
        buf.set_line(inner.x, y, &line, inner.width);
        y += 1;
    }
    draw_list(rows, selector.selected, list, buf);
}

fn dim() -> Style {
    Style::new().fg(DIM)
}

fn height(lines: usize) -> u16 {
    u16::try_from(lines).unwrap_or(u16::MAX)
}

/// Draws a horizontal line from border to border.
fn rule(area: Rect, y: u16, buf: &mut Buffer) {
    let line = format!("├{}┤", "─".repeat(usize::from(area.width - 2)));
    buf.set_string(area.x, y, line, Style::new().fg(BORDER));
}

fn title(rows: &[Row]) -> Text {
    // A failed check does not tell how many agents wait now.
    let waiting: usize = rows
        .iter()
        .filter_map(|row| match row.state() {
            TargetState::Current(counted) | TargetState::Stale(counted) => {
                Some(counted.counts.waiting)
            }
            TargetState::NotChecked | TargetState::Failed { .. } => None,
        })
        .sum();
    let failed = rows
        .iter()
        .filter(|row| matches!(row.state(), TargetState::Failed { .. }))
        .count();
    let noun = if rows.len() == 1 { "target" } else { "targets" };
    let mut spans = vec![
        Span::styled(" bdm-bridge", Style::new().fg(ACCENT).bold()),
        Span::styled(format!(" · {} {noun}", rows.len()), dim()),
    ];
    if waiting > 0 {
        spans.push(Span::styled(" · ", dim()));
        spans.push(Span::styled(format!("{waiting} waiting"), waiting_style()));
    }
    if failed > 0 {
        spans.push(Span::styled(" · ", dim()));
        spans.push(Span::styled(
            format!("{failed} failed"),
            Style::new().fg(RED),
        ));
    }
    spans.push(Span::raw(" "));
    spans
}

fn key_hints(width: usize) -> Text {
    let mut spans = Vec::new();
    let mut used = 0;
    for (key, label) in HINTS {
        let gap = if used == 0 { "" } else { "  " };
        let hint = [
            Span::raw(gap),
            Span::styled(*key, Style::new().fg(ACCENT)),
            Span::styled(format!(" {label}"), dim()),
        ];
        used += hint.iter().map(Span::width).sum::<usize>();
        if used > width {
            break;
        }
        spans.extend(hint);
    }
    spans
}

/// The widths of the columns. Zero hides a column. They depend only on the
/// screen and the configuration, so a refresh moves nothing.
struct Columns {
    name: usize,
    agents: usize,
    checked: usize,
    transport: usize,
    machine: usize,
    directory: usize,
}

impl Columns {
    fn new(rows: &[Row], width: usize) -> Self {
        let longest = |text: fn(&Row) -> &str| {
            let widths = rows.iter().map(|row| Span::raw(text(row)).width());
            widths.max().unwrap_or(0)
        };
        let name = longest(|row| row.target().name.as_str())
            .max("PROJECT".len())
            .min((width / 5).max(8));
        let mut free = width - MARKS - name - GAP;
        let agents = free.min((width * 3 / 10).clamp(20, 40));
        free -= agents;
        // Each column shows only when the columns before it do.
        let mut take = |wanted: usize, least: usize| {
            let space = free.saturating_sub(GAP);
            if space < least {
                free = 0;
                return 0;
            }
            let taken = wanted.min(space);
            free -= taken + GAP;
            taken
        };
        let machine = longest(|row| row.target().machine.as_str())
            .max("MACHINE".len())
            .min(MAX_MACHINE);
        Self {
            name,
            agents,
            checked: take(CHECKED, CHECKED),
            transport: take(TRANSPORT, TRANSPORT),
            machine: take(machine, machine),
            directory: take(usize::MAX, MIN_DIRECTORY),
        }
    }

    /// Joins the cells of one row to a line with the full width.
    fn line(&self, marks: Text, cells: [Text; 6]) -> Text {
        let widths = [
            self.name,
            self.agents,
            self.checked,
            self.transport,
            self.machine,
            self.directory,
        ];
        let mut spans = marks;
        for (index, (cell, width)) in cells.into_iter().zip(widths).enumerate() {
            if width == 0 {
                break;
            }
            if index > 0 {
                spans.push(Span::raw(" ".repeat(GAP)));
            }
            let cell = fit(cell, width);
            let padding = width - cell.width();
            spans.extend(cell.spans);
            spans.push(Span::raw(" ".repeat(padding)));
        }
        spans
    }
}

fn draw_list(rows: &[Row], selected: usize, area: Rect, buf: &mut Buffer) {
    let width = usize::from(area.width);
    let columns = Columns::new(rows, width);
    let mut y = area.y;
    if area.height > 3 {
        let heads = [
            "PROJECT",
            "AGENTS",
            "CHECKED",
            "VIA",
            "MACHINE",
            "DIRECTORY",
        ];
        let cells = heads.map(|head| vec![Span::styled(head, dim())]);
        let marks = vec![Span::raw(" ".repeat(MARKS))];
        buf.set_line(
            area.x,
            y,
            &Line::from(columns.line(marks, cells)),
            area.width,
        );
        y += 1;
    }
    let visible = usize::from(area.bottom() - y);
    // The selected row is in the middle, except near an end of the list.
    let first = selected
        .saturating_sub(visible / 2)
        .min(rows.len().saturating_sub(visible));
    for (index, row) in rows.iter().enumerate().skip(first).take(visible) {
        let line = Line::from(row_line(row, index == selected, &columns));
        buf.set_line(area.x, y, &line, area.width);
        if index == selected {
            let line = Rect::new(area.x, y, area.width, 1);
            buf.set_style(line, Style::new().bg(SELECTION_BG));
        }
        y += 1;
    }
    let below = rows.len().saturating_sub(first + visible);
    if first + below > 0 {
        let more = Line::styled(format!(" ↑ {first} · ↓ {below} more "), dim());
        let x = area.right().saturating_sub(height(more.width()));
        buf.set_line(x, area.bottom(), &more, area.width);
    }
}

fn row_line(row: &Row, selected: bool, columns: &Columns) -> Text {
    let target = row.target();
    let (mark, style) = mark(row.state());
    let (pointer, name) = if selected {
        ("› ", Style::new().fg(AMBER).bold())
    } else {
        ("  ", Style::new())
    };
    let checked = if row.is_checking() {
        "checking…".to_owned()
    } else {
        last_good(row.state()).map_or_else(String::new, |counted| age(counted.at.elapsed()))
    };
    columns.line(
        vec![
            Span::styled(pointer, name),
            Span::styled(format!("{mark} "), style),
        ],
        [
            vec![Span::styled(target.name.to_string(), name)],
            agents(row.state()),
            vec![Span::styled(checked, dim())],
            vec![Span::styled(target.transport.to_string(), dim())],
            vec![Span::styled(target.machine.to_string(), dim())],
            vec![Span::styled(target.directory.to_string(), dim())],
        ],
    )
}

fn waiting_style() -> Style {
    Style::new().fg(AMBER).add_modifier(Modifier::BOLD)
}

/// The mark of the most important state of a target.
fn mark(state: &TargetState) -> (char, Style) {
    let counts = match state {
        TargetState::NotChecked => return ('·', dim()),
        TargetState::Failed { .. } => return ('✕', Style::new().fg(RED)),
        TargetState::Current(counted) | TargetState::Stale(counted) => counted.counts,
    };
    // Waiting, running, starting, idle and unknown, as in `parts`.
    let marks = ['◆', '●', '◌', '○', '?'];
    parts(&counts)
        .into_iter()
        .zip(marks)
        .find(|((count, ..), _)| *count > 0)
        .map_or((' ', dim()), |((_, _, style), mark)| (mark, style))
}

fn parts(counts: &AgentCounts) -> [(usize, &'static str, Style); 5] {
    [
        (counts.waiting, "waiting", waiting_style()),
        (counts.running, "running", Style::new().fg(GREEN)),
        (counts.starting, "starting", Style::new().fg(TEAL)),
        (counts.idle, "idle", Style::new().fg(TEAL)),
        (counts.unknown, "unknown", dim()),
    ]
}

/// The counts that are not zero. `old` marks counts that are not from the
/// last check: they have no colors.
fn count_text(counts: &AgentCounts, old: bool) -> Text {
    let mut spans = Vec::new();
    for (count, label, style) in parts(counts) {
        if count > 0 {
            if !spans.is_empty() {
                spans.push(Span::styled(" · ", dim()));
            }
            let style = if old { dim() } else { style };
            spans.push(Span::styled(format!("{count} {label}"), style));
        }
    }
    if spans.is_empty() {
        spans.push(Span::styled("no agents", dim()));
    }
    if old {
        spans.insert(0, Span::styled("last: ", dim()));
    }
    spans
}

/// The state of the agents of a target in one line.
fn agents(state: &TargetState) -> Text {
    match state {
        TargetState::NotChecked => vec![Span::styled("not checked yet", dim())],
        TargetState::Current(counted) => count_text(&counted.counts, false),
        TargetState::Stale(counted) => count_text(&counted.counts, true),
        TargetState::Failed { error, last_good } => {
            let mut spans = vec![Span::styled(short(error), Style::new().fg(RED))];
            if let Some(counted) = last_good {
                spans.push(Span::styled(" · ", dim()));
                spans.extend(count_text(&counted.counts, true));
            }
            spans
        }
    }
}

/// A failure in a few words. The details below the list have all of it.
fn short(error: &CheckError) -> &'static str {
    match error {
        CheckError::Status(StatusError::Stopped) => "stopped",
        CheckError::Status(StatusError::Unavailable { .. }) => "cannot connect",
        CheckError::Status(StatusError::CommandFailed { .. }) => "command failed",
        CheckError::Status(StatusError::TimedOut) => "no reply",
        CheckError::Status(StatusError::OutputTooLarge) => "reply too large",
        CheckError::InvalidReply(_) => "bad reply",
    }
}

/// The last good check.
fn last_good(state: &TargetState) -> Option<Counted> {
    match state {
        TargetState::NotChecked => None,
        TargetState::Current(counted) | TargetState::Stale(counted) => Some(*counted),
        TargetState::Failed { last_good, .. } => *last_good,
    }
}

fn age(time: Duration) -> String {
    let seconds = time.as_secs();
    match seconds {
        0..60 => format!("{seconds}s ago"),
        60..3600 => format!("{}m ago", seconds / 60),
        3600..86400 => format!("{}h ago", seconds / 3600),
        _ => format!("{}d ago", seconds / 86400),
    }
}

/// The lines below the list: the last failure, then the selected target with
/// all its values. They have three lines or more, when `max` permits it.
fn details(rows: &[Row], selector: &Selector, width: usize, max: usize) -> Vec<Line<'static>> {
    let error = Style::new().fg(RED);
    let mut texts = Vec::new();
    if let Some(failure) = &selector.failure {
        texts.push((format!("✕ {failure}"), error));
    }
    match rows.get(selector.selected) {
        Some(row) => {
            let target = row.target();
            texts.push((
                format!(
                    "{} · {} · {} · {}",
                    target.name, target.transport, target.machine, target.directory
                ),
                Style::new(),
            ));
            if let TargetState::Failed { error: reason, .. } = row.state() {
                texts.push((format!("Check failed: {reason}"), error));
            }
            texts.push((check_text(row), dim()));
        }
        None => texts.push(("The configuration has no targets.".to_owned(), dim())),
    }
    let mut lines: Vec<Line<'static>> = texts
        .iter()
        .flat_map(|(text, style)| {
            wrap(text, width)
                .into_iter()
                .map(|line| Line::styled(line, *style))
        })
        .collect();
    if lines.len() > max {
        lines.truncate(max);
        if let Some(last) = lines.last_mut() {
            let text = truncate(&format!("{last} …"), width);
            *last = Line::styled(text, last.style);
        }
    }
    lines.resize(lines.len().max(max.min(3)), Line::default());
    lines
}

/// The time and all counts of the last good check.
fn check_text(row: &Row) -> String {
    let mut text = match last_good(row.state()) {
        Some(counted) => format!(
            "Last good check {}: {}",
            age(counted.at.elapsed()),
            Line::from(count_text(&counted.counts, false))
        ),
        None => "No good check yet".to_owned(),
    };
    if row.is_checking() {
        text.push_str(" · checking…");
    }
    text
}

/// Cuts `spans` to `width` columns. A cut line ends with `…`.
fn fit(spans: Text, width: usize) -> Line<'static> {
    let mut line = Line::from(spans);
    if line.width() <= width {
        return line;
    }
    let mut used = 0;
    let mut spans = Vec::new();
    for span in std::mem::take(&mut line.spans) {
        let next = used + span.width();
        // The remaining text is not empty, so one column is for the `…`.
        if next < width {
            used = next;
            spans.push(span);
        } else {
            let text = format!("{}…", span.content);
            spans.push(Span::styled(truncate(&text, width - used), span.style));
            break;
        }
    }
    Line::from(spans)
}

/// Cuts `text` to `width` columns. A cut text ends with `…`.
fn truncate(text: &str, width: usize) -> String {
    if Span::raw(text).width() <= width {
        return text.to_owned();
    }
    let mut short = String::new();
    for c in text.chars() {
        short.push(c);
        if Span::raw(&short).width() >= width {
            short.pop();
            break;
        }
    }
    if width > 0 {
        short.push('…');
    }
    short
}

/// Breaks `text` after spaces, and in a word that is longer than a line.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let fits = |text: &str| Span::raw(text).width() <= width;
    let mut lines = vec![String::new()];
    for word in text.split_inclusive(' ') {
        let line = lines.last_mut().map(std::mem::take).unwrap_or_default();
        let joined = format!("{line}{word}");
        if fits(joined.trim_end()) {
            lines.pop();
            lines.push(joined);
            continue;
        }
        lines.pop();
        if !line.is_empty() {
            lines.push(line.trim_end().to_owned());
        }
        let mut part = String::new();
        for c in word.chars() {
            part.push(c);
            if !fits(part.trim_end()) && part.chars().count() > 1 {
                part.pop();
                lines.push(std::mem::replace(&mut part, c.to_string()));
            }
        }
        lines.push(part);
    }
    lines
}

#[cfg(test)]
mod tests;

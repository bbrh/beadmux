//! Draws the overview: each machine with its resources, and its targets below
//! it. The colors, the frame and the marks of the agents are
//! those of the TUI of `bdm`.

mod capacity;
mod machine;

use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Widget};

use super::Selector;
use crate::overview::{CheckError, CheckState, Condition, MachineRow, Overview, Reading, Row};
use crate::summary::{AgentCounts, Agents, BeadCounts};
use crate::transport::StatusError;
use crate::voyages::{Need, Voyage};

const ACCENT: Color = Color::Indexed(172);
const BORDER: Color = Color::Indexed(239);
const DIM: Color = Color::Indexed(245);
const GREEN: Color = Color::Indexed(71);
const AMBER: Color = Color::Indexed(214);
const RED: Color = Color::Indexed(167);
const TEAL: Color = Color::Indexed(73);
const SELECTION_BG: Color = Color::Indexed(236);

/// The smallest screen with the overview: it has space for the counts of the
/// workers and for the first three keys.
const MIN_SIZE: (u16, u16) = (28, 8);

/// The keys, with the most important first: a narrow screen drops the last.
const HINTS: &[(&str, &str)] = &[
    ("⏎", "bdm"),
    ("t", "shell"),
    ("q", "quit"),
    ("r", "refresh"),
    ("%", "limits"),
    ("n", "next waiting"),
    ("↑↓/jk", "select"),
];

/// The keys of the Capacity view.
const CAPACITY_HINTS: &[(&str, &str)] = &[("%/q", "back"), ("↑↓/jk", "scroll"), ("r", "refresh")];

/// The space between two columns.
const GAP: usize = 2;
/// The selection mark and the state mark, each with a space.
const MARKS: usize = 4;
/// The least width of the two columns of the agents: `■2 □1` and `◆2 ■8 □3`.
const MIN_ROOT: usize = 5;
const MIN_WORKERS: usize = 8;
/// The width of both columns with `unresponsive · last: no agents`.
const AGENTS: usize = 30;
/// The text of a target or a machine without a good check for some time.
const SLOW: &str = "slow";
const UNRESPONSIVE: &str = "unresponsive";
/// The width of BEADS with `last: ○12 ◐17 ⊘7`.
const BEADS: usize = 17;
/// The width of `DISK FREE` and of `1023.9 GiB`.
const DISK: usize = 10;
/// A directory with less space shows only below the list.
const MIN_DIRECTORY: usize = 8;

/// The most voyages below the list.
const MAX_VOYAGES: usize = 3;
/// The longest name and the longest reason from a guest.
const MAX_NAME: usize = 40;
const MAX_REASON: usize = 120;

type Text = Vec<Span<'static>>;

pub(super) fn render(overview: &Overview, selector: &Selector, frame: &mut Frame<'_>) {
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
        &fit(title(overview), title_width),
        area.width,
    );

    let inner = Rect::new(area.x + 2, area.y + 1, area.width - 4, area.height - 2);
    let width = usize::from(inner.width);
    let hints = inner.bottom() - 1;
    let hint_keys = match selector.capacity {
        Some(_) => CAPACITY_HINTS,
        None => HINTS,
    };
    buf.set_line(
        inner.x,
        hints,
        &fit(key_hints(hint_keys, width), width),
        inner.width,
    );
    rule(area, hints - 1, buf);
    if let Some(first) = &selector.capacity {
        let area = Rect {
            height: hints - 1 - inner.y,
            ..inner
        };
        capacity::draw(overview, first, area, buf);
        return;
    }

    // Two rules and the keys are not for the list and the details.
    let free = usize::from(inner.height - 3);
    let max_details = if selector.failure.is_some() {
        free - 1
    } else {
        free / 2
    };
    let details = details(overview, selector, width, (max_details, free / 2));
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
    draw_list(overview, selector.selected, list, buf);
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

fn title(overview: &Overview) -> Text {
    let rows = overview.rows();
    let voyages: usize = rows.iter().map(Row::voyage_attention).sum();
    let (mut waiting, mut unresponsive, mut failed) = (0, 0, 0);
    for row in rows {
        let reading = row.reading();
        match reading.condition {
            // These do not tell how many agents wait now.
            Condition::Unresponsive => unresponsive += 1,
            Condition::Failed(_) => failed += 1,
            Condition::Fresh | Condition::Slow => {
                waiting += reading.last_good.map_or(0, |good| good.value.all().waiting);
            }
        }
    }
    let noun = if rows.len() == 1 { "target" } else { "targets" };
    let mut spans = vec![
        Span::styled(" bdm-bridge", Style::new().fg(ACCENT).bold()),
        Span::styled(format!(" · {} {noun}", rows.len()), dim()),
    ];
    if waiting > 0 {
        spans.push(Span::styled(" · ", dim()));
        spans.push(Span::styled(format!("{waiting} waiting"), waiting_style()));
    }
    if voyages > 0 {
        // The voyages whose session already is in the count before stay out.
        let text = match voyages {
            1 => "1 voyage needs you".to_owned(),
            count => format!("{count} voyages need you"),
        };
        spans.push(Span::styled(" · ", dim()));
        spans.push(Span::styled(text, waiting_style()));
    }
    let red = Style::new().fg(RED);
    let (killed, low) = machine::warnings(overview.machines());
    let limits = capacity::exhausted(overview);
    for (count, what, style) in [
        (killed, "new OOM", red.bold()),
        (low, "low memory", waiting_style()),
        (limits, "at limit", waiting_style()),
        (unresponsive, UNRESPONSIVE, red),
        (failed, "failed", red),
    ] {
        if count > 0 {
            spans.push(Span::styled(" · ", dim()));
            spans.push(Span::styled(format!("{count} {what}"), style));
        }
    }
    spans.push(Span::raw(" "));
    spans
}

fn key_hints(hints: &[(&'static str, &'static str)], width: usize) -> Text {
    let mut spans = Vec::new();
    let mut used = 0;
    for (key, label) in hints {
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
    root: usize,
    workers: usize,
    beads: usize,
    disk: usize,
    directory: usize,
}

impl Columns {
    fn new(rows: &[Row], width: usize) -> Self {
        let names = rows
            .iter()
            .map(|row| Span::raw(row.target().name.as_str()).width());
        let name = names
            .max()
            .unwrap_or(0)
            .max("PROJECT".len())
            .min((width / 5).max(8));
        let mut free = width - MARKS - name - GAP;
        // The agents need one column at least. ROOT is the first of the two
        // that a narrow screen drops: an idle worker has finished its work, but
        // an idle project session is usual.
        let agents = free.min((width * 2 / 5).clamp(AGENTS, 36));
        free -= agents;
        let (root, workers) = if agents < MIN_ROOT + GAP + MIN_WORKERS {
            (0, agents)
        } else {
            let root = ((agents - GAP) * 2 / 5).max(MIN_ROOT);
            (root, agents - GAP - root)
        };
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
        Self {
            name,
            root,
            workers,
            beads: take(BEADS, BEADS),
            disk: take(DISK, DISK),
            directory: take(usize::MAX, MIN_DIRECTORY),
        }
    }

    /// The width of ROOT and WORKERS together.
    fn agents(&self) -> usize {
        match self.root {
            0 => self.workers,
            root => root + GAP + self.workers,
        }
    }

    /// Joins the cells of ROOT and WORKERS to one cell.
    fn join_agents(&self, root: Text, workers: Text) -> Text {
        if self.root == 0 {
            return workers;
        }
        let mut spans = padded(root, self.root);
        spans.push(Span::raw(" ".repeat(GAP)));
        spans.extend(workers);
        spans
    }

    /// Joins the cells of one row to a line with the full width.
    fn line(&self, marks: Text, cells: [Text; 5]) -> Text {
        let widths = [
            self.name,
            self.agents(),
            self.beads,
            self.disk,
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
            spans.extend(padded(cell, width));
        }
        spans
    }
}

/// `spans` with exactly `width` columns.
fn padded(spans: Text, width: usize) -> Text {
    let line = fit(spans, width);
    let padding = width - line.width();
    let mut spans = line.spans;
    spans.push(Span::raw(" ".repeat(padding)));
    spans
}

/// One line of the list.
enum Item<'a> {
    Machine(&'a MachineRow),
    /// A target with its index and its machine.
    Target(usize, &'a Row, &'a MachineRow),
}

/// The machines, each with its targets below it.
fn items(overview: &Overview) -> Vec<Item<'_>> {
    let mut items = Vec::new();
    let mut last = None;
    for (index, row) in overview.rows().iter().enumerate() {
        let machine = &overview.machines()[row.machine()];
        if last.replace(row.machine()) != Some(row.machine()) {
            items.push(Item::Machine(machine));
        }
        items.push(Item::Target(index, row, machine));
    }
    items
}

fn draw_list(overview: &Overview, selected: usize, area: Rect, buf: &mut Buffer) {
    let width = usize::from(area.width);
    let columns = Columns::new(overview.rows(), width);
    let mut y = area.y;
    if area.height > 3 {
        let head = |text| vec![Span::styled(text, dim())];
        let cells = [
            head("PROJECT"),
            columns.join_agents(head("ROOT"), head("WORKERS")),
            head("BEADS"),
            head("DISK FREE"),
            head("DIRECTORY"),
        ];
        let marks = vec![Span::raw(" ".repeat(MARKS))];
        buf.set_line(
            area.x,
            y,
            &Line::from(columns.line(marks, cells)),
            area.width,
        );
        y += 1;
    }
    let items = items(overview);
    let visible = usize::from(area.bottom() - y);
    let at = items
        .iter()
        .position(|item| matches!(item, Item::Target(index, ..) if *index == selected))
        .unwrap_or(0);
    // The selected row is in the middle, except near an end of the list.
    let first = at
        .saturating_sub(visible / 2)
        .min(items.len().saturating_sub(visible));
    for item in items.iter().skip(first).take(visible) {
        match item {
            Item::Machine(machine) => {
                buf.set_line(area.x, y, &machine::line(machine, width), area.width);
            }
            Item::Target(index, row, machine) => {
                let line = Line::from(row_line(row, machine, *index == selected, &columns));
                buf.set_line(area.x, y, &line, area.width);
                if *index == selected {
                    let line = Rect::new(area.x, y, area.width, 1);
                    buf.set_style(line, Style::new().bg(SELECTION_BG));
                }
            }
        }
        y += 1;
    }
    // The number of targets, because only a target can have the selection.
    let targets = |items: &[Item<'_>]| {
        let targets = items.iter().filter(|i| matches!(i, Item::Target(..)));
        targets.count()
    };
    let above = targets(&items[..first]);
    let below = targets(&items[(first + visible).min(items.len())..]);
    if above + below > 0 {
        let more = Line::styled(format!(" ↑ {above} · ↓ {below} more "), dim());
        let x = area.right().saturating_sub(height(more.width()));
        buf.set_line(x, area.bottom(), &more, area.width);
    }
}

fn row_line(row: &Row, machine: &MachineRow, selected: bool, columns: &Columns) -> Text {
    let target = row.target();
    let reading = row.reading();
    let (mark, style) = match mark(&reading) {
        ('✕', style) => ('✕', style),
        _ if row.voyage_attention() > 0 => ('◆', waiting_style()),
        mark => mark,
    };
    let (pointer, name) = if selected {
        ("› ", Style::new().fg(AMBER).bold())
    } else {
        ("  ", Style::new())
    };
    columns.line(
        vec![
            Span::styled(pointer, name),
            Span::styled(format!("{mark} "), style),
        ],
        [
            vec![Span::styled(target.name.to_string(), name)],
            agents(&reading, columns),
            beads(row),
            vec![Span::styled(machine::disk_free(row, machine), dim())],
            vec![Span::styled(target.directory.to_string(), dim())],
        ],
    )
}

fn waiting_style() -> Style {
    Style::new().fg(AMBER).add_modifier(Modifier::BOLD)
}

/// The mark of the most important state of a target.
fn mark(reading: &Reading<'_, Agents>) -> (char, Style) {
    if !reading.is_answering() {
        return ('✕', Style::new().fg(RED));
    }
    let Some(good) = reading.last_good else {
        return ('·', dim());
    };
    let states = states(&good.value.all());
    let first = states.into_iter().find(|state| state.count > 0);
    first.map_or((' ', dim()), |state| (state.glyph, state.style))
}

/// The number of agents in one state.
struct State {
    count: usize,
    glyph: char,
    label: &'static str,
    style: Style,
}

/// The states with the most important first. This is the only list of the
/// glyphs.
fn states(counts: &AgentCounts) -> [State; 5] {
    [
        (counts.waiting, '◆', "waiting", waiting_style()),
        (counts.running, '■', "running", Style::new().fg(GREEN)),
        (counts.starting, '◧', "starting", Style::new().fg(TEAL)),
        (counts.idle, '□', "idle", Style::new().fg(TEAL)),
        (counts.unknown, '?', "unknown", dim()),
    ]
    .map(|(count, glyph, label, style)| State {
        count,
        glyph,
        label,
        style,
    })
}

/// The counts that are not zero, for example `◆2 ■8 □3`.
fn glyphs(counts: &AgentCounts) -> Text {
    let mut spans = Vec::new();
    for state in states(counts).into_iter().filter(|state| state.count > 0) {
        if !spans.is_empty() {
            spans.push(Span::raw(" "));
        }
        let text = format!("{}{}", state.glyph, state.count);
        spans.push(Span::styled(text, state.style));
    }
    spans
}

/// The counts that are not zero, for example `2 waiting, 8 running`.
fn words(counts: &AgentCounts) -> String {
    let states = states(counts).into_iter().filter(|state| state.count > 0);
    let words: Vec<_> = states
        .map(|state| format!("{} {}", state.count, state.label))
        .collect();
    words.join(", ")
}

/// The agents of a target for the columns ROOT and WORKERS.
fn agents(reading: &Reading<'_, Agents>, columns: &Columns) -> Text {
    let red = Style::new().fg(RED);
    let slow = Span::styled(SLOW, Style::new().fg(AMBER));
    let state = match reading.condition {
        Condition::Fresh => None,
        Condition::Slow => Some(slow.clone()),
        Condition::Unresponsive => Some(Span::styled(UNRESPONSIVE, red)),
        Condition::Failed(error) => Some(Span::styled(short(error), red)),
    };
    let Some(good) = reading.last_good else {
        return vec![state.unwrap_or_else(|| Span::styled("not checked yet", dim()))];
    };
    let all = good.value.all();
    let none = all == AgentCounts::default();
    if reading.is_current && !none {
        let mut workers = glyphs(&good.value.workers());
        if state.is_some() {
            // The counts stay at their position, and a cut keeps `slow`.
            let space = columns.workers.saturating_sub(SLOW.len() + 1);
            workers = fit(workers, space).spans;
            if !workers.is_empty() {
                workers.push(Span::raw(" "));
            }
            workers.push(slow);
        }
        return columns.join_agents(glyphs(&good.value.project), workers);
    }
    let mut spans: Text = state.into_iter().collect();
    if !spans.is_empty() {
        spans.push(Span::styled(" · ", dim()));
    }
    if !reading.is_current {
        spans.push(Span::styled("last: ", dim()));
    }
    if none {
        spans.push(Span::styled("no agents", dim()));
    } else {
        // Old counts have no colors. Both columns are one sum here, because
        // the text before it uses the space.
        let old = glyphs(&all).into_iter();
        spans.extend(old.map(|span| span.style(dim())));
    }
    spans
}

/// The beads of a target for the column BEADS: ready, in progress and blocked.
/// The glyphs are those of the tree of `bdm`. Without counts, the column is
/// empty, and the details have the reason.
fn beads(row: &Row) -> Text {
    let reading = row.beads_reading();
    let has_reason = matches!(reading.condition, Condition::Failed(_));
    if has_reason && row.beads_error().is_some() {
        return Vec::new();
    }
    let Some(good) = reading.last_good else {
        return Vec::new();
    };
    let counts = &good.value;
    let mut spans = Vec::new();
    for (count, glyph, style) in [
        (counts.ready, '○', Style::new()),
        (counts.in_progress, '◐', Style::new().fg(AMBER)),
        (counts.blocked, '⊘', Style::new().fg(RED)),
    ] {
        if count > 0 {
            if !spans.is_empty() {
                spans.push(Span::raw(" "));
            }
            spans.push(Span::styled(format!("{glyph}{count}"), style));
        }
    }
    if spans.is_empty() {
        // An empty column tells that the counts are absent.
        spans.push(Span::styled("none open", dim()));
    }
    if !reading.is_current {
        spans = spans.into_iter().map(|span| span.style(dim())).collect();
        spans.insert(0, Span::styled("last: ", dim()));
    }
    spans
}

/// All counts in words, and the reason when the last check has none.
fn bead_texts(row: &Row) -> Vec<String> {
    let mut texts = Vec::new();
    if let Some(error) = row.beads_error() {
        texts.push(format!("bead counts not available: {error}"));
    }
    if let Some(good) = row.beads().last_good() {
        let BeadCounts {
            ready,
            in_progress,
            blocked,
            open,
            deferred,
            closed,
            ..
        } = good.value;
        // The counts can be older than the agents.
        let agents = row.state().last_good();
        let time = if agents.is_some_and(|agents| agents.at == good.at) {
            String::new()
        } else {
            format!(" at {}", good.at)
        };
        texts.push(format!(
            "beads{time}: {ready} ready, {in_progress} in progress, {blocked} blocked, \
             {open} open, {deferred} deferred, {closed} closed"
        ));
    }
    texts
}

/// A text of the guest: at most `max` characters, and without a character that can change the
/// screen or that does not show.
fn guest_text(text: &str, max: usize) -> String {
    let safe = |c: char| {
        if c == ' ' || c.is_ascii_graphic() {
            c
        } else {
            '?'
        }
    };
    let mut short: String = text.chars().take(max).map(safe).collect();
    if text.chars().count() > max {
        short.push('…');
    }
    short
}

/// The voyages: a line with the counts, then those that are first. A project
/// without a voyage has no line.
fn voyage_texts(row: &Row) -> Vec<(String, Style)> {
    let mut texts = Vec::new();
    let reading = row.voyages_reading();
    let Some(good) = reading.last_good else {
        return texts;
    };
    let all = &good.value;
    let count = |is_it: &dyn Fn(&Voyage) -> bool| all.voyages.iter().filter(|v| is_it(v)).count();
    let parts = [
        (count(&|v| v.needs_operator()) as u64, "need you"),
        (count(&|v| v.need == Some(Need::Paused)) as u64, "paused"),
        (count(&|v| v.need.is_none()) as u64, "running"),
        (all.more, "more"),
        (all.finished, "finished in 24 h"),
        (all.failed, "failed in 24 h"),
        (all.unreadable, "not readable"),
    ];
    let parts: Vec<_> = parts
        .into_iter()
        .filter(|(count, _)| *count > 0)
        .map(|(count, what)| format!("{count} {what}"))
        .collect();
    if parts.is_empty() {
        return texts;
    }
    let old = if reading.is_current {
        String::new()
    } else {
        format!(" at {}, perhaps old", good.at)
    };
    texts.push((format!("voyages{old}: {}", parts.join(", ")), dim()));
    for voyage in all.voyages.iter().take(MAX_VOYAGES) {
        let issue = guest_text(voyage.issue.as_deref().unwrap_or("?"), MAX_NAME);
        let mut text = format!(
            "  {issue} {} · {}/{} {} · attempt {}",
            voyage.label(),
            voyage.step,
            voyage.steps,
            guest_text(&voyage.navpoint, MAX_NAME),
            voyage.attempt
        );
        if voyage.implementation_finished {
            text.push_str(" · implementation finished, voyage not");
        }
        if let Some(reason) = &voyage.reason {
            text.push_str(&format!(" · {}", guest_text(reason, MAX_REASON)));
        }
        let style = if reading.is_current && voyage.needs_operator() {
            text.push_str(" · ⏎, then W");
            Style::new().fg(AMBER)
        } else {
            dim()
        };
        texts.push((text, style));
    }
    texts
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
        CheckError::NoResources => "resources not available",
        CheckError::NoBeadCounts => "bead counts not available",
        CheckError::NoVoyages => "voyages not available",
        CheckError::NoCapacity => "limits not available",
    }
}

/// The lines below the list: the last failure, then the selected target and
/// its machine with all their values. They have three lines or more, when
/// `max` permits it. The machine has only the space until the second limit.
fn details(
    overview: &Overview,
    selector: &Selector,
    width: usize,
    (max, max_with_machine): (usize, usize),
) -> Vec<Line<'static>> {
    let error = Style::new().fg(RED);
    let mut texts = Vec::new();
    let mut machine = Vec::new();
    if let Some(failure) = &selector.failure {
        texts.push((format!("✕ {failure}"), error));
    }
    match overview.rows().get(selector.selected) {
        Some(row) => {
            let target = row.target();
            texts.push((
                format!(
                    "{} · {} · {} · {}",
                    target.name, target.transport, target.machine, target.directory
                ),
                Style::new(),
            ));
            if let CheckState::Failed { error: reason, .. } = row.state() {
                texts.push((format!("Check failed: {reason}"), error));
            }
            texts.push((check_text(row), dim()));
            texts.extend(voyage_texts(row));
            machine = machine::details(row, &overview.machines()[row.machine()]);
        }
        None => texts.push(("The configuration has no targets.".to_owned(), dim())),
    }
    let mut lines = wrap_lines(&texts, width, max);
    let space = max_with_machine.saturating_sub(lines.len());
    lines.extend(wrap_lines(&machine, width, space));
    lines.resize(lines.len().max(max.min(3)), Line::default());
    lines
}

/// Breaks `texts` into at most `max` lines. A cut end has the mark `…`.
fn wrap_lines(texts: &[(String, Style)], width: usize, max: usize) -> Vec<Line<'static>> {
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
    lines
}

/// The time and all counts of the last good check.
fn check_text(row: &Row) -> String {
    let Some(good) = row.state().last_good() else {
        return "No good check yet".to_owned();
    };
    let kinds: Vec<_> = [
        ("project sessions", &good.value.project),
        ("bead agents", &good.value.beads),
        ("review agents", &good.value.reviews),
    ]
    .into_iter()
    .filter(|(_, counts)| **counts != AgentCounts::default())
    .map(|(kind, counts)| format!("{kind}: {}", words(counts)))
    .collect();
    let agents = if kinds.is_empty() {
        "no agents".to_owned()
    } else {
        kinds.join(" · ")
    };
    let mut texts = vec![format!("Last good check {}", good.at), agents];
    texts.extend(bead_texts(row));
    if let Some(error) = row.voyages_error() {
        texts.push(format!("voyages not available: {error}"));
    }
    texts.join(" · ")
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

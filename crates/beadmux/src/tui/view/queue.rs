//! The Queue panel (ARCHITECTURE 8.30): the use of the agent slots, the
//! entries, and the bead that `+` adds. The form of an add or of an approval
//! is a dialog.

use std::ops::Range;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};

use beadmux_core::decisions::clean_line;

use super::decisions::rule;
use super::form::radio;
use super::overlay::{dialog, mark_hidden};
use super::start::promotion;
use crate::cli::queue::adder_text;
use crate::tui::app::App;
use crate::tui::queue::{FormKind, QueueField, QueueForm, entry_lines, header, title};
use crate::tui::text::{self, DocLine};
use crate::tui::theme;

/// The width of the form.
const FORM_WIDTH: u16 = 76;
/// The columns before a value of the form: the pointer and the label.
const LABEL: usize = 11;
/// With fewer rows, the panel has no footer and no rules.
const FOOTER_ROWS: u16 = 8;

/// The parts of the panel in its area.
pub struct PanelRows {
    header: Vec<Line<'static>>,
    /// The panel has the rules and the line of `+`.
    roomy: bool,
    /// The rows of the entries.
    list: Rect,
    lines: Vec<Line<'static>>,
    /// The lines of each entry.
    entries: Vec<Range<usize>>,
    /// The selected entry. `None` without the focus.
    selected: Option<usize>,
    /// The first line on the screen.
    first: usize,
}

impl PanelRows {
    pub fn new(app: &App, area: Rect) -> Self {
        let width = usize::from(area.width);
        let roomy = area.height >= FOOTER_ROWS;
        let header = header(&app.queue);
        // The entries keep at least one row, and half of a panel with room.
        let (mut header, most) = if roomy {
            (text::wrap(&header, width), area.height / 2)
        } else {
            let cut = |line: DocLine| super::fit(Line::from(line.spans), area.width);
            let lines = header.into_iter().map(cut).collect();
            (lines, area.height.saturating_sub(1))
        };
        header.truncate(usize::from(most));
        // Two rules and the line of `+`.
        let above = header.len() + usize::from(roomy);
        let above = u16::try_from(above).unwrap_or(area.height);
        let below = if roomy { 2 } else { 0 };
        let list = Rect::new(
            area.x,
            area.y + above,
            area.width,
            area.height.saturating_sub(above + below),
        );
        let queue = &app.queue;
        let selected = queue.cursor.index(&queue.record.entries);
        let selected = selected.filter(|_| queue.focus);
        let (lines, entries) = entry_lines(app, selected, width);
        // The selected entry stays on the screen, from its first line.
        let first = selected
            .and_then(|index| entries.get(index))
            .map_or(0, |entry| {
                let height = usize::from(list.height);
                entry.end.saturating_sub(height).min(entry.start)
            });
        Self {
            header,
            roomy,
            list,
            lines,
            entries,
            selected,
            first,
        }
    }

    /// The entry on the screen row `y`.
    pub fn entry_at(&self, y: u16) -> Option<usize> {
        if !(self.list.y..self.list.bottom()).contains(&y) {
            return None;
        }
        let line = self.first + usize::from(y - self.list.y);
        self.entries.iter().position(|entry| entry.contains(&line))
    }
}

/// Draws the panel and its title. During the focus, a band shows the selected
/// entry.
pub fn render(app: &App, area: Rect, buf: &mut Buffer) {
    let title = text::truncate(&title(&app.queue), usize::from(area.width) + 1);
    let title = Line::styled(title, theme::accent());
    buf.set_line(area.x - 1, area.y - 1, &title, area.width + 1);
    let rows = PanelRows::new(app, area);
    let list = rows.list;
    for (y, line) in (area.y..).zip(&rows.header) {
        buf.set_line(area.x, y, line, area.width);
    }
    if rows.roomy {
        rule(area.x, list.y - 1, area.width, buf);
        rule(area.x, list.bottom(), area.width, buf);
        let line = super::fit(add_line(app), area.width);
        buf.set_line(area.x, list.bottom() + 1, &line, area.width);
    }
    if rows.lines.is_empty() && list.height > 0 {
        let line = Line::styled("The queue is empty.", theme::dim());
        buf.set_line(list.x, list.y, &line, list.width);
    }
    let selected = rows.selected.and_then(|index| rows.entries.get(index));
    let shown = rows.lines.iter().enumerate().skip(rows.first);
    for (y, (index, line)) in (list.y..list.bottom()).zip(shown) {
        if selected.is_some_and(|entry| entry.contains(&index)) {
            let band = Rect::new(list.x - 1, y, list.width + 2, 1);
            buf.set_style(band, Style::new().bg(theme::SELECTION_BG));
        }
        buf.set_line(list.x, y, line, list.width);
    }
    let end = rows.first + usize::from(list.height);
    super::more(rows.lines.len().saturating_sub(end), list, buf);
}

/// The line that tells what `+` adds.
fn add_line(app: &App) -> Line<'static> {
    let (name, title) = match (app.picked_count(), app.queue_bead()) {
        (0, None) => {
            let text = "Select a bead in the tree, or pick beads, to add them here.";
            return Line::styled(text, theme::dim());
        }
        (0, Some(bead)) => (bead.id.to_string(), clean_line(&bead.title)),
        (1, _) => ("1 picked bead".to_owned(), String::new()),
        (count, _) => (format!("{count} picked beads"), String::new()),
    };
    Line::from(vec![
        Span::styled("+", theme::accent()),
        Span::styled(" adds ", theme::dim()),
        Span::raw(name),
        Span::styled(format!("  {title}"), theme::dim()),
    ])
}

/// The rows of a form in the width of the screen.
struct FormRows {
    title: String,
    lines: Vec<Line<'static>>,
    /// The columns of a value.
    field: usize,
    /// The rows of the active field.
    active: Range<usize>,
    /// The rows of the selected choice of the active field.
    choice: Range<usize>,
}

impl FormRows {
    fn new(form: &QueueForm, screen: Rect) -> Self {
        // The border and the padding of the dialog.
        let inner = usize::from(FORM_WIDTH.min(screen.width.saturating_sub(4))).saturating_sub(4);
        let mut rows = Self {
            title: String::new(),
            lines: Vec::new(),
            field: inner.saturating_sub(LABEL).max(1),
            active: 0..0,
            choice: 0..0,
        };
        // An agent can write the title and the ids.
        let title = clean_line(&form.title);
        if !title.is_empty() {
            let title = DocLine::new(vec![Span::styled(title, theme::dim())]);
            rows.lines = text::wrap(&[title], inner);
        }
        let title = match &form.kind {
            FormKind::Add { done, next, .. } => {
                let count = done.len() + 1 + next.len();
                let place = match count {
                    1 => String::new(),
                    _ => format!(" · {} of {count}", done.len() + 1),
                };
                format!("Add {} to the queue{place}", form.bead)
            }
            FormKind::Approve(entry) => {
                let adder = Span::raw(clean_line(adder_text(&entry.added_by)));
                rows.push("Added by", false, vec![vec![adder]]);
                format!("Approve {}", form.bead)
            }
        };
        rows.title = format!(" {} ", clean_line(&title));
        if let FormKind::Add { dropped: true, .. } = form.kind {
            let text = "This bead is not picked now. Enter skips it.";
            let note = DocLine::new(vec![Span::styled(text, theme::work())]);
            rows.lines.extend(text::wrap(&[note], inner));
        }
        let names = std::iter::once("Default".to_owned())
            .chain(form.agents.iter().map(|(_, name)| name.clone()));
        let agents = radio(names, |i| i == form.agent, rows.field);
        rows.push("Agent", form.field == QueueField::Agent, agents);
        let stage = promotion(&form.values, form.promote, rows.field, usize::MAX);
        rows.push("Promote", form.field == QueueField::Promote, stage);
        rows
    }

    /// Adds a field with its label. A value that is too wide continues in the
    /// next rows.
    fn push(&mut self, label: &str, active: bool, values: Vec<Vec<Span<'static>>>) {
        let start = self.lines.len();
        for value in values {
            let has = |glyph: char| value.iter().any(|span| span.content.starts_with(glyph));
            let selected = has('●');
            // The name of a choice starts after its glyph.
            let indent = if selected || has('○') { 2 } else { 0 };
            let first = self.lines.len();
            for line in text::wrap(&[DocLine::new(value).indented(indent)], self.field) {
                let mut spans = if self.lines.len() == start {
                    let (pointer, style) = if active {
                        ("› ", theme::accent_bold())
                    } else {
                        ("  ", theme::dim())
                    };
                    vec![
                        Span::styled(pointer, style),
                        Span::styled(text::pad(label, LABEL - 2), style),
                    ]
                } else {
                    vec![Span::raw(" ".repeat(LABEL))]
                };
                spans.extend(line.spans);
                self.lines.push(Line::from(spans));
            }
            if active && selected {
                self.choice = first..self.lines.len();
            }
        }
        if active {
            self.active = start..self.lines.len();
        }
    }

    /// The first row on a screen with `height` rows for the form: the row of
    /// `PgUp` and `PgDn`, else the row that shows the active field. When this
    /// field is higher than the screen, its selected choice is visible.
    fn top(&self, form: &QueueForm, height: usize) -> usize {
        let top = form.scroll.unwrap_or_else(|| {
            if self.active.len() <= height {
                return self.active.end.saturating_sub(height);
            }
            let choice = self.choice.end.saturating_sub(height);
            self.active.start.max(choice.min(self.choice.start))
        });
        top.min(self.lines.len().saturating_sub(height))
    }
}

/// The most rows of a form on the screen, without the border.
fn form_height(screen: Rect) -> usize {
    usize::from(screen.height.saturating_sub(4))
}

/// The first row of the form after `PgDn` (`down`) or `PgUp`. One row of the
/// last page stays.
pub fn scrolled(form: &QueueForm, screen: Rect, down: bool) -> usize {
    let rows = FormRows::new(form, screen);
    let height = form_height(screen);
    let top = rows.top(form, height);
    let step = height.saturating_sub(1).max(1);
    if down {
        (top + step).min(rows.lines.len().saturating_sub(height))
    } else {
        top.saturating_sub(step)
    }
}

/// The form: the bead, who added the entry of an approval, and the fields.
pub(super) fn render_form(form: &QueueForm, area: Rect, buf: &mut Buffer) {
    let rows = FormRows::new(form, area);
    let height = form_height(area);
    let top = rows.top(form, height);
    let below = rows.lines.len().saturating_sub(top + height);
    let end = rows.lines.len() - below;
    let shown = &rows.lines[top..end];
    let color = theme::ACCENT_BRIGHT;
    let inner = dialog(area, buf, &rows.title, color, FORM_WIDTH, shown);
    mark_hidden(inner, buf, top, below);
}

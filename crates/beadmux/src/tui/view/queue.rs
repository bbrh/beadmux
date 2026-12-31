//! The queue window (`Q`, ARCHITECTURE 8.30): a box with the use of the agent
//! slots, the entries, and the bead that `+` adds. The form of an add or of an
//! approval is a dialog over it.

use std::ops::Range;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Widget};

use beadmux_core::decisions::clean_line;

use super::decisions::rule;
use super::form::radio;
use super::overlay::{dialog, mark_hidden};
use super::start::promotion;
use crate::cli::queue::adder_text;
use crate::tui::app::App;
use crate::tui::queue::{FormKind, QueueField, QueueForm, QueueWindow, entry_lines, header, title};
use crate::tui::text::{self, DocLine};
use crate::tui::theme;

/// The largest width of the window.
const MAX_WIDTH: u16 = 104;
/// The width of the form.
const FORM_WIDTH: u16 = 76;
/// The columns before a value of the form: the pointer and the label.
const LABEL: usize = 11;
/// With fewer rows, the window has no footer and no rules.
const FOOTER_ROWS: u16 = 8;

/// Draws the window. The box stays above the status bar, so its hints stay on
/// the screen.
pub fn render(app: &App, window: &QueueWindow, area: Rect, buf: &mut Buffer) {
    let width = MAX_WIDTH.min(area.width.saturating_sub(4));
    let frame = Rect::new(
        area.x + (area.width - width) / 2,
        area.y + 1,
        width,
        area.height.saturating_sub(4),
    );
    let color = Style::new().fg(theme::ACCENT_BRIGHT);
    Clear.render(frame, buf);
    let title = text::truncate(&title(&app.queue), usize::from(width.saturating_sub(2)));
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(color)
        .title(Line::styled(title, color))
        .render(frame, buf);
    // The border, and one column of space at each side.
    let inner = Rect::new(
        frame.x + 2,
        frame.y + 1,
        frame.width.saturating_sub(4),
        frame.height.saturating_sub(2),
    );
    let roomy = inner.height >= FOOTER_ROWS;
    let mut list = inner;

    // At least one row stays for the entries.
    let most = usize::from(inner.height.saturating_sub(1));
    for line in header(&app.queue).into_iter().take(most) {
        buf.set_line(list.x, list.y, &super::fit(line, list.width), list.width);
        list.y += 1;
        list.height -= 1;
    }
    if roomy {
        rule(list.x, list.y, list.width, buf);
        list.y += 1;
        list.height -= 1;
    }
    let question = window.removing.as_ref().map(|bead| {
        Line::from(vec![
            Span::raw("Remove "),
            Span::styled(clean_line(bead), theme::accent()),
            Span::raw(" from the queue? y/n"),
        ])
    });
    if question.is_some() || roomy {
        let line = question.unwrap_or_else(|| add_line(app));
        let y = list.bottom().saturating_sub(1);
        Clear.render(Rect::new(list.x, y, list.width, 1), buf);
        buf.set_line(list.x, y, &super::fit(line, list.width), list.width);
        list.height -= 1;
        if roomy {
            rule(list.x, y - 1, list.width, buf);
            list.height -= 1;
        }
    }

    let index = window.index(&app.queue.record.entries);
    let (lines, selected) = entry_lines(app, index, usize::from(list.width));
    if lines.is_empty() {
        let line = Line::styled("The queue is empty.", theme::dim());
        if list.height > 0 {
            buf.set_line(list.x, list.y, &line, list.width);
        }
    }
    // The selected entry stays on the screen, from its first line.
    let height = usize::from(list.height);
    let first = selected.end.saturating_sub(height).min(selected.start);
    let shown = lines.iter().skip(first);
    for (y, line) in (list.y..list.bottom()).zip(shown) {
        buf.set_line(list.x, y, line, list.width);
    }
    if roomy {
        super::more(lines.len().saturating_sub(first + height), list, buf);
    }
    if let Some(form) = &window.form {
        render_form(form, area, buf);
    }
}

/// The line that tells what `+` adds.
fn add_line(app: &App) -> Line<'static> {
    let (name, title) = match (app.picked_count(), app.selected_bead()) {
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
fn render_form(form: &QueueForm, area: Rect, buf: &mut Buffer) {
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

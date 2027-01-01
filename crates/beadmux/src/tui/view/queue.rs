//! The panel of the Queue row (ARCHITECTURE 8.30), and the form of an approval.

use std::ops::Range;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

use beadmux_core::decisions::clean_line;

use super::fields::{label, radio};
use super::overlay::{dialog, mark_hidden};
use super::start::promotion;
use crate::cli::queue::adder_text;
use crate::tui::app::App;
use crate::tui::queue::{QueueField, QueueForm, header, title};
use crate::tui::runs::{Filter, Window, list};
use crate::tui::text::{self, DocLine};
use crate::tui::theme;

/// The width of the form.
const FORM_WIDTH: u16 = 76;
/// The columns before a value of the form: the pointer and the label.
const LABEL: usize = 12;
/// Draws the panel of the Queue row: the use of the agent slots and the queued
/// runs of the model. The keys for them are in the runs (`Q`).
pub fn render(app: &App, area: Rect, buf: &mut Buffer) {
    let title = text::truncate(&title(&app.queue), usize::from(area.width) + 1);
    let title = Line::styled(title, theme::accent());
    buf.set_line(area.x - 1, area.y - 1, &title, area.width + 1);
    let mut docs = vec![DocLine::new(vec![
        Span::styled("⏎", theme::accent()),
        Span::styled(" or Q opens the queue and its keys.", theme::dim()),
    ])];
    docs.extend(header(&app.queue));
    docs.push(DocLine::blank());
    if let Some(found) = &app.runs {
        let rows = Window::of_filter(None, Filter::QUEUED, None).rows(found);
        if rows.is_empty() {
            let text = "The queue is empty.";
            docs.push(DocLine::new(vec![Span::styled(text, theme::dim())]));
        }
        docs.extend(list(app, &rows, None).into_iter().flatten());
    }
    let lines = text::wrap(&docs, usize::from(area.width));
    for (y, line) in (area.y..area.bottom()).zip(&lines) {
        buf.set_line(area.x, y, line, area.width);
    }
    let hidden = lines.len().saturating_sub(usize::from(area.height));
    super::more(hidden, area, buf);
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
        let adder = Span::raw(clean_line(adder_text(&form.entry.added_by)));
        rows.push("Added by", false, vec![vec![adder]]);
        rows.title = format!(" Approve {} ", clean_line(&form.entry.bead));
        let names = std::iter::once("Default".to_owned())
            .chain(form.agents.iter().map(|(_, name)| name.clone()));
        let agents = radio(names, |i| i == form.agent, rows.field);
        rows.push("Agent", form.field == QueueField::Agent, agents);
        let stage = promotion(&form.values, form.promote, rows.field, usize::MAX);
        rows.push("Finish at", form.field == QueueField::Promote, stage);
        rows
    }

    /// Adds a field with its label. A value that is too wide continues in the
    /// next rows.
    fn push(&mut self, name: &str, active: bool, values: Vec<Vec<Span<'static>>>) {
        let start = self.lines.len();
        for value in values {
            let has = |glyph: char| value.iter().any(|span| span.content.starts_with(glyph));
            let selected = has('●');
            // The name of a choice starts after its glyph.
            let indent = if selected || has('○') { 2 } else { 0 };
            let first = self.lines.len();
            for line in text::wrap(&[DocLine::new(value).indented(indent)], self.field) {
                let mut spans = if self.lines.len() == start {
                    label(name, active, LABEL - 2).to_vec()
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

/// The form: the bead, who added the entry, and the fields.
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

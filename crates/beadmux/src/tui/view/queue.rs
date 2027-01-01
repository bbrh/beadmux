//! The panel of the Queue row (ARCHITECTURE 8.30), and the form of an approval.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

use beadmux_core::decisions::clean_line;

use super::fields::{Rows, paged, radio};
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

/// The rows of the form in the width of the screen.
fn form_rows(form: &QueueForm, screen: Rect) -> Rows {
    // The border and the padding of the dialog.
    let inner = usize::from(FORM_WIDTH.min(screen.width.saturating_sub(4))).saturating_sub(4);
    let mut rows = Rows::new(["Added by", "Agent", "Finish at"], inner);
    let field = rows.field;
    // An agent can write the title and the ids.
    let title = clean_line(&form.title);
    if !title.is_empty() {
        let title = DocLine::new(vec![Span::styled(title, theme::dim())]);
        rows.lines = text::wrap(&[title], inner);
    }
    let adder = Span::raw(clean_line(adder_text(&form.entry.added_by)));
    rows.push("Added by", false, None, in_full(vec![vec![adder]], field));
    let names = std::iter::once("Default".to_owned())
        .chain(form.agents.iter().map(|(_, name)| name.clone()));
    let agents = radio(names, |i| i == form.agent, field);
    let active = form.field == QueueField::Agent;
    rows.push("Agent", active, None, in_full(agents, field));
    let stage = promotion(&form.values, form.promote, field, usize::MAX);
    let active = form.field == QueueField::Promote;
    rows.push("Finish at", active, None, in_full(stage, field));
    rows
}

/// The rows of a value. Text that is too wide continues in the next row, below
/// the name of its choice.
fn in_full(values: Vec<Vec<Span<'static>>>, width: usize) -> Vec<Vec<Span<'static>>> {
    let values = values.into_iter().flat_map(|value| {
        let is_choice = value.iter().any(|s| s.content.starts_with(['●', '○']));
        let indent = if is_choice { 2 } else { 0 };
        text::wrap(&[DocLine::new(value).indented(indent)], width)
    });
    values.map(|line| line.spans).collect()
}

/// The most rows of a form on the screen, without the border.
fn form_height(screen: Rect) -> usize {
    usize::from(screen.height.saturating_sub(4))
}

/// The first row of the form after `PgDn` (`down`) or `PgUp`.
pub fn scrolled(form: &QueueForm, screen: Rect, down: bool) -> usize {
    let rows = form_rows(form, screen);
    let height = form_height(screen);
    let top = rows.top(form.scroll, height);
    paged(top, rows.lines.len(), height, down)
}

/// The form: the bead, who added the entry, and the fields.
pub(super) fn render_form(form: &QueueForm, area: Rect, buf: &mut Buffer) {
    let rows = form_rows(form, area);
    let height = form_height(area);
    let top = rows.top(form.scroll, height);
    let title = format!(" Approve {} ", clean_line(&form.entry.bead));
    let below = rows.lines.len().saturating_sub(top + height);
    let end = rows.lines.len() - below;
    let shown = &rows.lines[top..end];
    let color = theme::ACCENT_BRIGHT;
    let inner = dialog(area, buf, &title, color, FORM_WIDTH, shown);
    mark_hidden(inner, buf, top, below);
}

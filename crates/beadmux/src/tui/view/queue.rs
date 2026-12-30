//! The queue window (`Q`, ARCHITECTURE 8.30): a box with the use of the agent
//! slots, the entries, and the bead that `+` adds. The form of an add or of an
//! approval is a dialog over it.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Widget};

use beadmux_core::decisions::clean_line;

use super::decisions::rule;
use super::form::radio;
use super::overlay::dialog;
use super::start::promotion;
use crate::cli::queue::{adder_text, agent_text};
use crate::tui::app::App;
use crate::tui::queue::{FormKind, QueueField, QueueForm, QueueWindow, entry_lines, header, title};
use crate::tui::{text, theme};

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

/// The form: the bead, the fields, and for an approval the choices of the
/// agent that added the entry.
fn render_form(form: &QueueForm, area: Rect, buf: &mut Buffer) {
    // The border and the padding of the dialog.
    let inner = usize::from(FORM_WIDTH.min(area.width.saturating_sub(4))).saturating_sub(4);
    let field = inner.saturating_sub(LABEL).max(1);
    let mut lines = Vec::new();
    if !form.title.is_empty() {
        let title = text::truncate(&clean_line(&form.title), inner);
        lines.push(Line::styled(title, theme::dim()));
    }
    let title = match &form.kind {
        FormKind::Add { done, next, .. } => {
            let count = done.len() + 1 + next.len();
            let place = match count {
                1 => String::new(),
                _ => format!("· {} of {count} ", done.len() + 1),
            };
            let names = std::iter::once("Default".to_owned())
                .chain(form.agents.iter().map(|(_, name)| name.clone()));
            let rows = radio(names, |i| i == form.agent, field);
            push(&mut lines, "Agent", form.field == QueueField::Agent, rows);
            format!(" Add {} to the queue {place}", form.bead)
        }
        FormKind::Approve(entry) => {
            let value = |text: &str| vec![vec![Span::raw(clean_line(text))]];
            push(
                &mut lines,
                "Added by",
                false,
                value(adder_text(&entry.added_by)),
            );
            push(&mut lines, "Agent", false, value(agent_text(entry)));
            format!(" Approve {} ", form.bead)
        }
    };
    let rows = promotion(&form.values, form.promote, field);
    push(
        &mut lines,
        "Promote",
        form.field == QueueField::Promote,
        rows,
    );
    dialog(
        area,
        buf,
        &clean_title(&title),
        theme::ACCENT_BRIGHT,
        FORM_WIDTH,
        &lines,
    );
}

/// A title with a space at each end.
fn clean_title(title: &str) -> String {
    format!(" {} ", clean_line(title))
}

/// Adds the rows of a field with its label.
fn push(lines: &mut Vec<Line<'static>>, label: &str, active: bool, rows: Vec<Vec<Span<'static>>>) {
    for (i, row) in rows.into_iter().enumerate() {
        let (pointer, style) = if active {
            ("› ", theme::accent_bold())
        } else {
            ("  ", theme::dim())
        };
        let mut spans = if i == 0 {
            vec![
                Span::styled(pointer, style),
                Span::styled(text::pad(label, LABEL - 2), style),
            ]
        } else {
            vec![Span::raw(" ".repeat(LABEL))]
        };
        spans.extend(row);
        lines.push(Line::from(spans));
    }
}

//! The decision inbox (`i`, ARCHITECTURE 8.22): a box with the rows, the
//! detail of the selected row, and the input line of an answer.

use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Widget};

use super::overlay::input_span;
use crate::tui::app::App;
use crate::tui::decisions::{
    Inbox, Row, RowKey, detail_lines, empty_text, id_width, layout, list_line, title,
};
use crate::tui::text::{self, DocLine};
use crate::tui::theme;

/// Draws the inbox. Returns the cursor position of the input line.
pub fn render(app: &App, inbox: &Inbox, area: Rect, buf: &mut Buffer) -> Option<Position> {
    let (sessions, now) = (app.sessions.as_slice(), app.clock);
    let rows = inbox.rows(sessions, now);
    let keys: Vec<RowKey> = rows.iter().map(Row::key).collect();
    let areas = layout(area, rows.len(), inbox.prompt.is_some());
    let color = Style::new().fg(theme::ACCENT_BRIGHT);
    Clear.render(areas.frame, buf);
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(color)
        .title(Line::styled(title(inbox, sessions), color))
        .render(areas.frame, buf);

    if let Some(field) = areas.prompt {
        rule(field.x, field.y.saturating_sub(1), field.width, buf);
    }
    let list = areas.list;
    if rows.is_empty() {
        let (text, style) = empty_text(inbox);
        let doc = DocLine::new(vec![Span::styled(text, style)]);
        let lines = text::wrap(&[doc], usize::from(list.width));
        let bottom = areas.detail.bottom();
        for (y, line) in (list.y..bottom).zip(&lines) {
            buf.set_line(list.x, y, line, list.width);
        }
    } else {
        let selected = inbox.index(&keys);
        let height = usize::from(list.height);
        // The selected row stays in the window of the list.
        let first = (selected + 1).saturating_sub(height);
        let width = id_width(&rows);
        let shown = rows.iter().enumerate().skip(first).take(height);
        for (y, (index, row)) in (list.y..list.bottom()).zip(shown) {
            let line = list_line(row, index == selected, width, sessions, now);
            buf.set_line(list.x, y, &line, list.width);
        }
        rule(list.x, list.bottom(), list.width, buf);
        let hidden = rows.len().saturating_sub(first + height);
        if hidden > 0 {
            let more = Line::styled(format!(" ↓ {hidden} more "), theme::faint());
            let more_width = u16::try_from(more.width()).unwrap_or(0);
            let x = list.right().saturating_sub(more_width);
            buf.set_line(x, list.bottom(), &more, more_width);
        }

        let detail = areas.detail;
        let lines = detail_lines(inbox, sessions, now, area);
        let height = usize::from(detail.height);
        let scroll = inbox.scroll.min(lines.len().saturating_sub(height));
        for (y, line) in (detail.y..detail.bottom()).zip(lines.iter().skip(scroll)) {
            buf.set_line(detail.x, y, line, detail.width);
        }
        let below = lines.len().saturating_sub(scroll + height);
        super::more(below, detail, buf);
    }

    let (prompt, field) = (inbox.prompt.as_ref()?, areas.prompt?);
    let label = format!("{} › ", prompt.label());
    let label_width = u16::try_from(text::width(&label)).unwrap_or(0);
    let input_width = usize::from(field.width.saturating_sub(label_width));
    let line = Line::from(vec![
        Span::styled(label, theme::accent_bold()),
        input_span(&prompt.input, prompt.hint(), input_width),
    ]);
    buf.set_line(field.x, field.y, &line, field.width);
    let scroll = prompt.input.visual_scroll(input_width);
    let cursor = prompt.input.visual_cursor().saturating_sub(scroll);
    let cursor = u16::try_from(cursor).unwrap_or(0);
    Some(Position::new(field.x + label_width + cursor, field.y))
}

/// A horizontal rule of `width` columns.
pub(super) fn rule(x: u16, y: u16, width: u16, buf: &mut Buffer) {
    let line = Line::styled("─".repeat(usize::from(width)), theme::border());
    buf.set_line(x, y, &line, width);
}

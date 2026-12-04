//! Dialogs over the main screen: help, prompt and close reason inputs, the
//! status menu, confirmations and errors.

use bdd_beads::BeadId;
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Padding, Widget};
use tui_input::Input;

use crate::tui::app::{App, Overlay, STATUS_CHOICES, status_label};
use crate::tui::help;
use crate::tui::text::{self, DocLine};
use crate::tui::theme;

/// Draws the overlay. Returns the cursor position of an input.
pub fn render(app: &App, area: Rect, buf: &mut Buffer) -> Option<Position> {
    match app.overlay.as_ref()? {
        Overlay::Filter(_) => None,
        Overlay::Help { scroll } => {
            help(app, *scroll, area, buf);
            None
        }
        Overlay::Prompt { bead, input, .. } => {
            let title = format!(" Prompt for {bead} ");
            Some(input_dialog(area, buf, &title, input, ""))
        }
        Overlay::CloseReason { bead, input } => {
            let title = format!(" Close {bead} ");
            Some(input_dialog(area, buf, &title, input, "Reason (optional)"))
        }
        Overlay::StatusMenu { bead, index } => {
            status_menu(app, bead, *index, area, buf);
            None
        }
        Overlay::ConfirmStart { bead, worktree, .. } => {
            let live = app.sessions_of(bead).iter().filter(|s| s.is_live()).count();
            let question = if live == 1 {
                "Start a second agent on "
            } else {
                "Start one more agent on "
            };
            let noun = if live == 1 { "agent" } else { "agents" };
            let mut detail = format!("The bead has {live} live {noun}.");
            if *worktree == Some(true) {
                detail.push_str(" The new agent gets a new git worktree.");
            }
            let lines = vec![
                Line::from(vec![
                    Span::raw(question),
                    Span::styled(bead.to_string(), theme::accent()),
                    Span::raw("? y/n"),
                ]),
                Line::styled(detail, theme::dim()),
            ];
            dialog(area, buf, " Start agent ", theme::ACCENT_BRIGHT, 64, &lines);
            None
        }
        Overlay::ConfirmStop { bead, name } => {
            let lines = vec![
                Line::from(vec![
                    Span::raw("Stop the agent on "),
                    Span::styled(bead.to_string(), theme::accent()),
                    Span::raw("?"),
                ]),
                Line::styled(
                    format!("tmux kills {name}. The record stays, so r can resume it."),
                    theme::dim(),
                ),
            ];
            dialog(area, buf, " Stop agent ", theme::ACCENT_BRIGHT, 64, &lines);
            None
        }
        Overlay::Error { title, body } => {
            let width = area.width.saturating_sub(8).min(90);
            let inner = usize::from(width.saturating_sub(4));
            let docs: Vec<DocLine> = body
                .lines()
                .map(|l| DocLine::new(vec![Span::raw(l.to_owned())]))
                .collect();
            let mut lines = text::wrap(&docs, inner);
            let max = usize::from(area.height.saturating_sub(8));
            if lines.len() > max {
                lines.drain(..lines.len() - max);
            }
            dialog(area, buf, &format!(" {title} "), theme::RED, width, &lines);
            None
        }
    }
}

/// Draws a centered box with the lines. Returns the inner area.
fn dialog(
    area: Rect,
    buf: &mut Buffer,
    title: &str,
    color: Color,
    width: u16,
    lines: &[Line<'static>],
) -> Rect {
    let width = width.min(area.width.saturating_sub(4));
    let docs: Vec<DocLine> = lines
        .iter()
        .map(|l| DocLine::new(l.spans.clone()))
        .collect();
    let lines = text::wrap(&docs, usize::from(width.saturating_sub(4)));
    let height =
        (u16::try_from(lines.len()).unwrap_or(u16::MAX) + 2).min(area.height.saturating_sub(2));
    let rect = Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    );
    Clear.render(rect, buf);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(color))
        .title(Line::styled(title.to_owned(), Style::new().fg(color)))
        .padding(Padding::horizontal(1));
    let inner = block.inner(rect);
    block.render(rect, buf);
    for (y, line) in (inner.y..inner.bottom()).zip(&lines) {
        buf.set_line(inner.x, y, line, inner.width);
    }
    inner
}

fn help(app: &App, scroll: usize, area: Rect, buf: &mut Buffer) {
    let lines = help::lines(app);
    let visible = help::visible_rows(area);
    let scroll = scroll.min(lines.len().saturating_sub(visible));
    let shown: Vec<Line<'static>> = lines.iter().skip(scroll).take(visible).cloned().collect();
    let inner = dialog(
        area,
        buf,
        " Keys ",
        theme::ACCENT_BRIGHT,
        help::width(area),
        &shown,
    );
    let hidden = lines.len().saturating_sub(scroll + visible);
    let more = match (scroll > 0, hidden > 0) {
        (_, true) => format!(" ↓ {hidden} more "),
        (true, false) => format!(" ↑ {scroll} more "),
        (false, false) => return,
    };
    let more = Line::styled(more, theme::faint());
    let width = u16::try_from(more.width()).unwrap_or(0);
    let x = inner.right().saturating_sub(width);
    buf.set_line(x, inner.bottom(), &more, width);
}

/// The status menu: one row for each choice, the current status marked.
fn status_menu(app: &App, bead: &BeadId, index: usize, area: Rect, buf: &mut Buffer) {
    let current = app
        .tree
        .as_ref()
        .and_then(|t| t.bead(bead))
        .map(|b| b.status);
    let lines: Vec<Line<'static>> = STATUS_CHOICES
        .iter()
        .enumerate()
        .map(|(i, &(status, key))| {
            let (glyph, style) = theme::bead_status(status, false);
            let selected = i == index;
            let pointer = if selected { "› " } else { "  " };
            let label_style = if selected {
                theme::accent_bold()
            } else {
                Style::new()
            };
            let mut spans = vec![
                Span::styled(pointer, theme::accent_bold()),
                Span::styled(format!("{key}  "), theme::accent()),
                Span::styled(format!("{glyph} "), style),
                Span::styled(status_label(status), label_style),
            ];
            if current == Some(status) {
                spans.push(Span::styled("  (current)", theme::dim()));
            }
            Line::from(spans)
        })
        .collect();
    let title = format!(" Status of {bead} ");
    dialog(area, buf, &title, theme::ACCENT_BRIGHT, 44, &lines);
}

/// A one-line input in a dialog. An empty input shows the `hint`. Returns
/// the cursor position.
fn input_dialog(area: Rect, buf: &mut Buffer, title: &str, input: &Input, hint: &str) -> Position {
    let width = area.width.saturating_sub(8).min(90);
    let field = usize::from(width.saturating_sub(6));
    let scroll = input.visual_scroll(field);
    let shown: String = input.value().chars().skip(scroll).collect();
    let value = if input.value().is_empty() {
        Span::styled(text::truncate(hint, field), theme::faint())
    } else {
        Span::raw(text::truncate(&shown, field))
    };
    let lines = vec![Line::from(vec![
        Span::styled("› ", theme::accent_bold()),
        value,
    ])];
    let inner = dialog(area, buf, title, theme::ACCENT_BRIGHT, width, &lines);
    let cursor = u16::try_from(input.visual_cursor().saturating_sub(scroll)).unwrap_or(0);
    Position::new(inner.x + 2 + cursor, inner.y)
}

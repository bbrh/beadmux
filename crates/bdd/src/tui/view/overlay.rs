//! Dialogs over the main screen: help, prompt input, stop confirmation and
//! errors.

use bdd_beads::BeadStatus;
use bdd_core::AgentStatus;
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Padding, Widget};
use tui_input::Input;

use crate::tui::app::{App, Overlay};
use crate::tui::keymap;
use crate::tui::text::{self, DocLine};
use crate::tui::theme;

/// Draws the overlay. Returns the cursor position of an input.
pub fn render(app: &App, area: Rect, buf: &mut Buffer) -> Option<Position> {
    match app.overlay.as_ref()? {
        Overlay::Filter(_) => None,
        Overlay::Help => {
            help(app, area, buf);
            None
        }
        Overlay::Prompt { bead, input, .. } => Some(prompt(area, buf, bead.as_str(), input)),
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

fn help(app: &App, area: Rect, buf: &mut Buffer) {
    let exit_key = app.exit_key.label();
    let rows: Vec<(&str, &str)> = keymap::HELP
        .iter()
        .map(|&(key, action)| {
            let key = if key == keymap::EXIT_KEY {
                exit_key.as_str()
            } else {
                key
            };
            (key, action)
        })
        .collect();
    let key_width = rows.iter().map(|(k, _)| text::width(k)).max().unwrap_or(0) + 2;
    let mut lines: Vec<Line<'static>> = rows
        .iter()
        .map(|(key, action)| {
            Line::from(vec![
                Span::styled(text::pad(key, key_width), theme::accent()),
                Span::raw((*action).to_owned()),
            ])
        })
        .collect();
    let agent = |status: AgentStatus, label: &'static str| {
        [
            Span::styled(status.glyph().to_string(), theme::agent(status)),
            Span::styled(format!(" {label}  "), theme::dim()),
        ]
    };
    let mut agents = vec![Span::styled(text::pad("Agents", key_width), theme::dim())];
    agents.extend(agent(AgentStatus::Running, "running"));
    agents.extend(agent(AgentStatus::Waiting, "waits"));
    agents.extend(agent(AgentStatus::Idle, "idle"));
    agents.extend(agent(AgentStatus::Starting, "starting"));
    agents.extend(agent(AgentStatus::Exited { code: None }, "exited"));
    let bead = |status: BeadStatus, blocked: bool| {
        let (glyph, style) = theme::bead_status(status, blocked);
        [
            Span::styled(glyph.to_string(), style),
            Span::styled(
                format!(" {}  ", theme::bead_status_label(status, blocked)),
                theme::dim(),
            ),
        ]
    };
    let mut beads = vec![Span::styled(text::pad("Beads", key_width), theme::dim())];
    beads.extend(bead(BeadStatus::Open, false));
    beads.extend(bead(BeadStatus::InProgress, false));
    beads.extend(bead(BeadStatus::Open, true));
    beads.extend(bead(BeadStatus::Deferred, false));
    beads.extend(bead(BeadStatus::Closed, false));
    lines.push(Line::default());
    lines.push(Line::from(agents));
    lines.push(Line::from(beads));
    dialog(area, buf, " Keys ", theme::ACCENT_BRIGHT, 72, &lines);
}

fn prompt(area: Rect, buf: &mut Buffer, bead: &str, input: &Input) -> Position {
    let width = area.width.saturating_sub(8).min(90);
    let field = usize::from(width.saturating_sub(6));
    let scroll = input.visual_scroll(field);
    let shown: String = input.value().chars().skip(scroll).collect();
    let lines = vec![Line::from(vec![
        Span::styled("› ", theme::accent_bold()),
        Span::raw(text::truncate(&shown, field)),
    ])];
    let title = format!(" Prompt for {bead} ");
    let inner = dialog(area, buf, &title, theme::ACCENT_BRIGHT, width, &lines);
    let cursor = u16::try_from(input.visual_cursor().saturating_sub(scroll)).unwrap_or(0);
    Position::new(inner.x + 2 + cursor, inner.y)
}

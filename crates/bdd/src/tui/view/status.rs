//! The status bar: key hints or a message on the left, tool health on the
//! right.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};

use crate::context::ToolState;
use crate::tui::app::{App, Level, Overlay};
use crate::tui::keymap;
use crate::tui::text;
use crate::tui::theme;

pub fn render(app: &App, area: Rect, buf: &mut Buffer) {
    let health = health(app);
    let health_width = u16::try_from(health.width()).unwrap_or(0);
    let left_width = usize::from(area.width.saturating_sub(health_width + 2));
    if let Some(focus) = &app.focus {
        let left = focus_line(app, &focus.name, left_width);
        buf.set_line(area.x, area.y, &left, area.width);
        let x = area.right().saturating_sub(health_width);
        buf.set_line(x, area.y, &health, health_width);
        return;
    }
    let left = match &app.flash {
        Some(flash) => {
            let (prefix, style) = match flash.level {
                Level::Info => ("", Style::new()),
                Level::Warn => ("! ", Style::new().fg(theme::AMBER)),
                Level::Error => ("✕ ", theme::error()),
            };
            let text = text::truncate(&format!("{prefix}{}", flash.text), left_width);
            Line::styled(text, style)
        }
        None => hints(hint_set(app), left_width),
    };
    buf.set_line(area.x, area.y, &left, area.width);
    let x = area.right().saturating_sub(health_width);
    buf.set_line(x, area.y, &health, health_width);
}

/// The status line of the live focus: where the keys go, the exit key and
/// the current message.
fn focus_line(app: &App, name: &str, width: usize) -> Line<'static> {
    let mut spans = vec![
        Span::styled("Keys go to ", theme::dim()),
        Span::styled(name.to_owned(), theme::accent()),
        Span::styled(" · ", theme::faint()),
        Span::styled(app.exit_key.label(), theme::accent_bold()),
        Span::styled(" returns", theme::dim()),
    ];
    if let Some(flash) = &app.flash {
        let style = match flash.level {
            Level::Info => theme::dim(),
            Level::Warn => Style::new().fg(theme::AMBER),
            Level::Error => theme::error(),
        };
        spans.push(Span::styled(" · ", theme::faint()));
        spans.push(Span::styled(flash.text.clone(), style));
    }
    super::fit(Line::from(spans), u16::try_from(width).unwrap_or(u16::MAX))
}

fn hint_set(app: &App) -> &'static [(&'static str, &'static str)] {
    match app.overlay {
        Some(Overlay::Filter(_)) => keymap::FILTER_HINTS,
        Some(Overlay::Prompt { .. }) => keymap::PROMPT_HINTS,
        Some(Overlay::ConfirmStop { .. }) => keymap::CONFIRM_HINTS,
        Some(Overlay::Help | Overlay::Error { .. }) => keymap::CLOSE_HINTS,
        None => keymap::HINTS,
    }
}

/// The hints that fit in `width` columns, as `key label` pairs.
fn hints(set: &[(&str, &str)], width: usize) -> Line<'static> {
    let mut spans = Vec::new();
    let mut used = 0;
    for (i, (key, label)) in set.iter().enumerate() {
        let gap = if i == 0 { 0 } else { 2 };
        let w = gap + text::width(key) + 1 + text::width(label);
        if used + w > width {
            break;
        }
        used += w;
        if gap > 0 {
            spans.push(Span::raw("  "));
        }
        spans.push(Span::styled((*key).to_owned(), theme::accent()));
        spans.push(Span::styled(format!(" {label}"), theme::dim()));
    }
    Line::from(spans)
}

fn health(app: &App) -> Line<'static> {
    let bd = match (&app.beads_error, &app.tools.bd) {
        (Some(_), _) => ('!', theme::error()),
        (None, state) => tool_glyph(state),
    };
    let tmux = match (&app.tmux, &app.tools.tmux) {
        (Err(_), ToolState::Ok(_)) => ('!', Style::new().fg(theme::AMBER)),
        (_, state) => tool_glyph(state),
    };
    Line::from(vec![
        Span::styled("bd ", theme::dim()),
        Span::styled(bd.0.to_string(), bd.1),
        Span::styled("  tmux ", theme::dim()),
        Span::styled(tmux.0.to_string(), tmux.1),
    ])
}

fn tool_glyph(state: &ToolState) -> (char, Style) {
    match state {
        ToolState::Ok(_) => ('✓', Style::new().fg(theme::GREEN)),
        ToolState::Missing(_) => ('✕', theme::error()),
        ToolState::Error(_) => ('!', Style::new().fg(theme::AMBER)),
    }
}

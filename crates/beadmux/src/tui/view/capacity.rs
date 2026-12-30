//! The Capacity window (`%`, ARCHITECTURE 8.35). The text comes from
//! [`crate::capacity::view`], as the text of `bdm capacity`.

use beadmux_core::capacity::Report;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};

use super::overlay::{dialog, mark_hidden};
use crate::capacity::{Tone, view};
use crate::tui::app::CapacityWindow;
use crate::tui::text::{self, DocLine};
use crate::tui::theme;

/// The largest width of the window, with its border.
const WIDTH: u16 = 104;
/// The rows of the border and of the space around the window.
const FRAME_ROWS: u16 = 4;

pub(super) fn tone_style(tone: Tone) -> Style {
    match tone {
        Tone::Heading => theme::heading(),
        Tone::Plain => Style::new(),
        Tone::Dim => theme::dim(),
        Tone::Warn => Style::new().fg(theme::AMBER),
        Tone::Alert => theme::error(),
    }
}

/// The lines of a report, wrapped to the window. The second line of a long
/// text starts below the first one.
fn lines(report: &Report, screen: Rect) -> Vec<Line<'static>> {
    let room = usize::from(WIDTH.min(screen.width.saturating_sub(4))).saturating_sub(4);
    let docs: Vec<DocLine> = view(report)
        .into_iter()
        .map(|line| {
            let style = tone_style(line.tone);
            let text = format!("{}{}", " ".repeat(line.indent), line.text);
            DocLine::new(vec![Span::styled(text, style)]).indented(line.indent)
        })
        .collect();
    text::wrap(&docs, room)
}

fn visible(screen: Rect) -> usize {
    usize::from(screen.height.saturating_sub(FRAME_ROWS)).max(1)
}

/// The largest first line of the window.
pub fn max_scroll(report: &Report, screen: Rect) -> usize {
    lines(report, screen).len().saturating_sub(visible(screen))
}

pub fn render(window: &CapacityWindow, area: Rect, buf: &mut Buffer) {
    let all = match &window.report {
        Some(report) => lines(report, area),
        None => vec![Line::styled("Reading the usage limits…", theme::faint())],
    };
    let visible = visible(area);
    let scroll = window.scroll.min(all.len().saturating_sub(visible));
    let shown: Vec<Line<'static>> = all.iter().skip(scroll).take(visible).cloned().collect();
    let title = if window.refreshing() {
        " Capacity · asking Codex… "
    } else {
        " Capacity "
    };
    let inner = dialog(area, buf, title, theme::ACCENT_BRIGHT, WIDTH, &shown);
    let below = all.len().saturating_sub(scroll + visible);
    mark_hidden(inner, buf, scroll, below);
}

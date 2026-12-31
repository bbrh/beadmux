//! Draws the voyages (`W`, ARCHITECTURE 9.18). The text comes from
//! [`crate::tui::voyages`].

use beadmux_core::course::question::Choice;
use beadmux_core::decisions::clean_line;
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::Style;
use ratatui::text::Line;

use super::overlay::{dialog, input_dialog, mark_hidden};
use crate::tui::app::App;
use crate::tui::text;
use crate::tui::theme;
use crate::tui::voyages::{Ask, Dialog, Window, detail, list, ordered};

const WIDTH: u16 = 104;
const QUESTION_WIDTH: u16 = 76;
/// The rows of the border and of the space around the window.
const FRAME_ROWS: u16 = 4;

pub fn visible(screen: Rect) -> usize {
    usize::from(screen.height.saturating_sub(FRAME_ROWS)).max(1)
}

/// The lines, and the first one on the screen.
fn page(app: &App, window: &Window, screen: Rect) -> (Vec<Line<'static>>, usize) {
    let room = usize::from(WIDTH.min(screen.width.saturating_sub(4))).saturating_sub(4);
    let one = |text: String, style: Style| (vec![Line::styled(text, style)], 0);
    let fleet = match &app.voyages {
        None => return one("Reading the voyages…".into(), theme::faint()),
        Some(Err(error)) => {
            let text = format!("Cannot read the voyages: {}", clean_line(error));
            return one(text, theme::error());
        }
        Some(Ok(fleet)) => fleet,
    };
    let rows = ordered(fleet);
    let at = window.index(&rows);
    let height = visible(screen);
    if let Some((voyage, _)) = rows.get(at).filter(|_| window.detail) {
        let lines = text::wrap(&detail(voyage), room);
        let top = window.scroll.min(lines.len().saturating_sub(height));
        return (lines, top);
    }
    let mut lines = Vec::new();
    let mut top = 0;
    for (index, row) in list(&rows, at).iter().enumerate() {
        let start = lines.len();
        lines.extend(text::wrap(row, room));
        if index == at {
            top = lines.len().saturating_sub(height).min(start);
        }
    }
    if rows.is_empty() {
        lines.push(Line::styled(
            "No voyage in this project. V charts a course.",
            theme::dim(),
        ));
    }
    if fleet.unreadable > 0 {
        let text = format!("{} not readable. Update bdm.", fleet.unreadable);
        lines.push(Line::styled(text, theme::error()));
    }
    (lines, top)
}

/// The largest first line of the detail.
pub fn max_scroll(app: &App, window: &Window, screen: Rect) -> usize {
    let (lines, _) = page(app, window, screen);
    lines.len().saturating_sub(visible(screen))
}

/// Draws the window. Returns the cursor position of an input.
pub fn render(app: &App, window: &Window, area: Rect, buf: &mut Buffer) -> Option<Position> {
    let (all, top) = page(app, window, area);
    let shown: Vec<Line<'static>> = all.iter().skip(top).take(visible(area)).cloned().collect();
    let title = match (&window.busy, window.detail) {
        (Some(_), _) => " Voyages · working… ",
        (None, true) => " Voyage ",
        (None, false) => " Voyages ",
    };
    let color = theme::ACCENT_BRIGHT;
    let inner = dialog(area, buf, title, color, WIDTH, &shown);
    mark_hidden(
        inner,
        buf,
        top,
        all.len().saturating_sub(top + visible(area)),
    );

    let name = |id: &str| {
        let fleet = app.voyages.as_ref().and_then(|found| found.as_ref().ok());
        let voyages = fleet
            .map(|fleet| fleet.voyages.as_slice())
            .unwrap_or_default();
        let selected = window.selected.as_deref();
        let voyage = voyages
            .iter()
            .find(|v| Some(v.start.id.as_str()) == selected);
        let step = voyage.and_then(|voyage| voyage.step(id));
        clean_line(step.map_or(id, |step| step.def.name.as_str()))
    };
    let mut ask = |title: &str, lines: &[Line<'static>]| {
        dialog(area, buf, title, color, QUESTION_WIDTH, lines);
        None
    };
    match window.dialog.as_ref()? {
        Dialog::Resume(step) => {
            let line = format!("Resume the voyage at {}? y/n", name(step));
            ask(" Resume ", &[Line::raw(line)])
        }
        Dialog::Retry(step) => {
            let line = format!("Run {} one more time? y/n", name(step));
            ask(" Retry ", &[Line::raw(line)])
        }
        Dialog::Choose(_, selected) => {
            let mut lines = Vec::new();
            for (at, choice) in Choice::ALL.into_iter().enumerate() {
                let (pointer, style) = if at == *selected {
                    ("› ", theme::accent_bold())
                } else {
                    ("  ", Style::new())
                };
                lines.push(Line::styled(format!("{pointer}{}", choice.label()), style));
                let text = format!("  {}.", choice.consequence());
                lines.push(Line::styled(text, theme::dim()));
            }
            ask(" Answer ", &lines)
        }
        Dialog::Input(what, input) => {
            let (title, hint, note) = match what {
                Ask::PauseReason => (
                    " Pause ",
                    "Why (optional)",
                    "An action that runs continues. No new action starts.",
                ),
                Ask::TakeOverReason => (
                    " Take over the remaining work ",
                    "Why (optional)",
                    "This ends the voyage. The session, the branch and the worktree stay.",
                ),
                Ask::Note(_, choice) => (
                    " Answer ",
                    "A note for the next attempt (optional)",
                    choice.label(),
                ),
            };
            let notes = vec![Line::styled(note, theme::dim())];
            Some(input_dialog(area, buf, title, input, hint, notes))
        }
    }
}

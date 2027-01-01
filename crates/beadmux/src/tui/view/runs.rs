//! Draws the runs (`W`, ARCHITECTURE 9.18). The text comes from
//! [`crate::tui::runs`].

use beadmux_core::course::question::Choice;
use beadmux_core::decisions::clean_line;
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::Style;
use ratatui::text::Line;

use super::overlay::{dialog, input_dialog, mark_hidden};
use crate::tui::app::App;
use crate::tui::runs::{Ask, Dialog, Window, detail, gone, head, list, note};
use crate::tui::text;
use crate::tui::theme;

const WIDTH: u16 = 104;
const QUESTION_WIDTH: u16 = 76;
/// The rows of the border and of the space around the window.
const FRAME_ROWS: u16 = 4;

pub fn visible(screen: Rect) -> usize {
    usize::from(screen.height.saturating_sub(FRAME_ROWS)).max(1)
}

/// The lines of the window.
struct Page {
    /// They do not scroll.
    head: Vec<Line<'static>>,
    lines: Vec<Line<'static>>,
    /// The first one of `lines` on the screen.
    top: usize,
}

impl Page {
    fn new(app: &App, window: &Window, screen: Rect) -> Self {
        let mut page = Self {
            head: Vec::new(),
            lines: Vec::new(),
            top: 0,
        };
        let Some(found) = &app.runs else {
            let text = Line::styled("Reading the runs…", theme::faint());
            page.lines.push(text);
            return page;
        };
        let room = usize::from(WIDTH.min(screen.width.saturating_sub(4))).saturating_sub(4);
        if window.detail {
            let text = match window.target(found) {
                Some(run) => detail(app, run, found.voyage(&run.id)),
                None => gone(),
            };
            page.lines = text::wrap(&text, room);
            page.top = window.scroll.min(page.below(screen, 0));
            return page;
        }
        page.head = text::wrap(&head(window, found, room), room);
        // A small screen keeps space for the list.
        page.head.truncate(visible(screen) / 2);
        let rows = window.rows(found);
        page.lines
            .extend(text::wrap(note(window, &rows).as_slice(), room));
        let at = window.index(&rows);
        for (index, row) in list(&rows, at).iter().enumerate() {
            let start = page.lines.len();
            page.lines.extend(text::wrap(row, room));
            if Some(index) == at {
                page.top = page.below(screen, 0).min(start);
            }
        }
        page
    }

    /// The rows for `lines`.
    fn height(&self, screen: Rect) -> usize {
        visible(screen).saturating_sub(self.head.len()).max(1)
    }

    /// The number of lines below the screen when `top` is the first line.
    fn below(&self, screen: Rect, top: usize) -> usize {
        self.lines.len().saturating_sub(top + self.height(screen))
    }
}

/// The largest first line of the details.
pub fn max_scroll(app: &App, window: &Window, screen: Rect) -> usize {
    Page::new(app, window, screen).below(screen, 0)
}

/// Draws the window. Returns the cursor position of an input.
pub fn render(app: &App, window: &Window, area: Rect, buf: &mut Buffer) -> Option<Position> {
    let page = Page::new(app, window, area);
    let body = page.lines.iter().skip(page.top).take(page.height(area));
    let shown: Vec<Line<'static>> = page.head.iter().chain(body).cloned().collect();
    let title = match (&window.busy, window.detail) {
        (Some(_), _) => " Runs · working… ",
        (None, true) => " Run ",
        (None, false) => " Runs ",
    };
    let color = theme::ACCENT_BRIGHT;
    let inner = dialog(area, buf, title, color, WIDTH, &shown);
    mark_hidden(inner, buf, page.top, page.below(area, page.top));

    let name = |id: Option<&str>| {
        let id = id.unwrap_or_default();
        let found = app.runs.as_ref();
        let voyage = found.and_then(|found| found.voyage(window.selected.as_deref()?));
        let step = voyage.and_then(|voyage| voyage.step(id));
        clean_line(step.map_or(id, |step| step.def.name.as_str()))
    };
    let mut ask = |title: &str, lines: &[Line<'static>]| {
        dialog(area, buf, title, color, QUESTION_WIDTH, lines);
        None
    };
    match window.dialog.as_ref()? {
        Dialog::Resume(action) => {
            let line = format!("Resume the voyage at {}? y/n", name(action.step.as_deref()));
            ask(" Resume ", &[Line::raw(line)])
        }
        Dialog::Retry(action) => {
            let line = format!("Run {} one more time? y/n", name(action.step.as_deref()));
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

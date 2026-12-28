//! The folder picker of the bead form, and the window of the expected paths of
//! an agent session (ARCHITECTURE 8.26, 9.6).

use beadmux_core::expected::{PathState, shown};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

use super::overlay::{dialog, mark_hidden};
use crate::tui::app::{Check, FolderPicker, PathsWindow};
use crate::tui::{text, theme};

/// The width of the two windows, with their border.
const WIDTH: u16 = 72;
/// The rows of the border and of the space around a window.
const FRAME_ROWS: u16 = 4;

/// The columns for a text in a window.
fn room(area: Rect) -> usize {
    usize::from(WIDTH.min(area.width.saturating_sub(4))).saturating_sub(4)
}

/// The folder picker: `▾ [-] crates`, `    [x] beadmux`. A long list shows
/// the rows around the cursor.
pub fn folders(picker: &FolderPicker, area: Rect, buf: &mut Buffer) {
    let room = room(area);
    let mut lines = Vec::new();
    if let Some(note) = &picker.note {
        lines.push(Line::styled(text::truncate(note, room), theme::error()));
    }
    let rows = picker.rows();
    if rows.is_empty() {
        let text = if picker.loading {
            "Reading the folders…"
        } else {
            "The last commit has no folders."
        };
        lines.push(Line::styled(text, theme::faint()));
    }
    let visible = usize::from(area.height.saturating_sub(FRAME_ROWS)).saturating_sub(lines.len());
    let visible = visible.max(1);
    let first = (picker.cursor + 1).saturating_sub(visible);
    for (index, row) in rows.iter().enumerate().skip(first).take(visible) {
        let (depth, name) = match row.path.rsplit_once('/') {
            Some((parent, name)) => (parent.split('/').count(), name),
            None => (0, row.path),
        };
        let arrow = match row.open {
            Some(true) => "▾ ",
            Some(false) => "▸ ",
            None => "  ",
        };
        let (check, style) = match row.check {
            Check::On => ("[x] ", theme::accent_bold()),
            Check::Above => ("[x] ", theme::faint()),
            Check::Below => ("[-] ", theme::accent()),
            Check::Off => ("[ ] ", theme::dim()),
        };
        let selected = index == picker.cursor;
        let pointer = if selected { "› " } else { "  " };
        let indent = "  ".repeat(depth);
        let used = 2 + indent.len() + 2 + 4;
        let name = text::truncate(name, room.saturating_sub(used));
        let name = if selected {
            Span::styled(name, theme::accent_bold())
        } else {
            Span::raw(name)
        };
        lines.push(Line::from(vec![
            Span::styled(pointer, theme::accent_bold()),
            Span::raw(indent),
            Span::styled(arrow, theme::dim()),
            Span::styled(check, style),
            name,
        ]));
    }
    let title = " Expected folders ";
    let inner = dialog(area, buf, title, theme::ACCENT_BRIGHT, WIDTH, &lines);
    mark_hidden(
        inner,
        buf,
        first,
        rows.len().saturating_sub(first + visible),
    );
}

/// The window of the expected paths: the paths, the number of the accepted
/// changes, and the changes outside that wait for the operator.
pub fn window(window: &PathsWindow, area: Rect, buf: &mut Buffer) {
    let room = room(area);
    let row = |label: &'static str, value: &str| {
        let value = text::truncate(value, room.saturating_sub(10));
        Line::from(vec![
            Span::styled(text::pad(label, 10), theme::dim()),
            Span::raw(value),
        ])
    };
    let mut lines = vec![row("Expected", &window.paths.expected.join(", "))];
    if !window.paths.accepted.is_empty() {
        let count = window.paths.accepted.len();
        lines.push(row("Accepted", &format!("{count} changed outside")));
    }
    let outside = window.outside();
    lines.push(match &window.state {
        PathState::Outside(_) => {
            let noun = if outside.len() == 1 {
                "change"
            } else {
                "changes"
            };
            let text = format!("Accept {} {noun} outside? y/n", outside.len());
            Line::styled(text, theme::error())
        }
        PathState::Unknown => Line::styled("The state of the changes is unknown.", theme::work()),
        PathState::Inside | PathState::NotSet => {
            Line::styled("No change outside is open.", theme::dim())
        }
    });
    let visible = usize::from(area.height.saturating_sub(FRAME_ROWS)).saturating_sub(lines.len());
    let paths = outside.iter().skip(window.scroll).take(visible);
    lines.extend(paths.map(|path| {
        let path = text::truncate(&shown(path), room.saturating_sub(2));
        Line::raw(format!("  {path}"))
    }));
    let title = format!(" Paths of {} ", window.name);
    let inner = dialog(area, buf, &title, theme::ACCENT_BRIGHT, WIDTH, &lines);
    let below = outside.len().saturating_sub(window.scroll + visible);
    mark_hidden(inner, buf, window.scroll, below);
}

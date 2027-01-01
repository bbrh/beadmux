//! The rows of a form: a pointer, a label and the values of each field. The
//! bead form, the start window, the Delegate window and the form of a step use
//! them.

use std::ops::Range;

use ratatui::layout::{Position, Rect};
use ratatui::text::{Line, Span};
use tui_input::Input;

use crate::tui::{text, theme};

/// The width of the pointer `› ` in front of a label.
pub(super) const POINTER: usize = 2;

/// The rows of a form, and the place of the active field in them.
pub(super) struct Rows {
    /// The columns of a label, without the pointer.
    label: usize,
    /// The columns of a value.
    pub field: usize,
    pub lines: Vec<Line<'static>>,
    /// The row and the column of the cursor of the active field.
    pub cursor: Option<(usize, usize)>,
    /// The rows of the active field.
    pub active: Option<Range<usize>>,
}

impl Rows {
    /// A form in `width` columns. All values start in the column after the
    /// longest of `labels`.
    pub fn new(labels: impl IntoIterator<Item = &'static str>, width: usize) -> Self {
        let longest = labels.into_iter().map(text::width).max().unwrap_or(0);
        let label = longest + 2;
        Self {
            label,
            field: width.saturating_sub(POINTER + label).max(1),
            lines: Vec::new(),
            cursor: None,
            active: None,
        }
    }

    /// Adds a field. `cursor` is its place in `values`, for a text field.
    pub fn push(
        &mut self,
        name: &'static str,
        active: bool,
        cursor: Option<(usize, usize)>,
        values: Vec<Vec<Span<'static>>>,
    ) {
        let start = self.lines.len();
        for (at, value) in values.into_iter().enumerate() {
            if at > 0 {
                self.more(value);
                continue;
            }
            let mut spans = label(name, active, self.label).to_vec();
            spans.extend(value);
            self.lines.push(Line::from(spans));
        }
        if active {
            self.active = Some(start..self.lines.len());
            self.cursor = cursor.map(|(row, column)| (start + row, self.value_x() + column));
        }
    }

    /// Adds a row below the last value.
    pub fn more(&mut self, value: Vec<Span<'static>>) {
        let mut spans = vec![Span::raw(" ".repeat(self.value_x()))];
        spans.extend(value);
        self.lines.push(Line::from(spans));
    }

    fn value_x(&self) -> usize {
        POINTER + self.label
    }

    /// The position of the cursor, when the rows start at the top of `inner`.
    pub fn position(&self, inner: Rect) -> Option<Position> {
        let (row, column) = self.cursor?;
        let row = u16::try_from(row).ok().filter(|r| *r < inner.height)?;
        let column = u16::try_from(column).ok().filter(|c| *c < inner.width)?;
        Some(Position::new(inner.x + column, inner.y + row))
    }
}

/// The pointer and the label of a field. The pointer `› ` marks the active
/// field.
pub(super) fn label(name: &str, active: bool, width: usize) -> [Span<'static>; 2] {
    let (pointer, style) = if active {
        ("› ", theme::accent_bold())
    } else {
        ("  ", theme::dim())
    };
    [
        Span::styled(pointer, theme::accent_bold()),
        Span::styled(text::pad(name, width), style),
    ]
}

/// The cursor of a one-line input in a value with `field` columns.
pub(super) fn input_cursor(input: &Input, field: usize) -> (usize, usize) {
    let scroll = input.visual_scroll(field);
    (0, input.visual_cursor().saturating_sub(scroll))
}

/// The choices of a field as radio buttons: `● ` before the selected
/// choice, `○ ` before the others. A choice that does not fit in `width`
/// columns goes to the next row.
pub(super) fn radio(
    names: impl Iterator<Item = String>,
    selected: impl Fn(usize) -> bool,
    width: usize,
) -> Vec<Vec<Span<'static>>> {
    let mut rows: Vec<Vec<Span<'static>>> = vec![Vec::new()];
    let mut used = 0;
    for (i, name) in names.enumerate() {
        let (text, style) = if selected(i) {
            (format!("● {name}"), theme::accent_bold())
        } else {
            (format!("○ {name}"), theme::dim())
        };
        let size = text::width(&text);
        if used > 0 && used + 2 + size > width {
            rows.push(Vec::new());
            used = 0;
        }
        if let Some(row) = rows.last_mut() {
            if used > 0 {
                row.push(Span::raw("  "));
                used += 2;
            }
            row.push(Span::styled(text, style));
            used += size;
        }
    }
    rows
}

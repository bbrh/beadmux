//! The text selection with the mouse (ARCHITECTURE 9.9). A selection stays
//! in the content area of one panel: the borders, the padding, the
//! separator and the other panel are never in it.

use std::ops::Range;

use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::Modifier;

use super::text;

/// A selection from the press of the left button to the last drag position.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Selection {
    /// The content area of the panel of the press.
    area: Rect,
    /// The cell of the press.
    anchor: Position,
    /// The cell of the last drag event. `None` until a drag goes to another
    /// cell: a click selects nothing.
    end: Option<Position>,
}

impl Selection {
    /// Starts a selection at a press in `area`. `None` when the press is
    /// not in `area`.
    pub fn start(area: Rect, column: u16, row: u16) -> Option<Self> {
        let anchor = Position::new(column, row);
        area.contains(anchor).then_some(Self {
            area,
            anchor,
            end: None,
        })
    }

    /// Moves the end of the selection to a drag position. A position out of
    /// the area goes to the nearest cell in the area. Above the area, the
    /// selection goes to the start of the first row. Below the area, it
    /// goes to the end of the last row. Returns false when the selection
    /// did not change.
    pub fn drag(&mut self, column: u16, row: u16) -> bool {
        let area = self.area;
        let last = Position::new(area.right() - 1, area.bottom() - 1);
        let end = if row < area.y {
            area.as_position()
        } else if row > last.y {
            last
        } else {
            Position::new(column.clamp(area.x, last.x), row)
        };
        if self.end.is_none() && end == self.anchor {
            return false;
        }
        let changed = self.end != Some(end);
        self.end = Some(end);
        changed
    }

    /// True after a drag to another cell.
    pub fn is_active(&self) -> bool {
        self.end.is_some()
    }

    /// The first and the last selected cell, in the order of the text.
    fn bounds(&self) -> Option<(Position, Position)> {
        let end = self.end?;
        let key = |p: Position| (p.y, p.x);
        Some(if key(end) < key(self.anchor) {
            (end, self.anchor)
        } else {
            (self.anchor, end)
        })
    }

    /// The selected rows with their selected columns. The rows between the
    /// first and the last row have all columns of the area.
    fn rows(&self) -> Vec<(u16, Range<u16>)> {
        let Some((first, last)) = self.bounds() else {
            return Vec::new();
        };
        (first.y..=last.y)
            .map(|y| {
                let from = if y == first.y { first.x } else { self.area.x };
                let to = if y == last.y {
                    last.x + 1
                } else {
                    self.area.right()
                };
                (y, from..to)
            })
            .collect()
    }

    /// Shows the selected cells in reverse video. A cell that is already
    /// in reverse video becomes normal.
    pub fn highlight(&self, buf: &mut Buffer) {
        for (y, columns) in self.rows() {
            for x in columns {
                if let Some(cell) = buf.cell_mut((x, y)) {
                    cell.modifier.toggle(Modifier::REVERSED);
                }
            }
        }
    }

    /// The selected text on the drawn screen `buf`: one line for each row,
    /// without the spaces at the end of the row and without the empty rows
    /// at the end. A wide character is in the text when its first cell is
    /// selected.
    pub fn text(&self, buf: &Buffer) -> String {
        let lines: Vec<String> = self
            .rows()
            .into_iter()
            .map(|(y, columns)| {
                let mut line = String::new();
                let mut next = self.area.x;
                for x in self.area.x..columns.end {
                    if x < next {
                        continue;
                    }
                    let symbol = buf.cell((x, y)).map_or(" ", |cell| cell.symbol());
                    next = x + u16::try_from(text::width(symbol).max(1)).unwrap_or(1);
                    if x >= columns.start {
                        line.push_str(symbol);
                    }
                }
                line.trim_end().to_owned()
            })
            .collect();
        lines.join("\n").trim_end_matches('\n').to_owned()
    }
}

#[cfg(test)]
mod tests {
    use ratatui::style::Style;

    use super::*;

    /// A screen of 12 by 5 with a content area of 8 by 3 at (2, 1).
    fn screen(rows: &[&str]) -> (Buffer, Rect) {
        let mut buf = Buffer::empty(Rect::new(0, 0, 12, 5));
        for y in 0..5 {
            buf.set_string(0, y, "|", Style::new());
            buf.set_string(11, y, "|", Style::new());
        }
        let area = Rect::new(2, 1, 8, 3);
        for (y, row) in (area.y..).zip(rows) {
            buf.set_stringn(area.x, y, row, usize::from(area.width), Style::new());
        }
        (buf, area)
    }

    fn select(area: Rect, from: (u16, u16), to: (u16, u16)) -> Selection {
        let mut selection = Selection::start(area, from.0, from.1).unwrap();
        selection.drag(to.0, to.1);
        selection
    }

    #[test]
    fn a_selection_reads_the_rows_of_its_area_only() {
        let (buf, area) = screen(&["one two", "three", "four  x"]);
        assert_eq!(select(area, (6, 1), (4, 2)).text(&buf), "two\nthr");
        assert_eq!(
            select(area, (4, 2), (6, 1)).text(&buf),
            "two\nthr",
            "a drag back"
        );
        assert_eq!(select(area, (2, 1), (3, 1)).text(&buf), "on");
        // Out of the area: the border and the padding are not selected.
        assert_eq!(
            select(area, (3, 1), (11, 4)).text(&buf),
            "ne two\nthree\nfour  x"
        );
        assert_eq!(
            select(area, (4, 3), (0, 0)).text(&buf),
            "one two\nthree\nfou"
        );
        assert_eq!(select(area, (2, 2), (0, 3)).text(&buf), "three\nf", "left");
    }

    #[test]
    fn a_click_selects_nothing() {
        let area = Rect::new(2, 1, 8, 3);
        assert_eq!(Selection::start(area, 1, 1), None, "the padding");
        assert_eq!(Selection::start(area, 2, 4), None, "below the area");
        let mut selection = Selection::start(area, 3, 2).unwrap();
        assert!(!selection.drag(3, 2), "the same cell");
        assert!(!selection.is_active());
        assert!(selection.drag(4, 2));
        assert!(!selection.drag(4, 2));
        assert!(selection.drag(3, 2), "back to the press: one cell");
        assert!(selection.is_active());
    }

    #[test]
    fn wide_characters_are_read_once() {
        let (buf, area) = screen(&["a漢字b"]);
        assert_eq!(select(area, (2, 1), (9, 1)).text(&buf), "a漢字b");
        assert_eq!(select(area, (3, 1), (4, 1)).text(&buf), "漢");
        assert_eq!(select(area, (4, 1), (6, 1)).text(&buf), "字", "half");
    }

    #[test]
    fn the_highlight_reverses_the_selected_cells() {
        let (mut buf, area) = screen(&["abc", "def"]);
        buf[(3, 2)].modifier = Modifier::REVERSED;
        select(area, (3, 1), (3, 2)).highlight(&mut buf);
        let reversed = |x: u16, y: u16| buf[(x, y)].modifier.contains(Modifier::REVERSED);
        assert!(!reversed(2, 1));
        assert!((3..10).all(|x| reversed(x, 1)));
        assert!(
            !reversed(10, 1) && !reversed(11, 1),
            "the padding and the border"
        );
        assert!(reversed(2, 2));
        assert!(!reversed(3, 2), "a reversed cell becomes normal");
        assert!(!reversed(4, 2));
    }
}

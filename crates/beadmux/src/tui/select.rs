//! The text selection with the mouse (ARCHITECTURE 9.9). A selection stays
//! in the content area of one panel: the borders, the padding, the
//! separator and the other panel are never in it.
//!
//! A selection keeps content positions: a content line and a screen
//! column. In the Details view and in a pane, the content line is the line
//! of the document or of the pane, so the selection stays on its text when
//! the panel scrolls. On other texts, the content line is the row in the
//! area.

use std::ops::Range;

use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::Modifier;

use super::text;

/// The text below a selection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// The cells on the screen: the tree panel, the status line of the
    /// Agent view and the other texts of the right panel.
    Screen,
    /// The lines of the Details view.
    Details,
    /// The lines of the pane of a session or of a terminal, by name. Line 0
    /// is the first visible line of the pane, and a history line is
    /// negative.
    Pane(String),
}

/// The edge of the content area that the last drag position went past.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edge {
    Top,
    Bottom,
}

/// A cell of the content: the content line, then the screen column.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Point {
    line: i64,
    x: u16,
}

/// A selection from the press of the left button to the last drag position.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selection {
    /// The content area of the panel of the press.
    area: Rect,
    source: Source,
    /// The cell of the press.
    anchor: Point,
    /// The cell of the last drag position. `None` until a drag goes to
    /// another cell: a click selects nothing.
    end: Option<Point>,
    /// The last drag position on the screen.
    mouse: Option<Position>,
    /// The ticks of the scroll timer since the drag went past the edge.
    edge_ticks: u32,
}

impl Selection {
    /// Starts a selection at a press in `area`. `top` is the content line
    /// of the first row of `area`. `None` when the press is not in `area`.
    pub fn start(area: Rect, source: Source, column: u16, row: u16, top: i64) -> Option<Self> {
        area.contains(Position::new(column, row)).then(|| Self {
            area,
            source,
            anchor: Point {
                line: top + i64::from(row - area.y),
                x: column,
            },
            end: None,
            mouse: None,
            edge_ticks: 0,
        })
    }

    pub fn area(&self) -> Rect {
        self.area
    }

    pub fn source(&self) -> &Source {
        &self.source
    }

    /// True after a drag to another cell.
    pub fn is_active(&self) -> bool {
        self.end.is_some()
    }

    /// Moves the end of the selection to a drag position. `top` is the
    /// content line of the first row of the area. A position out of the
    /// area goes to the nearest cell in the area. Above the area, the
    /// selection goes to the start of the first row. Below the area, it
    /// goes to the end of the last row. Returns false when the selection
    /// did not change.
    pub fn drag(&mut self, column: u16, row: u16, top: i64) -> bool {
        let edge = self.edge();
        self.mouse = Some(Position::new(column, row));
        if self.edge() != edge {
            self.edge_ticks = 0;
        }
        self.follow(top)
    }

    /// Moves the end of the selection to the last drag position again,
    /// after a scroll. `top` is the new content line of the first row.
    /// Returns false when the selection did not change.
    pub fn follow(&mut self, top: i64) -> bool {
        let Some(mouse) = self.mouse else {
            return false;
        };
        let area = self.area;
        let (right, bottom) = (area.right() - 1, area.bottom() - 1);
        let end = if mouse.y < area.y {
            Point {
                line: top,
                x: area.x,
            }
        } else if mouse.y > bottom {
            Point {
                line: top + i64::from(area.height) - 1,
                x: right,
            }
        } else {
            Point {
                line: top + i64::from(mouse.y - area.y),
                x: mouse.x.clamp(area.x, right),
            }
        };
        if self.end.is_none() && end == self.anchor {
            return false;
        }
        let changed = self.end != Some(end);
        self.end = Some(end);
        changed
    }

    /// The edge that the last drag position went past, while the
    /// selection is active.
    pub fn edge(&self) -> Option<Edge> {
        self.end?;
        let mouse = self.mouse?;
        if mouse.y < self.area.y {
            Some(Edge::Top)
        } else if mouse.y >= self.area.bottom() {
            Some(Edge::Bottom)
        } else {
            None
        }
    }

    /// Counts one tick of the scroll timer. Returns the number of the
    /// ticks before this one since the drag went past the edge.
    pub fn tick(&mut self) -> u32 {
        let ticks = self.edge_ticks;
        self.edge_ticks = ticks.saturating_add(1);
        ticks
    }

    /// The first content line of the selection: the line of the press
    /// until the first drag.
    pub fn first_line(&self) -> i64 {
        self.bounds()
            .map_or(self.anchor.line, |(first, _)| first.line)
    }

    /// The first and the last selected cell, in the order of the text.
    fn bounds(&self) -> Option<(Point, Point)> {
        let end = self.end?;
        Some((end.min(self.anchor), end.max(self.anchor)))
    }

    /// The selected columns of `line`. The lines between the first and the
    /// last line have all columns of the area.
    fn columns(&self, line: i64, first: Point, last: Point) -> Range<u16> {
        let from = if line == first.line {
            first.x
        } else {
            self.area.x
        };
        let to = if line == last.line {
            last.x + 1
        } else {
            self.area.right()
        };
        from..to
    }

    /// Shows the selected cells on the screen in reverse video. `top` is
    /// the content line of the first row of the area. A cell that is
    /// already in reverse video becomes normal.
    pub fn highlight(&self, buf: &mut Buffer, top: i64) {
        let Some((first, last)) = self.bounds() else {
            return;
        };
        let rows = (first.line.max(top))..=(last.line.min(top + i64::from(self.area.height) - 1));
        for line in rows {
            let Ok(row) = u16::try_from(line - top) else {
                continue;
            };
            for x in self.columns(line, first, last) {
                if let Some(cell) = buf.cell_mut((x, self.area.y + row)) {
                    cell.modifier.toggle(Modifier::REVERSED);
                }
            }
        }
    }

    /// The selected text. `draw` draws one content line into a buffer of
    /// one row with the columns of the area. The text has one line for
    /// each row, without the spaces at the end of the row and without the
    /// empty rows at the end. A wide character is in the text when its
    /// first cell is selected.
    pub fn text(&self, mut draw: impl FnMut(i64, &mut Buffer)) -> String {
        let Some((first, last)) = self.bounds() else {
            return String::new();
        };
        let mut row = Buffer::empty(Rect::new(self.area.x, 0, self.area.width, 1));
        let lines: Vec<String> = (first.line..=last.line)
            .map(|line| {
                row.reset();
                draw(line, &mut row);
                let columns = self.columns(line, first, last);
                let mut text = String::new();
                let mut next = self.area.x;
                for x in self.area.x..columns.end {
                    if x < next {
                        continue;
                    }
                    let symbol = row.cell((x, 0)).map_or(" ", |cell| cell.symbol());
                    next = x + u16::try_from(text::width(symbol).max(1)).unwrap_or(1);
                    if x >= columns.start {
                        text.push_str(symbol);
                    }
                }
                text.trim_end().to_owned()
            })
            .collect();
        lines.join("\n").trim_end_matches('\n').to_owned()
    }
}

/// Copies the row of the content line `line` of `area` from the drawn
/// screen `screen` into `row`, for [`Selection::text`] with
/// [`Source::Screen`].
pub fn screen_row(screen: &Buffer, area: Rect, line: i64, row: &mut Buffer) {
    let Some(y) = u16::try_from(line)
        .ok()
        .and_then(|line| area.y.checked_add(line))
    else {
        return;
    };
    for x in area.x..area.right() {
        if let (Some(cell), Some(out)) = (screen.cell((x, y)), row.cell_mut((x, 0))) {
            *out = cell.clone();
        }
    }
}

#[cfg(test)]
mod tests {
    use ratatui::style::Style;
    use ratatui::text::Line;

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
        let mut selection = Selection::start(area, Source::Screen, from.0, from.1, 0).unwrap();
        selection.drag(to.0, to.1, 0);
        selection
    }

    fn read(selection: &Selection, buf: &Buffer) -> String {
        selection.text(|line, row| screen_row(buf, selection.area(), line, row))
    }

    #[test]
    fn a_selection_reads_the_rows_of_its_area_only() {
        let (buf, area) = screen(&["one two", "three", "four  x"]);
        assert_eq!(read(&select(area, (6, 1), (4, 2)), &buf), "two\nthr");
        assert_eq!(
            read(&select(area, (4, 2), (6, 1)), &buf),
            "two\nthr",
            "a drag back"
        );
        assert_eq!(read(&select(area, (2, 1), (3, 1)), &buf), "on");
        // Out of the area: the border and the padding are not selected.
        assert_eq!(
            read(&select(area, (3, 1), (11, 4)), &buf),
            "ne two\nthree\nfour  x"
        );
        assert_eq!(
            read(&select(area, (4, 3), (0, 0)), &buf),
            "one two\nthree\nfou"
        );
        assert_eq!(
            read(&select(area, (2, 2), (0, 3)), &buf),
            "three\nf",
            "left"
        );
    }

    #[test]
    fn a_click_selects_nothing() {
        let area = Rect::new(2, 1, 8, 3);
        assert_eq!(Selection::start(area, Source::Screen, 1, 1, 0), None);
        assert_eq!(Selection::start(area, Source::Screen, 2, 4, 0), None);
        let mut selection = Selection::start(area, Source::Screen, 3, 2, 0).unwrap();
        assert!(!selection.drag(3, 2, 0), "the same cell");
        assert!(!selection.is_active());
        assert_eq!(selection.text(|_, _| {}), "");
        assert!(selection.drag(4, 2, 0));
        assert!(!selection.drag(4, 2, 0));
        assert!(selection.drag(3, 2, 0), "back to the press: one cell");
        assert!(selection.is_active());
    }

    #[test]
    fn wide_characters_are_read_once() {
        let (buf, area) = screen(&["a漢字b"]);
        assert_eq!(read(&select(area, (2, 1), (9, 1)), &buf), "a漢字b");
        assert_eq!(read(&select(area, (3, 1), (4, 1)), &buf), "漢");
        assert_eq!(read(&select(area, (4, 1), (6, 1)), &buf), "字", "half");
    }

    #[test]
    fn the_highlight_reverses_the_selected_cells() {
        let (mut buf, area) = screen(&["abc", "def"]);
        buf[(3, 2)].modifier = Modifier::REVERSED;
        select(area, (3, 1), (3, 2)).highlight(&mut buf, 0);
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

    /// The text of 20 content lines `line 0` to `line 19`.
    fn document(line: i64, row: &mut Buffer) {
        let area = row.area;
        row.set_line(area.x, 0, &Line::raw(format!("line {line}")), area.width);
    }

    #[test]
    fn a_scroll_keeps_the_selection_on_its_lines() {
        let area = Rect::new(2, 1, 8, 3);
        // The area shows the lines 5 to 7. The press is on line 6.
        let mut selection = Selection::start(area, Source::Details, 4, 2, 5).unwrap();
        assert!(selection.drag(9, 4, 5), "below the area");
        assert_eq!(selection.edge(), Some(Edge::Bottom));
        assert_eq!(selection.text(document), "ne 6\nline 7");
        // The panel scrolls 4 lines: the end goes to the last row again.
        assert!(selection.follow(9));
        assert_eq!(
            selection.text(document),
            "ne 6\nline 7\nline 8\nline 9\nline 10\nline 11"
        );
        let mut buf = Buffer::empty(Rect::new(0, 0, 12, 5));
        selection.highlight(&mut buf, 9);
        let reversed = |y: u16| {
            (0..12)
                .filter(|&x| buf[(x, y)].modifier.contains(Modifier::REVERSED))
                .count()
        };
        assert_eq!(
            [
                reversed(0),
                reversed(1),
                reversed(2),
                reversed(3),
                reversed(4)
            ],
            [0, 8, 8, 8, 0],
            "the press is above the area"
        );

        // Back into the area and above it.
        assert!(selection.drag(5, 1, 9));
        assert_eq!(selection.edge(), None);
        assert_eq!(selection.text(document), "ne 6\nline 7\nline 8\nline");
        assert!(selection.drag(5, 0, 9));
        assert_eq!(selection.edge(), Some(Edge::Top));
        assert!(selection.follow(3));
        assert_eq!(selection.first_line(), 3);
        assert_eq!(selection.text(document), "line 3\nline 4\nline 5\nlin");
    }

    #[test]
    fn the_edge_ticks_start_again_at_each_edge() {
        let area = Rect::new(2, 1, 8, 3);
        let mut selection = Selection::start(area, Source::Details, 4, 2, 0).unwrap();
        assert_eq!(selection.edge(), None, "no drag");
        selection.drag(4, 4, 0);
        assert_eq!((selection.tick(), selection.tick()), (0, 1));
        selection.drag(5, 4, 0);
        assert_eq!(selection.tick(), 2, "the same edge");
        selection.drag(5, 0, 0);
        assert_eq!(selection.tick(), 0, "the other edge");
        selection.drag(5, 2, 0);
        selection.drag(5, 0, 0);
        assert_eq!(selection.tick(), 0, "a drag into the area");
    }
}

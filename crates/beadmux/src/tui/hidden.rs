//! The filter for hidden characters of the screen. All text of the TUI goes
//! through a buffer, so one filter of the buffer has all views, dialogs and
//! messages. The layout does not change: each character keeps its cell.

use ratatui::buffer::Buffer;

use super::text;

/// Marks a removed character. A buffer has no control character.
const REMOVED: char = '\0';

/// Removes the hidden characters from the cells. A joiner stays only
/// between two visible characters, also of two cells of a row. An empty
/// cell becomes a space.
pub fn filter_cells(buf: &mut Buffer) {
    let width = usize::from(buf.area.width).max(1);
    for row in buf.content.chunks_mut(width) {
        let mut line = String::new();
        // The index of each cell, and the number of its characters.
        let mut cells = Vec::with_capacity(width);
        let mut covered = 0;
        for (index, cell) in row.iter().enumerate() {
            // A wide character covers the next cell.
            if covered > 0 {
                covered -= 1;
                continue;
            }
            let symbol = cell.symbol();
            line.push_str(symbol);
            cells.push((index, symbol.chars().count()));
            covered = text::width(symbol).saturating_sub(1);
        }
        let Some(masked) = beadmux_core::mask_hidden(&line, REMOVED) else {
            continue;
        };
        let mut chars = masked.chars();
        for (index, count) in cells {
            let symbol: String = chars
                .by_ref()
                .take(count)
                .filter(|c| *c != REMOVED)
                .collect();
            if let Some(cell) = row.get_mut(index).filter(|cell| cell.symbol() != symbol) {
                cell.set_symbol(if symbol.is_empty() { " " } else { &symbol });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use beadmux_core::{NORMAL, SAMPLES};
    use ratatui::layout::Rect;

    use super::*;

    /// The text of a row after the filter, without the cells that a wide
    /// character covers.
    fn filtered(text: &str) -> String {
        let mut buf = Buffer::empty(Rect::new(0, 0, 60, 1));
        buf.set_string(0, 0, text, ratatui::style::Style::new());
        filter_cells(&mut buf);
        let mut out = String::new();
        let mut covered = 0;
        for cell in &buf.content {
            if covered > 0 {
                covered -= 1;
                continue;
            }
            out.push_str(cell.symbol());
            covered = super::text::width(cell.symbol()).saturating_sub(1);
        }
        out.trim_end().to_owned()
    }

    #[test]
    fn a_row_has_no_hidden_character() {
        for c in SAMPLES {
            let text = filtered(&format!("a{c} b"));
            let words: Vec<&str> = text.split_whitespace().collect();
            assert_eq!(words, ["a", "b"], "{c:?}");
            assert!(text.is_ascii(), "{c:?} {text:?}");
        }
        // A filler character has a width: its cells become spaces.
        assert_eq!(filtered("a\u{3164}b").replace(' ', ""), "ab");
    }

    #[test]
    fn normal_text_stays() {
        assert_eq!(filtered(NORMAL), NORMAL);
    }
}

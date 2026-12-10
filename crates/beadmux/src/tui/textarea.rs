//! A text input with more than one line, and the edit keys of all text
//! inputs. Each line is a one-line input, so the keys in a line are the keys
//! of the one-line inputs.

use std::mem;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use tui_input::backend::crossterm::to_input_request;
use tui_input::{Input, InputRequest, StateChanged};

use crate::tui::text;

/// Maps a key to an edit of a one-line input. These are the keys of
/// `tui_input`, and also `Alt-←` and `Alt-→`, which move the cursor one
/// word. Some terminals send `Alt-b` and `Alt-f` for `Option-←` and
/// `Option-→`, so these keys also move the cursor one word.
pub fn input_request(key: KeyEvent) -> Option<InputRequest> {
    let pressed = matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat);
    if pressed && key.modifiers == KeyModifiers::ALT {
        match key.code {
            KeyCode::Left | KeyCode::Char('b') => return Some(InputRequest::GoToPrevWord),
            KeyCode::Right | KeyCode::Char('f') => return Some(InputRequest::GoToNextWord),
            _ => {}
        }
    }
    to_input_request(&Event::Key(key))
}

/// Applies an edit key to a one-line input. Returns `None` when the key
/// changes nothing.
pub fn edit(input: &mut Input, key: KeyEvent) -> Option<StateChanged> {
    input.handle(input_request(key)?)
}

/// The lines and the cursor. The cursor is in `current`.
#[derive(Debug, Clone, Default)]
pub struct TextArea {
    /// The lines above the cursor line, from the top.
    above: Vec<Input>,
    current: Input,
    /// The lines below the cursor line, from the bottom: the last item is
    /// the line directly below the cursor line.
    below: Vec<Input>,
    /// The column for `up` and `down`: the column before the first of
    /// these moves, so that a short line between does not change it.
    goal: Option<usize>,
}

/// The text area wrapped to a width.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wrapped {
    pub rows: Vec<String>,
    /// The row and the column of the cursor.
    pub cursor: (usize, usize),
}

impl TextArea {
    /// A text area with the text. The cursor is at the end.
    pub fn new(value: &str) -> Self {
        let mut area = Self::default();
        area.insert_str(value);
        area
    }

    /// The text. A line break is `\n`.
    pub fn value(&self) -> String {
        self.lines()
            .map(Input::value)
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub fn is_empty(&self) -> bool {
        self.above.is_empty() && self.below.is_empty() && self.current.value().is_empty()
    }

    /// Inserts text at the cursor. `\n`, `\r\n` and `\r` start a new line.
    /// Another control character, for example a tab, becomes a space.
    pub fn insert_str(&mut self, text: &str) {
        for c in text.replace("\r\n", "\n").chars() {
            match c {
                '\n' | '\r' => self.newline(),
                c if c.is_control() => self.insert(' '),
                c => self.insert(c),
            }
        }
    }

    fn insert(&mut self, c: char) {
        self.goal = None;
        self.current.handle(InputRequest::InsertChar(c));
    }

    /// Splits the cursor line at the cursor.
    pub fn newline(&mut self) {
        self.goal = None;
        let (head, tail) = split(self.current.value(), self.current.cursor());
        self.above.push(Input::new(head));
        self.current = Input::new(tail).with_cursor(0);
    }

    /// Moves the cursor to the line above, in the goal column if the line is
    /// long enough. Returns false on the first line.
    pub fn up(&mut self) -> bool {
        let Some(line) = self.above.pop() else {
            return false;
        };
        let column = *self.goal.get_or_insert(self.current.cursor());
        self.below.push(mem::replace(&mut self.current, line));
        self.set_cursor(column);
        true
    }

    /// Moves the cursor to the line below, in the goal column if the line is
    /// long enough. Returns false on the last line.
    pub fn down(&mut self) -> bool {
        let Some(line) = self.below.pop() else {
            return false;
        };
        let column = *self.goal.get_or_insert(self.current.cursor());
        self.above.push(mem::replace(&mut self.current, line));
        self.set_cursor(column);
        true
    }

    /// Moves the cursor to the start of the paragraph. At the start of a
    /// paragraph, or between two paragraphs, moves the cursor to the start of
    /// the paragraph above. A paragraph is a group of lines between blank
    /// lines. Returns false when no paragraph starts above the cursor.
    pub fn paragraph_up(&mut self) -> bool {
        let blank: Vec<bool> = self.lines().map(|l| is_blank(l.value())).collect();
        let is_start = |j: usize| {
            !blank.get(j).copied().unwrap_or(true)
                && (j == 0 || blank.get(j - 1).copied().unwrap_or(true))
        };
        let line = self.above.len();
        let end = if self.current.cursor() > 0 {
            line + 1
        } else {
            line
        };
        let Some(start) = (0..end).rev().find(|&j| is_start(j)) else {
            return false;
        };
        self.go_to(start, 0);
        true
    }

    /// Moves the cursor to the end of the paragraph. At the end of a
    /// paragraph, or between two paragraphs, moves the cursor to the end of
    /// the paragraph below. Returns false when no paragraph ends below the
    /// cursor.
    pub fn paragraph_down(&mut self) -> bool {
        let blank: Vec<bool> = self.lines().map(|l| is_blank(l.value())).collect();
        let is_end = |j: usize| {
            !blank.get(j).copied().unwrap_or(true) && blank.get(j + 1).copied().unwrap_or(true)
        };
        let line = self.above.len();
        let at_end = self.current.cursor() == self.current.value().chars().count();
        let from = if at_end { line + 1 } else { line };
        let Some(end) = (from..blank.len()).find(|&j| is_end(j)) else {
            return false;
        };
        self.go_to(end, usize::MAX);
        true
    }

    /// Moves the cursor to the line `line`, from 0, in the column `column`.
    fn go_to(&mut self, line: usize, column: usize) {
        while self.above.len() > line && self.up() {}
        while self.above.len() < line && self.down() {}
        self.set_cursor(column);
        self.goal = None;
    }

    /// Applies an edit key. Backspace at the start of a line and Delete at
    /// the end of a line join two lines. Left and Right, also by words, go
    /// across lines.
    pub fn handle(&mut self, key: KeyEvent) {
        let Some(request) = input_request(key) else {
            return;
        };
        let at_start = self.current.cursor() == 0;
        let at_end = self.current.cursor() == self.current.value().chars().count();
        match request {
            InputRequest::DeletePrevChar if at_start => {
                if let Some(line) = self.above.pop() {
                    let column = line.value().chars().count();
                    self.current = Input::new(format!("{}{}", line.value(), self.current.value()));
                    self.set_cursor(column);
                }
            }
            InputRequest::DeleteNextChar if at_end => {
                if let Some(line) = self.below.pop() {
                    let column = self.current.cursor();
                    self.current = Input::new(format!("{}{}", self.current.value(), line.value()));
                    self.set_cursor(column);
                }
            }
            InputRequest::GoToPrevChar if at_start => {
                if self.up() {
                    self.set_cursor(usize::MAX);
                }
            }
            InputRequest::GoToNextChar if at_end => {
                if self.down() {
                    self.set_cursor(0);
                }
            }
            InputRequest::GoToPrevWord if at_start => {
                if self.up() {
                    self.set_cursor(usize::MAX);
                    self.current.handle(InputRequest::GoToPrevWord);
                }
            }
            InputRequest::GoToNextWord if at_end => {
                if self.down() {
                    self.set_cursor(0);
                    if !self.current.value().chars().next().is_some_and(is_word) {
                        self.current.handle(InputRequest::GoToNextWord);
                    }
                }
            }
            request => {
                self.current.handle(request);
            }
        }
        self.goal = None;
    }

    /// Wraps the lines at word boundaries to `columns`. A word that is longer
    /// than a row is cut. The cursor can be in the column `columns`, after
    /// the last character of a full row.
    pub fn wrap(&self, columns: usize) -> Wrapped {
        let columns = columns.max(1);
        let mut rows = Vec::new();
        let mut cursor = (0, 0);
        for (index, line) in self.lines().enumerate() {
            let chars: Vec<char> = line.value().chars().collect();
            let starts = row_starts(&chars, columns);
            if index == self.above.len() {
                let at = line.cursor();
                let row = starts.iter().rposition(|&s| s <= at).unwrap_or(0);
                let start = starts.get(row).copied().unwrap_or(0);
                let column = chars.get(start..at).map_or(0, width);
                cursor = (rows.len() + row, column);
            }
            let ends = starts.iter().skip(1).copied().chain([chars.len()]);
            for (start, end) in starts.iter().copied().zip(ends) {
                rows.push(chars.get(start..end).unwrap_or_default().iter().collect());
            }
        }
        Wrapped { rows, cursor }
    }

    fn lines(&self) -> impl Iterator<Item = &Input> {
        self.above
            .iter()
            .chain([&self.current])
            .chain(self.below.iter().rev())
    }

    /// Sets the cursor in the cursor line. A column after the end of the
    /// line puts the cursor at the end.
    fn set_cursor(&mut self, column: usize) {
        self.current = mem::take(&mut self.current).with_cursor(column);
    }
}

/// Splits a string before the character at `index`.
fn split(s: &str, index: usize) -> (String, String) {
    let at = s.char_indices().nth(index).map_or(s.len(), |(i, _)| i);
    (s[..at].to_owned(), s[at..].to_owned())
}

/// True when a line has only spaces or no characters.
fn is_blank(line: &str) -> bool {
    line.trim().is_empty()
}

/// True when `c` is a character of a word, as `tui_input` counts the words.
fn is_word(c: char) -> bool {
    !c.is_whitespace() && !c.is_ascii_punctuation()
}

fn width(chars: &[char]) -> usize {
    chars.iter().map(|&c| text::char_width(c)).sum()
}

/// The index of the first character of each row when a line wraps to
/// `columns`. A row breaks after its last space, else before the character
/// that does not fit. A space that does not fit stays at the end of the
/// row, in the column of the cursor.
fn row_starts(chars: &[char], columns: usize) -> Vec<usize> {
    let mut starts = vec![0];
    let mut start = 0;
    let mut used = 0;
    let mut after_space = None;
    for (i, &c) in chars.iter().enumerate() {
        let w = text::char_width(c);
        if used + w > columns && i > start {
            if c == ' ' {
                start = i + 1;
                starts.push(start);
                used = 0;
                after_space = None;
                continue;
            }
            start = after_space.filter(|&s| s > start).unwrap_or(i);
            starts.push(start);
            used = chars.get(start..i).map_or(0, width);
            after_space = None;
        }
        used += w;
        if c == ' ' {
            after_space = Some(i + 1);
        }
    }
    starts
}

#[cfg(test)]
mod tests {
    use crossterm::event::{KeyCode, KeyModifiers};

    use super::*;

    fn press(area: &mut TextArea, code: KeyCode) {
        area.handle(KeyEvent::new(code, KeyModifiers::NONE));
    }

    fn press_with(area: &mut TextArea, code: KeyCode, modifiers: KeyModifiers) {
        area.handle(KeyEvent::new(code, modifiers));
    }

    fn cursor(area: &TextArea) -> (usize, usize) {
        area.wrap(20).cursor
    }

    #[test]
    fn line_breaks_start_new_lines() {
        let mut area = TextArea::new("one\r\ntwo\rthree\tfour");
        assert_eq!(area.value(), "one\ntwo\nthree four");
        assert!(!area.is_empty());
        area.insert_str("\n");
        assert_eq!(area.value(), "one\ntwo\nthree four\n");
        assert!(TextArea::new("").is_empty());
        assert!(!TextArea::new("\n").is_empty());
    }

    #[test]
    fn newline_splits_the_line_at_the_cursor() {
        let mut area = TextArea::new("headtail");
        for _ in 0..4 {
            press(&mut area, KeyCode::Left);
        }
        area.newline();
        assert_eq!(area.value(), "head\ntail");
        assert_eq!(cursor(&area), (1, 0));
        area.insert_str("x");
        assert_eq!(area.value(), "head\nxtail");
    }

    #[test]
    fn backspace_and_delete_join_lines() {
        let mut area = TextArea::new("ab\ncd");
        press(&mut area, KeyCode::Home);
        press(&mut area, KeyCode::Backspace);
        assert_eq!(area.value(), "abcd");
        assert_eq!(cursor(&area), (0, 2));
        area.newline();
        assert!(area.up());
        press(&mut area, KeyCode::End);
        press(&mut area, KeyCode::Delete);
        assert_eq!(area.value(), "abcd");
        assert_eq!(cursor(&area), (0, 2));
        press(&mut area, KeyCode::Home);
        press(&mut area, KeyCode::Backspace);
        assert_eq!(area.value(), "abcd", "no line above the first line");
    }

    #[test]
    fn arrows_move_across_lines() {
        let mut area = TextArea::new("long line\nab\nlast line");
        assert_eq!(cursor(&area), (2, 9));
        assert!(area.up());
        assert_eq!(cursor(&area), (1, 2), "the line is shorter");
        assert!(area.up());
        assert_eq!(cursor(&area), (0, 9), "the goal column");
        assert!(!area.up(), "the first line");
        press(&mut area, KeyCode::Home);
        press(&mut area, KeyCode::Left);
        assert_eq!(cursor(&area), (0, 0));
        press(&mut area, KeyCode::End);
        press(&mut area, KeyCode::Right);
        assert_eq!(cursor(&area), (1, 0));
        press(&mut area, KeyCode::Left);
        assert_eq!(cursor(&area), (0, 9));
        assert!(area.down());
        assert_eq!(cursor(&area), (1, 2));
        assert!(area.down());
        assert!(!area.down(), "the last line");
        assert_eq!(cursor(&area), (2, 9));
    }

    #[test]
    fn alt_and_ctrl_arrows_move_one_word_in_a_line() {
        let alt = KeyModifiers::ALT;
        let mut input = Input::new("one two-three".to_owned());
        let mut edit_with = |code, modifiers| edit(&mut input, KeyEvent::new(code, modifiers));
        assert!(edit_with(KeyCode::Left, alt).is_some());
        assert!(edit_with(KeyCode::Left, alt).is_some());
        assert!(edit_with(KeyCode::Left, alt).is_some());
        assert_eq!(input.cursor(), 0);
        assert_eq!(edit(&mut input, KeyEvent::new(KeyCode::Left, alt)), None);
        for (code, modifiers, cursor) in [
            (KeyCode::Right, alt, 4),
            (KeyCode::Char('f'), alt, 8),
            (KeyCode::Right, KeyModifiers::CONTROL, 13),
            (KeyCode::Char('b'), alt, 8),
            (KeyCode::Left, KeyModifiers::CONTROL, 4),
        ] {
            edit(&mut input, KeyEvent::new(code, modifiers));
            assert_eq!(input.cursor(), cursor, "{modifiers:?} {code:?}");
        }
        assert_eq!(input.value(), "one two-three", "the moves do not type");
        let mut release = KeyEvent::new(KeyCode::Left, alt);
        release.kind = KeyEventKind::Release;
        assert_eq!(input_request(release), None);
    }

    #[test]
    fn word_moves_go_across_lines() {
        let alt = KeyModifiers::ALT;
        let mut area = TextArea::new("first line\n  - next");
        press(&mut area, KeyCode::Home);
        press_with(&mut area, KeyCode::Left, alt);
        assert_eq!(cursor(&area), (0, 6), "the last word of the line above");
        press_with(&mut area, KeyCode::Right, alt);
        assert_eq!(cursor(&area), (0, 10));
        press_with(&mut area, KeyCode::Right, alt);
        assert_eq!(cursor(&area), (1, 4), "the first word of the line below");
        press_with(&mut area, KeyCode::Right, alt);
        assert_eq!(cursor(&area), (1, 8));
        press_with(&mut area, KeyCode::Right, alt);
        assert_eq!(cursor(&area), (1, 8), "no line below the last line");
        assert_eq!(area.value(), "first line\n  - next");

        let mut area = TextArea::new("a\nb");
        press(&mut area, KeyCode::Home);
        assert!(area.up());
        press_with(&mut area, KeyCode::Left, KeyModifiers::CONTROL);
        assert_eq!(cursor(&area), (0, 0), "no line above the first line");
        press(&mut area, KeyCode::End);
        press_with(&mut area, KeyCode::Right, KeyModifiers::CONTROL);
        assert_eq!(cursor(&area), (1, 0), "a word at the start of the line");
    }

    #[test]
    fn paragraph_moves_go_to_the_start_and_the_end_of_paragraphs() {
        let text = "one\ntwo\n\n  \nthree\nfour\n\nfive";
        let mut area = TextArea::new(text);
        assert_eq!(cursor(&area), (7, 4));
        assert!(area.paragraph_up());
        assert_eq!(cursor(&area), (7, 0), "the start of the paragraph");
        assert!(area.paragraph_up());
        assert_eq!(cursor(&area), (4, 0), "a line with spaces is blank");
        assert!(area.paragraph_up());
        assert_eq!(cursor(&area), (0, 0));
        assert!(!area.paragraph_up(), "no paragraph above");
        assert_eq!(cursor(&area), (0, 0));

        assert!(area.paragraph_down());
        assert_eq!(cursor(&area), (1, 3), "the end of the paragraph");
        assert!(area.paragraph_down());
        assert_eq!(cursor(&area), (5, 4));
        assert!(area.paragraph_down());
        assert_eq!(cursor(&area), (7, 4));
        assert!(!area.paragraph_down(), "no paragraph below");
        assert_eq!(area.value(), text);

        assert!(area.up());
        assert_eq!(cursor(&area), (6, 0), "the goal column is 4");
        assert!(area.paragraph_up());
        assert_eq!(cursor(&area), (4, 0), "from a blank line");
        assert!(area.down());
        assert_eq!(cursor(&area), (5, 0), "the paragraph move clears the goal");
        assert!(area.up());
        assert!(area.up());
        assert!(area.paragraph_down());
        assert_eq!(cursor(&area), (5, 4), "from a blank line");

        let mut area = TextArea::new("\n\nfirst");
        press(&mut area, KeyCode::Home);
        assert!(!area.paragraph_up(), "only blank lines above");
        assert!(area.paragraph_down());
        assert_eq!(cursor(&area), (2, 5));
    }

    #[test]
    fn wrap_breaks_rows_at_spaces() {
        let wrapped = TextArea::new("the quick brown fox\n\nabcdefghij").wrap(8);
        assert_eq!(
            wrapped.rows,
            ["the ", "quick ", "brown ", "fox", "", "abcdefgh", "ij"]
        );
        assert_eq!(wrapped.cursor, (6, 2));
    }

    #[test]
    fn cursor_can_follow_a_full_row() {
        let mut area = TextArea::new("abcd efgh");
        let wrapped = area.wrap(4);
        assert_eq!(wrapped.rows, ["abcd ", "efgh"]);
        assert_eq!(wrapped.cursor, (1, 4));
        for _ in 0..5 {
            press(&mut area, KeyCode::Left);
        }
        assert_eq!(area.wrap(4).cursor, (0, 4), "before the space");
        press(&mut area, KeyCode::Right);
        assert_eq!(area.wrap(4).cursor, (1, 0), "after the space");
    }

    #[test]
    fn wide_characters_take_two_columns() {
        let wrapped = TextArea::new("日本語です").wrap(5);
        assert_eq!(wrapped.rows, ["日本", "語で", "す"]);
        assert_eq!(wrapped.cursor, (2, 2));
    }
}

//! The lines of the diff view (ARCHITECTURE 8.19). `update` uses them to
//! limit the scroll, and the view draws them.

use beadmux_core::diff::FileDiff;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use super::theme;

/// The columns of a tab in the plain colors.
const TAB: &str = "    ";

/// The files of a diff as one text: each file has the lines of the filter
/// output, or the lines of its patch in plain colors.
#[derive(Debug, Clone, Copy)]
pub struct DiffDoc<'a> {
    pub files: &'a [FileDiff],
    rendered: Option<&'a [Option<Vec<Line<'static>>>]>,
}

impl<'a> DiffDoc<'a> {
    /// `rendered` is the filter output of each file, if the filter ran.
    pub fn new(files: &'a [FileDiff], rendered: Option<&'a [Option<Vec<Line<'static>>>]>) -> Self {
        let rendered = rendered.filter(|r| r.len() == files.len());
        Self { files, rendered }
    }

    /// The filter output of the file `index`, if it has one.
    fn rendered_of(&self, index: usize) -> Option<&'a [Line<'static>]> {
        self.rendered?.get(index)?.as_deref()
    }

    /// The number of lines of the file `index`.
    fn len_of(&self, index: usize) -> usize {
        match self.rendered_of(index) {
            Some(lines) => lines.len(),
            None => self.files.get(index).map_or(0, |file| file.lines),
        }
    }

    /// The first line of each file.
    pub fn starts(&self) -> Vec<usize> {
        let mut next = 0;
        (0..self.files.len())
            .map(|index| {
                let start = next;
                next += self.len_of(index);
                start
            })
            .collect()
    }

    /// The number of lines of all files.
    pub fn total(&self) -> usize {
        (0..self.files.len()).map(|index| self.len_of(index)).sum()
    }

    /// The file of the line `line`: the last file that starts at or before
    /// it.
    pub fn file_at(&self, line: usize) -> Option<usize> {
        self.starts().iter().rposition(|start| *start <= line)
    }

    /// `count` lines from the line `from`.
    pub fn lines(&self, from: usize, count: usize) -> Vec<Line<'static>> {
        let mut out = Vec::new();
        let mut start = 0;
        for (index, file) in self.files.iter().enumerate() {
            let len = self.len_of(index);
            let skip = from.saturating_sub(start);
            let room = count - out.len();
            if room == 0 {
                break;
            }
            if skip < len {
                match self.rendered_of(index) {
                    Some(lines) => out.extend(lines.iter().skip(skip).take(room).cloned()),
                    None => out.extend(
                        file.patch
                            .lines()
                            .enumerate()
                            .skip(skip)
                            .take(room)
                            .map(|(row, text)| plain_line(file, row, text)),
                    ),
                }
            }
            start += len;
        }
        out
    }
}

/// `+3 -1`, or `binary`.
pub fn counts(added: u32, removed: u32, binary: bool) -> Vec<Span<'static>> {
    if binary {
        return vec![Span::styled("binary", theme::dim())];
    }
    vec![
        Span::styled(format!("+{added}"), Style::new().fg(theme::GREEN)),
        Span::raw(" "),
        Span::styled(format!("-{removed}"), Style::new().fg(theme::RED)),
    ]
}

/// The patch line `row` of `file` in plain colors: an added line green, a
/// removed line red, a hunk header dim.
fn plain_line(file: &FileDiff, row: usize, text: &str) -> Line<'static> {
    let style = if row == 0 {
        Style::new().add_modifier(Modifier::BOLD)
    } else if row < file.header_lines {
        theme::faint()
    } else {
        match text.chars().next() {
            Some('+') => Style::new().fg(theme::GREEN),
            Some('-') => Style::new().fg(theme::RED),
            Some('@') => theme::dim(),
            _ => Style::new(),
        }
    };
    Line::from(Span::styled(clean(text), style))
}

/// Untrusted patch text for the screen: a tab becomes spaces, and another
/// control character becomes a space.
fn clean(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\t' => out.push_str(TAB),
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use beadmux_core::diff::split;

    const PATCH: &str = "\
diff --git a/a.rs b/a.rs
--- a/a.rs
+++ b/a.rs
@@ -1,2 +1,2 @@
 keep
-old\tx
+new\u{1b}[31m
diff --git a/b.rs b/b.rs
--- a/b.rs
+++ b/b.rs
@@ -1 +1 @@
-b
+c";

    fn text(line: &Line<'_>) -> String {
        line.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    #[test]
    fn plain_colors_mark_the_added_and_removed_lines() {
        let files = split(PATCH);
        let doc = DiffDoc::new(&files, None);
        assert_eq!(doc.starts(), [0, 7]);
        assert_eq!(doc.total(), 13);
        assert_eq!(doc.file_at(6), Some(0));
        assert_eq!(doc.file_at(7), Some(1));
        let lines = doc.lines(0, 100);
        assert_eq!(lines.len(), 13);
        let style = |row: usize| lines[row].spans[0].style;
        assert!(style(0).add_modifier.contains(Modifier::BOLD));
        assert_eq!(
            style(1),
            theme::faint(),
            "a header line is not a removed line"
        );
        assert_eq!(style(3), theme::dim());
        assert_eq!(style(4), Style::new());
        assert_eq!(style(5).fg, Some(theme::RED));
        assert_eq!(style(6).fg, Some(theme::GREEN));
        assert_eq!(text(&lines[5]), "-old    x");
        assert_eq!(text(&lines[6]), "+new\\u{1b}[31m", "no control character");
        let window = doc.lines(6, 3);
        let window: Vec<String> = window.iter().map(text).collect();
        assert_eq!(
            window,
            ["+new\\u{1b}[31m", "diff --git a/b.rs b/b.rs", "--- a/b.rs"]
        );
    }

    #[test]
    fn the_filter_output_replaces_the_patch_of_its_file() {
        let files = split(PATCH);
        let rendered = vec![Some(vec![Line::raw("a.rs"), Line::raw("changed")]), None];
        let doc = DiffDoc::new(&files, Some(&rendered));
        assert_eq!(doc.starts(), [0, 2]);
        assert_eq!(doc.total(), 8);
        let lines: Vec<String> = doc.lines(1, 2).iter().map(text).collect();
        assert_eq!(lines, ["changed", "diff --git a/b.rs b/b.rs"]);
        // An output for other files does not apply.
        let stale = vec![None];
        assert_eq!(DiffDoc::new(&files, Some(&stale)).total(), 13);
    }
}

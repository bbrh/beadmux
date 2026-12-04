//! Text helpers: display width, truncation and word wrap with a hanging
//! indent.

use ratatui::style::Style;
use ratatui::text::{Line, Span};

/// The display width of a string in terminal columns.
pub fn width(s: &str) -> usize {
    Span::raw(s).width()
}

/// The display width of a character in terminal columns.
pub fn char_width(c: char) -> usize {
    let mut buf = [0; 4];
    width(c.encode_utf8(&mut buf))
}

/// Cuts a string to `max` columns. A cut string ends with `…`.
pub fn truncate(s: &str, max: usize) -> String {
    if width(s) <= max {
        return s.to_owned();
    }
    if max == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut used = 0;
    for c in s.chars() {
        let w = char_width(c);
        if used + w > max - 1 {
            break;
        }
        out.push(c);
        used += w;
    }
    out.push('…');
    out
}

/// Cuts a string to `max` columns from the start, so that the end stays.
/// A cut string starts with `…`.
pub fn truncate_start(s: &str, max: usize) -> String {
    if width(s) <= max {
        return s.to_owned();
    }
    if max == 0 {
        return String::new();
    }
    let mut kept = Vec::new();
    let mut used = 0;
    for c in s.chars().rev() {
        let w = char_width(c);
        if used + w > max - 1 {
            break;
        }
        kept.push(c);
        used += w;
    }
    std::iter::once('…').chain(kept.into_iter().rev()).collect()
}

/// Pads a string with spaces on the right to `width` columns.
pub fn pad(s: &str, columns: usize) -> String {
    let w = width(s);
    let mut out = s.to_owned();
    out.extend(std::iter::repeat_n(' ', columns.saturating_sub(w)));
    out
}

/// Formats a duration as a short age: `45s`, `4m`, `2h5m`, `3d`.
pub fn age(delta: chrono::TimeDelta) -> String {
    let secs = delta.num_seconds().max(0);
    match secs {
        0..60 => format!("{secs}s"),
        60..3600 => format!("{}m", secs / 60),
        3600..86400 => format!("{}h{}m", secs / 3600, secs % 3600 / 60),
        _ => format!("{}d", secs / 86400),
    }
}

/// Formats a duration in whole minutes, hours or days: `<1m`, `4m`, `2h`,
/// `3d`.
pub fn coarse_age(delta: chrono::TimeDelta) -> String {
    let secs = delta.num_seconds().max(0);
    match secs {
        0..60 => "<1m".to_owned(),
        60..3600 => format!("{}m", secs / 60),
        3600..86400 => format!("{}h", secs / 3600),
        _ => format!("{}d", secs / 86400),
    }
}

/// One logical line of a document. When the line wraps, each continuation
/// line starts with `indent` spaces.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DocLine {
    pub spans: Vec<Span<'static>>,
    pub indent: usize,
}

impl DocLine {
    pub fn new(spans: Vec<Span<'static>>) -> Self {
        Self { spans, indent: 0 }
    }

    pub fn blank() -> Self {
        Self::default()
    }

    pub fn indented(mut self, indent: usize) -> Self {
        self.indent = indent;
        self
    }

    pub fn is_blank(&self) -> bool {
        self.spans.iter().all(|s| s.content.trim().is_empty())
    }
}

/// Wraps the lines at word boundaries to `columns`. A word that is longer
/// than a line is cut.
pub fn wrap(lines: &[DocLine], columns: usize) -> Vec<Line<'static>> {
    let mut out = Vec::with_capacity(lines.len());
    for line in lines {
        wrap_one(line, columns.max(1), &mut out);
    }
    out
}

struct LineBuilder {
    spans: Vec<Span<'static>>,
    used: usize,
    start: usize,
}

impl LineBuilder {
    fn new(indent: usize) -> Self {
        let mut spans = Vec::new();
        if indent > 0 {
            spans.push(Span::raw(" ".repeat(indent)));
        }
        Self {
            spans,
            used: indent,
            start: indent,
        }
    }

    fn push(&mut self, text: &str, style: Style) {
        self.used += width(text);
        if let Some(last) = self.spans.last_mut()
            && last.style == style
        {
            last.content.to_mut().push_str(text);
            return;
        }
        self.spans.push(Span::styled(text.to_owned(), style));
    }

    fn is_empty(&self) -> bool {
        self.used == self.start
    }

    fn finish(mut self) -> Line<'static> {
        if let Some(last) = self.spans.last_mut() {
            let trimmed = last.content.trim_end().len();
            last.content.to_mut().truncate(trimmed);
        }
        Line::from(self.spans)
    }
}

fn wrap_one(line: &DocLine, columns: usize, out: &mut Vec<Line<'static>>) {
    let indent = line.indent.min(columns.saturating_sub(1));
    let mut current = LineBuilder::new(0);
    let mut leading = false;
    for span in &line.spans {
        for (is_space, piece) in pieces(&span.content) {
            let w = width(piece);
            if is_space {
                if leading {
                    continue;
                }
                if current.used + w > columns {
                    out.push(std::mem::replace(&mut current, LineBuilder::new(indent)).finish());
                    leading = true;
                    continue;
                }
                current.push(piece, span.style);
                continue;
            }
            leading = false;
            if current.used + w > columns && !current.is_empty() {
                out.push(std::mem::replace(&mut current, LineBuilder::new(indent)).finish());
            }
            if current.used + w <= columns {
                current.push(piece, span.style);
                continue;
            }
            let mut buf = [0; 4];
            for c in piece.chars() {
                let cw = char_width(c);
                if current.used + cw > columns && !current.is_empty() {
                    out.push(std::mem::replace(&mut current, LineBuilder::new(indent)).finish());
                }
                current.push(c.encode_utf8(&mut buf), span.style);
            }
        }
    }
    out.push(current.finish());
}

/// Splits a string into runs of whitespace and runs of other characters.
fn pieces(s: &str) -> impl Iterator<Item = (bool, &str)> {
    let mut rest = s;
    std::iter::from_fn(move || {
        let first = rest.chars().next()?;
        let space = first.is_whitespace();
        let end = rest
            .find(|c: char| c.is_whitespace() != space)
            .unwrap_or(rest.len());
        let (piece, tail) = rest.split_at(end);
        rest = tail;
        Some((space, piece))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(lines: &[Line<'_>]) -> Vec<String> {
        lines.iter().map(|l| l.to_string()).collect()
    }

    #[test]
    fn truncates_with_an_ellipsis() {
        assert_eq!(truncate("Session store", 20), "Session store");
        assert_eq!(truncate("Session store", 8), "Session…");
        assert_eq!(truncate("abc", 0), "");
        assert_eq!(truncate_start("bdd-root-demo-2", 20), "bdd-root-demo-2");
        assert_eq!(truncate_start("bdd-root-demo-2", 8), "…-demo-2");
        assert_eq!(truncate_start("abc", 0), "");
        assert_eq!(pad("ab", 4), "ab  ");
    }

    #[test]
    fn formats_ages() {
        let age_of = |s| age(chrono::TimeDelta::seconds(s));
        assert_eq!(age_of(-5), "0s");
        assert_eq!(age_of(45), "45s");
        assert_eq!(age_of(240), "4m");
        assert_eq!(age_of(7500), "2h5m");
        assert_eq!(age_of(3 * 86400 + 5), "3d");
    }

    #[test]
    fn formats_coarse_ages() {
        let age_of = |s| coarse_age(chrono::TimeDelta::seconds(s));
        assert_eq!(age_of(-5), "<1m");
        assert_eq!(age_of(59), "<1m");
        assert_eq!(age_of(60), "1m");
        assert_eq!(age_of(3599), "59m");
        assert_eq!(age_of(7500), "2h");
        assert_eq!(age_of(86399), "23h");
        assert_eq!(age_of(3 * 86400 + 5), "3d");
    }

    #[test]
    fn wraps_words_with_a_hanging_indent() {
        let line =
            DocLine::new(vec![Span::raw("• "), Span::raw("one two three four five")]).indented(2);
        let wrapped = wrap(&[line], 11);
        assert_eq!(plain(&wrapped), ["• one two", "  three", "  four five"]);
    }

    #[test]
    fn cuts_long_words() {
        let line = DocLine::new(vec![Span::raw("abcdefghij")]);
        assert_eq!(plain(&wrap(&[line], 4)), ["abcd", "efgh", "ij"]);
    }
}

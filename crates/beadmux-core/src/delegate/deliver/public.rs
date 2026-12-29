//! Untrusted text for the public text of a proposal.
//!
//! The titles, the commit subjects, the findings and the reasons come from
//! agents. The pull request shows them to everyone, the git host acts on
//! some of them, and a squash merge can copy them to a commit message. So
//! each text stays on one line and in its place:
//!
//! - It has no escape sequence, no control character and no hidden
//!   character ([`crate::delegate::text`]).
//! - `[path]` replaces an absolute path of this computer.
//! - A space breaks a mention (`@name`), a reference (`#1`, `GH-1`) and a
//!   web address. Then no person gets a message, and a word such as `Fixes`
//!   closes no issue. A Markdown escape is not sufficient: the git host
//!   looks for mentions in the text after Markdown, and it does not use
//!   Markdown in a commit message.
//! - [`inline`] escapes the Markdown and HTML characters.

use crate::agent::status::strip_ansi;
use crate::delegate::text::clean_block;

/// The directories whose content names this computer or its user.
const HOST_DIRS: [&str; 7] = [
    "/home/",
    "/Users/",
    "/root/",
    "/tmp/",
    "/private/",
    "/var/",
    "/run/",
];
/// The replacement of a path.
const PATH: &str = "[path]";
/// The characters with a function in Markdown or HTML at each place of a
/// line. The callers never put a text at the start of a line.
const MARKDOWN: &str = "\\`*_{}[]<>|~&$";

/// Makes untrusted text safe. `private` has more path prefixes of this
/// computer, for example the project root.
#[derive(Debug, Clone, Default)]
pub(super) struct Cleaner {
    private: Vec<String>,
}

impl Cleaner {
    pub fn new(private: impl IntoIterator<Item = String>) -> Self {
        let mut private: Vec<String> = private
            .into_iter()
            .map(|path| path.trim_end_matches('/').to_owned())
            .filter(|path| path.starts_with('/'))
            .collect();
        // The longest prefix first, so a rest of a path does not stay.
        private.sort_by_key(|path| std::cmp::Reverse(path.len()));
        private.dedup();
        Self { private }
    }

    /// One line of plain text with at most `limit` characters, and a mark
    /// when a part is missing. The title of a pull request is plain text.
    pub fn plain(&self, text: &str, limit: usize) -> String {
        let text = clean_block(&strip_ansi(text));
        let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
        let line = self.without_paths(&line);
        let mut chars = line.chars();
        let mut short: String = chars.by_ref().take(limit).collect();
        if chars.next().is_some() {
            short.push('…');
        }
        inert(&short)
    }

    /// [`Cleaner::plain`] for a place in a Markdown line, after other text.
    pub fn inline(&self, text: &str, limit: usize) -> String {
        let text = self.plain(text, limit);
        if text.is_empty() {
            return "(no text)".to_owned();
        }
        let mut out = String::with_capacity(text.len());
        for c in text.chars() {
            if MARKDOWN.contains(c) {
                out.push('\\');
            }
            out.push(c);
        }
        out
    }

    /// A name, for example a bead id or a branch, as a Markdown code span.
    pub fn code(&self, text: &str) -> String {
        const LIMIT: usize = 200;
        let text = self.plain(text, LIMIT).replace('`', "'");
        if text.is_empty() {
            "(no name)".to_owned()
        } else {
            format!("`{text}`")
        }
    }

    fn without_paths(&self, text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        let mut rest = text;
        while let Some(c) = rest.chars().next() {
            // `src/home/x` is a path of the project.
            let starts = !out.ends_with(|c: char| c.is_alphanumeric() || "_-.]".contains(c));
            let private = self.private.iter().any(|path| rest.starts_with(path));
            if private || (starts && HOST_DIRS.iter().any(|dir| rest.starts_with(dir))) {
                out.push_str(PATH);
                let end = |c: char| c.is_whitespace() || "\"'`()<>[]{},;|".contains(c);
                rest = rest.find(end).map_or("", |end| &rest[end..]);
            } else {
                out.push(c);
                rest = &rest[c.len_utf8()..];
            }
        }
        out
    }
}

/// `text` without a mention, a reference and a web address.
fn inert(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        out.push(c);
        let Some(&next) = chars.peek() else { break };
        let breaks = match c {
            '@' => !next.is_whitespace(),
            '#' => next.is_alphanumeric(),
            '/' => out.ends_with("://") && !next.is_whitespace(),
            '.' => ends_with(&out, "www."),
            '-' => next.is_ascii_digit() && ends_with(&out, "gh-"),
            _ => false,
        };
        if breaks {
            out.push(' ');
        }
    }
    out
}

/// True when `text` ends with the word `end` in ASCII, in small or in
/// capital letters.
fn ends_with(text: &str, end: &str) -> bool {
    let start = text.len().checked_sub(end.len());
    let parts = start.and_then(|start| text.split_at_checked(start));
    parts.is_some_and(|(before, tail)| {
        tail.eq_ignore_ascii_case(end) && !before.ends_with(char::is_alphanumeric)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cleaner() -> Cleaner {
        Cleaner::new(["/srv/app".to_owned(), "/srv/app/data/".to_owned()])
    }

    #[test]
    fn a_text_mentions_nobody_and_closes_no_issue() {
        let c = cleaner();
        for (raw, safe) in [
            ("Thanks @octocat", "Thanks @ octocat"),
            ("@org/team: a@b.c", "@ org/team: a@ b.c"),
            ("Fixes #12, closes GH-3", "Fixes # 12, closes GH- 3"),
            ("resolves o/r#4 gh-5", "resolves o/r# 4 gh- 5"),
            (
                "Fixes https://github.com/o/r/issues/1",
                "Fixes https:// github.com/o/r/issues/1",
            ),
            ("see WWW.example.test", "see WWW. example.test"),
            // A hidden character does not divide a mention that comes back
            // without it.
            ("@\u{200b}octocat #\u{2060}1", "@ octocat # 1"),
            ("high-5", "high-5"),
            ("C# and a # b @ c", "C# and a # b @ c"),
        ] {
            assert_eq!(c.plain(raw, 200), safe);
            assert_eq!(c.inline(raw, 200), safe);
            assert_eq!(c.code(raw), format!("`{safe}`"));
        }
    }

    #[test]
    fn a_text_stays_on_its_line_and_has_no_markdown_and_no_hidden_character() {
        let c = cleaner();
        let raw = "\u{1b}[31mred\u{1b}[0m\u{7}\n\n# Head\r\n- [x](y) <!-- `a` \u{202e}*b* &#64;c";
        let safe = r"red # Head - \[x\](y) \<!-- \`a\` \*b\* \&# 64;c";
        assert_eq!(c.inline(raw, 200), safe);
        assert_eq!(c.code("a`b\n`c"), "`a'b 'c`");
        assert_eq!(c.inline("abcdef", 3), "abc…");
        assert_eq!(c.inline("abc", 3), "abc");
        assert_eq!(c.inline("\u{200b}\n", 3), "(no text)");
        assert_eq!(c.code(" "), "(no name)");
    }

    #[test]
    fn a_text_has_no_path_of_this_computer() {
        let c = cleaner();
        for (raw, safe) in [
            ("in /home/me/src/a.rs:3 now", "in [path] now"),
            ("(/Users/me/x) and '/tmp/y'", "([path]) and '[path]'"),
            ("file:///home/me/x", "file:// [path]"),
            ("-I/srv/app/data/x -I/srv/app", "-I[path] -I[path]"),
            // The paths of the project and of a web route stay.
            ("src/home/page.rs /api/v1", "src/home/page.rs /api/v1"),
        ] {
            assert_eq!(c.plain(raw, 200), safe);
        }
        assert_eq!(Cleaner::new(["/".to_owned()]).plain("a/b", 9), "a/b");
    }
}

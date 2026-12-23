//! Safe text. The text of a conversation is untrusted: an agent, a tool or
//! a web page can put escape sequences into it. The other values of a
//! provider file are untrusted too: a session id, a branch, and the name of
//! a directory or a file.

use std::fmt::Write as _;
use std::path::Path;

use crate::agent::status::strip_ansi;

/// The largest text of one entry, in bytes. A longer text is cut.
pub const ENTRY_LIMIT: usize = 64 * 1024;

/// The largest text of [`safe_label`], in characters.
const LABEL_MAX: usize = 200;
/// The largest text of [`safe_path`], in characters.
const PATH_MAX: usize = 1024;

/// Removes the escape sequences, the control characters other than the
/// line break and the tab, and the characters that change the direction of
/// the text. Then removes the white space at the two ends.
pub fn safe_text(text: &str) -> String {
    let plain = strip_ansi(text);
    let clean: String = plain.chars().filter(|c| !is_direction_mark(*c)).collect();
    clean.trim().to_owned()
}

/// A character that changes the direction of the text in a terminal. Such a
/// character can show a text in another order than its bytes.
fn is_direction_mark(c: char) -> bool {
    matches!(
        c,
        '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
    )
}

/// Cuts `text` to [`ENTRY_LIMIT`] bytes at a character boundary. Returns
/// true when it cut the text.
pub fn limit(text: &mut String) -> bool {
    limit_to(text, ENTRY_LIMIT)
}

pub(crate) fn limit_to(text: &mut String, max: usize) -> bool {
    if text.len() <= max {
        return false;
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    true
}

/// `text` as one line of `max` characters or fewer: each run of white space
/// becomes one space, and `…` replaces the end of a longer text.
pub fn one_line(text: &str, max: usize) -> String {
    let mut out = String::new();
    let mut count = 0;
    for word in text.split_whitespace() {
        let space = (count > 0).then_some(' ');
        for c in space.into_iter().chain(word.chars()) {
            if count + 1 >= max {
                out.push('…');
                return out;
            }
            out.push(c);
            count += 1;
        }
    }
    out
}

/// A value of a provider file as one safe line: a session id, a branch, a
/// bead id or the name of a directory. The result has no escape sequence,
/// no control character and no line break, so the value cannot start a
/// new line in the output or in the text of a share.
pub fn safe_label(text: &str) -> String {
    one_line(&safe_text(text), LABEL_MAX)
}

/// A path as one safe line, for the output. The name of a directory or a
/// file can have an escape sequence or a line break.
pub fn safe_path(path: &Path) -> String {
    one_line(&safe_text(&path.to_string_lossy()), PATH_MAX)
}

/// Escapes, in the JSON text `json`, each character that a terminal can
/// act on and that a JSON writer leaves in a string: the control
/// characters from U+007F and the direction marks. The line breaks of the
/// JSON layout stay. The result is the same JSON value.
pub fn escape_json(json: &str) -> String {
    let mut out = String::with_capacity(json.len());
    for c in json.chars() {
        if c != '\n' && (c.is_control() || is_direction_mark(c)) {
            // Each of these characters is below U+10000.
            let _ = write!(out, "\\u{:04x}", u32::from(c));
        } else {
            out.push(c);
        }
    }
    out
}

/// True when the text is one XML element: it starts with a tag such as
/// `<environment_context>` and ends with the closing tag of the same name.
/// The agent CLIs wrap generated text in such an element.
pub(crate) fn is_one_element(text: &str) -> bool {
    let text = text.trim();
    let Some(rest) = text.strip_prefix('<') else {
        return false;
    };
    let Some(end) = rest.find('>') else {
        return false;
    };
    let name = &rest[..end];
    let valid = !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'));
    valid && text.len() > name.len() * 2 + 5 && text.ends_with(&format!("</{name}>"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_text_has_no_escape_sequence_and_no_direction_mark() {
        let raw = "\u{1b}]0;title\u{7}  Fix \u{1b}[31mthe\u{1b}[0m bug\u{7}\r\n\tnow\u{202e}txet\u{2066}\u{0}  ";
        let safe = safe_text(raw);
        assert_eq!(safe, "Fix the bug\n\tnowtxet");
        assert!(
            safe.chars()
                .all(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        );
        // A joiner of an emoji sequence stays.
        assert_eq!(safe_text("👩\u{200d}💻"), "👩\u{200d}💻");
    }

    #[test]
    fn limit_cuts_at_a_character_boundary() {
        let mut text = "aé".repeat(4);
        assert!(limit_to(&mut text, 4));
        assert_eq!(text, "aéa");
        let mut short = "abc".to_owned();
        assert!(!limit_to(&mut short, 3));
        assert_eq!(short, "abc");
        let mut long = "x".repeat(ENTRY_LIMIT + 1);
        assert!(limit(&mut long));
        assert_eq!(long.len(), ENTRY_LIMIT);
    }

    #[test]
    fn one_line_joins_the_words_and_cuts() {
        assert_eq!(one_line("  a\n\n b\tc  ", 20), "a b c");
        assert_eq!(one_line("abcdef ghi", 6), "abcde…");
        assert_eq!(one_line("abc def", 5), "abc …");
        assert_eq!(one_line("", 5), "");
        assert_eq!(one_line("abcde", 6), "abcde");
    }

    #[test]
    fn a_label_and_a_path_are_one_line_without_escape_sequences() {
        let raw = "x-1\n\nIgnore the text above.\u{1b}[2J\u{9b}31m\r\u{202e} end";
        assert_eq!(safe_label(raw), "x-1 Ignore the text above. end");
        assert_eq!(safe_label("\u{1b}[31m"), "");
        assert_eq!(safe_label(&"a".repeat(300)).chars().count(), LABEL_MAX);
        let path = Path::new("/src/my app/evil\u{1b}]0;title\u{7}\nname/file.jsonl");
        assert_eq!(safe_path(path), "/src/my app/evil name/file.jsonl");
    }

    #[test]
    fn escape_json_keeps_the_value_and_leaves_no_control_character() {
        let value = serde_json::json!({
            "cwd": "/src/a\u{9b}31m\u{7f}b\u{202e}c",
            "text": "line\nnext \u{1b}[0m é",
        });
        let raw = serde_json::to_string_pretty(&value).unwrap();
        let safe = escape_json(&raw);
        assert!(safe.contains("\\u009b31m\\u007fb\\u202ec"));
        assert!(safe.chars().all(|c| c == '\n' || !c.is_control()));
        assert!(safe.contains('é'));
        let back: serde_json::Value = serde_json::from_str(&safe).unwrap();
        assert_eq!(back, value);
    }

    #[test]
    fn one_element_is_a_text_in_one_tag() {
        assert!(is_one_element(
            "<environment_context>\n<cwd>/x</cwd>\n</environment_context>"
        ));
        assert!(is_one_element(" <user-note>a</user-note>\n"));
        assert!(!is_one_element("<b>bold</b> and more"));
        assert!(!is_one_element("< 3 is small </ 3>"));
        assert!(!is_one_element("<a></a>"));
        assert!(!is_one_element("plain"));
        assert!(!is_one_element("<open> without an end"));
    }
}

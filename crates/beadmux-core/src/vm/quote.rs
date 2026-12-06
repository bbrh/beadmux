//! Safe quoting of values for the Lima YAML, the shell script and the ssh
//! config. A value from the global configuration never goes unquoted into
//! these files.

use std::fmt::Write as _;

/// A YAML double-quoted scalar. `"` and `\` get a backslash. A control
/// character and each character that a YAML parser can read as a line
/// break or a byte order mark become a `\u` escape.
pub(crate) fn yaml_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if needs_escape(c) => {
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// A YAML value for a multi-line text, for example a script. The value is
/// a literal block scalar with `indent` spaces before each line when the
/// text allows it, else a double-quoted scalar ([`yaml_string`]). The value
/// starts after `key: ` and ends without a line break.
pub(crate) fn yaml_text(text: &str, indent: usize) -> String {
    // The first line with text sets the indentation of the block.
    let first = text.lines().find(|line| !line.is_empty()).unwrap_or("");
    let body = text.trim_end_matches('\n');
    let plain = !body.is_empty()
        && !first.starts_with([' ', '\t'])
        && !text
            .chars()
            .any(|c| c != '\t' && c != '\n' && needs_escape(c));
    if !plain {
        return yaml_string(text);
    }
    // The chomping indicator keeps the line breaks at the end as they are.
    let chomp = match text.len() - body.len() {
        0 => "-",
        1 => "",
        _ => "+",
    };
    let pad = " ".repeat(indent);
    let mut out = format!("|{chomp}");
    for line in text.split('\n').take(body.split('\n').count()) {
        out.push('\n');
        if !line.is_empty() {
            out.push_str(&pad);
            out.push_str(line);
        }
    }
    // With `+`, the empty lines at the end are part of the value.
    for _ in 1..text.len() - body.len() {
        out.push('\n');
    }
    out
}

/// A control character, a Unicode line or paragraph separator, or the
/// byte order mark.
fn needs_escape(c: char) -> bool {
    c.is_control() || matches!(c, '\u{2028}' | '\u{2029}' | '\u{feff}')
}

/// A word for `sh` and `bash`: the value in single quotes. Each `'` in the
/// value becomes `'\''`.
pub(crate) fn sh_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_yaml_string_escapes_quotes_backslashes_and_line_breaks() {
        assert_eq!(yaml_string("8GiB"), "\"8GiB\"");
        assert_eq!(
            yaml_string("a \"b\" \\c\nd\u{2028}e"),
            "\"a \\\"b\\\" \\\\c\\u000ad\\u2028e\""
        );
        // The escapes of a YAML double-quoted scalar are also JSON escapes.
        let value = "x \"y\" 'z' \\ \t\r\n\u{1b}\u{85}\u{feff} end";
        let back: String = serde_json::from_str(&yaml_string(value)).unwrap();
        assert_eq!(back, value);
    }

    #[test]
    fn a_text_is_a_literal_block_when_it_can_be() {
        assert_eq!(yaml_text("a\n  b\n\nc\n", 4), "|\n    a\n      b\n\n    c");
        assert_eq!(yaml_text("a", 2), "|-\n  a");
        assert_eq!(yaml_text("a\n\n\n", 2), "|+\n  a\n\n");
        assert_eq!(
            yaml_text("echo \"a b\" 'c' $d # e\n", 2),
            "|\n  echo \"a b\" 'c' $d # e"
        );
    }

    #[test]
    fn a_text_that_a_block_cannot_hold_is_a_quoted_string() {
        assert_eq!(yaml_text("", 2), "\"\"");
        assert_eq!(yaml_text(" a\n", 2), "\" a\\u000a\"");
        assert_eq!(yaml_text("a\r\nb\n", 2), "\"a\\u000d\\u000ab\\u000a\"");
        assert_eq!(yaml_text("a\u{2028}b", 2), "\"a\\u2028b\"");
        assert_eq!(yaml_text("\n", 2), "\"\\u000a\"");
        assert_eq!(yaml_text("\n b\n", 2), "\"\\u000a b\\u000a\"");
    }

    #[test]
    fn a_shell_word_keeps_quotes_and_spaces() {
        assert_eq!(sh_quote("1.3.4"), "'1.3.4'");
        assert_eq!(sh_quote("it's a \"b\" $c"), "'it'\\''s a \"b\" $c'");
        assert_eq!(sh_quote(""), "''");
    }
}

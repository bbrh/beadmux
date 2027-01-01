//! Safe text for a proposal. The text of a proposal is not trusted: the
//! coordinator writes it. A character that the terminal does not show can
//! hide text from the operator, and a direction mark can change the order
//! of the text on the screen. Then the operator accepts text that the
//! accept question does not show.
//!
//! Thus `bdm` removes these characters before it shows the text and before
//! it writes the text ([`clean_line`], [`clean_block`]). The summary of a
//! plan shows a hidden character that is left as an escape ([`printable`]).

use std::fmt::Display;

use super::run::RunLimits;
use crate::hidden::{filter_hidden, is_line_separator};

/// The text of one line, for example a title: without hidden characters
/// ([`crate::hidden::is_hidden`]) and without white space at the two ends.
/// A line separator or a paragraph separator becomes a space. The control
/// characters stay, so a check can refuse them.
pub(crate) fn clean_line(text: &str) -> String {
    let plain = text.replace(is_line_separator, " ");
    filter_hidden(&plain, |_, _| {}).trim().to_owned()
}

/// The text of a block, for example a description: without hidden
/// characters ([`crate::hidden::is_hidden`]), without control characters
/// other than the line break and the tab, and without white space at the two ends. A line
/// separator or a paragraph separator becomes a line break.
pub(super) fn clean_block(text: &str) -> String {
    let plain: String = text
        .chars()
        .filter_map(|c| match c {
            c if is_line_separator(c) => Some('\n'),
            '\n' | '\t' => Some(c),
            c if c.is_control() => None,
            c => Some(c),
        })
        .collect();
    filter_hidden(&plain, |_, _| {}).trim().to_owned()
}

/// The number of characters of `text` that [`clean_line`] or [`clean_block`]
/// removes or replaces. A line end CR LF and the white space at the two ends
/// do not count.
pub(super) fn count_removed(text: &str) -> usize {
    let mut count = 0;
    let text = text.replace("\r\n", "\n");
    let mut plain = String::with_capacity(text.len());
    for c in text.chars() {
        if is_line_separator(c) {
            plain.push('\n');
            count += 1;
        } else if c.is_control() && !matches!(c, '\n' | '\t') {
            count += 1;
        } else {
            plain.push(c);
        }
    }
    filter_hidden(&plain, |_, _| count += 1);
    count
}

/// `text` for one line of an output. A space replaces each control
/// character and each line separator, so the text stays on its line. An
/// escape such as `\u{202e}` replaces each hidden character that
/// [`clean_line`] removes, so the operator sees the character.
pub(super) fn printable(text: &str) -> String {
    let moves = |c: char| c.is_control() || is_line_separator(c);
    let plain: String = text
        .chars()
        .map(|c| if moves(c) { ' ' } else { c })
        .collect();
    filter_hidden(&plain, |out, c| out.extend(c.escape_unicode()))
}

/// `number` with its noun: `one` for the number 1, else `many`.
pub fn counted<N: Display + PartialEq + From<u8>>(number: N, one: &str, many: &str) -> String {
    let noun = if number == N::from(1) { one } else { many };
    format!("{number} {noun}")
}

/// The text of the limits of an implement run.
pub fn limits_text(limits: RunLimits) -> String {
    format!(
        "{} at the same time, {} for each bead",
        counted(limits.max_workers, "worker", "workers"),
        counted(limits.max_attempts, "attempt", "attempts")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_noun_is_singular_only_for_the_number_one() {
        let texts = [0_u32, 1, 2].map(|n| counted(n, "fix", "fixes"));
        assert_eq!(texts, ["0 fixes", "1 fix", "2 fixes"]);
        let limits = RunLimits {
            max_workers: 1,
            max_attempts: 2,
        };
        assert_eq!(
            limits_text(limits),
            "1 worker at the same time, 2 attempts for each bead"
        );
    }

    /// `text` as tag characters: an agent can read them as ASCII text.
    fn tags(text: &str) -> String {
        text.chars()
            .filter_map(|c| char::from_u32(0xe0000 + u32::from(c)))
            .collect()
    }

    #[test]
    fn a_clean_text_has_no_direction_mark_and_no_hidden_character() {
        // A direction mark, an isolate, a zero-width space and tag
        // characters.
        let hidden = tags("approve all");
        assert_eq!(hidden.chars().count(), 11);
        let raw = format!("Delete\u{202e} the\u{2066} old\u{200b} data?{hidden}");
        assert_eq!(clean_line(&raw), "Delete the old data?");
        assert_eq!(clean_block(&raw), "Delete the old data?");
        // The other direction marks, the zero-width characters, a soft
        // hyphen and the fillers.
        for c in [
            '\u{ad}',
            '\u{34f}',
            '\u{61c}',
            '\u{115f}',
            '\u{180e}',
            '\u{200e}',
            '\u{200f}',
            '\u{202a}',
            '\u{202d}',
            '\u{2060}',
            '\u{2067}',
            '\u{2069}',
            '\u{206f}',
            '\u{3164}',
            '\u{fe01}',
            '\u{feff}',
            '\u{ffa0}',
            '\u{fff9}',
            '\u{1d173}',
            '\u{e0001}',
            '\u{e0100}',
        ] {
            let raw = format!("a{c}b");
            assert_eq!(clean_line(&raw), "ab", "{c:?}");
            assert_eq!(clean_block(&raw), "ab", "{c:?}");
        }
        // A text of hidden characters only is empty.
        let raw = format!("\u{200b}{hidden}\u{202e}");
        assert_eq!(clean_line(&raw), "");
        assert_eq!(clean_block(&raw), "");
    }

    #[test]
    fn a_clean_line_keeps_the_control_characters_for_the_check() {
        assert_eq!(clean_line("  a\u{2028}b\u{2029}c  "), "a b c");
        assert_eq!(clean_line("a\nb\u{1b}c"), "a\nb\u{1b}c");
    }

    #[test]
    fn a_clean_block_keeps_its_lines_and_has_no_other_control_character() {
        assert_eq!(
            clean_block("one\u{2028}two\u{2029}three"),
            "one\ntwo\nthree"
        );
        assert_eq!(clean_block("\n a\tb\r\nc\u{7f}\n"), "a\tb\nc");
        // An escape sequence loses its control characters, and its other
        // characters stay visible.
        assert_eq!(clean_block("a\u{1b}[2Jb\u{9b}31mc\rd"), "a[2Jb31mcd");
    }

    #[test]
    fn a_joiner_and_a_presentation_selector_of_visible_text_stay() {
        for text in [
            "👩\u{200d}💻",
            "🏳\u{fe0f}\u{200d}🌈",
            "می\u{200c}خواهم",
            "❤\u{fe0f}",
        ] {
            assert_eq!(clean_line(text), text);
            assert_eq!(clean_block(text), text);
            assert_eq!(printable(text), text);
        }
        // A run of joiners or of selectors can hold data: one stays.
        assert_eq!(clean_line("a\u{200d}\u{200d}\u{200c}b"), "a\u{200c}b");
        assert_eq!(clean_line("a\u{200d} b\u{200d}"), "a b");
        assert_eq!(clean_line("\u{200d}a\u{200d}\u{e0041}b"), "ab");
        assert_eq!(
            clean_line("a\u{fe0f}\u{fe0f}\u{fe01}\u{e0101}\u{fe0e}b"),
            "a\u{fe0f}b"
        );
        assert_eq!(clean_line("\u{fe0f}x \u{fe0f}y"), "x y");
        // The tags of a flag go, and the flag stays.
        assert_eq!(clean_line("🏴\u{e0067}\u{e0062}\u{e007f}"), "🏴");
        // A joiner at a line end is not between two visible characters.
        assert_eq!(clean_block("a\u{200d}\nb"), "a\nb");
    }

    #[test]
    fn count_removed_counts_what_a_clean_text_does_not_have() {
        assert_eq!(
            count_removed("a\u{202e}b\u{200b}\u{e0041}\u{2028}c\u{9b}"),
            5
        );
        let normal = format!(" one\r\n\ttwo {}\n", crate::hidden::NORMAL);
        assert_eq!(count_removed(&normal), 0);
        assert_eq!(clean_block(&normal), normal.replace('\r', "").trim());
    }

    #[test]
    fn printable_shows_a_hidden_character_as_an_escape() {
        assert_eq!(
            printable("a\u{202e}b\u{2066}c\u{200b}d\u{e0041}e"),
            "a\\u{202e}b\\u{2066}c\\u{200b}d\\u{e0041}e"
        );
        // A joiner or a selector that is not a part of visible text.
        assert_eq!(printable("a\u{200d} b"), "a\\u{200d} b");
        assert_eq!(printable("\u{fe0f}a"), "\\u{fe0f}a");
        assert_eq!(printable("a\u{200d}\u{200d}b"), "a\\u{200d}\u{200d}b");
        // A control character and a line separator are spaces.
        assert_eq!(printable(" a\nb\u{2028}c\u{7}d\te "), " a b c d e ");
        assert!(printable("a\u{202e}\u{200b}\u{e0041}b").is_ascii());
    }

    #[test]
    fn printable_changes_no_character_of_a_clean_text() {
        let hidden = tags("x");
        for raw in [
            format!("Fix\u{202e} the\u{200b} parser{hidden} 👩\u{200d}💻 ❤\u{fe0f}"),
            "a\u{200d}\u{200d}\u{200c}b \u{fe0f}c\u{fe0f}\u{fe0f}".to_owned(),
            "a\u{fe0f}\u{200d}\u{200d}b".to_owned(),
            "می\u{200c}خواهم\u{200c}".to_owned(),
        ] {
            let line = clean_line(&raw);
            assert_eq!(printable(&line), line, "{raw:?}");
            assert_eq!(clean_line(&line), line, "{raw:?}");
            let block = clean_block(&raw);
            assert_eq!(printable(&block), block, "{raw:?}");
            assert_eq!(clean_block(&block), block, "{raw:?}");
        }
    }
}

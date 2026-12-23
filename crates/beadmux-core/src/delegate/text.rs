//! Safe text for a proposal. The text of a proposal is not trusted: the
//! coordinator writes it. A character that the terminal does not show can
//! hide text from the operator, and a direction mark can change the order
//! of the text on the screen. Then the operator accepts text that the
//! accept question does not show.
//!
//! Thus `bdm` removes these characters before it shows the text and before
//! it writes the text ([`clean_line`], [`clean_block`]). The summary of a
//! plan shows a hidden character that is left as an escape ([`printable`]).
//!
//! The filters of the decision records (`decisions/text.rs`) and of the
//! conversation history (`history/text.rs`) have the same set of hidden
//! characters. A later change can make one filter from the three.

/// What the filter does with a hidden character that is not a part of
/// visible text.
#[derive(Clone, Copy, PartialEq)]
enum Hidden {
    /// The character goes.
    Remove,
    /// An escape such as `\u{202e}` replaces the character.
    Escape,
}

/// The text of one line, for example a title: without hidden characters
/// ([`is_hidden`]) and without white space at the two ends. A line
/// separator or a paragraph separator becomes a space. The control
/// characters stay, so a check can refuse them.
pub(super) fn clean_line(text: &str) -> String {
    let plain = text.replace(['\u{2028}', '\u{2029}'], " ");
    filter(&plain, Hidden::Remove).trim().to_owned()
}

/// The text of a block, for example a description: without hidden
/// characters ([`is_hidden`]), without control characters other than the
/// line break and the tab, and without white space at the two ends. A line
/// separator or a paragraph separator becomes a line break.
pub(super) fn clean_block(text: &str) -> String {
    let plain: String = text
        .chars()
        .filter_map(|c| match c {
            '\u{2028}' | '\u{2029}' => Some('\n'),
            '\n' | '\t' => Some(c),
            c if c.is_control() => None,
            c => Some(c),
        })
        .collect();
    filter(&plain, Hidden::Remove).trim().to_owned()
}

/// `text` for one line of an output. A space replaces each control
/// character and each line separator, so the text stays on its line. An
/// escape such as `\u{202e}` replaces each hidden character that
/// [`clean_line`] removes, so the operator sees the character.
pub(super) fn printable(text: &str) -> String {
    let moves = |c: char| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}');
    let plain: String = text
        .chars()
        .map(|c| if moves(c) { ' ' } else { c })
        .collect();
    filter(&plain, Hidden::Escape)
}

/// Removes or escapes the hidden characters of `text` ([`is_hidden`]).
///
/// Two kinds of hidden characters stay, because visible text needs them:
///
/// - One joiner (U+200C or U+200D) between two visible characters: an
///   emoji sequence, or a word of a script that uses joiners.
/// - One presentation selector (U+FE0E or U+FE0F) after a visible
///   character.
fn filter(text: &str, hidden: Hidden) -> String {
    /// What the last character of the result is.
    #[derive(PartialEq)]
    enum Last {
        /// Not a visible character.
        Other,
        /// A visible character.
        Visible,
        /// A presentation selector after a visible character.
        Selector,
    }
    let mut out = String::with_capacity(text.len());
    let mut last = Last::Other;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        let stays = match c {
            '\u{200c}' | '\u{200d}' => {
                let next = chars.peek().is_some_and(|next| is_visible(*next));
                last != Last::Other && next
            }
            '\u{fe0e}' | '\u{fe0f}' => last == Last::Visible,
            c => !is_hidden(c),
        };
        if !stays {
            if hidden == Hidden::Escape {
                out.extend(c.escape_unicode());
            }
            continue;
        }
        out.push(c);
        last = match c {
            '\u{fe0e}' | '\u{fe0f}' => Last::Selector,
            c if is_visible(c) => Last::Visible,
            _ => Last::Other,
        };
    }
    out
}

/// True for a character with a visible form.
fn is_visible(c: char) -> bool {
    !c.is_whitespace() && !c.is_control() && !is_hidden(c)
}

/// A character that a terminal does not show, or that changes the
/// direction of the text: a code point with the Unicode property
/// `Default_Ignorable_Code_Point`, or an interlinear annotation character.
/// The list has the direction marks, the zero-width characters, the soft
/// hyphen, the filler characters, the variation selectors and the tag
/// characters (U+E0000 to U+E0FFF). A tag character has the form of an
/// ASCII character for an agent, and no form on the screen.
fn is_hidden(c: char) -> bool {
    matches!(
        c,
        '\u{00ad}'
            | '\u{034f}'
            | '\u{061c}'
            | '\u{115f}'..='\u{1160}'
            | '\u{17b4}'..='\u{17b5}'
            | '\u{180b}'..='\u{180f}'
            | '\u{200b}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}'
            | '\u{3164}'
            | '\u{fe00}'..='\u{fe0f}'
            | '\u{feff}'
            | '\u{ffa0}'
            | '\u{fff0}'..='\u{fffb}'
            | '\u{1bca0}'..='\u{1bca3}'
            | '\u{1d173}'..='\u{1d17a}'
            | '\u{e0000}'..='\u{e0fff}'
    )
}

#[cfg(test)]
mod tests {
    use super::*;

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

//! The hidden characters: one set and one filter for all untrusted text.
//!
//! A character that a terminal does not show can hide text from the
//! operator, and an agent can read this text. A direction mark can change
//! the order of the text on the screen.

/// A character that a terminal does not show, or that changes the
/// direction of the text: a code point with the Unicode property
/// `Default_Ignorable_Code_Point`, or an interlinear annotation character.
/// The list has the direction marks, the zero-width characters, the soft
/// hyphen, the filler characters, the variation selectors and the tag
/// characters (U+E0000 to U+E0FFF). A tag character has the form of an
/// ASCII character for an agent, and no form on the screen.
pub(crate) fn is_hidden(c: char) -> bool {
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

/// True for the line separator and the paragraph separator. They can look
/// like a line end, and they are not control characters.
pub(crate) fn is_line_separator(c: char) -> bool {
    matches!(c, '\u{2028}' | '\u{2029}')
}

/// True for a character with a visible form.
fn is_visible(c: char) -> bool {
    !c.is_whitespace() && !c.is_control() && !is_hidden(c)
}

/// Removes each hidden character ([`is_hidden`]), also a joiner in an
/// emoji sequence. A line separator or a paragraph separator becomes a
/// line break.
pub fn strip_hidden(text: &str) -> String {
    text.chars()
        .filter(|&c| !is_hidden(c))
        .map(|c| if is_line_separator(c) { '\n' } else { c })
        .collect()
}

/// Removes the hidden characters that are not a part of visible text. For
/// each removed character, `replace` can write a text to the result.
///
/// Two kinds of hidden characters stay, because visible text needs them:
///
/// - One joiner (U+200C or U+200D) between two visible characters: an
///   emoji sequence, or a word of a script that uses joiners.
/// - One presentation selector (U+FE0E or U+FE0F) after a visible
///   character.
pub(crate) fn filter_hidden(text: &str, mut replace: impl FnMut(&mut String, char)) -> String {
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
            replace(&mut out, c);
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

/// One or more characters of each group that is not safe in untrusted
/// text, for the tests of the callers.
#[cfg(test)]
pub(crate) const SAMPLES: [char; 17] = [
    '\u{202a}',
    '\u{202e}',
    '\u{2066}',
    '\u{2069}',
    '\u{200e}',
    '\u{200f}',
    '\u{61c}',
    '\u{200b}',
    '\u{200c}',
    '\u{200d}',
    '\u{2060}',
    '\u{feff}',
    '\u{e0000}',
    '\u{e0041}',
    '\u{e007f}',
    '\u{2028}',
    '\u{2029}',
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_hidden_leaves_no_hidden_character() {
        for c in SAMPLES {
            let expected = if is_line_separator(c) { "a\nb" } else { "ab" };
            assert_eq!(strip_hidden(&format!("a{c}b")), expected, "{c:?}");
        }
        for text in [
            "Привет, мир\n",
            "你好，世界",
            "日本語\tテスト",
            "한국어",
            "é ✅",
        ] {
            assert_eq!(strip_hidden(text), text);
        }
    }
}

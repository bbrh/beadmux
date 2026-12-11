//! The pane title that an agent sets, as a label of its session.
//!
//! Claude Code sets the terminal title to a short title of its task, with a
//! status glyph before the text: `✳` when it waits, and a braille spinner
//! frame while it works. `bdm` shows its own status glyph, so the label
//! does not keep the glyph of the agent.

use super::prompt::clean_line;

/// The longest label in characters. A longer label ends with `…`.
const MAX_CHARS: usize = 100;

/// The status glyphs of Claude Code that are not braille spinner frames.
const STATUS_GLYPHS: [char; 5] = ['✳', '✢', '✶', '✻', '✽'];

/// Makes a session label from the pane title `raw`. The title is untrusted
/// text: the label has no control characters, one space between the words,
/// no status glyph at the start and at most [`MAX_CHARS`] characters.
///
/// Returns `None` when nothing is left, or when the title is only one of
/// `names` (the agent id, its display name or its program), case ignored.
pub(crate) fn session_title(raw: &str, names: &[&str]) -> Option<String> {
    let cleaned = clean_line(raw);
    let mut words = cleaned.split_whitespace().peekable();
    if words.peek().is_some_and(|word| is_status_glyph(word)) {
        words.next();
    }
    let text = words.collect::<Vec<_>>().join(" ");
    if text.is_empty() || names.iter().any(|name| text.eq_ignore_ascii_case(name)) {
        return None;
    }
    Some(limit(text))
}

/// Makes a custom name of an agent session or a terminal from `raw`: no
/// control characters, one space between the words and at most
/// [`MAX_CHARS`] characters. Returns `None` when nothing is left: then the
/// session or the terminal shows its default label.
pub(crate) fn custom_name(raw: &str) -> Option<String> {
    let text = clean_line(raw)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    (!text.is_empty()).then(|| limit(text))
}

/// Cuts `text` to [`MAX_CHARS`] characters. A longer text ends with `…`.
fn limit(text: String) -> String {
    if text.chars().count() <= MAX_CHARS {
        return text;
    }
    let mut cut: String = text.chars().take(MAX_CHARS - 1).collect();
    cut.push('…');
    cut
}

fn is_status_glyph(word: &str) -> bool {
    let mut chars = word.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) => STATUS_GLYPHS.contains(&c) || ('\u{2800}'..='\u{28FF}').contains(&c),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NAMES: [&str; 2] = ["claude", "Claude Code"];

    fn title(raw: &str) -> Option<String> {
        session_title(raw, &NAMES)
    }

    #[test]
    fn the_status_glyph_of_the_agent_goes() {
        for raw in [
            "✳ Open beads cleanup",
            "⠐ Open beads cleanup",
            "⠂ Open beads cleanup",
            "✻  Open beads cleanup ",
            "Open beads cleanup",
        ] {
            assert_eq!(title(raw).as_deref(), Some("Open beads cleanup"), "{raw}");
        }
        // Only one glyph, and only a glyph that is a word of its own.
        assert_eq!(title("✳ ✳ x").as_deref(), Some("✳ x"));
        assert_eq!(title("✳x").as_deref(), Some("✳x"));
        assert_eq!(title("* x").as_deref(), Some("* x"));
    }

    #[test]
    fn control_characters_and_separators_do_not_break_the_label() {
        assert_eq!(
            title("a\u{1b}[31m\tb\nc\u{85}d\u{7f}").as_deref(),
            Some("a [31m b c d")
        );
        assert_eq!(title("a|~|b").as_deref(), Some("a|~|b"));
    }

    #[test]
    fn an_empty_title_or_the_agent_name_gives_no_label() {
        for raw in [
            "",
            "  ",
            "✳",
            "⠐ ",
            "\u{7}",
            "claude",
            "CLAUDE",
            "✳ Claude Code",
        ] {
            assert_eq!(title(raw), None, "{raw:?}");
        }
        assert_eq!(session_title("claude", &[]).as_deref(), Some("claude"));
    }

    #[test]
    fn a_custom_name_keeps_the_text_of_the_operator() {
        assert_eq!(
            custom_name("  ✳ Web\tserver ").as_deref(),
            Some("✳ Web server")
        );
        assert_eq!(custom_name("claude").as_deref(), Some("claude"));
        assert_eq!(custom_name("a\u{1b}[31m").as_deref(), Some("a [31m"));
        for raw in ["", "   ", "\u{7}\n"] {
            assert_eq!(custom_name(raw), None, "{raw:?}");
        }
        let long = custom_name(&"x".repeat(MAX_CHARS + 1)).unwrap_or_default();
        assert_eq!(long.chars().count(), MAX_CHARS);
        assert!(long.ends_with('…'), "{long}");
    }

    #[test]
    fn a_long_title_ends_with_an_ellipsis() {
        let long = "é".repeat(MAX_CHARS + 5);
        let label = title(&long).unwrap_or_default();
        assert_eq!(label.chars().count(), MAX_CHARS);
        assert!(label.ends_with("é…"), "{label}");
        let exact = "x".repeat(MAX_CHARS);
        assert_eq!(title(&exact), Some(exact));
    }
}

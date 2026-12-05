//! Escapes for the tmux command parser.

/// Prepares one argv element so that tmux gives it to the command unchanged.
///
/// tmux reads an argv element that ends with `;` as the end of a command.
/// This rule also applies after `--`, so it can split the argv of an agent
/// or the text of `send-keys -l`. tmux removes the final `;` and changes a
/// backslash before it into `;`. Thus one more backslash keeps the value.
pub(crate) fn arg(value: &str) -> String {
    match value.strip_suffix(';') {
        Some(body) => format!("{body}\\;"),
        None => value.to_owned(),
    }
}

/// Doubles each `#`, so that tmux does not expand formats in the value.
pub(crate) fn format_text(value: &str) -> String {
    value.replace('#', "##")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arg_without_trailing_semicolon_is_unchanged() {
        for value in ["", "a", "a;b", r"a\;b", r"a\", "#{x}", "$(x); echo"] {
            assert_eq!(arg(value), value);
        }
    }

    #[test]
    fn arg_escapes_trailing_semicolon() {
        assert_eq!(arg(";"), r"\;");
        assert_eq!(arg("a;"), r"a\;");
        assert_eq!(arg(r"a\;"), r"a\\;");
        assert_eq!(arg(";;"), r";\;");
    }

    #[test]
    fn format_text_doubles_hash() {
        assert_eq!(format_text("/a/#{b}/c#"), "/a/##{b}/c##");
    }
}

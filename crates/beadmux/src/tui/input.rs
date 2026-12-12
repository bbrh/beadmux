//! The live focus input (ARCHITECTURE 9.4): the map from terminal keys to
//! tmux keys, the exit key, and the batches of one input queue.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// One input for the pane of an agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentInput {
    /// Text to type literally (`send-keys -l`).
    Text(String),
    /// A tmux key name, for example `Enter`, `BTab` or `C-a`.
    Key(String),
    /// The text of a bracketed paste.
    Paste(String),
    /// Bytes that tmux writes as they are (`send-keys -H`).
    Bytes(Vec<u8>),
}

/// One tmux call for a run of inputs of the same kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Batch {
    Text(String),
    Keys(Vec<String>),
    Paste(String),
    Bytes(Vec<u8>),
}

/// Joins consecutive inputs of the same kind, in order. Consecutive text
/// becomes one text, consecutive keys become one key list, and consecutive
/// bytes become one byte list. Each paste stays a separate paste.
pub fn batches(inputs: impl IntoIterator<Item = AgentInput>) -> Vec<Batch> {
    let mut out: Vec<Batch> = Vec::new();
    for input in inputs {
        match (out.last_mut(), input) {
            (Some(Batch::Text(text)), AgentInput::Text(more)) => text.push_str(&more),
            (Some(Batch::Keys(keys)), AgentInput::Key(key)) => keys.push(key),
            (Some(Batch::Bytes(bytes)), AgentInput::Bytes(more)) => bytes.extend(more),
            (_, AgentInput::Text(text)) => out.push(Batch::Text(text)),
            (_, AgentInput::Key(key)) => out.push(Batch::Keys(vec![key])),
            (_, AgentInput::Paste(text)) => out.push(Batch::Paste(text)),
            (_, AgentInput::Bytes(bytes)) => out.push(Batch::Bytes(bytes)),
        }
    }
    out
}

/// A wheel event in the SGR mouse encoding (mode 1006) at the pane cell
/// `column`, `row`, from 0.
pub fn wheel(up: bool, column: u16, row: u16) -> AgentInput {
    let button = if up { 64 } else { 65 };
    let (x, y) = (u32::from(column) + 1, u32::from(row) + 1);
    AgentInput::Bytes(format!("\x1b[<{button};{x};{y}M").into_bytes())
}

/// Maps a terminal key to the input for tmux. Returns `None` for a key that
/// tmux cannot send, for example `F13` or a media key.
pub fn agent_input(key: &KeyEvent) -> Option<AgentInput> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let shift = key.modifiers.contains(KeyModifiers::SHIFT);
    let named = |name: &str, shift: bool| {
        let mut out = String::new();
        if ctrl {
            out.push_str("C-");
        }
        if alt {
            out.push_str("M-");
        }
        if shift {
            out.push_str("S-");
        }
        out.push_str(name);
        Some(AgentInput::Key(out))
    };
    match key.code {
        // The character already includes Shift.
        KeyCode::Char(c) if !ctrl && !alt => Some(AgentInput::Text(c.to_string())),
        KeyCode::Char(' ') => named("Space", false),
        KeyCode::Char(c) if ctrl && c.is_ascii_alphabetic() => {
            named(&c.to_ascii_lowercase().to_string(), false)
        }
        KeyCode::Char(c) => named(&c.to_string(), false),
        KeyCode::Enter => named("Enter", shift),
        KeyCode::Tab => named("Tab", shift),
        KeyCode::BackTab => {
            if ctrl || alt {
                named("BTab", false)
            } else {
                Some(AgentInput::Key("BTab".to_owned()))
            }
        }
        KeyCode::Backspace => named("BSpace", shift),
        KeyCode::Esc => named("Escape", shift),
        KeyCode::Up => named("Up", shift),
        KeyCode::Down => named("Down", shift),
        KeyCode::Left => named("Left", shift),
        KeyCode::Right => named("Right", shift),
        KeyCode::Home => named("Home", shift),
        KeyCode::End => named("End", shift),
        KeyCode::PageUp => named("PPage", shift),
        KeyCode::PageDown => named("NPage", shift),
        KeyCode::Delete => named("DC", shift),
        KeyCode::Insert => named("IC", shift),
        KeyCode::F(n @ 1..=12) => named(&format!("F{n}"), shift),
        _ => None,
    }
}

/// A key that stays in bdm during the live focus: the key that ends the
/// focus, or the key of the full-screen mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HotKey {
    code: KeyCode,
    /// Only `CONTROL` and `ALT`.
    modifiers: KeyModifiers,
}

impl HotKey {
    /// The default of `ui.focus_exit_key`: `Ctrl-q`.
    pub const EXIT: Self = Self {
        code: KeyCode::Char('q'),
        modifiers: KeyModifiers::CONTROL,
    };
    /// The default of `ui.full_screen_key`: `Ctrl-z`.
    pub const FULL_SCREEN: Self = Self {
        code: KeyCode::Char('z'),
        modifiers: KeyModifiers::CONTROL,
    };

    /// Parses a key such as `ctrl-q`, `Ctrl+G`, `alt-x`, `C-q` or `f12`.
    /// The key must have Ctrl or Alt, or be a function key: other keys are
    /// necessary to type into the agent.
    pub fn parse(text: &str) -> Result<Self, String> {
        let invalid = || format!("{text:?} is not a valid key");
        let lower = text.trim().to_ascii_lowercase();
        let mut rest = lower.as_str();
        let mut modifiers = KeyModifiers::NONE;
        loop {
            let found = ["ctrl", "control", "c", "alt", "meta", "option", "m"]
                .iter()
                .find_map(|name| {
                    let tail = rest.strip_prefix(name)?;
                    let tail = tail.strip_prefix('-').or_else(|| tail.strip_prefix('+'))?;
                    (!tail.is_empty()).then_some((*name, tail))
                });
            let Some((name, tail)) = found else { break };
            modifiers |= match name {
                "ctrl" | "control" | "c" => KeyModifiers::CONTROL,
                _ => KeyModifiers::ALT,
            };
            rest = tail;
        }
        let mut chars = rest.chars();
        let code = match (chars.next(), chars.next()) {
            (Some(c), None) if !c.is_control() && c != ' ' => KeyCode::Char(c),
            _ => match rest.strip_prefix('f').map(str::parse::<u8>) {
                Some(Ok(n @ 1..=12)) => KeyCode::F(n),
                _ => return Err(invalid()),
            },
        };
        if modifiers.is_empty() && !matches!(code, KeyCode::F(_)) {
            return Err(format!(
                "{text:?} has no Ctrl or Alt: the agent needs this key"
            ));
        }
        Ok(Self { code, modifiers })
    }

    /// True when `key` is this key. Shift does not count.
    pub fn matches(&self, key: &KeyEvent) -> bool {
        let code = match key.code {
            KeyCode::Char(c) => KeyCode::Char(c.to_ascii_lowercase()),
            other => other,
        };
        let mask = KeyModifiers::CONTROL | KeyModifiers::ALT;
        code == self.code && key.modifiers.intersection(mask) == self.modifiers
    }

    /// The key as the status bar shows it, for example `Ctrl-q`.
    pub fn label(&self) -> String {
        let mut out = String::new();
        if self.modifiers.contains(KeyModifiers::CONTROL) {
            out.push_str("Ctrl-");
        }
        if self.modifiers.contains(KeyModifiers::ALT) {
            out.push_str("Alt-");
        }
        match self.code {
            KeyCode::Char(c) => out.push(c),
            KeyCode::F(n) => out.push_str(&format!("F{n}")),
            _ => {}
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    fn text(s: &str) -> Option<AgentInput> {
        Some(AgentInput::Text(s.to_owned()))
    }

    fn tmux(s: &str) -> Option<AgentInput> {
        Some(AgentInput::Key(s.to_owned()))
    }

    #[test]
    fn keys_map_to_tmux_keys() {
        let none = KeyModifiers::NONE;
        let ctrl = KeyModifiers::CONTROL;
        let alt = KeyModifiers::ALT;
        let shift = KeyModifiers::SHIFT;
        let table = [
            (key(KeyCode::Char('a'), none), text("a")),
            (key(KeyCode::Char('A'), shift), text("A")),
            (key(KeyCode::Char(';'), none), text(";")),
            (key(KeyCode::Char('é'), none), text("é")),
            (key(KeyCode::Char(' '), none), text(" ")),
            (key(KeyCode::Enter, none), tmux("Enter")),
            (key(KeyCode::Enter, alt), tmux("M-Enter")),
            (key(KeyCode::Enter, shift), tmux("S-Enter")),
            (key(KeyCode::Tab, none), tmux("Tab")),
            (key(KeyCode::BackTab, shift), tmux("BTab")),
            (key(KeyCode::Backspace, none), tmux("BSpace")),
            (key(KeyCode::Backspace, alt), tmux("M-BSpace")),
            (key(KeyCode::Esc, none), tmux("Escape")),
            (key(KeyCode::Up, none), tmux("Up")),
            (key(KeyCode::Down, none), tmux("Down")),
            (key(KeyCode::Left, ctrl), tmux("C-Left")),
            (key(KeyCode::Right, shift), tmux("S-Right")),
            (key(KeyCode::Home, none), tmux("Home")),
            (key(KeyCode::End, none), tmux("End")),
            (key(KeyCode::PageUp, none), tmux("PPage")),
            (key(KeyCode::PageDown, none), tmux("NPage")),
            (key(KeyCode::Delete, none), tmux("DC")),
            (key(KeyCode::Insert, none), tmux("IC")),
            (key(KeyCode::F(1), none), tmux("F1")),
            (key(KeyCode::F(12), none), tmux("F12")),
            (key(KeyCode::F(13), none), None),
            (key(KeyCode::Char('c'), ctrl), tmux("C-c")),
            (key(KeyCode::Char('A'), ctrl | shift), tmux("C-a")),
            (key(KeyCode::Char(' '), ctrl), tmux("C-Space")),
            (key(KeyCode::Char(']'), ctrl), tmux("C-]")),
            (key(KeyCode::Char('x'), alt), tmux("M-x")),
            (key(KeyCode::Char(';'), alt), tmux("M-;")),
            (key(KeyCode::Char('q'), ctrl | alt), tmux("C-M-q")),
            (key(KeyCode::Null, none), None),
            (key(KeyCode::CapsLock, none), None),
        ];
        for (event, expected) in table {
            assert_eq!(agent_input(&event), expected, "{event:?}");
        }
    }

    #[test]
    fn batches_join_runs_of_one_kind_in_order() {
        let inputs = [
            AgentInput::Text("a".into()),
            AgentInput::Text("b;".into()),
            AgentInput::Key("BSpace".into()),
            AgentInput::Key("Enter".into()),
            AgentInput::Paste("p1".into()),
            AgentInput::Paste("p2".into()),
            AgentInput::Text("c".into()),
            AgentInput::Key("BTab".into()),
            AgentInput::Bytes(b"ab".to_vec()),
            AgentInput::Bytes(b"c".to_vec()),
        ];
        assert_eq!(
            batches(inputs),
            [
                Batch::Text("ab;".into()),
                Batch::Keys(vec!["BSpace".into(), "Enter".into()]),
                Batch::Paste("p1".into()),
                Batch::Paste("p2".into()),
                Batch::Text("c".into()),
                Batch::Keys(vec!["BTab".into()]),
                Batch::Bytes(b"abc".to_vec()),
            ]
        );
        assert!(batches([]).is_empty());
    }

    #[test]
    fn wheel_events_use_the_sgr_encoding_from_cell_one() {
        assert_eq!(
            wheel(true, 0, 0),
            AgentInput::Bytes(b"\x1b[<64;1;1M".to_vec())
        );
        assert_eq!(
            wheel(false, 79, 23),
            AgentInput::Bytes(b"\x1b[<65;80;24M".to_vec())
        );
    }

    #[test]
    fn exit_key_parses_matches_and_has_a_label() {
        let default = HotKey::EXIT;
        assert_eq!(HotKey::parse("ctrl-q"), Ok(default));
        assert_eq!(HotKey::parse("ctrl-z"), Ok(HotKey::FULL_SCREEN));
        assert_eq!(HotKey::FULL_SCREEN.label(), "Ctrl-z");
        for text in ["Ctrl+Q", "C-q", "control-q", " ctrl-q "] {
            assert_eq!(HotKey::parse(text), Ok(default), "{text}");
        }
        assert_eq!(default.label(), "Ctrl-q");
        assert!(default.matches(&key(KeyCode::Char('q'), KeyModifiers::CONTROL)));
        assert!(default.matches(&key(
            KeyCode::Char('Q'),
            KeyModifiers::CONTROL | KeyModifiers::SHIFT
        )));
        assert!(!default.matches(&key(KeyCode::Char('q'), KeyModifiers::NONE)));
        assert!(!default.matches(&key(
            KeyCode::Char('q'),
            KeyModifiers::CONTROL | KeyModifiers::ALT
        )));

        let alt = HotKey::parse("alt-x").unwrap();
        assert_eq!(alt.label(), "Alt-x");
        assert!(alt.matches(&key(KeyCode::Char('x'), KeyModifiers::ALT)));
        let both = HotKey::parse("ctrl-alt-g").unwrap();
        assert_eq!(both.label(), "Ctrl-Alt-g");
        assert_eq!(HotKey::parse("M-C-g"), Ok(both));
        let f12 = HotKey::parse("F12").unwrap();
        assert_eq!(f12.label(), "F12");
        assert!(f12.matches(&key(KeyCode::F(12), KeyModifiers::NONE)));
        assert_eq!(HotKey::parse("ctrl--").unwrap().label(), "Ctrl--");

        for text in [
            "",
            "q",
            "ctrl-",
            "ctrl-qq",
            "f13",
            "enter",
            "ctrl-space",
            "c",
        ] {
            assert!(HotKey::parse(text).is_err(), "{text:?}");
        }
    }
}

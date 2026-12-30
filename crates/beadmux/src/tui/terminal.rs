//! The terminal: raw mode, the alternate screen, the keyboard enhancement,
//! the mouse capture, the cursor style, the terminal title, the panic hook, and the suspend
//! and resume around an attach or the editor.

use std::ffi::OsString;
use std::io::{self, Stdout, Write, stdout};
use std::sync::Once;
use std::sync::atomic::{AtomicBool, Ordering};

use beadmux_core::notify;
use beadmux_core::runtime::CursorStyle;
use crossterm::cursor::{Hide, SetCursorStyle, Show};
use crossterm::event::{
    DisableBracketedPaste, DisableFocusChange, DisableMouseCapture, EnableBracketedPaste,
    EnableFocusChange, EnableMouseCapture, KeyboardEnhancementFlags, PopKeyboardEnhancementFlags,
    PushKeyboardEnhancementFlags,
};
use crossterm::execute;
use crossterm::terminal::{
    Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen, SetTitle, disable_raw_mode,
    enable_raw_mode, supports_keyboard_enhancement,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::Size;

use super::app::App;
use super::{clipboard, view};

static PANICKED: AtomicBool = AtomicBool::new(false);
static HOOK: Once = Once::new();
/// True while bdm has pushed keyboard enhancement flags.
static ENHANCED: AtomicBool = AtomicBool::new(false);
/// True while the terminal reports the mouse to bdm.
static MOUSE: AtomicBool = AtomicBool::new(false);
/// True while the cursor of the terminal has a style from bdm.
static CURSOR_STYLE: AtomicBool = AtomicBool::new(false);
/// True while the title of the user is on the title stack of the terminal.
static TITLE: AtomicBool = AtomicBool::new(false);

/// XTWINOPS 22;0: puts the window title and the icon name on the title
/// stack. A terminal without the title stack ignores it.
const PUSH_TITLE: &[u8] = b"\x1b[22;0t";
/// XTWINOPS 23;0: takes the window title and the icon name from the stack.
const POP_TITLE: &[u8] = b"\x1b[23;0t";

/// The terminal title of the TUI: the project name, then `bdm`, for example
/// `myapp · bdm`. A narrow tab shows only the start. The name loses its
/// control characters: ESC or BEL in a directory name can end the OSC
/// sequence and write other escape sequences.
pub fn title(project: &str) -> String {
    let name: String = project.chars().filter(|c| !c.is_control()).collect();
    let name = name.trim();
    if name.is_empty() {
        "bdm".to_owned()
    } else {
        format!("{name} · bdm")
    }
}

/// True after a panic in any thread. The main loop then stops.
pub fn panicked() -> bool {
    PANICKED.load(Ordering::SeqCst)
}

/// Restores the terminal before the default panic message, also for a
/// panic in a background task.
fn install_panic_hook() {
    HOOK.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            PANICKED.store(true, Ordering::SeqCst);
            let _ = restore();
            previous(info);
        }));
    });
}

/// Gives the terminal back. The panic hook, an attach and the exit use it.
fn restore() -> io::Result<()> {
    let raw = disable_raw_mode();
    // The alternate screen has its own stack of flags: pop before it ends.
    let popped = pop_enhancement();
    leave(&mut stdout()).and(popped).and(raw)
}

/// Writes the end of the TUI mode: the mouse capture, the cursor style, the
/// bracketed paste, the focus reports, the alternate screen and the terminal
/// title. The pop gives back the title of the user only once for each push.
fn leave(out: &mut impl Write) -> io::Result<()> {
    let mouse = if MOUSE.swap(false, Ordering::SeqCst) {
        execute!(out, DisableMouseCapture)
    } else {
        Ok(())
    };
    let cursor = if CURSOR_STYLE.swap(false, Ordering::SeqCst) {
        execute!(out, SetCursorStyle::DefaultUserShape)
    } else {
        Ok(())
    };
    let screen = execute!(
        out,
        DisableBracketedPaste,
        DisableFocusChange,
        LeaveAlternateScreen,
        Show
    );
    let title = if TITLE.swap(false, Ordering::SeqCst) {
        out.write_all(POP_TITLE).and_then(|()| out.flush())
    } else {
        Ok(())
    };
    screen.and(mouse).and(cursor).and(title)
}

fn pop_enhancement() -> io::Result<()> {
    if ENHANCED.swap(false, Ordering::SeqCst) {
        execute!(stdout(), PopKeyboardEnhancementFlags)?;
    }
    Ok(())
}

/// Takes the terminal for the TUI. With `mouse` (`ui.mouse`), the terminal
/// reports the mouse, and its own text selection needs a modifier key.
fn setup(mouse: bool, project: &str) -> io::Result<()> {
    enable_raw_mode()?;
    enter(&mut stdout(), mouse, project)
}

/// Writes the start of the TUI mode. [`leave`] writes its end. [`title`]
/// makes the terminal title from the project name `project`.
fn enter(out: &mut impl Write, mouse: bool, project: &str) -> io::Result<()> {
    // The focus reports end a held `Alt` that another window took (9.11).
    execute!(
        out,
        EnterAlternateScreen,
        EnableBracketedPaste,
        EnableFocusChange,
        Hide
    )?;
    if !TITLE.load(Ordering::SeqCst) {
        out.write_all(PUSH_TITLE)?;
        TITLE.store(true, Ordering::SeqCst);
    }
    execute!(out, SetTitle(title(project)))?;
    if mouse {
        MOUSE.store(true, Ordering::SeqCst);
        execute!(out, EnableMouseCapture)?;
    }
    Ok(())
}

/// Writes the cursor style when it is not `current`, the last written style.
fn write_cursor_style(
    out: &mut impl Write,
    current: &mut CursorStyle,
    style: CursorStyle,
) -> io::Result<()> {
    if *current == style {
        return Ok(());
    }
    // Before the write: a panic between the two also resets the style.
    CURSOR_STYLE.store(true, Ordering::SeqCst);
    execute!(out, terminal_style(style))?;
    CURSOR_STYLE.store(style != CursorStyle::Default, Ordering::SeqCst);
    *current = style;
    Ok(())
}

fn terminal_style(style: CursorStyle) -> SetCursorStyle {
    match style {
        CursorStyle::Default => SetCursorStyle::DefaultUserShape,
        CursorStyle::BlinkingBlock => SetCursorStyle::BlinkingBlock,
        CursorStyle::SteadyBlock => SetCursorStyle::SteadyBlock,
        CursorStyle::BlinkingUnderline => SetCursorStyle::BlinkingUnderScore,
        CursorStyle::SteadyUnderline => SetCursorStyle::SteadyUnderScore,
        CursorStyle::BlinkingBar => SetCursorStyle::BlinkingBar,
        CursorStyle::SteadyBar => SetCursorStyle::SteadyBar,
    }
}

/// The keyboard enhancement flags of the kitty protocol that bdm pushes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyMode {
    /// No flags: the legacy key encoding.
    Plain,
    /// The terminal reports `Shift-Enter`, for the live focus and the bead
    /// form.
    Disambiguate,
    /// The terminal also reports each key as an escape code, with its
    /// release, and a modifier key alone. bdm sees a held `Alt` for the
    /// number hints.
    AllKeys,
}

impl KeyMode {
    fn flags(self) -> Option<KeyboardEnhancementFlags> {
        let disambiguate = KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES;
        match self {
            Self::Plain => None,
            Self::Disambiguate => Some(disambiguate),
            // The alternate keys give `J` for `Shift-j`, as the legacy
            // encoding does.
            Self::AllKeys => Some(
                disambiguate
                    | KeyboardEnhancementFlags::REPORT_EVENT_TYPES
                    | KeyboardEnhancementFlags::REPORT_ALL_KEYS_AS_ESCAPE_CODES
                    | KeyboardEnhancementFlags::REPORT_ALTERNATE_KEYS,
            ),
        }
    }
}

/// Tells if the terminal of `bdm` is a pane of an outer tmux. `var` reads an
/// environment variable. `TMUX` does not go through SSH or into a machine,
/// but `TERM` does.
fn in_tmux(var: impl Fn(&str) -> Option<OsString>) -> bool {
    var("TMUX").is_some_and(|value| !value.is_empty())
        || var("TERM").is_some_and(|term| term.to_string_lossy().starts_with("tmux"))
}

/// The terminal in TUI mode. Dropping it restores the terminal.
pub struct Term {
    terminal: Terminal<CrosstermBackend<Stdout>>,
    active: bool,
    /// The terminal supports the keyboard enhancement of the kitty
    /// protocol. The query must run before the event stream starts.
    can_enhance: bool,
    /// The mode of the flags that bdm pushed last.
    key_mode: KeyMode,
    /// The cursor style that bdm wrote last.
    cursor_style: CursorStyle,
    /// The setting `ui.mouse`: a resume turns the mouse capture on again.
    mouse: bool,
    /// The project name for the terminal title: a resume sets the title
    /// again.
    project: String,
}

impl Term {
    /// Takes the terminal. `project` is the project name for the terminal
    /// title.
    pub fn enter(mouse: bool, project: &str) -> io::Result<Self> {
        install_panic_hook();
        let terminal =
            setup(mouse, project).and_then(|()| Terminal::new(CrosstermBackend::new(stdout())));
        match terminal {
            Ok(terminal) => Ok(Self {
                terminal,
                active: true,
                can_enhance: supports_keyboard_enhancement().unwrap_or(false),
                key_mode: KeyMode::Plain,
                cursor_style: CursorStyle::Default,
                mouse,
                project: project.to_owned(),
            }),
            Err(e) => {
                let _ = restore();
                Err(e)
            }
        }
    }

    pub fn size(&self) -> io::Result<Size> {
        self.terminal.size()
    }

    pub fn draw(&mut self, app: &App) -> io::Result<()> {
        let mut style = CursorStyle::Default;
        self.terminal
            .draw(|frame| style = view::render(app, frame))?;
        write_cursor_style(&mut stdout(), &mut self.cursor_style, style)
    }

    /// Changes the keyboard enhancement flags. A terminal without the kitty
    /// protocol keeps its keys.
    pub fn set_key_mode(&mut self, mode: KeyMode) -> io::Result<()> {
        if !self.can_enhance || !self.active {
            return Ok(());
        }
        // A suspend pops the flags.
        let current = if ENHANCED.load(Ordering::SeqCst) {
            self.key_mode
        } else {
            KeyMode::Plain
        };
        if current == mode {
            return Ok(());
        }
        pop_enhancement()?;
        if let Some(flags) = mode.flags() {
            execute!(stdout(), PushKeyboardEnhancementFlags(flags))?;
            ENHANCED.store(true, Ordering::SeqCst);
        }
        self.key_mode = mode;
        Ok(())
    }

    pub fn bell(&mut self) -> io::Result<()> {
        let mut out = stdout();
        out.write_all(b"\x07")?;
        out.flush()
    }

    /// Sends `text` to the clipboard of the terminal with the OSC 52
    /// sequence. The terminal can ignore the sequence.
    pub fn set_clipboard(&mut self, text: &str) -> io::Result<()> {
        let mut out = stdout();
        out.write_all(clipboard::osc52(text).as_bytes())?;
        out.flush()
    }

    /// Shows a notification through the terminal with the OSC 9 sequence.
    /// The terminal can ignore the sequence.
    pub fn notify(&mut self, title: &str, body: &str) -> io::Result<()> {
        let in_tmux = in_tmux(|name| std::env::var_os(name));
        let mut out = stdout();
        out.write_all(notify::osc9(title, body, in_tmux).as_bytes())?;
        out.flush()
    }

    /// Gives the terminal back to the shell, for an attach or the editor.
    pub fn suspend(&mut self) -> io::Result<()> {
        self.active = false;
        restore()
    }

    /// Takes the terminal again after an attach or the editor. A new
    /// `Terminal` has empty buffers, so the next draw paints the full
    /// screen. `Terminal::clear` is not used: it reads the cursor position,
    /// and that read can time out just after a tmux detach.
    pub fn resume(&mut self) -> io::Result<()> {
        setup(self.mouse, &self.project)?;
        self.active = true;
        // The other program can leave its own cursor style. The next draw
        // writes the style of the pane again.
        execute!(
            stdout(),
            SetCursorStyle::DefaultUserShape,
            Clear(ClearType::All)
        )?;
        self.cursor_style = CursorStyle::Default;
        self.terminal = Terminal::new(CrosstermBackend::new(stdout()))?;
        Ok(())
    }
}

impl Drop for Term {
    fn drop(&mut self) {
        if self.active {
            let _ = restore();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use beadmux_core::project_dir_name;

    use super::*;

    const TITLE_TEXT: &str = "myapp \u{b7} bdm";

    fn has_mouse_mode(text: &str) -> bool {
        ["1000", "1002", "1003", "1006"]
            .iter()
            .any(|mode| text.contains(&format!("\x1b[?{mode}")))
    }

    /// The only test that uses [`MOUSE`], [`CURSOR_STYLE`] and [`TITLE`].
    #[test]
    fn enter_and_leave_write_balanced_sequences() {
        let session = |mouse: bool| {
            let mut out = Vec::new();
            enter(&mut out, mouse, "myapp").unwrap();
            assert_eq!(MOUSE.load(Ordering::SeqCst), mouse);
            assert!(TITLE.load(Ordering::SeqCst));
            leave(&mut out).unwrap();
            assert!(!MOUSE.load(Ordering::SeqCst));
            assert!(!TITLE.load(Ordering::SeqCst));
            String::from_utf8(out).unwrap()
        };
        let text = session(true);
        let at = |seq: &str| {
            text.find(seq)
                .unwrap_or_else(|| panic!("{seq:?}: {text:?}"))
        };
        for mode in ["1000", "1002", "1003", "1006"] {
            let on = at(&format!("\x1b[?{mode}h"));
            let off = at(&format!("\x1b[?{mode}l"));
            assert!(at("\x1b[?1049h") < on && on < off && off < at("\x1b[?1049l"));
        }
        let focus_on = at("\x1b[?1004h");
        let focus_off = at("\x1b[?1004l");
        assert!(at("\x1b[?1049h") < focus_on && focus_on < focus_off);
        let push = at("\x1b[22;0t");
        let set = at(&format!("\x1b]0;{TITLE_TEXT}\x07"));
        let pop = at("\x1b[23;0t");
        assert!(push < set && set < pop, "{text:?}");
        assert_eq!(text.matches("\x1b[22;0t").count(), 1, "{text:?}");
        assert_eq!(text.matches("\x1b[23;0t").count(), 1, "{text:?}");

        let text = session(false);
        assert!(text.contains("\x1b[?1049l"), "{text:?}");
        assert!(!has_mouse_mode(&text), "no mouse mode: {text:?}");
        assert!(
            text.contains(&format!("\x1b]0;{TITLE_TEXT}\x07")),
            "{text:?}"
        );

        // A second leave, for example the panic hook after an attach, does
        // not pop the title of the user.
        let mut out = Vec::new();
        leave(&mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(!has_mouse_mode(&text), "{text:?}");
        assert!(!text.contains("\x1b[23;0t"), "{text:?}");

        // An attach: leave, then enter. The title comes back each time.
        let mut out = Vec::new();
        for _ in 0..2 {
            enter(&mut out, false, "myapp").unwrap();
            leave(&mut out).unwrap();
        }
        let text = String::from_utf8(out).unwrap();
        let sequences: Vec<&str> = ["\x1b[22;0t", "\x1b]0;", "\x1b[23;0t"]
            .iter()
            .flat_map(|seq| text.match_indices(seq))
            .collect::<std::collections::BTreeMap<_, _>>()
            .into_values()
            .collect();
        assert_eq!(
            sequences,
            [
                "\x1b[22;0t",
                "\x1b]0;",
                "\x1b[23;0t",
                "\x1b[22;0t",
                "\x1b]0;",
                "\x1b[23;0t"
            ],
            "{text:?}"
        );

        // The cursor style: one write for each change, and a reset at the
        // end only when the style is not the default.
        let mut out = Vec::new();
        let mut current = CursorStyle::Default;
        for style in [
            CursorStyle::Default,
            CursorStyle::SteadyBar,
            CursorStyle::SteadyBar,
            CursorStyle::SteadyBlock,
            CursorStyle::Default,
        ] {
            write_cursor_style(&mut out, &mut current, style).unwrap();
        }
        assert_eq!(String::from_utf8(out).unwrap(), "\x1b[6 q\x1b[2 q\x1b[0 q");
        let mut out = Vec::new();
        leave(&mut out).unwrap();
        assert!(!String::from_utf8(out).unwrap().contains(" q"));
        let mut out = Vec::new();
        write_cursor_style(&mut out, &mut current, CursorStyle::SteadyBar).unwrap();
        leave(&mut out).unwrap();
        leave(&mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.starts_with("\x1b[6 q\x1b[0 q"), "{text:?}");
        assert_eq!(text.matches(" q").count(), 2, "{text:?}");

        // A directory name with ESC and BEL gives one OSC sequence.
        let mut out = Vec::new();
        let name = project_dir_name(Path::new("/src/my\x1b]2;evil\x07app\x1b[2J"));
        enter(&mut out, false, &name).unwrap();
        leave(&mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(
            text.contains("\x1b]0;my]2;evilapp[2J \u{b7} bdm\x07"),
            "{text:?}"
        );
        assert_eq!(text.matches('\x07').count(), 1, "{text:?}");
        assert!(!text.contains("\x1b]2;"), "{text:?}");
        assert!(!text.contains("\x1b[2J"), "{text:?}");
    }

    #[test]
    fn an_outer_tmux_shows_in_tmux_or_in_term() {
        let check = |tmux: Option<&str>, term: Option<&str>| {
            in_tmux(|name| match name {
                "TMUX" => tmux.map(OsString::from),
                "TERM" => term.map(OsString::from),
                _ => None,
            })
        };
        assert!(check(Some("/tmp/tmux-501/default,1,0"), None));
        assert!(check(None, Some("tmux-256color")));
        assert!(!check(Some(""), Some("xterm-256color")));
        assert!(!check(None, Some("xterm-ghostty")));
        assert!(!check(None, None));
    }

    #[test]
    fn the_title_has_the_name_first_and_no_control_characters() {
        assert_eq!(title("myapp"), TITLE_TEXT);
        assert_eq!(title(""), "bdm");
        assert_eq!(title("\x1b\x07\n"), "bdm");
        assert_eq!(title(" my app "), "my app \u{b7} bdm");
        assert_eq!(title("a\x1b]0;b\x07c"), "a]0;bc \u{b7} bdm");
        // C1 controls: CSI, ST and OSC in the 8-bit form.
        assert_eq!(title("a\u{9b}b\u{9c}c\u{9d}d\u{7f}"), "abcd \u{b7} bdm");
        let name = project_dir_name(Path::new("/src/my\x1bapp\x07"));
        assert_eq!(title(&name), TITLE_TEXT);
        for c in title("\x00\x1f x \u{80}\u{9f}").chars() {
            assert!(!c.is_control(), "{c:?}");
        }
    }
}

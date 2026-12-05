//! The terminal: raw mode, the alternate screen, the keyboard enhancement,
//! the mouse capture, the panic hook, and the suspend and resume around an
//! attach or the editor.

use std::io::{self, Stdout, Write, stdout};
use std::sync::Once;
use std::sync::atomic::{AtomicBool, Ordering};

use crossterm::cursor::{Hide, Show};
use crossterm::event::{
    DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use crossterm::execute;
use crossterm::terminal::{
    Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode,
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

/// Writes the end of the TUI mode: the mouse capture, the bracketed paste
/// and the alternate screen.
fn leave(out: &mut impl Write) -> io::Result<()> {
    let mouse = if MOUSE.swap(false, Ordering::SeqCst) {
        execute!(out, DisableMouseCapture)
    } else {
        Ok(())
    };
    execute!(out, DisableBracketedPaste, LeaveAlternateScreen, Show)?;
    mouse
}

fn pop_enhancement() -> io::Result<()> {
    if ENHANCED.swap(false, Ordering::SeqCst) {
        execute!(stdout(), PopKeyboardEnhancementFlags)?;
    }
    Ok(())
}

/// Takes the terminal for the TUI. With `mouse` (`ui.mouse`), the terminal
/// reports the mouse, and its own text selection needs a modifier key.
fn setup(mouse: bool) -> io::Result<()> {
    enable_raw_mode()?;
    enter(&mut stdout(), mouse)
}

/// Writes the start of the TUI mode. [`leave`] writes its end.
fn enter(out: &mut impl Write, mouse: bool) -> io::Result<()> {
    execute!(out, EnterAlternateScreen, EnableBracketedPaste, Hide)?;
    if mouse {
        MOUSE.store(true, Ordering::SeqCst);
        execute!(out, EnableMouseCapture)?;
    }
    Ok(())
}

/// The terminal in TUI mode. Dropping it restores the terminal.
pub struct Term {
    terminal: Terminal<CrosstermBackend<Stdout>>,
    active: bool,
    /// The terminal supports the keyboard enhancement of the kitty
    /// protocol. The query must run before the event stream starts.
    can_enhance: bool,
    /// The setting `ui.mouse`: a resume turns the mouse capture on again.
    mouse: bool,
}

impl Term {
    pub fn enter(mouse: bool) -> io::Result<Self> {
        install_panic_hook();
        let terminal = setup(mouse).and_then(|()| Terminal::new(CrosstermBackend::new(stdout())));
        match terminal {
            Ok(terminal) => Ok(Self {
                terminal,
                active: true,
                can_enhance: supports_keyboard_enhancement().unwrap_or(false),
                mouse,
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
        self.terminal.draw(|frame| view::render(app, frame))?;
        Ok(())
    }

    /// Turns the keyboard enhancement on or off. bdm turns it on only for
    /// the live focus and the new bead form: then the terminal reports
    /// Shift-Enter. The agent gets `S-Enter`, and the form starts a new
    /// line. A terminal without the kitty protocol keeps its keys.
    pub fn set_key_enhancement(&mut self, on: bool) -> io::Result<()> {
        if !self.can_enhance || !self.active || ENHANCED.load(Ordering::SeqCst) == on {
            return Ok(());
        }
        if on {
            let flags = KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES;
            execute!(stdout(), PushKeyboardEnhancementFlags(flags))?;
            ENHANCED.store(true, Ordering::SeqCst);
            Ok(())
        } else {
            pop_enhancement()
        }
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
        setup(self.mouse)?;
        self.active = true;
        execute!(stdout(), Clear(ClearType::All))?;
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
    use super::*;

    /// The only test that uses [`MOUSE`].
    #[test]
    fn the_mouse_capture_ends_with_the_tui_mode() {
        let session = |mouse: bool| {
            let mut out = Vec::new();
            enter(&mut out, mouse).unwrap();
            assert_eq!(MOUSE.load(Ordering::SeqCst), mouse);
            leave(&mut out).unwrap();
            assert!(!MOUSE.load(Ordering::SeqCst));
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
        let text = session(false);
        assert!(text.contains("\x1b[?1049l"), "{text:?}");
        assert!(!text.contains("\x1b[?100"), "no mouse mode: {text:?}");
        let mut out = Vec::new();
        leave(&mut out).unwrap();
        assert!(!String::from_utf8(out).unwrap().contains("\x1b[?100"));
    }
}

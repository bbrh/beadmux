//! The terminal: raw mode, the alternate screen, the keyboard enhancement,
//! the panic hook, and the suspend and resume around an attach.

use std::io::{self, Stdout, Write, stdout};
use std::sync::Once;
use std::sync::atomic::{AtomicBool, Ordering};

use crossterm::cursor::{Hide, Show};
use crossterm::event::{
    DisableBracketedPaste, EnableBracketedPaste, KeyboardEnhancementFlags,
    PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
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
use super::view;

static PANICKED: AtomicBool = AtomicBool::new(false);
static HOOK: Once = Once::new();
/// True while bdd has pushed keyboard enhancement flags.
static ENHANCED: AtomicBool = AtomicBool::new(false);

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

fn restore() -> io::Result<()> {
    let raw = disable_raw_mode();
    // The alternate screen has its own stack of flags: pop before it ends.
    let popped = pop_enhancement();
    execute!(stdout(), DisableBracketedPaste, LeaveAlternateScreen, Show)?;
    popped.and(raw)
}

fn pop_enhancement() -> io::Result<()> {
    if ENHANCED.swap(false, Ordering::SeqCst) {
        execute!(stdout(), PopKeyboardEnhancementFlags)?;
    }
    Ok(())
}

fn setup() -> io::Result<()> {
    enable_raw_mode()?;
    execute!(stdout(), EnterAlternateScreen, EnableBracketedPaste, Hide)
}

/// The terminal in TUI mode. Dropping it restores the terminal.
pub struct Term {
    terminal: Terminal<CrosstermBackend<Stdout>>,
    active: bool,
    /// The terminal supports the keyboard enhancement of the kitty
    /// protocol. The query must run before the event stream starts.
    can_enhance: bool,
}

impl Term {
    pub fn enter() -> io::Result<Self> {
        install_panic_hook();
        let terminal = setup().and_then(|()| Terminal::new(CrosstermBackend::new(stdout())));
        match terminal {
            Ok(terminal) => Ok(Self {
                terminal,
                active: true,
                can_enhance: supports_keyboard_enhancement().unwrap_or(false),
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

    /// Turns the keyboard enhancement on or off. bdd turns it on only for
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

    /// Gives the terminal back to the shell, for an attach.
    pub fn suspend(&mut self) -> io::Result<()> {
        self.active = false;
        restore()
    }

    /// Takes the terminal again after an attach. A new `Terminal` has empty
    /// buffers, so the next draw paints the full screen. `Terminal::clear`
    /// is not used: it reads the cursor position, and that read can time
    /// out just after a tmux detach.
    pub fn resume(&mut self) -> io::Result<()> {
        setup()?;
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

//! The terminal of the host: raw mode, the alternate screen, and the way
//! back to the state before the bridge.

use std::io::{self, IsTerminal, Stdout, Write, stdout};
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Once, OnceLock};

use crossterm::cursor::Hide;
use crossterm::event::EnableBracketedPaste;
use crossterm::terminal::{EnterAlternateScreen, LeaveAlternateScreen, SetTitle};
use crossterm::{execute, queue};
use ratatui::backend::CrosstermBackend;
use ratatui::{Frame, Terminal};
use rustix::termios::{OptionalActions, SpecialCodeIndex, Termios, tcgetattr, tcsetattr};

/// The mode of the terminal before the bridge changed it.
static ORIGINAL: OnceLock<Termios> = OnceLock::new();
/// True while the bridge must restore the terminal.
static ACTIVE: AtomicBool = AtomicBool::new(false);
static HOOK: Once = Once::new();

/// Puts the title of the user on the title stack of the terminal, and takes
/// it from there. The TUI of `bdm` uses the same sequences.
const PUSH_TITLE: &str = "\x1b[22;0t";
const POP_TITLE: &str = "\x1b[23;0t";

/// Ends each mode that a program can leave on when its connection breaks. The
/// cursor keeps its position. The sequences do not change the screen
/// (normal or alternate), because its text can have the reason of a failure.
const RESET: &str = concat!(
    "\x1b[?2026l", // synchronized output
    "\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1005l\x1b[?1006l\x1b[?1015l", // mouse
    "\x1b[?1004l", // focus reports
    "\x1b[?2004l", // bracketed paste
    "\x1b[?1l\x1b>", // application keys
    "\x1b[=0;1u",  // keyboard enhancement of kitty
    "\x1b[>4;0m",  // keyboard enhancement of xterm
    "\x1b7\x1b[r\x1b8", // scroll region
    "\x1b[?7h",    // line wrap
    "\x1b(B\x0f",  // character set
    "\x1b[0m",     // colors
    "\x1b[0 q\x1b[?25h", // cursor
);

/// The screen of the bridge. The drop restores the terminal.
pub struct Screen {
    /// Its own drop panics when the terminal is closed, because it writes the
    /// failure to stderr. [`restore`] does all that is necessary.
    terminal: ManuallyDrop<Terminal<CrosstermBackend<Stdout>>>,
}

/// True when the bridge can use its stdin and stdout for the overview.
pub fn available() -> bool {
    io::stdin().is_terminal() && stdout().is_terminal()
}

impl Screen {
    /// Saves the state of the terminal and takes it for the overview.
    pub fn enter() -> io::Result<Self> {
        if ORIGINAL.get().is_none() {
            let _ = ORIGINAL.set(tcgetattr(io::stdin())?);
        }
        HOOK.call_once(|| {
            let previous = std::panic::take_hook();
            std::panic::set_hook(Box::new(move |info| {
                restore();
                previous(info);
            }));
        });
        ACTIVE.store(true, Ordering::SeqCst);
        // From here, an error also restores the terminal.
        let mut screen = Self {
            terminal: ManuallyDrop::new(Terminal::new(CrosstermBackend::new(stdout()))?),
        };
        raw_mode()?;
        write(PUSH_TITLE)?;
        screen.show()?;
        Ok(screen)
    }

    pub fn draw(&mut self, render: impl FnOnce(&mut Frame<'_>)) -> io::Result<()> {
        self.terminal.draw(render)?;
        Ok(())
    }

    /// Gives the terminal to a different program, in its original state and
    /// with the normal screen.
    pub fn release(&mut self) -> io::Result<()> {
        original_mode()?;
        queue!(stdout(), LeaveAlternateScreen)?;
        write(RESET)
    }

    /// Takes the terminal after [`Screen::release`]. The screen of the other
    /// program stays visible until [`Screen::show`].
    pub fn take(&mut self) -> io::Result<()> {
        raw_mode()?;
        write(RESET)
    }

    /// Changes to the alternate screen. The next draw paints all of it,
    /// because a resize clears it. `Terminal::clear` is not an alternative: it
    /// reads the position of the cursor from the terminal.
    pub fn show(&mut self) -> io::Result<()> {
        execute!(
            stdout(),
            EnterAlternateScreen,
            SetTitle("bdm-bridge"),
            EnableBracketedPaste,
            Hide
        )?;
        let size = self.terminal.size()?;
        self.terminal.resize(size.into())
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        restore();
    }
}

/// Restores the terminal once. All steps run, also when the terminal is
/// closed and a step fails.
fn restore() {
    if ACTIVE.swap(false, Ordering::SeqCst) {
        let _ = original_mode();
        let _ = queue!(stdout(), LeaveAlternateScreen);
        let _ = write(RESET);
        let _ = write(POP_TITLE);
    }
}

fn write(text: &str) -> io::Result<()> {
    let mut out = stdout();
    out.write_all(text.as_bytes())?;
    out.flush()
}

fn original_mode() -> io::Result<()> {
    match ORIGINAL.get() {
        Some(original) => set_mode(original),
        None => Ok(()),
    }
}

/// Raw mode, in which a read without input returns at once.
fn raw_mode() -> io::Result<()> {
    let Some(original) = ORIGINAL.get() else {
        return Ok(());
    };
    let mut raw = original.clone();
    raw.make_raw();
    raw.special_codes[SpecialCodeIndex::VMIN] = 0;
    raw.special_codes[SpecialCodeIndex::VTIME] = 0;
    set_mode(&raw)
}

/// Keeps the input that nobody read: it can be for the next program. Does not
/// wait for the output, because a stopped terminal could block that.
fn set_mode(mode: &Termios) -> io::Result<()> {
    Ok(tcsetattr(io::stdin(), OptionalActions::Now, mode)?)
}

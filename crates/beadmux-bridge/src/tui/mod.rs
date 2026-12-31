//! The interactive overview: select a target, open it, and return.

mod input;
mod terminal;
mod view;

use std::cell::Cell;
use std::io::{self, Write};
use std::sync::Arc;
use std::time::Duration;

use tokio::signal::unix::{Signal, SignalKind, signal};
use tokio::time::{MissedTickBehavior, interval, sleep};

use self::input::{Input, Key};
use self::terminal::Screen;
use crate::clock;
use crate::config::Target;
use crate::overview::Overview;
use crate::transport::{GuestProgram, Transport};

pub use self::terminal::available;

/// The time between two draws when nothing else happens. A target gets slow or
/// unresponsive, and an OOM kill gets old, without an event.
const TICK: Duration = Duration::from_secs(1);

/// The time after a guest in which the input is not for the overview. The
/// terminal can still reply to a query of the guest, and the operator can
/// still type for it.
const SETTLE: Duration = Duration::from_millis(150);

/// The end of the overview.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    Quit,
    /// A signal with this number asked the bridge to stop.
    Signal(i32),
}

/// The state that the operator controls.
#[derive(Debug, Default)]
struct Selector {
    /// The index of the row. The rows never move, so a refresh keeps it.
    selected: usize,
    /// The failure of the last open. The next action removes it.
    failure: Option<String>,
    /// The first line of the Capacity view, while it is open. The draw knows
    /// the number of lines, so it corrects a number that is too large.
    capacity: Option<Cell<usize>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    Select,
    /// Selects the next target that needs the operator.
    Next,
    Open(GuestProgram),
    Refresh,
    /// Opens or closes the Capacity view, or moves its text.
    Capacity,
    Quit,
}

impl Selector {
    /// The action for `key` in an overview with `rows` rows. A key without an
    /// action changes nothing.
    fn press(&mut self, key: Key, rows: usize) -> Option<Action> {
        if let Some(first) = &self.capacity {
            // The list does not show, so no key opens a target.
            match key {
                Key::Up | Key::Char('k') => first.set(first.get().saturating_sub(1)),
                Key::Down | Key::Char('j') => first.set(first.get().saturating_add(1)),
                Key::Char('%' | 'q') => self.capacity = None,
                Key::Char('r') => return Some(Action::Refresh),
                Key::Interrupt => return Some(Action::Quit),
                Key::Enter | Key::Char(_) => return None,
            }
            return Some(Action::Capacity);
        }
        let action = match key {
            Key::Up | Key::Char('k') => {
                self.selected = self.selected.saturating_sub(1);
                Action::Select
            }
            Key::Down | Key::Char('j') => {
                self.selected = (self.selected + 1).min(rows.saturating_sub(1));
                Action::Select
            }
            Key::Enter if rows > 0 => Action::Open(GuestProgram::Bdm),
            Key::Char('t') if rows > 0 => Action::Open(GuestProgram::Shell),
            Key::Char('n') if rows > 0 => Action::Next,
            Key::Char('r') => Action::Refresh,
            Key::Char('%') => {
                self.capacity = Some(Cell::default());
                Action::Capacity
            }
            Key::Char('q') | Key::Interrupt => Action::Quit,
            Key::Enter | Key::Char(_) => return None,
        };
        self.failure = None;
        Some(action)
    }
}

/// The signals that stop the bridge.
struct Signals {
    hangup: Signal,
    terminate: Signal,
    interrupt: Signal,
    quit: Signal,
}

impl Signals {
    fn listen() -> io::Result<Self> {
        Ok(Self {
            hangup: signal(SignalKind::hangup())?,
            terminate: signal(SignalKind::terminate())?,
            interrupt: signal(SignalKind::interrupt())?,
            quit: signal(SignalKind::quit())?,
        })
    }

    async fn any(&mut self) -> End {
        let kind = tokio::select! {
            _ = self.interrupt.recv() => SignalKind::interrupt(),
            _ = self.quit.recv() => SignalKind::quit(),
            end = Self::stop(&mut self.hangup, &mut self.terminate) => return end,
        };
        End::Signal(kind.as_raw_value())
    }

    /// The signals that also stop the bridge while a guest has the terminal.
    /// The other signals are then for the guest.
    async fn during_guest(&mut self) -> End {
        Self::stop(&mut self.hangup, &mut self.terminate).await
    }

    async fn stop(hangup: &mut Signal, terminate: &mut Signal) -> End {
        let kind = tokio::select! {
            _ = hangup.recv() => SignalKind::hangup(),
            _ = terminate.recv() => SignalKind::terminate(),
        };
        End::Signal(kind.as_raw_value())
    }
}

/// Shows the overview of `targets` until the operator quits. stdin and stdout
/// must be a terminal, see [`available`].
pub async fn run(targets: Vec<Target>, transport: Arc<dyn Transport>) -> io::Result<End> {
    let mut signals = Signals::listen()?;
    let mut resized = signal(SignalKind::window_change())?;
    let mut overview = Overview::new(targets, Arc::clone(&transport), clock::host());
    let mut selector = Selector::default();
    let mut screen = Screen::enter()?;
    let mut input = Input::open()?;
    let mut ticker = interval(TICK);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        // A draw also finds a new size of the terminal.
        screen.draw(|frame| view::render(&overview, &selector, frame))?;
        let key = tokio::select! {
            () = overview.changed() => continue,
            _ = ticker.tick() => continue,
            _ = resized.recv() => continue,
            end = signals.any() => return Ok(end),
            key = input.key() => key?,
        };
        let Some(key) = key else {
            return Ok(End::Quit);
        };
        match selector.press(key, overview.rows().len()) {
            None | Some(Action::Select) => {}
            Some(Action::Next) => match overview.next_waiting(selector.selected) {
                Some(next) => selector.selected = next,
                None => selector.failure = Some("No target waits for you.".to_owned()),
            },
            Some(Action::Capacity) => overview.watch_limits(selector.capacity.is_some()),
            Some(Action::Refresh) => overview.refresh(),
            Some(Action::Quit) => return Ok(End::Quit),
            Some(Action::Open(program)) => {
                let target = overview.rows()[selector.selected].target().clone();
                overview.suspend();
                screen.release()?;
                let opened = open(&*transport, &target, program, &mut screen, &mut input);
                selector.failure = tokio::select! {
                    failure = opened => failure?,
                    // The drop of the connection kills its tool.
                    end = signals.during_guest() => return Ok(end),
                };
                // An interrupt for the guest must not stop the overview.
                signals = Signals::listen()?;
                screen.show()?;
                overview.resume();
            }
        }
    }
}

/// Gives the terminal to `program` until it ends, and takes it again. Returns
/// the text of a failure.
///
/// The connection tool writes its messages to the normal screen. After a
/// failure that screen stays until Enter, so that the operator can read them.
async fn open(
    transport: &dyn Transport,
    target: &Target,
    program: GuestProgram,
    screen: &mut Screen,
    input: &mut Input,
) -> io::Result<Option<String>> {
    let what = match program {
        GuestProgram::Bdm => "bdm",
        GuestProgram::Shell => "a shell",
    };
    let Target {
        name,
        transport: kind,
        machine,
        ..
    } = target;
    print(&format!("{name}: opening {what} with {kind} on {machine}…"))?;
    let result = transport.open(target, program).await;
    screen.take()?;
    sleep(SETTLE).await;
    input.discard()?;
    let Err(err) = result else {
        return Ok(None);
    };
    let failure = format!("{name}: {err}");
    print(&format!(
        "\r\nbdm-bridge: {failure}\r\nPress Enter to return to the overview."
    ))?;
    while !matches!(input.key().await?, Some(Key::Enter | Key::Interrupt) | None) {}
    Ok(Some(failure))
}

/// Writes a line that is correct in raw mode and in the usual mode.
fn print(line: &str) -> io::Result<()> {
    let mut out = io::stdout();
    write!(out, "{line}\r\n")?;
    out.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_selection_stays_in_the_list() {
        let mut selector = Selector::default();
        let mut press = |key, rows| {
            let action = selector.press(key, rows);
            (action, selector.selected)
        };
        for (key, row) in [
            (Key::Up, 0),
            (Key::Down, 1),
            (Key::Char('j'), 2),
            (Key::Down, 2),
            (Key::Char('k'), 1),
            (Key::Up, 0),
        ] {
            assert_eq!(press(key, 3), (Some(Action::Select), row));
        }
        assert_eq!(press(Key::Down, 0), (Some(Action::Select), 0));
        assert_eq!(press(Key::Enter, 0), (None, 0));
        assert_eq!(press(Key::Char('t'), 0), (None, 0));
    }

    #[test]
    fn each_action_has_its_key_and_removes_the_failure() {
        for (key, action) in [
            (Key::Enter, Some(Action::Open(GuestProgram::Bdm))),
            (Key::Char('t'), Some(Action::Open(GuestProgram::Shell))),
            (Key::Char('r'), Some(Action::Refresh)),
            (Key::Char('%'), Some(Action::Capacity)),
            (Key::Char('q'), Some(Action::Quit)),
            (Key::Interrupt, Some(Action::Quit)),
            (Key::Down, Some(Action::Select)),
            (Key::Char('n'), Some(Action::Next)),
            (Key::Char('x'), None),
            (Key::Char('T'), None),
        ] {
            let mut selector = Selector {
                selected: 1,
                failure: Some("failed".to_owned()),
                capacity: None,
            };
            assert_eq!(selector.press(key, 2), action, "{key:?}");
            assert_eq!(selector.failure.is_none(), action.is_some(), "{key:?}");
            assert_eq!(selector.selected, 1);
        }
    }

    #[test]
    fn the_capacity_view_opens_no_target_and_keeps_the_selection() {
        let mut selector = Selector {
            selected: 1,
            ..Selector::default()
        };
        for close in ['%', 'q'] {
            assert_eq!(selector.press(Key::Char('%'), 3), Some(Action::Capacity));
            for key in [Key::Enter, Key::Char('t')] {
                assert_eq!(selector.press(key, 3), None);
            }
            selector.press(Key::Down, 3);
            assert_eq!(selector.press(Key::Char('r'), 3), Some(Action::Refresh));
            assert_eq!(selector.press(Key::Interrupt, 3), Some(Action::Quit));
            assert_eq!(selector.capacity.as_ref().map(Cell::get), Some(1));
            assert_eq!(selector.press(Key::Char(close), 3), Some(Action::Capacity));
            assert!(selector.capacity.is_none());
            assert_eq!(selector.selected, 1);
        }
        assert_eq!(selector.press(Key::Char('q'), 3), Some(Action::Quit));
    }
}

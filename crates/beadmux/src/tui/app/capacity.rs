//! The Capacity window (`%`, ARCHITECTURE 8.35): its state, its loads and its
//! keys. The loads run only while the window is open.

use beadmux_core::capacity::Report;
use chrono::{DateTime, TimeDelta, Utc};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::{App, Cmd, Overlay};
use crate::tui::view::capacity::max_scroll;

/// The time from a read of the stored limits to the next one. A read is
/// cheap, and it also makes the ages and the states new.
const READ_INTERVAL: TimeDelta = TimeDelta::seconds(5);
/// The time from an answer of Codex to the next question.
const REFRESH_INTERVAL: TimeDelta = TimeDelta::seconds(60);

/// The state of the window.
#[derive(Debug, Clone, Default)]
pub struct CapacityWindow {
    /// `None` before the first read.
    pub report: Option<Report>,
    /// The first visible line.
    pub scroll: usize,
    read: Load,
    refresh: Load,
}

impl CapacityWindow {
    /// True while Codex has a question for its limits.
    pub fn refreshing(&self) -> bool {
        self.refresh.runs
    }
}

/// A load that runs again after an interval.
#[derive(Debug, Clone, Copy, Default)]
struct Load {
    runs: bool,
    ended: Option<DateTime<Utc>>,
}

impl Load {
    /// Starts the load when it is due. A time in the future is due: the clock
    /// changed.
    fn start(&mut self, now: DateTime<Utc>, interval: TimeDelta) -> bool {
        let waits = self
            .ended
            .is_some_and(|ended| ended <= now && now - ended < interval);
        let starts = !self.runs && !waits;
        self.runs |= starts;
        starts
    }

    fn end(&mut self, now: DateTime<Utc>) {
        self.runs = false;
        self.ended = Some(now);
    }
}

impl App {
    /// `%`: opens the window.
    pub(super) fn open_capacity(&mut self) {
        self.overlay = Some(Overlay::Capacity(Box::default()));
    }

    /// Reads the limits and asks Codex while the window is open.
    pub(super) fn sync_capacity(&mut self, cmds: &mut Vec<Cmd>) {
        let now = self.clock;
        let Some(Overlay::Capacity(window)) = &mut self.overlay else {
            return;
        };
        if window.read.start(now, READ_INTERVAL) {
            cmds.push(Cmd::ReadCapacity);
        }
        if window.refresh.start(now, REFRESH_INTERVAL) {
            cmds.push(Cmd::RefreshCapacity);
        }
    }

    /// The result of a read. A closed window ignores it.
    pub(super) fn on_capacity(&mut self, report: Report) {
        let (now, screen) = (self.clock, self.screen);
        if let Some(Overlay::Capacity(window)) = &mut self.overlay {
            window.scroll = window.scroll.min(max_scroll(&report, screen));
            window.report = Some(report);
            window.read.end(now);
        }
    }

    /// Codex answered, or it gave no answer. The next read shows the result.
    pub(super) fn on_capacity_refreshed(&mut self) {
        let now = self.clock;
        if let Some(Overlay::Capacity(window)) = &mut self.overlay {
            window.refresh.end(now);
            window.read.ended = None;
        }
    }

    pub(super) fn on_capacity_key(
        &mut self,
        mut window: Box<CapacityWindow>,
        key: KeyEvent,
    ) -> Option<Overlay> {
        let max = window
            .report
            .as_ref()
            .map_or(0, |report| max_scroll(report, self.screen));
        let page = usize::from(self.screen.height / 2).max(1);
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let scroll = window.scroll;
        window.scroll = match key.code {
            KeyCode::Char('d') if ctrl => scroll + page,
            KeyCode::Char('u') if ctrl => scroll.saturating_sub(page),
            KeyCode::Char(_) if ctrl => scroll,
            KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q' | '%') => return None,
            KeyCode::Down | KeyCode::Char('j') => scroll + 1,
            KeyCode::Up | KeyCode::Char('k') => scroll.saturating_sub(1),
            KeyCode::PageDown => scroll + page,
            KeyCode::PageUp => scroll.saturating_sub(page),
            KeyCode::Home | KeyCode::Char('g') => 0,
            KeyCode::End | KeyCode::Char('G') => max,
            _ => scroll,
        }
        .min(max);
        Some(Overlay::Capacity(window))
    }
}

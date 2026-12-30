//! The Capacity window (`%`, ARCHITECTURE 8.35): its state, its loads and its
//! keys. The loads run only while the window is open, or while the start window
//! shows a recommendation (8.37).

use beadmux_core::capacity::Report;
use beadmux_core::usage::Feature;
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
    loads: CapacityLoads,
}

impl CapacityWindow {
    /// True while Codex has a question for its limits.
    pub fn refreshing(&self) -> bool {
        self.loads.refreshing()
    }
}

/// The loads of a window that shows the limits.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct CapacityLoads {
    read: Load,
    refresh: Load,
}

impl CapacityLoads {
    pub(super) fn refreshing(&self) -> bool {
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
        self.used(Feature::MachineCapacity);
    }

    /// The loads of the open window that can show the limits.
    fn capacity_loads(&mut self) -> Option<&mut CapacityLoads> {
        match &mut self.overlay {
            Some(Overlay::Capacity(window)) => Some(&mut window.loads),
            Some(Overlay::StartForm(form)) => form.task.as_mut().map(|task| &mut task.loads),
            _ => None,
        }
    }

    /// Reads the limits and asks Codex while a window needs them.
    pub(super) fn sync_capacity(&mut self, cmds: &mut Vec<Cmd>) {
        let now = self.clock;
        if let Some(Overlay::StartForm(form)) = &self.overlay
            && form.task.as_ref().is_none_or(|task| task.kind.is_none())
        {
            return;
        }
        let Some(loads) = self.capacity_loads() else {
            return;
        };
        if loads.read.start(now, READ_INTERVAL) {
            cmds.push(Cmd::ReadCapacity);
        }
        if loads.refresh.start(now, REFRESH_INTERVAL) {
            cmds.push(Cmd::RefreshCapacity);
        }
    }

    /// The result of a read. A closed window ignores it.
    pub(super) fn on_capacity(&mut self, report: Report) {
        let (now, screen) = (self.clock, self.screen);
        if let Some(loads) = self.capacity_loads() {
            loads.read.end(now);
        }
        match &mut self.overlay {
            Some(Overlay::Capacity(window)) => {
                window.scroll = window.scroll.min(max_scroll(&report, screen));
                window.report = Some(report);
            }
            Some(Overlay::StartForm(form)) => {
                if let Some(task) = &mut form.task {
                    task.report = Some(report);
                }
            }
            _ => {}
        }
    }

    /// Codex answered, or it gave no answer. The next read shows the result.
    pub(super) fn on_capacity_refreshed(&mut self) {
        let now = self.clock;
        if let Some(loads) = self.capacity_loads() {
            loads.refresh.end(now);
            loads.read.ended = None;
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

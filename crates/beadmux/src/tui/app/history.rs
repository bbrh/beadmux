//! The hooks of the browser of the conversation history
//! ([`crate::tui::history`]) in the application: the key `B`, the keys and
//! the pasted text of the open browser, and the answers of the executor.

use beadmux_core::usage::Feature;
use crossterm::event::KeyEvent;

use super::{App, Cmd, Level, Overlay};
use crate::tui::history::{Browser, Ctx, Entries, Event, Setting};

impl App {
    /// Sets the setting `history.enabled` and the file that turns the
    /// history on. Without this call, the history is off.
    pub fn set_history(&mut self, setting: Setting) {
        self.history = setting;
    }

    /// `B`: opens the browser. With the history off, the browser shows how
    /// to turn it on, and no command goes to the executor.
    pub(super) fn open_history(&mut self, cmds: &mut Vec<Cmd>) {
        let row_bead = self.selected_bead().map(|bead| bead.id.to_string());
        let (browser, outcome) = Browser::open(&self.history, row_bead, self.clock);
        self.used_history(&outcome.requests);
        cmds.extend(outcome.requests.into_iter().map(Cmd::History));
        self.overlay = Some(Overlay::History(Box::new(browser)));
    }

    pub(super) fn on_history_key(
        &mut self,
        mut browser: Box<Browser>,
        key: KeyEvent,
        cmds: &mut Vec<Cmd>,
    ) -> Option<Overlay> {
        let ctx = Ctx {
            now: self.clock,
            screen: self.screen,
            sessions: &self.sessions,
        };
        let filters = |browser: &Browser| {
            let list = &browser.list;
            (list.provider, list.bead.clone(), list.period)
        };
        let (typing, before) = (browser.list.typing, filters(&browser));
        let outcome = browser.on_key(key, &ctx);
        self.expect_search(&outcome.requests, typing);
        if filters(&browser) != before {
            self.used(Feature::HistoryFilter);
        }
        cmds.extend(outcome.requests.into_iter().map(Cmd::History));
        (!outcome.close).then_some(Overlay::History(browser))
    }

    /// An answer of the executor. The result of a share shows also when
    /// the browser is closed.
    pub(super) fn on_history(&mut self, event: Event) {
        self.used_history_event(&event);
        if let Event::Shared { name, result } = &event {
            match result {
                Ok(()) => {
                    let text = format!("Sent the excerpt to the agent session {name}.");
                    self.flash(Level::Info, text);
                }
                Err(error) => self.flash(Level::Error, format!("No excerpt sent: {error}")),
            }
        }
        if let Some(Overlay::History(browser)) = &mut self.overlay {
            let state = |browser: &Browser, state| {
                browser.opened.as_ref().is_some_and(|o| o.state == state)
            };
            let loading = state(browser, Entries::Loading);
            browser.on_event(event);
            if loading && state(browser, Entries::Ready) {
                self.used(Feature::HistoryShow);
            }
        }
    }
}

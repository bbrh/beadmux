//! The last pane (ARCHITECTURE 9.12): `Alt-Tab` selects the agent or
//! the terminal that the user used before the current one. A pane that the
//! selection only passes with a move by rows does not count.

use beadmux_beads::BeadId;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::{App, Cmd, Level, PROJECT_ID, owner_of, review_number};

/// The number of panes in the history. `Alt-Tab` uses the first pane that
/// still runs.
const RECENT_PANES: usize = 8;

/// True for `Alt-Tab`.
pub(super) fn is_last_pane_key(key: &KeyEvent) -> bool {
    key.code == KeyCode::Tab && key.modifiers == KeyModifiers::ALT
}

/// The row of a pane, by the row key that owns it.
enum PaneRow {
    Session(BeadId),
    Terminal(BeadId),
}

impl App {
    /// Updates the history after a message. `input` is true for a key
    /// press, and for a mouse event or a paste that changes something. A
    /// pane counts as used when the selection came to it with an input that
    /// is not a move by rows, or when such an input came while the pane was
    /// selected. A pane that a message of a background task shows does not
    /// count until such an input comes.
    pub(super) fn sync_recent(&mut self, input: bool) {
        let stepped = std::mem::take(&mut self.stepped);
        let pane = self.live_pane().map(str::to_owned);
        if pane == self.pane {
            self.pane_passing &= !input || stepped;
            return;
        }
        let used = !self.pane_passing || (input && !stepped);
        if let Some(old) = self.pane.take().filter(|_| used) {
            self.recent.retain(|name| *name != old);
            self.recent.insert(0, old);
            self.recent.truncate(RECENT_PANES);
        }
        self.pane = pane;
        self.pane_passing = stepped || !input;
    }

    /// The pane of `Alt-Tab`: the most recent pane, other than the pane of
    /// the selected row, that runs and has a row on the screen.
    pub fn last_pane(&self) -> Option<&str> {
        self.last_pane_row().map(|(name, _)| name)
    }

    /// [`Self::last_pane`] and its row.
    fn last_pane_row(&self) -> Option<(&str, PaneRow)> {
        let current = self.live_pane();
        self.recent
            .iter()
            .map(String::as_str)
            .filter(|name| Some(*name) != current)
            .find_map(|name| Some((name, self.pane_row(name)?)))
    }

    /// The row of the running pane `name`, if the tree shows it.
    fn pane_row(&self, name: &str) -> Option<PaneRow> {
        if let Some(terminal) = self.terminals.iter().find(|t| t.name == name) {
            let owner = self.terminal_owner(terminal);
            return self.has_row(&owner).then_some(PaneRow::Terminal(owner));
        }
        let view = self
            .sessions
            .iter()
            .find(|s| s.session.name == name && s.is_live())?;
        let owner = owner_of(&view.session);
        self.has_row(&owner).then_some(PaneRow::Session(owner))
    }

    /// True when the screen has a row for the row key `id`: the project
    /// section, a pull request, or a bead that the filter shows.
    fn has_row(&self, id: &BeadId) -> bool {
        if *id == PROJECT_ID {
            return true;
        }
        if let Some(number) = review_number(id) {
            return self.pr_items().iter().any(|pr| pr.number() == number);
        }
        self.tree.as_ref().is_some_and(|tree| tree.is_visible(id))
    }

    /// `Alt-Tab`: selects the row of [`Self::last_pane`] and shows the Agent
    /// view. During the live focus, the focus goes to that pane.
    pub(super) fn go_to_last_pane(&mut self, cmds: &mut Vec<Cmd>) {
        let Some((name, row)) = self
            .last_pane_row()
            .map(|(name, row)| (name.to_owned(), row))
        else {
            self.flash(Level::Info, "No other agent or terminal to go to.");
            return;
        };
        let focused = self.focus.take().is_some();
        match row {
            PaneRow::Terminal(owner) => {
                self.select_row(&owner);
                self.click_terminal(owner, name);
                if focused {
                    self.focus_terminal(cmds);
                }
            }
            PaneRow::Session(owner) => {
                self.select_owner(&owner);
                self.choose_session(owner.clone(), name.clone());
                if focused {
                    self.focus_session(owner, name, cmds);
                }
            }
        }
        self.show_agent();
    }
}

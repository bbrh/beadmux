//! The last pane (ARCHITECTURE 9.12): `Alt-Tab` selects the agent, the
//! terminal, the Activity panel, the Queue panel or the Deployments panel
//! that the user used before the current one. A row that the selection only passes with a move
//! by rows does not count.

use beadmux_beads::BeadId;
use beadmux_core::usage::Feature;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::{App, Cmd, Level, PROJECT_ID, ProjectRow, review_number, row_key_of};

/// The number of entries in the history. `Alt-Tab` uses the first entry
/// that it can show.
const RECENT_ENTRIES: usize = 8;

/// True for `Alt-Tab`.
pub(super) fn is_last_pane_key(key: &KeyEvent) -> bool {
    key.code == KeyCode::Tab && key.modifiers == KeyModifiers::ALT
}

/// An entry of the history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecentEntry {
    /// The pane of an agent session or of a terminal, by its name.
    Pane(String),
    /// The Activity panel (9.15).
    Activity,
    /// The Queue panel (8.30).
    Queue,
    /// The Deployments panel.
    Deployments,
}

/// The row of an entry. `key` is the row key of the row of the pane.
enum EntryRow {
    Session { key: BeadId, name: String },
    Terminal { key: BeadId, name: String },
    Activity,
    Queue,
    Deployments,
}

impl App {
    /// Updates the history after a message. `input` is true for a key
    /// press, and for a mouse event or a paste that changes something. An
    /// entry counts as used when the selection came to its row with an
    /// input that is not a move by rows, or when such an input came while
    /// the row was selected. A pane that a message of a background task
    /// shows does not count until such an input comes.
    pub(super) fn sync_recent(&mut self, input: bool) {
        let stepped = std::mem::take(&mut self.stepped);
        let entry = self.current_entry();
        if entry == self.selected_entry {
            self.entry_passing &= !input || stepped;
            return;
        }
        let used = !self.entry_passing || (input && !stepped);
        if let Some(old) = self.selected_entry.take().filter(|_| used) {
            self.recent.retain(|entry| *entry != old);
            self.recent.insert(0, old);
            self.recent.truncate(RECENT_ENTRIES);
        }
        self.selected_entry = entry;
        self.entry_passing = stepped || !input;
    }

    /// The entry of the selected row: the Activity panel, the Queue panel,
    /// the Deployments panel, or the live pane of the row.
    fn current_entry(&self) -> Option<RecentEntry> {
        match self.project_row {
            Some(ProjectRow::Activity) => Some(RecentEntry::Activity),
            Some(ProjectRow::Queue) => Some(RecentEntry::Queue),
            Some(ProjectRow::Deployments) => Some(RecentEntry::Deployments),
            _ => {
                let name = self.live_pane()?;
                Some(RecentEntry::Pane(name.to_owned()))
            }
        }
    }

    /// The entry of `Alt-Tab`: the most recent entry, other than the entry
    /// of the selected row, that has a row on the screen. A pane must also
    /// run.
    pub fn last_pane(&self) -> Option<&RecentEntry> {
        self.last_pane_row().map(|(entry, _)| entry)
    }

    /// [`Self::last_pane`] and its row.
    fn last_pane_row(&self) -> Option<(&RecentEntry, EntryRow)> {
        let current = self.current_entry();
        self.recent
            .iter()
            .filter(|entry| Some(*entry) != current.as_ref())
            .find_map(|entry| Some((entry, self.entry_row(entry)?)))
    }

    /// The row of `entry`, if the screen has it. The rows of the Activity
    /// panel and of the Queue panel are always on the screen. A project that has the
    /// Deployments row has it at all times.
    fn entry_row(&self, entry: &RecentEntry) -> Option<EntryRow> {
        match entry {
            RecentEntry::Pane(name) => self.pane_row(name),
            RecentEntry::Activity => Some(EntryRow::Activity),
            RecentEntry::Queue => Some(EntryRow::Queue),
            RecentEntry::Deployments => Some(EntryRow::Deployments),
        }
    }

    /// The row of the running pane `name`, if the tree shows it.
    fn pane_row(&self, name: &str) -> Option<EntryRow> {
        let terminal = self.terminals.iter().find(|t| t.name == name);
        let name = name.to_owned();
        if let Some(terminal) = terminal {
            let key = self.terminal_owner(terminal);
            return self
                .has_row(&key)
                .then_some(EntryRow::Terminal { key, name });
        }
        let view = self
            .sessions
            .iter()
            .find(|s| s.session.name == name && s.is_live())?;
        let key = row_key_of(&view.session);
        self.has_row(&key)
            .then_some(EntryRow::Session { key, name })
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
    /// view, the Activity panel, the Queue panel or the Deployments panel.
    /// When one of them has the focus, the focus goes with the selection.
    pub(super) fn go_to_last_pane(&mut self, cmds: &mut Vec<Cmd>) {
        let Some(row) = self.last_pane_row().map(|(_, row)| row) else {
            // The message names Deployments only when the project has the row.
            let text = if self.deployments_shown() {
                "No agent, terminal, Activity, Queue or Deployments to go back to."
            } else {
                "No agent, terminal, Activity or Queue to go back to."
            };
            self.flash(Level::Info, text);
            return;
        };
        self.used(Feature::TreeLastPane);
        let focused = self.focus.take().is_some()
            || self.activity.focus
            || self.queue.focus
            || self.deployments.focus;
        match row {
            EntryRow::Terminal { key, name } => {
                self.select_row(&key);
                self.click_terminal(key, name);
                self.show_agent();
                if focused {
                    self.focus_terminal(cmds);
                }
            }
            EntryRow::Session { key, name } => {
                self.select_row_key(&key);
                self.choose_session(key.clone(), name.clone());
                self.show_agent();
                if focused {
                    self.focus_session(key, name, cmds);
                }
            }
            EntryRow::Activity => {
                self.select_activity();
                self.show_right_panel();
                if focused {
                    self.highlight_activity(None);
                }
            }
            EntryRow::Queue => {
                self.select_queue();
                self.show_right_panel();
                if focused {
                    self.highlight_queue(None);
                }
            }
            EntryRow::Deployments => {
                self.select_deployments();
                self.show_right_panel();
                if focused {
                    self.highlight_deployment(None);
                }
            }
        }
    }
}

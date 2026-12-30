//! The terminal rows (ARCHITECTURE 8.14): a terminal has a row below the
//! bead of its worktree, or in the project section. The terminal menu (`T`)
//! starts a terminal or opens a window outside bdm. The selection moves
//! through all rows below a bead here: the session rows (9.5), the terminal
//! rows and the pull request rows.

use std::path::Path;
use std::sync::Arc;

use beadmux_beads::BeadId;
use beadmux_core::config::PanelView;
use beadmux_core::terminal::{TerminalDir, TerminalView};
use beadmux_core::usage::Feature;
use crossterm::event::KeyCode;

use super::{App, Cmd, Focus, Level, Overlay, PROJECT_ID, PROJECT_LABEL, ProjectRow, SubRow};
use crate::tui::layout::Panel;

/// The name of a terminal directory in a message: `the project root`, else
/// the directory name.
pub fn terminal_label(dir: &TerminalDir) -> String {
    if dir.root {
        PROJECT_LABEL.to_owned()
    } else {
        dir.name()
    }
}

impl App {
    /// The terminals of a row, the oldest first. A terminal belongs to its
    /// bead. The project section has the terminals without a bead, and the
    /// terminals of a bead that the tree does not have.
    pub fn terminals_of(&self, id: &BeadId) -> Vec<&TerminalView> {
        self.terminals
            .iter()
            .filter(|terminal| self.terminal_owner(terminal) == *id)
            .collect()
    }

    /// The selected terminal row, if any.
    pub fn selected_terminal(&self) -> Option<&TerminalView> {
        let Some(SubRow::Terminal(name)) = &self.sub_row else {
            return None;
        };
        let id = self.sub_parent()?;
        self.terminals
            .iter()
            .find(|terminal| terminal.name == *name && self.terminal_owner(terminal) == id)
    }

    /// The row that a terminal belongs to: its bead, or [`PROJECT_ID`].
    pub(super) fn terminal_owner(&self, terminal: &TerminalView) -> BeadId {
        let known = |bead: &BeadId| self.tree.as_ref().is_some_and(|t| t.bead(bead).is_some());
        match terminal.bead_id.as_deref().map(BeadId::from) {
            Some(bead) if known(&bead) => bead,
            _ => PROJECT_ID.clone(),
        }
    }

    /// The row whose rows below it the selection can move through: the
    /// selected bead, or the project section on one of its terminal rows.
    pub(super) fn sub_parent(&self) -> Option<BeadId> {
        match self.project_row {
            None => self.tree_state.selected().cloned(),
            Some(ProjectRow::Terminal) => Some(PROJECT_ID.clone()),
            Some(_) => None,
        }
    }

    /// The pane of the selected row when it is live: a terminal, or a live
    /// agent session.
    pub(super) fn live_pane(&self) -> Option<&str> {
        if let Some(terminal) = self.selected_terminal() {
            return Some(&terminal.name);
        }
        let view = self.selected_session().filter(|s| s.is_live())?;
        Some(&view.session.name)
    }

    /// Selects the row `row` below the selected row, or the row itself
    /// with `None`.
    pub(super) fn select_sub(&mut self, row: Option<SubRow>) {
        if self.sub_row != row {
            self.agent_scroll = 0;
        }
        self.sub_row = row;
    }

    /// The rows below a row: the session rows, the terminal rows, then the
    /// pull request rows of a bead. The project section has only terminal
    /// rows here.
    pub(super) fn sub_rows_of(&self, id: &BeadId) -> Vec<SubRow> {
        let sessions = self
            .session_rows_of(id)
            .into_iter()
            .map(|s| SubRow::Session(s.session.name.clone()));
        let terminals = self
            .terminals_of(id)
            .into_iter()
            .map(|t| SubRow::Terminal(t.name.clone()));
        let prs = self
            .prs_of(id)
            .into_iter()
            .map(|pr| SubRow::Pr(pr.number()));
        sessions.chain(terminals).chain(prs).collect()
    }

    /// The rows below the selected row.
    fn sibling_rows(&self) -> Vec<SubRow> {
        self.sub_parent()
            .map(|id| self.sub_rows_of(&id))
            .unwrap_or_default()
    }

    /// Selects the row below: the first row below a bead row, or the next
    /// one. Returns false when no such row follows.
    pub(super) fn sub_down(&mut self) -> bool {
        let rows = self.sibling_rows();
        let next = match &self.sub_row {
            None => rows.first(),
            Some(row) => rows
                .iter()
                .position(|r| r == row)
                .and_then(|i| rows.get(i + 1)),
        };
        match next.cloned() {
            Some(row) => {
                self.select_sub(Some(row));
                true
            }
            None => false,
        }
    }

    /// Selects the row above. Returns false on the first row below a bead
    /// and on a bead row.
    pub(super) fn sub_up(&mut self) -> bool {
        let Some(row) = self.sub_row.clone() else {
            return false;
        };
        let rows = self.sibling_rows();
        match rows.iter().position(|r| *r == row).filter(|&i| i > 0) {
            Some(i) => {
                self.select_sub(Some(rows[i - 1].clone()));
                true
            }
            None => false,
        }
    }

    /// Selects the terminal row `name` of `bead`, or of the project
    /// section: a click on the row, or `Alt-Tab`.
    pub(super) fn click_terminal(&mut self, bead: BeadId, name: String) {
        if bead == PROJECT_ID {
            self.project_row = Some(ProjectRow::Terminal);
        } else {
            self.project_row = None;
            self.tree_state.select(bead);
        }
        self.select_sub(Some(SubRow::Terminal(name)));
    }

    /// A click on an agent session row of `bead`.
    pub(super) fn click_session(&mut self, bead: BeadId, name: String) {
        self.project_row = None;
        self.tree_state.select(bead);
        self.select_sub(Some(SubRow::Session(name)));
    }

    /// Clears the selection of a row below a bead or of a terminal row of
    /// the project section when the row is gone. A session row goes also
    /// when its bead has no session rows any more.
    pub(super) fn sync_sub_row(&mut self) {
        let gone = match &self.sub_row {
            Some(SubRow::Session(name)) => !self.sub_parent().is_some_and(|id| {
                self.session_rows_of(&id)
                    .iter()
                    .any(|s| s.session.name == *name)
            }),
            Some(SubRow::Terminal(_)) => self.selected_terminal().is_none(),
            Some(SubRow::Pr(_)) => self.project_row.is_none() && self.selected_pr().is_none(),
            None => false,
        };
        if gone {
            self.select_sub(None);
        }
        if self.project_row == Some(ProjectRow::Terminal) && self.sub_row.is_none() {
            self.project_row = Some(ProjectRow::Session);
        }
    }

    /// Keeps the live focus on the selected terminal. Ends the focus with a
    /// message when the terminal ended or is not selected.
    pub(super) fn sync_terminal_focus(&mut self) {
        let Some(focus) = &self.focus else {
            return;
        };
        if self
            .selected_terminal()
            .is_some_and(|t| t.name == focus.name)
        {
            self.view = PanelView::Agent;
            if self.one_panel() {
                self.panel = Panel::Right;
            }
            return;
        }
        let name = &focus.name;
        let text = if self.terminals.iter().any(|t| &t.name == name) {
            format!("The terminal {name} is not selected.")
        } else {
            format!("The terminal {name} ended.")
        };
        self.focus = None;
        self.flash(Level::Warn, format!("{text} The keys go to bdm again."));
    }

    /// Enter on a terminal row: gives the live focus to the terminal.
    /// Returns false when no terminal row is selected.
    pub(super) fn focus_terminal(&mut self, cmds: &mut Vec<Cmd>) -> bool {
        let Some(name) = self.selected_terminal().map(|t| t.name.clone()) else {
            return false;
        };
        let Some(bead) = self.selected_id().cloned() else {
            return false;
        };
        if self.require_tmux() {
            self.agent_scroll = 0;
            self.pane_to_live_end(name.clone(), cmds);
            self.show_agent();
            self.focus = Some(Focus { bead, name });
        }
        true
    }

    /// `x` on a terminal row: asks before the terminal stops. Returns false
    /// when no terminal row is selected.
    pub(super) fn confirm_stop_terminal(&mut self) -> bool {
        let Some(terminal) = self.selected_terminal() else {
            return false;
        };
        let (name, label) = (terminal.name.clone(), terminal.label().to_owned());
        if self.require_tmux() {
            self.overlay = Some(Overlay::ConfirmStopTerminal { name, label });
        }
        true
    }

    /// The number of terminals that started in `dir` or below it.
    pub(super) fn terminals_in(&self, dir: &Path) -> usize {
        self.terminals
            .iter()
            .filter(|t| t.dir.starts_with(dir))
            .count()
    }

    /// A new terminal list. The input queue, the frame and the scroll mark
    /// of each terminal that ended go away.
    pub(super) fn on_terminals(&mut self, list: Arc<Vec<TerminalView>>, cmds: &mut Vec<Cmd>) {
        for old in self.terminals.iter() {
            if !list.iter().any(|t| t.name == old.name) {
                cmds.push(Cmd::DropInputQueue(old.name.clone()));
                self.pane_scrolled.remove(&old.name);
                self.frames.remove(&old.name);
                self.pane_errors.remove(&old.name);
            }
        }
        self.terminals = list;
    }

    /// A terminal of the terminal menu runs: the tree selects its row, and
    /// the terminal gets the live focus. A dialog or the live focus that
    /// came after the start keeps the keys.
    pub(super) fn on_terminal_started(&mut self, view: TerminalView, cmds: &mut Vec<Cmd>) {
        self.used(Feature::TerminalStart);
        let name = view.name.clone();
        let text = format!("The terminal {name} runs in {}.", view.dir.display());
        let mut list: Vec<TerminalView> = self.terminals.as_ref().clone();
        list.retain(|t| t.name != name);
        list.push(view);
        list.sort_by(|a, b| (a.created_at, &a.name).cmp(&(b.created_at, &b.name)));
        self.terminals = Arc::new(list);
        if self.overlay.is_some() || self.focus.is_some() {
            self.flash(Level::Info, text);
            return;
        }
        let owner = self
            .terminals
            .iter()
            .find(|t| t.name == name)
            .map_or_else(|| PROJECT_ID.clone(), |t| self.terminal_owner(t));
        self.select_row(&owner);
        if owner == PROJECT_ID {
            self.project_row = Some(ProjectRow::Terminal);
        }
        self.select_sub(Some(SubRow::Terminal(name)));
        self.flash(Level::Info, text);
        self.focus_terminal(cmds);
    }

    /// `T`: lists the directories for a terminal. The terminal menu opens
    /// when the list comes.
    pub(super) fn load_terminal_dirs(&mut self, cmds: &mut Vec<Cmd>) {
        if self.require_tmux() {
            cmds.push(Cmd::LoadTerminalDirs);
        }
    }

    /// Opens the terminal menu with `dirs`. The menu selects the directory
    /// of the selected terminal, else the worktree of the selected session,
    /// else the project root.
    pub(super) fn open_terminal_menu(&mut self, dirs: Vec<TerminalDir>, error: Option<String>) {
        if let Some(error) = error {
            self.flash(Level::Error, format!("Cannot list the worktrees: {error}"));
        }
        // A dialog or the live focus that came after `T` keeps the keys.
        if dirs.is_empty() || self.overlay.is_some() || self.focus.is_some() {
            return;
        }
        let current = match self.selected_terminal() {
            Some(terminal) => Some(terminal.dir.clone()),
            None => self
                .selected_session()
                .and_then(|s| s.session.worktree.as_ref())
                .map(|tree| tree.path.clone()),
        };
        let index = current
            .and_then(|path| dirs.iter().position(|dir| dir.path == path))
            .unwrap_or(0);
        self.overlay = Some(Overlay::TerminalMenu { dirs, index });
    }

    /// The keys of the terminal menu. `⏎` starts a terminal in the selected
    /// directory, `w` opens the directory in a window outside bdm.
    pub(super) fn on_terminal_menu_key(
        &mut self,
        dirs: Vec<TerminalDir>,
        index: usize,
        code: KeyCode,
        cmds: &mut Vec<Cmd>,
    ) -> Option<Overlay> {
        let last = dirs.len().saturating_sub(1);
        let index = match code {
            KeyCode::Esc | KeyCode::Char('q') => return None,
            KeyCode::Char('j') | KeyCode::Down => (index + 1).min(last),
            KeyCode::Char('k') | KeyCode::Up => index.saturating_sub(1),
            KeyCode::Enter => {
                let dir = dirs.into_iter().nth(index)?;
                let label = terminal_label(&dir);
                self.flash(Level::Info, format!("Starting a terminal in {label}…"));
                cmds.push(Cmd::StartTerminal {
                    dir: dir.path,
                    label,
                    size: self.pane_size(),
                });
                return None;
            }
            KeyCode::Char('w') => {
                let Some(mode) = self.window.clone() else {
                    self.flash(
                        Level::Info,
                        "No window: bdm runs outside tmux, and ui.terminal_command is not set.",
                    );
                    return Some(Overlay::TerminalMenu { dirs, index });
                };
                let dir = dirs.into_iter().nth(index)?;
                let label = terminal_label(&dir);
                let text = format!("Opening {label} in {}…", mode.label());
                self.flash(Level::Info, text);
                cmds.push(Cmd::OpenWindow {
                    dir: dir.path,
                    label,
                    mode,
                });
                return None;
            }
            _ => index,
        };
        Some(Overlay::TerminalMenu { dirs, index })
    }
}

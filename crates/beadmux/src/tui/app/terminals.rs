//! The terminal rows (ARCHITECTURE 8.14): a terminal has a row below the
//! bead of its worktree, or in the project section. The terminal menu (`T`)
//! starts a terminal or opens a window outside bdm.

use std::path::Path;
use std::sync::Arc;

use beadmux_beads::BeadId;
use beadmux_core::config::PanelView;
use beadmux_core::terminal::{TerminalDir, TerminalView};
use crossterm::event::KeyCode;

use super::{App, Cmd, Focus, Level, Overlay, PROJECT_ID, PROJECT_LABEL, ProjectRow};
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
        let name = self.terminal_row.as_deref()?;
        let id = self.terminal_parent()?;
        self.terminals
            .iter()
            .find(|terminal| terminal.name == name && self.terminal_owner(terminal) == id)
    }

    /// The row that a terminal belongs to: its bead, or [`PROJECT_ID`].
    fn terminal_owner(&self, terminal: &TerminalView) -> BeadId {
        let known = |bead: &BeadId| self.tree.as_ref().is_some_and(|t| t.bead(bead).is_some());
        match terminal.bead_id.as_deref().map(BeadId::from) {
            Some(bead) if known(&bead) => bead,
            _ => PROJECT_ID.clone(),
        }
    }

    /// The row whose terminal rows the selection can move through: the
    /// selected bead, or the project section on one of its terminal rows.
    fn terminal_parent(&self) -> Option<BeadId> {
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

    /// Selects the terminal row `name` of the selected row, or the row
    /// itself with `None`.
    pub(super) fn select_terminal(&mut self, name: Option<String>) {
        if self.terminal_row != name {
            self.agent_scroll = 0;
        }
        self.terminal_row = name;
    }

    /// The names of the terminal rows of the selected row.
    fn sibling_terminals(&self) -> Vec<String> {
        self.terminal_parent()
            .map(|id| {
                self.terminals_of(&id)
                    .iter()
                    .map(|t| t.name.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Selects the terminal row below: the first terminal row below a bead
    /// row, or the next one. Returns false when no terminal row follows.
    pub(super) fn terminal_down(&mut self) -> bool {
        let names = self.sibling_terminals();
        let next = match &self.terminal_row {
            None => names.first(),
            Some(name) => names
                .iter()
                .position(|n| n == name)
                .and_then(|i| names.get(i + 1)),
        };
        match next.cloned() {
            Some(name) => {
                self.select_terminal(Some(name));
                true
            }
            None => false,
        }
    }

    /// Selects the terminal row above. Returns false on the first terminal
    /// row and on a row that is not a terminal row.
    pub(super) fn terminal_up(&mut self) -> bool {
        let Some(name) = self.terminal_row.clone() else {
            return false;
        };
        let names = self.sibling_terminals();
        match names.iter().position(|n| *n == name).filter(|&i| i > 0) {
            Some(i) => {
                self.select_terminal(Some(names[i - 1].clone()));
                true
            }
            None => false,
        }
    }

    /// A click on a terminal row of `bead`, or of the project section.
    pub(super) fn click_terminal(&mut self, bead: BeadId, name: String) {
        if bead == PROJECT_ID {
            self.project_row = Some(ProjectRow::Terminal);
        } else {
            self.project_row = None;
            self.tree_state.select(bead);
        }
        self.select_terminal(Some(name));
    }

    /// Clears a terminal selection whose terminal ended or is not a row of
    /// the selected row.
    pub(super) fn sync_terminal_row(&mut self) {
        if self.terminal_row.is_some() && self.selected_terminal().is_none() {
            self.select_terminal(None);
        }
        if self.project_row == Some(ProjectRow::Terminal) && self.terminal_row.is_none() {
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
            if self.is_narrow() {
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
        self.select_terminal(Some(name));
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

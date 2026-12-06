//! The bead actions (`c`, `m`, `C`, `o`, and the change of `e`), the copy
//! keys (`y`, `Y`), the keys of the status menu, and the keys and the
//! search of the help.

use beadmux_beads::{Bead, BeadEdit, BeadId, BeadStatus};
use crossterm::event::{Event, KeyCode, KeyEvent};
use tui_input::Input;
use tui_input::backend::crossterm::EventHandler;

use super::{App, BeadAction, Cmd, Level, Overlay, STATUS_CHOICES, help};
use crate::tui::summary;

impl App {
    /// The selected bead and its status, or `None` without a selection.
    fn selected_status(&self) -> Option<(BeadId, BeadStatus)> {
        self.selected_bead().map(|b| (b.id.clone(), b.status))
    }

    /// Shows a message for a closed bead and returns true.
    fn refuse_closed(&mut self, id: &BeadId, status: BeadStatus) -> bool {
        let closed = status == BeadStatus::Closed;
        if closed {
            self.flash(
                Level::Info,
                format!("{id} is closed. Press o to reopen it."),
            );
        }
        closed
    }

    /// `c`: claims the selected bead.
    pub(super) fn claim(&mut self, cmds: &mut Vec<Cmd>) {
        let Some((id, status)) = self.selected_status() else {
            return;
        };
        if !self.refuse_closed(&id, status) {
            self.bead_action(BeadAction::Claim(id), cmds);
        }
    }

    /// `y`: copies the id of the selected bead.
    pub(super) fn copy_id(&mut self, cmds: &mut Vec<Cmd>) {
        let Some(bead) = self.selected_bead() else {
            return;
        };
        let text = bead.id.as_str().to_owned();
        cmds.push(Cmd::Copy {
            label: text.clone(),
            text,
        });
    }

    /// `Y`: copies the path of the directory of the selected row: the
    /// directory of the terminal, else the directory of the agent session,
    /// else the project root.
    pub(super) fn copy_dir(&mut self, cmds: &mut Vec<Cmd>) {
        let dir = match self.selected_terminal() {
            Some(terminal) => terminal.dir.clone(),
            None => self
                .selected_session()
                .map_or(&self.project.root, |s| &s.session.workdir)
                .clone(),
        };
        let label = summary::home_path(&dir, self.project.home.as_deref());
        match dir.to_str() {
            Some(text) => cmds.push(Cmd::Copy {
                text: text.to_owned(),
                label,
            }),
            None => self.flash(
                Level::Error,
                format!("Cannot copy {label}: the path is not valid UTF-8."),
            ),
        }
    }

    /// `m`: opens the status menu on the current status of the bead.
    pub(super) fn open_status_menu(&mut self) {
        let Some((id, status)) = self.selected_status() else {
            return;
        };
        if self.refuse_closed(&id, status) {
            return;
        }
        let index = STATUS_CHOICES
            .iter()
            .position(|(s, _)| *s == status)
            .unwrap_or(0);
        self.overlay = Some(Overlay::StatusMenu { bead: id, index });
    }

    /// `C`: opens the input of the close reason.
    pub(super) fn open_close_reason(&mut self) {
        let Some((id, status)) = self.selected_status() else {
            return;
        };
        if status == BeadStatus::Closed {
            self.flash(Level::Info, format!("{id} is closed already."));
            return;
        }
        self.overlay = Some(Overlay::CloseReason {
            bead: id,
            input: Input::default(),
        });
    }

    /// `o`: reopens the selected bead when it is closed.
    pub(super) fn reopen(&mut self, cmds: &mut Vec<Cmd>) {
        let Some((id, status)) = self.selected_status() else {
            return;
        };
        if status == BeadStatus::Closed {
            self.bead_action(BeadAction::Reopen(id), cmds);
        } else {
            self.flash(
                Level::Info,
                format!("{id} is not closed. Only a closed bead can reopen."),
            );
        }
    }

    pub(super) fn bead_action(&mut self, action: BeadAction, cmds: &mut Vec<Cmd>) {
        self.flash(Level::Info, action.progress_text());
        cmds.push(Cmd::Bead(action));
    }

    /// Reloads the beads after a success. Shows the error after a failure.
    /// After a failed change, the next form of the bead shows the values of
    /// that change again.
    pub(super) fn on_bead_action(
        &mut self,
        action: &BeadAction,
        result: Result<(), String>,
        cmds: &mut Vec<Cmd>,
    ) {
        match result {
            Ok(()) => {
                for id in self.changed_details(action) {
                    if let Some(entry) = self.details.get_mut(&id) {
                        entry.key = None;
                    }
                }
                self.flash(Level::Info, action.done_text());
                cmds.push(Cmd::ReloadBeads);
            }
            Err(mut error) => {
                if let BeadAction::Edit { bead, edit } = action {
                    self.edit_draft = Some((bead.clone(), edit.clone()));
                    error.push_str(&format!(
                        "\n\nPress e on {bead} to open the form again with your values."
                    ));
                }
                self.report_error(action.failed_title(), error);
            }
        }
    }

    /// The beads with a detail that the action changes: the bead, and after
    /// a new parent also the old parent and the new parent. Their lists of
    /// children change.
    fn changed_details(&self, action: &BeadAction) -> Vec<BeadId> {
        let mut ids = vec![action.bead().clone()];
        if let BeadAction::Edit {
            bead,
            edit: BeadEdit {
                parent: Some(new), ..
            },
        } = action
        {
            let tree = self.tree.as_ref();
            let old = tree.and_then(|t| t.bead(bead)).and_then(Bead::parent_id);
            ids.extend(old.cloned());
            ids.extend(new.clone());
        }
        ids
    }

    pub(super) fn on_status_key(
        &mut self,
        bead: BeadId,
        index: usize,
        code: KeyCode,
        cmds: &mut Vec<Cmd>,
    ) -> Option<Overlay> {
        let last = STATUS_CHOICES.len() - 1;
        let chosen = match code {
            KeyCode::Esc | KeyCode::Char('q') => return None,
            KeyCode::Char('j') | KeyCode::Down => {
                let index = (index + 1).min(last);
                return Some(Overlay::StatusMenu { bead, index });
            }
            KeyCode::Char('k') | KeyCode::Up => {
                let index = index.saturating_sub(1);
                return Some(Overlay::StatusMenu { bead, index });
            }
            KeyCode::Enter => STATUS_CHOICES.get(index).map(|(s, _)| *s),
            KeyCode::Char(c) => STATUS_CHOICES
                .iter()
                .find(|(_, key)| *key == c)
                .map(|(s, _)| *s),
            _ => None,
        };
        let Some(status) = chosen else {
            return Some(Overlay::StatusMenu { bead, index });
        };
        let current = self
            .tree
            .as_ref()
            .and_then(|t| t.bead(&bead))
            .map(|b| b.status);
        if current == Some(status) {
            let label = super::status_label(status);
            self.flash(Level::Info, format!("{bead} is {label} already."));
        } else {
            self.bead_action(BeadAction::SetStatus(bead, status), cmds);
        }
        None
    }

    /// The keys of the help. The arrows and the page keys scroll. The other
    /// keys go to the search, and the help scrolls to the first match.
    pub(super) fn on_help_key(
        &mut self,
        scroll: usize,
        mut query: Input,
        key: KeyEvent,
    ) -> Option<Overlay> {
        let max = help::max_scroll(self);
        let page = help::visible_rows(self.screen).saturating_sub(1).max(1);
        let scroll = match key.code {
            KeyCode::Esc | KeyCode::Enter | KeyCode::Char('?') => return None,
            KeyCode::Down => scroll + 1,
            KeyCode::Up => scroll.saturating_sub(1),
            KeyCode::PageDown => scroll + page,
            KeyCode::PageUp => scroll.saturating_sub(page),
            KeyCode::Home => 0,
            KeyCode::End => max,
            _ => match query.handle_event(&Event::Key(key)) {
                Some(change) if change.value => self.scroll_to_match(scroll, query.value()),
                _ => scroll,
            },
        };
        Some(Overlay::Help {
            scroll: scroll.min(max),
            query,
        })
    }

    /// Scrolls the open help to the first row that matches its query.
    pub(super) fn follow_help_match(&mut self) {
        if let Some(Overlay::Help { scroll, query }) = self.overlay.take() {
            let scroll = self
                .scroll_to_match(scroll, query.value())
                .min(help::max_scroll(self));
            self.overlay = Some(Overlay::Help { scroll, query });
        }
    }

    /// The scroll position that shows the first row that matches the query.
    /// A match on the screen keeps the scroll position. The line above the
    /// match stays visible, because it is often the title of the group.
    fn scroll_to_match(&self, scroll: usize, query: &str) -> usize {
        let Some(first) = help::build(self, query).first_match else {
            return scroll;
        };
        let visible = help::visible_rows(self.screen);
        if (scroll..scroll + visible).contains(&first) {
            scroll
        } else {
            first.saturating_sub(1)
        }
    }
}

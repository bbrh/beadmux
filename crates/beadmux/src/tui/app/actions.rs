//! The bead actions (`c`, `m`, `C`, `o`, and the change of `e`), the copy
//! keys (`y`, `Y`), the keys of the status menu, and the keys and the
//! search of the help.
//!
//! While some beads are picked (`space`), `c`, `m`, `C`, `o` and `y` apply
//! to the picked beads and not to the selected bead.

use beadmux_beads::{Bead, BeadId, BeadStatus};
use beadmux_core::usage::Feature;
use crossterm::event::{KeyCode, KeyEvent};
use tui_input::Input;

use super::{
    App, BeadAction, BeadTarget, Cmd, Level, Overlay, STATUS_CHOICES, bead_count, help,
    skipped_text,
};
use crate::tui::{summary, textarea};

/// The message of a change that applies to no picked bead.
fn no_change_text(beads: &BeadTarget, reopen: bool) -> String {
    match beads.skipped() {
        None | Some(0) => "Changed 0 beads. No bead is picked.".to_owned(),
        Some(skipped) => format!("Changed 0 beads. {}", skipped_text(skipped, reopen)),
    }
}

impl App {
    /// The picked beads for a change: the closed beads for a reopen, else
    /// the beads that are not closed. The change skips the other picked
    /// beads.
    fn picks_for_change(&self, reopen: bool) -> BeadTarget {
        self.picks_where(|bead| (bead.status == BeadStatus::Closed) == reopen)
    }

    /// As [`App::picks_for_change`]. When the change skips all picked beads,
    /// this function shows a message and returns `None`.
    fn picked_target(&mut self, reopen: bool) -> Option<BeadTarget> {
        let beads = self.picks_for_change(reopen);
        if beads.ids().is_empty() {
            self.flash(Level::Info, no_change_text(&beads, reopen));
            return None;
        }
        Some(beads)
    }

    /// Reads the target of an open dialog on the picked beads again. The
    /// picked beads can change while the dialog is open. The dialog stays
    /// open also without a bead: else its next key goes to the tree.
    pub(super) fn sync_dialog_picks(&mut self) {
        let Some(mut overlay) = self.overlay.take_if(|overlay| overlay.on_picks()) else {
            return;
        };
        match &mut overlay {
            Overlay::StatusMenu { beads, .. } | Overlay::CloseReason { beads, .. } => {
                *beads = self.picks_for_change(false);
            }
            Overlay::StartForm(form) => {
                form.picked = Some(self.picks_for_start());
                self.sync_scope(form);
            }
            _ => {}
        }
        self.overlay = Some(overlay);
        self.sync_start();
    }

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

    /// `c`: claims the picked beads that are not closed, else the selected
    /// bead.
    pub(super) fn claim(&mut self, cmds: &mut Vec<Cmd>) {
        if self.picked_count() > 0 {
            if let Some(beads) = self.picked_target(false) {
                self.bead_action(BeadAction::Claim(beads), cmds);
            }
            return;
        }
        let Some((id, status)) = self.selected_status() else {
            return;
        };
        if !self.refuse_closed(&id, status) {
            self.bead_action(BeadAction::Claim(id.into()), cmds);
        }
    }

    /// `y`: copies the ids of all picked beads on one line, with one space
    /// between them, in the order of the tree. This is correct input for
    /// `bd close` or `bd show`. Without picked beads, it copies the id of
    /// the selected bead.
    pub(super) fn copy_id(&mut self, cmds: &mut Vec<Cmd>) {
        let picked = self.picked_beads();
        if let [_, _, ..] = picked.as_slice() {
            let ids: Vec<&str> = picked.iter().map(|bead| bead.id.as_str()).collect();
            cmds.push(Cmd::Copy {
                text: ids.join(" "),
                label: format!("the ids of {}", bead_count(ids.len())),
                feature: Feature::BeadCopyId,
            });
            return;
        }
        let Some(bead) = picked.first().copied().or(self.selected_bead()) else {
            return;
        };
        let text = bead.id.as_str().to_owned();
        cmds.push(Cmd::Copy {
            label: text.clone(),
            text,
            feature: Feature::BeadCopyId,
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
                feature: Feature::SessionCopyPath,
            }),
            None => self.flash(
                Level::Error,
                format!("Cannot copy {label}: the path is not valid UTF-8."),
            ),
        }
    }

    /// `m`: opens the status menu on the current status of the bead. For
    /// the picked beads, the menu opens on its first status, because the
    /// beads can have different statuses.
    pub(super) fn open_status_menu(&mut self) {
        if self.picked_count() > 0 {
            if let Some(beads) = self.picked_target(false) {
                self.overlay = Some(Overlay::StatusMenu { beads, index: 0 });
            }
            return;
        }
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
        let beads = id.into();
        self.overlay = Some(Overlay::StatusMenu { beads, index });
    }

    /// `C`: opens the input of the close reason. The one reason applies to
    /// all picked beads that are not closed.
    pub(super) fn open_close_reason(&mut self) {
        let beads = if self.picked_count() > 0 {
            match self.picked_target(false) {
                Some(beads) => beads,
                None => return,
            }
        } else {
            let Some((id, status)) = self.selected_status() else {
                return;
            };
            if status == BeadStatus::Closed {
                self.flash(Level::Info, format!("{id} is closed already."));
                return;
            }
            id.into()
        };
        self.overlay = Some(Overlay::CloseReason {
            beads,
            input: Input::default(),
        });
    }

    /// `o`: reopens the picked beads that are closed, else the selected
    /// bead when it is closed.
    pub(super) fn reopen(&mut self, cmds: &mut Vec<Cmd>) {
        if self.picked_count() > 0 {
            if let Some(beads) = self.picked_target(true) {
                self.bead_action(BeadAction::Reopen(beads), cmds);
            }
            return;
        }
        let Some((id, status)) = self.selected_status() else {
            return;
        };
        if status == BeadStatus::Closed {
            self.bead_action(BeadAction::Reopen(id.into()), cmds);
        } else {
            self.flash(
                Level::Info,
                format!("{id} is not closed. Only a closed bead can reopen."),
            );
        }
    }

    /// Sends the action. All its beads can be gone after a dialog: then this
    /// function only shows a message.
    pub(super) fn bead_action(&mut self, action: BeadAction, cmds: &mut Vec<Cmd>) {
        if let Some(beads) = action.target().filter(|beads| beads.ids().is_empty()) {
            let reopen = matches!(action, BeadAction::Reopen(_));
            self.flash(Level::Info, no_change_text(beads, reopen));
            return;
        }
        self.flash(Level::Info, action.progress_text());
        cmds.push(Cmd::Bead(action));
    }

    /// Reloads the beads after a success. Shows the error after a failure.
    /// After a failed change, the next form of the bead shows the values of
    /// that change again.
    ///
    /// A success of an action on the picked beads empties the picked beads,
    /// but not below an open dialog that applies to them.
    /// A failure keeps them. `bd` can change some of the beads before it
    /// fails, so the beads reload also after the failure.
    pub(super) fn on_bead_action(
        &mut self,
        action: &BeadAction,
        result: Result<(), String>,
        cmds: &mut Vec<Cmd>,
    ) {
        match result {
            Ok(()) => {
                self.used_bead_action(action);
                self.reload_changed(action, cmds);
                if action.is_picked() && !self.overlay.as_ref().is_some_and(Overlay::on_picks) {
                    self.tree_state.clear_picked();
                }
                self.flash(Level::Info, action.done_text());
            }
            Err(mut error) => {
                if let BeadAction::Edit { bead, edit } = action {
                    self.edit_draft = Some((bead.clone(), edit.as_ref().clone()));
                    error.push_str(&format!(
                        "\n\nPress e on {bead} to open the form again with your values."
                    ));
                }
                if action.is_picked() {
                    self.reload_changed(action, cmds);
                    error.push_str(
                        "\n\nSome of the beads can have the change. \
                         The picked beads stay picked.",
                    );
                }
                self.report_error(action.failed_title(), error);
            }
        }
    }

    /// Reloads the beads, and makes the details of the beads of the action
    /// load again.
    fn reload_changed(&mut self, action: &BeadAction, cmds: &mut Vec<Cmd>) {
        for id in self.changed_details(action) {
            if let Some(entry) = self.details.get_mut(&id) {
                entry.key = None;
            }
        }
        cmds.push(Cmd::ReloadBeads);
    }

    /// The beads with a detail that the action changes: all beads of the
    /// action, and after a new parent also the old parent and the new
    /// parent. Their lists of children change.
    fn changed_details(&self, action: &BeadAction) -> Vec<BeadId> {
        let mut ids = action.beads().to_vec();
        if let BeadAction::Edit { bead, edit } = action
            && let Some(new) = &edit.parent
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
        beads: BeadTarget,
        index: usize,
        code: KeyCode,
        cmds: &mut Vec<Cmd>,
    ) -> Option<Overlay> {
        let last = STATUS_CHOICES.len() - 1;
        let chosen = match code {
            KeyCode::Esc | KeyCode::Char('q') => return None,
            KeyCode::Char('j') | KeyCode::Down => {
                let index = (index + 1).min(last);
                return Some(Overlay::StatusMenu { beads, index });
            }
            KeyCode::Char('k') | KeyCode::Up => {
                let index = index.saturating_sub(1);
                return Some(Overlay::StatusMenu { beads, index });
            }
            KeyCode::Enter => STATUS_CHOICES.get(index).map(|(s, _)| *s),
            KeyCode::Char(c) => STATUS_CHOICES
                .iter()
                .find(|(_, key)| *key == c)
                .map(|(s, _)| *s),
            _ => None,
        };
        let Some(status) = chosen else {
            return Some(Overlay::StatusMenu { beads, index });
        };
        // The picked beads can have different statuses, so the status
        // applies to all of them.
        let current = match &beads {
            BeadTarget::One(id) => self.tree.as_ref().and_then(|t| t.bead(id)),
            BeadTarget::Picked { .. } => None,
        };
        match current {
            Some(bead) if bead.status == status => {
                let label = super::status_label(status);
                self.flash(Level::Info, format!("{} is {label} already.", bead.id));
            }
            _ => self.bead_action(BeadAction::SetStatus(beads, status), cmds),
        }
        None
    }

    /// The keys of the help. The arrows and the page keys scroll, and `tab`
    /// shows all keys or only those of each day. The other keys go to the
    /// search, and the help scrolls to the first match.
    pub(super) fn on_help_key(
        &mut self,
        scroll: usize,
        mut query: Input,
        mut all: bool,
        key: KeyEvent,
    ) -> Option<Overlay> {
        let page = help::visible_rows(self.screen).saturating_sub(1).max(1);
        let scroll = match key.code {
            KeyCode::Esc | KeyCode::Enter | KeyCode::Char('?') => return None,
            KeyCode::Down => scroll + 1,
            KeyCode::Up => scroll.saturating_sub(1),
            KeyCode::PageDown => scroll + page,
            KeyCode::PageUp => scroll.saturating_sub(page),
            KeyCode::Home => 0,
            KeyCode::End => usize::MAX,
            KeyCode::Tab => {
                all = !all;
                0
            }
            _ => match textarea::edit(&mut query, key) {
                Some(change) if change.value => self.scroll_to_match(scroll, query.value(), all),
                _ => scroll,
            },
        };
        let max = help::max_scroll(self, query.value(), all);
        Some(Overlay::Help {
            scroll: scroll.min(max),
            query,
            all,
        })
    }

    /// Scrolls the open help to the first row that matches its query.
    pub(super) fn follow_help_match(&mut self) {
        if let Some(Overlay::Help { scroll, query, all }) = self.overlay.take() {
            let scroll = self
                .scroll_to_match(scroll, query.value(), all)
                .min(help::max_scroll(self, query.value(), all));
            self.overlay = Some(Overlay::Help { scroll, query, all });
        }
    }

    /// The scroll position that shows the first row that matches the query.
    /// A match on the screen keeps the scroll position. The line above the
    /// match stays visible, because it is often the title of the group.
    fn scroll_to_match(&self, scroll: usize, query: &str, all: bool) -> usize {
        let Some(first) = help::build(self, query, all).first_match else {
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

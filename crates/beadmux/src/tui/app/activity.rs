//! Focus and tree selection for Activity.

use beadmux_beads::BeadId;
use beadmux_core::activity::Subject;
use crossterm::event::KeyCode;

use super::{App, Level, PROJECT_ID, Panel, owner_of, review_key, review_number};

impl App {
    pub(super) fn on_activity_key(&mut self, key: KeyCode) -> bool {
        if self.activity.change_window(key) {
            return true;
        }
        if !self.activity.focus {
            if key != KeyCode::Enter {
                return false;
            }
            self.show_activity();
            self.highlight_activity(None);
            return true;
        }
        match key {
            KeyCode::Char('j') | KeyCode::Down => self.move_activity(1),
            KeyCode::Char('k') | KeyCode::Up => self.move_activity(-1),
            KeyCode::Enter => self.open_activity_item(),
            KeyCode::Esc => self.end_activity_focus(),
            _ => return false,
        }
        true
    }

    /// Shows the panel in place of the tree when the screen has one panel.
    pub(super) fn show_activity(&mut self) {
        if self.one_panel() {
            self.panel = Panel::Right;
            self.narrow_toggled = false;
        }
    }

    pub(super) fn end_activity_focus(&mut self) {
        self.activity.focus = false;
        if self.one_panel() {
            self.panel = Panel::Tree;
        }
    }

    fn open_activity_item(&mut self) {
        let (owner, session) = match self.activity_subject() {
            Some(Subject::Bead(bead)) => (bead.id.clone(), None),
            Some(Subject::PullRequest { number, bead, .. }) => {
                // A merged pull request can still have a row for its review agents.
                if self.pr_items().iter().any(|pr| pr.number() == number) {
                    (review_key(number), None)
                } else if let Some(id) = bead {
                    (BeadId::from(id), None)
                } else {
                    self.flash(
                        Level::Info,
                        format!("Pull request #{number} has no row or linked bead."),
                    );
                    return;
                }
            }
            Some(Subject::Session(view)) => {
                (owner_of(&view.session), Some(view.session.name.clone()))
            }
            None => return,
        };
        if owner != PROJECT_ID && review_number(&owner).is_none() && !self.show_bead(&owner) {
            return;
        }
        self.end_activity_focus();
        self.select_owner(&owner);
        if let Some(name) = session {
            self.choose_session(owner, name);
        }
    }
}

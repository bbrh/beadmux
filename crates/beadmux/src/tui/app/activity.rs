//! Focus and tree selection for Activity.

use beadmux_beads::BeadId;
use beadmux_core::activity::Subject;
use beadmux_core::usage::Feature;
use crossterm::event::KeyCode;

use super::{App, Level, PROJECT_ID, Panel, review_key, review_number, row_key_of};

impl App {
    pub(super) fn on_activity_key(&mut self, key: KeyCode) -> bool {
        let window = self.activity_window();
        if self.activity.change_window(key) {
            if key == KeyCode::Char('v') {
                self.used(Feature::ActivityView);
            } else if self.activity_window() != window {
                self.used(Feature::ActivityPeriod);
            }
            return true;
        }
        if !self.activity.focus {
            if key != KeyCode::Enter {
                return false;
            }
            self.show_right_panel();
            self.open_activity(None);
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

    pub(super) fn end_activity_focus(&mut self) {
        self.activity.focus = false;
        if self.one_panel() {
            self.panel = Panel::Tree;
        }
    }

    fn open_activity_item(&mut self) {
        let (row_key, session) = match self.activity_subject() {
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
                (row_key_of(&view.session), Some(view.session.name.clone()))
            }
            None => return,
        };
        if row_key != PROJECT_ID && review_number(&row_key).is_none() && !self.show_bead(&row_key) {
            return;
        }
        self.end_activity_focus();
        self.select_row_key(&row_key);
        if let Some(name) = session {
            self.choose_session(row_key, name);
        }
        self.used(Feature::ActivitySelect);
    }
}

//! The key `i` and the keys of the questions (ARCHITECTURE 8.22), and the links
//! to a bead and to an agent session.

use std::sync::Arc;

use beadmux_beads::BeadId;
use beadmux_core::config::PanelView;
use beadmux_core::decisions::{self, Inspection, State};
use beadmux_core::runtime::SessionView;
use beadmux_core::usage::Feature;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::{App, Cmd, Level, Overlay, PROJECT_ID, review_number, row_key_of};
use crate::tui::decisions::{DecisionAction, Inbox, Prompt, PromptKind, asker, mark, max_scroll};
use crate::tui::runs::{Filter, Window};
use crate::tui::textarea;

impl App {
    /// `i`: what waits for the operator in this project. When the selected bead
    /// is a decision record, its question opens.
    pub(super) fn open_inbox(&mut self) {
        let bead = self.selected_bead();
        let record = bead.filter(|bead| decisions::is_record(bead));
        match record.map(|bead| bead.id.clone()) {
            Some(id) => self.overlay = Some(Overlay::Decisions(Box::new(Inbox::of_record(id)))),
            None => {
                let bead = bead.map(|bead| bead.id.to_string());
                self.show_runs(Window::of_filter(bead, Filter::ATTENTION, None));
            }
        }
        self.used(Feature::DecisionsOpen);
    }

    /// Loads the records of the open inbox: at the start, after a change
    /// of a decision record in the bead data, and after `R`.
    pub(super) fn sync_decisions(&mut self, cmds: &mut Vec<Cmd>) {
        if !matches!(self.overlay, Some(Overlay::Decisions(_))) {
            return;
        }
        let now = self.tree.as_ref().map_or(0, |tree| mark(tree.beads()));
        if let Some(Overlay::Decisions(inbox)) = &mut self.overlay
            && inbox.mark != Some(now)
            && !inbox.loading
        {
            inbox.mark = Some(now);
            inbox.loading = true;
            cmds.push(Cmd::LoadDecisions);
        }
    }

    /// The result of a load. An inbox that is closed ignores it.
    pub(super) fn on_decisions_loaded(&mut self, result: Result<Vec<Inspection>, String>) {
        let Some(Overlay::Decisions(inbox)) = &mut self.overlay else {
            return;
        };
        let error = result.as_ref().err().cloned();
        inbox.set(result, self.clock);
        // A reload can make the detail shorter.
        let max = max_scroll(inbox, &self.sessions, self.clock, self.screen);
        inbox.scroll = inbox.scroll.min(max);
        if let Some(error) = error {
            let text = format!("Cannot load the decision records: {error}");
            self.flash(Level::Error, text);
        }
    }

    /// The result of an answer, a deferral or the end of a deferral. The
    /// beads and the inbox load again, because the record and the beads
    /// that it blocks changed.
    pub(super) fn on_decision_done(
        &mut self,
        feature: Feature,
        result: Result<String, String>,
        cmds: &mut Vec<Cmd>,
    ) {
        match result {
            Ok(text) => {
                self.flash(Level::Info, text);
                self.used(feature);
            }
            Err(text) => self.flash(Level::Error, text),
        }
        cmds.push(Cmd::ReloadBeads);
        if let Some(Overlay::Decisions(inbox)) = &mut self.overlay {
            inbox.mark = None;
        }
    }

    /// The keys of the inbox.
    pub(super) fn on_inbox_key(
        &mut self,
        mut inbox: Box<Inbox>,
        key: KeyEvent,
        cmds: &mut Vec<Cmd>,
    ) -> Option<Overlay> {
        if inbox.prompt.is_some() {
            self.on_prompt_key(&mut inbox, key, cmds);
            return Some(Overlay::Decisions(inbox));
        }
        let sessions = Arc::clone(&self.sessions);
        let now = self.clock;
        let picked = {
            let rows = inbox.rows(now);
            inbox.index(&rows).map(|at| rows[at].clone())
        };
        let page = isize::try_from(self.screen.height / 3).unwrap_or(1).max(1);
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        match key.code {
            KeyCode::Char('d') if ctrl => self.scroll_inbox(&mut inbox, page),
            KeyCode::Char('u') if ctrl => self.scroll_inbox(&mut inbox, -page),
            // A different character with Ctrl or Alt is not a key of the
            // inbox: it must not start an answer.
            KeyCode::Char(_) if ctrl || alt => {}
            KeyCode::Esc | KeyCode::Char('q' | 'i') => {
                let window = *inbox.back?;
                self.show_runs(window);
                return self.overlay.take();
            }
            KeyCode::Char('j') | KeyCode::Down => inbox.move_by(now, 1),
            KeyCode::Char('k') | KeyCode::Up => inbox.move_by(now, -1),
            KeyCode::Char('g') | KeyCode::Home => inbox.move_by(now, isize::MIN),
            KeyCode::Char('G') | KeyCode::End => inbox.move_by(now, isize::MAX),
            KeyCode::PageDown => self.scroll_inbox(&mut inbox, page),
            KeyCode::PageUp => self.scroll_inbox(&mut inbox, -page),
            KeyCode::Tab => {
                inbox.all = !inbox.all;
                inbox.scroll = 0;
            }
            KeyCode::Char('R') => {
                inbox.mark = None;
                self.flash(Level::Info, "Reloading the decision records…");
            }
            KeyCode::Enter | KeyCode::Char('s' | 'a' | 'd' | 'u' | 'x' | 't' | '1'..='9') => {
                // No other record gets the key of a record that is gone.
                let Some(picked) = &picked else {
                    return Some(Overlay::Decisions(inbox));
                };
                let is_open = match key.code {
                    KeyCode::Enter => self.open_source(picked),
                    KeyCode::Char('s') => self.open_asker(picked, &sessions),
                    KeyCode::Char(c) => {
                        self.on_answer_key(&mut inbox, picked, c, cmds);
                        false
                    }
                    _ => false,
                };
                if is_open {
                    self.used(Feature::DecisionsSource);
                    return None;
                }
            }
            _ => {}
        }
        Some(Overlay::Decisions(inbox))
    }

    fn scroll_inbox(&mut self, inbox: &mut Inbox, lines: isize) {
        let max = max_scroll(inbox, &self.sessions, self.clock, self.screen);
        inbox.scroll = inbox.scroll.saturating_add_signed(lines).min(max);
    }

    /// The keys that change a record: a digit chooses an option, `a` is a
    /// free text answer, `d` defers, `u` ends the deferral, `x` rejects and
    /// `t` takes over.
    fn on_answer_key(
        &mut self,
        inbox: &mut Inbox,
        inspection: &Inspection,
        key: char,
        cmds: &mut Vec<Cmd>,
    ) {
        let record = &inspection.record;
        let id = record.id.clone();
        let refusal = match record.state() {
            _ if record.data_error.is_some() => Some(format!(
                "bdm cannot read the data of the decision {id}. Close it with bd."
            )),
            State::Answered => Some(format!("The decision {id} has an answer.")),
            State::Closed => Some(format!("The decision {id} is closed.")),
            State::Open | State::Deferred => None,
        };
        if let Some(text) = refusal {
            self.flash(Level::Info, text);
            return;
        }
        let kind = match key {
            'a' => PromptKind::Text,
            'x' => PromptKind::Reject,
            't' => PromptKind::TakeOver,
            'd' if record.state() == State::Deferred => {
                let text = format!("The decision {id} is deferred. u ends the deferral.");
                self.flash(Level::Info, text);
                return;
            }
            'd' => PromptKind::Defer,
            'u' if record.state() == State::Deferred => {
                let action = DecisionAction::Resume { id };
                self.flash(Level::Info, action.start_text());
                cmds.push(Cmd::Decision(action));
                return;
            }
            'u' => {
                self.flash(Level::Info, format!("The decision {id} is not deferred."));
                return;
            }
            digit => {
                let number = digit.to_digit(10).and_then(|n| usize::try_from(n).ok());
                let option = number.and_then(|n| record.data.options.get(n.wrapping_sub(1)));
                match option {
                    Some(option) => PromptKind::Option(option.id.clone()),
                    None => {
                        let text = format!("The decision {id} has no option {digit}.");
                        self.flash(Level::Info, text);
                        return;
                    }
                }
            }
        };
        inbox.prompt = Some(Prompt::new(id, kind));
    }

    /// The keys of the input line: `Enter` sends, `Esc` goes back to the
    /// list.
    fn on_prompt_key(&mut self, inbox: &mut Inbox, key: KeyEvent, cmds: &mut Vec<Cmd>) {
        let Some(prompt) = &mut inbox.prompt else {
            return;
        };
        match key.code {
            KeyCode::Esc => inbox.prompt = None,
            KeyCode::Enter => match prompt.action() {
                Ok(action) => {
                    self.flash(Level::Info, action.start_text());
                    cmds.push(Cmd::Decision(action));
                    inbox.prompt = None;
                }
                Err(text) => self.flash(Level::Warn, text),
            },
            _ => {
                textarea::edit(&mut prompt.input, key);
            }
        }
    }

    /// `Enter`: goes to the target bead of the record, else to its own bead.
    /// Returns true when the window closes.
    fn open_source(&mut self, inspection: &Inspection) -> bool {
        let record = &inspection.record;
        let target = record.data.target.clone();
        self.open_bead(&target.unwrap_or_else(|| record.id.clone()))
    }

    /// `s`: goes to the session that asked. Returns true when the window
    /// closes.
    fn open_asker(&mut self, inspection: &Inspection, sessions: &[SessionView]) -> bool {
        if let Some(view) = asker(&inspection.record, sessions) {
            return self.open_session_link(&view.session.name);
        }
        let text = match &inspection.record.data.session {
            Some(name) => format!("bdm has no session {name} that asked."),
            None => format!("The decision {} names no session.", inspection.record.id),
        };
        self.flash(Level::Info, text);
        false
    }

    /// Selects a bead in the tree and shows its details.
    pub(super) fn open_bead(&mut self, id: &BeadId) -> bool {
        if !self.show_bead(id) {
            return false;
        }
        self.select_row_key(id);
        self.view = PanelView::Details;
        self.show_right_panel();
        true
    }

    /// Selects an agent session in the tree and shows its Agent view. The
    /// keys stay with bdm: the operator starts the live focus or attaches.
    pub(super) fn open_session_link(&mut self, name: &str) -> bool {
        let Some(view) = self.sessions.iter().find(|s| s.session.name == name) else {
            self.flash(Level::Info, format!("bdm has no session {name}."));
            return false;
        };
        let (row_key, name) = (row_key_of(&view.session), view.session.name.clone());
        if row_key != PROJECT_ID && review_number(&row_key).is_none() && !self.show_bead(&row_key) {
            return false;
        }
        self.select_row_key(&row_key);
        self.choose_session(row_key, name);
        self.show_agent();
        true
    }
}

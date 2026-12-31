//! The hooks of the voyages ([`crate::tui::voyages`]) in the application: the
//! key `W`, the keys of the open window and the messages of the executor.

use beadmux_core::course::Fact;
use beadmux_core::decisions::clean_line;
use beadmux_core::usage::Feature;
use crossterm::event::KeyEvent;

use super::{App, Cmd, Level, Overlay};
use crate::cli::course::Control;
use crate::tui::course;
use crate::tui::decisions::{Inbox, RowKey};
use crate::tui::view::voyages::{max_scroll, visible};
use crate::tui::voyages::{Effect, Event, Request, Window};

impl App {
    /// `W`: opens the voyages. With `id`, it shows that voyage. It sends no
    /// command.
    pub(super) fn open_voyages(&mut self, id: Option<&str>) {
        let mut window = Window {
            selected: id.map(str::to_owned),
            detail: id.is_some(),
            ..Window::default()
        };
        if let Some(Ok(fleet)) = &self.voyages {
            if id.is_none()
                && let Some(bead) = self.selected_bead()
            {
                let rows = crate::tui::voyages::ordered(fleet);
                let own = rows
                    .iter()
                    .find(|(_, status)| status.issue.as_deref() == Some(bead.id.as_str()));
                window.selected = own.map(|(_, status)| status.id.clone());
            }
            window.sync(fleet);
        }
        self.overlay = Some(Overlay::Voyages(Box::new(window)));
    }

    pub(super) fn on_voyages_key(
        &mut self,
        mut window: Box<Window>,
        key: KeyEvent,
        cmds: &mut Vec<Cmd>,
    ) -> Option<Overlay> {
        let max = max_scroll(self, &window, self.screen);
        let page = visible(self.screen).saturating_sub(1).max(1);
        let fleet = self.voyages.as_ref().and_then(|found| found.as_ref().ok());
        let effect = window.on_key(key, fleet, max, page);
        let id = window.selected.clone();
        match effect {
            None => {}
            Some(Effect::Close) => return None,
            Some(Effect::Say(level, text)) => self.flash(level, clean_line(&text)),
            Some(Effect::Send(control)) => {
                if let Some(reason) = self.tmux.as_ref().err() {
                    let text = format!("Cannot do it: {reason}");
                    self.flash(Level::Error, text);
                } else if let Some(id) = id {
                    window.busy = Some(id.clone());
                    cmds.push(Cmd::Voyage(Request { id, control }));
                }
            }
            Some(Effect::Session(name)) => {
                if self.open_session_link(&name) {
                    return None;
                }
            }
            Some(Effect::Inbox(record)) => {
                let inbox = Inbox {
                    selected: Some(RowKey::Record(record)),
                    // A closed record is only in the list of all records.
                    all: true,
                    ..Inbox::default()
                };
                self.used(Feature::DecisionsOpen);
                return Some(Overlay::Decisions(Box::new(inbox)));
            }
            Some(Effect::Edit) => return self.edit_voyage(window),
            Some(Effect::Copy { text, label }) => cmds.push(Cmd::Copy {
                text,
                label: label.to_owned(),
                feature: Feature::ScreenCopyText,
            }),
        }
        Some(Overlay::Voyages(window))
    }

    /// `e`: the editor of the remaining steps.
    fn edit_voyage(&mut self, window: Box<Window>) -> Option<Overlay> {
        let fleet = self.voyages.as_ref().and_then(|found| found.as_ref().ok());
        let voyages = fleet.map(|fleet| fleet.voyages.as_slice());
        let selected = window.selected.as_ref();
        let voyage = voyages
            .unwrap_or_default()
            .iter()
            .find(|voyage| Some(&voyage.start.id) == selected);
        let (Some(voyage), Some(machine)) = (voyage, &self.machine) else {
            let text = "Cannot read the agent definitions. Run bdm doctor.";
            self.flash(Level::Error, text);
            return Some(Overlay::Voyages(window));
        };
        let facts = &voyage.progress.facts;
        let issue = match (facts.get(&Fact::Bead), facts.get(&Fact::LinearIssue)) {
            (Some(bead), _) => self.find_issue(bead).unwrap_or(course::Issue::Bead {
                id: bead.clone(),
                title: String::new(),
                state: course::BeadState::Gone,
            }),
            (None, Some(key)) => course::Issue::Linear(key.clone()),
            (None, None) => course::Issue::None,
        };
        self.course_windows += 1;
        let editor = course::Window::revise(self.course_windows, voyage.clone(), issue, machine);
        Some(Overlay::Course(Box::new(editor)))
    }

    pub(super) fn on_voyages(&mut self, event: Event) {
        match event {
            Event::Fleet(found) => {
                self.voyages = Some(found);
                self.sync_voyages();
            }
            Event::Done { id, result } => {
                let mut done = false;
                match &mut self.overlay {
                    Some(Overlay::Voyages(window)) if window.busy.as_ref() == Some(&id) => {
                        window.busy = None;
                    }
                    Some(Overlay::Course(window)) => {
                        let is_own = |r: &course::Revision| r.voyage.start.id == id;
                        if window.revision.as_deref().is_some_and(is_own) {
                            window.on_start_failed();
                            done = result.is_ok();
                        }
                    }
                    _ => {}
                }
                if done {
                    self.open_voyages(Some(&id));
                }
                match result {
                    Ok(text) => self.flash(Level::Info, clean_line(&text)),
                    Err(error) => self.flash(Level::Error, clean_line(&error)),
                }
            }
        }
    }

    /// Gives an open window the present voyages.
    fn sync_voyages(&mut self) {
        let Some(Ok(fleet)) = &self.voyages else {
            return;
        };
        let message = match &mut self.overlay {
            Some(Overlay::Voyages(window)) => window.sync(fleet),
            Some(Overlay::Course(window)) => {
                let id = window.revision.as_ref().map(|r| r.voyage.start.id.clone());
                let voyage = fleet
                    .voyages
                    .iter()
                    .find(|v| Some(&v.start.id) == id.as_ref());
                if let (Some(voyage), Some(machine)) = (voyage, &self.machine) {
                    window.follow(voyage, machine);
                }
                None
            }
            _ => None,
        };
        if let Some(text) = message {
            self.flash(Level::Warn, text);
        }
    }
}

/// The message after a command.
pub fn done_text(control: &Control, voyage: &beadmux_core::course::runner::Voyage) -> String {
    let (id, status) = (&voyage.start.id, voyage.status());
    match control {
        Control::Pause { .. } => format!("{id} starts no new action."),
        Control::Resume => format!("{id} continues at {}.", status.navpoint),
        Control::Retry { .. } => format!("{id} runs {} again.", status.navpoint),
        Control::Answer(decided) => format!("Answered {id}: {}.", decided.choice.label()),
        Control::TakeOver { .. } => {
            let branch = voyage.progress.branch.as_deref().unwrap_or("no branch yet");
            format!("You have the remaining work of {id}. Branch: {branch}.")
        }
        Control::Revise(..) => format!("{id} has its new steps. Press r to resume it."),
    }
}

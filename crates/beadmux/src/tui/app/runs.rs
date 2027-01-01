//! The hooks of the runs ([`crate::tui::runs`]) in the application: the key
//! `W`, the keys of the open window and the messages of the executor.

use beadmux_core::course::Fact;
use beadmux_core::decisions::clean_line;
use beadmux_core::usage::Feature;
use crossterm::event::KeyEvent;

use super::{App, Cmd, Level, Overlay, Panel};
use crate::cli::course::Control;
use crate::tui::course;
use crate::tui::decisions::{Inbox, RowKey};
use crate::tui::runs::{Effect, Event, Request, Window};
use crate::tui::view::runs::{max_scroll, visible};

impl App {
    /// `W`: opens the runs of the selected bead, else those of the project.
    /// With `id`, it shows that run. It sends no command.
    pub(super) fn open_runs(&mut self, id: Option<&str>) {
        let bead = self.selected_bead().map(|bead| bead.id.to_string());
        let mut window = match id {
            Some(id) => Window::of_run(bead, id),
            None => Window::new(bead),
        };
        if let Some(found) = &self.runs {
            window.sync(found);
        }
        self.overlay = Some(Overlay::Runs(Box::new(window)));
    }

    pub(super) fn on_runs_key(
        &mut self,
        mut window: Box<Window>,
        key: KeyEvent,
        cmds: &mut Vec<Cmd>,
    ) -> Option<Overlay> {
        let max = max_scroll(self, &window, self.screen);
        let page = visible(self.screen).saturating_sub(1).max(1);
        let effect = window.on_key(key, self.runs.as_ref(), max, page);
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
            Some(Effect::Queue(bead)) => {
                self.open_queue();
                let entries = &self.queue.record.entries;
                if entries.iter().any(|entry| entry.bead == bead) {
                    self.queue.cursor.selected = Some(bead);
                }
                return None;
            }
            Some(Effect::Delegate) => {
                self.open_delegate(cmds);
                // Without the window, a message tells the reason.
                if let Some(overlay) = self.overlay.take() {
                    return Some(overlay);
                }
            }
            Some(Effect::Bead(bead)) => {
                if self.show_bead(&bead) {
                    self.select_row_key(&bead);
                    self.panel = Panel::Tree;
                    return None;
                }
            }
            Some(Effect::Edit) => return self.edit_voyage(window),
            Some(Effect::Copy { text, label }) => cmds.push(Cmd::Copy {
                text,
                label: label.to_owned(),
                feature: Feature::ScreenCopyText,
            }),
        }
        Some(Overlay::Runs(window))
    }

    /// `e`: the editor of the remaining steps.
    fn edit_voyage(&mut self, window: Box<Window>) -> Option<Overlay> {
        let found = self.runs.as_ref();
        let selected = window.selected.as_deref();
        let voyage = found.and_then(|found| found.voyage(selected?));
        let (Some(voyage), Some(machine)) = (voyage, &self.machine) else {
            let text = "Cannot read the agent definitions. Run bdm doctor.";
            self.flash(Level::Error, text);
            return Some(Overlay::Runs(window));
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

    pub(super) fn on_runs(&mut self, event: Event) {
        match event {
            Event::Found(found) => {
                self.runs = Some(found);
                self.sync_runs();
            }
            Event::Done { id, result } => {
                let mut done = false;
                match &mut self.overlay {
                    Some(Overlay::Runs(window)) if window.busy.as_ref() == Some(&id) => {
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
                    self.open_runs(Some(&id));
                }
                match result {
                    Ok(text) => self.flash(Level::Info, clean_line(&text)),
                    Err(error) => self.flash(Level::Error, clean_line(&error)),
                }
            }
        }
    }

    /// Gives an open window the present runs.
    fn sync_runs(&mut self) {
        let Some(found) = &self.runs else {
            return;
        };
        let message = match &mut self.overlay {
            Some(Overlay::Runs(window)) => window.sync(found),
            Some(Overlay::Course(window)) => {
                let revision = window.revision.as_ref();
                let voyage = revision.and_then(|r| found.voyage(&r.voyage.start.id));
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
        Control::Resume { .. } => format!("{id} continues at {}.", status.navpoint),
        Control::Retry { .. } => format!("{id} runs {} again.", status.navpoint),
        Control::Answer(decided) => format!("Answered {id}: {}.", decided.choice.label()),
        Control::TakeOver { .. } => {
            let branch = voyage.progress.branch.as_deref().unwrap_or("no branch yet");
            format!("You have the remaining work of {id}. Branch: {branch}.")
        }
        Control::Revise(..) => format!("{id} has its new steps. Press r to resume it."),
    }
}

//! The queue (ARCHITECTURE 8.30) in the application: the key `Q`, the Queue row
//! and the changes that the runs ask for.

use beadmux_beads::{Bead, BeadId};
use beadmux_core::decisions::clean_line;
use beadmux_core::queue::QueueEntry;
use beadmux_core::usage::Feature;
use crossterm::event::KeyCode;

use super::{App, Cmd, Level, Overlay, ProjectRow};
use crate::tui::layout;
use crate::tui::queue::{Change, Event, QueueField, QueueForm, Request, Target};
use crate::tui::runs::{Filter, Window};
use crate::tui::view::queue::scrolled;

impl App {
    pub fn queue_selected(&self) -> bool {
        self.project_row() == Some(ProjectRow::Queue)
    }

    /// The bead that `+` adds when no bead is picked: the bead that the tree
    /// selected last, while the tree has it.
    pub fn queue_bead(&self) -> Option<&Bead> {
        self.tree.as_ref()?.bead(self.queue.bead.as_ref()?)
    }

    /// `Q`, and `Enter` on the Queue row: the queued runs of the project. When
    /// the selected bead is in the queue, its entry is selected.
    pub(super) fn open_queue(&mut self) {
        let bead = self.selected_bead().map(|bead| bead.id.to_string());
        let mut entries = self.queue.record.entries.iter();
        let entry = entries.find(|entry| Some(&entry.bead) == bead.as_ref());
        let window = Window::of_filter(bead, Filter::QUEUED, entry.map(QueueEntry::run));
        self.show_runs(window);
        self.used(Feature::QueueList);
    }

    /// Remembers the selected bead for `+`, and counts the agent slots only
    /// while the queue is on the screen.
    pub(super) fn sync_queue(&mut self, cmds: &mut Vec<Cmd>) {
        if let Some(id) = self.selected_bead().map(|bead| bead.id.clone()) {
            self.queue.bead = Some(id);
        }
        let is_shown = match &self.overlay {
            Some(Overlay::Runs(window)) => window.filter == Filter::QUEUED && !window.detail,
            _ => self.queue_selected() && self.right_visible(),
        };
        if is_shown && layout::fits(self.screen) && self.queue.takes_room(self.clock) {
            cmds.push(Cmd::Queue(Request::LoadRoom));
        }
    }

    /// A message from the executor.
    pub(super) fn on_queue(&mut self, event: Event) {
        let record = match event {
            Event::Room(room) => return self.queue.set_room(room),
            Event::Record(record) => record,
            Event::Done { outcome, record } => {
                self.queue.changing = false;
                self.flash(outcome.level, outcome.text);
                if let Some(feature) = outcome.used {
                    self.used(feature);
                }
                record
            }
        };
        self.queue.set_record(record);
    }

    /// Moves the entry of the run `run` one place down or up.
    pub(super) fn move_entry(&mut self, run: &str, down: bool, cmds: &mut Vec<Cmd>) {
        let entries = &self.queue.record.entries;
        let Some(index) = entries.iter().position(|entry| entry.run() == run) else {
            self.flash(Level::Info, "The queue does not have this entry now.");
            return;
        };
        // The position of a command is from 1.
        let position = if down { index + 2 } else { index };
        if position == 0 || position > entries.len() {
            return;
        }
        let target = Target::from(&entries[index]);
        self.change_queue(Change::Move { target, position }, cmds);
    }

    pub(super) fn change_queue(&mut self, change: Change, cmds: &mut Vec<Cmd>) {
        if self.queue.changing {
            let text = "The last change of the queue still runs. Press the key again.";
            self.flash(Level::Info, text);
            return;
        }
        self.queue.changing = true;
        cmds.push(Cmd::Queue(Request::Change(change)));
    }

    /// The form of an approval. It starts at the agent of the entry, also when
    /// no definition has this id.
    pub(super) fn approve_form(&self, entry: QueueEntry) -> QueueForm {
        let id = &BeadId::from(entry.bead.as_str());
        let agent = entry.agent.clone();
        let bead = self.tree.as_ref().and_then(|tree| tree.bead(id));
        let values = match bead {
            Some(bead) => self.start_values(bead, None),
            None => Err(format!("the tree has no bead {id}")),
        };
        let agents = self.agents.iter();
        let mut form = QueueForm {
            field: QueueField::Promote,
            entry: Box::new(entry),
            title: bead.map(|bead| bead.title.clone()).unwrap_or_default(),
            agents: agents.map(|a| (a.id.clone(), a.name.clone())).collect(),
            agent: 0,
            values,
            promote: false,
            scroll: None,
        };
        if let Some(agent) = agent {
            let found = form.agents.iter().position(|(id, _)| *id == agent);
            form.agent = 1 + found.unwrap_or_else(|| {
                let name = format!("{} (not known)", clean_line(&agent));
                form.agents.push((agent, name));
                form.agents.len() - 1
            });
        }
        form
    }

    /// The keys of the form that change its choices, as in the start window.
    pub(super) fn on_approve_form_key(&self, form: &mut QueueForm, key: KeyCode) {
        match key {
            KeyCode::Tab | KeyCode::BackTab | KeyCode::Down | KeyCode::Up => form.next_field(),
            KeyCode::Right | KeyCode::Char('l' | 'j' | ' ') => form.change(true),
            KeyCode::Left | KeyCode::Char('h' | 'k') => form.change(false),
            KeyCode::PageUp | KeyCode::PageDown => {
                let down = key == KeyCode::PageDown;
                form.scroll = Some(scrolled(form, self.screen, down));
            }
            _ => {}
        }
    }
}

//! The keys of the queue window (`Q`, ARCHITECTURE 8.30).

use beadmux_beads::BeadId;
use beadmux_core::decisions::clean_line;
use beadmux_core::queue::{QueueEntry, check_bead};
use beadmux_core::usage::Feature;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::{App, Cmd, Level, Overlay};
use crate::tui::queue::{
    Add, Change, Event, FormKind, QueueField, QueueForm, QueueWindow, Request, live_session,
};
use crate::tui::view;

impl App {
    /// `Q`: opens the queue window. When the selected bead is in the queue,
    /// the window selects its entry.
    pub(super) fn open_queue(&mut self) {
        let mut window = QueueWindow::default();
        if let Some(bead) = self.selected_bead() {
            window.selected = Some(bead.id.to_string());
        }
        let entries = &self.queue.record.entries;
        window.select(entries, window.index(entries).unwrap_or(0));
        self.overlay = Some(Overlay::Queue(Box::new(window)));
        self.used(Feature::QueueList);
    }

    /// Counts the agent slots while the window is open.
    pub(super) fn sync_queue(&mut self, cmds: &mut Vec<Cmd>) {
        if matches!(self.overlay, Some(Overlay::Queue(_))) && self.queue.takes_room(self.clock) {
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
        let entries = &self.queue.record.entries;
        if let Some(Overlay::Queue(window)) = &mut self.overlay {
            window.select(entries, window.index(entries).unwrap_or(0));
            let is_gone = |bead: &String| entries.iter().all(|entry| entry.bead != *bead);
            window.removing.take_if(|bead| is_gone(bead));
        }
    }

    /// The keys of the window.
    pub(super) fn on_queue_key(
        &mut self,
        mut window: Box<QueueWindow>,
        key: KeyEvent,
        cmds: &mut Vec<Cmd>,
    ) -> Option<Overlay> {
        if let Some(form) = window.form.take() {
            window.form = self.on_queue_form_key(form, key.code, cmds);
            return Some(Overlay::Queue(window));
        }
        if let Some(bead) = window.removing.take() {
            match key.code {
                KeyCode::Char('y' | 'Y') | KeyCode::Enter => {
                    self.change_queue(Change::Remove(bead), cmds);
                }
                KeyCode::Char('n' | 'N' | 'q') | KeyCode::Esc => {}
                _ => window.removing = Some(bead),
            }
            return Some(Overlay::Queue(window));
        }
        let other = KeyModifiers::CONTROL | KeyModifiers::ALT;
        if matches!(key.code, KeyCode::Char(_)) && key.modifiers.intersects(other) {
            return Some(Overlay::Queue(window));
        }
        let entries = &self.queue.record.entries;
        let index = window.index(entries);
        let entry = index.and_then(|index| entries.get(index)).cloned();
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let at = index.unwrap_or(0);
        match key.code {
            KeyCode::Esc | KeyCode::Char('q' | 'Q') => return None,
            KeyCode::Char('J') => self.move_entry(at, true, cmds),
            KeyCode::Char('K') => self.move_entry(at, false, cmds),
            KeyCode::Down if shift => self.move_entry(at, true, cmds),
            KeyCode::Up if shift => self.move_entry(at, false, cmds),
            KeyCode::Char('j') | KeyCode::Down => window.select(entries, at + 1),
            KeyCode::Char('k') | KeyCode::Up => window.select(entries, at.saturating_sub(1)),
            KeyCode::Char('g') | KeyCode::Home => window.select(entries, 0),
            KeyCode::Char('G') | KeyCode::End => window.select(entries, usize::MAX),
            KeyCode::Char('+') => window.form = self.add_form(),
            KeyCode::Char('p') => {
                let paused = !self.queue.record.paused;
                self.change_queue(Change::SetPaused(paused), cmds);
            }
            KeyCode::Char('R') => {
                self.queue.reload_room();
                self.flash(Level::Info, "Counting the agent slots…");
            }
            KeyCode::Char('a' | 'x') | KeyCode::Enter => {
                let Some(entry) = entry else {
                    self.flash(Level::Info, "The queue is empty.");
                    return Some(Overlay::Queue(window));
                };
                match key.code {
                    KeyCode::Char('x') => window.removing = Some(entry.bead),
                    KeyCode::Enter => {
                        if self.open_bead(&BeadId::from(entry.bead.as_str())) {
                            self.used(Feature::QueueSource);
                            return None;
                        }
                    }
                    _ if entry.approved_at.is_some() => {
                        let text = format!("The entry of {} is approved.", entry.bead);
                        self.flash(Level::Info, text);
                    }
                    _ => {
                        let id = BeadId::from(entry.bead.as_str());
                        window.form = Some(self.approve_form(entry, &id));
                    }
                }
            }
            _ => {}
        }
        Some(Overlay::Queue(window))
    }

    /// Moves the entry at `index` one place down or up.
    fn move_entry(&mut self, index: usize, down: bool, cmds: &mut Vec<Cmd>) {
        let entries = &self.queue.record.entries;
        // The position of a command is from 1.
        let position = if down { index + 2 } else { index };
        if position == 0 || position > entries.len() {
            return;
        }
        let bead = entries[index].bead.clone();
        self.change_queue(Change::Move { bead, position }, cmds);
    }

    fn change_queue(&mut self, change: Change, cmds: &mut Vec<Cmd>) {
        if self.queue.changing {
            let text = "The last change of the queue still runs. Press the key again.";
            self.flash(Level::Info, text);
            return;
        }
        self.queue.changing = true;
        cmds.push(Cmd::Queue(Request::Change(change)));
    }

    /// `+`: the form for the picked beads, else for the selected bead. A
    /// picked bead that the queue refuses is skipped.
    fn add_form(&mut self) -> Option<QueueForm> {
        let picked = self.picked_count() > 0;
        let beads = if picked {
            self.picked_beads()
        } else {
            self.selected_bead().into_iter().collect()
        };
        if beads.is_empty() {
            let text = "Select a bead in the tree, or pick beads with space.";
            self.flash(Level::Info, text);
            return None;
        }
        let (mut ids, mut refused) = (Vec::new(), Vec::new());
        for bead in beads {
            let id = bead.id.as_str();
            let check = self.queue.record.check_new(id);
            match check.and_then(|()| check_bead(id, Some(bead), live_session(self, id))) {
                Ok(()) => ids.push(bead.id.clone()),
                Err(error) => refused.push(error.to_string()),
            }
        }
        if !refused.is_empty() {
            let level = if ids.is_empty() {
                Level::Error
            } else {
                Level::Warn
            };
            self.flash(level, format!("Not added: {}.", refused.join("; ")));
        }
        if ids.is_empty() {
            return None;
        }
        let first = ids.remove(0);
        let kind = FormKind::Add {
            done: Vec::new(),
            next: ids,
            picked,
        };
        Some(self.queue_form(kind, &first, 0))
    }

    /// The form of an approval. It starts at the agent of the entry, also when
    /// no definition has this id.
    fn approve_form(&self, entry: QueueEntry, id: &BeadId) -> QueueForm {
        let agent = entry.agent.clone();
        let mut form = self.queue_form(FormKind::Approve(Box::new(entry)), id, 0);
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

    fn queue_form(&self, kind: FormKind, id: &BeadId, agent: usize) -> QueueForm {
        let bead = self.tree.as_ref().and_then(|tree| tree.bead(id));
        let values = match bead {
            Some(bead) => self.start_values(bead, None),
            None => Err(format!("the tree has no bead {id}")),
        };
        let agents = self.agents.iter();
        QueueForm {
            field: match kind {
                FormKind::Add { .. } => QueueField::Agent,
                FormKind::Approve(_) => QueueField::Promote,
            },
            kind,
            bead: id.to_string(),
            title: bead.map(|bead| bead.title.clone()).unwrap_or_default(),
            agents: agents.map(|a| (a.id.clone(), a.name.clone())).collect(),
            agent,
            values,
            promote: false,
            scroll: None,
        }
    }

    /// The keys of the form, as in the start window. `Enter` goes to the next
    /// picked bead, or starts the change. `Esc` changes nothing.
    fn on_queue_form_key(
        &mut self,
        mut form: QueueForm,
        key: KeyCode,
        cmds: &mut Vec<Cmd>,
    ) -> Option<QueueForm> {
        match key {
            KeyCode::Esc | KeyCode::Char('q') => return None,
            KeyCode::Tab | KeyCode::BackTab | KeyCode::Down | KeyCode::Up => form.next_field(),
            KeyCode::Right | KeyCode::Char('l' | 'j' | ' ') => form.change(true),
            KeyCode::Left | KeyCode::Char('h' | 'k') => form.change(false),
            KeyCode::PageUp | KeyCode::PageDown => {
                let down = key == KeyCode::PageDown;
                form.scroll = Some(view::queue::scrolled(&form, self.screen, down));
            }
            KeyCode::Enter if self.queue.changing => {
                let text = "The last change of the queue still runs. Press the key again.";
                self.flash(Level::Info, text);
            }
            KeyCode::Enter => return self.submit_queue_form(form, cmds),
            _ => {}
        }
        Some(form)
    }

    fn submit_queue_form(&mut self, form: QueueForm, cmds: &mut Vec<Cmd>) -> Option<QueueForm> {
        let (confirmed, agent) = (form.confirmed(), form.agent_id());
        match form.kind {
            FormKind::Approve(seen) => {
                let change = Change::Approve {
                    seen,
                    agent,
                    confirmed,
                };
                self.change_queue(change, cmds);
                None
            }
            FormKind::Add {
                mut done,
                mut next,
                picked,
            } => {
                done.push(Add {
                    bead: form.bead,
                    agent,
                    confirmed,
                });
                if next.is_empty() {
                    if picked {
                        self.tree_state.clear_picked();
                    }
                    self.change_queue(Change::Add(done), cmds);
                    return None;
                }
                let id = next.remove(0);
                let kind = FormKind::Add { done, next, picked };
                // The next bead starts with the same agent.
                Some(self.queue_form(kind, &id, form.agent))
            }
        }
    }
}

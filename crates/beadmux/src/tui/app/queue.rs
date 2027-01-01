//! The focus and the keys of the Queue panel (ARCHITECTURE 8.30).

use beadmux_beads::{Bead, BeadId};
use beadmux_core::decisions::clean_line;
use beadmux_core::queue::{QueueEntry, check_bead};
use beadmux_core::usage::Feature;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::{App, Cmd, Level, Overlay, ProjectRow};
use crate::tui::layout::{self, Panel};
use crate::tui::queue::{
    Add, Back, Change, Event, FormKind, QueueField, QueueForm, Request, Target, live_session,
};
use crate::tui::view::queue::{PanelRows, scrolled};

impl App {
    pub fn queue_selected(&self) -> bool {
        self.project_row() == Some(ProjectRow::Queue)
    }

    /// The bead that `+` adds when no bead is picked: the bead that the tree
    /// selected last, while the tree has it.
    pub fn queue_bead(&self) -> Option<&Bead> {
        self.tree.as_ref()?.bead(self.queue.bead.as_ref()?)
    }

    /// `Q`: selects the Queue row and gives the focus to the panel. When the
    /// selected bead is in the queue, the panel selects its entry.
    pub(super) fn open_queue(&mut self) {
        let bead = self.selected_bead().map(|bead| bead.id.to_string());
        if let Some(bead) = bead
            && self.queue.record.entries.iter().any(|e| e.bead == bead)
        {
            self.queue.cursor.selected = Some(bead);
        }
        if !self.queue_selected() {
            self.queue.back = Some(Back {
                row: self.project_row,
                sub_row: self.sub_row.clone(),
                panel: if self.one_panel() {
                    self.panel
                } else {
                    Panel::Tree
                },
            });
            self.select_queue();
        }
        self.show_right_panel();
        self.focus_queue(None);
    }

    /// `Enter` on the row, or a click on the row `click` of the screen: gives
    /// the focus to the panel. `Esc` then keeps the Queue row selected.
    pub(super) fn open_queue_panel(&mut self, click: Option<u16>) {
        if !self.queue.focus {
            self.queue.back = None;
        }
        self.focus_queue(click);
    }

    /// Gives the focus to the panel. A click on a line of an entry selects
    /// the entry, with the lines that were on the screen before the click.
    pub(super) fn highlight_queue(&mut self, click: Option<u16>) {
        let Some(area) = self.areas().right else {
            return;
        };
        let hit = click.and_then(|y| PanelRows::new(self, area).entry_at(y));
        let state = &mut self.queue;
        let entries = &state.record.entries;
        let index = hit.or(state.cursor.index(entries)).unwrap_or(0);
        state.cursor.select(entries, index);
        state.focus = true;
    }

    /// Moves the selected entry by `delta` entries.
    pub(super) fn move_queue(&mut self, delta: isize) {
        let state = &mut self.queue;
        let entries = &state.record.entries;
        let index = state.cursor.index(entries).unwrap_or(0);
        let next = index.saturating_add_signed(delta);
        state.cursor.select(entries, next);
    }

    /// `Esc`, `Q` or the exit key in the focus: the keys go to the tree again.
    /// After `Q`, the row before `Q` is selected again.
    pub(super) fn end_queue_focus(&mut self) {
        self.queue.focus = false;
        let back = self.queue.back.take();
        if self.one_panel() {
            self.panel = back.as_ref().map_or(Panel::Tree, |back| back.panel);
        }
        if let Some(back) = back {
            self.project_row = back.row;
            self.select_sub(back.sub_row);
        }
    }

    /// Remembers the selected bead for `+`. Ends the focus when the panel is
    /// not on the screen, and counts the agent slots only while it is.
    pub(super) fn sync_queue(&mut self, cmds: &mut Vec<Cmd>) {
        if let Some(id) = self.selected_bead().map(|bead| bead.id.clone()) {
            self.queue.bead = Some(id);
        }
        let selected = self.queue_selected();
        if !selected {
            self.queue.back = None;
        }
        if !selected || !self.right_visible() {
            self.queue.focus = false;
            return;
        }
        if layout::fits(self.screen) && self.queue.takes_room(self.clock) {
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
        let state = &mut self.queue;
        let entries = &state.record.entries;
        if state.focus {
            let index = state.cursor.index(entries).unwrap_or(0);
            state.cursor.select(entries, index);
        }
        self.overlay.take_if(|overlay| match overlay {
            Overlay::QueueRemove(target) => entries.iter().all(|entry| entry.run() != target.run),
            _ => false,
        });
    }

    /// A key on the Queue row. Returns false for a key that the panel does
    /// not use.
    pub(super) fn on_queue_key(&mut self, key: KeyEvent, cmds: &mut Vec<Cmd>) -> bool {
        if !self.queue.focus {
            if key.code != KeyCode::Enter {
                return false;
            }
            self.show_right_panel();
            self.open_queue_panel(None);
            return true;
        }
        if matches!(key.code, KeyCode::Char(_)) && key.modifiers.contains(KeyModifiers::ALT) {
            return true;
        }
        let entries = &self.queue.record.entries;
        let index = self.queue.cursor.index(entries);
        let entry = index.and_then(|index| entries.get(index)).cloned();
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let at = index.unwrap_or(0);
        match key.code {
            KeyCode::Esc | KeyCode::Char('Q') => self.end_queue_focus(),
            KeyCode::Char('J') => self.move_entry(at, true, cmds),
            KeyCode::Char('K') => self.move_entry(at, false, cmds),
            KeyCode::Down if shift => self.move_entry(at, true, cmds),
            KeyCode::Up if shift => self.move_entry(at, false, cmds),
            KeyCode::Char('j') | KeyCode::Down => self.move_queue(1),
            KeyCode::Char('k') | KeyCode::Up => self.move_queue(-1),
            KeyCode::Char('g') | KeyCode::Home => self.move_queue(isize::MIN),
            KeyCode::Char('G') | KeyCode::End => self.move_queue(isize::MAX),
            KeyCode::Char('+') => {
                let form = self.add_form();
                self.overlay = form.map(|form| Overlay::QueueForm(Box::new(form)));
            }
            KeyCode::Char('p') => {
                let paused = !self.queue.record.paused;
                self.change_queue(Change::SetPaused(paused), cmds);
            }
            KeyCode::Char('P') => match entry {
                Some(entry) => {
                    let change = Change::SetRunPaused(Target::from(&entry), !entry.paused);
                    self.change_queue(change, cmds);
                }
                None => self.flash(Level::Info, "The queue is empty."),
            },
            KeyCode::Char('R') => {
                self.queue.reload_room();
                self.flash(Level::Info, "Counting the agent slots…");
            }
            KeyCode::Char('a' | 'x') | KeyCode::Enter => match entry {
                Some(entry) => self.on_entry_key(key.code, entry),
                None => self.flash(Level::Info, "The queue is empty."),
            },
            _ => return false,
        }
        true
    }

    /// `a`, `x` or `Enter` on `entry`.
    fn on_entry_key(&mut self, key: KeyCode, entry: QueueEntry) {
        let id = BeadId::from(entry.bead.as_str());
        match key {
            KeyCode::Char('x') => {
                self.overlay = Some(Overlay::QueueRemove(Target::from(&entry)));
            }
            KeyCode::Enter => {
                if self.open_bead(&id) {
                    self.used(Feature::QueueSource);
                }
            }
            _ if entry.workflow.is_some() => {
                let command = match entry.approved_at {
                    Some(_) => "start",
                    None => "approve",
                };
                let text = format!(
                    "Look at the plan of the workflow in a shell: bdm queue {command} {}",
                    entry.bead
                );
                self.flash(Level::Info, text);
            }
            _ if entry.approved_at.is_some() => {
                let text = format!("The entry of {} is approved.", entry.bead);
                self.flash(Level::Info, text);
            }
            _ => {
                let form = self.approve_form(entry, &id);
                self.overlay = Some(Overlay::QueueForm(Box::new(form)));
            }
        }
    }

    /// The answer to the question of `x`.
    pub(super) fn on_queue_remove_key(
        &mut self,
        target: Target,
        key: KeyCode,
        cmds: &mut Vec<Cmd>,
    ) -> Option<Overlay> {
        match key {
            KeyCode::Char('y' | 'Y') | KeyCode::Enter => {
                self.change_queue(Change::Remove(target), cmds);
                None
            }
            KeyCode::Char('n' | 'N' | 'q') | KeyCode::Esc => None,
            _ => Some(Overlay::QueueRemove(target)),
        }
    }

    /// Moves the entry at `index` one place down or up.
    fn move_entry(&mut self, index: usize, down: bool, cmds: &mut Vec<Cmd>) {
        let entries = &self.queue.record.entries;
        // The position of a command is from 1.
        let position = if down { index + 2 } else { index };
        if position == 0 || position > entries.len() {
            return;
        }
        let target = Target::from(&entries[index]);
        self.change_queue(Change::Move { target, position }, cmds);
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

    /// `+`: the form for the picked beads, else for
    /// [`Self::queue_bead`]. A picked bead that the queue refuses is skipped.
    fn add_form(&mut self) -> Option<QueueForm> {
        let picked = self.picked_count() > 0;
        let beads = if picked {
            self.picked_beads()
        } else {
            self.queue_bead().into_iter().collect()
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
            dropped: false,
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
    /// picked bead, or starts the change. It skips a bead that is not picked
    /// now. `Esc` changes nothing.
    pub(super) fn on_queue_form_key(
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
                form.scroll = Some(scrolled(&form, self.screen, down));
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
                dropped,
            } => {
                if !dropped {
                    done.push(Add {
                        bead: form.bead,
                        agent,
                        confirmed,
                    });
                }
                if next.is_empty() && done.is_empty() {
                    let text = "Added 0 beads to the queue. No bead of the form is picked.";
                    self.flash(Level::Info, text);
                    return None;
                }
                if next.is_empty() {
                    if picked {
                        self.tree_state.clear_picked();
                    }
                    self.change_queue(Change::Add(done), cmds);
                    return None;
                }
                let id = next.remove(0);
                let kind = FormKind::Add {
                    done,
                    next,
                    picked,
                    dropped: false,
                };
                // The next bead starts with the same agent.
                Some(self.queue_form(kind, &id, form.agent))
            }
        }
    }
}

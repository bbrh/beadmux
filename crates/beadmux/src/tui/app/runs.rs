//! The hooks of the runs ([`crate::tui::runs`]) in the application: the key
//! `W`, the keys of the open window and the messages of the executor.

use beadmux_core::course::Fact;
use beadmux_core::decisions::clean_line;
use beadmux_core::runs::{Action, Source};
use beadmux_core::runtime::{BranchOutcome, RemovedWorktree};
use beadmux_core::usage::Feature;
use crossterm::event::{KeyCode, KeyEvent};

use super::delegate::READ_FIRST;
use super::start::Reader;
use super::{App, Cmd, Level, Overlay, Panel};
use crate::cli::course::Control;
use crate::tui::course;
use crate::tui::decisions::Inbox;
use crate::tui::queue::Change;
use crate::tui::runs::{Dialog, Effect, Event, Filter, Plan, PlanWork, Request, Window, Work};
use crate::tui::view::runs::{max_scroll, visible};

impl App {
    /// `W`: opens the runs of the selected bead, else those of the project.
    /// With `id`, it shows that run. It sends no command.
    pub(super) fn open_runs(&mut self, id: Option<&str>) {
        let bead = self.selected_bead().map(|bead| bead.id.to_string());
        self.show_runs(match id {
            Some(id) => Window::of_run(bead, id),
            None => Window::new(bead),
        });
    }

    /// Opens `window` with the present runs.
    pub(super) fn show_runs(&mut self, mut window: Window) {
        // A question of a run that changed closes without a message.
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
        if let Some(dialog) = window
            .dialog
            .take_if(|d| matches!(d, Dialog::Form(..) | Dialog::Reading(..) | Dialog::Plan(..)))
        {
            window.dialog = self.on_plan_key(&mut window, dialog, key.code, cmds);
            return Some(Overlay::Runs(window));
        }
        let max = max_scroll(self, &window, self.screen);
        let page = visible(self.screen).saturating_sub(1).max(1);
        let effect = window.on_key(key, self.runs.as_ref(), max, page);
        match effect {
            None => {}
            Some(Effect::Close) => return None,
            Some(Effect::Say(level, text)) => self.flash(level, clean_line(&text)),
            Some(Effect::Send(work)) => self.send_work(&mut window, work, cmds),
            Some(Effect::Agent(action)) => {
                let size = self.pane_size();
                self.send_work(&mut window, Work::Agent { action, size }, cmds);
            }
            Some(Effect::Session(name)) => {
                if self.open_session_link(&name) {
                    return None;
                }
            }
            Some(Effect::Attach(name)) => {
                if self.require_tmux() {
                    cmds.push(Cmd::Attach(name));
                }
            }
            Some(Effect::Record(id)) => {
                let inbox = Inbox {
                    back: Some(window),
                    ..Inbox::of_record(id)
                };
                self.used(Feature::DecisionsOpen);
                return Some(Overlay::Decisions(Box::new(inbox)));
            }
            Some(Effect::History) => {
                let inbox = Inbox {
                    all: true,
                    back: Some(window),
                    ..Inbox::default()
                };
                self.used(Feature::DecisionsOpen);
                return Some(Overlay::Decisions(Box::new(inbox)));
            }
            Some(Effect::Approve(action)) => self.approve(&mut window, action, cmds),
            Some(Effect::Report(bead)) => return self.open_report(window, bead, cmds),
            Some(Effect::Queue(change)) => self.change_queue(change, cmds),
            Some(Effect::Move { down }) => {
                if let Some(run) = &window.selected {
                    self.move_entry(run, down, cmds);
                }
            }
            Some(Effect::PauseQueue) => {
                let change = Change::SetPaused(!self.queue.record.paused);
                self.change_queue(change, cmds);
            }
            Some(effect @ (Effect::Start | Effect::Add)) => {
                match effect {
                    Effect::Add => self.open_queue_start(cmds),
                    _ => self.open_start(cmds),
                }
                // Without the window, a message tells the reason.
                match self.overlay.take() {
                    Some(Overlay::StartForm(mut form)) => {
                        form.back = Some(window);
                        return Some(Overlay::StartForm(form));
                    }
                    Some(overlay) => return Some(overlay),
                    None => {}
                }
            }
            Some(Effect::Bead(bead)) => {
                if self.show_bead(&bead) {
                    if window.filter == Filter::QUEUED {
                        self.used(Feature::QueueSource);
                    }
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

    /// Sends a command on the selected run.
    fn send_work(&mut self, window: &mut Window, work: Work, cmds: &mut Vec<Cmd>) {
        if let Some(reason) = self.tmux.as_ref().err() {
            let text = format!("Cannot do it: {reason}");
            self.flash(Level::Error, text);
        } else if let Some(id) = window.selected.clone() {
            window.busy = Some(id.clone());
            let work = Box::new(work);
            cmds.push(Cmd::Runs(Request::Do { id, work }));
        }
    }

    /// The approval of the selected run: the choices of an entry that an agent
    /// added, else its plan.
    fn approve(&mut self, window: &mut Window, action: Action, cmds: &mut Vec<Cmd>) {
        let run = window.selected.clone().unwrap_or_default();
        let is_entry = self.runs.as_ref().and_then(|found| found.run(&run));
        let is_entry = is_entry.is_some_and(|run| run.source == Source::Queue);
        let work = match self.queue.entry(&run) {
            _ if !is_entry => PlanWork::Proposal,
            None => {
                self.flash(Level::Info, "The queue does not have this entry now.");
                return;
            }
            Some(entry) if entry.approved_at.is_some() => PlanWork::Publish,
            Some(entry) if entry.workflow.is_some() => PlanWork::Entry {
                seen: Box::new(entry.clone()),
                agent: None,
                confirmed: None,
            },
            Some(entry) => {
                let form = self.approve_form(entry.clone());
                window.dialog = Some(Dialog::Form(action, Box::new(form)));
                return;
            }
        };
        window.dialog = Some(self.read_plan(run, action, work, cmds));
    }

    fn read_plan(
        &mut self,
        id: String,
        action: Action,
        work: PlanWork,
        cmds: &mut Vec<Cmd>,
    ) -> Dialog {
        self.start_requests += 1;
        let seq = self.start_requests;
        cmds.push(Cmd::Runs(Request::Plan { id, seq, work }));
        Dialog::Reading(action, seq)
    }

    /// The keys of an approval. Only `y` permits a plan, and only when the end
    /// of its text is visible.
    fn on_plan_key(
        &mut self,
        window: &mut Window,
        dialog: Dialog,
        key: KeyCode,
        cmds: &mut Vec<Cmd>,
    ) -> Option<Dialog> {
        match (dialog, key) {
            (_, KeyCode::Esc | KeyCode::Char('q')) => None,
            (Dialog::Form(action, form), KeyCode::Enter) => {
                let work = PlanWork::Entry {
                    agent: form.agent_id(),
                    confirmed: form.confirmed(),
                    seen: form.entry,
                };
                let id = window.selected.clone()?;
                Some(self.read_plan(id, action, work, cmds))
            }
            (Dialog::Form(action, mut form), key) => {
                self.on_approve_form_key(&mut form, key);
                Some(Dialog::Form(action, form))
            }
            (Dialog::Plan(..), KeyCode::Char('n' | 'N')) => None,
            (Dialog::Plan(action, plan, text), KeyCode::Char('y' | 'Y')) => {
                if !text.at_end(self.screen) {
                    self.flash(Level::Info, READ_FIRST);
                    return Some(Dialog::Plan(action, plan, text));
                }
                let consent = match plan.as_ref() {
                    Plan::Publish { preview, .. } => Some(Box::new(preview.accept())),
                    Plan::Entry { .. } | Plan::Proposal { .. } => None,
                };
                self.send_work(window, Work::Permit { plan, consent }, cmds);
                None
            }
            (Dialog::Plan(action, plan, mut text), key) => {
                text.on_key(key, self.screen);
                Some(Dialog::Plan(action, plan, text))
            }
            (dialog, _) => Some(dialog),
        }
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
                self.sync_report();
                self.notice_run();
            }
            Event::Planned { seq, result } => self.on_planned(seq, result),
            Event::Done { id, result, used } => {
                if let Some(used) = used {
                    self.used(used);
                }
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

    /// The answer to a request for a plan. Only the question that asked for it
    /// uses it.
    fn on_planned(&mut self, seq: u64, result: Result<Box<Plan>, String>) {
        let Some(Overlay::Runs(window)) = &mut self.overlay else {
            return;
        };
        let asks = |dialog: &mut Dialog| matches!(dialog, Dialog::Reading(_, own) if *own == seq);
        let Some(Dialog::Reading(action, _)) = window.dialog.take_if(asks) else {
            return;
        };
        match result {
            Ok(plan) => {
                let text = Reader::new(plan.text());
                window.dialog = Some(Dialog::Plan(action, plan, text));
            }
            Err(error) => {
                let text = clean_line(&format!("Nothing changed: {error}"));
                self.flash(Level::Error, text);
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

/// The message after the worktree of the session `name` went away.
pub fn removed_text(name: &str, removed: &RemovedWorktree) -> (Level, String) {
    let branch = &removed.worktree.branch;
    // The terminals that stopped with the worktree, after `sep`.
    let stopped = |sep: &str| match removed.terminals {
        0 => String::new(),
        1 => format!("{sep}stopped its terminal"),
        n => format!("{sep}stopped its {n} terminals"),
    };
    match &removed.branch {
        // The detached worktree of a review has no branch.
        BranchOutcome::Kept if branch.is_empty() => (
            Level::Info,
            format!("Removed the worktree of {name}{}.", stopped(" and ")),
        ),
        BranchOutcome::Kept => (
            Level::Info,
            format!(
                "Removed the worktree of {name}{}. The branch {branch} stays.",
                stopped(" and ")
            ),
        ),
        BranchOutcome::Deleted => (
            Level::Info,
            format!(
                "Removed the worktree of {name}{} and deleted the branch {branch}.",
                stopped(", ")
            ),
        ),
        BranchOutcome::NotDeleted(error) => (
            Level::Warn,
            format!(
                "Removed the worktree of {name}{}. The branch {branch} stays: {error}",
                stopped(" and ")
            ),
        ),
    }
}

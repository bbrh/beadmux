//! The hooks of the workflow editor ([`crate::tui::course`]) in the
//! application: the key `V`, the keys of the open window, the beads of the
//! tree and the answers of the executor.

use beadmux_beads::BeadId;
use beadmux_core::decisions::clean_line;
use crossterm::event::KeyEvent;

use super::{App, Cmd, Level, Overlay};
use crate::cli::course::Control;
use crate::tui::course::{Ctx, Event, Issue, Machine, Proposal, Request, Window};
use crate::tui::queue::live_session;
use crate::tui::runs;

/// Why `r` does not simulate a workflow with a push or a pull request.
const NO_SIMULATION: &str = "Cannot simulate: it writes to a remote service. p shows the plan. For \
    real work, press t.";

impl App {
    /// Sets the agents and the configuration for the workflows.
    pub fn set_machine(&mut self, machine: Machine) {
        self.machine = Some(machine);
    }

    pub(super) fn find_issue(&self, id: &str) -> Option<Issue> {
        let bead = self.tree.as_ref()?.bead(&BeadId::from(id))?;
        Some(Issue::bead(bead, live_session(self, id)))
    }

    /// `V`: opens the window on the selected bead. It reads the library and
    /// starts nothing.
    pub(super) fn open_course(&mut self, cmds: &mut Vec<Cmd>) {
        if self.machine.is_none() {
            let text = "Cannot read the agent definitions. Run bdm doctor.";
            self.flash(Level::Error, text);
            return;
        }
        let id = self.selected_bead().map(|bead| bead.id.to_string());
        let issue = id.and_then(|id| self.find_issue(&id));
        self.course_windows += 1;
        let window = Window::new(self.course_windows, issue.unwrap_or(Issue::None));
        self.overlay = Some(Overlay::Course(Box::new(window)));
        cmds.push(Cmd::Course(Request::Load));
    }

    pub(super) fn on_course_key(
        &mut self,
        mut window: Box<Window>,
        key: KeyEvent,
        cmds: &mut Vec<Cmd>,
    ) -> Option<Overlay> {
        let outcome = window.on_key(
            key,
            &Ctx {
                screen: self.screen,
                machine: self.machine.as_ref()?,
                find: &|id| self.find_issue(id),
            },
        );
        if let Some((level, text)) = outcome.message {
            self.flash(level, text);
        }
        cmds.extend(outcome.requests.into_iter().map(Cmd::Course));
        if let Some(proposal) = outcome.proposal {
            self.on_proposal(&mut window, proposal);
        }
        cmds.extend(
            outcome
                .confirmed
                .map(|plan| self.confirmed(window.id, plan)),
        );
        if outcome.starts {
            self.open_start_of_editor(window, cmds);
            return self.overlay.take();
        }
        if outcome.close {
            // The editor of a paused run goes back to that run.
            if let Some(revision) = window.revision {
                self.open_runs(Some(&revision.voyage.start.id));
                return self.overlay.take();
            }
            return None;
        }
        Some(Overlay::Course(window))
    }

    /// The editor gave a plan. This opener only simulates a new run, and it
    /// asks before each plan.
    fn on_proposal(&mut self, window: &mut Window, proposal: Proposal) {
        if let Proposal::Start(start) = &proposal {
            if let Err(reason) = &self.tmux {
                let text = format!("Cannot simulate: {reason}");
                self.flash(Level::Error, text);
                return;
            }
            if start.course().publishes() {
                self.flash(Level::Warn, NO_SIMULATION);
                return;
            }
        }
        window.ask(proposal);
    }

    /// The command for a plan that the operator confirmed.
    fn confirmed(&mut self, window: u64, proposal: Proposal) -> Cmd {
        match proposal {
            Proposal::Start(start) => {
                self.flash(Level::Info, "Starting the simulation…");
                Cmd::Course(Request::Start { window, start })
            }
            Proposal::Steps { run, plan } => {
                let authorized = plan.scope().to_vec();
                let work = runs::Work::Voyage(Control::Revise(plan, authorized));
                Cmd::Runs(runs::Request::Do {
                    id: run,
                    work: Box::new(work),
                })
            }
        }
    }

    /// Gives the window the present state of its bead.
    pub(super) fn sync_course(&mut self) {
        // Without a tree, nothing tells that the bead is gone.
        if self.tree.is_none() {
            return;
        }
        let Some(Overlay::Course(mut window)) = self
            .overlay
            .take_if(|overlay| matches!(overlay, Overlay::Course(_)))
        else {
            return;
        };
        let message = self
            .machine
            .as_ref()
            .and_then(|machine| window.sync(&|id| self.find_issue(id), machine));
        self.overlay = Some(Overlay::Course(window));
        if let Some(text) = message {
            self.flash(Level::Warn, text);
        }
    }

    /// An answer of the executor. The result of a save or of a start shows
    /// also when its window is closed.
    pub(super) fn on_course(&mut self, event: Event, cmds: &mut Vec<Cmd>) {
        if let (Event::Loaded(found), Some(Overlay::StartForm(form))) = (&event, &mut self.overlay)
        {
            form.on_library(found);
            return;
        }
        let mut open = match &mut self.overlay {
            Some(Overlay::Course(window)) => Some(window),
            _ => None,
        };
        let (level, text) = match event {
            Event::Loaded(found) => {
                if let Some(window) = open {
                    window.on_loaded(found);
                }
                return;
            }
            Event::Saved {
                window,
                course,
                result,
            } => {
                let name = clean_line(&course.name);
                if let Some(open) = open.take_if(|open| open.id == window) {
                    open.on_saved(*course, result.is_ok());
                }
                match result {
                    Ok(()) => {
                        cmds.push(Cmd::Course(Request::Load));
                        (Level::Info, format!("Saved the workflow {name}."))
                    }
                    Err(error) => (Level::Error, format!("Not saved: {error}")),
                }
            }
            Event::Started {
                window,
                name,
                result,
            } => {
                let started = result.is_ok();
                if let Some(open) = open.take_if(|open| open.id == window) {
                    if started {
                        self.overlay = None;
                    } else {
                        open.on_start_failed();
                    }
                }
                match result {
                    Ok(id) => (
                        Level::Info,
                        format!(
                            "Started the simulation of {}: bdm course status {id}",
                            clean_line(&name)
                        ),
                    ),
                    Err(error) => (Level::Error, format!("Nothing started: {error}")),
                }
            }
        };
        self.flash(level, clean_line(&text));
    }
}

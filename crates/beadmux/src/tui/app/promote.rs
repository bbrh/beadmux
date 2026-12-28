//! The promotion of finished work at the end of an agent (ARCHITECTURE 8.27):
//! the setting `promote.on_finish`. The TUI releases no hold.

use beadmux_core::AgentStatus;
use beadmux_core::runtime::SessionView;

use super::{App, Cmd, Level};

impl App {
    /// One promotion for each session of `list` whose agent stopped its work
    /// since the last list, when the operator confirmed a stage for it.
    pub(super) fn promote_finished(&mut self, list: &[SessionView], cmds: &mut Vec<Cmd>) {
        if !self.project.promote.on_finish {
            return;
        }
        for view in list {
            let session = &view.session;
            let has_stage = session.promotion.as_ref().is_some_and(|p| !p.is_none());
            let stopped = matches!(view.status, AgentStatus::Idle | AgentStatus::Exited { .. });
            let worked = self.sessions.iter().any(|old| {
                old.session.name == session.name
                    && matches!(old.status, AgentStatus::Running | AgentStatus::Waiting)
            });
            // A session with a running promotion gets no second one.
            if has_stage && stopped && worked && self.promoting.insert(session.name.clone()) {
                cmds.push(Cmd::Promote(Box::new(view.clone())));
            }
        }
    }

    /// The end of a promotion. `None`: the bead is not closed, so the agent
    /// only ended a turn.
    pub(super) fn on_promotion(&mut self, name: &str, result: Option<Result<String, String>>) {
        self.promoting.remove(name);
        match result {
            Some(Ok(text)) => self.flash(Level::Info, text),
            Some(Err(text)) => self.flash(Level::Warn, text),
            None => {}
        }
    }
}

//! The agent sessions that wait for the operator at a dialog of the agent
//! program. The decision inbox shows them as links to the session. They are
//! not decision records: `bdm` sends no answer to a dialog, and no timeout
//! confirms a dialog. Only the operator answers a dialog, in the session.

use crate::AgentStatus;
use crate::runtime::SessionView;

/// The sessions that show a dialog, the longest wait first.
pub fn waiting(sessions: &[SessionView]) -> Vec<&SessionView> {
    let mut waiting: Vec<&SessionView> = sessions
        .iter()
        .filter(|view| view.status == AgentStatus::Waiting)
        .collect();
    waiting.sort_by(|a, b| {
        (a.last_activity, &a.session.name).cmp(&(b.last_activity, &b.session.name))
    });
    waiting
}

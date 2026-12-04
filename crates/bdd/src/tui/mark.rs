//! The tree mark of an agent session.

use std::cmp::Ordering;

use bdd_core::AgentStatus;

/// The status of one agent session, as a tree mark. A greater mark is more
/// urgent. The order uses [`AgentStatus::urgency`] first, then the exit code,
/// so that two marks are equal only when their statuses are equal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AgentMark(pub AgentStatus);

impl AgentMark {
    /// The status of the mark.
    pub fn status(self) -> AgentStatus {
        self.0
    }
}

impl Ord for AgentMark {
    fn cmp(&self, other: &Self) -> Ordering {
        self.0
            .urgency()
            .cmp(&other.0.urgency())
            .then_with(|| exit_rank(self.0).cmp(&exit_rank(other.0)))
    }
}

impl PartialOrd for AgentMark {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Orders the exit codes: a clean exit, an unknown code, then a failure.
fn exit_rank(status: AgentStatus) -> (u8, i32) {
    match status {
        AgentStatus::Exited { code: Some(0) } => (0, 0),
        AgentStatus::Exited { code: None } => (1, 0),
        AgentStatus::Exited { code: Some(code) } => (2, code),
        _ => (0, 0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn order_follows_urgency_and_agrees_with_eq() {
        let all = [
            AgentStatus::Exited { code: Some(0) },
            AgentStatus::Exited { code: None },
            AgentStatus::Exited { code: Some(1) },
            AgentStatus::Exited { code: Some(2) },
            AgentStatus::Unknown,
            AgentStatus::Idle,
            AgentStatus::Starting,
            AgentStatus::Running,
            AgentStatus::Waiting,
        ];
        for (i, a) in all.iter().enumerate() {
            for (j, b) in all.iter().enumerate() {
                let ord = AgentMark(*a).cmp(&AgentMark(*b));
                assert_eq!(ord, i.cmp(&j), "{a:?} vs {b:?}");
                assert_eq!(ord == Ordering::Equal, a == b);
            }
        }
    }
}

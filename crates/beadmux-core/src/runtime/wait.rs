//! The end of a wait for an agent session: `bdm wait` (ARCHITECTURE 8.20).
//!
//! The wait reads the status of the session at each monitor tick and gives
//! it to [`WaitState::observe`]. The decision needs no tmux, so a test can
//! give it a sequence of statuses and times.

use std::time::{Duration, Instant};

use crate::AgentStatus;

/// The time that a session must be `Idle` at each tick before a wait that
/// saw no `Running` accepts `Idle`. Codex and OpenCode get their status
/// from the pane rules (ARCHITECTURE 8.6), and their pane can show the idle
/// text before the first turn starts.
pub const IDLE_SETTLE: Duration = Duration::from_secs(5);

/// The status that ends a wait.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitEnd {
    /// The agent ended its turn.
    Idle,
    /// The agent shows a dialog for the operator.
    Waiting,
    /// The agent process exited.
    Exited {
        /// The exit code, when known.
        code: Option<i32>,
    },
}

/// The state of one wait between two ticks.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WaitState {
    /// The wait saw `Running` for the session.
    saw_running: bool,
    /// The time of the first tick of the current run of `Idle` ticks.
    idle_since: Option<Instant>,
}

impl WaitState {
    /// Applies the status of one tick at the time `now`. Returns the end of
    /// the wait, or `None` when the wait continues.
    ///
    /// - `Waiting` and `Exited` end the wait at once, also at the first
    ///   tick.
    /// - `Idle` ends the wait after a `Running` tick, or when the session
    ///   was `Idle` at each tick for [`IDLE_SETTLE`].
    /// - `Starting`, `Running` and `Unknown` continue the wait, and stop the
    ///   current run of `Idle` ticks.
    pub fn observe(&mut self, status: AgentStatus, now: Instant) -> Option<WaitEnd> {
        match status {
            AgentStatus::Waiting => Some(WaitEnd::Waiting),
            AgentStatus::Exited { code } => Some(WaitEnd::Exited { code }),
            AgentStatus::Idle => {
                let since = *self.idle_since.get_or_insert(now);
                let settled = now.saturating_duration_since(since) >= IDLE_SETTLE;
                (self.saw_running || settled).then_some(WaitEnd::Idle)
            }
            AgentStatus::Running => {
                self.saw_running = true;
                self.idle_since = None;
                None
            }
            AgentStatus::Starting | AgentStatus::Unknown => {
                self.idle_since = None;
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Gives `statuses` to a new wait, one tick each second, and returns the
    /// end of the wait with the second of its tick.
    fn run(statuses: &[AgentStatus]) -> Option<(u64, WaitEnd)> {
        let start = Instant::now();
        let mut state = WaitState::default();
        statuses.iter().zip(0u64..).find_map(|(status, second)| {
            let now = start + Duration::from_secs(second);
            state.observe(*status, now).map(|end| (second, end))
        })
    }

    #[test]
    fn idle_for_less_than_5_seconds_continues() {
        // The ticks at 0 to 4 seconds: 4 seconds of Idle.
        assert_eq!(run(&[AgentStatus::Idle; 5]), None);
    }

    #[test]
    fn idle_for_5_seconds_ends_with_idle() {
        assert_eq!(run(&[AgentStatus::Idle; 6]), Some((5, WaitEnd::Idle)));
        assert_eq!(IDLE_SETTLE, Duration::from_secs(5));
    }

    #[test]
    fn running_then_idle_ends_with_idle() {
        let statuses = [
            AgentStatus::Starting,
            AgentStatus::Idle,
            AgentStatus::Running,
            AgentStatus::Running,
            AgentStatus::Idle,
        ];
        assert_eq!(run(&statuses), Some((4, WaitEnd::Idle)));
        // A tick without a status between them does not change this.
        let statuses = [
            AgentStatus::Running,
            AgentStatus::Unknown,
            AgentStatus::Idle,
        ];
        assert_eq!(run(&statuses), Some((2, WaitEnd::Idle)));
    }

    #[test]
    fn a_tick_that_is_not_idle_starts_the_5_seconds_again() {
        for other in [AgentStatus::Starting, AgentStatus::Unknown] {
            let mut statuses = vec![AgentStatus::Idle; 4];
            statuses.push(other);
            statuses.extend([AgentStatus::Idle; 5]);
            assert_eq!(run(&statuses), None, "{other:?}");
            statuses.push(AgentStatus::Idle);
            assert_eq!(run(&statuses), Some((10, WaitEnd::Idle)), "{other:?}");
        }
    }

    #[test]
    fn waiting_ends_at_once() {
        assert_eq!(run(&[AgentStatus::Waiting]), Some((0, WaitEnd::Waiting)));
        let statuses = [AgentStatus::Idle, AgentStatus::Waiting];
        assert_eq!(run(&statuses), Some((1, WaitEnd::Waiting)));
    }

    #[test]
    fn exited_ends_at_once_with_the_exit_code() {
        let exited = |code| AgentStatus::Exited { code };
        assert_eq!(
            run(&[exited(Some(3))]),
            Some((0, WaitEnd::Exited { code: Some(3) }))
        );
        assert_eq!(
            run(&[AgentStatus::Running, exited(None)]),
            Some((1, WaitEnd::Exited { code: None }))
        );
    }

    #[test]
    fn starting_running_and_unknown_continue() {
        let statuses = [
            AgentStatus::Starting,
            AgentStatus::Running,
            AgentStatus::Unknown,
            AgentStatus::Running,
        ];
        assert_eq!(run(&statuses), None);
    }
}

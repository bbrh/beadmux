//! The outcome of one worker of a delegated run, from the facts that `bdm`
//! reads itself.
//!
//! The text that a worker writes is untrusted, so it is not an input here.
//! The inputs are the status of the worker session, the state of its result
//! file, the status of its bead in `bd` and the git state of its worktree.
//! Only [`WorkerOutcome::ReadyForCheck`] lets the coordinator report a
//! check that passed. A failed launch, a missing result and a dialog that
//! waits for the operator never count as success.
//!
//! The functions of this module do no I/O.

use std::fmt;

use beadmux_beads::BeadStatus;
use chrono::{DateTime, Utc};

use super::run::SessionIdentity;
use super::text::counted;
use crate::session::model::AgentStatus;
use crate::worktree::WorktreeCounts;

/// What `bdm` found at the place of the result file of a worker (8.20).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResultState {
    /// No entry with the name of the result file exists.
    Missing,
    /// The result file has no text.
    Empty,
    /// The entry is not a regular file with one hard link, for example a
    /// symbolic link. `bdm result` refuses such an entry.
    Unsafe,
    /// The result file is the file of before the fix that the worker got
    /// ([`deliver`](super::deliver)).
    Old,
    /// The result file has text.
    Present,
}

/// The facts of one agent session that `bdm` reads from the machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionFacts {
    /// The identity of the session. `None`: `bdm` does not know the session.
    pub identity: Option<SessionIdentity>,
    /// The status of the session. `None`: `bdm` does not know the session.
    pub status: Option<AgentStatus>,
    /// The state of the result file of the session.
    pub result: ResultState,
    /// The time of the last write of the result file. `None`: no result
    /// file, or not known.
    pub result_at: Option<DateTime<Utc>>,
    /// The git state of the worktree of the session. `None`: the session
    /// has no worktree, or the check failed.
    pub worktree: Option<WorktreeCounts>,
}

impl SessionFacts {
    /// The facts of a session that `bdm` does not know.
    pub fn unknown() -> Self {
        Self {
            identity: None,
            status: None,
            result: ResultState::Missing,
            result_at: None,
            worktree: None,
        }
    }
}

/// The facts about one worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerFacts {
    /// The status of the worker session. `None`: the run has no session for
    /// the bead, for example after a failed launch, or `bdm` does not know
    /// the session.
    pub status: Option<AgentStatus>,
    /// The state of the result file of the worker session.
    pub result: ResultState,
    /// The status of the bead in `bd`.
    pub bead_status: BeadStatus,
    /// The git state of the worktree of the worker. `None`: the session has
    /// no worktree, or the check failed.
    pub worktree: Option<WorktreeCounts>,
}

impl WorkerFacts {
    /// The facts of a worker from the facts of its session and the status
    /// of its bead. `None`: the run has no session for the bead.
    pub fn of(session: Option<SessionFacts>, bead_status: BeadStatus) -> Self {
        let session = session.unwrap_or_else(SessionFacts::unknown);
        Self {
            status: session.status,
            result: session.result,
            bead_status,
            worktree: session.worktree,
        }
    }
}

/// The outcome of one worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkerOutcome {
    /// No worker session exists.
    NoSession,
    /// The agent starts or works on a turn.
    Working,
    /// The agent shows a dialog. Only the operator answers it.
    NeedsOperator,
    /// No signal gives the status of the agent.
    StatusUnknown,
    /// The agent exited with an exit code that is not zero.
    ExitedWithError {
        /// The exit code.
        code: i32,
    },
    /// The worker wrote no result file.
    MissingResult,
    /// The result file has no text.
    EmptyResult,
    /// The entry at the place of the result file is not a regular file.
    UnsafeResult,
    /// The worker wrote no new result file after its last prompt, or after
    /// the fix in a deliver run.
    OldResult,
    /// The time of the result file is not known.
    UndatedResult,
    /// The worker did not close its bead.
    BeadNotClosed {
        /// The status of the bead in `bd`.
        status: BeadStatus,
    },
    /// The git state of the worktree is not known.
    UnknownWorktree,
    /// The worktree has changes that are not committed.
    Uncommitted {
        /// The number of files with such a change, the untracked files
        /// included.
        files: u32,
    },
    /// The session branch has no commit that is not in the base branch.
    NoCommits,
    /// All facts agree with a complete result. The coordinator can now
    /// check the change and the tests.
    ReadyForCheck {
        /// The head commit of the session branch.
        commit: String,
    },
}

impl WorkerOutcome {
    /// Returns true when the coordinator can report a check that passed.
    pub fn is_ready(&self) -> bool {
        matches!(self, Self::ReadyForCheck { .. })
    }

    /// The short name in the JSON output.
    pub fn name(&self) -> &'static str {
        match self {
            Self::NoSession => "no_session",
            Self::Working => "working",
            Self::NeedsOperator => "needs_operator",
            Self::StatusUnknown => "status_unknown",
            Self::ExitedWithError { .. } => "exited_with_error",
            Self::MissingResult => "missing_result",
            Self::EmptyResult => "empty_result",
            Self::UnsafeResult => "unsafe_result",
            Self::OldResult => "old_result",
            Self::UndatedResult => "undated_result",
            Self::BeadNotClosed { .. } => "bead_not_closed",
            Self::UnknownWorktree => "unknown_worktree",
            Self::Uncommitted { .. } => "uncommitted",
            Self::NoCommits => "no_commits",
            Self::ReadyForCheck { .. } => "ready_for_check",
        }
    }
}

impl fmt::Display for WorkerOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoSession => write!(f, "the bead has no worker session"),
            Self::Working => write!(f, "the worker works"),
            Self::NeedsOperator => write!(
                f,
                "the worker shows a dialog, and only the operator answers it"
            ),
            Self::StatusUnknown => write!(f, "the status of the worker is not known"),
            Self::ExitedWithError { code } => {
                write!(f, "the worker exited with the exit code {code}")
            }
            Self::MissingResult => write!(f, "the worker wrote no result file"),
            Self::EmptyResult => write!(f, "the result file of the worker is empty"),
            Self::UnsafeResult => write!(f, "the result file of the worker is not a regular file"),
            Self::OldResult => write!(
                f,
                "the worker wrote no new result file after its last prompt"
            ),
            Self::UndatedResult => write!(f, "the time of the result file is not known"),
            Self::BeadNotClosed { status } => write!(
                f,
                "the worker did not close the bead (status {})",
                status.as_str()
            ),
            Self::UnknownWorktree => write!(f, "the git state of the worktree is not known"),
            Self::Uncommitted { files } => write!(
                f,
                "the worktree has {} with changes that are not committed",
                counted(*files, "file", "files")
            ),
            Self::NoCommits => write!(f, "the session branch has no new commit"),
            Self::ReadyForCheck { commit } => {
                write!(f, "the result is ready for the check (commit {commit})")
            }
        }
    }
}

/// Gives the outcome of a worker from `facts`. The first problem in this
/// order gives the outcome: the session, the result file, the bead, the
/// worktree.
pub fn classify(facts: &WorkerFacts) -> WorkerOutcome {
    match facts.status {
        None => return WorkerOutcome::NoSession,
        Some(AgentStatus::Starting | AgentStatus::Running) => return WorkerOutcome::Working,
        Some(AgentStatus::Waiting) => return WorkerOutcome::NeedsOperator,
        Some(AgentStatus::Unknown) => return WorkerOutcome::StatusUnknown,
        Some(AgentStatus::Exited { code: Some(code) }) if code != 0 => {
            return WorkerOutcome::ExitedWithError { code };
        }
        Some(AgentStatus::Idle | AgentStatus::Exited { .. }) => {}
    }
    match facts.result {
        ResultState::Missing => return WorkerOutcome::MissingResult,
        ResultState::Empty => return WorkerOutcome::EmptyResult,
        ResultState::Unsafe => return WorkerOutcome::UnsafeResult,
        ResultState::Old => return WorkerOutcome::OldResult,
        ResultState::Present => {}
    }
    if facts.bead_status != BeadStatus::Closed {
        return WorkerOutcome::BeadNotClosed {
            status: facts.bead_status,
        };
    }
    let Some(counts) = &facts.worktree else {
        return WorkerOutcome::UnknownWorktree;
    };
    if counts.uncommitted() > 0 {
        return WorkerOutcome::Uncommitted {
            files: counts.uncommitted(),
        };
    }
    match &counts.head {
        Some(commit) if counts.unmerged_commits > 0 => WorkerOutcome::ReadyForCheck {
            commit: commit.clone(),
        },
        // Without a head commit, the worktree does not have the session
        // branch checked out.
        Some(_) => WorkerOutcome::NoCommits,
        None => WorkerOutcome::UnknownWorktree,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counts(changed: u32, untracked: u32, unmerged: u32) -> WorktreeCounts {
        WorktreeCounts {
            changed_files: changed,
            untracked_files: untracked,
            unmerged_commits: unmerged,
            base: "main".to_owned(),
            head: Some("0123abc".to_owned()),
            outside: None,
        }
    }

    /// The facts of a complete result.
    fn good() -> WorkerFacts {
        WorkerFacts {
            status: Some(AgentStatus::Idle),
            result: ResultState::Present,
            bead_status: BeadStatus::Closed,
            worktree: Some(counts(0, 0, 2)),
        }
    }

    #[test]
    fn a_complete_result_is_ready_for_the_check() {
        let ready = WorkerOutcome::ReadyForCheck {
            commit: "0123abc".to_owned(),
        };
        assert_eq!(classify(&good()), ready);
        assert!(ready.is_ready());
        for status in [
            AgentStatus::Exited { code: Some(0) },
            AgentStatus::Exited { code: None },
        ] {
            let facts = WorkerFacts {
                status: Some(status),
                ..good()
            };
            assert_eq!(classify(&facts), ready, "{status:?}");
        }
    }

    #[test]
    fn a_session_that_is_not_at_the_end_of_a_turn_is_never_ready() {
        for (status, expected) in [
            (None, WorkerOutcome::NoSession),
            (Some(AgentStatus::Starting), WorkerOutcome::Working),
            (Some(AgentStatus::Running), WorkerOutcome::Working),
            (Some(AgentStatus::Waiting), WorkerOutcome::NeedsOperator),
            (Some(AgentStatus::Unknown), WorkerOutcome::StatusUnknown),
            (
                Some(AgentStatus::Exited { code: Some(3) }),
                WorkerOutcome::ExitedWithError { code: 3 },
            ),
        ] {
            // The other facts are good: the session alone decides.
            let facts = WorkerFacts { status, ..good() };
            let outcome = classify(&facts);
            assert_eq!(outcome, expected);
            assert!(!outcome.is_ready(), "{outcome}");
        }
    }

    #[test]
    fn a_result_that_is_missing_empty_or_unsafe_is_never_ready() {
        for (result, expected) in [
            (ResultState::Missing, WorkerOutcome::MissingResult),
            (ResultState::Empty, WorkerOutcome::EmptyResult),
            (ResultState::Unsafe, WorkerOutcome::UnsafeResult),
            (ResultState::Old, WorkerOutcome::OldResult),
        ] {
            let facts = WorkerFacts { result, ..good() };
            let outcome = classify(&facts);
            assert_eq!(outcome, expected);
            assert!(!outcome.is_ready());
        }
    }

    #[test]
    fn an_open_bead_and_a_worktree_without_a_clean_commit_are_never_ready() {
        for status in [
            BeadStatus::Open,
            BeadStatus::InProgress,
            BeadStatus::Blocked,
            BeadStatus::Deferred,
            BeadStatus::Other,
        ] {
            let facts = WorkerFacts {
                bead_status: status,
                ..good()
            };
            assert_eq!(classify(&facts), WorkerOutcome::BeadNotClosed { status });
        }
        let with = |worktree: Option<WorktreeCounts>| classify(&WorkerFacts { worktree, ..good() });
        assert_eq!(with(None), WorkerOutcome::UnknownWorktree);
        assert_eq!(
            with(Some(counts(1, 2, 2))),
            WorkerOutcome::Uncommitted { files: 3 }
        );
        assert_eq!(
            with(Some(counts(0, 1, 0))),
            WorkerOutcome::Uncommitted { files: 1 }
        );
        assert_eq!(with(Some(counts(0, 0, 0))), WorkerOutcome::NoCommits);
        let detached = WorktreeCounts {
            head: None,
            ..counts(0, 0, 2)
        };
        assert_eq!(with(Some(detached)), WorkerOutcome::UnknownWorktree);
    }

    #[test]
    fn the_facts_of_a_worker_come_from_its_session_and_its_bead() {
        let session = SessionFacts {
            identity: None,
            status: Some(AgentStatus::Idle),
            result: ResultState::Present,
            result_at: None,
            worktree: Some(counts(0, 0, 2)),
        };
        assert_eq!(WorkerFacts::of(Some(session), BeadStatus::Closed), good());
        let none = WorkerFacts::of(None, BeadStatus::Closed);
        assert_eq!(classify(&none), WorkerOutcome::NoSession);
        let unknown = WorkerFacts::of(Some(SessionFacts::unknown()), BeadStatus::Closed);
        assert_eq!(unknown, none);
    }

    #[test]
    fn the_first_problem_gives_the_outcome() {
        // A dialog wins over a missing result and an open bead.
        let facts = WorkerFacts {
            status: Some(AgentStatus::Waiting),
            result: ResultState::Missing,
            bead_status: BeadStatus::InProgress,
            worktree: None,
        };
        assert_eq!(classify(&facts), WorkerOutcome::NeedsOperator);
        let facts = WorkerFacts {
            status: Some(AgentStatus::Idle),
            ..facts
        };
        assert_eq!(classify(&facts), WorkerOutcome::MissingResult);
    }

    #[test]
    fn each_outcome_has_a_name_and_a_text() {
        let outcomes = [
            WorkerOutcome::NoSession,
            WorkerOutcome::Working,
            WorkerOutcome::NeedsOperator,
            WorkerOutcome::StatusUnknown,
            WorkerOutcome::ExitedWithError { code: 2 },
            WorkerOutcome::MissingResult,
            WorkerOutcome::EmptyResult,
            WorkerOutcome::UnsafeResult,
            WorkerOutcome::OldResult,
            WorkerOutcome::BeadNotClosed {
                status: BeadStatus::InProgress,
            },
            WorkerOutcome::UnknownWorktree,
            WorkerOutcome::Uncommitted { files: 2 },
            WorkerOutcome::NoCommits,
            WorkerOutcome::ReadyForCheck {
                commit: "0123abc".to_owned(),
            },
        ];
        let mut names: Vec<&str> = outcomes.iter().map(WorkerOutcome::name).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), outcomes.len());
        for outcome in &outcomes {
            let text = outcome.to_string();
            assert!(text.starts_with("the "), "{text}");
            assert!(!text.ends_with('.'), "{text}");
        }
        let text = WorkerOutcome::NeedsOperator.to_string();
        assert!(text.contains("only the operator"), "{text}");
    }
}

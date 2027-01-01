//! The reader of the existing records. It makes no file, changes no record and
//! starts no program.

use std::path::Path;

use beadmux_beads::Bead;

use super::Problem;
use crate::course::CourseStore;
use crate::course::runner::Voyage;
use crate::course::worker::WorkerRecord;
use crate::delegate::RunStore;
use crate::delegate::deliver::{ProposalRecord, ProposalStore};
use crate::delegate::run::{RunMode, RunRecord};
use crate::paths::Paths;
use crate::queue::{QueueRecord, QueueStore};
use crate::runtime::SessionView;
use crate::session::model::AgentStatus;
use crate::session::store::SessionStore;

/// A voyage with the identity of its worker.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Trip {
    pub voyage: Voyage,
    pub worker: Option<WorkerRecord>,
}

/// A delegated run with its other files.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Delegated {
    pub run: RunRecord,
    /// The proposal of a deliver run.
    pub proposal: Option<ProposalRecord>,
    /// The coordinator of a plan run gave its plan.
    pub has_plan: bool,
    /// Another process does a step of the run now.
    pub is_in_step: bool,
}

/// The records of a workspace at one time.
#[derive(Clone, Debug, PartialEq)]
pub struct Work {
    pub(super) sessions: Vec<SessionView>,
    /// The statuses of `sessions` come from tmux. False: they are only what
    /// the records tell.
    pub(super) is_observed: bool,
    /// `None`: `bdm` cannot read `bd`.
    pub(super) beads: Option<Vec<Bead>>,
    pub(super) queue: QueueRecord,
    /// The newest first.
    pub(super) trips: Vec<Trip>,
    /// The newest first.
    pub(super) delegated: Vec<Delegated>,
    pub(super) problems: Vec<Problem>,
}

impl Work {
    /// Reads the records of `workspace`. The caller gives the agent sessions
    /// ([`crate::runtime::Runtime::look`] or the list of its own runtime) and
    /// all beads, or why it cannot read them. One bad record does not hide
    /// the others. It blocks the thread.
    pub fn read(
        paths: &Paths,
        workspace: &Path,
        sessions: Result<Vec<SessionView>, String>,
        beads: Result<Vec<Bead>, String>,
    ) -> Self {
        let mut problems = Vec::new();
        let mut report = |source, run: Option<&str>, text: String| {
            problems.push(Problem {
                source,
                run: run.map(str::to_owned),
                text,
            });
        };
        let is_observed = sessions.is_ok();
        let sessions = sessions.unwrap_or_else(|error| {
            report("sessions", None, error);
            let records = SessionStore::for_workspace(paths, workspace).load();
            let records = records.unwrap_or_else(|error| {
                report("sessions", None, error.to_string());
                Vec::new()
            });
            records.into_iter().map(recorded).collect()
        });
        let beads = beads.map_err(|error| report("beads", None, error)).ok();
        let queue = QueueStore::for_workspace(paths, workspace).load();
        let queue = queue.unwrap_or_else(|error| {
            report("queue", None, error.to_string());
            QueueRecord::default()
        });

        let store = CourseStore::for_workspace(paths, workspace);
        let mut trips = Vec::new();
        let readings = store.readings().unwrap_or_else(|error| {
            report("voyage", None, error.to_string());
            Vec::new()
        });
        for (id, voyage) in readings {
            let voyage = match voyage {
                Ok(voyage) => voyage,
                Err(error) => {
                    report("voyage", Some(&id), error.to_string());
                    continue;
                }
            };
            let worker = store.worker(&id).unwrap_or_else(|error| {
                report("voyage", Some(&id), error.to_string());
                None
            });
            trips.push(Trip { voyage, worker });
        }
        let key = |trip: &Trip| (trip.voyage.start.started_at, trip.voyage.start.id.clone());
        trips.sort_by_key(|trip| std::cmp::Reverse(key(trip)));

        let store = RunStore::for_workspace(paths, workspace);
        let proposals = ProposalStore::new(&store);
        let mut delegated = Vec::new();
        let readings = store.readings().unwrap_or_else(|error| {
            report("delegated", None, error.to_string());
            Vec::new()
        });
        for (id, run) in readings {
            let run = match run {
                Ok(run) => run,
                Err(error) => {
                    report("delegated", Some(&id), error.to_string());
                    continue;
                }
            };
            let proposal = match run.mode {
                RunMode::Deliver => proposals
                    .load(&id)
                    .map_err(|error| report("delegated", Some(&id), error.to_string()))
                    .ok(),
                RunMode::Plan | RunMode::Implement => None,
            };
            let plan = store.proposal_file(&id);
            delegated.push(Delegated {
                proposal,
                has_plan: run.mode == RunMode::Plan && plan.is_ok_and(|file| file.exists()),
                is_in_step: store.is_step_active(&id).unwrap_or_default(),
                run,
            });
        }
        let key = |found: &Delegated| (found.run.created_at, found.run.id.clone());
        delegated.sort_by_key(|found| std::cmp::Reverse(key(found)));

        // The order of a directory is not fixed.
        problems.sort_by(|a, b| (a.source, &a.run).cmp(&(b.source, &b.run)));
        Self {
            sessions,
            is_observed,
            beads,
            queue,
            trips,
            delegated,
            problems,
        }
    }
}

/// The view of a session that `bdm` cannot observe.
fn recorded(session: crate::AgentSession) -> SessionView {
    SessionView {
        status: match session.ended_at {
            Some(_) => AgentStatus::Exited {
                code: session.exit_code,
            },
            None => AgentStatus::Unknown,
        },
        last_activity: session.ended_at.unwrap_or_else(|| session.run_started_at()),
        session,
        attached: false,
        worktree_state: None,
        root_changes: None,
        pane_title: None,
    }
}

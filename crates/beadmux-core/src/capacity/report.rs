//! The snapshot with the agents that work now: the content of `bdm capacity`
//! and of the Capacity window. The limits are of the account of a login. The
//! agents are the sessions of this machine that use a slot ([`crate::slots`]).

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde::Serialize;

use super::{Missing, Reason, Snapshot, Unavailable, snapshot};
use crate::paths::Paths;
use crate::slots::Room;

/// The limits and the agents that work.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Report {
    #[serde(flatten)]
    pub snapshot: Snapshot,
    /// `None`: not known. This does not mean that no agent works.
    pub workers: Option<Workers>,
    /// The reason for an unknown value outside `providers`.
    pub unavailable: Vec<Unavailable>,
}

/// The agent sessions that use a slot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Workers {
    /// The sessions of this project.
    pub project: WorkerCount,
    /// The sessions of all projects of this machine, with those of `project`.
    pub machine: WorkerCount,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WorkerCount {
    /// All sessions, with `starting`: the number of `bdm slots`.
    pub used: usize,
    /// The starts that are not complete. Their agent is not known yet.
    pub starting: usize,
    /// The other sessions, by the id of the agent definition.
    pub by_agent: BTreeMap<String, usize>,
}

impl From<&Room> for Workers {
    fn from(room: &Room) -> Self {
        let by_agent = |own: bool| {
            let mut counts = BTreeMap::new();
            for user in &room.agents {
                if !own || user.project == room.project {
                    *counts.entry(user.agent.clone()).or_default() += 1;
                }
            }
            counts
        };
        Self {
            project: WorkerCount {
                used: room.project_used(),
                starting: room.project_starting,
                by_agent: by_agent(true),
            },
            machine: WorkerCount {
                used: room.used(),
                starting: room.starting,
                by_agent: by_agent(false),
            },
        }
    }
}

impl Report {
    /// Reads the stored limits. It starts no program. It blocks the thread.
    pub fn read(paths: &Paths, workers: Result<Workers, Reason>, now: DateTime<Utc>) -> Self {
        let mut missing = Missing(Vec::new());
        let workers = workers
            .map_err(|reason| missing.add("workers", reason))
            .ok();
        Self {
            snapshot: snapshot(paths, now),
            workers,
            unavailable: missing.0,
        }
    }
}

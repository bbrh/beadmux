//! The number of agents of each kind in each state, from the reply of
//! `bdm ls --json`, and the number of beads, from that of `bdm beads --json`.

use std::ops::Add;

use serde::de::IgnoredAny;
use serde::{Deserialize, Deserializer};

/// The live agents of one target. An exited session is not live.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Agents {
    /// The project sessions.
    pub project: AgentCounts,
    /// The agents that work on a bead, and each session whose kind the reply
    /// does not tell.
    pub beads: AgentCounts,
    /// The agents that review a pull request or a branch.
    pub reviews: AgentCounts,
}

/// The number of agents in each state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AgentCounts {
    pub waiting: usize,
    pub running: usize,
    pub starting: usize,
    pub idle: usize,
    /// The agents whose state the guest does not know, and those with a state
    /// that this version of the bridge does not know.
    pub unknown: usize,
}

/// The reply is not the JSON of the command. The error has no details, because
/// they can contain text of the guest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum InvalidReply {
    #[error("the reply is not the JSON of `bdm ls --json`")]
    Agents,
    #[error("the reply is not the JSON of `bdm resources --json` that this bdm-bridge knows")]
    Resources,
    #[error("the reply is not the JSON of `bdm beads --json` that this bdm-bridge knows")]
    Beads,
    #[error("the reply is not the JSON of `bdm run summary --json` that this bdm-bridge knows")]
    Runs,
    #[error("the reply is not the JSON of `bdm course summary --json` that this bdm-bridge knows")]
    Voyages,
    #[error("the reply is not the JSON of `bdm capacity --json` that this bdm-bridge knows")]
    Capacity,
}

/// The version of the JSON of `bdm beads --json` that the bridge knows.
const BEADS_VERSION: u32 = 1;

/// The number of beads of each status. docs/guide.md gives their meaning.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct BeadCounts {
    version: u32,
    pub ready: u64,
    pub in_progress: u64,
    pub blocked: u64,
    pub open: u64,
    pub deferred: u64,
    pub closed: u64,
}

impl BeadCounts {
    /// Reads `reply`, the output of `bdm beads --json`.
    pub fn parse(reply: &[u8]) -> Result<Self, InvalidReply> {
        serde_json::from_slice(reply)
            .ok()
            .filter(|counts: &Self| counts.version == BEADS_VERSION)
            .ok_or(InvalidReply::Beads)
    }
}

/// One session. All other fields stay in the reply.
#[derive(Deserialize)]
struct Session {
    status: Status,
    #[serde(default, deserialize_with = "field")]
    bead_id: Field,
    /// The number of the pull request of a review.
    #[serde(default, deserialize_with = "field")]
    review: Field,
    /// The branch of a review without a pull request. An older `bdm` has no
    /// such review and no such field.
    #[serde(default, deserialize_with = "field")]
    review_branch: Field,
    /// The run of a validation session, which is not a project session.
    #[serde(default, deserialize_with = "field")]
    checks_run: Field,
}

/// What a field of a session tells, without its value.
#[derive(Default, PartialEq, Eq)]
enum Field {
    #[default]
    Absent,
    Null,
    Set,
}

fn field<'de, D: Deserializer<'de>>(value: D) -> Result<Field, D::Error> {
    Ok(match Option::<IgnoredAny>::deserialize(value)? {
        Some(_) => Field::Set,
        None => Field::Null,
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Status {
    Waiting,
    Running,
    Starting,
    Idle,
    Exited,
    #[serde(other)]
    Unknown,
}

/// The name of each session in `reply` that waits for the operator, when the
/// reply tells it. The names are text of the guest.
pub(crate) fn waiting_sessions(reply: &[u8]) -> Vec<Option<String>> {
    #[derive(Deserialize)]
    struct Named {
        status: Status,
        #[serde(default)]
        session: Option<String>,
    }
    let sessions: Vec<Named> = serde_json::from_slice(reply).unwrap_or_default();
    let waiting = sessions.into_iter();
    let waiting = waiting.filter(|session| matches!(session.status, Status::Waiting));
    waiting.map(|session| session.session).collect()
}

impl Agents {
    /// Counts the sessions in `reply`, the output of `bdm ls --json`.
    pub fn parse(reply: &[u8]) -> Result<Self, InvalidReply> {
        let sessions: Vec<Session> =
            serde_json::from_slice(reply).map_err(|_| InvalidReply::Agents)?;
        let mut agents = Self::default();
        for session in sessions {
            let counts = agents.kind_of(&session);
            let count = match session.status {
                Status::Waiting => &mut counts.waiting,
                Status::Running => &mut counts.running,
                Status::Starting => &mut counts.starting,
                Status::Idle => &mut counts.idle,
                Status::Unknown => &mut counts.unknown,
                Status::Exited => continue,
            };
            *count += 1;
        }
        Ok(agents)
    }

    /// The counts for the kind of `session`.
    fn kind_of(&mut self, session: &Session) -> &mut AgentCounts {
        if session.review == Field::Set || session.review_branch == Field::Set {
            &mut self.reviews
        } else if session.bead_id == Field::Null
            && session.review == Field::Null
            && session.checks_run != Field::Set
        {
            &mut self.project
        } else {
            &mut self.beads
        }
    }

    /// All agents that are not project sessions.
    pub fn workers(&self) -> AgentCounts {
        self.beads + self.reviews
    }

    pub fn all(&self) -> AgentCounts {
        self.project + self.workers()
    }
}

impl Add for AgentCounts {
    type Output = Self;

    fn add(self, other: Self) -> Self {
        Self {
            waiting: self.waiting + other.waiting,
            running: self.running + other.running,
            starting: self.starting + other.starting,
            idle: self.idle + other.idle,
            unknown: self.unknown + other.unknown,
        }
    }
}

//! The number of agents in each state, from the reply of `bdm ls --json`.

use serde::Deserialize;

/// The live agents of one target. An exited session is not live.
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
}

/// One session. All other fields stay in the reply.
#[derive(Deserialize)]
struct Session {
    status: Status,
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

impl AgentCounts {
    /// Counts the sessions in `reply`, the output of `bdm ls --json`.
    pub fn parse(reply: &[u8]) -> Result<Self, InvalidReply> {
        let sessions: Vec<Session> =
            serde_json::from_slice(reply).map_err(|_| InvalidReply::Agents)?;
        let mut counts = Self::default();
        for session in sessions {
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
        Ok(counts)
    }
}

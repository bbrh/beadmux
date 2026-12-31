//! The voyages of a project, from the reply of `bdm course summary --json`
//! (docs/guide.md). The bridge only reads them.

use serde::Deserialize;

use crate::summary::{InvalidReply, waiting_sessions};

/// The version of the JSON form that the bridge knows.
const VERSION: u32 = 1;

/// The running and the waiting voyages of a project, and the count of those
/// that ended.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Voyages {
    version: u32,
    /// Those that need the operator are first. The texts are of the guest.
    pub voyages: Vec<Voyage>,
    /// The open voyages that are not in the list.
    pub more: u64,
    /// The voyages that ended in the last 24 hours.
    pub finished: u64,
    pub failed: u64,
    /// The records that the `bdm` of the guest cannot read.
    pub unreadable: u64,
}

/// One voyage. All other fields stay in the reply.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Voyage {
    pub issue: Option<String>,
    pub phase: Phase,
    pub need: Option<Need>,
    pub navpoint: String,
    pub step: u64,
    pub steps: u64,
    pub attempt: u64,
    pub reason: Option<String>,
    session: Option<String>,
    pub implementation_finished: bool,
    /// The session of the voyage is one of the agents that wait.
    #[serde(skip)]
    is_waiting_agent: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Phase {
    Running,
    Waiting,
    /// A phase that this version of the bridge does not know.
    #[serde(other)]
    Unknown,
}

/// What a voyage needs from the operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Need {
    /// A dialog of the provider in an agent session.
    Dialog,
    Decision,
    Inspect,
    Paused,
    /// A need that this version of the bridge does not know.
    #[serde(other)]
    Unknown,
}

impl Voyage {
    /// The operator must do something, and no count of the agents tells it.
    pub fn is_attention(&self) -> bool {
        self.needs_operator() && !self.is_waiting_agent
    }

    /// The operator must do something. A pause was their own choice.
    pub fn needs_operator(&self) -> bool {
        self.need.is_some_and(|need| need != Need::Paused)
    }

    pub fn label(&self) -> &'static str {
        match (self.need, self.phase) {
            (Some(Need::Dialog), _) => "dialog in the session",
            (Some(Need::Decision), _) => "needs a decision",
            (Some(Need::Inspect), _) => "needs an inspection",
            (Some(Need::Paused), _) => "paused",
            (Some(Need::Unknown), _) | (None, Phase::Waiting) => "waiting",
            (None, Phase::Running) => "running",
            (None, Phase::Unknown) => "unknown state",
        }
    }
}

impl Voyages {
    /// Reads `reply`, the output of `bdm course summary --json`. `agents` is
    /// the output of `bdm ls --json` of the same check.
    pub fn parse(reply: &[u8], agents: &[u8]) -> Result<Self, InvalidReply> {
        let mut voyages: Self = serde_json::from_slice(reply)
            .ok()
            .filter(|voyages: &Self| voyages.version == VERSION)
            .ok_or(InvalidReply::Voyages)?;
        let waiting = waiting_sessions(agents);
        for voyage in &mut voyages.voyages {
            let session = voyage.session.as_ref();
            voyage.is_waiting_agent = session.is_some_and(|name| waiting.contains(name));
        }
        Ok(voyages)
    }

    /// The voyages that [`Voyage::is_attention`] tells.
    pub fn attention(&self) -> usize {
        self.voyages.iter().filter(|v| v.is_attention()).count()
    }
}

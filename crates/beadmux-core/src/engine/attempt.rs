//! The attempts of a step: the limit, and the decision after an interruption.

use super::Outcome;

/// The number of the next attempt. `None`: `used` attempts are all that
/// `allowed` permits.
pub fn next_attempt(used: u32, allowed: u32) -> Option<u32> {
    (used < allowed).then(|| used + 1)
}

/// The one rule of a limit of work at the same time: the agents of the machine
/// and of a project, and the workers of a coordinated run.
pub fn is_full(used: usize, limit: u8) -> bool {
    used >= usize::from(limit)
}

/// The report of a step about its operation. Only trusted adapters construct
/// reports. Agent text is evidence.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Report {
    pub outcome: Outcome,
    pub evidence: Vec<String>,
    /// The agent session of the operation.
    pub session: Option<String>,
}

/// One thing that an adapter looked for.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Found {
    /// The adapter looked, and the thing does not exist.
    No,
    Yes(String),
    /// The adapter cannot tell. The text gives the reason.
    Unknown(String),
}

/// What an operation left after its owner stopped.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Observed {
    /// The live agent session or check process of this operation. An idle
    /// session is a live one, and never a result. A session that ended
    /// without a result is `Unknown`.
    pub session: Found,
    /// The effect outside the session: the bead, the commit, the pushed
    /// branch or the pull request.
    pub effect: Found,
    /// The stored result of exactly this operation.
    pub result: Option<Report>,
}

/// What follows after an interrupted operation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Recovery {
    /// The operation has this result. Use it, and do not run it again.
    Reuse(Report),
    /// The operation runs in this session. Connect to it.
    Follow(String),
    /// The operation left nothing. The step can run.
    Repeat,
    /// The facts do not tell what the operation did. The operator looks
    /// first. The text gives the reason.
    Inspect(String),
}

impl Observed {
    /// The one rule of the recovery. A doubt never gives a second launch.
    pub fn recovery(self) -> Recovery {
        match self {
            Self {
                result: Some(report),
                ..
            } => Recovery::Reuse(report),
            Self {
                session: Found::Unknown(why),
                ..
            }
            | Self {
                effect: Found::Unknown(why),
                ..
            } => Recovery::Inspect(why),
            Self {
                session: Found::Yes(session),
                ..
            } => Recovery::Follow(session),
            Self {
                effect: Found::Yes(effect),
                ..
            } => Recovery::Inspect(format!("{effect} exists without a result")),
            Self { .. } => Recovery::Repeat,
        }
    }
}

//! The run record of a delegated run and its store.
//!
//! Each run has the directory `<data>/projects/<hash>/runs/<run id>/` with
//! these files:
//!
//! - `run.json`: the run record ([`RunRecord`]).
//! - `brief.md`: the instructions that the coordinator reads.
//! - `proposal.toml`: the proposal of a plan run.
//! - `deliver.json` and `deliver.lock`: the proposal of a deliver run
//!   ([`deliver`](super::deliver)).
//! - `run.lock` and `step.lock`: lock files.
//!
//! The record is in the data directory of `bdm`, not in the project. Thus a
//! checkout cannot change the scope or the limits of a run.
//!
//! Each write of the record takes an exclusive lock on `run.lock`, reads the
//! file, changes the record, writes a temporary file and renames it, as the
//! session store does. A step that has more than one write, for example a
//! dispatch, also holds `step.lock` from its start to its end
//! ([`RunStore::lock_steps`]). Thus two processes never dispatch the same
//! run at the same time. The store functions block the thread. Async code
//! calls the `_async` functions.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use chrono::{DateTime, SubsecRound as _, Utc};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::route::Route;
use super::{DelegateError, Result};
use crate::error::{CoreError, io_err};
use crate::flock::Flock;
use crate::fsutil::{read_optional, write_json};
use crate::paths::Paths;
use crate::routing::RoutingConfig;
use crate::session::model::AgentSession;

/// The version of the run record that this program writes. Version 1 has no
/// session identities, no attempts, no decision references and no visit.
pub const RUN_VERSION: u32 = 2;
/// The version of the record of a run with [`RunRecord::routing`]. A `bdm`
/// without this field refuses the record. Else it would start each worker with
/// the fixed choice.
pub const ROUTED_RUN_VERSION: u32 = 3;
/// The file name of the instructions of the coordinator in a run directory.
pub const BRIEF_FILE: &str = "brief.md";
/// The file name of the proposal of a plan run in a run directory.
pub const PROPOSAL_FILE: &str = "proposal.toml";

const RUN_ID_PREFIX: &str = "run-";
/// The number of hexadecimal characters of a run id.
const RUN_ID_HEX: usize = 8;
const RECORD_FILE: &str = "run.json";
const RECORD_LOCK: &str = "run.lock";
const STEP_LOCK: &str = "step.lock";
const CREATE_LOCK: &str = "create.lock";
/// A new run id that is in use gives a new try. So many tries are enough.
const ID_TRIES: usize = 16;

/// Returns true when `text` is a run id: `run-` and 8 lowercase hexadecimal
/// characters. Each run id from the command line goes through this check
/// before it becomes a part of a path.
pub fn is_valid_run_id(text: &str) -> bool {
    text.strip_prefix(RUN_ID_PREFIX).is_some_and(|hex| {
        hex.len() == RUN_ID_HEX
            && hex
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

fn new_run_id() -> String {
    let hex = Uuid::new_v4().simple().to_string();
    format!("{RUN_ID_PREFIX}{}", &hex[..RUN_ID_HEX])
}

/// What the coordinator of a run does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunMode {
    /// The coordinator proposes beads. The run starts no session.
    Plan,
    /// The coordinator supervises workers on the beads of the scope.
    Implement,
    /// The coordinator makes one reviewed proposal from the verified beads
    /// of an implement run that ended ([`deliver`](super::deliver)).
    Deliver,
}

impl RunMode {
    /// The name in the record, in the output and on the command line.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Plan => "plan",
            Self::Implement => "implement",
            Self::Deliver => "deliver",
        }
    }
}

/// The state of a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunState {
    /// The run can start workers.
    Active,
    /// The operator paused the run: it starts no worker and sends no retry.
    /// The workers that run continue.
    Paused,
    /// The run ended with a handoff to the operator.
    HandedOff,
}

impl RunState {
    /// The name in the record and in the output.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Paused => "paused",
            Self::HandedOff => "handed_off",
        }
    }

    /// Returns true for a run that is not ended: active or paused.
    pub fn is_open(self) -> bool {
        matches!(self, Self::Active | Self::Paused)
    }
}

/// The beads that a run can work on. The operator approves the scope at the
/// start of the run, and it does not change after that.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunScope {
    /// The epic of the run. An implement run can work on its descendants
    /// that are not epics. A plan run proposes children for it.
    #[serde(default)]
    pub epic: Option<String>,
    /// The beads that the operator named. An implement run can work on
    /// them, also without an epic.
    #[serde(default)]
    pub beads: Vec<String>,
}

/// The limits of one run. They apply to this run only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunLimits {
    /// The largest number of beads in the state [`BeadState::Running`] at
    /// one time.
    pub max_workers: u8,
    /// The largest number of starts and retries of one bead.
    pub max_attempts: u8,
}

/// The agent choice of the coordinator or of the workers of a run. `None`
/// in a field: the settings decide, as for a manual start.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunAgent {
    /// The id of the agent definition.
    #[serde(default)]
    pub agent: Option<String>,
    /// The model of the agent.
    #[serde(default)]
    pub model: Option<String>,
    /// The effort level of the agent.
    #[serde(default)]
    pub effort: Option<String>,
}

/// The state of one bead in a run. A bead of the scope without an entry is
/// not started.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BeadState {
    /// The run claimed the bead and started a worker. The bead keeps this
    /// state until a verify, also when the worker is idle or exited.
    Running,
    /// The coordinator checked the result and the tests, and the facts of
    /// `bdm` agree. Only this state counts as success.
    Verified,
    /// A launch or a check failed. A retry is possible below the limit of
    /// attempts.
    Failed,
    /// The bead needs the operator: the attempts are spent, or the
    /// coordinator is not sure.
    Escalated,
    /// The operator took the bead over. The run does not touch it again, but
    /// the operator can verify it for the proposal of a deliver run.
    Manual,
}

impl BeadState {
    /// The name in the record and in the output.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Verified => "verified",
            Self::Failed => "failed",
            Self::Escalated => "escalated",
            Self::Manual => "manual",
        }
    }
}

/// The identity of one agent session. A session name is free again after a
/// removal (ARCHITECTURE 8.20), so a name alone does not identify a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionIdentity {
    /// The session name.
    pub name: String,
    /// The time of the first start in the session record
    /// ([`AgentSession::created_at`]). A resume keeps it, and a later
    /// session with the same name has another value. `None`: the identity
    /// is unknown, for example in a run record of version 1.
    #[serde(default)]
    pub started_at: Option<DateTime<Utc>>,
    /// The session id of the agent for a resume, when `bdm` knows it. Some
    /// agents give it later, so a missing or different id proves nothing.
    #[serde(default)]
    pub resume_id: Option<String>,
}

impl SessionIdentity {
    /// The identity of the session with the record `session`.
    pub fn of(session: &AgentSession) -> Self {
        Self {
            name: session.name.clone(),
            started_at: Some(session.created_at),
            resume_id: session.agent_session_id.clone(),
        }
    }

    /// The unknown identity of a session that has only a name.
    pub fn unknown(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            started_at: None,
            resume_id: None,
        }
    }

    /// Returns true when the identity is known.
    pub fn is_known(&self) -> bool {
        self.started_at.is_some()
    }

    /// Returns true when the two are certainly the same session: the name is
    /// the same, and the start time or the agent session id is the same. When
    /// a live session lost its record, `bdm` makes a new record with the start
    /// time of tmux, and only the id is the same. An unknown identity is the
    /// same as no session.
    pub fn is_same(&self, other: &Self) -> bool {
        self.is_known()
            && other.is_known()
            && self.name == other.name
            && (self.started_at == other.started_at
                || (self.resume_id.is_some() && self.resume_id == other.resume_id))
    }
}

/// How an attempt gives work to a worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttemptKind {
    /// The start of a new worker session.
    Start,
    /// A follow-up prompt to a worker session.
    Retry,
}

/// The last step of an attempt that the record knows. The run writes an
/// intent before each external action, and the completion after it. After a
/// crash, an intent shows an action that was possibly done. An intent is
/// never success.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttemptPhase {
    /// Intent: the run claims the bead.
    Claiming,
    /// The run claimed the bead. No launch started.
    Claimed,
    /// Intent: the run launches the worker.
    Launching,
    /// The worker started.
    Launched,
    /// Intent: the run sends the follow-up prompt.
    Prompting,
    /// The worker got the follow-up prompt.
    Prompted,
    /// The attempt ended with an error before the worker got its work.
    Failed,
}

impl AttemptPhase {
    /// The name in the record and in the output.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Claiming => "claiming",
            Self::Claimed => "claimed",
            Self::Launching => "launching",
            Self::Launched => "launched",
            Self::Prompting => "prompting",
            Self::Prompted => "prompted",
            Self::Failed => "failed",
        }
    }

    /// Returns true for an intent: the external action was possibly done.
    pub fn is_intent(self) -> bool {
        matches!(self, Self::Claiming | Self::Launching | Self::Prompting)
    }

    /// Returns true when the step that made the attempt did not come to its
    /// end: an intent, or a claim without a launch.
    pub fn is_open(self) -> bool {
        self.is_intent() || self == Self::Claimed
    }
}

/// The outcome of a check of the coordinator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckOutcome {
    /// The check passed, and the facts of `bdm` agreed.
    Passed,
    /// The check failed.
    Failed,
}

/// The check of the result of one attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttemptCheck {
    /// The outcome.
    pub outcome: CheckOutcome,
    /// The time of the check.
    pub at: DateTime<Utc>,
}

/// One attempt of a run on a bead.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attempt {
    /// The number of the attempt, from 1. An attempt that did not count
    /// ([`BeadEntry::attempts`]) gives its number to the next one.
    pub number: u8,
    /// How the attempt gives work to the worker.
    pub kind: AttemptKind,
    /// The last step that the record knows.
    pub phase: AttemptPhase,
    /// The time of `phase` from the clock of the machine. In the phase
    /// [`AttemptPhase::Launching`], a worker of this attempt starts after
    /// this time.
    pub phase_at: DateTime<Utc>,
    /// The worker session. `None` until the launch worked.
    #[serde(default)]
    pub session: Option<SessionIdentity>,
    /// The worktree of the worker.
    #[serde(default)]
    pub worktree: Option<PathBuf>,
    /// The branch of the worker.
    #[serde(default)]
    pub branch: Option<String>,
    /// The head of the worktree at the start of the attempt. An attempt that
    /// starts a worker again in its worktree has the commit where the work on
    /// the bead started. In the phase [`AttemptPhase::Launching`], it is the
    /// commit of the start point. `None`: not known, or, in that phase, a
    /// start at the base.
    #[serde(default)]
    pub base_commit: Option<String>,
    /// The head of the worktree at the check. `None`: no check, or not
    /// known.
    #[serde(default)]
    pub result_commit: Option<String>,
    /// The check of the result. `None`: no check.
    #[serde(default)]
    pub check: Option<AttemptCheck>,
    /// The choice of the worker in a routed run. In another run, the file does
    /// not have the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<Route>,
}

impl Attempt {
    /// An attempt without a session in the phase `phase`.
    pub fn new(number: u8, kind: AttemptKind, phase: AttemptPhase, at: DateTime<Utc>) -> Self {
        Self {
            number,
            kind,
            phase,
            phase_at: at,
            session: None,
            worktree: None,
            branch: None,
            base_commit: None,
            result_commit: None,
            check: None,
            route: None,
        }
    }

    /// Goes to the phase `phase` at the time `at`.
    pub fn enter(&mut self, phase: AttemptPhase, at: DateTime<Utc>) {
        self.phase = phase;
        self.phase_at = at;
    }
}

/// A question of the run to the operator: a reference to its decision
/// record (ARCHITECTURE 8.22). Beads keeps the text, the state and the
/// answer. A record that is answered or closed is not pending.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecisionRef {
    /// The bead id of the decision record.
    pub record: String,
    /// The bead that the question is about.
    #[serde(default)]
    pub bead: Option<String>,
    /// The time of the question.
    pub asked_at: DateTime<Utc>,
}

/// An open escalation of a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Escalation<'a> {
    /// The bead that needs the operator.
    pub bead: &'a str,
    /// The reason. The text can come from an agent: it is untrusted.
    pub note: Option<&'a str>,
    /// The time of the escalation.
    pub at: DateTime<Utc>,
}

/// The decision of the operator that the branch of a manual bead does not hold
/// the beads that depend on it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchRelease {
    /// The head of the branch at the release. The release is only for this
    /// head: a later commit holds again.
    pub commit: String,
    /// The time of the release.
    pub at: DateTime<Utc>,
}

/// What a run knows about one bead that it touched.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BeadEntry {
    /// The state of the bead in the run.
    pub state: BeadState,
    /// The number of starts and retries that count for the limit of
    /// attempts. An attempt counts from the intent of its launch or of its
    /// prompt.
    pub attempts: u8,
    /// The name of the worker session of the last attempt. `None` when no
    /// launch worked. [`BeadEntry::identity`] gives its identity.
    #[serde(default)]
    pub session: Option<String>,
    /// The names of the worker sessions of all attempts, the oldest first.
    #[serde(default)]
    pub sessions: Vec<String>,
    /// The attempts, the oldest first. The attempts that a `bdm` with the
    /// record version 1 made are not in the list.
    #[serde(default)]
    pub history: Vec<Attempt>,
    /// The worktree of the worker.
    #[serde(default)]
    pub worktree: Option<PathBuf>,
    /// The branch of the worker.
    #[serde(default)]
    pub branch: Option<String>,
    /// The commit of the branch at the verify. A dependent worker starts
    /// from it.
    #[serde(default)]
    pub commit: Option<String>,
    /// The reason of a failure or of an escalation, or the note of a
    /// verify. The text can come from an agent: it is untrusted.
    #[serde(default)]
    pub note: Option<String>,
    /// The release of the branch of a manual bead. `None`: no release. Then
    /// the file does not have the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub released: Option<BranchRelease>,
    /// The time of the last change of the entry.
    pub updated_at: DateTime<Utc>,
}

impl BeadEntry {
    /// An entry in `state` without an attempt and without a session.
    pub fn new(state: BeadState, now: DateTime<Utc>) -> Self {
        Self {
            state,
            attempts: 0,
            session: None,
            sessions: Vec::new(),
            history: Vec::new(),
            worktree: None,
            branch: None,
            commit: None,
            note: None,
            released: None,
            updated_at: now,
        }
    }

    /// The identity of the worker session [`BeadEntry::session`]: unknown
    /// when no attempt recorded it.
    pub fn identity(&self) -> Option<SessionIdentity> {
        let name = self.session.as_deref()?;
        let recorded = self
            .history
            .iter()
            .rev()
            .filter_map(|attempt| attempt.session.as_ref())
            .find(|session| session.name == name);
        Some(
            recorded
                .cloned()
                .unwrap_or_else(|| SessionIdentity::unknown(name)),
        )
    }

    /// The choice of the worker session [`BeadEntry::session`]. `None` also in
    /// a run that is not routed.
    pub fn route(&self) -> Option<&Route> {
        let name = self.session.as_deref()?;
        let of_worker = |attempt: &&Attempt| {
            let session = attempt.session.as_ref();
            session.is_some_and(|session| session.name == name)
        };
        self.history.iter().rev().find(of_worker)?.route.as_ref()
    }

    /// The last attempt when its step did not come to its end
    /// ([`AttemptPhase::is_open`]).
    pub fn open_attempt(&self) -> Option<&Attempt> {
        self.history
            .last()
            .filter(|attempt| attempt.phase.is_open())
    }
}

/// The run record: what the operator approved, and what the run did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunRecord {
    /// The version of the record ([`RUN_VERSION`] or [`ROUTED_RUN_VERSION`]).
    pub version: u32,
    /// The run id, for example `run-1a2b3c4d`.
    pub id: String,
    /// What the coordinator does.
    pub mode: RunMode,
    /// The id of the implement run whose beads a deliver run delivers.
    /// `None` in the other modes. Then the file does not have the field, so
    /// a record of an older `bdm` does not change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_run: Option<String>,
    /// The state of the run.
    pub state: RunState,
    /// The outcome that the operator wants, in the words of the operator.
    pub goal: String,
    /// The beads that the run can work on.
    pub scope: RunScope,
    /// The limits of this run.
    pub limits: RunLimits,
    /// The agent choice of the coordinator.
    #[serde(default)]
    pub coordinator: RunAgent,
    /// The session name of the coordinator. `None` until its start worked.
    /// [`RunRecord::coordinator_identity`] gives its identity.
    #[serde(default)]
    pub coordinator_session: Option<String>,
    /// The identity of the coordinator session. `None`: unknown.
    #[serde(default)]
    pub coordinator_start: Option<SessionIdentity>,
    /// Intent: a start of a coordinator began at this time, and the record
    /// does not have its session. `None`: no start is open.
    #[serde(default)]
    pub coordinator_intent: Option<DateTime<Utc>>,
    /// The coordinators before the current one, the oldest first. They are
    /// the owners of the workers that they started.
    #[serde(default)]
    pub replaced: Vec<SessionIdentity>,
    /// The agent choice of the workers.
    #[serde(default)]
    pub worker: RunAgent,
    /// The policy that the operator approved for the choice of a profile for
    /// each bead ([`super::route`]). It does not change after the start, and
    /// the run then does not use [`RunRecord::worker`]. `None`: each worker
    /// has the fixed choice, and the file does not have the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routing: Option<RoutingConfig>,
    /// The `bd` actor that claims the beads of the run.
    pub claimant: String,
    /// The project root of the run.
    pub project_root: PathBuf,
    /// The time of the start of the run.
    pub created_at: DateTime<Utc>,
    /// The time of the last change of the record.
    pub updated_at: DateTime<Utc>,
    /// The time of the handoff.
    #[serde(default)]
    pub ended_at: Option<DateTime<Utc>>,
    /// A note about the end of the run, for example that the coordinator
    /// did not start.
    #[serde(default)]
    pub note: Option<String>,
    /// The beads that the run touched, by bead id.
    #[serde(default)]
    pub beads: BTreeMap<String, BeadEntry>,
    /// The beads of an applied proposal: the proposal key and the bead id.
    #[serde(default)]
    pub applied: BTreeMap<String, String>,
    /// The questions of the run in the decision inbox, the oldest first.
    #[serde(default)]
    pub decisions: Vec<DecisionRef>,
    /// The time of the last visit of the operator
    /// ([`RunStore::record_visit`]).
    #[serde(default)]
    pub last_visit: Option<DateTime<Utc>>,
}

impl RunRecord {
    /// Returns true for a run that is not ended.
    pub fn is_open(&self) -> bool {
        self.state.is_open()
    }

    /// The number of beads in the state [`BeadState::Running`]. Each one
    /// holds a worker slot of [`RunLimits::max_workers`].
    pub fn running(&self) -> usize {
        self.beads
            .values()
            .filter(|entry| entry.state == BeadState::Running)
            .count()
    }

    /// The bead of the worker session `session`: the bead whose entry has
    /// this session in one of its attempts.
    pub fn bead_of_session(&self, session: &str) -> Option<&str> {
        self.beads
            .iter()
            .find(|(_, entry)| entry.sessions.iter().any(|name| name == session))
            .map(|(bead, _)| bead.as_str())
    }

    /// Records the coordinator session. The coordinator before it goes to
    /// [`RunRecord::replaced`].
    pub fn set_coordinator(&mut self, identity: SessionIdentity) {
        self.replaced.extend(self.coordinator_identity());
        self.pin_coordinator(identity);
        self.coordinator_intent = None;
    }

    /// Records the identity of the session that is the coordinator already.
    pub(super) fn pin_coordinator(&mut self, identity: SessionIdentity) {
        self.coordinator_session = Some(identity.name.clone());
        self.coordinator_start = Some(identity);
    }

    /// The identity of the coordinator session. `None` until its start
    /// worked.
    pub fn coordinator_identity(&self) -> Option<SessionIdentity> {
        let name = self.coordinator_session.as_deref()?;
        let recorded = self.coordinator_start.as_ref();
        Some(
            recorded
                .filter(|identity| identity.name == name)
                .cloned()
                .unwrap_or_else(|| SessionIdentity::unknown(name)),
        )
    }

    /// All coordinators of the run: the current one, then the replaced ones.
    pub fn coordinators(&self) -> impl Iterator<Item = SessionIdentity> {
        self.coordinator_identity()
            .into_iter()
            .chain(self.replaced.iter().cloned())
    }

    /// Returns true when `session` is the coordinator of the run.
    ///
    /// The identity must be the recorded one. A record of version 1 has only
    /// the name. Then the session with this name is the coordinator when it
    /// started after the run. No replacement occurred in such a run, because
    /// a replacement records the identity.
    ///
    /// A deliver run has no recovery for now (bdd-qqlz), so its coordinator
    /// does not change. Then the session name is sufficient.
    pub fn is_coordinator(&self, session: &SessionIdentity) -> bool {
        self.coordinator_identity().is_some_and(|recorded| {
            if self.mode == RunMode::Deliver {
                recorded.name == session.name
            } else if recorded.is_known() {
                recorded.is_same(session)
            } else {
                recorded.name == session.name && session.started_at >= Some(self.created_at)
            }
        })
    }

    /// Returns true when `session` is possibly the coordinator of the run or
    /// a replaced one: the names are the same, and the identities are the
    /// same or one is unknown. It is for a refusal, never for a permission.
    pub fn is_possibly_coordinator(&self, session: &SessionIdentity) -> bool {
        self.is_coordinator(session)
            || self.coordinators().any(|known| {
                known.name == session.name
                    && (!known.is_known() || !session.is_known() || known.is_same(session))
            })
    }

    /// Returns true when the start of a coordinator is open, and `session` is
    /// possibly the session that it made. An unknown identity possibly is.
    pub fn is_possibly_new_coordinator(&self, session: &SessionIdentity) -> bool {
        let first = self
            .coordinator_session
            .is_none()
            .then_some(self.created_at);
        self.coordinator_intent.or(first).is_some_and(|began_at| {
            // `bdm` adopts a session without a record with the time of tmux,
            // which has full seconds.
            let began_at = began_at.trunc_subsecs(0);
            session.started_at.is_none_or(|at| at >= began_at)
        })
    }

    /// The beads that wait for the operator after an escalation, by bead id.
    pub fn escalations(&self) -> impl Iterator<Item = Escalation<'_>> {
        self.beads
            .iter()
            .filter(|(_, entry)| entry.state == BeadState::Escalated)
            // No step changes an escalated entry without a new escalation.
            .map(|(bead, entry)| Escalation {
                bead,
                note: entry.note.as_deref(),
                at: entry.updated_at,
            })
    }

    /// Returns true when a question with the run reference `run` from the
    /// agent session `session` is a question of this run. Without a run
    /// reference, the session must be a coordinator or a worker.
    pub fn asks(&self, run: Option<&str>, session: Option<&str>) -> bool {
        match (run, session) {
            (Some(run), _) => run == self.id,
            (None, Some(session)) => {
                self.coordinators().any(|known| known.name == session)
                    || self.bead_of_session(session).is_some()
            }
            (None, None) => false,
        }
    }
}

/// The version of a record, before the other fields.
#[derive(Deserialize)]
struct RecordVersion {
    version: u32,
}

/// The inputs of a new run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewRun {
    /// What the coordinator does.
    pub mode: RunMode,
    /// The implement run whose beads a deliver run delivers. `None` in the
    /// other modes.
    pub source_run: Option<String>,
    /// The outcome that the operator wants.
    pub goal: String,
    /// The beads that the run can work on.
    pub scope: RunScope,
    /// The limits of the run.
    pub limits: RunLimits,
    /// The agent choice of the coordinator.
    pub coordinator: RunAgent,
    /// The agent choice of the workers.
    pub worker: RunAgent,
    /// The approved policy of a routed run.
    pub routing: Option<RoutingConfig>,
    /// The `bd` actor that claims the beads of the run.
    pub claimant: String,
    /// The project root of the run.
    pub project_root: PathBuf,
}

/// An exclusive lock on the steps of one run. Drop releases the lock.
#[derive(Debug)]
pub struct StepLock {
    _lock: Flock,
}

/// The run records of one workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunStore {
    dir: PathBuf,
}

impl RunStore {
    /// Makes a store for an explicit directory.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// Makes the store of a workspace: `<data>/projects/<hash>/runs`.
    pub fn for_workspace(paths: &Paths, workspace: &Path) -> Self {
        Self::new(paths.runs_dir(workspace))
    }

    /// The directory of all runs of the workspace.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The directory of the run `id`. An `id` that is not a run id gives
    /// [`DelegateError::InvalidRunId`], so a text from the command line
    /// never selects a path outside the store.
    pub fn run_dir(&self, id: &str) -> Result<PathBuf> {
        if is_valid_run_id(id) {
            Ok(self.dir.join(id))
        } else {
            Err(DelegateError::InvalidRunId(id.to_owned()))
        }
    }

    /// The record file of the run `id`.
    pub fn record_file(&self, id: &str) -> Result<PathBuf> {
        Ok(self.run_dir(id)?.join(RECORD_FILE))
    }

    /// The file with the instructions of the coordinator of the run `id`.
    pub fn brief_file(&self, id: &str) -> Result<PathBuf> {
        Ok(self.run_dir(id)?.join(BRIEF_FILE))
    }

    /// The proposal file of the plan run `id`.
    pub fn proposal_file(&self, id: &str) -> Result<PathBuf> {
        Ok(self.run_dir(id)?.join(PROPOSAL_FILE))
    }

    /// Reads the record of the run `id`. A run without a record gives
    /// [`DelegateError::UnknownRun`]. The read does not take the lock: the
    /// rename makes each write atomic.
    ///
    /// A record of an older version gets the current version, and the next
    /// write stores it. What the older version does not have stays unknown. The
    /// version of a routed run without its policy gives
    /// [`DelegateError::NoPolicy`].
    pub fn load(&self, id: &str) -> Result<RunRecord> {
        let path = self.record_file(id)?;
        let Some(mut record) = read_versioned::<RunRecord>(&path, ROUTED_RUN_VERSION)? else {
            return Err(DelegateError::UnknownRun(id.to_owned()));
        };
        if record.version == ROUTED_RUN_VERSION && record.routing.is_none() {
            return Err(DelegateError::NoPolicy { id: id.to_owned() });
        }
        record.version = version_of(record.routing.as_ref());
        Ok(record)
    }

    /// Reads the record of each run, with its id. A directory without a
    /// record, for example of a start that stopped, is not a run.
    pub(crate) fn readings(&self) -> Result<Vec<(String, Result<RunRecord>)>> {
        let entries = match fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(io_err("read", &self.dir)(err).into()),
        };
        let mut readings = Vec::new();
        for entry in entries {
            let entry = entry.map_err(io_err("read", &self.dir))?;
            let name = entry.file_name();
            let Some(id) = name.to_str().filter(|id| is_valid_run_id(id)) else {
                continue;
            };
            match self.load(id) {
                Err(DelegateError::UnknownRun(_)) => {}
                read => readings.push((id.to_owned(), read)),
            }
        }
        Ok(readings)
    }

    /// Reads the records of all runs, the newest first. One bad record is an
    /// error, so that a second run cannot start next to it.
    pub fn list(&self) -> Result<Vec<RunRecord>> {
        let readings = self.readings()?.into_iter();
        let mut runs: Vec<RunRecord> = readings.map(|(_, read)| read).collect::<Result<_>>()?;
        runs.sort_by(|a, b| {
            b.created_at
                .cmp(&a.created_at)
                .then_with(|| b.id.cmp(&a.id))
        });
        Ok(runs)
    }

    /// The run of the workspace that is not ended, when there is one.
    pub fn open_run(&self) -> Result<Option<RunRecord>> {
        Ok(self.list()?.into_iter().find(RunRecord::is_open))
    }

    /// The run for a command: the run `id`, else the run that is not ended.
    /// Without both, the result is [`DelegateError::NoOpenRun`].
    pub fn resolve(&self, id: Option<&str>) -> Result<RunRecord> {
        match id {
            Some(id) => self.load(id),
            None => self.open_run()?.ok_or(DelegateError::NoOpenRun),
        }
    }

    /// Makes a new active run and writes its record. A workspace has at
    /// most one run that is not ended: a second one gives
    /// [`DelegateError::RunOpen`]. A lock makes the test and the write one
    /// step for all processes.
    pub fn create(&self, new: NewRun, now: DateTime<Utc>) -> Result<RunRecord> {
        let _lock = lock(&self.dir.join(CREATE_LOCK))?;
        if let Some(open) = self.open_run()? {
            return Err(DelegateError::RunOpen { id: open.id });
        }
        let mut id = new_run_id();
        for _ in 0..ID_TRIES {
            if !self.dir.join(&id).exists() {
                break;
            }
            id = new_run_id();
        }
        let record = RunRecord {
            version: version_of(new.routing.as_ref()),
            id,
            mode: new.mode,
            source_run: new.source_run,
            state: RunState::Active,
            goal: new.goal,
            scope: new.scope,
            limits: new.limits,
            coordinator: new.coordinator,
            coordinator_session: None,
            coordinator_start: None,
            coordinator_intent: None,
            replaced: Vec::new(),
            worker: new.worker,
            routing: new.routing,
            claimant: new.claimant,
            project_root: new.project_root,
            created_at: now,
            updated_at: now,
            ended_at: None,
            note: None,
            beads: BTreeMap::new(),
            applied: BTreeMap::new(),
            decisions: Vec::new(),
            last_visit: None,
        };
        self.write(&record)?;
        Ok(record)
    }

    /// Changes the record of the run `id` under an exclusive file lock.
    /// `change` gets the current record. The store writes the record, with
    /// `now` as the time of the change, only when `change` gives `Ok` and
    /// the record changed. Returns the value of `change`.
    pub fn update<T>(
        &self,
        id: &str,
        now: DateTime<Utc>,
        change: impl FnOnce(&mut RunRecord) -> Result<T>,
    ) -> Result<T> {
        let _lock = lock(&self.run_dir(id)?.join(RECORD_LOCK))?;
        let before = self.load(id)?;
        let mut record = before.clone();
        let value = change(&mut record)?;
        if record != before {
            record.updated_at = now;
            self.write(&record)?;
        }
        Ok(value)
    }

    /// Records a visit of the operator to the run `id` at the time `now`.
    /// An older time does not replace a newer one.
    pub fn record_visit(&self, id: &str, now: DateTime<Utc>) -> Result<()> {
        self.update(id, now, |record| {
            record.last_visit = record.last_visit.max(Some(now));
            Ok(())
        })
    }

    /// Adds the decision record `question` to the run of the workspace that
    /// is not ended, when the question is from this run ([`RunRecord::asks`]
    /// with `run` and `session`). A record that the run has already changes
    /// nothing.
    pub fn refer_decision(
        &self,
        run: Option<&str>,
        session: Option<&str>,
        question: DecisionRef,
        now: DateTime<Utc>,
    ) -> Result<()> {
        let Some(open) = self.open_run()?.filter(|open| open.asks(run, session)) else {
            return Ok(());
        };
        self.update(&open.id, now, |record| {
            let known = record.decisions.iter().any(|d| d.record == question.record);
            if record.is_open() && !known {
                record.decisions.push(question);
            }
            Ok(())
        })
    }

    /// Waits for the step lock of the run `id`. A command that reads the
    /// record, acts and writes the record holds this lock from its start to
    /// its end. [`RunStore::update`] uses a different lock, so the holder
    /// can call it.
    pub fn lock_steps(&self, id: &str) -> Result<StepLock> {
        let lock = lock(&self.run_dir(id)?.join(STEP_LOCK))?;
        Ok(StepLock { _lock: lock })
    }

    /// Returns true when a process holds the step lock of the run `id`
    /// ([`RunStore::lock_steps`]). The test makes no file and does not
    /// wait. The holder of the lock also gets `true`.
    pub fn is_step_active(&self, id: &str) -> Result<bool> {
        let path = self.run_dir(id)?.join(STEP_LOCK);
        let file = match File::open(&path) {
            Ok(file) => file,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(false),
            Err(err) => return Err(io_err("open", &path)(err).into()),
        };
        match file.try_lock_shared() {
            Ok(()) => Ok(false),
            Err(TryLockError::WouldBlock) => Ok(true),
            Err(TryLockError::Error(err)) => Err(io_err("lock", &path)(err).into()),
        }
    }

    fn write(&self, record: &RunRecord) -> Result<()> {
        write_record(&self.record_file(&record.id)?, record)
    }

    /// [`RunStore::load`] on a blocking thread.
    pub async fn load_async(&self, id: &str) -> Result<RunRecord> {
        let (store, id) = (self.clone(), id.to_owned());
        off_thread(move || store.load(&id)).await
    }

    /// [`RunStore::list`] on a blocking thread.
    pub async fn list_async(&self) -> Result<Vec<RunRecord>> {
        let store = self.clone();
        off_thread(move || store.list()).await
    }

    /// [`RunStore::open_run`] on a blocking thread.
    pub async fn open_run_async(&self) -> Result<Option<RunRecord>> {
        let store = self.clone();
        off_thread(move || store.open_run()).await
    }

    /// [`RunStore::resolve`] on a blocking thread.
    pub async fn resolve_async(&self, id: Option<&str>) -> Result<RunRecord> {
        let (store, id) = (self.clone(), id.map(str::to_owned));
        off_thread(move || store.resolve(id.as_deref())).await
    }

    /// [`RunStore::create`] on a blocking thread.
    pub async fn create_async(&self, new: NewRun, now: DateTime<Utc>) -> Result<RunRecord> {
        let store = self.clone();
        off_thread(move || store.create(new, now)).await
    }

    /// [`RunStore::update`] on a blocking thread.
    pub async fn update_async<T, F>(&self, id: &str, now: DateTime<Utc>, change: F) -> Result<T>
    where
        F: FnOnce(&mut RunRecord) -> Result<T> + Send + 'static,
        T: Send + 'static,
    {
        let (store, id) = (self.clone(), id.to_owned());
        off_thread(move || store.update(&id, now, change)).await
    }

    /// [`RunStore::record_visit`] on a blocking thread.
    pub async fn record_visit_async(&self, id: &str, now: DateTime<Utc>) -> Result<()> {
        let (store, id) = (self.clone(), id.to_owned());
        off_thread(move || store.record_visit(&id, now)).await
    }

    /// [`RunStore::refer_decision`] on a blocking thread.
    pub async fn refer_decision_async(
        &self,
        run: Option<&str>,
        session: Option<&str>,
        question: DecisionRef,
        now: DateTime<Utc>,
    ) -> Result<()> {
        let store = self.clone();
        let (run, session) = (run.map(str::to_owned), session.map(str::to_owned));
        off_thread(move || store.refer_decision(run.as_deref(), session.as_deref(), question, now))
            .await
    }

    /// [`RunStore::is_step_active`] on a blocking thread.
    pub async fn is_step_active_async(&self, id: &str) -> Result<bool> {
        let (store, id) = (self.clone(), id.to_owned());
        off_thread(move || store.is_step_active(&id)).await
    }

    /// [`RunStore::lock_steps`] on a blocking thread.
    pub async fn lock_steps_async(&self, id: &str) -> Result<StepLock> {
        let (store, id) = (self.clone(), id.to_owned());
        off_thread(move || store.lock_steps(&id)).await
    }
}

/// Only a routed run has the higher version, so an older `bdm` can still read
/// the other records.
fn version_of(routing: Option<&RoutingConfig>) -> u32 {
    match routing {
        Some(_) => ROUTED_RUN_VERSION,
        None => RUN_VERSION,
    }
}

/// Reads the JSON record `path`. A missing file gives `None`.
pub(super) fn read_record<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    match read_optional(path)? {
        Some(bytes) => parse_record(path, &bytes).map(Some),
        None => Ok(None),
    }
}

/// Reads the JSON record `path` when its version is not newer than
/// `supported`. A newer version can have other fields, so the version comes
/// before the other fields.
pub(crate) fn read_versioned<T: DeserializeOwned>(
    path: &Path,
    supported: u32,
) -> Result<Option<T>> {
    let Some(bytes) = read_optional(path)? else {
        return Ok(None);
    };
    let RecordVersion { version } = parse_record(path, &bytes)?;
    if version > supported {
        return Err(DelegateError::UnsupportedVersion {
            path: path.to_owned(),
            found: version,
            supported,
        });
    }
    parse_record(path, &bytes).map(Some)
}

fn parse_record<T: DeserializeOwned>(path: &Path, bytes: &[u8]) -> Result<T> {
    let record = serde_json::from_slice(bytes).map_err(|source| CoreError::Json {
        path: path.to_owned(),
        source,
    })?;
    Ok(record)
}

/// Writes the JSON record `path` with a temporary file and a rename.
pub(crate) fn write_record<T: Serialize>(path: &Path, record: &T) -> Result<()> {
    Ok(write_json(path, record)?)
}

/// Waits for an exclusive lock on the file `path`. Makes the file and its
/// directory. Drop releases the lock.
pub(crate) fn lock(path: &Path) -> Result<Flock> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(io_err("create directory", dir))?;
    }
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
        .map_err(io_err("open", path))?;
    loop {
        match file.lock() {
            Ok(()) => return Ok(Flock::new(file)),
            Err(err) if err.kind() == ErrorKind::Interrupted => {}
            Err(err) => return Err(io_err("lock", path)(err).into()),
        }
    }
}

/// Runs blocking store work on the blocking threads of tokio.
pub(crate) async fn off_thread<T, F>(work: F) -> Result<T>
where
    F: FnOnce() -> Result<T> + Send + 'static,
    T: Send + 'static,
{
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|err| CoreError::Task(err.to_string()))?
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    fn at(minute: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 20, 10, minute, 0).unwrap()
    }

    fn new_run(mode: RunMode) -> NewRun {
        NewRun {
            mode,
            source_run: None,
            goal: "Make the parser faster.".to_owned(),
            scope: RunScope {
                epic: Some("x-1".to_owned()),
                beads: vec!["x-7".to_owned()],
            },
            limits: RunLimits {
                max_workers: 2,
                max_attempts: 3,
            },
            coordinator: RunAgent {
                agent: Some("claude".to_owned()),
                ..RunAgent::default()
            },
            worker: RunAgent {
                agent: Some("codex".to_owned()),
                model: Some("m".to_owned()),
                effort: Some("high".to_owned()),
            },
            claimant: "Operator".to_owned(),
            project_root: PathBuf::from("/repo"),
            routing: None,
        }
    }

    fn store() -> (tempfile::TempDir, RunStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = RunStore::new(dir.path().join("runs"));
        (dir, store)
    }

    #[test]
    fn run_ids_have_a_fixed_form() {
        for _ in 0..20 {
            assert!(is_valid_run_id(&new_run_id()));
        }
        for bad in [
            "",
            "run-",
            "run-1234567",
            "run-123456789",
            "run-1234567G",
            "run-1234567A",
            "RUN-12345678",
            "run-../../ab",
            "../run-12345678",
            "run-1234/678",
            " run-12345678",
        ] {
            assert!(!is_valid_run_id(bad), "{bad:?}");
        }
        let (_dir, store) = store();
        for bad in ["..", "run-../../ab", "/etc"] {
            assert!(
                matches!(store.run_dir(bad), Err(DelegateError::InvalidRunId(id)) if id == bad)
            );
            assert!(matches!(
                store.load(bad),
                Err(DelegateError::InvalidRunId(_))
            ));
        }
        let dir = store.run_dir("run-0123abcd").unwrap();
        assert_eq!(dir, store.dir().join("run-0123abcd"));
        let brief = store.brief_file("run-0123abcd").unwrap();
        assert_eq!(brief, dir.join("brief.md"));
        let proposal = store.proposal_file("run-0123abcd").unwrap();
        assert_eq!(proposal, dir.join("proposal.toml"));
    }

    #[test]
    fn a_record_goes_to_the_file_and_comes_back() {
        let (_dir, store) = store();
        assert_eq!(store.list().unwrap(), Vec::new());
        assert_eq!(store.open_run().unwrap(), None);
        let run = store.create(new_run(RunMode::Implement), at(0)).unwrap();
        assert!(is_valid_run_id(&run.id));
        assert_eq!(run.version, RUN_VERSION);
        assert_eq!(run.state, RunState::Active);
        assert_eq!(run.coordinator_session, None);
        assert_eq!((run.created_at, run.updated_at), (at(0), at(0)));
        assert!(run.beads.is_empty() && run.applied.is_empty());

        let mut entry = BeadEntry::new(BeadState::Verified, at(2));
        entry.attempts = 2;
        entry.session = Some("bdm-x-2-2".to_owned());
        entry.sessions = vec!["bdm-x-2".to_owned(), "bdm-x-2-2".to_owned()];
        entry.worktree = Some(PathBuf::from("/repo/.bdm/worktrees/bdm-x-2"));
        entry.branch = Some("bead/x-2".to_owned());
        entry.commit = Some("0123abc".to_owned());
        entry.note = Some("The tests pass.".to_owned());
        let changed = store
            .update(&run.id, at(3), |record| {
                record.coordinator_session = Some("bdm-root-repo".to_owned());
                record.beads.insert("x-2".to_owned(), entry.clone());
                record
                    .applied
                    .insert("parser".to_owned(), "x-1.4".to_owned());
                Ok(record.beads.len())
            })
            .unwrap();
        assert_eq!(changed, 1);

        let loaded = store.load(&run.id).unwrap();
        assert_eq!(loaded.updated_at, at(3));
        assert_eq!(loaded.created_at, at(0));
        assert_eq!(loaded.coordinator_session.as_deref(), Some("bdm-root-repo"));
        assert_eq!(loaded.beads.get("x-2"), Some(&entry));
        assert_eq!(loaded.bead_of_session("bdm-x-2"), Some("x-2"));
        assert_eq!(loaded.bead_of_session("bdm-x-9"), None);
        assert_eq!(loaded.running(), 0);
        assert_eq!(loaded.worker.model.as_deref(), Some("m"));
        assert_eq!(store.list().unwrap(), vec![loaded.clone()]);
        assert_eq!(store.resolve(None).unwrap(), loaded);
        assert_eq!(store.resolve(Some(&run.id)).unwrap(), loaded);

        // The names in the file are a contract for other tools.
        let text = fs::read_to_string(store.record_file(&run.id).unwrap()).unwrap();
        for part in [
            "\"mode\": \"implement\"",
            "\"state\": \"active\"",
            "\"state\": \"verified\"",
            "\"max_workers\": 2",
            "\"max_attempts\": 3",
            "\"claimant\": \"Operator\"",
        ] {
            assert!(text.contains(part), "{part} in {text}");
        }
    }

    /// The bytes that `bdm` wrote for a run before the mode `deliver`.
    fn old_record(id: &str, mode: &str, rest: &str) -> String {
        format!(
            r#"{{
  "version": 1,
  "id": "{id}",
  "mode": "{mode}",
  "state": "handed_off",
  "goal": "Do the epic.",
  "scope": {{
    "epic": "x",
    "beads": []
  }},
  "limits": {{
    "max_workers": 2,
    "max_attempts": 3
  }},
  "coordinator": {{
    "agent": "claude",
    "model": null,
    "effort": null
  }},
  "coordinator_session": "bdm-root-repo",
  "worker": {{
    "agent": null,
    "model": null,
    "effort": null
  }},
  "claimant": "Operator",
  "project_root": "/repo",
  "created_at": "2026-12-20T10:00:00Z",
  "updated_at": "2026-12-20T10:05:00Z",
  "ended_at": "2026-12-20T10:05:00Z",
  "note": null,
{rest}
}}
"#
        )
    }

    /// Returns true when `new` has each value of `old`. An object of `new` can
    /// have more fields.
    fn has_all(new: &serde_json::Value, old: &serde_json::Value) -> bool {
        match (new, old) {
            (serde_json::Value::Object(new), serde_json::Value::Object(old)) => old
                .iter()
                .all(|(key, old)| new.get(key).is_some_and(|new| has_all(new, old))),
            _ => new == old,
        }
    }

    #[test]
    fn an_old_record_loads_and_saves_with_all_its_values() {
        let (_dir, store) = store();
        let plan = r#"  "beads": {},
  "applied": {
    "parser": "x.4"
  }"#;
        let implement = r#"  "beads": {
    "x.1": {
      "state": "verified",
      "attempts": 1,
      "session": "bdm-x_1",
      "sessions": [
        "bdm-x_1"
      ],
      "worktree": "/repo/.bdm/worktrees/bdm-x_1",
      "branch": "bead/x.1",
      "commit": "0123abc",
      "note": "The tests pass.",
      "updated_at": "2026-12-20T10:04:00Z"
    }
  },
  "applied": {}"#;
        for (id, name, rest, mode) in [
            ("run-0000000a", "plan", plan, RunMode::Plan),
            ("run-0000000b", "implement", implement, RunMode::Implement),
        ] {
            let text = old_record(id, name, rest);
            let path = store.record_file(id).unwrap();
            crate::fsutil::atomic_write(&path, text.as_bytes()).unwrap();
            let run = store.load(id).unwrap();
            assert_eq!((run.mode, &run.source_run), (mode, &None));
            store.write(&run).unwrap();
            // The write adds only the fields of the version 2.
            let value = |text: &str| -> serde_json::Value { serde_json::from_str(text).unwrap() };
            let (mut old, new) = (value(&text), value(&fs::read_to_string(&path).unwrap()));
            old["version"] = RUN_VERSION.into();
            assert!(has_all(&new, &old), "{new:#} does not have all of {old:#}");
            assert_eq!(new.get("source_run"), None);
            assert_eq!(store.load(id).unwrap(), run);
        }
    }

    /// The text is from the `bdm` before the profiles for each bead.
    #[test]
    fn a_new_run_with_a_fixed_worker_has_the_same_bytes_as_before() {
        let (_dir, store) = store();
        let run = store.create(new_run(RunMode::Implement), at(0)).unwrap();
        let text = fs::read_to_string(store.record_file(&run.id).unwrap()).unwrap();
        insta::assert_snapshot!("fixed_worker_record", text.replace(&run.id, "run-0123abcd"));
    }

    #[test]
    fn a_deliver_run_keeps_its_source_run() {
        let (_dir, store) = store();
        let source = Some("run-0123abcd".to_owned());
        let new = NewRun {
            source_run: source.clone(),
            ..new_run(RunMode::Deliver)
        };
        let run = store.create(new, at(0)).unwrap();
        let loaded = store.load(&run.id).unwrap();
        assert_eq!(
            (loaded.mode, &loaded.source_run),
            (RunMode::Deliver, &source)
        );
        assert_eq!(loaded.version, RUN_VERSION);

        // A deliver run that a `bdm` with the version 1 wrote.
        let rest = r#"  "source_run": "run-0123abcd",
  "beads": {},
  "applied": {}"#;
        let id = "run-0000000c";
        let path = store.record_file(id).unwrap();
        let text = old_record(id, "deliver", rest);
        crate::fsutil::atomic_write(&path, text.as_bytes()).unwrap();
        let old = store.load(id).unwrap();
        assert_eq!((old.mode, &old.source_run), (RunMode::Deliver, &source));
        assert!(old.coordinator_identity().is_some_and(|c| !c.is_known()));
        store.write(&old).unwrap();
        assert_eq!(store.load(id).unwrap(), old);
    }

    #[test]
    fn a_change_that_fails_or_changes_nothing_writes_nothing() {
        let (_dir, store) = store();
        let run = store.create(new_run(RunMode::Plan), at(0)).unwrap();
        let result: Result<()> = store.update(&run.id, at(5), |record| {
            record.state = RunState::Paused;
            Err(DelegateError::NoOpenRun)
        });
        assert!(matches!(result, Err(DelegateError::NoOpenRun)));
        assert_eq!(store.load(&run.id).unwrap(), run);
        store.update(&run.id, at(6), |_| Ok(())).unwrap();
        assert_eq!(store.load(&run.id).unwrap().updated_at, at(0));
        assert!(matches!(
            store.update("run-00000000", at(7), |_| Ok(())),
            Err(DelegateError::UnknownRun(id)) if id == "run-00000000"
        ));
    }

    #[test]
    fn a_workspace_has_one_run_that_is_not_ended() {
        let (_dir, store) = store();
        let first = store.create(new_run(RunMode::Plan), at(0)).unwrap();
        let second = store.create(new_run(RunMode::Implement), at(1));
        assert!(matches!(second, Err(DelegateError::RunOpen { id }) if id == first.id));
        store
            .update(&first.id, at(2), |record| {
                record.state = RunState::Paused;
                Ok(())
            })
            .unwrap();
        assert!(matches!(
            store.create(new_run(RunMode::Implement), at(3)),
            Err(DelegateError::RunOpen { .. })
        ));
        store
            .update(&first.id, at(4), |record| {
                record.state = RunState::HandedOff;
                record.ended_at = Some(at(4));
                Ok(())
            })
            .unwrap();
        assert_eq!(store.open_run().unwrap(), None);
        assert!(matches!(store.resolve(None), Err(DelegateError::NoOpenRun)));
        let second = store.create(new_run(RunMode::Implement), at(5)).unwrap();
        assert_ne!(second.id, first.id);
        let ids: Vec<String> = store
            .list()
            .unwrap()
            .into_iter()
            .map(|run| run.id)
            .collect();
        assert_eq!(ids, [second.id.clone(), first.id]);
        assert_eq!(store.open_run().unwrap().map(|run| run.id), Some(second.id));
    }

    #[test]
    fn updates_at_the_same_time_do_not_lose_a_change() {
        let (_dir, store) = store();
        let run = store.create(new_run(RunMode::Implement), at(0)).unwrap();
        let threads: Vec<_> = (0..8)
            .map(|n| {
                let (store, id) = (store.clone(), run.id.clone());
                std::thread::spawn(move || {
                    for step in 0..10 {
                        store
                            .update(&id, at(1), |record| {
                                let bead = format!("x-{n}-{step}");
                                let entry = BeadEntry::new(BeadState::Running, at(1));
                                record.beads.insert(bead, entry);
                                Ok(())
                            })
                            .unwrap();
                    }
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
        let loaded = store.load(&run.id).unwrap();
        assert_eq!(loaded.beads.len(), 80);
        assert_eq!(loaded.running(), 80);
    }

    #[test]
    fn the_step_lock_holds_other_steps_but_not_an_update() {
        let (_dir, store) = store();
        let run = store.create(new_run(RunMode::Implement), at(0)).unwrap();
        let held = store.lock_steps(&run.id).unwrap();
        // The holder can write the record.
        store
            .update(&run.id, at(1), |record| {
                record.state = RunState::Paused;
                Ok(())
            })
            .unwrap();
        let (sender, receiver) = std::sync::mpsc::channel();
        let (other, id) = (store.clone(), run.id.clone());
        let waiter = std::thread::spawn(move || {
            let _second = other.lock_steps(&id).unwrap();
            sender.send(()).unwrap();
        });
        let wait = std::time::Duration::from_millis(150);
        assert!(
            receiver.recv_timeout(wait).is_err(),
            "the lock did not hold"
        );
        drop(held);
        receiver
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("the second step gets the lock after the release");
        waiter.join().unwrap();
    }

    #[test]
    fn a_newer_or_broken_record_is_an_error_and_other_files_are_no_runs() {
        let (_dir, store) = store();
        let run = store.create(new_run(RunMode::Plan), at(0)).unwrap();
        // A directory without a record and a file with another name.
        fs::create_dir_all(store.dir().join("run-aaaaaaaa")).unwrap();
        fs::create_dir_all(store.dir().join("notes")).unwrap();
        assert_eq!(store.list().unwrap().len(), 1);

        let path = store.record_file(&run.id).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        let newer = text.replace("\"version\": 2", "\"version\": 4");
        assert_ne!(newer, text);
        fs::write(&path, newer).unwrap();
        match store.load(&run.id) {
            Err(DelegateError::UnsupportedVersion {
                found, supported, ..
            }) => assert_eq!((found, supported), (4, ROUTED_RUN_VERSION)),
            other => panic!("{other:?}"),
        }
        assert!(store.list().is_err());
        // A newer version can change the type of a field.
        fs::write(&path, r#"{"version": 4, "goal": ["other"]}"#).unwrap();
        assert!(matches!(
            store.load(&run.id),
            Err(DelegateError::UnsupportedVersion { found: 4, .. })
        ));
        fs::write(&path, "{ not json").unwrap();
        assert!(matches!(
            store.load(&run.id),
            Err(DelegateError::Core(CoreError::Json { .. }))
        ));
    }

    #[test]
    fn a_bdm_without_the_choice_of_profiles_refuses_a_routed_record() {
        let (_dir, store) = store();
        let new = NewRun {
            routing: Some(RoutingConfig::default()),
            ..new_run(RunMode::Implement)
        };
        let run = store.create(new, at(0)).unwrap();
        assert_eq!(run.version, ROUTED_RUN_VERSION);
        assert_eq!(store.load(&run.id).unwrap(), run);
        // An older `bdm` supports the version 2.
        let path = store.record_file(&run.id).unwrap();
        assert!(matches!(
            read_versioned::<RunRecord>(&path, RUN_VERSION),
            Err(DelegateError::UnsupportedVersion {
                found: 3,
                supported: 2,
                ..
            })
        ));

        // Without its policy, the run does not use the fixed choice.
        let text = fs::read_to_string(&path).unwrap();
        let mut value: serde_json::Value = serde_json::from_str(&text).unwrap();
        value.as_object_mut().unwrap().remove("routing");
        fs::write(&path, value.to_string()).unwrap();
        let refused = store.load(&run.id);
        assert!(matches!(refused, Err(DelegateError::NoPolicy { .. })));
    }

    /// A record that a `bdm` with the record version 1 wrote.
    const VERSION_1: &str = include_str!("../../tests/fixtures/run_v1.json");

    fn identity(name: &str, minute: u32) -> SessionIdentity {
        SessionIdentity {
            name: name.to_owned(),
            started_at: Some(at(minute)),
            resume_id: Some(format!("resume-{minute}")),
        }
    }

    #[test]
    fn a_record_of_version_1_loads_with_unknown_identities_and_loses_nothing() {
        let (_dir, store) = store();
        let id = "run-0123abcd";
        let path = store.record_file(id).unwrap();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, VERSION_1).unwrap();

        let run = store.load(id).unwrap();
        let coordinator = run.coordinator_identity().unwrap();
        assert_eq!(coordinator, SessionIdentity::unknown("bdm-root-repo"));
        let entry = &run.beads["x.1"];
        let worker = entry.identity().unwrap();
        assert_eq!(worker, SessionIdentity::unknown("bdm-x_1"));
        assert!(!worker.is_known() && !worker.is_same(&worker));
        assert!(entry.history.is_empty());
        assert_eq!(entry.attempts, 2);
        assert_eq!(run.last_visit, None);
        let escalated: Vec<_> = run.escalations().collect();
        let expected = Escalation {
            bead: "x.2",
            note: Some("Which parser?"),
            at: at(7),
        };
        assert_eq!(escalated, [expected]);

        // A read and a change of nothing do not write.
        store.update(id, at(20), |_| Ok(())).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), VERSION_1);

        store.record_visit(id, at(30)).unwrap();
        let old: serde_json::Value = serde_json::from_str(VERSION_1).unwrap();
        let new: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(new["version"], RUN_VERSION);
        for (key, value) in old.as_object().unwrap() {
            match key.as_str() {
                "version" | "updated_at" => {}
                "beads" => {
                    for (bead, fields) in value.as_object().unwrap() {
                        for (field, value) in fields.as_object().unwrap() {
                            assert_eq!(&new["beads"][bead][field], value, "{bead} {field}");
                        }
                    }
                }
                _ => assert_eq!(&new[key], value, "{key}"),
            }
        }
        let loaded = store.load(id).unwrap();
        assert!(!loaded.coordinator_identity().unwrap().is_known());
        assert!(!loaded.beads["x.1"].identity().unwrap().is_known());
    }

    #[test]
    fn two_sessions_with_one_name_have_different_identities() {
        let (_dir, store) = store();
        let run = store.create(new_run(RunMode::Implement), at(0)).unwrap();
        let (first, second) = (identity("bdm-x_1", 1), identity("bdm-x_1", 2));
        store
            .update(&run.id, at(3), |record| {
                record.set_coordinator(identity("bdm-root-repo", 0));
                let mut entry = BeadEntry::new(BeadState::Running, at(3));
                entry.session = Some("bdm-x_1".to_owned());
                for (number, session) in [(1, &first), (2, &second)] {
                    let (kind, phase) = (AttemptKind::Start, AttemptPhase::Launched);
                    let mut attempt = Attempt::new(number, kind, phase, at(3));
                    attempt.session = Some(session.clone());
                    entry.history.push(attempt);
                }
                record.beads.insert("x.1".to_owned(), entry);
                Ok(())
            })
            .unwrap();
        let loaded = store.load(&run.id).unwrap();
        let entry = &loaded.beads["x.1"];
        let sessions: Vec<_> = entry.history.iter().flat_map(|a| &a.session).collect();
        assert_eq!(sessions, [&first, &second]);
        assert!(!first.is_same(&second));
        assert_eq!(entry.identity(), Some(second.clone()));
        // Some agents give the resume id later.
        let later = SessionIdentity {
            resume_id: None,
            ..second.clone()
        };
        assert!(second.is_same(&later));
        // A live session that lost its record has the start time of tmux.
        let adopted = SessionIdentity {
            started_at: Some(at(9)),
            ..second.clone()
        };
        assert!(second.is_same(&adopted) && adopted.is_same(&second));
        let other = SessionIdentity {
            started_at: Some(at(9)),
            ..later.clone()
        };
        assert!(!second.is_same(&other) && !later.is_same(&other));
        let unknown = SessionIdentity {
            started_at: None,
            ..second.clone()
        };
        assert!(!second.is_same(&unknown) && !unknown.is_same(&second));
        let coordinator = loaded.coordinator_identity().unwrap();
        assert_eq!(coordinator, identity("bdm-root-repo", 0));

        // A name without its identity is unknown.
        let mut renamed = loaded;
        renamed.coordinator_session = Some("bdm-root-repo-2".to_owned());
        let coordinator = renamed.coordinator_identity().unwrap();
        assert_eq!(coordinator, SessionIdentity::unknown("bdm-root-repo-2"));
    }

    #[test]
    fn a_visit_and_a_question_go_to_the_record_one_time() {
        let (_dir, store) = store();
        let question = |record: &str| DecisionRef {
            record: record.to_owned(),
            bead: Some("x.1".to_owned()),
            asked_at: at(4),
        };
        // Without a run, a question changes nothing.
        store
            .refer_decision(None, Some("bdm-root-repo"), question("d-0"), at(4))
            .unwrap();
        let run = store.create(new_run(RunMode::Implement), at(0)).unwrap();
        store
            .update(&run.id, at(1), |record| {
                record.set_coordinator(identity("bdm-root-repo", 1));
                Ok(())
            })
            .unwrap();
        for (reference, session, record) in [
            (None, Some("bdm-root-repo"), "d-1"),
            (None, Some("bdm-root-repo"), "d-1"),
            (Some(run.id.as_str()), None, "d-2"),
            (None, Some("bdm-other"), "d-3"),
            (Some("run-ffffffff"), Some("bdm-root-repo"), "d-4"),
            (None, None, "d-5"),
        ] {
            store
                .refer_decision(reference, session, question(record), at(5))
                .unwrap();
        }
        let loaded = store.load(&run.id).unwrap();
        assert_eq!(loaded.decisions, [question("d-1"), question("d-2")]);

        assert_eq!(loaded.last_visit, None);
        for (minute, expected) in [(6, 6), (8, 8), (7, 8)] {
            store.record_visit(&run.id, at(minute)).unwrap();
            let visit = store.load(&run.id).unwrap().last_visit;
            assert_eq!(visit, Some(at(expected)));
        }
    }

    #[tokio::test]
    async fn the_async_functions_give_the_same_results() {
        let (_dir, store) = store();
        let run = store
            .create_async(new_run(RunMode::Implement), at(0))
            .await
            .unwrap();
        let _steps = store.lock_steps_async(&run.id).await.unwrap();
        store
            .update_async(&run.id, at(1), |record| {
                record.state = RunState::Paused;
                Ok(())
            })
            .await
            .unwrap();
        let loaded = store.load_async(&run.id).await.unwrap();
        assert_eq!(loaded.state, RunState::Paused);
        assert_eq!(store.list_async().await.unwrap(), vec![loaded.clone()]);
        assert_eq!(store.open_run_async().await.unwrap(), Some(loaded.clone()));
        assert_eq!(store.resolve_async(None).await.unwrap(), loaded);
        assert!(matches!(
            store.resolve_async(Some("nope")).await,
            Err(DelegateError::InvalidRunId(_))
        ));
    }

    #[test]
    fn the_store_of_a_workspace_is_in_the_project_data() {
        let paths = Paths::new("/c", "/d");
        let workspace = Path::new("/repo/.beads");
        let store = RunStore::for_workspace(&paths, workspace);
        assert_eq!(store.dir(), paths.project_dir(workspace).join("runs"));
        assert_eq!(RunMode::Plan.as_str(), "plan");
        assert_eq!(RunMode::Implement.as_str(), "implement");
        assert_eq!(RunMode::Deliver.as_str(), "deliver");
        assert_eq!(RunState::HandedOff.as_str(), "handed_off");
        assert!(RunState::Active.is_open() && RunState::Paused.is_open());
        assert!(!RunState::HandedOff.is_open());
        assert_eq!(BeadState::Escalated.as_str(), "escalated");
    }
}

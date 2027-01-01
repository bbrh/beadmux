//! The queue of a workspace: the beads to start next (ARCHITECTURE 8.30).
//!
//! The operator and the project sessions of a workspace share one queue. The
//! record is the file `<data>/projects/<hash>/queue.json`. It is in the data
//! directory of `bdm`, not in the project, so a checkout cannot change it.
//!
//! The record uses the store functions of the run record
//! ([`crate::delegate::run`]): each write takes an exclusive lock on
//! `queue.lock`, reads the file, changes the record and renames a temporary
//! file. Each change checks its caller ([`StepCaller`]) here, so the CLI and
//! the TUI have the same rule.
//!
//! An entry is a queued run. Its id ([`QueueEntry::run`]) stays the id of the
//! work after the start ([`crate::runs`]).
//!
//! Nothing here starts an agent. The TUI does it, with the functions for a start
//! ([`QueueStore::begin_start`]).

use std::fs::{OpenOptions, TryLockError};
use std::path::{Path, PathBuf};

use beadmux_beads::{Bead, BeadStatus};
use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};

use crate::AgentSession;
use crate::course::publish::Grant;
use crate::course::{CheckedStart, Course, Fact, StartInputs, new_voyage_id};
use crate::delegate::run::{SessionIdentity, lock, off_thread, read_versioned, write_record};
use crate::delegate::select::blockers;
use crate::delegate::{DelegateError, StepCaller};
use crate::error::io_err;
use crate::expected::SessionPaths;
use crate::flock::Flock;
use crate::paths::Paths;
use crate::promote::SessionPromotion;
use crate::runtime::SessionView;
use crate::slots::Full;
use crate::start::{Issue, Mode, Steps, WorkflowRequest};

/// The newest version of the queue record that this program reads and writes. A
/// new field needs a new version: an older `bdm` would remove the field at its
/// next write, and it refuses a newer version.
pub const QUEUE_VERSION: u32 = 3;
/// The version of a record without a workflow and without a paused entry. An
/// older `bdm` can read it.
const PLAIN_VERSION: u32 = 2;

/// The number of starts of one entry that can fail. Then the entry needs the
/// operator, because each start can cost money.
pub const MAX_STARTS: u8 = 3;
/// The wait after a failed start, for each start that failed before.
const RETRY_WAIT: TimeDelta = TimeDelta::seconds(60);
/// The longest time of a start by `bdm queue start`.
const OPERATOR_START: TimeDelta = TimeDelta::seconds(60);

const RECORD_FILE: &str = "queue.json";
const RECORD_LOCK: &str = "queue.lock";
const STARTER_LOCK: &str = "queue-starter.lock";

/// Why a change of the queue is refused.
#[derive(Debug, thiserror::Error)]
pub enum QueueError {
    /// The record cannot be read or written, or the caller cannot do the
    /// change.
    #[error(transparent)]
    Record(#[from] DelegateError),
    /// An agent session that is not a project session, or that is a helper
    /// session, asked for a new entry.
    #[error(
        "only the operator or a project session without an owner can add a bead to the queue. \
         This command runs in the agent session {session}"
    )]
    CannotAdd {
        /// The agent session.
        session: String,
    },
    /// An agent session asked for the removal of the entry of another caller.
    #[error(
        "only the operator or the session that added the bead {bead} can remove it from the \
         queue. This command runs in the agent session {session}"
    )]
    NotYours {
        /// The bead of the entry.
        bead: String,
        /// The agent session.
        session: String,
    },
    /// `bd` does not know the bead.
    #[error("bd does not know the bead {0}")]
    NoBead(String),
    /// The bead is closed.
    #[error("the bead {0} is closed")]
    Closed(String),
    /// The bead has a live agent session.
    #[error("the bead {bead} has the live agent session {session}")]
    Live {
        /// The bead.
        bead: String,
        /// The live session.
        session: String,
    },
    /// The bead is in the queue.
    #[error("the bead {bead} is in the queue, at position {position}")]
    InQueue {
        /// The bead.
        bead: String,
        /// The position, from 1.
        position: usize,
    },
    /// The bead is not in the queue.
    #[error("{0} is not in the queue")]
    NotInQueue(String),
    /// The entry has an approval.
    #[error("the entry of the bead {0} is approved")]
    Approved(String),
    /// The entry is not the entry that the operator saw.
    #[error(
        "the entry of the bead {0} changed during the approval. Examine it with `bdm queue list`"
    )]
    Changed(String),
    /// The queue is paused.
    #[error("the queue is paused")]
    Paused,
    /// The start of the entry began, so a change of the queue is too late.
    #[error("the run {0} starts now. Stop it after its start")]
    Starting(String),
    /// A workflow has its agents and its stages in its steps.
    #[error("the entry of the bead {0} is a workflow, so it takes no agent and no stage")]
    Workflow(String),
}

type Result<T, E = QueueError> = std::result::Result<T, E>;

/// Who added an entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Adder {
    /// The operator. The entry is approved from the start.
    Operator,
    /// A project session. The entry waits for the approval of the operator.
    Session(SessionIdentity),
}

impl Adder {
    /// The adder for `caller`, or why this caller cannot add an entry.
    /// `session` is the session record of the caller. The identity of an
    /// agent must be known, because only the same session can remove the
    /// entry.
    pub fn of(caller: &StepCaller, session: Option<&AgentSession>) -> Result<Self> {
        match caller {
            StepCaller::Operator => Ok(Self::Operator),
            StepCaller::Session(identity) => {
                let is_same = |s: &&AgentSession| SessionIdentity::of(s).is_same(identity);
                match session.filter(is_same) {
                    Some(s) if s.is_project() && !s.is_helper() => {
                        Ok(Self::Session(identity.clone()))
                    }
                    _ => Err(QueueError::CannotAdd {
                        session: identity.name.clone(),
                    }),
                }
            }
            StepCaller::Unknown(name) => Err(unknown(
                "the operator or a project session",
                "add a bead to the queue",
                name,
            )),
        }
    }
}

fn unknown(who: &str, what: &'static str, name: &str) -> QueueError {
    QueueError::Record(DelegateError::UnknownCaller {
        who: who.to_owned(),
        what,
        name: name.to_owned(),
    })
}

/// The promotion that the operator saw and confirmed for an entry. An agent
/// can change the bead later, so the record keeps all values of the question.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfirmedStage {
    /// The base branch, the stage and the route.
    pub promotion: SessionPromotion,
    /// The expected paths of the bead.
    #[serde(default)]
    pub paths: Option<SessionPaths>,
}

/// The starts of an entry by the queue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartState {
    /// The starts that count: each one that possibly started an agent.
    pub attempts: u8,
    /// A start is not complete. When its process ended, the next process that
    /// starts entries settles it.
    #[serde(default)]
    pub running: bool,
    /// The time of the begin of the start that runs, else of its failure.
    pub at: DateTime<Utc>,
    /// Why the last start failed.
    #[serde(default)]
    pub error: Option<String>,
}

/// What the requester of a workflow asks to publish. It is a wish and never a
/// permission: a project session can write the queue file (ARCHITECTURE 8.29).
/// Only the answer of the operator at the start permits it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublishWish {
    pub remote: String,
    /// Empty: the expected paths of the bead.
    #[serde(default)]
    pub paths: Vec<String>,
    #[serde(default)]
    pub any_path: bool,
    #[serde(default)]
    pub draft: bool,
    #[serde(default)]
    pub update: bool,
    #[serde(default)]
    pub accept_commits: bool,
}

impl PublishWish {
    fn grant(&self) -> Grant {
        Grant {
            remote: self.remote.clone(),
            paths: self.paths.clone(),
            any_path: self.any_path,
            draft: self.draft,
            update: self.update,
            accept_commits: self.accept_commits,
        }
    }
}

impl From<Grant> for PublishWish {
    fn from(grant: Grant) -> Self {
        Self {
            remote: grant.remote,
            paths: grant.paths,
            any_path: grant.any_path,
            draft: grant.draft,
            update: grant.update,
            accept_commits: grant.accept_commits,
        }
    }
}

/// The workflow of an entry. It is a copy, so a later edit of the library does
/// not change the queued run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueuedWorkflow {
    /// The id of the run: the voyage gets it at the start.
    pub run: String,
    pub course: Course,
    /// The values of the start, with the bead.
    pub inputs: StartInputs,
    #[serde(default)]
    pub publish: Option<PublishWish>,
}

impl QueuedWorkflow {
    /// A new run of the checked `start`.
    pub fn new(start: &CheckedStart, publish: Option<Grant>) -> Self {
        Self {
            run: new_voyage_id(),
            course: start.course().clone(),
            inputs: start.inputs().clone(),
            publish: publish.map(Into::into),
        }
    }

    /// The run writes to a remote service, so only an operator who sees its
    /// plan can start it.
    pub fn publishes(&self) -> bool {
        self.publish.is_some() || self.course.publishes()
    }

    /// The request of the start on `bead`. It permits nothing.
    pub fn request(&self, bead: &str) -> WorkflowRequest {
        let mut inputs = self.inputs.clone();
        inputs.retain(|fact, _| !matches!(fact, Fact::Bead | Fact::LinearIssue));
        WorkflowRequest {
            issue: Issue::Bead(bead.to_owned()),
            steps: Steps::Given(Box::new(self.course.clone())),
            inputs,
            mode: Mode::Real(self.publish.as_ref().map(PublishWish::grant)),
        }
    }
}

/// One bead of the queue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueEntry {
    /// The bead id. A bead is in the queue at most one time.
    pub bead: String,
    /// The id of the agent definition. `None`: the setting `agent.default` at
    /// the start decides.
    #[serde(default)]
    pub agent: Option<String>,
    /// Who added the entry.
    pub added_by: Adder,
    /// The time of the add.
    pub added_at: DateTime<Utc>,
    /// The time of the approval of the operator. `None`: the entry waits for
    /// it.
    #[serde(default)]
    pub approved_at: Option<DateTime<Utc>>,
    /// The stage that the operator confirmed. `None`: the stage `none`.
    #[serde(default)]
    pub confirmed: Option<ConfirmedStage>,
    /// The starts of the queue. `None`: no start yet.
    #[serde(default)]
    pub start: Option<StartState>,
    /// The operator paused this entry. The other entries continue.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub paused: bool,
    /// The workflow of the run. `None`: one agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow: Option<QueuedWorkflow>,
}

impl QueueEntry {
    /// The id of the run, in the queue and after the start. The values behind
    /// it never change, so an entry of an older `bdm` has one too.
    pub fn run(&self) -> String {
        match &self.workflow {
            Some(workflow) => workflow.run.clone(),
            None => queue_run(&self.bead, self.added_at),
        }
    }

    /// True when the run has an agent: a session of its start, or one that the
    /// operator resumed. A workflow never has one, because its voyage has the
    /// agents.
    pub fn has_agent<'a>(&self, views: impl IntoIterator<Item = &'a SessionView> + Clone) -> bool {
        let run = self.run();
        let is_own = |view: &SessionView| view.is_live() && view.session.run.as_ref() == Some(&run);
        self.is_started(views.clone().into_iter().map(|view| &view.session))
            || (self.workflow.is_none() && views.into_iter().any(is_own))
    }

    /// True when `session` is the agent of the start that runs, and a crash lost
    /// the run id in its record.
    pub fn adopts(&self, session: &AgentSession) -> bool {
        session.run.is_none()
            && self.start.as_ref().is_some_and(|start| start.running)
            && self.is_started([session])
    }

    /// True while `bdm queue start` possibly starts the run. That command does
    /// not have the lock of the process that starts the other entries. A mark
    /// older than [`OPERATOR_START`] is left from a crash.
    pub fn operator_starts(&self, now: DateTime<Utc>) -> bool {
        let publishes = self.workflow.as_ref().is_some_and(|w| w.publishes());
        let start = self.start.as_ref().filter(|start| start.running);
        publishes && start.is_some_and(|start| now < start.at + OPERATOR_START)
    }

    /// True when the operator approved the entry and its last start permits
    /// another one now.
    pub fn can_try(&self, now: DateTime<Utc>) -> bool {
        self.approved_at.is_some()
            && !self.paused
            && self.start.as_ref().is_none_or(|start| {
                let wait = RETRY_WAIT * i32::from(start.attempts.max(1));
                !start.running && start.attempts < MAX_STARTS && now >= start.at + wait
            })
    }

    /// True when one of `sessions` is a start of the work on the bead after
    /// the approval, from the queue or from another command. Such an entry is
    /// complete: the queue starts a bead one time.
    pub fn is_started<'a>(&self, sessions: impl IntoIterator<Item = &'a AgentSession>) -> bool {
        let Some(approved) = self.approved_at.filter(|_| self.workflow.is_none()) else {
            return false;
        };
        let after = |session: &AgentSession| match &self.start {
            // tmux gives whole seconds for a session without a record.
            Some(start) if start.running => session.created_at.timestamp() >= start.at.timestamp(),
            Some(start) => session.created_at >= start.at,
            None => session.created_at >= approved,
        };
        sessions
            .into_iter()
            .filter(|session| session.bead_id == self.bead)
            .filter(|session| !session.is_review() && !session.is_validation())
            .any(after)
    }

    /// The name of the confirmed stage, else `none`.
    pub fn stage(&self) -> &str {
        self.confirmed
            .as_ref()
            .map_or(crate::promote::NONE, |c| c.promotion.to.as_str())
    }
}

/// The queue record. The order of the entries is their position.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueRecord {
    /// The version of the record ([`QUEUE_VERSION`]).
    pub version: u32,
    /// The operator paused the queue.
    #[serde(default)]
    pub paused: bool,
    /// The entries, the next one first.
    #[serde(default)]
    pub entries: Vec<QueueEntry>,
}

impl Default for QueueRecord {
    fn default() -> Self {
        Self {
            version: PLAIN_VERSION,
            paused: false,
            entries: Vec::new(),
        }
    }
}

impl QueueRecord {
    /// The entry of `target`: a run id or a bead.
    pub fn entry(&self, target: &str) -> Result<&QueueEntry> {
        self.index(target).map(|index| &self.entries[index])
    }

    /// Refuses a bead that is in the queue.
    pub fn check_new(&self, bead: &str) -> Result<()> {
        match self.index(bead) {
            Ok(index) => Err(QueueError::InQueue {
                bead: bead.to_owned(),
                position: index + 1,
            }),
            Err(_) => Ok(()),
        }
    }

    fn index(&self, target: &str) -> Result<usize> {
        let mut entries = self.entries.iter();
        let found = entries.position(|entry| entry.bead == target || entry.run() == target);
        found.ok_or_else(|| QueueError::NotInQueue(target.to_owned()))
    }

    fn needed_version(&self) -> u32 {
        let mut entries = self.entries.iter();
        match entries.any(|entry| entry.paused || entry.workflow.is_some()) {
            true => QUEUE_VERSION,
            false => PLAIN_VERSION,
        }
    }
}

/// Refuses a bead that cannot get an entry. `bead` is the bead `id` from
/// `bd`, and `live` is its live agent session. A blocked bead is permitted.
pub fn check_bead(id: &str, bead: Option<&Bead>, live: Option<&str>) -> Result<()> {
    let id = id.to_owned();
    match (bead, live) {
        (None, _) => Err(QueueError::NoBead(id)),
        (Some(bead), _) if bead.status == BeadStatus::Closed => Err(QueueError::Closed(id)),
        (_, Some(session)) => Err(QueueError::Live {
            bead: id,
            session: session.to_owned(),
        }),
        _ => Ok(()),
    }
}

/// Why an entry waits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum WaitReason {
    /// The operator did not approve the entry.
    Approval,
    /// The operator paused the entry.
    Paused,
    /// The workflow publishes. The operator must see its plan and start it.
    Publishing {
        /// The run.
        run: String,
        /// The remote that the requester named.
        remote: Option<String>,
        target: Option<String>,
    },
    /// Another workflow works on the bead.
    InUse {
        /// The run of the workflow.
        run: String,
    },
    /// `bd` does not know the bead, for example after a deletion.
    Missing,
    /// The bead is closed.
    Closed,
    /// The bead has a live agent session.
    Live {
        /// The session.
        session: String,
    },
    /// The bead is blocked.
    Blocked {
        /// The blockers that are not closed. Empty: only the status of the
        /// bead is `blocked`.
        blockers: Vec<String>,
    },
    /// The work on the bead is postponed.
    Deferred,
    /// The queue starts the bead now.
    Starting,
    /// The last start failed.
    Failed {
        /// The starts that count.
        attempts: u8,
        /// The queue does not start the entry again.
        stopped: bool,
        /// Why the start failed.
        error: String,
    },
    /// The machine has no room for one more agent.
    Slot(Full),
}

impl std::fmt::Display for WaitReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Approval => f.write_str("approval of the operator"),
            Self::Paused => f.write_str("the operator paused this run"),
            Self::Publishing {
                run,
                remote,
                target,
            } => {
                let text = |value: &Option<String>| value.clone().unwrap_or_else(|| "?".into());
                write!(
                    f,
                    "your permission to publish to {} for {}: bdm run approve {run}",
                    text(remote),
                    text(target)
                )
            }
            Self::InUse { run } => write!(f, "the bead is in use by {run}"),
            Self::Missing => f.write_str("bd does not know the bead"),
            Self::Closed => f.write_str("the bead is closed"),
            Self::Live { session } => write!(f, "live session {session}"),
            Self::Blocked { blockers } if blockers.is_empty() => {
                f.write_str("the status of the bead is blocked")
            }
            Self::Blocked { blockers } => write!(f, "blocked by {}", blockers.join(", ")),
            Self::Deferred => f.write_str("the bead is deferred"),
            Self::Starting => f.write_str("the agent starts"),
            Self::Failed {
                stopped: true,
                attempts,
                error,
            } => write!(
                f,
                "{attempts} starts failed, so remove the entry and add it again: {error}"
            ),
            Self::Failed { error, .. } => write!(f, "the start failed, bdm tries again: {error}"),
            Self::Slot(full) => full.fmt(f),
        }
    }
}

/// The reasons why `entry` waits. `beads` has all beads of the workspace, and
/// `live` is the live agent session of the bead. A blocker that `bd` does not
/// know blocks, as in the tree. An empty list: the bead can start.
pub fn wait_reasons<'a>(
    entry: &QueueEntry,
    beads: impl IntoIterator<Item = &'a Bead> + Clone,
    live: Option<&str>,
) -> Vec<WaitReason> {
    let find = |id: &str| {
        let mut all = beads.clone().into_iter();
        all.find(|bead| bead.id.as_str() == id)
    };
    let mut reasons = Vec::new();
    if entry.approved_at.is_none() {
        reasons.push(WaitReason::Approval);
    }
    if entry.paused {
        reasons.push(WaitReason::Paused);
    }
    if let Some(workflow) = entry.workflow.as_ref().filter(|w| w.publishes()) {
        reasons.push(WaitReason::Publishing {
            run: workflow.run.clone(),
            remote: workflow.publish.as_ref().map(|wish| wish.remote.clone()),
            target: workflow.inputs.get(&Fact::Target).cloned(),
        });
    }
    if let Some(session) = live {
        reasons.push(WaitReason::Live {
            session: session.to_owned(),
        });
    }
    let Some(bead) = find(&entry.bead) else {
        reasons.push(WaitReason::Missing);
        return reasons;
    };
    if bead.status == BeadStatus::Closed {
        reasons.push(WaitReason::Closed);
        return reasons;
    }
    let blockers: Vec<String> = blockers(bead)
        .filter(|id| find(id).is_none_or(|blocker| blocker.status != BeadStatus::Closed))
        .map(str::to_owned)
        .collect();
    if bead.status == BeadStatus::Blocked || !blockers.is_empty() {
        reasons.push(WaitReason::Blocked { blockers });
    }
    if bead.status == BeadStatus::Deferred {
        reasons.push(WaitReason::Deferred);
    }
    reasons
}

/// All reasons why `entry` waits, for a view: [`wait_reasons`], the last
/// start, and the use of the machine `full` ([`crate::slots::Room::full`])
/// when nothing else holds the entry.
pub fn all_reasons<'a>(
    entry: &QueueEntry,
    beads: impl IntoIterator<Item = &'a Bead> + Clone,
    live: Option<&str>,
    full: Option<&Full>,
) -> Vec<WaitReason> {
    let mut reasons = wait_reasons(entry, beads, live);
    if let Some(start) = &entry.start {
        if start.running {
            reasons.push(WaitReason::Starting);
        } else if let Some(error) = &start.error {
            reasons.push(WaitReason::Failed {
                attempts: start.attempts,
                stopped: start.attempts >= MAX_STARTS,
                error: error.clone(),
            });
        }
    }
    if let (true, Some(full)) = (reasons.is_empty(), full) {
        reasons.push(WaitReason::Slot(full.clone()));
    }
    reasons
}

/// The queue record of one workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueStore {
    dir: PathBuf,
}

impl QueueStore {
    /// Makes a store for an explicit directory.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// Makes the store of a workspace: `<data>/projects/<hash>`.
    pub fn for_workspace(paths: &Paths, workspace: &Path) -> Self {
        Self::new(paths.project_dir(workspace))
    }

    /// The record file.
    pub fn record_file(&self) -> PathBuf {
        self.dir.join(RECORD_FILE)
    }

    /// Reads the record. Without a file, the queue is empty. The read does
    /// not take the lock: the rename makes each write atomic.
    pub fn load(&self) -> Result<QueueRecord> {
        let record = read_versioned(&self.record_file(), QUEUE_VERSION)?;
        Ok(record.unwrap_or_default())
    }

    /// Changes the record under an exclusive file lock. The store writes the
    /// record only when `change` gives `Ok` and the record changed.
    fn update<T>(&self, change: impl FnOnce(&mut QueueRecord) -> Result<T>) -> Result<T> {
        let _lock = lock(&self.dir.join(RECORD_LOCK))?;
        let before = self.load()?;
        let mut record = before.clone();
        let value = change(&mut record)?;
        if record != before {
            record.version = record.needed_version();
            write_record(&self.record_file(), &record)?;
        }
        Ok(value)
    }

    /// Adds `bead` at the end and gives its position, from 1. The entry of
    /// the operator is approved, with the stage `confirmed`. The entry of an
    /// agent waits for the approval, and it never has a stage.
    pub fn add(
        &self,
        added_by: Adder,
        bead: &str,
        agent: Option<String>,
        confirmed: Option<ConfirmedStage>,
        now: DateTime<Utc>,
    ) -> Result<usize> {
        let is_operator = added_by == Adder::Operator;
        self.push(QueueEntry {
            bead: bead.to_owned(),
            agent,
            added_by,
            added_at: now,
            approved_at: is_operator.then_some(now),
            confirmed: confirmed.filter(|_| is_operator),
            start: None,
            paused: false,
            workflow: None,
        })
    }

    /// Adds a workflow on `bead` at the end, as [`QueueStore::add`]. The
    /// approval of the operator does not permit its publishing.
    pub fn add_workflow(
        &self,
        added_by: Adder,
        bead: &str,
        workflow: QueuedWorkflow,
        now: DateTime<Utc>,
    ) -> Result<usize> {
        self.push(QueueEntry {
            bead: bead.to_owned(),
            agent: None,
            approved_at: (added_by == Adder::Operator).then_some(now),
            added_by,
            added_at: now,
            confirmed: None,
            start: None,
            paused: false,
            workflow: Some(workflow),
        })
    }

    fn push(&self, entry: QueueEntry) -> Result<usize> {
        self.update(|record| {
            record.check_new(&entry.bead)?;
            record.entries.push(entry);
            Ok(record.entries.len())
        })
    }

    /// Approves the entry `seen` with the agent `agent` and the stage
    /// `confirmed`. The entry keeps its position. `agent` replaces the agent of
    /// the entry, and `None` is the setting `agent.default` at the start. An
    /// entry that is not equal to `seen` stays as it is: the operator did not
    /// see it.
    pub fn approve(
        &self,
        caller: &StepCaller,
        seen: &QueueEntry,
        agent: Option<String>,
        confirmed: Option<ConfirmedStage>,
        now: DateTime<Utc>,
    ) -> Result<()> {
        caller.check_operator(APPROVE)?;
        self.update(|record| {
            let index = record.index(&seen.bead)?;
            let entry = &mut record.entries[index];
            if seen.workflow.is_some() && (agent.is_some() || confirmed.is_some()) {
                return Err(QueueError::Workflow(seen.bead.clone()));
            }
            if entry.approved_at.is_some() {
                return Err(QueueError::Approved(seen.bead.clone()));
            }
            if entry != seen {
                return Err(QueueError::Changed(seen.bead.clone()));
            }
            entry.approved_at = Some(now);
            entry.agent = agent;
            entry.confirmed = confirmed;
            Ok(())
        })
    }

    /// Moves the entry of `target` (a run id or a bead) to `position`, from 1. A
    /// position after the end is the end. Gives the new position.
    pub fn move_to(&self, caller: &StepCaller, target: &str, position: usize) -> Result<usize> {
        caller.check_operator(MOVE)?;
        self.update(|record| {
            let entry = record.entries.remove(record.index(target)?);
            let index = position.saturating_sub(1).min(record.entries.len());
            record.entries.insert(index, entry);
            Ok(index + 1)
        })
    }

    /// Removes the entry of `target` (a run id or a bead), so it does not start.
    /// An agent session can remove only an entry that it added. A start that
    /// began refuses the removal.
    pub fn remove(&self, caller: &StepCaller, target: &str) -> Result<()> {
        if let StepCaller::Unknown(name) = caller {
            let who = "the operator or the session that added it";
            return Err(unknown(who, "remove a bead from the queue", name));
        }
        self.update(|record| {
            let index = record.index(target)?;
            if let StepCaller::Session(session) = caller {
                match &record.entries[index].added_by {
                    Adder::Session(adder) if adder.is_same(session) => {}
                    _ => {
                        return Err(QueueError::NotYours {
                            bead: record.entries[index].bead.clone(),
                            session: session.name.clone(),
                        });
                    }
                }
            }
            self.check_not_starting(&record.entries[index])?;
            record.entries.remove(index);
            Ok(())
        })
    }

    /// Refuses an entry whose start runs. Without a process that starts
    /// entries, the mark of a start is left from a crash, except a new mark of
    /// `bdm queue start`.
    fn check_not_starting(&self, entry: &QueueEntry) -> Result<()> {
        let is_marked = entry.start.as_ref().is_some_and(|start| start.running);
        let starts = entry.operator_starts(Utc::now());
        if is_marked && (starts || self.try_starter()?.is_none()) {
            return Err(QueueError::Starting(entry.run()));
        }
        Ok(())
    }

    /// Pauses or resumes the entry of `target` (a run id or a bead) alone. Gives
    /// false when it has this state.
    pub fn set_run_paused(&self, caller: &StepCaller, target: &str, paused: bool) -> Result<bool> {
        caller.check_operator(if paused { PAUSE_RUN } else { RESUME_RUN })?;
        self.update(|record| {
            let index = record.index(target)?;
            if paused {
                self.check_not_starting(&record.entries[index])?;
            }
            let entry = &mut record.entries[index];
            let changed = entry.paused != paused;
            entry.paused = paused;
            Ok(changed)
        })
    }

    /// Pauses or resumes the queue. Gives false when it has this state.
    pub fn set_paused(&self, caller: &StepCaller, paused: bool) -> Result<bool> {
        caller.check_operator(if paused { PAUSE } else { RESUME })?;
        self.update(|record| {
            let changed = record.paused != paused;
            record.paused = paused;
            Ok(changed)
        })
    }

    /// Records the begin of a start of the entry `seen`, before the claim of
    /// its bead. A paused queue and an entry that changed give an error, and
    /// then nothing starts. The caller holds the lock of
    /// [`QueueStore::try_starter`] and a slot. Only `bdm queue start` does not:
    /// its entry never starts in another way.
    pub fn begin_start(&self, seen: &QueueEntry, now: DateTime<Utc>) -> Result<()> {
        self.update(|record| {
            if record.paused {
                return Err(QueueError::Paused);
            }
            let index = record.index(&seen.bead)?;
            let entry = &mut record.entries[index];
            if entry != seen || !entry.can_try(now) {
                return Err(QueueError::Changed(seen.bead.clone()));
            }
            let before = entry.start.as_ref().map_or(0, |start| start.attempts);
            entry.start = Some(StartState {
                attempts: before + 1,
                running: true,
                at: now,
                error: None,
            });
            Ok(())
        })
    }

    /// Removes the entry of `target` (a run id or a bead) after its start.
    pub fn finish_start(&self, target: &str) -> Result<()> {
        self.update(|record| {
            if let Ok(index) = record.index(target) {
                record.entries.remove(index);
            }
            Ok(())
        })
    }

    /// Records that the start of `target` (a run id or a bead) failed. The entry
    /// keeps its place.
    /// `counts` is false when no agent can have started, for example because
    /// another person has the bead. Such a start does not use an attempt.
    pub fn fail_start(
        &self,
        target: &str,
        error: String,
        counts: bool,
        now: DateTime<Utc>,
    ) -> Result<()> {
        self.update(|record| {
            let index = record.index(target).ok();
            let entry = index.map(|index| &mut record.entries[index]);
            // The operator can remove the entry of a crash.
            if let Some(start) = entry.and_then(|entry| entry.start.as_mut()) {
                start.running = false;
                start.at = now;
                start.error = Some(error);
                start.attempts -= u8::from(!counts && start.attempts > 0);
            }
            Ok(())
        })
    }

    /// Takes the lock of the one process that starts the entries of this
    /// queue. `None`: another process has it. Drop releases it.
    pub fn try_starter(&self) -> Result<Option<Flock>> {
        let path = self.dir.join(STARTER_LOCK);
        std::fs::create_dir_all(&self.dir)
            .map_err(io_err("create directory", &self.dir))
            .map_err(DelegateError::from)?;
        let file = OpenOptions::new()
            .append(true)
            .create(true)
            .open(&path)
            .map_err(io_err("open", &path))
            .map_err(DelegateError::from)?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Flock::new(file))),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(error)) => {
                Err(DelegateError::from(io_err("lock", &path)(error)).into())
            }
        }
    }

    /// Runs `work` with the store on a blocking thread. Async code uses it
    /// for each function of the store.
    pub async fn run<T, F>(&self, work: F) -> Result<T>
    where
        F: FnOnce(&Self) -> Result<T> + Send + 'static,
        T: Send + 'static,
    {
        let store = self.clone();
        off_thread(move || Ok(work(&store))).await?
    }
}

/// The names of the changes that only the operator can do.
pub const APPROVE: &str = "approve an entry of the queue";
/// See [`APPROVE`].
pub const MOVE: &str = "move an entry of the queue";
/// See [`APPROVE`].
pub const PAUSE: &str = "pause the queue";
/// See [`APPROVE`].
pub const RESUME: &str = "resume the queue";
/// See [`APPROVE`].
pub const PAUSE_RUN: &str = "pause an entry of the queue";
/// See [`APPROVE`].
pub const RESUME_RUN: &str = "resume an entry of the queue";
/// See [`APPROVE`].
pub const START: &str = "start an entry of the queue that publishes";

/// The id of the queued run that started to wait at `at`.
fn queue_run(bead: &str, at: DateTime<Utc>) -> String {
    crate::runs::id("queue", bead, at)
}

#[cfg(test)]
mod tests {
    use beadmux_testutil::until_free;
    use chrono::TimeZone;
    use serde_json::json;

    use super::*;

    fn at(minute: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 30, 10, minute, 0).unwrap()
    }

    fn store() -> (tempfile::TempDir, QueueStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = QueueStore::new(dir.path().join("project"));
        (dir, store)
    }

    fn identity(name: &str, minute: u32) -> SessionIdentity {
        SessionIdentity {
            started_at: Some(at(minute)),
            ..SessionIdentity::unknown(name)
        }
    }

    fn stage() -> ConfirmedStage {
        ConfirmedStage {
            promotion: SessionPromotion {
                base: "main".to_owned(),
                to: "main".to_owned(),
                route: Vec::new(),
            },
            paths: Some(SessionPaths::new(vec!["docs".to_owned()])),
        }
    }

    fn bead(id: &str, status: &str, blockers: &[&str]) -> Bead {
        let deps: Vec<_> = blockers
            .iter()
            .map(|b| json!({"issue_id": id, "depends_on_id": b, "type": "blocks"}))
            .collect();
        serde_json::from_value(json!({
            "id": id, "title": id, "status": status, "priority": 2, "issue_type": "task",
            "dependencies": deps,
            "created_at": "2026-12-04T10:00:00Z", "updated_at": "2026-12-04T10:00:00Z",
        }))
        .unwrap()
    }

    fn add(store: &QueueStore, id: &str) -> QueueEntry {
        store.add(Adder::Operator, id, None, None, at(0)).unwrap();
        store.load().unwrap().entry(id).unwrap().clone()
    }

    fn session(bead: &str, created_at: DateTime<Utc>, more: serde_json::Value) -> AgentSession {
        let mut value = json!({
            "name": "bdm-x", "bead_id": bead, "agent": "claude", "agent_session_id": null,
            "workdir": "/p", "created_at": created_at,
        });
        let fields = value.as_object_mut().unwrap();
        fields.extend(more.as_object().unwrap().clone());
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn a_failed_start_keeps_its_place_and_stops_after_three_starts() {
        let (_dir, store) = store();
        add(&store, "x-1");
        add(&store, "x-2");
        let entry = || store.load().unwrap().entry("x-1").unwrap().clone();
        for (n, minute) in [(1, 0), (2, 1), (3, 3)] {
            let seen = entry();
            assert!(seen.can_try(at(minute)), "start {n}");
            store.begin_start(&seen, at(minute)).unwrap();
            // A second begin of the same entry does nothing.
            let again = store.begin_start(&seen, at(minute));
            assert!(matches!(again, Err(QueueError::Changed(_))));
            assert!(!entry().can_try(at(50)));
            let error = format!("problem {n}");
            store.fail_start("x-1", error, true, at(minute)).unwrap();
            assert!(!entry().can_try(at(minute)), "no wait after start {n}");
        }
        assert!(!entry().can_try(at(59)));
        assert_eq!(order(&store), ["x-1", "x-2"]);
        let beads = [bead("x-1", "open", &[])];
        let reasons = all_reasons(&entry(), &beads, None, None);
        let failed = WaitReason::Failed {
            attempts: 3,
            stopped: true,
            error: "problem 3".to_owned(),
        };
        assert_eq!(reasons, [failed]);
    }

    #[test]
    fn a_refused_claim_uses_no_start() {
        let (_dir, store) = store();
        for minute in 0..5 {
            let seen = match store.load().unwrap().entry("x-1") {
                Ok(entry) => entry.clone(),
                Err(_) => add(&store, "x-1"),
            };
            store.begin_start(&seen, at(minute)).unwrap();
            let error = "another person has it".to_owned();
            store.fail_start("x-1", error, false, at(minute)).unwrap();
        }
        let start = store.load().unwrap().entries[0].start.clone().unwrap();
        assert_eq!((start.attempts, start.running), (0, false));
        // The operator removed the entry during the start.
        store.finish_start("x-1").unwrap();
        store.fail_start("x-1", String::new(), true, at(9)).unwrap();
        assert_eq!(order(&store), [""; 0]);
    }

    #[test]
    fn a_paused_queue_and_an_entry_without_approval_do_not_start() {
        let (_dir, store) = store();
        let seen = add(&store, "x-1");
        store.set_paused(&StepCaller::Operator, true).unwrap();
        let begun = store.begin_start(&seen, at(1));
        assert!(matches!(begun, Err(QueueError::Paused)));
        store.set_paused(&StepCaller::Operator, false).unwrap();
        let agent = Adder::Session(identity("bdm-root-p", 0));
        store.add(agent, "x-2", None, None, at(0)).unwrap();
        let waits = store.load().unwrap().entry("x-2").unwrap().clone();
        assert!(!waits.can_try(at(1)));
        assert!(store.begin_start(&waits, at(1)).is_err());
    }

    #[test]
    fn a_session_after_the_approval_completes_the_entry() {
        let (_dir, store) = store();
        let entry = add(&store, "x-1");
        let none = json!({});
        let is_started = |entry: &QueueEntry, session: AgentSession| entry.is_started([&session]);
        let second = TimeDelta::seconds(1);
        assert!(!is_started(
            &entry,
            session("x-1", at(0) - second, none.clone())
        ));
        assert!(is_started(&entry, session("x-1", at(0), none.clone())));
        assert!(!is_started(&entry, session("x-2", at(5), none.clone())));
        let review = json!({"branch_review": {"branch": "b", "base": "m", "head_oid": "1"}});
        assert!(!is_started(&entry, session("x-1", at(5), review)));

        // A crash during the start: tmux gives only whole seconds.
        let begin = at(1) + TimeDelta::milliseconds(900);
        store.begin_start(&entry, begin).unwrap();
        let running = store.load().unwrap().entries[0].clone();
        assert!(is_started(&running, session("x-1", at(1), none.clone())));
        // The session of a start that failed does not complete the entry.
        let end = begin + TimeDelta::milliseconds(50);
        store
            .fail_start("x-1", "exited".to_owned(), true, end)
            .unwrap();
        let failed = store.load().unwrap().entries[0].clone();
        assert!(!is_started(&failed, session("x-1", begin, none.clone())));
        assert!(is_started(&failed, session("x-1", at(3), none)));
    }

    #[test]
    fn one_process_starts_the_entries() {
        let (_dir, store) = store();
        let first = store.try_starter().unwrap();
        assert!(first.is_some());
        assert!(store.try_starter().unwrap().is_none());
        drop(first);
        until_free(|| store.try_starter().unwrap());
    }

    #[test]
    fn a_full_machine_is_a_reason_only_for_an_entry_that_can_start() {
        let (_dir, store) = store();
        let entry = add(&store, "x-1");
        let full = Full::Machine { used: 3, limit: 3 };
        let open = [bead("x-1", "open", &[])];
        assert_eq!(
            all_reasons(&entry, &open, None, Some(&full)),
            [WaitReason::Slot(full.clone())]
        );
        let value = serde_json::to_value(WaitReason::Slot(full.clone())).unwrap();
        assert_eq!(
            value,
            json!({"reason": "slot", "kind": "machine", "used": 3, "limit": 3})
        );
        let closed = [bead("x-1", "closed", &[])];
        assert_eq!(
            all_reasons(&entry, &closed, None, Some(&full)),
            [WaitReason::Closed]
        );
    }

    fn order(store: &QueueStore) -> Vec<String> {
        let entries = store.load().unwrap().entries;
        entries.into_iter().map(|entry| entry.bead).collect()
    }

    #[test]
    fn writers_at_the_same_time_lose_no_entry() {
        let (_dir, store) = store();
        std::thread::scope(|scope| {
            for writer in 0..8 {
                let store = &store;
                scope.spawn(move || {
                    for n in 0..10 {
                        let id = format!("x-{writer}.{n}");
                        store.add(Adder::Operator, &id, None, None, at(0)).unwrap();
                        let last = StepCaller::Operator;
                        store.move_to(&last, &id, 1).unwrap();
                    }
                });
            }
        });
        let mut found = order(&store);
        found.sort();
        found.dedup();
        assert_eq!(found.len(), 80);
    }

    #[test]
    fn the_entry_of_an_agent_has_no_approval_and_no_stage() {
        let (_dir, store) = store();
        let root = Adder::Session(identity("bdm-root", 1));
        store
            .add(root, "x-1", Some("codex".into()), Some(stage()), at(2))
            .unwrap();
        store
            .add(Adder::Operator, "x-2", None, Some(stage()), at(3))
            .unwrap();
        // A new store reads the file again, as after a restart.
        let record = QueueStore::new(store.dir.clone()).load().unwrap();
        let [agent, operator] = record.entries.as_slice() else {
            panic!("{record:?}");
        };
        assert_eq!((agent.approved_at, agent.stage()), (None, "none"));
        assert_eq!(
            (operator.approved_at, operator.stage()),
            (Some(at(3)), "main")
        );
        assert_eq!(operator.confirmed, Some(stage()));

        let error = store.add(Adder::Operator, "x-2", None, None, at(4));
        assert!(matches!(
            error,
            Err(QueueError::InQueue { position: 2, .. })
        ));
    }

    #[test]
    fn only_the_operator_approves_and_only_the_entry_that_it_saw() {
        let (_dir, store) = store();
        let session = identity("bdm-root", 1);
        let add = |minute, agent: &str| {
            let adder = Adder::Session(session.clone());
            store.add(adder, "x-1", Some(agent.into()), None, at(minute))
        };
        add(2, "claude").unwrap();
        let seen = store.load().unwrap().entry("x-1").unwrap().clone();
        let agent = StepCaller::Session(session.clone());
        for caller in [&agent, &StepCaller::Unknown("bdm-nope".into())] {
            let error = store.approve(caller, &seen, None, Some(stage()), at(3));
            assert!(error.unwrap_err().to_string().contains(APPROVE));
        }
        // The agent replaces the entry while the operator reads it.
        store.remove(&agent, "x-1").unwrap();
        add(4, "codex").unwrap();
        let operator = StepCaller::Operator;
        let approve = |seen| {
            let agent = Some("opencode".to_owned());
            store.approve(&operator, seen, agent, Some(stage()), at(5))
        };
        assert!(matches!(approve(&seen), Err(QueueError::Changed(_))));

        let seen = store.load().unwrap().entry("x-1").unwrap().clone();
        assert_eq!(
            (seen.approved_at, seen.agent.as_deref()),
            (None, Some("codex"))
        );
        store
            .add(Adder::Operator, "x-2", None, None, at(4))
            .unwrap();
        approve(&seen).unwrap();
        // The approval changes only these values, at the same position.
        let expected = QueueEntry {
            agent: Some("opencode".to_owned()),
            approved_at: Some(at(5)),
            confirmed: Some(stage()),
            ..seen.clone()
        };
        assert_eq!(store.load().unwrap().entries[0], expected);
        assert!(matches!(approve(&seen), Err(QueueError::Approved(_))));
    }

    #[test]
    fn an_approval_can_choose_the_default_agent() {
        let (_dir, store) = store();
        let adder = Adder::Session(identity("bdm-root", 1));
        let codex = Some("codex".to_owned());
        store.add(adder, "x-1", codex, None, at(2)).unwrap();
        let seen = store.load().unwrap().entries[0].clone();
        let operator = StepCaller::Operator;
        store.approve(&operator, &seen, None, None, at(3)).unwrap();
        let entry = store.load().unwrap().entries[0].clone();
        assert_eq!((entry.agent, entry.approved_at), (None, Some(at(3))));
    }

    #[test]
    fn a_session_removes_only_its_own_entries() {
        let (_dir, store) = store();
        let own = Adder::Session(identity("bdm-root", 1));
        store.add(own, "x-1", None, None, at(2)).unwrap();
        store
            .add(Adder::Operator, "x-2", None, None, at(2))
            .unwrap();
        // A later session with the same name is another session.
        for (caller, bead) in [
            (identity("bdm-root", 9), "x-1"),
            (SessionIdentity::unknown("bdm-root"), "x-1"),
            (identity("bdm-other", 1), "x-1"),
            (identity("bdm-root", 1), "x-2"),
        ] {
            let error = store.remove(&StepCaller::Session(caller), bead);
            assert!(matches!(error, Err(QueueError::NotYours { .. })));
        }
        let unknown = StepCaller::Unknown("bdm-root".into());
        assert!(store.remove(&unknown, "x-1").is_err());
        let own = StepCaller::Session(identity("bdm-root", 1));
        store.remove(&own, "x-1").unwrap();
        store.remove(&StepCaller::Operator, "x-2").unwrap();
        assert!(order(&store).is_empty());
        assert!(matches!(
            store.remove(&own, "x-1"),
            Err(QueueError::NotInQueue(_))
        ));
    }

    #[test]
    fn a_move_gives_the_position_and_a_pause_stays() {
        let (_dir, store) = store();
        for id in ["a", "b", "c"] {
            store.add(Adder::Operator, id, None, None, at(0)).unwrap();
        }
        let operator = StepCaller::Operator;
        assert_eq!(store.move_to(&operator, "c", 1).unwrap(), 1);
        assert_eq!(order(&store), ["c", "a", "b"]);
        assert_eq!(store.move_to(&operator, "c", 2).unwrap(), 2);
        assert_eq!(order(&store), ["a", "c", "b"]);
        assert_eq!(store.move_to(&operator, "a", 99).unwrap(), 3);
        assert_eq!(order(&store), ["c", "b", "a"]);
        assert!(store.move_to(&operator, "x", 1).is_err());

        assert!(store.set_paused(&operator, true).unwrap());
        assert!(!store.set_paused(&operator, true).unwrap());
        assert!(store.load().unwrap().paused);
        let agent = StepCaller::Session(identity("bdm-root", 1));
        for error in [
            store.move_to(&agent, "c", 3).unwrap_err(),
            store.set_paused(&agent, false).unwrap_err(),
        ] {
            assert!(error.to_string().contains("only the operator can"));
        }
        assert!(store.load().unwrap().paused);
        assert_eq!(order(&store), ["c", "b", "a"]);
    }

    fn workflow(course: Course, publish: Option<Grant>) -> QueuedWorkflow {
        QueuedWorkflow {
            run: new_voyage_id(),
            course,
            inputs: [(Fact::Bead, "w-1".to_owned())].into(),
            publish: publish.map(Into::into),
        }
    }

    fn version(store: &QueueStore) -> u32 {
        store.load().unwrap().version
    }

    #[test]
    fn an_old_record_keeps_its_entries_and_gives_each_one_a_run() {
        let (_dir, store) = store();
        std::fs::create_dir_all(&store.dir).unwrap();
        let session = json!({"session": {"name": "bdm-root"}});
        let old = json!({"version": 2, "paused": false, "entries": [
            {"bead": "x-2", "agent": "codex", "added_by": session, "added_at": at(1),
             "approved_at": null, "confirmed": null, "start": null},
            {"bead": "x-1", "agent": null, "added_by": "operator", "added_at": at(2),
             "approved_at": at(2), "confirmed": stage(),
             "start": {"attempts": 1, "running": false, "at": at(3), "error": "no tmux"}},
        ]});
        std::fs::write(store.record_file(), old.to_string()).unwrap();
        let before = store.load().unwrap().entries;
        let runs: Vec<String> = before.iter().map(QueueEntry::run).collect();
        assert_eq!(runs[0], queue_run("x-2", at(1)));
        assert_ne!(runs[0], runs[1]);

        // An older `bdm` reads the record again after the pause of one entry.
        let operator = StepCaller::Operator;
        assert!(store.set_run_paused(&operator, &runs[1], true).unwrap());
        assert_eq!(version(&store), QUEUE_VERSION);
        assert!(store.set_run_paused(&operator, "x-1", false).unwrap());
        assert_eq!(version(&store), PLAIN_VERSION);
        assert_eq!(store.load().unwrap().entries, before);
        let text = std::fs::read_to_string(store.record_file()).unwrap();
        assert!(!text.contains("workflow"), "{text}");
    }

    #[test]
    fn a_change_of_a_run_does_not_reach_a_later_entry_of_its_bead() {
        let (_dir, store) = store();
        let operator = StepCaller::Operator;
        let old = add(&store, "x-1").run();
        store.remove(&operator, &old).unwrap();
        store
            .add(Adder::Operator, "x-1", None, None, at(1))
            .unwrap();
        for error in [
            store.remove(&operator, &old).unwrap_err(),
            store.move_to(&operator, &old, 1).unwrap_err(),
            store.set_run_paused(&operator, &old, true).unwrap_err(),
        ] {
            assert!(matches!(error, QueueError::NotInQueue(_)), "{error}");
        }
        assert_eq!(order(&store), ["x-1"]);
    }

    #[test]
    fn a_pause_of_one_entry_holds_only_this_entry() {
        let (_dir, store) = store();
        let (one, two) = (add(&store, "x-1"), add(&store, "x-2"));
        let agent = StepCaller::Session(identity("bdm-root", 1));
        for paused in [true, false] {
            let error = store.set_run_paused(&agent, "x-1", paused).unwrap_err();
            assert!(error.to_string().contains("only the operator can"));
        }
        assert!(
            store
                .set_run_paused(&StepCaller::Operator, "x-1", true)
                .unwrap()
        );
        assert!(
            !store
                .set_run_paused(&StepCaller::Operator, "x-1", true)
                .unwrap()
        );
        let record = store.load().unwrap();
        let held = record.entry("x-1").unwrap();
        assert!(!held.can_try(at(9)));
        let beads = [bead("x-1", "open", &[]), bead("x-2", "open", &[])];
        assert_eq!(wait_reasons(held, &beads, None), [WaitReason::Paused]);
        assert!(matches!(
            store.begin_start(&one, at(9)),
            Err(QueueError::Changed(_))
        ));
        store.begin_start(&two, at(9)).unwrap();
    }

    #[test]
    fn a_start_that_runs_refuses_its_removal_and_a_crash_does_not() {
        let (_dir, store) = store();
        let operator = StepCaller::Operator;
        let entry = add(&store, "x-1");
        let starter = store.try_starter().unwrap().unwrap();
        store.begin_start(&entry, at(1)).unwrap();
        for error in [
            store.remove(&operator, "x-1").unwrap_err(),
            store.set_run_paused(&operator, "x-1", true).unwrap_err(),
        ] {
            assert!(matches!(error, QueueError::Starting(_)), "{error}");
        }
        drop(starter);
        until_free(|| store.remove(&operator, "x-1").ok());

        // `bdm queue start` has no lock, so its mark decides for a short time.
        let work = workflow(crate::course::examples::ci_before_pr(), None);
        store
            .add_workflow(Adder::Operator, "w-1", work, at(0))
            .unwrap();
        let entry = store.load().unwrap().entries.remove(0);
        store.begin_start(&entry, Utc::now()).unwrap();
        let refused = store.remove(&operator, "w-1");
        assert!(matches!(refused, Err(QueueError::Starting(_))));
        let entry = store.load().unwrap().entries.remove(0);
        assert!(entry.operator_starts(Utc::now()));
        assert!(!entry.operator_starts(Utc::now() + OPERATOR_START * 2));
    }

    #[test]
    fn an_approval_of_a_workflow_permits_no_publishing() {
        let (_dir, store) = store();
        let grant = Grant {
            remote: "origin".to_owned(),
            any_path: true,
            ..Grant::default()
        };
        let work = workflow(crate::course::examples::ci_before_pr(), Some(grant));
        let agent = Adder::Session(identity("bdm-root", 1));
        store.add_workflow(agent, "w-1", work, at(0)).unwrap();
        assert_eq!(version(&store), QUEUE_VERSION);
        let seen = store.load().unwrap().entries.remove(0);
        assert_eq!(seen.approved_at, None);
        let operator = StepCaller::Operator;
        for (agent, confirmed) in [(Some("codex".to_owned()), None), (None, Some(stage()))] {
            let refused = store.approve(&operator, &seen, agent, confirmed, at(1));
            assert!(matches!(refused, Err(QueueError::Workflow(_))));
        }
        store.approve(&operator, &seen, None, None, at(1)).unwrap();

        // A permission that somebody wrote into the file has no effect.
        let mut value = serde_json::to_value(store.load().unwrap()).unwrap();
        value["entries"][0]["workflow"]["permission"] = json!({"by": "operator"});
        std::fs::write(store.record_file(), value.to_string()).unwrap();
        let entry = store.load().unwrap().entries.remove(0);
        let reasons = wait_reasons(&entry, &[bead("w-1", "open", &[])], None);
        assert!(
            matches!(&reasons[..], [WaitReason::Publishing { run, remote: Some(remote), .. }]
                if *run == seen.run() && remote == "origin"),
            "{reasons:?}"
        );
        // Without the wish, the steps show that it publishes.
        let mut hidden = entry;
        hidden.workflow.as_mut().unwrap().publish = None;
        assert_eq!(
            wait_reasons(&hidden, &[bead("w-1", "open", &[])], None).len(),
            1
        );
    }

    #[test]
    fn a_newer_record_is_refused_and_stays() {
        let (_dir, store) = store();
        std::fs::create_dir_all(&store.dir).unwrap();
        let text = r#"{"version": 4, "slots": 3, "entries": "other"}"#;
        std::fs::write(store.record_file(), text).unwrap();
        let error = store.set_paused(&StepCaller::Operator, true).unwrap_err();
        assert!(error.to_string().contains("version 4"), "{error}");
        assert_eq!(std::fs::read_to_string(store.record_file()).unwrap(), text);
    }

    #[test]
    fn only_a_project_session_without_an_owner_adds_an_entry() {
        let session = |bead: &str, owner: Option<&str>| -> AgentSession {
            serde_json::from_value(json!({
                "name": "bdm-s", "bead_id": bead, "agent": "claude", "agent_session_id": null,
                "workdir": "/repo", "created_at": at(1), "owner": owner,
            }))
            .unwrap()
        };
        let caller = StepCaller::Session(identity("bdm-s", 1));
        let project = session("", None);
        let adder = Adder::of(&caller, Some(&project)).unwrap();
        assert_eq!(adder, Adder::Session(identity("bdm-s", 1)));
        for refused in [
            Some(session("x-1", None)),
            Some(session("", Some("bdm-root"))),
            None,
        ] {
            let error = Adder::of(&caller, refused.as_ref()).unwrap_err();
            assert!(matches!(error, QueueError::CannotAdd { .. }));
        }
        let unknown = StepCaller::Session(SessionIdentity::unknown("bdm-s"));
        assert!(Adder::of(&unknown, Some(&project)).is_err());
        let unknown = StepCaller::Unknown("bdm-s".into());
        assert!(Adder::of(&unknown, Some(&project)).is_err());
    }

    #[test]
    fn the_reasons_name_the_open_blockers() {
        let beads = [
            bead("a", "open", &["b", "c", "gone"]),
            bead("b", "in_progress", &[]),
            bead("c", "closed", &[]),
            bead("d", "blocked", &[]),
            bead("e", "deferred", &[]),
        ];
        let reasons = |id: &str, live| {
            let entry = QueueEntry {
                bead: id.to_owned(),
                agent: None,
                added_by: Adder::Operator,
                added_at: at(0),
                approved_at: Some(at(0)),
                confirmed: None,
                start: None,
                paused: false,
                workflow: None,
            };
            let reasons = wait_reasons(&entry, &beads, live);
            let texts: Vec<String> = reasons.iter().map(ToString::to_string).collect();
            texts.join("; ")
        };
        assert_eq!(reasons("a", None), "blocked by b, gone");
        assert_eq!(reasons("b", None), "");
        assert_eq!(reasons("b", Some("bdm-b")), "live session bdm-b");
        assert_eq!(reasons("c", None), "the bead is closed");
        assert_eq!(reasons("d", None), "the status of the bead is blocked");
        assert_eq!(reasons("e", None), "the bead is deferred");
        assert_eq!(reasons("gone", None), "bd does not know the bead");

        // Each refused bead of an add. A blocked bead is permitted.
        let check = |id: &str, live| {
            let bead = beads.iter().find(|bead| bead.id.as_str() == id);
            check_bead(id, bead, live)
        };
        check("a", None).unwrap();
        assert!(matches!(check("gone", None), Err(QueueError::NoBead(_))));
        assert!(matches!(check("c", None), Err(QueueError::Closed(_))));
        let live = check("b", Some("bdm-b"));
        assert!(matches!(live, Err(QueueError::Live { .. })));
    }
}

//! One read-only model of all work in a workspace (ARCHITECTURE 8.47).
//!
//! A run executes work one time. `bdm` has four kinds of records for it: the
//! agent sessions, the queue, the voyages and the delegated runs. This module
//! gives each execution of them one time, with the same fields. The CLI, the
//! TUI and `bdm-bridge` use these values, so they cannot tell different
//! things.
//!
//! - [`Work::read`] reads the records. It writes nothing.
//! - [`Work::runs`] makes the [`Runs`]. It does no I/O.
//! - [`Runs::list`], [`Runs::find`] and [`Runs::summary`] give the values of
//!   the three commands `bdm run list`, `status` and `summary`.
//! - [`control`] has the valid actions of each run and the list Needs
//!   attention.
//!
//! A new field or a new value of an enumeration keeps [`RUNS_VERSION`]. A
//! reader must accept a value that it does not know. A removal or a new
//! meaning needs a new version.

mod build;
mod claims;
pub mod control;
mod course;
mod delegated;
mod direct;
mod read;

#[cfg(test)]
mod tests;

use std::fmt;

use beadmux_beads::Bead;
use chrono::{DateTime, TimeDelta, Utc};
use serde::{Serialize, Serializer};

use crate::decisions::one_line;
use crate::engine::bead::BeadState;
use crate::queue::WaitReason;
use crate::session::model::AgentStatus;

pub use crate::course::status::{Step, StepState};
pub use control::{Action, ActionKind, Attention, Confirm, Unavailable, session_mark};
pub(crate) use direct::id;
pub use direct::session_run;
pub use read::Work;

/// The version of the JSON of [`List`], [`Single`] and [`Summary`].
pub const RUNS_VERSION: u32 = 1;
/// The most finished runs in a [`List`] without `all`.
pub const LIST_FINISHED: usize = 20;
/// The most runs in a [`Summary`].
pub const SUMMARY_MAX: usize = 20;
/// The most bead ids in a [`Line`].
const LINE_BEADS: usize = 5;
/// The longest text in a [`Line`], in characters.
const LINE_TEXT: usize = 200;

/// The record that has the run now.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Source {
    /// An agent session that no other record owns.
    Session,
    /// An entry of the queue.
    Queue,
    /// A voyage: a run of a saved or a built-in workflow.
    Voyage,
    /// A delegated run with a coordinator.
    Delegated,
}

/// Where the operator looks for the run. [`Run::state`], [`Run::outcome`] and
/// [`Run::reason`] keep the cause.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Group {
    /// The run has a [`Request`]. This comes before each other group.
    NeedsAttention,
    /// The run is not ended and asks for nothing. An idle agent and a paused
    /// run are here too.
    Running,
    /// The run did not start.
    Queued,
    Finished,
}

impl Group {
    pub fn label(self) -> &'static str {
        match self {
            Self::NeedsAttention => "needs attention",
            Self::Running => "running",
            Self::Queued => "queued",
            Self::Finished => "finished",
        }
    }
}

/// What the run does now.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum State {
    Queued,
    Starting,
    /// An agent or `bdm` works. A wait for the CI or for an agent slot is here
    /// too, with its reason.
    Running,
    /// The agent ended its turn and waits for a prompt. This is not a result.
    Idle,
    /// The run goes on only after an answer of the operator.
    Waiting,
    /// The operator paused the run.
    Paused,
    /// The process that had the run stopped. Its last action has no certain
    /// result.
    Interrupted,
    /// See [`Run::outcome`].
    Finished,
    /// `bdm` cannot read the state.
    Unknown,
}

impl State {
    pub fn label(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Starting => "starting",
            Self::Running => "running",
            Self::Idle => "idle",
            Self::Waiting => "waiting",
            Self::Paused => "paused",
            Self::Interrupted => "interrupted",
            Self::Finished => "finished",
            Self::Unknown => "unknown",
        }
    }
}

/// How a run finished.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Outcome {
    /// Each step passed. Only a run with recorded step results gets this.
    Completed,
    /// The agent ended without a failure, and no record tells if its work is
    /// complete.
    Ended,
    Failed,
    /// The operator has the remaining work.
    HandedOff,
}

impl Outcome {
    pub fn label(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Ended => "ended",
            Self::Failed => "failed",
            Self::HandedOff => "handed off",
        }
    }
}

/// What the operator must do. The first one is the most urgent.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Need {
    /// An agent session shows a dialog of its provider.
    Dialog,
    /// A question of an agent or of a step.
    Decision,
    /// An agent asks for a permission: a queue entry or a plan.
    Approval,
    /// A run gave a bead to the operator.
    Escalation,
    /// Something stopped, and `bdm` cannot continue it alone.
    Inspect,
}

impl Need {
    /// The word in the JSON.
    fn word(self) -> &'static str {
        match self {
            Self::Dialog => "dialog",
            Self::Decision => "decision",
            Self::Approval => "approval",
            Self::Escalation => "escalation",
            Self::Inspect => "inspect",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Dialog => "dialog in the session",
            Self::Decision => "needs a decision",
            Self::Approval => "needs an approval",
            Self::Escalation => "needs help with a bead",
            Self::Inspect => "needs an inspection",
        }
    }
}

/// One thing that the run needs from the operator.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Request {
    pub need: Need,
    /// Why. The text can come from an agent: it is untrusted.
    pub text: String,
    /// The agent session with the dialog.
    pub session: Option<String>,
    /// The record in the decision inbox.
    pub decision: Option<String>,
    /// The bead of the request, when it is about one bead of the run.
    pub bead: Option<String>,
    /// The agent session that the request is about, when it shows no dialog.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// The number of the attempt on the step or on the bead, from 1.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attempt: Option<u32>,
    /// The question of a voyage. A record in the inbox has it as its key.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub question: Option<String>,
}

impl Request {
    fn new(need: Need, text: impl Into<String>) -> Self {
        Self {
            need,
            text: text.into(),
            session: None,
            decision: None,
            bead: None,
            agent: None,
            attempt: None,
            question: None,
        }
    }
}

/// A bead of a run.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ScopeBead {
    pub id: String,
    /// `None`: `bd` does not know the bead, or `bdm` cannot read `bd`.
    pub title: Option<String>,
    /// The status in `bd`. `closed` does not tell that the run is finished.
    pub status: Option<&'static str>,
}

/// What the run works on.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
pub struct Scope {
    /// The run works on the project and not on a bead.
    pub project: bool,
    /// The approved and the touched beads, in the order of their ids.
    pub beads: Vec<ScopeBead>,
    pub epic: Option<String>,
    /// The key of the Linear issue, before its import.
    pub issue: Option<String>,
    /// The number of the pull request that the run reviews.
    pub pull_request: Option<u64>,
    /// The branch that the run reviews.
    pub branch: Option<String>,
}

/// The role of an agent in its run.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Role {
    /// The agent of a project session without a run.
    Project,
    Coordinator,
    Worker,
    /// It reads a bead before the work.
    Reader,
    Reviewer,
    /// It runs the checks.
    Validator,
    /// Another agent that a project session started.
    Helper,
}

impl Role {
    pub fn label(self) -> &'static str {
        match self {
            Self::Project => "project",
            Self::Coordinator => "coordinator",
            Self::Worker => "worker",
            Self::Reader => "reader",
            Self::Reviewer => "reviewer",
            Self::Validator => "validator",
            Self::Helper => "helper",
        }
    }
}

/// An agent of a run.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Agent {
    pub role: Role,
    /// The session name. Another session can have it later, so it is an
    /// identity only when `is_present` is true.
    pub session: String,
    /// The session of this run exists: its record or its tmux session. When
    /// this is false, a command with the name can reach another session.
    pub is_present: bool,
    /// The id of the agent definition.
    pub agent: Option<String>,
    pub bead: Option<String>,
    /// `starting`, `running`, `waiting`, `idle`, `exited` or `unknown`.
    /// `None`: the session is not present.
    #[serde(serialize_with = "status_word")]
    pub status: Option<AgentStatus>,
    pub started_at: Option<DateTime<Utc>>,
    /// The identity of its present start ([`session_mark`]). A resume has
    /// another one.
    #[serde(skip)]
    pub mark: Option<String>,
}

impl Agent {
    /// The agent can still run.
    pub fn is_live(&self) -> bool {
        self.status.is_some_and(AgentStatus::is_live)
    }

    fn works(&self) -> bool {
        matches!(
            self.status,
            Some(AgentStatus::Starting | AgentStatus::Running)
        )
    }
}

fn status_word<S: Serializer>(status: &Option<AgentStatus>, out: S) -> Result<S::Ok, S::Error> {
    match status {
        Some(status) => out.serialize_some(&status.label().to_lowercase()),
        None => out.serialize_none(),
    }
}

/// The present step, or the last one of a finished run.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Current {
    pub id: String,
    pub name: String,
    /// The place in [`Run::steps`], from 1.
    pub number: usize,
    /// The attempt, from 1. 0: the step did not start.
    pub attempt: u32,
}

/// The work of a coordinated run on one bead.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct BeadWork {
    pub bead: String,
    /// `None`: the run did not start the bead.
    #[serde(serialize_with = "bead_word")]
    pub state: Option<BeadState>,
    /// The starts, the retries and the fixes.
    pub attempts: u8,
    pub branch: Option<String>,
    /// The verified commit.
    pub commit: Option<String>,
    /// Why the bead has this state. The text can come from an agent: it is
    /// untrusted.
    pub reason: Option<String>,
}

impl BeadWork {
    pub fn label(&self) -> &'static str {
        self.state.map_or("not started", BeadState::as_str)
    }
}

fn bead_word<S: Serializer>(state: &Option<BeadState>, out: S) -> Result<S::Ok, S::Error> {
    state.map(BeadState::as_str).serialize(out)
}

/// The proposal of a deliver run. It tells what is on the branch. It gives no
/// permission to publish or to merge.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Combined {
    /// The deliver run.
    pub run: String,
    pub branch: String,
    /// The branch where the proposal starts.
    pub base: String,
    /// The commit of the branch. `None`: nothing is combined yet.
    pub head: Option<String>,
    /// The beads whose verified commit is on the branch.
    pub beads: Vec<String>,
    /// The beads of the proposal.
    pub total: usize,
}

impl fmt::Display for Combined {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (beads, total) = (self.beads.len(), self.total);
        write!(
            f,
            "{beads} of {total} beads on {} from {}",
            self.branch, self.base
        )?;
        write!(f, " ({})", self.run)
    }
}

/// What [`Progress`] counts.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Unit {
    Steps,
    /// Verified beads. A closed bead without a verify does not count.
    Beads,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct Progress {
    pub done: usize,
    /// `None`: `bdm` cannot read the beads of the epic.
    pub total: Option<usize>,
    pub unit: Unit,
}

/// The place of a run in the queue.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Queued {
    /// From 1.
    pub position: usize,
    /// The operator paused the queue.
    pub is_paused: bool,
    /// The values of `waits_for` in `bdm queue list --json`, without the
    /// reason `slot`: only the process that starts agents counts the slots.
    pub waits_for: Vec<WaitReason>,
}

/// One execution of work.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Run {
    /// The identity. It stays while the work does not change:
    /// `voyage-…` and `run-…` are the ids of the records, and `agent-…` and
    /// `queue-…` come from the values that a record never changes.
    pub id: String,
    pub source: Source,
    /// The run has no real effect.
    pub simulation: bool,
    /// The name of the workflow, else of the one action.
    pub title: String,
    pub scope: Scope,
    pub group: Group,
    pub state: State,
    /// Only for [`State::Finished`].
    pub outcome: Option<Outcome>,
    /// Why the run waits, stopped or ended. The text can come from an agent:
    /// it is untrusted.
    pub reason: Option<String>,
    /// The next action, of the operator or of `bdm`.
    pub next: Option<String>,
    /// The most urgent first. Not empty: the group is
    /// [`Group::NeedsAttention`]. A run counts one time for the operator.
    pub requests: Vec<Request>,
    /// Only for [`Source::Queue`].
    pub queue: Option<Queued>,
    pub steps: Vec<Step>,
    pub current: Option<Current>,
    pub progress: Progress,
    pub agents: Vec<Agent>,
    /// The valid actions now. See [`Run::action`].
    pub actions: Vec<Action>,
    /// The actions with a reason against them that the state of the run does
    /// not tell.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unavailable: Vec<Unavailable>,
    /// The run whose agent started this run, or the implement run of a
    /// deliver run.
    pub parent: Option<String>,
    /// The work on each bead of a coordinated run, in the order of
    /// [`Scope::beads`].
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub work: Vec<BeadWork>,
    /// The combined result of a coordinated run. An implement run has the one
    /// of its newest deliver run.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub combined: Option<Combined>,
    /// The pull request that the run made.
    pub pull_request: Option<String>,
    pub started_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub ended_at: Option<DateTime<Utc>>,
}

impl Run {
    /// The operator must do something.
    pub fn needs_attention(&self) -> bool {
        self.group == Group::NeedsAttention
    }

    /// True when the run works on `bead`. A coordinated run works on its epic and
    /// on each of its beads.
    pub fn works_on(&self, bead: &str) -> bool {
        self.scope.epic.as_deref() == Some(bead) || self.scope.beads.iter().any(|b| b.id == bead)
    }

    /// The state for the operator, for example `needs a decision` or
    /// `failed`.
    pub fn label(&self) -> &'static str {
        match (self.requests.first(), self.outcome) {
            (Some(request), _) => request.need.label(),
            (None, Some(outcome)) => outcome.label(),
            (None, None) => self.state.label(),
        }
    }

    fn line(&self) -> Line {
        let short = |text: &String| one_line(text).chars().take(LINE_TEXT).collect::<String>();
        let beads = self.scope.beads.iter().map(|bead| bead.id.clone());
        Line {
            id: self.id.clone(),
            source: self.source,
            simulation: self.simulation,
            title: short(&self.title),
            beads: beads.take(LINE_BEADS).collect(),
            more_beads: self.scope.beads.len().saturating_sub(LINE_BEADS),
            group: self.group,
            state: self.state,
            outcome: self.outcome,
            needs: self.requests.iter().map(|request| request.need).collect(),
            waiting_sessions: self
                .agents
                .iter()
                .filter(|agent| agent.status == Some(AgentStatus::Waiting))
                .map(|agent| agent.session.clone())
                .collect(),
            reason: self.reason.as_ref().map(short),
            next: self.next.as_ref().map(short),
            current: self.current.as_ref().map(|current| Current {
                name: short(&current.name),
                ..current.clone()
            }),
            progress: self.progress,
            started_at: self.started_at,
            updated_at: self.updated_at,
        }
    }
}

/// Data that `bdm` cannot read. Its runs are not in the list, and their agents
/// show as independent runs.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Problem {
    /// `sessions`, `beads`, `queue`, `voyage` or `delegated`.
    pub source: &'static str,
    /// The id of the run with the bad record.
    pub run: Option<String>,
    pub text: String,
}

/// The number of runs in each group.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
pub struct Counts {
    pub needs_attention: usize,
    pub running: usize,
    pub queued: usize,
    pub finished: usize,
}

/// All runs of a workspace.
#[derive(Clone, Debug, PartialEq)]
pub struct Runs {
    /// The groups in the order of [`Group`], the queue in its order, and the
    /// newest first in each other group.
    pub runs: Vec<Run>,
    /// The open questions that no run of the list asked, for example of an
    /// agent session that is gone.
    pub unowned: Vec<Request>,
    pub problems: Vec<Problem>,
}

/// The JSON of `bdm run list`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct List<'a> {
    pub version: u32,
    /// The counts of all runs, also of those that are not in the list.
    pub counts: Counts,
    pub runs: Vec<&'a Run>,
    /// The older finished runs that are not in the list.
    pub more: usize,
    pub problems: &'a [Problem],
}

/// The JSON of `bdm run status`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Single<'a> {
    pub version: u32,
    /// The same values as in the list.
    pub run: &'a Run,
    pub problems: &'a [Problem],
}

/// A short form of a [`Run`] with the same values.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Line {
    pub id: String,
    pub source: Source,
    pub simulation: bool,
    pub title: String,
    /// The first beads of the scope.
    pub beads: Vec<String>,
    pub more_beads: usize,
    pub group: Group,
    pub state: State,
    pub outcome: Option<Outcome>,
    /// The needs of the requests, in their order.
    pub needs: Vec<Need>,
    /// The sessions of the run that show a dialog. `bdm ls` has them too, so a
    /// reader that counts both must not count them two times.
    pub waiting_sessions: Vec<String>,
    pub reason: Option<String>,
    pub next: Option<String>,
    pub current: Option<Current>,
    pub progress: Progress,
    pub started_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// The runs that ended in the last 24 hours.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
pub struct Recent {
    pub completed: usize,
    pub ended: usize,
    pub failed: usize,
    pub handed_off: usize,
}

/// The JSON of `bdm run summary`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Summary {
    pub version: u32,
    pub counts: Counts,
    /// At most [`SUMMARY_MAX`] runs that are not finished.
    pub runs: Vec<Line>,
    /// The other runs that are not finished.
    pub more: usize,
    pub recent: Recent,
    /// The number of [`Runs::problems`].
    pub problems: usize,
}

/// Why [`Runs::find`] gives no run.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum FindError {
    #[error("no run {0}. `bdm run list --all` shows the runs")]
    Unknown(String),
    #[error("{target} has more than one run. Give the id of one of them: {}", ids.join(", "))]
    Ambiguous { target: String, ids: Vec<String> },
    #[error("bdm cannot read the run {id}: {text}")]
    Unreadable { id: String, text: String },
}

impl Runs {
    pub fn counts(&self) -> Counts {
        let mut counts = Counts::default();
        for run in &self.runs {
            *match run.group {
                Group::NeedsAttention => &mut counts.needs_attention,
                Group::Running => &mut counts.running,
                Group::Queued => &mut counts.queued,
                Group::Finished => &mut counts.finished,
            } += 1;
        }
        counts
    }

    /// The runs that are not finished, and the newest finished ones. With
    /// `all`, each run.
    pub fn list(&self, all: bool) -> List<'_> {
        let counts = self.counts();
        let more = match all {
            true => 0,
            false => counts.finished.saturating_sub(LIST_FINISHED),
        };
        // The finished runs are last, the oldest at the end.
        let shown = self.runs.len() - more;
        List {
            version: RUNS_VERSION,
            counts,
            runs: self.runs.iter().take(shown).collect(),
            more,
            problems: &self.problems,
        }
    }

    /// The run with the id `target`, else the one run that has the session, the
    /// bead or the epic `target`. A session name gives only the run of the session
    /// that has this name now, never an older run.
    pub fn find(&self, target: &str) -> Result<&Run, FindError> {
        if let Some(run) = self.runs.iter().find(|run| run.id == target) {
            return Ok(run);
        }
        let is_target = |problem: &&Problem| problem.run.as_deref() == Some(target);
        if let Some(problem) = self.problems.iter().find(is_target) {
            return Err(FindError::Unreadable {
                id: target.to_owned(),
                text: problem.text.clone(),
            });
        }
        let has_session = |run: &&Run| {
            let mut agents = run.agents.iter();
            agents.any(|agent| agent.is_present && agent.session == target)
        };
        let mut found: Vec<&Run> = self.runs.iter().filter(has_session).collect();
        if found.is_empty() {
            found = self
                .runs
                .iter()
                .filter(|run| run.works_on(target))
                .collect();
        }
        match found[..] {
            [] => Err(FindError::Unknown(target.to_owned())),
            [run] => Ok(run),
            _ => Err(FindError::Ambiguous {
                target: target.to_owned(),
                ids: found.iter().map(|run| run.id.clone()).collect(),
            }),
        }
    }

    pub fn single<'a>(&'a self, run: &'a Run) -> Single<'a> {
        Single {
            version: RUNS_VERSION,
            run,
            problems: &self.problems,
        }
    }

    pub fn summary(&self, now: DateTime<Utc>) -> Summary {
        let open = self.runs.iter().filter(|run| run.group != Group::Finished);
        let mut recent = Recent::default();
        for run in &self.runs {
            let is_recent = run
                .ended_at
                .is_some_and(|at| now - at < TimeDelta::hours(24));
            if let (Some(outcome), true) = (run.outcome, is_recent) {
                *match outcome {
                    Outcome::Completed => &mut recent.completed,
                    Outcome::Ended => &mut recent.ended,
                    Outcome::Failed => &mut recent.failed,
                    Outcome::HandedOff => &mut recent.handed_off,
                } += 1;
            }
        }
        Summary {
            version: RUNS_VERSION,
            counts: self.counts(),
            more: open.clone().count().saturating_sub(SUMMARY_MAX),
            runs: open.take(SUMMARY_MAX).map(Run::line).collect(),
            recent,
            problems: self.problems.len(),
        }
    }
}

/// The beads of `ids`, each one time, with their values in `bd`.
fn scope_beads<'a>(
    ids: impl IntoIterator<Item = &'a str>,
    beads: Option<&[Bead]>,
) -> Vec<ScopeBead> {
    let ids: std::collections::BTreeSet<&str> = ids.into_iter().collect();
    let scoped = ids.into_iter().map(|id| {
        let bead = beads.and_then(|all| all.iter().find(|bead| bead.id.as_str() == id));
        ScopeBead {
            id: id.to_owned(),
            title: bead.map(|bead| bead.title.clone()),
            status: bead.map(|bead| bead.status.as_str()),
        }
    });
    scoped.collect()
}

//! The runs of a project, from the reply of `bdm run summary --json`
//! (docs/guide.md). A `bdm` without this command gives only its voyages, from
//! `bdm course summary --json`. The bridge only reads them.

use std::collections::HashSet;

use serde::Deserialize;

use crate::summary::{InvalidReply, waiting_sessions};

/// The version of both JSON forms that the bridge knows.
const VERSION: u32 = 1;

/// The runs that are not finished, and the count of those that ended.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Runs {
    version: u32,
    /// The counts of the guest, also of the runs that are not in the list.
    pub counts: Counts,
    /// Those that need the operator are first. The texts are of the guest.
    pub runs: Vec<Run>,
    pub recent: Recent,
    /// The records that the `bdm` of the guest cannot read.
    pub problems: u64,
    /// The guest is older and tells only its voyages. Other work can exist.
    #[serde(skip)]
    pub is_partial: bool,
    #[serde(skip)]
    attention: u64,
}

/// The number of runs in each group.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
pub struct Counts {
    pub needs_attention: u64,
    pub running: u64,
    pub queued: u64,
}

/// The runs that ended in the last 24 hours.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
pub struct Recent {
    pub completed: u64,
    pub ended: u64,
    pub failed: u64,
    pub handed_off: u64,
}

/// One run. All other fields stay in the reply.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Run {
    pub id: String,
    pub source: Source,
    pub simulation: bool,
    pub title: String,
    /// The first beads of the run.
    pub beads: Vec<String>,
    pub more_beads: u64,
    pub group: Group,
    pub state: State,
    pub outcome: Option<Outcome>,
    /// The most urgent first.
    pub needs: Vec<Need>,
    waiting_sessions: Vec<String>,
    pub reason: Option<String>,
    pub next: Option<String>,
    pub current: Option<Current>,
    pub progress: Progress,
}

/// The present step.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Current {
    pub name: String,
    /// From 1.
    pub number: u64,
    /// 0: the step did not start.
    pub attempt: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Progress {
    pub done: u64,
    /// `None`: the guest does not know it.
    pub total: Option<u64>,
    pub unit: Unit,
}

// Each enumeration has `Unknown` for the values of a later `bdm`.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Source {
    Session,
    Queue,
    Voyage,
    Delegated,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Group {
    NeedsAttention,
    Running,
    Queued,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum State {
    Queued,
    Starting,
    Running,
    Idle,
    Waiting,
    Paused,
    Interrupted,
    Finished,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Outcome {
    Completed,
    Ended,
    Failed,
    HandedOff,
    #[serde(other)]
    Unknown,
}

/// What a run needs from the operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Need {
    /// A dialog of the provider in an agent session.
    Dialog,
    Decision,
    Approval,
    /// A run gave a bead to the operator.
    Escalation,
    Inspect,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Unit {
    Steps,
    Beads,
    #[serde(other)]
    Unknown,
}

impl Run {
    pub fn needs_operator(&self) -> bool {
        self.group == Group::NeedsAttention
    }

    /// The words of `bdm run` for the state.
    pub fn label(&self) -> &'static str {
        if let Some(need) = self.needs.first() {
            return match need {
                Need::Dialog => "dialog in the session",
                Need::Decision => "needs a decision",
                Need::Approval => "needs an approval",
                Need::Escalation => "needs help with a bead",
                Need::Inspect => "needs an inspection",
                Need::Unknown => "needs you",
            };
        }
        match (self.outcome, self.state) {
            (Some(Outcome::Completed), _) => "completed",
            (Some(Outcome::Ended), _) => "ended",
            (Some(Outcome::Failed), _) => "failed",
            (Some(Outcome::HandedOff), _) => "handed off",
            (Some(Outcome::Unknown), _) | (None, State::Finished) => "finished",
            (None, State::Queued) => "queued",
            (None, State::Starting) => "starting",
            (None, State::Running) => "running",
            (None, State::Idle) => "idle",
            (None, State::Waiting) => "waiting",
            (None, State::Paused) => "paused",
            (None, State::Interrupted) => "interrupted",
            (None, State::Unknown) => "unknown state",
        }
    }

    /// The key that shows this work in the `bdm` of the guest (docs/keys.md).
    pub fn key(&self) -> Option<char> {
        match (self.source, self.needs.first()) {
            (Source::Voyage, _) => Some('W'),
            (Source::Queue, _) => Some('Q'),
            // The inbox has the questions and the dialogs of all sessions.
            (Source::Session | Source::Delegated, Some(Need::Dialog | Need::Decision)) => Some('i'),
            (Source::Delegated, _) => Some('O'),
            (Source::Session | Source::Unknown, _) => None,
        }
    }
}

impl Runs {
    /// Reads `reply`, the output of `bdm run summary --json`. `agents` is the
    /// output of `bdm ls --json` of the same check.
    pub fn parse(reply: &[u8], agents: &[u8]) -> Result<Self, InvalidReply> {
        let runs = serde_json::from_slice(reply).ok();
        let runs = runs.filter(|runs: &Self| runs.version == VERSION);
        Ok(runs.ok_or(InvalidReply::Runs)?.with_attention(agents))
    }

    /// The same for `bdm course summary --json` of an older guest.
    pub fn parse_voyages(reply: &[u8], agents: &[u8]) -> Result<Self, InvalidReply> {
        let old = serde_json::from_slice(reply).ok();
        let old = old.filter(|old: &Voyages| old.version == VERSION);
        Ok(Self::from(old.ok_or(InvalidReply::Voyages)?).with_attention(agents))
    }

    /// The things that need the operator: each run one time, and each waiting
    /// agent that no run has.
    pub fn attention(&self) -> u64 {
        self.attention
    }

    fn with_attention(mut self, agents: &[u8]) -> Self {
        let waiting = waiting_sessions(agents);
        let listed = self.runs.iter().filter(|run| run.needs_operator());
        let shown = listed.clone().count() as u64;
        let hidden = self.counts.needs_attention.saturating_sub(shown);
        let sessions: HashSet<&String> = listed.flat_map(|run| &run.waiting_sessions).collect();
        let is_free = |name: &&Option<String>| !name.as_ref().is_some_and(|n| sessions.contains(n));
        let free = waiting.iter().filter(is_free).count() as u64;
        // Such an agent can belong to a run that is not in the list.
        self.attention = self.counts.needs_attention + free.saturating_sub(hidden);
        self
    }
}

/// The reply of `bdm course summary --json`.
#[derive(Deserialize)]
struct Voyages {
    version: u32,
    voyages: Vec<Voyage>,
    /// The open voyages that are not in the list.
    more: u64,
    finished: u64,
    failed: u64,
    unreadable: u64,
}

#[derive(Deserialize)]
struct Voyage {
    id: String,
    course: String,
    issue: Option<String>,
    simulation: bool,
    phase: State,
    need: Option<VoyageNeed>,
    navpoint: String,
    step: u64,
    steps: u64,
    attempt: u64,
    reason: Option<String>,
    next: Option<String>,
    session: Option<String>,
    implementation_finished: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum VoyageNeed {
    Dialog,
    Decision,
    Inspect,
    /// The operator chose it, so the run needs nothing.
    Paused,
    #[serde(other)]
    Unknown,
}

impl From<Voyages> for Runs {
    fn from(old: Voyages) -> Self {
        let runs: Vec<Run> = old.voyages.into_iter().map(Run::from).collect();
        let needs_attention = runs.iter().filter(|run| run.needs_operator()).count() as u64;
        Self {
            version: old.version,
            counts: Counts {
                needs_attention,
                // Those that need the operator are first in the list.
                running: runs.len() as u64 - needs_attention + old.more,
                queued: 0,
            },
            runs,
            recent: Recent {
                completed: old.finished,
                failed: old.failed,
                ..Recent::default()
            },
            problems: old.unreadable,
            is_partial: true,
            attention: 0,
        }
    }
}

impl From<Voyage> for Run {
    fn from(old: Voyage) -> Self {
        let need = match old.need {
            None | Some(VoyageNeed::Paused) => None,
            Some(VoyageNeed::Dialog) => Some(Need::Dialog),
            Some(VoyageNeed::Decision) => Some(Need::Decision),
            Some(VoyageNeed::Inspect) => Some(Need::Inspect),
            Some(VoyageNeed::Unknown) => Some(Need::Unknown),
        };
        let finished = old
            .implementation_finished
            .then(|| "implementation finished, voyage not".to_owned());
        let reason: Vec<String> = finished.into_iter().chain(old.reason).collect();
        Self {
            id: old.id,
            source: Source::Voyage,
            simulation: old.simulation,
            title: old.course,
            beads: old.issue.into_iter().collect(),
            more_beads: 0,
            group: match need {
                Some(_) => Group::NeedsAttention,
                None => Group::Running,
            },
            state: match old.need {
                Some(VoyageNeed::Paused) => State::Paused,
                _ => old.phase,
            },
            outcome: None,
            needs: need.into_iter().collect(),
            waiting_sessions: old.session.into_iter().collect(),
            reason: (!reason.is_empty()).then(|| reason.join("; ")),
            next: old.next,
            current: Some(Current {
                name: old.navpoint,
                number: old.step,
                attempt: old.attempt,
            }),
            progress: Progress {
                done: old.step.saturating_sub(1),
                total: Some(old.steps),
                unit: Unit::Steps,
            },
        }
    }
}

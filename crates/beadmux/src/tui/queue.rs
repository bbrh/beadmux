//! The queue (ARCHITECTURE 8.30): its state, its changes and its text. The runs
//! ([`super::runs`]) have its keys. The changes are those of `bdm queue` ([`QueueOps`]).

use beadmux_beads::BeadId;
use beadmux_core::decisions::clean_line;
use beadmux_core::promote::StartValues;
use beadmux_core::queue::{ConfirmedStage, QueueEntry, QueueRecord};
use beadmux_core::slots::{Full, Room};
use beadmux_core::usage::Feature;
use chrono::{DateTime, TimeDelta, Utc};
use crossterm::event::KeyCode;
use ratatui::style::Style;
use ratatui::text::{Line, Span};

use super::app::{App, Level};
use super::fields::{choice_key, cycle, field_key, next_field};
use super::text::DocLine;
use super::theme;
use crate::cli::slots::used_text;
use crate::queue_ops::{QueueOps, no_stage_text};

/// The time from a count of the agent slots to the next one while the queue
/// is on the screen.
const ROOM_INTERVAL: TimeDelta = TimeDelta::seconds(5);

/// A request to the executor.
#[derive(Debug, Clone, PartialEq)]
pub enum Request {
    /// Counts the agent slots.
    LoadRoom,
    /// Changes the queue.
    Change(Change),
}

/// A message from the executor.
#[derive(Debug, Clone)]
pub enum Event {
    /// The queue record changed, also by another process, or `bdm` cannot
    /// read it.
    Record(Result<QueueRecord, String>),
    /// The use of the machine. `None`: the runtime does not work.
    Room(Result<Option<Room>, String>),
    /// The end of a [`Change`], with the record after it.
    Done {
        outcome: Outcome,
        /// The record after the change.
        record: Result<QueueRecord, String>,
    },
}

/// A bead for `bdm queue add`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Add {
    pub bead: String,
    /// `None`: the setting `agent.default` at the start.
    pub agent: Option<String>,
    /// The stage that the operator chose. `None`: the stage `none`.
    pub confirmed: Option<ConfirmedStage>,
}

/// A change of the queue: one command of `bdm queue`, or one add for each
/// picked bead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    Add(Vec<Add>),
    Approve {
        /// The entry that the operator saw.
        seen: Box<QueueEntry>,
        /// The agent that the operator chose. `None`: the default agent.
        agent: Option<String>,
        confirmed: Option<ConfirmedStage>,
    },
    Move {
        target: Target,
        /// The new position, from 1.
        position: usize,
    },
    Remove(Target),
    SetPaused(bool),
    /// Pauses or resumes one entry.
    SetRunPaused(Target, bool),
}

/// The entry that the operator selected. A new entry of the same bead has
/// another run, so a late change does not reach it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub run: String,
    pub bead: String,
}

impl From<&QueueEntry> for Target {
    fn from(entry: &QueueEntry) -> Self {
        Self {
            run: entry.run(),
            bead: entry.bead.clone(),
        }
    }
}

impl Change {
    /// The feature that a success of the change uses, as its command.
    pub fn feature(&self) -> Feature {
        match self {
            Self::Add(_) => Feature::QueueAdd,
            Self::Approve { .. } => Feature::QueueApprove,
            Self::Move { .. } => Feature::QueueMove,
            Self::Remove(_) => Feature::QueueRemove,
            Self::SetPaused(true) | Self::SetRunPaused(_, true) => Feature::QueuePause,
            Self::SetPaused(false) | Self::SetRunPaused(_, false) => Feature::QueueResume,
        }
    }
}

/// The result of a [`Change`].
#[derive(Debug, Clone)]
pub struct Outcome {
    /// The message for the operator.
    pub level: Level,
    /// See `level`.
    pub text: String,
    /// The feature that the change used. `None`: the queue did not change.
    pub used: Option<Feature>,
}

impl Outcome {
    /// A change that `bdm` could not make.
    pub fn failed(text: String) -> Self {
        Self {
            level: Level::Error,
            text,
            used: None,
        }
    }
}

/// Runs a change.
pub async fn run_change(ops: &QueueOps<'_>, change: Change) -> Outcome {
    let mut used = Some(change.feature());
    let mut warnings = Vec::new();
    let result = match change {
        Change::Add(beads) => return add_all(ops, beads).await,
        Change::Approve {
            seen,
            agent,
            confirmed,
        } => {
            let bead = seen.bead.clone();
            let confirmed = usable_stage(ops, &bead, confirmed, &mut warnings).await;
            let approved = approve(ops, *seen, agent, confirmed).await;
            approved.map(|()| format!("Approved {bead}."))
        }
        Change::Move {
            target: Target { run, bead },
            position,
        } => {
            let moved = ops.move_to(&run, position).await;
            moved.map(|position| format!("Moved {bead} to position {position}."))
        }
        Change::SetRunPaused(Target { run, bead }, paused) => {
            let changed = ops.set_run_paused(&run, paused).await;
            let text = if paused { "is paused" } else { "continues" };
            changed.map(|changed| {
                used.take_if(|_| !changed);
                format!("The entry of {bead} {text}.")
            })
        }
        Change::Remove(Target { run, bead }) => {
            let removed = ops.remove(&run).await;
            removed.map(|()| format!("Removed {bead} from the queue."))
        }
        Change::SetPaused(paused) => {
            let changed = ops.set_paused(paused).await;
            let text = match paused {
                true => "The queue is paused.",
                false => "The queue continues.",
            };
            changed.map(|changed| {
                // Another process was first.
                used.take_if(|_| !changed);
                text.to_owned()
            })
        }
    };
    let (level, text) = match result {
        Ok(text) if warnings.is_empty() => (Level::Info, text),
        Ok(text) => (Level::Warn, clean_line(&with(text, &warnings))),
        Err(error) => {
            let text = format!("Cannot change the queue: {error:#}");
            return Outcome::failed(clean_line(&text));
        }
    };
    Outcome { level, text, used }
}

/// Approves the entry `seen`. A new agent gets the check of
/// `bdm queue approve --agent`.
async fn approve(
    ops: &QueueOps<'_>,
    seen: QueueEntry,
    agent: Option<String>,
    confirmed: Option<ConfirmedStage>,
) -> anyhow::Result<()> {
    let caller = ops.check_approve().await?;
    if let Some(agent) = agent.as_ref().filter(|_| agent != seen.agent) {
        ops.check_agent(agent)?;
    }
    ops.approve(caller, seen, agent, confirmed).await
}

/// Adds each bead. A bead that `bdm` cannot add does not stop the others. All
/// beads are one use.
async fn add_all(ops: &QueueOps<'_>, beads: Vec<Add>) -> Outcome {
    let (mut added, mut warnings, mut errors) = (Vec::new(), Vec::new(), Vec::new());
    for add in beads {
        let result = match ops.check_add(&add.bead, add.agent).await {
            Ok(new) => {
                let waits = new.waits();
                let stage = usable_stage(ops, &add.bead, add.confirmed, &mut warnings).await;
                ops.add(new, stage).await.map(|position| (position, waits))
            }
            Err(error) => Err(error),
        };
        match result {
            Ok((position, waits)) => added.push((add.bead, position, waits)),
            Err(error) => errors.push(format!("cannot add {}: {error:#}", add.bead)),
        }
    }
    let mut text = match &added[..] {
        [] => String::new(),
        [(bead, position, _)] => format!("Added {bead} to the queue at position {position}."),
        many => format!("Added {} beads to the queue.", many.len()),
    };
    if added.iter().any(|(_, _, waits)| *waits) {
        text.push_str(" The operator must approve it.");
    }
    let level = match (errors.is_empty(), warnings.is_empty()) {
        (false, _) => Level::Error,
        (true, false) => Level::Warn,
        (true, true) => Level::Info,
    };
    errors.extend(warnings);
    Outcome {
        level,
        text: clean_line(&with(text, &errors)),
        used: (!added.is_empty()).then_some(Feature::QueueAdd),
    }
}

fn with(text: String, problems: &[String]) -> String {
    let problems = problems.join("; ");
    match (text.is_empty(), problems.is_empty()) {
        (_, true) => text,
        (true, false) => format!("The queue did not change: {problems}"),
        (false, false) => format!("{text} Warning: {problems}"),
    }
}

/// The stage `confirmed`, when a session can use it. Else the entry gets the
/// stage `none` and a warning, as with `bdm queue`.
async fn usable_stage(
    ops: &QueueOps<'_>,
    bead: &str,
    confirmed: Option<ConfirmedStage>,
    warnings: &mut Vec<String>,
) -> Option<ConfirmedStage> {
    let stage = confirmed?;
    match ops.check_stage(bead, &stage).await {
        Ok(()) => Some(stage),
        Err(error) => {
            warnings.push(no_stage_text(bead, &error));
            None
        }
    }
}

/// The queue in the TUI state.
#[derive(Debug, Default)]
pub struct QueueState {
    /// The last record that `bdm` could read.
    pub record: QueueRecord,
    /// Why `bdm` cannot read the record now.
    pub error: Option<String>,
    /// The last count of the agent slots.
    pub room: Option<Result<Option<Room>, String>>,
    /// The time of the request for the last count. `None` asks for a count.
    room_at: Option<DateTime<Utc>>,
    room_loads: bool,
    /// A change runs. The next one waits for its record, because a position
    /// is a place in the list on the screen.
    pub changing: bool,
    /// The bead that the tree selected last. `+` adds it, because the Queue
    /// row has no bead.
    pub bead: Option<BeadId>,
}

impl QueueState {
    /// The entry of the run `run`.
    pub fn entry(&self, run: &str) -> Option<&QueueEntry> {
        self.record.entries.iter().find(|entry| entry.run() == run)
    }

    /// The number of entries that wait for the approval of the operator.
    pub fn approvals(&self) -> usize {
        let entries = self.record.entries.iter();
        entries.filter(|entry| entry.approved_at.is_none()).count()
    }

    /// Stores a record. The use of the machine probably changed too.
    pub fn set_record(&mut self, record: Result<QueueRecord, String>) {
        self.room_at = None;
        match record {
            Ok(record) => {
                self.record = record;
                self.error = None;
            }
            Err(error) => self.error = Some(clean_line(&error)),
        }
    }

    /// Stores a count of the agent slots.
    pub fn set_room(&mut self, room: Result<Option<Room>, String>) {
        self.room_loads = false;
        self.room = Some(room);
    }

    /// Asks for a new count.
    pub fn reload_room(&mut self) {
        self.room_at = None;
    }

    /// True when the panel on the screen needs a count now. One count runs at a time.
    pub fn takes_room(&mut self, now: DateTime<Utc>) -> bool {
        let due = self.room_at.is_none_or(|at| now - at >= ROOM_INTERVAL);
        if self.room_loads || !due {
            return false;
        }
        self.room_loads = true;
        self.room_at = Some(now);
        true
    }

    /// Why the queue starts no agent now, as `bdm queue list` tells it.
    fn full(&self) -> Option<Full> {
        match self.room.as_ref()? {
            Ok(room) => room.as_ref()?.full(),
            Err(error) => Some(Full::Unknown {
                error: error.clone(),
            }),
        }
    }
}

/// A field of the form.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueField {
    /// The agent of the entry.
    Agent,
    /// The promotion stage, as in the start window.
    Promote,
}

/// The form of the approval of an entry. The start window adds the beads.
#[derive(Debug, Clone)]
pub struct QueueForm {
    pub entry: Box<QueueEntry>,
    pub title: String,
    pub field: QueueField,
    /// The ids and the names of the agents.
    pub agents: Vec<(String, String)>,
    /// 0: the default agent. Else the place in `agents`, from 1.
    pub agent: usize,
    /// The promotion and the expected paths of the bead, or why they are not
    /// valid.
    pub values: Result<StartValues, String>,
    /// The operator chose the stage of the bead. An agent can write it, so the
    /// form does not choose it.
    pub promote: bool,
    /// The first row on the screen after `PgUp` or `PgDn`, when the form is
    /// higher than the screen. `None`: the active field decides.
    pub scroll: Option<usize>,
}

impl QueueForm {
    /// The key of the form. The keys of each form change its fields and its
    /// choices.
    pub fn on_key(&mut self, key: KeyCode) {
        if let Some(forward) = field_key(key) {
            self.scroll = None;
            let fields = [QueueField::Agent, QueueField::Promote];
            self.field = next_field(&fields, self.field, forward);
        } else if let Some(forward) = choice_key(key) {
            self.scroll = None;
            match self.field {
                QueueField::Agent => {
                    self.agent = cycle(self.agent, self.agents.len() + 1, forward);
                }
                QueueField::Promote => self.promote = !self.promote && self.stage().is_some(),
            }
        }
    }

    /// The agent that the form shows. `None`: the default agent.
    pub fn agent_id(&self) -> Option<String> {
        let index = self.agent.checked_sub(1)?;
        self.agents.get(index).map(|(id, _)| id.clone())
    }

    /// The stage that the form shows.
    fn stage(&self) -> Option<ConfirmedStage> {
        let values = self.values.as_ref().ok()?;
        let promotion = values.promotion.clone().filter(|found| !found.is_none())?;
        Some(ConfirmedStage {
            promotion,
            paths: values.paths.clone(),
        })
    }

    /// The stage that the operator chose.
    pub fn confirmed(&self) -> Option<ConfirmedStage> {
        self.stage().filter(|_| self.promote)
    }
}

/// The title of the panel.
pub fn title(queue: &QueueState) -> String {
    let count = queue.record.entries.len();
    let noun = if count == 1 { "bead" } else { "beads" };
    let mut title = format!(" Queue · {count} {noun} ");
    match queue.approvals() {
        0 => {}
        1 => title.push_str("· 1 waits for approval "),
        n => title.push_str(&format!("· {n} wait for approval ")),
    }
    if queue.record.paused {
        title.push_str("· paused ");
    }
    title
}

/// The row of the project section: `≡ Queue`, and at the right the number of
/// beads and of the entries that wait for the approval. A narrow panel gets
/// the numbers without their words.
pub fn row_line(queue: &QueueState, width: usize) -> Line<'static> {
    let count = queue.record.entries.len();
    let noun = if count == 1 { "bead" } else { "beads" };
    let state = match (&queue.error, queue.record.paused) {
        (Some(_), _) => Some(Span::styled("error", theme::error())),
        (None, true) => Some(Span::styled("paused", theme::work())),
        (None, false) => None,
    };
    let numbers = |words: bool| {
        let (beads, approve) = match words {
            true => (format!("{count} {noun}"), " to approve"),
            false => (count.to_string(), ""),
        };
        let mut spans = vec![Span::styled(beads, theme::dim())];
        let approvals = queue.approvals();
        if approvals > 0 {
            spans.push(Span::styled(" · ", theme::faint()));
            spans.push(Span::styled(format!("{approvals}{approve}"), theme::work()));
        }
        spans
    };
    let with_state = |words| {
        let mut spans = Vec::new();
        if let Some(state) = &state {
            spans.extend([state.clone(), Span::styled(" · ", theme::faint())]);
        }
        spans.extend(numbers(words));
        spans
    };
    let mut spans = vec![Span::styled("≡ ", theme::accent()), Span::raw("Queue")];
    let columns = |spans: &[Span<'_>]| spans.iter().map(Span::width).sum::<usize>();
    let used = columns(&spans);
    let summaries = [
        with_state(true),
        with_state(false),
        numbers(true),
        numbers(false),
    ];
    let mut fitting = summaries.into_iter().map(|summary| {
        let gap = width.saturating_sub(used + columns(&summary));
        (gap, summary)
    });
    if let Some((gap, summary)) = fitting.find(|(gap, _)| *gap > 0) {
        spans.push(Span::raw(" ".repeat(gap)));
        spans.extend(summary);
    }
    Line::from(spans)
}

/// The lines above the entries, the most important one first: the pause, the
/// agent slots, and the error of the record.
pub fn header(queue: &QueueState) -> Vec<DocLine> {
    let styled = |text: String, style| DocLine::new(vec![Span::styled(text, style)]);
    let mut lines = Vec::new();
    if let Some(error) = &queue.error {
        let text = format!("Cannot read the queue: {error}");
        lines.push(styled(text, theme::error()));
    }
    if queue.record.paused {
        let text = "The queue is paused. P continues it.";
        lines.push(styled(text.to_owned(), theme::work()));
    }
    let slots = match &queue.room {
        None => "Agent slots: counting…".to_owned(),
        Some(Err(error)) => format!("Agent slots: {}", clean_line(error)),
        Some(Ok(None)) => "Agent slots: not known, tmux is not available".to_owned(),
        Some(Ok(Some(room))) => {
            let mut text = used_text(room);
            if let Some(limit) = room.project_limit {
                text.push_str(&format!(
                    ", this project {} of {limit}",
                    room.project_used()
                ));
            }
            match room.full() {
                // The numbers say it.
                None | Some(Full::Machine { .. } | Full::Project { .. }) => {}
                Some(full) => text.push_str(&format!(" · {full}")),
            }
            text
        }
    };
    let style = match queue.full() {
        Some(_) => theme::work(),
        None => Style::new(),
    };
    lines.push(styled(slots, style));
    lines
}

/// The live agent session of the work on a bead, as
/// [`crate::queue_ops::live_session`] finds it.
pub fn live_session<'a>(app: &'a App, bead: &str) -> Option<&'a str> {
    let mut sessions = app.sessions.iter();
    let live = sessions.find(|view| {
        let session = &view.session;
        view.is_live()
            && session.bead_id == bead
            && !session.is_review()
            && !session.is_validation()
    });
    live.map(|view| view.session.name.as_str())
}

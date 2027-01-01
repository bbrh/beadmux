//! The queue (ARCHITECTURE 8.30): the state of its panel, its changes and its
//! text. The changes are those of `bdm queue` ([`QueueOps`]).

use std::ops::Range;

use beadmux_beads::BeadId;
use beadmux_core::decisions::clean_line;
use beadmux_core::promote::StartValues;
use beadmux_core::queue::{ConfirmedStage, QueueEntry, QueueRecord, WaitReason, all_reasons};
use beadmux_core::slots::{Full, Room};
use beadmux_core::usage::Feature;
use chrono::{DateTime, TimeDelta, Utc};
use ratatui::style::Style;
use ratatui::text::{Line, Span};

use super::app::{App, Level, ProjectRow, SubRow};
use super::layout::Panel;
use super::text::{self, DocLine};
use super::{theme, view};
use crate::cli::queue::{adder_text, agent_text};
use crate::cli::slots::used_text;
use crate::queue_ops::{QueueOps, no_stage_text};

/// The time from a count of the agent slots to the next one while the panel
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
    /// The Queue panel has the keys.
    pub focus: bool,
    /// The selected entry of the panel.
    pub cursor: Cursor,
    /// The bead that the tree selected last. `+` adds it, because the Queue
    /// row has no bead.
    pub bead: Option<BeadId>,
    /// The row before `Q`. `Esc` and `Q` go back to it.
    pub back: Option<Back>,
}

/// The place that `Q` left.
#[derive(Debug)]
pub struct Back {
    pub row: Option<ProjectRow>,
    pub sub_row: Option<SubRow>,
    /// The panel on the screen, when the screen shows one panel.
    pub panel: Panel,
}

impl QueueState {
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

/// The selected entry of the Queue panel.
#[derive(Debug, Default)]
pub struct Cursor {
    /// The bead of the selected entry.
    pub selected: Option<String>,
    /// The last place of the selected entry, from 0: when the entry leaves the
    /// queue, the entry at its place is selected.
    index: usize,
}

impl Cursor {
    /// The place of the selected entry, from 0. `None`: the queue is empty.
    pub fn index(&self, entries: &[QueueEntry]) -> Option<usize> {
        let last = entries.len().checked_sub(1)?;
        let selected = self.selected.as_deref();
        let found = selected.and_then(|bead| entries.iter().position(|e| e.bead == bead));
        Some(found.unwrap_or(self.index.min(last)))
    }

    /// Selects the entry at `index`, or the last one.
    pub fn select(&mut self, entries: &[QueueEntry], index: usize) {
        self.index = index.min(entries.len().saturating_sub(1));
        self.selected = entries.get(self.index).map(|entry| entry.bead.clone());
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

/// What `Enter` in the form does.
#[derive(Debug, Clone)]
pub enum FormKind {
    /// Adds beads. The form asks for each bead, because each one has its own
    /// stage. The changes start after the last one.
    Add {
        /// The beads that got their answer.
        done: Vec<Add>,
        /// The beads after the current one.
        next: Vec<BeadId>,
        /// The beads are the picked beads.
        picked: bool,
        /// The current bead is not picked now. The form stays on it, so that
        /// a key does not go to a different bead, and `Enter` skips it.
        dropped: bool,
    },
    /// Approves this entry.
    Approve(Box<QueueEntry>),
}

/// The form of an add or of an approval for the bead `bead`.
#[derive(Debug, Clone)]
pub struct QueueForm {
    pub kind: FormKind,
    pub bead: String,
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
    /// True for the add of the picked beads.
    pub fn on_picks(&self) -> bool {
        matches!(self.kind, FormKind::Add { picked: true, .. })
    }

    /// Removes the beads that `is_picked` refuses from the add, also those
    /// that have their answer.
    pub fn keep_beads(&mut self, is_picked: impl Fn(&BeadId) -> bool) {
        let keep = |bead: &str| is_picked(&BeadId::from(bead));
        if let FormKind::Add {
            done,
            next,
            dropped,
            ..
        } = &mut self.kind
        {
            done.retain(|add| keep(&add.bead));
            next.retain(|id| is_picked(id));
            *dropped = !keep(&self.bead);
        }
    }

    /// The other field.
    pub fn next_field(&mut self) {
        self.scroll = None;
        self.field = match self.field {
            QueueField::Promote => QueueField::Agent,
            QueueField::Agent => QueueField::Promote,
        };
    }

    /// Selects the next or the previous value of the field.
    pub fn change(&mut self, forward: bool) {
        self.scroll = None;
        match self.field {
            QueueField::Agent => {
                let count = self.agents.len() + 1;
                let step = if forward { 1 } else { count - 1 };
                self.agent = (self.agent + step) % count;
            }
            QueueField::Promote => self.promote = !self.promote && self.stage().is_some(),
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
        let text = "The queue is paused. p continues it.";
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

/// The lines of all entries in `width` columns, and the range of the lines of
/// each entry. An entry has two lines: the bead with its title, and why it
/// waits, the agent, who added it and the stage. The reason is first, because
/// a narrow panel cuts the line. The selected entry shows these texts in full.
pub fn entry_lines(
    app: &App,
    selected: Option<usize>,
    width: usize,
) -> (Vec<Line<'static>>, Vec<Range<usize>>) {
    let entries = &app.queue.record.entries;
    let full = app.queue.full();
    let number_width = entries.len().to_string().len();
    let indent = 2 + number_width + 1;
    let mut lines = Vec::new();
    let mut ranges = Vec::with_capacity(entries.len());
    for (index, entry) in entries.iter().enumerate() {
        let is_selected = selected == Some(index);
        let bead = app.tree.as_ref();
        let bead = bead.and_then(|tree| tree.bead(&BeadId::from(entry.bead.as_str())));
        let (pointer, style) = if is_selected {
            ("› ", theme::accent_bold())
        } else {
            ("  ", theme::accent())
        };
        // An agent can write the title and the ids.
        let first = DocLine::new(vec![
            Span::styled(pointer, theme::accent_bold()),
            Span::styled(format!("{:>number_width$} ", index + 1), theme::dim()),
            Span::styled(clean_line(&entry.bead), style),
            Span::raw("  "),
            Span::raw(bead.map_or(String::new(), |bead| clean_line(&bead.title))),
        ]);
        let facts = format!(
            "agent {} · added by {} · stage {}",
            agent_text(entry),
            adder_text(&entry.added_by),
            entry.stage()
        );
        let (state, state_style) = state(app, entry, full.as_ref());
        let second = DocLine::new(vec![
            Span::raw(" ".repeat(indent)),
            Span::styled(state, state_style),
            Span::styled(" · ", theme::faint()),
            Span::styled(clean_line(&facts), theme::dim()),
        ]);
        let start = lines.len();
        if is_selected {
            let docs = [first, second].map(|line| line.indented(indent));
            lines.extend(text::wrap(&docs, width));
        } else {
            let columns = u16::try_from(width).unwrap_or(u16::MAX);
            let short = [first, second].map(|line| view::fit(Line::from(line.spans), columns));
            lines.extend(short);
        }
        ranges.push(start..lines.len());
    }
    (lines, ranges)
}

/// Why the entry waits, or that it can start.
fn state(app: &App, entry: &QueueEntry, full: Option<&Full>) -> (String, Style) {
    let Some(tree) = &app.tree else {
        return ("the beads are not loaded".to_owned(), theme::dim());
    };
    let live = live_session(app, &entry.bead);
    let reasons = all_reasons(entry, tree.beads(), live, full);
    if reasons.is_empty() {
        return if app.queue.record.paused {
            ("waits: the queue is paused".to_owned(), theme::work())
        } else if app.queue.room.is_none() {
            ("waits: counting the agent slots".to_owned(), theme::dim())
        } else {
            ("ready to start".to_owned(), theme::sent())
        };
    }
    let style = if reasons
        .iter()
        .any(|reason| matches!(reason, WaitReason::Failed { .. } | WaitReason::Missing))
    {
        theme::error()
    } else {
        theme::work()
    };
    let texts: Vec<String> = reasons.iter().map(ToString::to_string).collect();
    (clean_line(&format!("waits: {}", texts.join("; "))), style)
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

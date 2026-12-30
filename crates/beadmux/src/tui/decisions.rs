//! The decision inbox (`i`, ARCHITECTURE 8.22): the state of the dialog, its
//! rows and its text. The inbox shows the decision records, and the agent
//! sessions that wait at a dialog. A session row is a link to the session:
//! the inbox has no answer for a dialog.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use beadmux_beads::{Bead, BeadId, BeadStatus};
use beadmux_core::decisions::{
    self, Backend, Choice, Decisions, DeliveryState, Inspection, Record, Reply, State, clean_block,
    clean_line, one_line, sessions,
};
use beadmux_core::runtime::SessionView;
use beadmux_core::usage::Feature;
use chrono::{DateTime, Utc};
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use tui_input::Input;

use super::app::App;
use super::text::{self, DocLine};
use super::theme;

/// The largest width of the inbox.
const MAX_WIDTH: u16 = 104;
/// The text of each row of a session, and of each answer key on that row.
pub const DIALOG_TEXT: &str =
    "Only the operator answers a dialog, in the session. Enter opens the session.";

/// The key of a row of the inbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RowKey {
    /// A decision record, by its bead id.
    Record(BeadId),
    /// An agent session that waits at a dialog, by its session name.
    Session(String),
}

/// One row of the inbox.
#[derive(Debug, Clone, Copy)]
pub enum Row<'a> {
    Record(&'a Inspection),
    Session(&'a SessionView),
}

impl Row<'_> {
    pub fn key(&self) -> RowKey {
        match self {
            Self::Record(inspection) => RowKey::Record(inspection.record.id.clone()),
            Self::Session(view) => RowKey::Session(view.session.name.clone()),
        }
    }
}

/// A change of a decision record that the operator asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecisionAction {
    Answer {
        id: BeadId,
        reply: Reply,
    },
    Defer {
        id: BeadId,
        reason: Option<String>,
    },
    /// Ends the deferral.
    Resume {
        id: BeadId,
    },
}

impl DecisionAction {
    /// The message while the action runs.
    pub fn start_text(&self) -> String {
        match self {
            Self::Answer { id, .. } => format!("Answering the decision {id}…"),
            Self::Defer { id, .. } => format!("Deferring the decision {id}…"),
            Self::Resume { id } => format!("Opening the decision {id} again…"),
        }
    }

    /// The feature that a success of the action uses.
    pub fn feature(&self) -> Feature {
        match self {
            Self::Answer { reply, .. } => match reply.choice {
                Choice::Option(_) | Choice::Text(_) => Feature::DecisionsAnswer,
                Choice::Reject => Feature::DecisionsReject,
                Choice::TakeOver => Feature::DecisionsTakeOver,
            },
            Self::Defer { .. } => Feature::DecisionsDefer,
            Self::Resume { .. } => Feature::DecisionsResume,
        }
    }
}

/// Runs an action. Returns the message for the operator: the result, or
/// why the record did not change.
pub async fn run_action<B: Backend>(
    decisions: &Decisions<B>,
    action: &DecisionAction,
) -> Result<String, String> {
    // An error can contain text of the metadata of a record.
    let result = action_result(decisions, action).await;
    result
        .map(|text| clean_line(&text))
        .map_err(|text| clean_line(&text))
}

async fn action_result<B: Backend>(
    decisions: &Decisions<B>,
    action: &DecisionAction,
) -> Result<String, String> {
    match action {
        DecisionAction::Answer { id, reply } => {
            let answered = decisions
                .answer(id, reply)
                .await
                .map_err(|e| format!("Cannot answer the decision {id}: {e}."))?;
            let record = &answered.record;
            let summary = record
                .answer()
                .map(|answer| answer.summary(&record.data.options))
                .unwrap_or_default();
            let mut text = format!("Answered the decision {id}: {}.", one_line(&summary));
            for warning in &answered.warnings {
                text.push_str(&format!(" Warning: {warning}."));
            }
            Ok(text)
        }
        DecisionAction::Defer { id, reason } => decisions
            .defer(id, reason.as_deref())
            .await
            .map(|_| format!("Deferred the decision {id}. It still blocks its beads."))
            .map_err(|e| format!("Cannot defer the decision {id}: {e}.")),
        DecisionAction::Resume { id } => decisions
            .resume(id)
            .await
            .map(|_| format!("The decision {id} is open again."))
            .map_err(|e| format!("Cannot open the decision {id} again: {e}.")),
    }
}

/// What the input line of the inbox is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptKind {
    /// The reason for the option with this id.
    Option(String),
    /// A free text answer.
    Text,
    /// The reason for a deferral.
    Defer,
    /// The reason for a rejection.
    Reject,
    /// The reason for a take-over.
    TakeOver,
}

/// The input line of the inbox, for the decision `id`.
#[derive(Debug, Clone)]
pub struct Prompt {
    pub id: BeadId,
    pub kind: PromptKind,
    pub input: Input,
}

impl Prompt {
    pub fn new(id: BeadId, kind: PromptKind) -> Self {
        Self {
            id,
            kind,
            input: Input::default(),
        }
    }

    /// The text before the input.
    pub fn label(&self) -> String {
        match &self.kind {
            PromptKind::Option(option) => {
                let option = clean_line(option);
                format!("Answer {} with the option {option}", self.id)
            }
            PromptKind::Text => format!("Answer {}", self.id),
            PromptKind::Defer => format!("Defer {}", self.id),
            PromptKind::Reject => format!("Reject {}", self.id),
            PromptKind::TakeOver => format!("Take over the work of {}", self.id),
        }
    }

    /// The text in the empty input.
    pub fn hint(&self) -> &'static str {
        match self.kind {
            PromptKind::Text => "The answer",
            PromptKind::Reject => "The reason",
            PromptKind::Option(_) | PromptKind::Defer | PromptKind::TakeOver => {
                "The reason (optional)"
            }
        }
    }

    /// The action for the text of the input. `Err` has the message when
    /// the input needs a text.
    pub fn action(&self) -> Result<DecisionAction, &'static str> {
        let text = self.input.value().trim();
        let reason = (!text.is_empty()).then(|| text.to_owned());
        let id = self.id.clone();
        let answer = |choice: Choice, reason: Option<String>| DecisionAction::Answer {
            id: self.id.clone(),
            reply: Reply { choice, reason },
        };
        match &self.kind {
            PromptKind::Option(option) => Ok(answer(Choice::Option(option.clone()), reason)),
            PromptKind::Text if text.is_empty() => Err("Type the answer."),
            PromptKind::Text => Ok(answer(Choice::Text(text.to_owned()), None)),
            PromptKind::Defer => Ok(DecisionAction::Defer { id, reason }),
            PromptKind::Reject if text.is_empty() => Err("A rejection needs a reason."),
            PromptKind::Reject => Ok(answer(Choice::Reject, reason)),
            PromptKind::TakeOver => Ok(answer(Choice::TakeOver, reason)),
        }
    }
}

/// The state of the inbox.
#[derive(Debug, Clone, Default)]
pub struct Inbox {
    /// The records of the last load, in the list order.
    pub items: Vec<Inspection>,
    /// The first load is complete.
    pub loaded: bool,
    /// The error of the last load.
    pub error: Option<String>,
    /// `Tab`: the list has all records, also the closed and the old records.
    pub all: bool,
    /// The selected row. `None`: the first row.
    pub selected: Option<RowKey>,
    /// The first visible line of the detail.
    pub scroll: usize,
    /// The input line, while the operator types an answer or a reason.
    pub prompt: Option<Prompt>,
    /// The mark of the bead data at the last load request ([`mark`]).
    /// `None` asks for a load.
    pub mark: Option<u64>,
    /// A load runs.
    pub loading: bool,
}

impl Inbox {
    /// The rows: the records, then the sessions that wait at a dialog.
    pub fn rows<'a>(&'a self, sessions: &'a [SessionView], now: DateTime<Utc>) -> Vec<Row<'a>> {
        let records = self
            .items
            .iter()
            .filter(|inspection| self.all || inspection.record.is_current(now));
        let mut rows: Vec<Row<'a>> = records.map(Row::Record).collect();
        rows.extend(sessions::waiting(sessions).into_iter().map(Row::Session));
        rows
    }

    /// The index of the selected row in `keys`. A selected row that is gone
    /// gives the first row.
    pub fn index(&self, keys: &[RowKey]) -> usize {
        let selected = self.selected.as_ref();
        selected
            .and_then(|key| keys.iter().position(|k| k == key))
            .unwrap_or(0)
    }

    /// Moves the selection by `delta` rows. The detail starts at its top.
    pub fn move_by(&mut self, keys: &[RowKey], delta: isize) {
        let Some(last) = keys.len().checked_sub(1) else {
            return;
        };
        let index = self.index(keys).saturating_add_signed(delta).min(last);
        self.selected = Some(keys[index].clone());
        self.scroll = 0;
    }

    /// Stores the result of a load.
    pub fn set(&mut self, result: Result<Vec<Inspection>, String>) {
        self.loading = false;
        self.loaded = true;
        match result {
            Ok(mut items) => {
                items.sort_by_key(|inspection| inspection.record.list_order());
                self.items = items;
                self.error = None;
            }
            // The error can contain text of a bead.
            Err(error) => self.error = Some(clean_line(&error)),
        }
    }
}

/// A mark of the decision records in the bead data. It changes when a
/// record changes, when a record is new and when a record goes away.
pub fn mark<'a>(beads: impl Iterator<Item = &'a Bead>) -> u64 {
    let mut mark = 0_u64;
    for bead in beads.filter(|bead| decisions::is_record(bead)) {
        let mut hasher = DefaultHasher::new();
        bead.id.as_str().hash(&mut hasher);
        bead.status.as_str().hash(&mut hasher);
        bead.updated_at.hash(&mut hasher);
        // The order of the beads does not change the mark.
        mark = mark.wrapping_add(hasher.finish()).wrapping_add(1);
    }
    mark
}

/// The first row of Activity: the counts of the decision records that
/// wait for the operator, and of the agent sessions that show a dialog.
/// `None` without a record that waits: then Activity has no such row.
pub fn activity_line(app: &App) -> Option<Line<'static>> {
    let counts = decisions::counts(app.tree.as_ref()?.beads());
    if counts.pending() == 0 {
        return None;
    }
    let mut text = format!(" · {} open · {} deferred", counts.open, counts.deferred);
    match sessions::waiting(&app.sessions).len() {
        0 => {}
        1 => text.push_str(" · 1 dialog"),
        n => text.push_str(&format!(" · {n} dialogs")),
    }
    Some(Line::from(vec![
        Span::styled("Decisions", theme::heading()),
        Span::styled(text, theme::dim()),
        Span::styled("  i", theme::accent()),
        Span::styled(" opens the inbox", theme::dim()),
    ]))
}

/// The areas of the inbox on a screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InboxLayout {
    /// The box with its border.
    pub frame: Rect,
    /// The rows.
    pub list: Rect,
    /// The detail of the selected row.
    pub detail: Rect,
    /// The input line. The row above it is a rule.
    pub prompt: Option<Rect>,
}

/// The areas for a list with `rows` rows. The box stays above the status
/// bar, so its hints stay on the screen.
pub fn layout(screen: Rect, rows: usize, prompt: bool) -> InboxLayout {
    let width = MAX_WIDTH.min(screen.width.saturating_sub(4));
    let height = screen.height.saturating_sub(4);
    let frame = Rect::new(
        screen.x + (screen.width - width) / 2,
        screen.y + 1,
        width,
        height,
    );
    // The border, and one column of space at each side.
    let inner = Rect::new(
        frame.x + 2,
        frame.y + 1,
        frame.width.saturating_sub(4),
        frame.height.saturating_sub(2),
    );
    let prompt_rows = if prompt { 2 } else { 0 };
    let body = inner.height.saturating_sub(prompt_rows);
    let most = (body / 3).max(3);
    let list_rows = u16::try_from(rows)
        .unwrap_or(u16::MAX)
        .clamp(1, most)
        .min(body);
    let list = Rect::new(inner.x, inner.y, inner.width, list_rows);
    // One rule between the list and the detail.
    let detail_top = (list.bottom() + 1).min(inner.y + body);
    let detail = Rect::new(
        inner.x,
        detail_top,
        inner.width,
        inner.y + body - detail_top,
    );
    let prompt =
        prompt.then(|| Rect::new(inner.x, inner.bottom().saturating_sub(1), inner.width, 1));
    InboxLayout {
        frame,
        list,
        detail,
        prompt,
    }
}

/// The title of the box: the counts of the records that wait.
pub fn title(inbox: &Inbox, sessions: &[SessionView]) -> String {
    let count = |state: State| {
        let of_state = inbox.items.iter().filter(|i| i.record.state() == state);
        of_state.count()
    };
    let mut title = format!(
        " Decisions · {} open · {} deferred ",
        count(State::Open),
        count(State::Deferred)
    );
    match sessions::waiting(sessions).len() {
        0 => {}
        1 => title.push_str("· 1 dialog "),
        n => title.push_str(&format!("· {n} dialogs ")),
    }
    if inbox.all {
        title.push_str("· all records ");
    }
    // The records are not known yet, or they are from a load before the
    // last error.
    if !inbox.loaded {
        title.push_str("· loading… ");
    } else if inbox.error.is_some() {
        title.push_str("· stale ");
    }
    title
}

/// The text of an inbox without rows.
pub fn empty_text(inbox: &Inbox) -> (String, Style) {
    match (&inbox.error, inbox.loaded, inbox.all) {
        (Some(error), _, _) => (
            format!("Cannot load the decision records: {error}"),
            theme::error(),
        ),
        (None, false, _) => ("Loading the decision records…".to_owned(), theme::dim()),
        (None, true, true) => ("No decision records.".to_owned(), theme::dim()),
        (None, true, false) => (
            "No decision waits for the operator. Tab shows all records.".to_owned(),
            theme::dim(),
        ),
    }
}

fn age(from: DateTime<Utc>, now: DateTime<Utc>) -> String {
    text::age(now - from)
}

fn state_cell(record: &Record) -> (char, &'static str, Style) {
    let (glyph, style) = theme::bead_status(record.status, false);
    match record.state() {
        State::Open => (glyph, "open", theme::accent_bright()),
        State::Deferred => (glyph, "deferred", style),
        State::Answered => (glyph, "answered", style),
        State::Closed => (glyph, "closed", theme::dim()),
    }
}

/// The session of a record in the session list, and whether that session
/// started after the question: then it has only the name of the session
/// that asked.
fn session_of<'a>(record: &Record, sessions: &'a [SessionView]) -> Option<(&'a SessionView, bool)> {
    let name = record.data.session.as_deref()?;
    let view = sessions.iter().find(|view| view.session.name == name)?;
    Some((view, !record.can_be_asker(view.session.created_at)))
}

/// The session that asked, when `bdm` still has it.
pub fn asker<'a>(record: &Record, sessions: &'a [SessionView]) -> Option<&'a SessionView> {
    session_of(record, sessions)
        .filter(|(_, replaced)| !replaced)
        .map(|(view, _)| view)
}

/// The problems of a record that the operator must see before an answer.
fn flag_texts(inspection: &Inspection, sessions: &[SessionView]) -> Vec<&'static str> {
    let mut flags: Vec<&'static str> = inspection.flags.iter().map(|flag| flag.text()).collect();
    let replaced = session_of(&inspection.record, sessions).is_some_and(|(_, replaced)| replaced);
    if inspection.record.is_live() && replaced {
        flags.push("a newer session has the name of the session that asked");
    }
    flags
}

/// The widths of the id column of the rows.
pub fn id_width(rows: &[Row<'_>]) -> usize {
    let width = |row: &Row<'_>| match row {
        Row::Record(inspection) => text::width(inspection.record.id.as_str()),
        Row::Session(view) => text::width(&view.session.name),
    };
    rows.iter().map(width).max().unwrap_or(0)
}

/// One row of the list.
pub fn list_line(
    row: &Row<'_>,
    selected: bool,
    id_width: usize,
    sessions: &[SessionView],
    now: DateTime<Utc>,
) -> Line<'static> {
    let pointer = Span::styled(if selected { "› " } else { "  " }, theme::accent_bold());
    let title_style = if selected {
        theme::accent_bold()
    } else {
        Style::new()
    };
    let mut spans = vec![pointer];
    match row {
        Row::Record(inspection) => {
            let record = &inspection.record;
            let (glyph, state, style) = state_cell(record);
            let since = match record.answer() {
                Some(answer) => answer.at,
                None => record.created_at,
            };
            spans.extend([
                Span::styled(format!("{glyph} {state:<9} "), style),
                Span::styled(text::pad(record.id.as_str(), id_width + 2), theme::dim()),
                Span::styled(format!("{:<7}", age(since, now)), theme::dim()),
                Span::styled(clean_line(&record.title), title_style),
            ]);
            if let Some(answer) = record.answer() {
                let summary = answer.summary(&record.data.options);
                spans.push(Span::styled(
                    format!("  → {}", one_line(&summary)),
                    theme::dim(),
                ));
            }
            if record.delivery() == DeliveryState::Pending {
                spans.push(Span::styled("  (not taken yet)", theme::dim()));
            }
            let flags = flag_texts(inspection, sessions);
            if !flags.is_empty() {
                spans.push(Span::styled(
                    format!("  ! {}", flags.join("; ")),
                    theme::error(),
                ));
            }
        }
        Row::Session(view) => {
            let bead = match view.session.bead_id.as_str() {
                "" => String::new(),
                bead => format!(" on {}", clean_line(bead)),
            };
            spans.extend([
                Span::styled(
                    format!("{} {:<9} ", view.status.glyph(), "dialog"),
                    theme::agent(view.status),
                ),
                Span::styled(
                    text::pad(&clean_line(&view.session.name), id_width + 2),
                    theme::dim(),
                ),
                Span::styled(format!("{:<7}", age(view.last_activity, now)), theme::dim()),
                Span::styled(format!("The agent{bead} shows a dialog"), title_style),
            ]);
        }
    }
    Line::from(spans)
}

fn plain(text: impl Into<String>) -> DocLine {
    DocLine::new(vec![Span::raw(text.into())])
}

fn styled(text: impl Into<String>, style: Style) -> DocLine {
    DocLine::new(vec![Span::styled(text.into(), style)])
}

/// A line with a dim name and a value.
fn field(name: &str, value: impl Into<String>) -> DocLine {
    DocLine::new(vec![
        Span::styled(format!("{name}: "), theme::dim()),
        Span::raw(value.into()),
    ])
    .indented(2)
}

/// The lines of a text block, without control characters.
fn block(text: &str, out: &mut Vec<DocLine>) {
    out.extend(clean_block(text).lines().map(plain));
}

fn status_text(status: Option<BeadStatus>) -> &'static str {
    status.map_or("not found", BeadStatus::as_str)
}

/// The detail of a row.
pub fn detail(row: &Row<'_>, sessions: &[SessionView], now: DateTime<Utc>) -> Vec<DocLine> {
    match row {
        Row::Record(inspection) => record_detail(inspection, sessions, now),
        Row::Session(view) => session_detail(view, now),
    }
}

fn session_detail(view: &SessionView, now: DateTime<Utc>) -> Vec<DocLine> {
    let session = &view.session;
    let mut out = vec![styled(
        format!(
            "The agent session {} shows a dialog",
            clean_line(&session.name)
        ),
        theme::heading(),
    )];
    if !session.bead_id.is_empty() {
        out.push(field("Bead", clean_line(&session.bead_id)));
    }
    out.push(field("Agent", clean_line(&session.agent)));
    out.push(field("Waits", age(view.last_activity, now)));
    out.push(DocLine::blank());
    out.push(plain(DIALOG_TEXT));
    out.push(styled(
        "The inbox sends no answer to a dialog, and no timeout confirms a dialog.",
        theme::dim(),
    ));
    out
}

fn record_detail(
    inspection: &Inspection,
    sessions: &[SessionView],
    now: DateTime<Utc>,
) -> Vec<DocLine> {
    let record = &inspection.record;
    let data = &record.data;
    let open = matches!(record.state(), State::Open | State::Deferred);
    let mut out = vec![styled(clean_line(&record.title), theme::heading())];

    let mut state = format!(
        "{}, asked {} ago",
        record.state(),
        age(record.created_at, now)
    );
    if let Some(kind) = data.kind {
        state.push_str(&format!(", {}", kind.label()));
    }
    out.push(field("State", state));
    if let Some(target) = &data.target {
        let bead = inspection.target.as_ref();
        let title = bead.map(|b| clean_line(&b.title)).unwrap_or_default();
        let target = clean_line(target.as_str());
        let value = format!("{target} [{}] {title}", status_text(bead.map(|b| b.status)));
        out.push(field("Target", value.trim_end()));
    }
    if let Some(name) = &data.session {
        let state = match session_of(record, sessions) {
            Some((_, true)) => " (a newer session has this name)".to_owned(),
            Some((view, false)) => format!(" [{}]", view.status.label().to_lowercase()),
            None => String::new(),
        };
        out.push(field("Session", format!("{}{state}", clean_line(name))));
    }
    if let Some(run) = &data.run {
        out.push(field("Run", clean_line(run)));
    }
    for flag in flag_texts(inspection, sessions) {
        out.push(styled(format!("! {flag}"), theme::error()).indented(2));
    }
    if let Some(error) = &record.data_error {
        out.push(styled(format!("! {}", clean_line(error)), theme::error()).indented(2));
    }

    let body = match (&data.context, data.v) {
        (Some(context), _) => Some(context.as_str()),
        // A record that was made with bd only has its text in the description.
        (None, 0) => record.description.as_deref(),
        (None, _) => None,
    };
    if let Some(body) = body.filter(|body| !body.trim().is_empty()) {
        out.push(DocLine::blank());
        block(body, &mut out);
    }

    if !data.options.is_empty() {
        out.push(DocLine::blank());
        out.push(styled("Options", theme::heading()));
        let width = data.options.iter().map(|o| text::width(&o.id)).max();
        let width = width.unwrap_or(0);
        for (number, option) in (1..).zip(&data.options) {
            // The digit is the key of the option, while the record is open.
            let key = if open && number <= 9 {
                Span::styled(format!("{number} "), theme::accent_bold())
            } else {
                Span::raw("  ")
            };
            let mut spans = vec![
                key,
                Span::styled(
                    text::pad(&clean_line(&option.id), width + 2),
                    theme::accent(),
                ),
                Span::raw(clean_line(&option.label)),
            ];
            if data.recommended.as_deref() == Some(option.id.as_str()) {
                spans.push(Span::styled(" (recommended)", theme::dim()));
            }
            out.push(DocLine::new(spans).indented(width + 4));
            if let Some(consequence) = &option.consequence {
                let line = DocLine::new(vec![
                    Span::raw(" ".repeat(width + 4)),
                    Span::styled("Consequence: ", theme::dim()),
                    Span::raw(clean_line(consequence)),
                ]);
                out.push(line.indented(width + 4));
            }
        }
    }
    if let Some(rationale) = &data.rationale {
        let recommended = data.recommended.as_deref().unwrap_or_default();
        let value = format!("{}. {}", clean_line(recommended), clean_line(rationale));
        out.push(field("Recommendation", value));
    }

    if !inspection.blocked.is_empty() {
        out.push(DocLine::blank());
        // A record that is closed blocks no bead.
        let heading = match record.status {
            BeadStatus::Closed => "Work that waited for this decision",
            _ => "Blocked work",
        };
        out.push(styled(heading, theme::heading()));
        for bead in &inspection.blocked {
            let title = bead.title.as_deref().map(clean_line).unwrap_or_default();
            let id = clean_line(bead.id.as_str());
            let line = format!("  {id} [{}] {title}", status_text(bead.status));
            out.push(plain(line.trim_end().to_owned()).indented(4));
        }
    }
    if let Some(proceed) = &data.proceed {
        out.push(field("Work that can continue", clean_line(proceed)));
    }
    if !data.evidence.is_empty() {
        out.push(DocLine::blank());
        out.push(styled("Evidence", theme::heading()));
        for item in &data.evidence {
            out.push(plain(format!("  - {}", clean_line(item))).indented(4));
        }
    }

    let mut tail = Vec::new();
    let reason = |reason: Option<&str>| match reason {
        Some(reason) => format!(". Reason: {}", clean_line(reason)),
        None => String::new(),
    };
    if let Some(deferral) = &data.deferred {
        let value = format!(
            "{} ago by {}{}",
            age(deferral.at, now),
            clean_line(&deferral.by),
            reason(deferral.reason.as_deref())
        );
        tail.push(field("Deferred", value));
    }
    if let Some(answer) = record.answer() {
        let by = match answer.by.as_str() {
            "" => String::new(),
            by => format!(" by {}", clean_line(by)),
        };
        let value = format!(
            "{} ({} ago{by})",
            clean_line(&answer.summary(&data.options)),
            age(answer.at, now)
        );
        tail.push(field("Answer", value));
        if let Some(text) = answer.text.as_deref().filter(|text| text.contains('\n')) {
            block(text, &mut tail);
        }
        if let Some(reason) = &answer.reason {
            tail.push(field("Reason", clean_line(reason)));
        }
        if let Some(response) = &inspection.response {
            tail.push(field("Last comment", clean_line(response)));
        }
        let delivery = match (&data.delivery, record.delivery()) {
            (Some(delivery), DeliveryState::Stale) => {
                let why = delivery.reason.map(|r| r.to_string()).unwrap_or_default();
                Some(format!("stale, not delivered ({why})"))
            }
            (Some(delivery), _) => Some(format!(
                "{} took the answer {} ago",
                clean_line(&delivery.to),
                age(delivery.at, now)
            )),
            (None, DeliveryState::Pending) => Some(format!(
                "{} did not take the answer yet",
                clean_line(record.receiver().unwrap_or_default())
            )),
            (None, DeliveryState::Delivered) => Some(format!(
                "{} took the answer",
                clean_line(record.assignee.as_deref().unwrap_or_default())
            )),
            (None, _) => None,
        };
        if let Some(delivery) = delivery {
            tail.push(field("Delivery", delivery));
        }
    }
    if let Some(closure) = &data.closure {
        let other = closure.superseded_by.as_ref();
        let value = format!(
            "{} {} ago by {}{}{}",
            closure.outcome,
            age(closure.at, now),
            clean_line(&closure.by),
            other
                .map(|id| format!(", see {}", clean_line(id.as_str())))
                .unwrap_or_default(),
            reason(closure.reason.as_deref())
        );
        tail.push(field("Closed", value));
    }
    if !tail.is_empty() {
        out.push(DocLine::blank());
        out.extend(tail);
    }
    out
}

/// The detail of the selected row, wrapped to the detail area of `screen`.
pub fn detail_lines(
    inbox: &Inbox,
    sessions: &[SessionView],
    now: DateTime<Utc>,
    screen: Rect,
) -> Vec<Line<'static>> {
    let rows = inbox.rows(sessions, now);
    let keys: Vec<RowKey> = rows.iter().map(Row::key).collect();
    let Some(row) = rows.get(inbox.index(&keys)) else {
        return Vec::new();
    };
    let area = layout(screen, rows.len(), inbox.prompt.is_some()).detail;
    text::wrap(&detail(row, sessions, now), usize::from(area.width))
}

/// The largest scroll position of the detail.
pub fn max_scroll(
    inbox: &Inbox,
    sessions: &[SessionView],
    now: DateTime<Utc>,
    screen: Rect,
) -> usize {
    let rows = inbox.rows(sessions, now).len();
    let area = layout(screen, rows, inbox.prompt.is_some()).detail;
    detail_lines(inbox, sessions, now, screen)
        .len()
        .saturating_sub(usize::from(area.height))
}

#[cfg(test)]
pub mod fixture;
#[cfg(test)]
mod tests;

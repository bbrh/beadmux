//! The decision record: its data, its state and its readable text.

use std::fmt;

use beadmux_beads::{Bead, BeadId, BeadStatus, MetaBead};
use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// The label of each decision record.
pub const LABEL: &str = "bdm-decision";
/// The label of `bd human`: `bd human list` shows the records.
pub const HUMAN_LABEL: &str = "human";
/// The bead type of a decision record.
pub const ISSUE_TYPE: &str = "decision";
/// The metadata key that holds the [`Data`] of a record.
pub const METADATA_KEY: &str = "bdm_decision";
/// The version of the [`Data`] format.
pub const VERSION: u32 = 1;
/// The default lists show an answer for this number of days.
pub const RECENT_DAYS: i64 = 7;

/// The reason for a question. An agent decides routine implementation
/// choices and asks only for these kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// The intent of the operator is not clear.
    Intent,
    /// A trade-off with consequences that the operator must accept.
    TradeOff,
    /// A proposed change of the scope.
    ScopeChange,
    /// An action with a risk, for example an action that cannot be undone.
    RiskyAction,
    /// A budget or a retry limit is used up.
    Budget,
    /// A kind of a newer `bdm`.
    #[serde(other)]
    Other,
}

impl Kind {
    /// The kinds that a question can have.
    pub const ASKABLE: [Self; 5] = [
        Self::Intent,
        Self::TradeOff,
        Self::ScopeChange,
        Self::RiskyAction,
        Self::Budget,
    ];

    /// The name in the data and on the command line.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Intent => "intent",
            Self::TradeOff => "trade_off",
            Self::ScopeChange => "scope_change",
            Self::RiskyAction => "risky_action",
            Self::Budget => "budget",
            Self::Other => "other",
        }
    }

    /// The name for the operator.
    pub fn label(self) -> &'static str {
        match self {
            Self::Intent => "Ambiguous intent",
            Self::TradeOff => "Trade-off",
            Self::ScopeChange => "Scope change",
            Self::RiskyAction => "Risky action",
            Self::Budget => "Budget or retries",
            Self::Other => "Other",
        }
    }

    /// Reads a name of [`Kind::as_str`]. `-` is accepted for `_`.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim().replace('-', "_");
        Self::ASKABLE.into_iter().find(|k| k.as_str() == text)
    }
}

/// One option of a question.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecisionOption {
    /// The short id that an answer names.
    pub id: String,
    /// The text of the option.
    pub label: String,
    /// The consequence of the option.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consequence: Option<String>,
}

/// How the operator answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Resolution {
    /// The operator chose an option.
    Option,
    /// The operator wrote a free text answer.
    Text,
    /// The operator refused the proposal.
    Rejected,
    /// The operator does the work.
    TakenOver,
    /// The record was closed without `bdm`, for example with
    /// `bd human respond`. This value is not stored.
    External,
    /// A resolution of a newer `bdm`.
    #[serde(other)]
    Other,
}

impl Resolution {
    /// The name in the data.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Option => "option",
            Self::Text => "text",
            Self::Rejected => "rejected",
            Self::TakenOver => "taken_over",
            Self::External => "external",
            Self::Other => "other",
        }
    }
}

/// The answer of the operator.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answer {
    /// How the operator answered.
    pub resolution: Resolution,
    /// The id of the chosen option.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub option: Option<String>,
    /// The free text answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// The reason of the operator.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The `bd` actor that answered.
    #[serde(default)]
    pub by: String,
    /// The time of the answer.
    pub at: DateTime<Utc>,
    /// The fingerprint of the target at the answer ([`scope_of`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
}

impl Answer {
    /// One line that tells the answer, without the reason.
    pub fn summary(&self, options: &[DecisionOption]) -> String {
        let text = || self.text.as_deref().map(first_line).unwrap_or_default();
        match self.resolution {
            Resolution::Option => {
                let id = self.option.as_deref().unwrap_or_default();
                match options.iter().find(|o| o.id == id) {
                    Some(option) => format!("option {id}: {}", option.label),
                    None => format!("option {id}"),
                }
            }
            Resolution::Rejected => "rejected".to_owned(),
            Resolution::TakenOver => "the operator takes over the work".to_owned(),
            Resolution::External => match text() {
                "" => "closed without bdm".to_owned(),
                text => format!("closed without bdm: {text}"),
            },
            Resolution::Text | Resolution::Other => text().to_owned(),
        }
    }
}

/// A deferral: the operator answers later. The record stays open.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Deferral {
    /// The `bd` actor that deferred the record.
    #[serde(default)]
    pub by: String,
    /// The time of the deferral.
    pub at: DateTime<Utc>,
    /// The reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Why an answer cannot go to the work.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StaleReason {
    /// `bd` does not know the target.
    TargetMissing,
    /// The target is closed.
    TargetClosed,
    /// The text of the target changed after the answer.
    TargetChanged,
    /// The scope token of the receiver is not the token of the question.
    ScopeChanged,
    /// A newer question replaced the record.
    Superseded,
    /// The asker removed the question.
    Withdrawn,
    /// A reason of a newer `bdm`.
    #[serde(other)]
    Other,
}

impl fmt::Display for StaleReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::TargetMissing => "bd does not know the target bead",
            Self::TargetClosed => "the target bead is closed",
            Self::TargetChanged => "the target bead changed after the answer",
            Self::ScopeChanged => "the scope changed after the question",
            Self::Superseded => "a newer question replaced this question",
            Self::Withdrawn => "the asker removed the question",
            Self::Other => "a reason that this bdm does not know",
        })
    }
}

/// The result of a delivery.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryOutcome {
    /// The receiver took the answer.
    Delivered,
    /// The answer was stale. No receiver got it.
    Stale,
    /// An outcome of a newer `bdm`.
    #[serde(other)]
    Other,
}

/// The one delivery of an answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Delivery {
    /// The result.
    pub outcome: DeliveryOutcome,
    /// The receiver: a session reference, a run reference or a `bd` actor.
    #[serde(default)]
    pub to: String,
    /// The time of the delivery.
    pub at: DateTime<Utc>,
    /// The reason of a stale answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<StaleReason>,
}

/// Why a record is closed without an answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClosureKind {
    /// The asker removed the question.
    Withdrawn,
    /// A newer question replaced the record.
    Superseded,
    /// An older record has the same question.
    Duplicate,
    /// A kind of a newer `bdm`.
    #[serde(other)]
    Other,
}

impl fmt::Display for ClosureKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Withdrawn => "withdrawn",
            Self::Superseded => "superseded",
            Self::Duplicate => "duplicate",
            Self::Other => "closed",
        })
    }
}

/// The close of a record without an answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Closure {
    /// Why the record is closed.
    pub outcome: ClosureKind,
    /// The `bd` actor that closed the record.
    #[serde(default)]
    pub by: String,
    /// The time of the close.
    pub at: DateTime<Utc>,
    /// The reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The record that replaces this record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub superseded_by: Option<BeadId>,
}

/// The structured data of a record: the value of [`METADATA_KEY`].
///
/// The type is tolerant: missing fields get their default value, and
/// unknown fields are ignored.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Data {
    /// The version of the format. 0: the record has no data.
    #[serde(default)]
    pub v: u32,
    /// The reason for the question.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<Kind>,
    /// The key of the question. One asker has one live question for one
    /// target and one key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// The affected bead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<BeadId>,
    /// An opaque reference to the run that asked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<String>,
    /// An opaque reference to the session that asked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// An opaque token of the scope of the asker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_token: Option<String>,
    /// Why the question matters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    /// The options.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<DecisionOption>,
    /// The id of the recommended option.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommended: Option<String>,
    /// Why the asker recommends the option.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rationale: Option<String>,
    /// The beads that wait for the answer.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocked: Vec<BeadId>,
    /// The work that can continue without the answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proceed: Option<String>,
    /// The evidence: files, commands, results.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<String>,
    /// The fingerprint of the target at the question ([`scope_of`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// The record that this record replaces.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supersedes: Option<BeadId>,
    /// The answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<Answer>,
    /// The deferral.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deferred: Option<Deferral>,
    /// The delivery of the answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery: Option<Delivery>,
    /// The close without an answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closure: Option<Closure>,
}

/// The state of a record, from the stored status of its bead.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// The record waits for the operator.
    Open,
    /// The operator answers later. The record still blocks its beads.
    Deferred,
    /// The record has an answer.
    Answered,
    /// The record is closed without an answer.
    Closed,
}

impl State {
    /// The name in the JSON output and on the command line.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Deferred => "deferred",
            Self::Answered => "answered",
            Self::Closed => "closed",
        }
    }

    /// The operator can still answer the record.
    pub fn waits_for_answer(self) -> bool {
        matches!(self, Self::Open | Self::Deferred)
    }
}

impl fmt::Display for State {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The delivery of the answer of a record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryState {
    /// The record names no receiver, or it has no answer.
    None,
    /// The receiver did not take the answer yet.
    Pending,
    /// The receiver took the answer.
    Delivered,
    /// The answer was stale. No receiver got it.
    Stale,
}

impl DeliveryState {
    /// The name in the JSON output.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Pending => "pending",
            Self::Delivered => "delivered",
            Self::Stale => "stale",
        }
    }
}

/// One decision record: a bead of the type [`ISSUE_TYPE`] with the label
/// [`LABEL`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    /// The id of the bead.
    pub id: BeadId,
    /// The question, on one line.
    pub title: String,
    /// The description of the bead.
    pub description: Option<String>,
    /// The stored status of the bead.
    pub status: BeadStatus,
    /// The priority of the bead.
    pub priority: u8,
    /// The assignee of the bead. After a delivery: the receiver.
    pub assignee: Option<String>,
    /// The time of the question.
    pub created_at: DateTime<Utc>,
    /// The time of the last change.
    pub updated_at: DateTime<Utc>,
    /// The time of the close.
    pub closed_at: Option<DateTime<Utc>>,
    /// The close reason of `bd`.
    pub close_reason: Option<String>,
    /// The structured data. A record that was made with `bd` only has the
    /// default data.
    pub data: Data,
    /// The problem, when `bdm` cannot read the metadata.
    pub data_error: Option<String>,
}

/// Returns true for a decision record.
pub fn is_record(bead: &Bead) -> bool {
    bead.issue_type == ISSUE_TYPE && bead.labels.iter().any(|label| label == LABEL)
}

impl Record {
    /// Reads a record. `None`: the bead is not a decision record.
    pub fn from_meta(meta: &MetaBead) -> Option<Self> {
        Self::read(&meta.bead, meta.metadata.as_ref())
    }

    /// Reads a record from a bead of the bead list. `None`: the bead is not a
    /// decision record.
    pub fn from_bead(bead: &Bead) -> Option<Self> {
        let data = bead.metadata.get(METADATA_KEY);
        let metadata = data.map(|data| json!({ METADATA_KEY: data }));
        Self::read(bead, metadata.as_ref())
    }

    fn read(bead: &Bead, metadata: Option<&Value>) -> Option<Self> {
        if !is_record(bead) {
            return None;
        }
        let (data, data_error) = match read_data(metadata) {
            Ok(data) => (data, None),
            Err(error) => (Data::default(), Some(error)),
        };
        Some(Self {
            id: bead.id.clone(),
            title: bead.title.clone(),
            description: bead.description.clone(),
            status: bead.status,
            priority: bead.priority,
            assignee: bead.assignee.clone().filter(|a| !a.trim().is_empty()),
            created_at: bead.created_at,
            updated_at: bead.updated_at,
            closed_at: bead.closed_at,
            close_reason: bead.close_reason.clone(),
            data,
            data_error,
        })
    }

    /// The state of the record.
    pub fn state(&self) -> State {
        match self.status {
            BeadStatus::Closed if self.data.answer.is_none() && self.data.closure.is_some() => {
                State::Closed
            }
            BeadStatus::Closed => State::Answered,
            BeadStatus::Deferred => State::Deferred,
            _ => State::Open,
        }
    }

    /// The answer. A record that was closed without `bdm` gives an answer
    /// with [`Resolution::External`] and the close reason as the text.
    pub fn answer(&self) -> Option<Answer> {
        if self.state() != State::Answered {
            return None;
        }
        Some(self.data.answer.clone().unwrap_or_else(|| Answer {
            resolution: Resolution::External,
            option: None,
            text: self.close_reason.clone().filter(|r| !r.trim().is_empty()),
            reason: None,
            by: String::new(),
            at: self.closed_at.unwrap_or(self.updated_at),
            scope: None,
        }))
    }

    /// The receiver that the record names: the session reference, else the
    /// run reference.
    pub fn receiver(&self) -> Option<&str> {
        self.data.session.as_deref().or(self.data.run.as_deref())
    }

    /// The delivery of the answer.
    pub fn delivery(&self) -> DeliveryState {
        if self.state() != State::Answered {
            return DeliveryState::None;
        }
        match &self.data.delivery {
            Some(delivery) if delivery.outcome == DeliveryOutcome::Stale => DeliveryState::Stale,
            Some(_) => DeliveryState::Delivered,
            None if self.assignee.is_some() => DeliveryState::Delivered,
            None if self.receiver().is_some() => DeliveryState::Pending,
            None => DeliveryState::None,
        }
    }

    /// Returns true while the question is not done: the record is open or
    /// deferred, or its answer waits for the receiver.
    pub fn is_live(&self) -> bool {
        match self.state() {
            State::Open | State::Deferred => true,
            State::Answered => self.delivery() == DeliveryState::Pending,
            State::Closed => false,
        }
    }

    /// Returns true for a record of the default lists: the record is live,
    /// or its answer is not older than [`RECENT_DAYS`].
    pub fn is_current(&self, now: DateTime<Utc>) -> bool {
        self.is_live()
            || self
                .answer()
                .is_some_and(|answer| now - answer.at <= TimeDelta::days(RECENT_DAYS))
    }

    /// The order of the lists: the open records, then the deferred, the
    /// answered and the closed records. The open records have the highest
    /// priority first, then the oldest first. The answered and the closed
    /// records have the newest change first.
    pub fn list_order(&self) -> (u8, u8, i64, BeadId) {
        let created = self.created_at.timestamp();
        let changed = -self.updated_at.timestamp();
        let (group, priority, time) = match self.state() {
            State::Open => (0, self.priority, created),
            State::Deferred => (1, 0, created),
            State::Answered => (2, 0, changed),
            State::Closed => (3, 0, changed),
        };
        (group, priority, time, self.id.clone())
    }

    /// Returns true when a session that started at `started_at` can be the
    /// session that asked. A session that started after the question has
    /// only the name of the session that asked.
    pub fn can_be_asker(&self, started_at: DateTime<Utc>) -> bool {
        started_at <= self.created_at
    }
}

/// Reads the value of [`METADATA_KEY`]: a JSON object, or a string with a
/// JSON object. `bd update --set-metadata` stores a string.
fn read_data(metadata: Option<&Value>) -> Result<Data, String> {
    let Some(value) = metadata.and_then(|m| m.get(METADATA_KEY)) else {
        return Ok(Data::default());
    };
    let result = match value {
        Value::String(text) => serde_json::from_str(text),
        other => serde_json::from_value(other.clone()),
    };
    result.map_err(|e| format!("bdm cannot read the metadata key {METADATA_KEY}: {e}"))
}

/// The fingerprint of the scope of a bead: its title, description,
/// acceptance criteria, design notes, type and parent. A change of the
/// status, the notes or the assignee does not change it.
pub fn scope_of(bead: &Bead) -> String {
    let text = |value: &Option<String>| value.clone().unwrap_or_default();
    let parent = bead.parent_id().map(BeadId::as_str).unwrap_or_default();
    let parts = [
        bead.title.clone(),
        text(&bead.description),
        text(&bead.acceptance_criteria),
        text(&bead.design),
        bead.issue_type.clone(),
        parent.to_owned(),
    ];
    format!("{:016x}", fnv1a(parts.iter().map(String::as_str)))
}

/// FNV-1a, 64 bits. The result is the same in each build, so a stored
/// fingerprint stays valid.
pub(super) fn fnv1a<'a>(parts: impl Iterator<Item = &'a str>) -> u64 {
    const SEPARATOR: u8 = 0x1f;
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for part in parts {
        for byte in part.bytes().chain(std::iter::once(SEPARATOR)) {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    hash
}

/// The first line of a text, without the spaces at its ends.
pub(super) fn first_line(text: &str) -> &str {
    text.trim().lines().next().unwrap_or_default().trim()
}

/// The description of the bead of a record: the data as markdown, for a
/// reader that uses `bd show`.
pub fn describe(data: &Data) -> String {
    let mut out = String::new();
    let mut section = |title: &str, body: String| {
        if body.trim().is_empty() {
            return;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        if !title.is_empty() {
            out.push_str(&format!("## {title}\n\n"));
        }
        out.push_str(body.trim_end());
        out.push('\n');
    };
    section("", data.context.clone().unwrap_or_default());
    if let Some(kind) = data.kind {
        let mut lines = format!("Kind: {}\n", kind.label());
        if let Some(target) = &data.target {
            lines.push_str(&format!("Affected bead: {target}\n"));
        }
        section("Question", lines);
    }
    let options: Vec<String> = data
        .options
        .iter()
        .map(|option| match &option.consequence {
            Some(consequence) => format!(
                "- `{}`: {}. Consequence: {consequence}",
                option.id, option.label
            ),
            None => format!("- `{}`: {}", option.id, option.label),
        })
        .collect();
    section("Options", options.join("\n"));
    if let Some(recommended) = &data.recommended {
        let rationale = data.rationale.as_deref().unwrap_or_default();
        section("Recommendation", format!("`{recommended}`: {rationale}"));
    }
    let blocked: Vec<&str> = data.blocked.iter().map(BeadId::as_str).collect();
    section("Blocked work", blocked.join(", "));
    section(
        "Work that can continue",
        data.proceed.clone().unwrap_or_default(),
    );
    let evidence: Vec<String> = data.evidence.iter().map(|e| format!("- {e}")).collect();
    section("Evidence", evidence.join("\n"));
    section(
        "Answer",
        "Answer in the decision inbox of bdm, or with `bdm decisions answer`.".to_owned(),
    );
    out
}

/// The counts of the records that wait for the operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Counts {
    /// The open records.
    pub open: usize,
    /// The deferred records.
    pub deferred: usize,
}

impl Counts {
    /// The open and the deferred records.
    pub fn pending(self) -> usize {
        self.open + self.deferred
    }
}

/// Counts the open and the deferred records in a list of beads. The count
/// needs no metadata, so the snapshot of the TUI can give it.
pub fn counts<'a>(beads: impl IntoIterator<Item = &'a Bead>) -> Counts {
    let mut counts = Counts::default();
    for bead in beads.into_iter().filter(|bead| is_record(bead)) {
        match bead.status {
            BeadStatus::Closed => {}
            BeadStatus::Deferred => counts.deferred += 1,
            _ => counts.open += 1,
        }
    }
    counts
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn meta(status: &str, metadata: Value) -> MetaBead {
        let bead = json!({
            "id": "x-9",
            "title": "Use A or B?",
            "status": status,
            "priority": 1,
            "issue_type": ISSUE_TYPE,
            "labels": [LABEL, HUMAN_LABEL],
            "created_at": "2026-12-20T10:00:00Z",
            "updated_at": "2026-12-20T11:00:00Z",
            "closed_at": if status == "closed" { json!("2026-12-20T11:00:00Z") } else { Value::Null },
            "close_reason": if status == "closed" { json!("Responded") } else { Value::Null },
        });
        MetaBead {
            bead: serde_json::from_value(bead).unwrap(),
            metadata: (!metadata.is_null()).then_some(metadata),
        }
    }

    #[test]
    fn a_record_needs_the_type_and_the_label() {
        let mut plain = meta("open", Value::Null);
        assert!(Record::from_meta(&plain).is_some());
        plain.bead.issue_type = "task".to_owned();
        assert!(Record::from_meta(&plain).is_none());
        let mut adr = meta("open", Value::Null);
        adr.bead.labels = vec![HUMAN_LABEL.to_owned()];
        assert!(Record::from_meta(&adr).is_none());
        assert!(!is_record(&adr.bead));
    }

    #[test]
    fn the_data_is_an_object_or_a_json_string() {
        let object = meta(
            "open",
            json!({METADATA_KEY: {"v": 1, "kind": "trade_off", "target": "x-1", "new_field": 1}}),
        );
        let record = Record::from_meta(&object).unwrap();
        assert_eq!(record.data.kind, Some(Kind::TradeOff));
        assert_eq!(record.data.target, Some(BeadId::from("x-1")));
        assert_eq!(record.data_error, None);

        let text = serde_json::to_string(&record.data).unwrap();
        let string = meta("open", json!({METADATA_KEY: text, "other": true}));
        assert_eq!(Record::from_meta(&string).unwrap().data, record.data);

        let unknown = meta("open", json!({METADATA_KEY: {"v": 2, "kind": "new_kind"}}));
        assert_eq!(
            Record::from_meta(&unknown).unwrap().data.kind,
            Some(Kind::Other)
        );
    }

    #[test]
    fn a_record_without_data_or_with_bad_data_is_still_a_record() {
        let record = Record::from_meta(&meta("open", Value::Null)).unwrap();
        assert_eq!(record.data, Data::default());
        assert_eq!(record.state(), State::Open);
        assert_eq!(record.data_error, None);

        let bad = Record::from_meta(&meta("deferred", json!({METADATA_KEY: "{not json"}))).unwrap();
        assert_eq!(bad.state(), State::Deferred);
        assert_eq!(bad.data, Data::default());
        assert!(bad.data_error.unwrap().contains(METADATA_KEY));
    }

    #[test]
    fn the_state_comes_from_the_status_and_the_data() {
        let state = |status: &str, data: Value| {
            let record = Record::from_meta(&meta(status, json!({METADATA_KEY: data}))).unwrap();
            (record.state(), record.delivery(), record.is_live())
        };
        let answer = json!({"resolution": "option", "option": "a", "at": "2026-12-20T11:00:00Z"});
        let closure = json!({"outcome": "withdrawn", "at": "2026-12-20T11:00:00Z"});
        let delivered = json!({"outcome": "delivered", "to": "s", "at": "2026-12-20T12:00:00Z"});
        let stale = json!({"outcome": "stale", "to": "s", "at": "2026-12-20T12:00:00Z", "reason": "target_closed"});

        assert_eq!(
            state("open", json!({"v": 1})),
            (State::Open, DeliveryState::None, true)
        );
        // A status that bdm does not set is an open record.
        assert_eq!(
            state("in_progress", json!({"v": 1})),
            (State::Open, DeliveryState::None, true)
        );
        assert_eq!(
            state("deferred", json!({"v": 1})),
            (State::Deferred, DeliveryState::None, true)
        );
        assert_eq!(
            state("closed", json!({"v": 1, "answer": answer})),
            (State::Answered, DeliveryState::None, false)
        );
        assert_eq!(
            state("closed", json!({"v": 1, "session": "s", "answer": answer})),
            (State::Answered, DeliveryState::Pending, true)
        );
        assert_eq!(
            state("closed", json!({"v": 1, "run": "r", "answer": answer})),
            (State::Answered, DeliveryState::Pending, true)
        );
        assert_eq!(
            state(
                "closed",
                json!({"v": 1, "session": "s", "answer": answer, "delivery": delivered})
            ),
            (State::Answered, DeliveryState::Delivered, false)
        );
        assert_eq!(
            state(
                "closed",
                json!({"v": 1, "session": "s", "answer": answer, "delivery": stale})
            ),
            (State::Answered, DeliveryState::Stale, false)
        );
        assert_eq!(
            state("closed", json!({"v": 1, "closure": closure})),
            (State::Closed, DeliveryState::None, false)
        );
    }

    #[test]
    fn a_close_without_bdm_is_an_external_answer() {
        let record = Record::from_meta(&meta("closed", Value::Null)).unwrap();
        assert_eq!(record.state(), State::Answered);
        let answer = record.answer().unwrap();
        assert_eq!(answer.resolution, Resolution::External);
        assert_eq!(answer.text.as_deref(), Some("Responded"));
        assert_eq!(answer.at, record.closed_at.unwrap());
        assert_eq!(answer.summary(&[]), "closed without bdm: Responded");
        assert_eq!(
            Record::from_meta(&meta("open", Value::Null))
                .unwrap()
                .answer(),
            None
        );
    }

    #[test]
    fn the_summary_names_the_option_and_its_label() {
        let options = [DecisionOption {
            id: "a".to_owned(),
            label: "Use A".to_owned(),
            consequence: None,
        }];
        let mut answer = Answer {
            resolution: Resolution::Option,
            option: Some("a".to_owned()),
            text: None,
            reason: None,
            by: "op".to_owned(),
            at: DateTime::<Utc>::UNIX_EPOCH,
            scope: None,
        };
        assert_eq!(answer.summary(&options), "option a: Use A");
        assert_eq!(answer.summary(&[]), "option a");
        answer.resolution = Resolution::Text;
        answer.text = Some("  Do both.\nThen test. ".to_owned());
        assert_eq!(answer.summary(&options), "Do both.");
        answer.resolution = Resolution::Rejected;
        assert_eq!(answer.summary(&options), "rejected");
        answer.resolution = Resolution::TakenOver;
        assert_eq!(answer.summary(&options), "the operator takes over the work");
    }

    #[test]
    fn the_scope_changes_with_the_text_and_not_with_the_status() {
        let bead = |change: fn(&mut Bead)| {
            let mut bead = meta("open", Value::Null).bead;
            change(&mut bead);
            scope_of(&bead)
        };
        let base = bead(|_| {});
        assert_eq!(base.len(), 16);
        assert_eq!(base, bead(|b| b.status = BeadStatus::Closed));
        assert_eq!(base, bead(|b| b.notes = Some("note".to_owned())));
        assert_eq!(base, bead(|b| b.assignee = Some("a".to_owned())));
        assert_ne!(base, bead(|b| b.title.push('!')));
        assert_ne!(base, bead(|b| b.description = Some("d".to_owned())));
        assert_ne!(base, bead(|b| b.acceptance_criteria = Some("d".to_owned())));
        assert_ne!(base, bead(|b| b.design = Some("d".to_owned())));
        assert_ne!(base, bead(|b| b.parent = Some(BeadId::from("p"))));
        // The fields do not run together.
        assert_ne!(
            bead(|b| b.description = Some("d".to_owned())),
            bead(|b| b.acceptance_criteria = Some("d".to_owned()))
        );
        assert_eq!(fnv1a(std::iter::empty()), 0xcbf2_9ce4_8422_2325);
    }

    #[test]
    fn the_description_has_a_section_for_each_part() {
        let data = Data {
            v: VERSION,
            kind: Some(Kind::ScopeChange),
            target: Some(BeadId::from("x-1")),
            context: Some("The API has no batch call.".to_owned()),
            options: vec![
                DecisionOption {
                    id: "a".to_owned(),
                    label: "Add a batch call".to_owned(),
                    consequence: Some("Two more days".to_owned()),
                },
                DecisionOption {
                    id: "b".to_owned(),
                    label: "Keep single calls".to_owned(),
                    consequence: None,
                },
            ],
            recommended: Some("b".to_owned()),
            rationale: Some("The load is low.".to_owned()),
            blocked: vec![BeadId::from("x-1"), BeadId::from("x-2")],
            proceed: Some("The tests of x-3.".to_owned()),
            evidence: vec!["src/api.rs:10".to_owned()],
            ..Data::default()
        };
        assert_eq!(
            describe(&data),
            "The API has no batch call.\n\
             \n## Question\n\nKind: Scope change\nAffected bead: x-1\n\
             \n## Options\n\n- `a`: Add a batch call. Consequence: Two more days\n- `b`: Keep single calls\n\
             \n## Recommendation\n\n`b`: The load is low.\n\
             \n## Blocked work\n\nx-1, x-2\n\
             \n## Work that can continue\n\nThe tests of x-3.\n\
             \n## Evidence\n\n- src/api.rs:10\n\
             \n## Answer\n\nAnswer in the decision inbox of bdm, or with `bdm decisions answer`.\n"
        );
    }

    #[test]
    fn the_counts_use_only_the_records_that_are_not_closed() {
        let mut task = meta("open", Value::Null).bead;
        task.issue_type = "task".to_owned();
        let beads = [
            meta("open", Value::Null).bead,
            meta("in_progress", Value::Null).bead,
            meta("deferred", Value::Null).bead,
            meta("closed", Value::Null).bead,
            task,
        ];
        let counts = counts(&beads);
        assert_eq!(
            counts,
            Counts {
                open: 2,
                deferred: 1
            }
        );
        assert_eq!(counts.pending(), 3);
    }

    #[test]
    fn a_kind_reads_its_name_with_a_dash_or_an_underscore() {
        assert_eq!(Kind::parse("trade-off"), Some(Kind::TradeOff));
        assert_eq!(Kind::parse(" risky_action "), Some(Kind::RiskyAction));
        assert_eq!(Kind::parse("other"), None);
        assert_eq!(Kind::parse(""), None);
        for kind in Kind::ASKABLE {
            assert_eq!(Kind::parse(kind.as_str()), Some(kind));
            assert_eq!(
                serde_json::to_value(kind).unwrap(),
                Value::String(kind.as_str().to_owned())
            );
        }
    }
}

//! The operations on the decision records.
//!
//! Each change of a record is one guarded `bd update`: `bd` checks the
//! stored status (or the empty assignee) and writes in one step. So one
//! answer and one delivery win, also with two `bdm` processes.
//!
//! The module sends no keys to a session and has no timer.

use std::collections::HashSet;
use std::sync::Arc;

use beadmux_beads::{
    Bead, BeadId, BeadStatus, BeadsError, Guard, Guarded, NewRecord, RecordUpdate,
};
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::Value;

use super::backend::Backend;
use super::error::DecisionError;
use super::record::{
    Answer, Closure, ClosureKind, Data, DecisionOption, Deferral, Delivery, DeliveryOutcome,
    DeliveryState, HUMAN_LABEL, ISSUE_TYPE, Kind, LABEL, METADATA_KEY, Record, Resolution,
    StaleReason, State, VERSION, describe, fnv1a, is_record, scope_of,
};
use super::text::{clean_block, clean_line};

/// The limit of the title of a question, in characters.
pub const TITLE_CHARS: usize = 200;
/// The limit of a one-line text: an option, a consequence, an evidence
/// item, a key or a reference.
pub const LINE_CHARS: usize = 500;
/// The limit of a text with more than one line: the context, the
/// rationale, an answer or a reason.
pub const BLOCK_CHARS: usize = 4000;
/// The largest number of options.
pub const MAX_OPTIONS: usize = 8;
/// The largest number of evidence items.
pub const MAX_EVIDENCE: usize = 20;
/// The largest number of blocked beads.
pub const MAX_BLOCKED: usize = 50;
const OPTION_ID_CHARS: usize = 24;
const DEFAULT_PRIORITY: u8 = 2;
/// The tries of one change. The second try reads the record again after a
/// lost guard.
const TRIES: usize = 2;

type Clock = Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>;

/// A question for the operator: the input of [`Decisions::ask`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Question {
    /// The reason for the question.
    pub kind: Kind,
    /// The question, on one line.
    pub title: String,
    /// Why the question matters. Blank: no context.
    pub context: String,
    /// The affected bead.
    pub target: Option<BeadId>,
    /// The beads that wait for the answer.
    pub blocks: Vec<BeadId>,
    /// The options: two or more.
    pub options: Vec<DecisionOption>,
    /// The id of the recommended option.
    pub recommended: String,
    /// Why the asker recommends the option.
    pub rationale: String,
    /// The work that can continue without the answer. Blank: not given.
    pub proceed: String,
    /// The evidence.
    pub evidence: Vec<String>,
    /// The key of the question. `None`: the kind for a question with a
    /// target, else the kind and the title.
    pub key: Option<String>,
    /// An opaque reference to the run that asks.
    pub run: Option<String>,
    /// An opaque reference to the session that asks.
    pub session: Option<String>,
    /// An opaque token of the scope of the asker.
    pub scope_token: Option<String>,
    /// The record that this question replaces.
    pub supersedes: Option<BeadId>,
}

/// The result of [`Decisions::ask`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asked {
    /// The record of the question.
    pub record: Record,
    /// False: a live record had the same target, key and asker, so `bdm`
    /// made no new record.
    pub created: bool,
    /// Problems that did not stop the operation.
    pub warnings: Vec<String>,
}

/// What the operator decides.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Choice {
    /// The option with this id.
    Option(String),
    /// A free text answer.
    Text(String),
    /// The operator refuses the proposal. The reply must give a reason.
    Reject,
    /// The operator does the work.
    TakeOver,
}

/// The input of [`Decisions::answer`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    /// The decision.
    pub choice: Choice,
    /// The reason of the operator.
    pub reason: Option<String>,
}

/// The result of [`Decisions::answer`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answered {
    /// The record with the answer.
    pub record: Record,
    /// Problems that did not stop the operation.
    pub warnings: Vec<String>,
}

/// The caller of [`Decisions::deliver`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Receiver {
    /// The session reference of the caller.
    pub session: Option<String>,
    /// The run reference of the caller.
    pub run: Option<String>,
    /// The scope token of the caller now.
    pub scope_token: Option<String>,
    /// The start time of the session of the caller, when `bdm` knows it. A
    /// session that started after the question is not the asker.
    pub started_at: Option<DateTime<Utc>>,
}

/// A problem of a live record that the operator must know.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Flag {
    /// `bd` does not know the target.
    TargetMissing,
    /// The target is closed.
    TargetClosed,
    /// The text of the target changed after the question, or after the
    /// answer.
    TargetChanged,
    /// `bdm` cannot read the metadata of the record.
    Unreadable,
}

impl Flag {
    /// The name in the JSON output.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::TargetMissing => "target_missing",
            Self::TargetClosed => "target_closed",
            Self::TargetChanged => "target_changed",
            Self::Unreadable => "unreadable",
        }
    }

    /// The text for the operator.
    pub fn text(self) -> &'static str {
        match self {
            Self::TargetMissing => "bd does not know the target bead",
            Self::TargetClosed => "the target bead is closed",
            Self::TargetChanged => "the target bead changed",
            Self::Unreadable => "bdm cannot read the data of the record",
        }
    }
}

/// One bead that waits for the answer, with its state now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockedBead {
    /// The bead id.
    pub id: BeadId,
    /// The title. `None`: `bd` does not know the bead.
    pub title: Option<String>,
    /// The stored status. `None`: `bd` does not know the bead.
    pub status: Option<BeadStatus>,
}

/// A record with the state of its target and of its blocked beads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Inspection {
    /// The record.
    pub record: Record,
    /// The target bead. `None`: the record has no target, or `bd` does not
    /// know it.
    pub target: Option<Bead>,
    /// The beads that wait for the answer.
    pub blocked: Vec<BlockedBead>,
    /// The problems of the record.
    pub flags: Vec<Flag>,
    /// The text of the last comment, for a record that was closed without
    /// `bdm`. Only [`Decisions::inspect`] reads it.
    pub response: Option<String>,
}

/// The problems of a record. `target` is the target bead now.
pub fn flags(record: &Record, target: Option<&Bead>) -> Vec<Flag> {
    let mut flags = Vec::new();
    if record.data_error.is_some() {
        flags.push(Flag::Unreadable);
    }
    if record.data.target.is_none() || !record.is_live() {
        return flags;
    }
    match target {
        None => flags.push(Flag::TargetMissing),
        Some(bead) if bead.status == BeadStatus::Closed => flags.push(Flag::TargetClosed),
        Some(bead) => {
            if expected_scope(record).is_some_and(|scope| scope != scope_of(bead)) {
                flags.push(Flag::TargetChanged);
            }
        }
    }
    flags
}

/// The fingerprint that the target must have: the scope at the answer,
/// else the scope at the question.
fn expected_scope(record: &Record) -> Option<&str> {
    let answer = record.data.answer.as_ref().and_then(|a| a.scope.as_deref());
    answer.or(record.data.scope.as_deref())
}

/// The operations on the decision records of one workspace.
#[derive(Clone)]
pub struct Decisions<B> {
    backend: B,
    actor: String,
    clock: Clock,
}

impl<B: Backend> Decisions<B> {
    /// Makes the service. `actor` is the `bd` actor: the name in an answer.
    pub fn new(backend: B, actor: impl Into<String>) -> Self {
        Self {
            backend,
            actor: clean_line(&actor.into()),
            clock: Arc::new(Utc::now),
        }
    }

    /// Uses `clock` for the times of the changes.
    pub fn with_clock(mut self, clock: impl Fn() -> DateTime<Utc> + Send + Sync + 'static) -> Self {
        self.clock = Arc::new(clock);
        self
    }

    /// The backend.
    pub fn backend(&self) -> &B {
        &self.backend
    }

    fn now(&self) -> DateTime<Utc> {
        let now = (self.clock)();
        // Whole seconds keep the stored times short.
        DateTime::from_timestamp(now.timestamp(), 0).unwrap_or(now)
    }

    /// All records, the oldest first.
    pub async fn list(&self) -> Result<Vec<Record>, DecisionError> {
        let metas = self.backend.records().await?;
        let mut records: Vec<Record> = metas.iter().filter_map(Record::from_meta).collect();
        records.sort_by(|a, b| (a.created_at, &a.id).cmp(&(b.created_at, &b.id)));
        Ok(records)
    }

    /// One record. A bead that is not a decision record gives
    /// [`DecisionError::NotARecord`].
    pub async fn get(&self, id: &BeadId) -> Result<Record, DecisionError> {
        let metas = self.backend.beads(std::slice::from_ref(id)).await?;
        let meta = metas
            .iter()
            .find(|m| &m.bead.id == id)
            .ok_or_else(|| BeadsError::NotFound(id.clone()))?;
        Record::from_meta(meta).ok_or_else(|| DecisionError::NotARecord(id.clone()))
    }

    /// Adds the target, the blocked beads and the flags to each record,
    /// with one read of the beads.
    pub async fn inspect_all(
        &self,
        records: Vec<Record>,
    ) -> Result<Vec<Inspection>, DecisionError> {
        let mut ids: Vec<BeadId> = Vec::new();
        let mut seen = HashSet::new();
        for record in &records {
            for id in record.data.target.iter().chain(&record.data.blocked) {
                if seen.insert(id.clone()) {
                    ids.push(id.clone());
                }
            }
        }
        let beads: Vec<Bead> = match ids.as_slice() {
            [] => Vec::new(),
            ids => {
                let metas = self.backend.beads(ids).await?;
                metas.into_iter().map(|m| m.bead).collect()
            }
        };
        let find = |id: &BeadId| beads.iter().find(|b| &b.id == id);
        Ok(records
            .into_iter()
            .map(|record| {
                let target = record.data.target.as_ref().and_then(find).cloned();
                let blocked = record.data.blocked.iter().map(|id| {
                    let bead = find(id);
                    BlockedBead {
                        id: id.clone(),
                        title: bead.map(|b| b.title.clone()),
                        status: bead.map(|b| b.status),
                    }
                });
                Inspection {
                    blocked: blocked.collect(),
                    flags: flags(&record, target.as_ref()),
                    target,
                    record,
                    response: None,
                }
            })
            .collect())
    }

    /// One record with its target, its blocked beads and its flags. For a
    /// record that was closed without `bdm`, it also reads the last
    /// comment: `bd human respond` puts the response there.
    pub async fn inspect(&self, id: &BeadId) -> Result<Inspection, DecisionError> {
        let record = self.get(id).await?;
        let external = record.state() == State::Answered && record.data.answer.is_none();
        let mut inspections = self.inspect_all(vec![record]).await?;
        let mut inspection = inspections
            .pop()
            .ok_or_else(|| BeadsError::NotFound(id.clone()))?;
        if external {
            let comments = self.backend.comments(id).await?;
            inspection.response = comments.last().map(|c| clean_block(&c.text));
        }
        Ok(inspection)
    }

    /// Asks a question. The call is safe to repeat: when a live record has
    /// the same target, key and asker (session and run), the result is that
    /// record and `created` is false.
    ///
    /// Each blocked bead gets a `blocks` dependency on the new record, so
    /// `bd ready` does not show it until the record is closed.
    pub async fn ask(&self, question: &Question) -> Result<Asked, DecisionError> {
        let mut data = checked_question(question)?;
        let target = match &data.target {
            Some(id) => Some(self.target_of_question(id).await?),
            None => None,
        };
        data.scope = target.as_ref().map(scope_of);
        if let Some(old) = &data.supersedes {
            self.get(old).await?;
        }
        if let Some(record) = oldest_same(&self.list().await?, &data, None) {
            return Ok(Asked {
                record,
                created: false,
                warnings: Vec::new(),
            });
        }
        let id = self
            .backend
            .create(&NewRecord {
                title: clean_line(&question.title),
                issue_type: ISSUE_TYPE.to_owned(),
                priority: target.as_ref().map_or(DEFAULT_PRIORITY, |b| b.priority),
                description: describe(&data),
                labels: vec![LABEL.to_owned(), HUMAN_LABEL.to_owned()],
                blocks: data.blocked.clone(),
                metadata_key: METADATA_KEY.to_owned(),
                metadata: to_value(&data),
            })
            .await?;
        let mut warnings = Vec::new();
        // Two askers can make a record at the same time. The oldest record
        // stays, and the newer one closes as a duplicate.
        if let Some(older) = oldest_same(&self.list().await?, &data, Some(&id)) {
            let close = self.close_without_answer(
                &id,
                ClosureKind::Duplicate,
                None,
                Some(older.id.clone()),
            );
            if let Err(error) = close.await {
                warnings.push(format!("bdm cannot close the duplicate {id}: {error}"));
            }
            return Ok(Asked {
                record: older,
                created: false,
                warnings,
            });
        }
        if let Some(old) = &data.supersedes {
            let close =
                self.close_without_answer(old, ClosureKind::Superseded, None, Some(id.clone()));
            match close.await {
                Ok(_) | Err(DecisionError::AlreadyAnswered { .. }) => {}
                Err(error) => warnings.push(format!("bdm cannot close the old record: {error}")),
            }
        }
        Ok(Asked {
            record: self.get(&id).await?,
            created: true,
            warnings,
        })
    }

    async fn target_of_question(&self, id: &BeadId) -> Result<Bead, DecisionError> {
        let metas = self.backend.beads(std::slice::from_ref(id)).await?;
        let meta = metas
            .into_iter()
            .find(|m| &m.bead.id == id)
            .ok_or_else(|| BeadsError::NotFound(id.clone()))?;
        if is_record(&meta.bead) {
            return invalid(format!("the target {id} is a decision record"));
        }
        if meta.bead.status == BeadStatus::Closed {
            return invalid(format!("the target {id} is closed"));
        }
        Ok(meta.bead)
    }

    /// The target bead of a record now. `None`: the record has no target,
    /// or `bd` does not know it.
    async fn target_now(&self, record: &Record) -> Result<Option<Bead>, DecisionError> {
        let Some(id) = &record.data.target else {
            return Ok(None);
        };
        let metas = self.backend.beads(std::slice::from_ref(id)).await?;
        Ok(metas.into_iter().map(|m| m.bead).find(|b| &b.id == id))
    }

    /// Records the answer of the operator. Only the decision record
    /// changes: `bdm` closes it, and `bd` then shows its blocked beads as
    /// ready. The target bead gets one comment with the answer.
    ///
    /// A record with an answer gives [`DecisionError::AlreadyAnswered`],
    /// and nothing changes.
    pub async fn answer(&self, id: &BeadId, reply: &Reply) -> Result<Answered, DecisionError> {
        let reply = checked_reply(reply)?;
        for _ in 0..TRIES {
            let record = self.open_record(id).await?;
            let (resolution, option, text) = match &reply.choice {
                Choice::Option(option) => {
                    check_option(&record, option)?;
                    (Resolution::Option, Some(option.clone()), None)
                }
                Choice::Text(text) => (Resolution::Text, None, Some(text.clone())),
                Choice::Reject => (Resolution::Rejected, None, None),
                Choice::TakeOver => (Resolution::TakenOver, None, None),
            };
            let target = self.target_now(&record).await?;
            let answer = Answer {
                resolution,
                option,
                text,
                reason: reply.reason.clone(),
                by: self.actor.clone(),
                at: self.now(),
                scope: target.as_ref().map(scope_of),
            };
            let mut data = versioned(&record);
            data.answer = Some(answer.clone());
            data.delivery = None;
            let summary = answer.summary(&data.options);
            let note = format!(
                "Answer ({}, {}): {summary}",
                answer.at.format("%Y-%m-%d %H:%M UTC"),
                self.actor
            );
            let update = RecordUpdate {
                guard: Guard::Status(record.status),
                status: Some(BeadStatus::Closed),
                // The empty assignee is the guard of the delivery.
                assignee: Some(String::new()),
                metadata: Some((METADATA_KEY.to_owned(), to_value(&data))),
                append_notes: Some(with_reason(note, reply.reason.as_deref())),
            };
            if self.backend.update(id, &update).await? == Guarded::Lost {
                continue;
            }
            let mut warnings = Vec::new();
            match (&record.data.target, &target) {
                (Some(_), Some(bead)) => {
                    let text = format!("Decision {id} ({}): {summary}", record.title);
                    let text = with_reason(text, reply.reason.as_deref());
                    if let Err(error) = self.backend.comment(&bead.id, &text).await {
                        warnings.push(format!(
                            "bdm cannot add the answer as a comment to {}: {error}",
                            bead.id
                        ));
                    }
                }
                (Some(target), None) => {
                    warnings.push(format!("bd does not know the target bead {target}"));
                }
                (None, _) => {}
            }
            return Ok(Answered {
                record: self.get(id).await?,
                warnings,
            });
        }
        Err(DecisionError::Conflict(id.clone()))
    }

    /// A record that accepts an answer or a deferral: open or deferred,
    /// with readable data.
    async fn open_record(&self, id: &BeadId) -> Result<Record, DecisionError> {
        let record = self.get(id).await?;
        match record.state() {
            State::Answered => Err(already_answered(&record)),
            State::Closed => Err(closed(&record)),
            State::Open | State::Deferred => {
                changeable(&record)?;
                Ok(record)
            }
        }
    }

    /// Defers a record: the operator answers later. The record stays open
    /// and still blocks its beads. A deferred record does not change.
    pub async fn defer(&self, id: &BeadId, reason: Option<&str>) -> Result<Record, DecisionError> {
        let reason = optional_block("the reason", reason)?;
        for _ in 0..TRIES {
            let record = self.open_record(id).await?;
            if record.state() == State::Deferred {
                return Ok(record);
            }
            let mut data = versioned(&record);
            data.deferred = Some(Deferral {
                by: self.actor.clone(),
                at: self.now(),
                reason: reason.clone(),
            });
            let update = RecordUpdate {
                guard: Guard::Status(record.status),
                status: Some(BeadStatus::Deferred),
                assignee: None,
                metadata: Some((METADATA_KEY.to_owned(), to_value(&data))),
                append_notes: None,
            };
            if self.backend.update(id, &update).await? == Guarded::Done {
                return self.get(id).await;
            }
        }
        Err(DecisionError::Conflict(id.clone()))
    }

    /// Ends the deferral of a record. An open record does not change.
    pub async fn resume(&self, id: &BeadId) -> Result<Record, DecisionError> {
        for _ in 0..TRIES {
            let record = self.open_record(id).await?;
            if record.state() == State::Open {
                return Ok(record);
            }
            let mut data = versioned(&record);
            data.deferred = None;
            let update = RecordUpdate {
                guard: Guard::Status(record.status),
                status: Some(BeadStatus::Open),
                assignee: None,
                metadata: Some((METADATA_KEY.to_owned(), to_value(&data))),
                append_notes: None,
            };
            if self.backend.update(id, &update).await? == Guarded::Done {
                return self.get(id).await;
            }
        }
        Err(DecisionError::Conflict(id.clone()))
    }

    /// Closes a question that no longer applies. A record that is closed
    /// without an answer does not change.
    pub async fn withdraw(
        &self,
        id: &BeadId,
        reason: Option<&str>,
    ) -> Result<Record, DecisionError> {
        let reason = optional_block("the reason", reason)?;
        self.close_without_answer(id, ClosureKind::Withdrawn, reason, None)
            .await
    }

    async fn close_without_answer(
        &self,
        id: &BeadId,
        outcome: ClosureKind,
        reason: Option<String>,
        superseded_by: Option<BeadId>,
    ) -> Result<Record, DecisionError> {
        for _ in 0..TRIES {
            let record = self.get(id).await?;
            match record.state() {
                State::Answered => return Err(already_answered(&record)),
                State::Closed => return Ok(record),
                State::Open | State::Deferred => {}
            }
            changeable(&record)?;
            let mut data = versioned(&record);
            data.closure = Some(Closure {
                outcome,
                by: self.actor.clone(),
                at: self.now(),
                reason: reason.clone(),
                superseded_by: superseded_by.clone(),
            });
            let note = match &superseded_by {
                Some(other) => format!("Closed ({outcome}, {}): see {other}", self.actor),
                None => format!("Closed ({outcome}, {})", self.actor),
            };
            let update = RecordUpdate {
                guard: Guard::Status(record.status),
                status: Some(BeadStatus::Closed),
                assignee: Some(String::new()),
                metadata: Some((METADATA_KEY.to_owned(), to_value(&data))),
                append_notes: Some(with_reason(note, reason.as_deref())),
            };
            if self.backend.update(id, &update).await? == Guarded::Done {
                return self.get(id).await;
            }
        }
        Err(DecisionError::Conflict(id.clone()))
    }

    /// Takes the answer of a record for the work, one time.
    ///
    /// `bdm` checks the caller first: a record with a session or a run
    /// reference gives its answer only to that receiver
    /// ([`DecisionError::WrongReceiver`], nothing changes). This check
    /// comes before the check for an answer. Then `bdm` checks the target
    /// and the scope again. A stale answer is recorded as
    /// stale and gives [`DecisionError::Stale`], now and at each later
    /// call. Else the first call gets the record, and each later call gets
    /// [`DecisionError::AlreadyDelivered`].
    ///
    /// The claim is one `bd update` with a guard on the empty assignee.
    /// After a delivery, the assignee of the record is the receiver.
    pub async fn deliver(&self, id: &BeadId, receiver: &Receiver) -> Result<Record, DecisionError> {
        let receiver = checked_receiver(receiver)?;
        let record = self.get(id).await?;
        // A caller that is not the receiver learns nothing more, and does
        // not wait for an answer that it cannot take.
        check_receiver(&record, &receiver)?;
        self.deliverable(&record)?;
        changeable(&record)?;
        let stale = self.stale_reason(&record, &receiver).await?;
        let to = receiver
            .session
            .clone()
            .or_else(|| receiver.run.clone())
            .unwrap_or_else(|| self.actor.clone());
        let mut data = versioned(&record);
        data.delivery = Some(Delivery {
            outcome: match stale {
                Some(_) => DeliveryOutcome::Stale,
                None => DeliveryOutcome::Delivered,
            },
            to: to.clone(),
            at: self.now(),
            reason: stale,
        });
        let update = RecordUpdate {
            guard: Guard::Unassigned,
            status: None,
            assignee: Some(to),
            metadata: Some((METADATA_KEY.to_owned(), to_value(&data))),
            append_notes: None,
        };
        match self.backend.update(id, &update).await? {
            Guarded::Done => match stale {
                Some(reason) => Err(DecisionError::Stale {
                    id: id.clone(),
                    reason,
                }),
                None => self.get(id).await,
            },
            Guarded::Lost => {
                let record = self.get(id).await?;
                self.deliverable(&record)?;
                // The assignee is set, so the record is not deliverable.
                Err(already_delivered(&record))
            }
        }
    }

    /// As [`Decisions::deliver`], but the receiver that took the answer before
    /// gets it again after the same checks. For a receiver that can stop
    /// before it stores the answer, and that uses each answer one time.
    pub async fn deliver_again(
        &self,
        id: &BeadId,
        receiver: &Receiver,
    ) -> Result<Record, DecisionError> {
        let to = match self.deliver(id, receiver).await {
            Err(DecisionError::AlreadyDelivered { to, .. }) => to,
            result => return result,
        };
        let receiver = checked_receiver(receiver)?;
        if receiver.session.as_ref().or(receiver.run.as_ref()) != Some(&to) {
            return Err(DecisionError::AlreadyDelivered { id: id.clone(), to });
        }
        let record = self.get(id).await?;
        match self.stale_reason(&record, &receiver).await? {
            Some(reason) => Err(DecisionError::Stale {
                id: id.clone(),
                reason,
            }),
            None => Ok(record),
        }
    }

    /// Checks that the record has an answer that no receiver took.
    fn deliverable(&self, record: &Record) -> Result<(), DecisionError> {
        let id = record.id.clone();
        match record.state() {
            State::Open | State::Deferred => {
                return Err(DecisionError::NotAnswered {
                    id,
                    state: record.state(),
                });
            }
            State::Closed => {
                let outcome = record.data.closure.as_ref().map(|c| c.outcome);
                let reason = match outcome {
                    Some(ClosureKind::Withdrawn) => StaleReason::Withdrawn,
                    _ => StaleReason::Superseded,
                };
                return Err(DecisionError::Stale { id, reason });
            }
            State::Answered => {}
        }
        match record.delivery() {
            DeliveryState::Delivered => Err(already_delivered(record)),
            DeliveryState::Stale => {
                let reason = record.data.delivery.as_ref().and_then(|d| d.reason);
                Err(DecisionError::Stale {
                    id,
                    reason: reason.unwrap_or(StaleReason::Other),
                })
            }
            DeliveryState::Pending | DeliveryState::None => Ok(()),
        }
    }

    async fn stale_reason(
        &self,
        record: &Record,
        receiver: &Receiver,
    ) -> Result<Option<StaleReason>, DecisionError> {
        if let (Some(asked), Some(now)) = (&record.data.scope_token, &receiver.scope_token)
            && asked != now
        {
            return Ok(Some(StaleReason::ScopeChanged));
        }
        if record.data.target.is_none() {
            return Ok(None);
        }
        Ok(match self.target_now(record).await? {
            None => Some(StaleReason::TargetMissing),
            Some(bead) if bead.status == BeadStatus::Closed => Some(StaleReason::TargetClosed),
            Some(bead) => expected_scope(record)
                .is_some_and(|scope| scope != scope_of(&bead))
                .then_some(StaleReason::TargetChanged),
        })
    }
}

fn invalid<T>(text: String) -> Result<T, DecisionError> {
    Err(DecisionError::Invalid(text))
}

/// Refuses a record that `bdm` cannot change safely. A write to a record
/// with data that `bdm` cannot read replaces that data. A status that
/// `bdm` does not know cannot be the guard of a write.
fn changeable(record: &Record) -> Result<(), DecisionError> {
    let id = &record.id;
    if let Some(error) = &record.data_error {
        return invalid(format!(
            "{error}. bdm does not change the decision {id}. Close it with bd"
        ));
    }
    if record.status == BeadStatus::Other {
        return invalid(format!(
            "the decision {id} has a status that bdm does not know. \
             bdm does not change the decision. Change its status with bd"
        ));
    }
    Ok(())
}

fn already_answered(record: &Record) -> DecisionError {
    DecisionError::AlreadyAnswered {
        id: record.id.clone(),
        by: record.answer().map(|a| a.by).unwrap_or_default(),
    }
}

fn already_delivered(record: &Record) -> DecisionError {
    let delivery = record.data.delivery.as_ref().map(|d| d.to.clone());
    DecisionError::AlreadyDelivered {
        id: record.id.clone(),
        to: delivery
            .filter(|to| !to.is_empty())
            .or_else(|| record.assignee.clone())
            .unwrap_or_else(|| "a receiver".to_owned()),
    }
}

fn closed(record: &Record) -> DecisionError {
    DecisionError::Closed {
        id: record.id.clone(),
        outcome: record
            .data
            .closure
            .as_ref()
            .map_or(ClosureKind::Other, |c| c.outcome),
    }
}

/// The data of a record for a write, with the version of this `bdm`.
fn versioned(record: &Record) -> Data {
    let mut data = record.data.clone();
    data.v = data.v.max(VERSION);
    data
}

fn to_value(data: &Data) -> Value {
    // `Data` has only strings, numbers, lists and objects with string keys.
    serde_json::to_value(data).unwrap_or(Value::Null)
}

fn with_reason(text: String, reason: Option<&str>) -> String {
    match reason {
        Some(reason) => format!("{text}\nReason: {reason}"),
        None => text,
    }
}

fn check_option(record: &Record, option: &str) -> Result<(), DecisionError> {
    let options = &record.data.options;
    if options.iter().any(|o| o.id == option) {
        return Ok(());
    }
    let ids: Vec<&str> = options.iter().map(|o| o.id.as_str()).collect();
    invalid(match ids.as_slice() {
        [] => format!(
            "the decision {} has no options. Answer with a text",
            record.id
        ),
        ids => format!(
            "the decision {} has no option `{option}`. Its options are: {}",
            record.id,
            ids.join(", ")
        ),
    })
}

/// The oldest live record with the target, the key and the asker of
/// `data`. The asker is the session and the run: a different asker cannot
/// take the answer of the record, so its question is a new record. A
/// record that `data` replaces is not a match. With `than`, only a record
/// that is older than that record is a match.
fn oldest_same(records: &[Record], data: &Data, than: Option<&BeadId>) -> Option<Record> {
    let same = |record: &&Record| {
        record.is_live()
            && record.data.target == data.target
            && record.data.key == data.key
            && record.data.session == data.session
            && record.data.run == data.run
            && Some(&record.id) != data.supersedes.as_ref()
    };
    // `records` has the oldest record first.
    let oldest = records.iter().find(same)?;
    match than {
        Some(id) if &oldest.id == id => None,
        _ => Some(oldest.clone()),
    }
}

fn check_receiver(record: &Record, receiver: &Receiver) -> Result<(), DecisionError> {
    let wrong = |expected: String, actual: String| {
        Err(DecisionError::WrongReceiver {
            id: record.id.clone(),
            expected,
            actual,
        })
    };
    let data = &record.data;
    let name = |kind: &str, value: &Option<String>| match value {
        Some(value) => format!("the {kind} {value}"),
        None => format!("a caller without a {kind}"),
    };
    if let Some(session) = &data.session
        && receiver.session.as_ref() != Some(session)
    {
        return wrong(
            format!("the session {session}"),
            name("session", &receiver.session),
        );
    }
    if let Some(run) = &data.run
        && receiver.run.as_ref() != Some(run)
        // A caller that proved its session can omit the run.
        && (receiver.run.is_some() || data.session.is_none())
    {
        return wrong(format!("the run {run}"), name("run", &receiver.run));
    }
    if let (Some(session), Some(started)) = (&data.session, receiver.started_at)
        && !record.can_be_asker(started)
    {
        return wrong(
            format!("the session {session} that asked"),
            format!("a newer session with the name {session}"),
        );
    }
    Ok(())
}

fn checked_receiver(receiver: &Receiver) -> Result<Receiver, DecisionError> {
    Ok(Receiver {
        session: optional_line("the session reference", receiver.session.as_deref())?,
        run: optional_line("the run reference", receiver.run.as_deref())?,
        scope_token: optional_line("the scope token", receiver.scope_token.as_deref())?,
        started_at: receiver.started_at,
    })
}

fn checked_reply(reply: &Reply) -> Result<Reply, DecisionError> {
    let reason = optional_block("the reason", reply.reason.as_deref())?;
    let choice = match &reply.choice {
        Choice::Option(option) => Choice::Option(clean_line(option)),
        Choice::Text(text) => {
            let text = clean_block(text);
            if text.is_empty() {
                return invalid("the answer text is empty".to_owned());
            }
            check_chars("the answer text", &text, BLOCK_CHARS)?;
            Choice::Text(text)
        }
        Choice::Reject if reason.is_none() => {
            return invalid("a rejection needs a reason".to_owned());
        }
        other => other.clone(),
    };
    Ok(Reply { choice, reason })
}

/// Checks a question and makes its data. The scope is not set here.
fn checked_question(question: &Question) -> Result<Data, DecisionError> {
    if !Kind::ASKABLE.contains(&question.kind) {
        return invalid("the kind is not known".to_owned());
    }
    let title = clean_line(&question.title);
    if title.is_empty() {
        return invalid("the title is empty".to_owned());
    }
    check_chars("the title", &title, TITLE_CHARS)?;

    if question.options.len() < 2 {
        return invalid(
            "a question needs two or more options. Give each option with its consequence"
                .to_owned(),
        );
    }
    if question.options.len() > MAX_OPTIONS {
        return invalid(format!("a question has {MAX_OPTIONS} options or fewer"));
    }
    let mut options: Vec<DecisionOption> = Vec::new();
    for option in &question.options {
        let id = clean_line(&option.id);
        if !is_option_id(&id) {
            return invalid(format!(
                "`{id}` is not an option id. Use 1 to {OPTION_ID_CHARS} characters: a-z, 0-9, `_` and `-`"
            ));
        }
        if options.iter().any(|o| o.id == id) {
            return invalid(format!("the option id `{id}` occurs two times"));
        }
        let label = clean_line(&option.label);
        if label.is_empty() {
            return invalid(format!("the option `{id}` has no text"));
        }
        check_chars("an option", &label, LINE_CHARS)?;
        options.push(DecisionOption {
            id,
            label,
            consequence: optional_line("a consequence", option.consequence.as_deref())?,
        });
    }
    let recommended = clean_line(&question.recommended);
    if !options.iter().any(|o| o.id == recommended) {
        return invalid(format!(
            "the recommended option `{recommended}` is not an option of the question"
        ));
    }
    let Some(rationale) = optional_block("the rationale", Some(&question.rationale))? else {
        return invalid("the recommendation needs a rationale".to_owned());
    };

    if question.evidence.len() > MAX_EVIDENCE {
        return invalid(format!(
            "a question has {MAX_EVIDENCE} evidence items or fewer"
        ));
    }
    let mut evidence = Vec::new();
    for item in &question.evidence {
        if let Some(item) = optional_line("an evidence item", Some(item))? {
            evidence.push(item);
        }
    }
    if question.blocks.len() > MAX_BLOCKED {
        return invalid(format!("a question blocks {MAX_BLOCKED} beads or fewer"));
    }
    let mut blocked: Vec<BeadId> = Vec::new();
    for id in &question.blocks {
        let id = BeadId::new(id.as_str().trim());
        if !blocked.contains(&id) {
            blocked.push(id);
        }
    }
    let target = question
        .target
        .as_ref()
        .map(|id| BeadId::new(id.as_str().trim()));
    let key = match optional_line("the key", question.key.as_deref())? {
        Some(key) => key,
        None if target.is_some() => question.kind.as_str().to_owned(),
        None => {
            let title = title.to_lowercase();
            format!(
                "{}:{:016x}",
                question.kind.as_str(),
                fnv1a(std::iter::once(title.as_str()))
            )
        }
    };
    Ok(Data {
        v: VERSION,
        kind: Some(question.kind),
        key: Some(key),
        target,
        run: optional_line("the run reference", question.run.as_deref())?,
        session: optional_line("the session reference", question.session.as_deref())?,
        scope_token: optional_line("the scope token", question.scope_token.as_deref())?,
        context: optional_block("the context", Some(&question.context))?,
        options,
        recommended: Some(recommended),
        rationale: Some(rationale),
        blocked,
        proceed: optional_block("the work that can continue", Some(&question.proceed))?,
        evidence,
        scope: None,
        supersedes: question.supersedes.clone(),
        answer: None,
        deferred: None,
        delivery: None,
        closure: None,
    })
}

fn is_option_id(id: &str) -> bool {
    let first = id.bytes().next();
    id.len() <= OPTION_ID_CHARS
        && first.is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
}

fn check_chars(name: &str, text: &str, limit: usize) -> Result<(), DecisionError> {
    let chars = text.chars().count();
    if chars > limit {
        return invalid(format!(
            "{name} has {chars} characters. The limit is {limit}"
        ));
    }
    Ok(())
}

/// A one-line text: cleaned, `None` when blank, an error above the limit.
fn optional_line(name: &str, text: Option<&str>) -> Result<Option<String>, DecisionError> {
    let Some(text) = text.map(clean_line).filter(|t| !t.is_empty()) else {
        return Ok(None);
    };
    check_chars(name, &text, LINE_CHARS)?;
    Ok(Some(text))
}

/// A text with lines: cleaned, `None` when blank, an error above the limit.
fn optional_block(name: &str, text: Option<&str>) -> Result<Option<String>, DecisionError> {
    let Some(text) = text.map(clean_block).filter(|t| !t.is_empty()) else {
        return Ok(None);
    };
    check_chars(name, &text, BLOCK_CHARS)?;
    Ok(Some(text))
}

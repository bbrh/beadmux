//! A question of a voyage. The voyage keeps it. When the voyage has a bead
//! and an inbox, one decision record also has it (ARCHITECTURE 8.22).

use beadmux_beads::{BeadId, BeadsError};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::runner::Voyage;
use crate::decisions::{
    self, BLOCK_CHARS, Backend, DecisionError, DecisionOption, Decisions, Kind, LINE_CHARS,
    MAX_EVIDENCE, Receiver, Record, Resolution, TITLE_CHARS, clean_block, clean_line,
};

/// What the work is about now. `None`: the adapter does not observe it.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Revision {
    /// The fingerprint of the bead ([`decisions::scope_of`]).
    pub issue: Option<String>,
    /// The commit of the session branch.
    pub commit: Option<String>,
}

impl Revision {
    /// What changed between this revision and `now`.
    pub(super) fn moved(&self, now: &Self) -> Option<&'static str> {
        let differs = |old: &Option<String>, new: &Option<String>| matches!((old, new), (Some(old), Some(new)) if old != new);
        if differs(&self.issue, &now.issue) {
            Some("the issue changed")
        } else if differs(&self.commit, &now.commit) {
            Some("the commit of the branch changed")
        } else {
            None
        }
    }
}

/// Why the voyage asks.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Cause {
    /// The requirements of the bead are not clear.
    Unclear,
    /// An action refused the work.
    Dispute,
    /// No retry is left.
    Exhausted,
    /// The issue or the commit changed during the voyage.
    Changed,
    /// The action needs the operator before it can continue.
    Held,
}

impl Cause {
    fn kind(self) -> Kind {
        match self {
            Self::Unclear => Kind::Intent,
            Self::Dispute | Self::Held => Kind::TradeOff,
            Self::Exhausted => Kind::Budget,
            Self::Changed => Kind::ScopeChange,
        }
    }
}

/// The options of each question. None of them changes the course, the target
/// or a permission.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Choice {
    Retry,
    TakeOver,
    Stop,
}

impl Choice {
    pub const ALL: [Self; 3] = [Self::Retry, Self::TakeOver, Self::Stop];

    pub fn id(self) -> &'static str {
        match self {
            Self::Retry => "retry",
            Self::TakeOver => "take-over",
            Self::Stop => "stop",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Retry => "Run the action again",
            Self::TakeOver => "Take over the remaining work",
            Self::Stop => "End the voyage",
        }
    }

    pub fn consequence(self) -> &'static str {
        match self {
            Self::Retry => {
                "The voyage does one more attempt. After a change of the issue, it reads the \
                 issue again first"
            }
            Self::TakeOver => {
                "The voyage starts nothing more. The session, the branch and the worktree stay"
            }
            Self::Stop => "The voyage fails and releases the issue. The work stays",
        }
    }

    pub fn parse(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|choice| choice.id() == id)
    }
}

/// The decision of the operator.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reply {
    pub choice: Choice,
    /// A note for the next attempt.
    pub text: Option<String>,
    pub by: String,
    pub at: DateTime<Utc>,
    /// The revision that the operator decided on.
    pub revision: Revision,
}

/// Where the operator answers.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Place {
    /// The voyage did not ask yet.
    Pending,
    /// `bdm course answer`.
    Voyage,
    /// The decision record with this id.
    Inbox(String),
}

/// The open question of a voyage, or an answered one.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Question {
    /// The key of the decision record. A question that lost its answer gets a
    /// new id, so the old answer cannot apply.
    pub id: Uuid,
    pub cause: Cause,
    pub navpoint: String,
    /// The last attempt. `None`: the voyage stopped before a launch.
    pub attempt: Option<u32>,
    pub operation: Option<Uuid>,
    /// What failed.
    pub text: String,
    pub evidence: Vec<String>,
    /// The revision of the failure.
    pub revision: Revision,
    pub asked_at: DateTime<Utc>,
    pub place: Place,
    pub answer: Option<Reply>,
}

fn clip(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

/// The record of the question, also one that is closed.
async fn find<B: Backend>(
    inbox: &Decisions<B>,
    voyage: &str,
    question: &Question,
) -> Result<Option<Record>, DecisionError> {
    let key = question.id.to_string();
    let records = inbox.list().await?;
    Ok(records.into_iter().find(|record| {
        record.data.run.as_deref() == Some(voyage) && record.data.key.as_ref() == Some(&key)
    }))
}

/// Asks one time. A driver that stopped after the create finds its record,
/// also when the operator answered it since then.
pub(super) async fn ask<B: Backend>(
    inbox: &Decisions<B>,
    voyage: &Voyage,
    question: &Question,
    bead: &str,
) -> Result<String, DecisionError> {
    let id = &voyage.start.id;
    if let Some(record) = find(inbox, id, question).await? {
        return Ok(record.id.to_string());
    }
    let what = clean_line(&question.text);
    let attempt = question
        .attempt
        .map(|number| format!(", attempt {number}"))
        .unwrap_or_default();
    let context = format!(
        "The voyage {id} ({}) on the issue {bead} stopped at the navpoint {}{attempt}.\n{}\n\n\
         After the answer, run `bdm course resume {id}`.",
        voyage.start.course.name,
        question.navpoint,
        clip(&clean_block(&question.text), BLOCK_CHARS / 2),
    );
    let mut evidence = vec![format!("bdm course status {id}")];
    evidence.extend(question.evidence.iter().map(|item| clip(item, LINE_CHARS)));
    evidence.truncate(MAX_EVIDENCE);
    let bead = BeadId::new(bead);
    let asked = inbox
        .ask(&decisions::Question {
            kind: question.cause.kind(),
            title: clip(&format!("{}: {what}", question.navpoint), TITLE_CHARS),
            context,
            target: Some(bead.clone()),
            blocks: vec![bead],
            options: Choice::ALL
                .map(|choice| DecisionOption {
                    id: choice.id().into(),
                    label: choice.label().into(),
                    consequence: Some(choice.consequence().into()),
                })
                .into(),
            recommended: Choice::Retry.id().into(),
            rationale: "Correct the cause first. A retry keeps the completed work.".into(),
            proceed: String::new(),
            evidence,
            key: Some(question.id.to_string()),
            run: Some(id.clone()),
            session: None,
            scope_token: Some(token(&question.revision)),
            supersedes: None,
        })
        .await?;
    Ok(asked.record.id.to_string())
}

fn token(revision: &Revision) -> String {
    revision.commit.clone().unwrap_or_else(|| "-".into())
}

/// The answer to the open question.
pub(super) enum Taken {
    Open,
    Reply(Reply),
    /// The answer cannot apply. The text tells why.
    Refused(String),
}

/// Takes the answer from the inbox. `bdm` checks the bead and the commit
/// again, also for an answer that a stopped driver took before.
pub(super) async fn take<B: Backend>(
    inbox: &Decisions<B>,
    voyage: &str,
    question: &Question,
    record: &str,
    now: &Revision,
) -> Result<Taken, DecisionError> {
    let commit = now
        .commit
        .clone()
        .or_else(|| question.revision.commit.clone());
    let receiver = Receiver {
        run: Some(voyage.into()),
        scope_token: Some(token(&Revision {
            issue: None,
            commit,
        })),
        ..Receiver::default()
    };
    let record = match inbox.deliver_again(&BeadId::new(record), &receiver).await {
        Ok(record) => record,
        Err(DecisionError::NotAnswered { .. }) => return Ok(Taken::Open),
        Err(
            error @ (DecisionError::Stale { .. }
            | DecisionError::AlreadyDelivered { .. }
            | DecisionError::WrongReceiver { .. }
            | DecisionError::NotARecord(_)
            | DecisionError::Beads(BeadsError::NotFound(_))),
        ) => return Ok(Taken::Refused(error.to_string())),
        Err(error) => return Err(error),
    };
    let refused = |why: &str| Ok(Taken::Refused(format!("the decision {} {why}", record.id)));
    let Some(answer) = record.answer() else {
        return refused("has no answer");
    };
    let choice = match answer.resolution {
        Resolution::Option => answer.option.as_deref().and_then(Choice::parse),
        Resolution::Text => Some(Choice::Retry),
        Resolution::Rejected => Some(Choice::Stop),
        Resolution::TakenOver => Some(Choice::TakeOver),
        // `bdm` does not know who closed the record.
        Resolution::External => return refused("was closed without bdm"),
        Resolution::Other => None,
    };
    let Some(choice) = choice else {
        return refused("has an answer that this bdm does not know");
    };
    Ok(Taken::Reply(Reply {
        choice,
        text: answer.text.or(answer.reason),
        by: answer.by,
        at: answer.at,
        revision: now.clone(),
    }))
}

/// Closes the record of a question that no longer applies. An answer that
/// waits gives [`DecisionError::AlreadyAnswered`].
pub(super) async fn withdraw<B: Backend>(
    inbox: &Decisions<B>,
    voyage: &str,
    question: &Question,
    reason: &str,
) -> Result<(), DecisionError> {
    if let Some(record) = find(inbox, voyage, question).await?
        && record.is_live()
    {
        inbox.withdraw(&record.id, Some(reason)).await?;
    }
    Ok(())
}

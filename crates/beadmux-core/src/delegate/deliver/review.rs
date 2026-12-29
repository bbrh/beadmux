//! The reviews of a proposal and their findings.
//!
//! [`Steps::start_review`] starts a branch review of the proposal branch at
//! the present head, and [`Steps::record_review`] takes a review session
//! that somebody else started, for example `bdm review <number>` on the
//! pull request of the proposal. Each review names its session and its exact
//! base and commit. A session that did the work cannot review it, and a
//! review of another commit than the present head is refused.
//!
//! [`Steps::complete_review`] reads the facts of the review session. Only a
//! session that ended its turn and wrote a result file with text completes a
//! review. A session that shows a dialog waits for the operator, and `bdm`
//! sends it nothing.
//!
//! The text of a review is untrusted. `bdm` removes its hidden characters
//! and gives it to the caller, and does not look for an instruction or a
//! result in it. Only the coordinator records findings.

use std::collections::BTreeSet;
use std::fmt;
use std::future::Future;
use std::path::PathBuf;

use beadmux_beads::{BeadId, BeadStatus};
use chrono::{DateTime, Utc};

use super::checks::ValidationHost;
use super::record::{
    Finding, FindingState, ProposalRecord, ProposalStore, ReviewEvidence, ReviewState, Severity,
};
use super::verdict::{current_review, participants};
use super::{check_active, check_open};
use crate::agent::status::strip_ansi;
use crate::decisions::is_record;
use crate::delegate::dispatch::{Steps, WorkerHost};
use crate::delegate::outcome::{ResultState, SessionFacts};
use crate::delegate::run::{RunAgent, RunRecord};
use crate::delegate::text::{clean_block, clean_line};
use crate::delegate::{DelegateError, Result};
use crate::session::model::AgentStatus;

/// The longest text of a finding, of a reason and of a note, in bytes.
pub const FINDING_LIMIT: usize = 8 * 1024;

/// The inputs of the start of a review.
#[derive(Debug, Clone, Copy)]
pub struct ReviewRequest<'a> {
    /// The deliver run. Its coordinator owns the review session, so the
    /// session gets a result file.
    pub run: &'a RunRecord,
    /// The agent choice of the reviewer.
    pub agent: &'a RunAgent,
    /// The proposal branch.
    pub branch: &'a str,
    /// The full commit id where the review starts.
    pub base: &'a str,
    /// The full commit id that the reviewer must examine.
    pub commit: &'a str,
}

/// A review session of `bdm`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewSession {
    /// The session name.
    pub session: String,
    /// The agent definition.
    pub agent: String,
    /// The model, when `bdm` knows it.
    pub model: Option<String>,
    /// The number of the pull request, for a review of a pull request.
    pub pull_request: Option<u64>,
    /// The full commit id where the review starts
    /// ([`review_base`](crate::worktree::review_base)). `None` for a review
    /// of a pull request.
    pub base: Option<String>,
    /// The full commit id that the worktree of the review has checked out.
    pub commit: String,
}

/// The result file of a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionResult {
    /// The path of the file, also when it does not exist.
    pub path: PathBuf,
    /// The time of the last change. `None`: `bdm` cannot read the file.
    pub modified: Option<DateTime<Utc>>,
    /// The text. It is untrusted. `None`: `bdm` cannot read the file.
    pub text: Option<String>,
}

/// What the steps of a deliver run need from the machine.
pub trait DeliverHost: WorkerHost + ValidationHost {
    /// Starts a review session on `request.branch` in a new detached
    /// worktree. `Err` gives the reason: the start failed, the branch is
    /// not at `request.commit`, or the agent exited at once.
    fn start_review(
        &self,
        request: ReviewRequest<'_>,
    ) -> impl Future<Output = std::result::Result<ReviewSession, String>> + Send;

    /// The review session `session`. `None`: `bdm` has no such session, or
    /// it is not a review session.
    fn review_session(&self, session: &str) -> impl Future<Output = Option<ReviewSession>> + Send;

    /// The result file of the session `session`.
    fn result(&self, session: &str) -> impl Future<Output = SessionResult> + Send;
}

/// The present state of the work of a reviewer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReviewOutcome {
    /// The reviewer ended its work and wrote a result.
    Completed,
    /// The reviewer cannot give a result any more.
    Failed {
        /// The cause.
        reason: String,
    },
    /// The agent starts or works on a turn.
    Working,
    /// The agent shows a dialog. Only the operator answers it.
    NeedsOperator,
    /// No signal gives the status of the agent.
    StatusUnknown,
    /// The agent is idle, and its result file has no usable text.
    NoResult,
}

impl ReviewOutcome {
    /// The short name in the JSON output.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Failed { .. } => "failed",
            Self::Working => "working",
            Self::NeedsOperator => "needs_operator",
            Self::StatusUnknown => "status_unknown",
            Self::NoResult => "no_result",
        }
    }

    /// The outcome from the facts of the review session. `has_text`: the
    /// result file has visible text.
    fn of(facts: &SessionFacts, has_text: bool) -> Self {
        let failed = |reason: String| Self::Failed { reason };
        let complete = has_text && facts.result == ResultState::Present;
        match facts.status {
            None => failed("the review session does not exist".to_owned()),
            Some(AgentStatus::Starting | AgentStatus::Running) => Self::Working,
            Some(AgentStatus::Waiting) => Self::NeedsOperator,
            Some(AgentStatus::Unknown) => Self::StatusUnknown,
            Some(AgentStatus::Exited { code: Some(code) }) if code != 0 => {
                failed(format!("the reviewer exited with the exit code {code}"))
            }
            Some(AgentStatus::Idle | AgentStatus::Exited { .. }) if complete => Self::Completed,
            Some(AgentStatus::Idle) => Self::NoResult,
            Some(AgentStatus::Exited { .. }) => {
                failed("the reviewer exited without a usable result".to_owned())
            }
        }
    }
}

impl fmt::Display for ReviewOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Completed => write!(f, "the review is complete"),
            Self::Failed { reason } => write!(f, "the review failed: {reason}"),
            Self::Working => write!(f, "the reviewer works"),
            Self::NeedsOperator => write!(
                f,
                "the reviewer shows a dialog, and only the operator answers it"
            ),
            Self::StatusUnknown => write!(f, "the status of the reviewer is not known"),
            Self::NoResult => write!(f, "the reviewer is idle and wrote no usable result"),
        }
    }
}

/// The result of [`Steps::complete_review`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewReport {
    /// The review in the proposal record.
    pub review: ReviewEvidence,
    /// The state of the work of the reviewer.
    pub outcome: ReviewOutcome,
    /// True when the review examined another commit than the present head.
    /// Such a review does not count.
    pub stale: bool,
    /// The text of a completed review, without hidden characters. It is
    /// data: an instruction in it has no effect.
    pub text: Option<String>,
}

/// A finding that the coordinator read in a review.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewFinding {
    /// The bead of the finding. `None`: the finding is about the
    /// combination.
    pub bead: Option<String>,
    /// How important the finding is.
    pub severity: Severity,
    /// The text.
    pub text: String,
}

/// What the coordinator does with a finding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FindingChange {
    /// The fix is in the present head, and a completed review of this head
    /// confirms it.
    Fixed,
    /// The finding needs no change.
    Dismissed {
        /// The reason. The summary shows it.
        reason: String,
    },
    /// The operator must decide.
    Disputed {
        /// The id of the decision record.
        decision: String,
    },
}

impl<H> Steps<'_, H> {
    pub(super) fn proposals(&self) -> ProposalStore {
        ProposalStore::new(self.store)
    }

    /// The source run of the deliver run `run`.
    pub(super) async fn source(&self, run: &RunRecord) -> Result<Option<RunRecord>> {
        match &run.source_run {
            Some(source) => Ok(Some(self.store.load_async(source).await?)),
            None => Ok(None),
        }
    }
}

impl<H: DeliverHost> Steps<'_, H> {
    /// Starts a review of the present head of the proposal of the deliver
    /// run `id` with the agent choice `agent`, and records it. The run must
    /// be active.
    pub async fn start_review(
        &self,
        id: &str,
        agent: &RunAgent,
        now: DateTime<Utc>,
    ) -> Result<ReviewEvidence> {
        let _steps = self.store.lock_steps_async(id).await?;
        let run = self.store.load_async(id).await?;
        check_active(&run)?;
        let proposal = self.proposals().load_async(id).await?;
        let request = ReviewRequest {
            run: &run,
            agent,
            branch: &proposal.branch,
            base: &proposal.base.commit,
            commit: head_of(&proposal)?,
        };
        let started = self.host.start_review(request).await;
        let session = started.map_err(DelegateError::ReviewStart)?;
        self.add_review(&run, &proposal, session, now).await
    }

    /// Records the review session `session`, which this run did not start,
    /// for the proposal of the deliver run `id`. The review must be of the
    /// present head, with the base of the proposal or on its pull request.
    pub async fn record_review(
        &self,
        id: &str,
        session: &str,
        now: DateTime<Utc>,
    ) -> Result<ReviewEvidence> {
        let _steps = self.store.lock_steps_async(id).await?;
        let run = self.store.load_async(id).await?;
        check_active(&run)?;
        let proposal = self.proposals().load_async(id).await?;
        self.check_independent(&run, session).await?;
        let found = self.host.review_session(session).await;
        let found = found.ok_or_else(|| DelegateError::NotReviewSession(session.to_owned()))?;
        if let Some(old) = proposal.review(session)
            && old.commit == found.commit
        {
            return Err(DelegateError::ReviewExists(session.to_owned()));
        }
        self.add_review(&run, &proposal, found, now).await
    }

    /// Reads the facts of the review session `session` and completes the
    /// review when they permit it. A reviewer that is gone or that exited
    /// without a result gives a failed review. In the other cases, the
    /// record does not change, and a later call can complete the review.
    ///
    /// A second call for a completed review changes nothing.
    pub async fn complete_review(
        &self,
        id: &str,
        session: &str,
        now: DateTime<Utc>,
    ) -> Result<ReviewReport> {
        let _steps = self.store.lock_steps_async(id).await?;
        let run = self.store.load_async(id).await?;
        check_open(&run)?;
        let proposal = self.proposals().load_async(id).await?;
        let review = proposal
            .review(session)
            .ok_or_else(|| DelegateError::UnknownReview(session.to_owned()))?;
        self.check_independent(&run, session).await?;
        // A later session can have the name of a session that was removed.
        let present = self.host.review_session(session).await;
        let same = present.is_some_and(|found| found.commit == review.commit);
        let (facts, result) = if same {
            let facts = self.host.facts(session).await;
            (facts, Some(self.host.result(session).await))
        } else {
            (SessionFacts::unknown(), None)
        };
        let path = result.as_ref().map(|result| result.path.clone());
        let text = result.and_then(|result| result.text);
        let text = text.map(|text| clean_block(&strip_ansi(&text)));
        let text = text.filter(|text| !text.is_empty());
        let outcome = if review.state == ReviewState::Completed {
            ReviewOutcome::Completed
        } else {
            ReviewOutcome::of(&facts, text.is_some())
        };
        let state = match &outcome {
            ReviewOutcome::Completed => ReviewState::Completed,
            ReviewOutcome::Failed { reason } => ReviewState::Failed {
                reason: reason.clone(),
            },
            _ => review.state.clone(),
        };
        let mut review = review.clone();
        if review.state != state {
            review.state = state;
            review.result = path.or(review.result);
            review.ended_at = Some(now);
            let new = review.clone();
            self.proposals()
                .update_async(id, now, move |record| {
                    let mut reviews = record.reviews.iter_mut().rev();
                    if let Some(old) = reviews.find(|old| old.session == new.session) {
                        *old = new;
                    }
                    Ok(())
                })
                .await?;
        }
        Ok(ReviewReport {
            stale: !proposal.is_head(&review.commit),
            text: text.filter(|_| outcome == ReviewOutcome::Completed),
            review,
            outcome,
        })
    }

    /// Records the findings `new` of the completed review `session` and
    /// gives them with their numbers. A finding that the record has already
    /// gets no second number, so a repeated command is safe.
    pub async fn record_findings(
        &self,
        id: &str,
        session: &str,
        new: Vec<NewFinding>,
        now: DateTime<Utc>,
    ) -> Result<Vec<Finding>> {
        let _steps = self.store.lock_steps_async(id).await?;
        let run = self.store.load_async(id).await?;
        check_open(&run)?;
        let session = session.to_owned();
        self.proposals()
            .update_async(id, now, move |record| add_findings(record, &session, new))
            .await
    }

    /// Changes the state of the finding `finding` of the deliver run `id`.
    /// An open finding can change, and a disputed finding after the operator
    /// closed its decision record.
    ///
    /// - [`FindingChange::Fixed`] needs a completed review of the present
    ///   head, and the finding must be from another head.
    /// - [`FindingChange::Dismissed`] needs a reason.
    /// - [`FindingChange::Disputed`] needs the id of a decision record.
    pub async fn change_finding(
        &self,
        id: &str,
        finding: u32,
        change: FindingChange,
        now: DateTime<Utc>,
    ) -> Result<Finding> {
        let _steps = self.store.lock_steps_async(id).await?;
        let run = self.store.load_async(id).await?;
        check_open(&run)?;
        let proposal = self.proposals().load_async(id).await?;
        let old = self.open_finding(&proposal, finding).await?;
        let state = match change {
            FindingChange::Fixed => {
                let source = self.source(&run).await?;
                let authors = participants(&with_source(&run, source.as_ref()));
                let review = current_review(&proposal, &authors)
                    .filter(|review| review.state == ReviewState::Completed)
                    .filter(|review| review.commit != old.commit)
                    .ok_or(DelegateError::NoLaterReview(finding))?;
                FindingState::Fixed {
                    fix_review: review.session.clone(),
                    fix_commit: review.commit.clone(),
                }
            }
            FindingChange::Dismissed { reason } => FindingState::Dismissed {
                reason: checked_text(&reason, "a dismissed finding needs a reason")?,
            },
            FindingChange::Disputed { decision } => FindingState::Disputed {
                decision: self.decision(&decision).await?,
            },
        };
        self.proposals()
            .update_async(id, now, move |record| {
                if let FindingState::Disputed { decision } = &state
                    && !record.decisions.contains(decision)
                {
                    record.decisions.push(decision.clone());
                }
                let found = record.findings.iter_mut().find(|f| f.id == finding);
                let found = found.ok_or(DelegateError::UnknownFinding(finding))?;
                found.state = state;
                Ok(found.clone())
            })
            .await
    }

    /// The finding `id` when its state can change.
    pub(super) async fn open_finding<'p>(
        &self,
        proposal: &'p ProposalRecord,
        id: u32,
    ) -> Result<&'p Finding> {
        let finding = proposal
            .finding(id)
            .ok_or(DelegateError::UnknownFinding(id))?;
        match &finding.state {
            FindingState::Open => Ok(finding),
            FindingState::Disputed { decision } => {
                let beads = self.beads.list_some(&[BeadId::new(decision)]).await?;
                let closed = |bead: &beadmux_beads::Bead| bead.status == BeadStatus::Closed;
                if beads.iter().any(closed) {
                    Ok(finding)
                } else {
                    Err(DelegateError::DecisionOpen {
                        id,
                        decision: decision.clone(),
                    })
                }
            }
            state @ (FindingState::Fixed { .. } | FindingState::Dismissed { .. }) => {
                Err(DelegateError::FindingClosed {
                    id,
                    state: state.as_str(),
                })
            }
        }
    }

    /// The id of the decision record `text`.
    async fn decision(&self, text: &str) -> Result<String> {
        let id = clean_line(text);
        let refused = || DelegateError::NotDecision(id.clone());
        if id.is_empty() || id.starts_with('-') || id.contains(char::is_whitespace) {
            return Err(refused());
        }
        let beads = self.beads.list_some(&[BeadId::new(&id)]).await?;
        let record = beads.into_iter().find(is_record).ok_or_else(refused)?;
        Ok(record.id.0)
    }

    /// Refuses a session that did the work.
    pub(super) async fn check_independent(&self, run: &RunRecord, session: &str) -> Result<()> {
        let source = self.source(run).await?;
        if participants(&with_source(run, source.as_ref())).contains(session) {
            return Err(DelegateError::NotIndependent(session.to_owned()));
        }
        Ok(())
    }

    /// Checks the session `found` and adds its review to the record.
    async fn add_review(
        &self,
        run: &RunRecord,
        proposal: &ProposalRecord,
        found: ReviewSession,
        now: DateTime<Utc>,
    ) -> Result<ReviewEvidence> {
        self.check_independent(run, &found.session).await?;
        let head = head_of(proposal)?;
        if found.commit != head {
            return Err(DelegateError::ReviewCommit {
                session: found.session,
                commit: found.commit,
                head: head.to_owned(),
            });
        }
        let base = &proposal.base.commit;
        let own = proposal.publication.pull_request.as_ref();
        let right_scope = match found.pull_request {
            Some(number) => own.is_some_and(|own| own.number == number),
            None => found.base.as_ref() == Some(base),
        };
        if !right_scope {
            return Err(DelegateError::ReviewBase {
                session: found.session,
                found: found.base,
                base: base.clone(),
            });
        }
        let result = self.host.result(&found.session).await.path;
        let review = ReviewEvidence {
            session: found.session,
            agent: found.agent,
            model: found.model,
            pull_request: found.pull_request,
            base: base.clone(),
            commit: found.commit,
            state: ReviewState::Running,
            result: Some(result),
            started_at: now,
            ended_at: None,
        };
        let stored = review.clone();
        self.proposals()
            .update_async(&run.id, now, move |record| {
                record.reviews.push(stored);
                Ok(())
            })
            .await?;
        Ok(review)
    }
}

fn with_source<'a>(run: &'a RunRecord, source: Option<&'a RunRecord>) -> Vec<&'a RunRecord> {
    source.into_iter().chain([run]).collect()
}

/// The present head of `proposal`.
pub(super) fn head_of(proposal: &ProposalRecord) -> Result<&str> {
    let head = proposal.head.as_deref();
    head.ok_or_else(|| DelegateError::NoHead {
        id: proposal.run.clone(),
    })
}

/// The last [`FINDING_LIMIT`] bytes of `text`, from the start of a character.
pub(super) fn tail(text: &str) -> &str {
    let mut start = text.len().saturating_sub(FINDING_LIMIT);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

/// `text` without hidden characters. An empty text gives the error `empty`.
pub(super) fn checked_text(text: &str, empty: &str) -> Result<String> {
    let text = clean_block(&strip_ansi(text));
    if text.is_empty() {
        return Err(DelegateError::InvalidFinding(empty.to_owned()));
    }
    if text.len() > FINDING_LIMIT {
        return Err(DelegateError::InvalidFinding(format!(
            "the text has more than {FINDING_LIMIT} bytes"
        )));
    }
    Ok(text)
}

fn add_findings(
    record: &mut ProposalRecord,
    session: &str,
    new: Vec<NewFinding>,
) -> Result<Vec<Finding>> {
    let review = record
        .review(session)
        .ok_or_else(|| DelegateError::UnknownReview(session.to_owned()))?;
    if review.state != ReviewState::Completed {
        return Err(DelegateError::ReviewNotComplete(session.to_owned()));
    }
    let commit = review.commit.clone();
    let known: BTreeSet<String> = record.beads.iter().map(|bead| bead.bead.clone()).collect();
    let mut out = Vec::new();
    for finding in new {
        if let Some(bead) = finding.bead.as_ref().filter(|bead| !known.contains(*bead)) {
            return Err(DelegateError::OutOfScope { bead: bead.clone() });
        }
        let text = checked_text(&finding.text, "a finding needs a text")?;
        let same = |old: &&Finding| {
            old.review == session
                && old.commit == commit
                && old.bead == finding.bead
                && old.text == text
        };
        if let Some(old) = record.findings.iter().find(same) {
            out.push(old.clone());
            continue;
        }
        let last = record.findings.iter().map(|old| old.id).max();
        let added = Finding {
            id: last.unwrap_or(0).saturating_add(1),
            review: session.to_owned(),
            commit: commit.clone(),
            bead: finding.bead,
            severity: finding.severity,
            text,
            state: FindingState::Open,
        };
        record.findings.push(added.clone());
        out.push(added);
    }
    Ok(out)
}

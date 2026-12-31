//! The proposal of a deliver run.
//!
//! A deliver run ([`RunMode::Deliver`](super::RunMode::Deliver)) takes the
//! verified beads of an implement run that ended, and makes one combined
//! revision with review and check evidence. This proposal is a set of
//! commits. It is not the proposal of a plan run
//! ([`Proposal`](super::Proposal)), which is a list of new beads.
//!
//! - [`integrate`](mod@integrate): the combined revision on the proposal branch.
//! - [`review`]: the reviews of the proposal and their findings.
//! - [`checks`]: the checks of the proposal in a sandboxed validation session.
//! - [`fix`]: the fixes of the workers.
//! - [`record`]: the proposal record and its store.
//! - [`verdict`]: the ready verdict. No I/O.
//! - [`facts`]: the present facts for the verdict.
//! - [`status`]: the state of the run with the next steps.
//! - [`summary`]: the text for the operator and for the pull request.
//! - [`publish`]: the push of the proposal branch and its pull request.

pub mod checks;
pub mod facts;
pub mod fix;
pub mod integrate;
pub(crate) mod public;
pub mod publish;
pub mod record;
pub mod review;
pub mod status;
pub mod summary;
pub mod verdict;

use chrono::{DateTime, Utc};

use crate::delegate::caller::StepCaller;
use crate::delegate::dispatch::handoff;
use crate::delegate::run::{RunMode, RunRecord, RunState, RunStore};
use crate::delegate::{DelegateError, Result};

pub use checks::{
    CheckEntry, CheckExit, CheckReport, CheckRequest, TreeState, ValidationHost, ValidationOutcome,
    ValidationReport, ValidationRequest, ValidationSession,
};
pub use facts::{ProposalDecision, ProposalFacts};
pub use fix::{FixReport, FixRequest, HoldAnswer, HoldFix};
pub use integrate::{
    Integration, IntegrationInput, IntegrationReport, integrate, prepare, verified_beads,
};
pub use publish::{
    PublishInput, PublishRemote, PublishReport, Published, Publisher, SummaryReport, authorize,
    publish_hooks, publish_remotes,
};
pub use record::{
    BaseRevision, BeadFix, CheckEvidence, CheckResult, Finding, FindingState, Hold, HoldKind,
    NewProposal, PROPOSAL_VERSION, PendingMove, ProposalBead, ProposalRecord, ProposalStore,
    Publication, PublishAuthority, PullRequestRef, ReviewEvidence, ReviewState, Severity,
    ValidationRun, proposal_branch,
};
pub use review::{
    DeliverHost, FINDING_LIMIT, FindingChange, NewFinding, ReviewOutcome, ReviewReport,
    ReviewRequest, ReviewSession, SessionResult,
};
pub use status::{DeliverPart, DeliverStatus, EvidenceKind, EvidenceSession};
pub use summary::{SUMMARY_FILE, Summary};
pub use verdict::{NotReadyReason, Verdict, VerdictInput, participants, verdict};

/// The step needs a deliver run that is not ended.
fn check_open(run: &RunRecord) -> Result<()> {
    let id = run.id.clone();
    if run.mode != RunMode::Deliver {
        return Err(DelegateError::NotDeliverRun { id });
    }
    match run.state {
        RunState::Active | RunState::Paused => Ok(()),
        RunState::HandedOff => Err(DelegateError::RunEnded { id }),
    }
}

/// The step needs a deliver run that is active.
fn check_active(run: &RunRecord) -> Result<()> {
    check_open(run)?;
    match run.state {
        RunState::Paused => Err(DelegateError::RunPaused { id: run.id.clone() }),
        RunState::Active | RunState::HandedOff => Ok(()),
    }
}

/// Ends the open deliver run `id` because the operator refused its proposal.
/// `reason` goes to the note of the run. All branches, worktrees, sessions
/// and records stay, and `bdm` does not close a pull request.
pub async fn reject(
    store: &RunStore,
    id: &str,
    reason: Option<&str>,
    now: DateTime<Utc>,
) -> Result<RunRecord> {
    check_open(&store.load_async(id).await?)?;
    let note = match reason {
        Some(reason) => format!("The operator rejected the proposal: {reason}"),
        None => "The operator rejected the proposal.".to_owned(),
    };
    // `Delegation::reject` checks that the caller is the operator.
    handoff(store, &StepCaller::Operator, id, Some(note), now).await
}

#[cfg(test)]
mod tests;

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
//! - [`summary`]: the text for the operator and for the pull request.
//! - [`publish`]: the push of the proposal branch and its pull request.

pub mod checks;
pub mod facts;
pub mod fix;
pub mod integrate;
mod public;
pub mod publish;
pub mod record;
pub mod review;
pub mod summary;
pub mod verdict;

use crate::delegate::run::{RunMode, RunRecord, RunState};
use crate::delegate::{DelegateError, Result};

pub use checks::{
    CheckEntry, CheckExit, CheckReport, CheckRequest, TreeState, ValidationHost, ValidationOutcome,
    ValidationReport, ValidationRequest, ValidationSession,
};
pub use facts::{ProposalDecision, ProposalFacts};
pub use fix::{FixReport, FixRequest};
pub use integrate::{Integration, IntegrationInput, IntegrationReport, integrate, prepare};
pub use publish::{PublishInput, PublishReport, Published, Publisher, SummaryReport, authorize};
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

#[cfg(test)]
mod tests;

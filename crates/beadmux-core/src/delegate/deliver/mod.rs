//! The proposal of a deliver run.
//!
//! A deliver run ([`RunMode::Deliver`](super::RunMode::Deliver)) takes the
//! verified beads of an implement run that ended, and makes one combined
//! revision with review and check evidence. This proposal is a set of
//! commits. It is not the proposal of a plan run
//! ([`Proposal`](super::Proposal)), which is a list of new beads.
//!
//! - [`integrate`](mod@integrate): the combined revision on the proposal branch.
//! - [`record`]: the proposal record and its store.
//! - [`verdict`]: the ready verdict. No I/O.

pub mod integrate;
pub mod record;
pub mod verdict;

pub use integrate::{Integration, IntegrationInput, IntegrationReport, integrate, prepare};
pub use record::{
    BaseRevision, CheckEvidence, CheckResult, Finding, FindingState, Hold, HoldKind, NewProposal,
    PROPOSAL_VERSION, PendingMove, ProposalBead, ProposalRecord, ProposalStore, Publication,
    PublishAuthority, PullRequestRef, ReviewEvidence, ReviewState, Severity, proposal_branch,
};
pub use verdict::{NotReadyReason, Verdict, VerdictInput, participants, verdict};

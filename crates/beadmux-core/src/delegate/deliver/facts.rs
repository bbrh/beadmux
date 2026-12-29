//! The facts of a proposal for the verdict and for the summary.

use std::collections::{BTreeMap, BTreeSet};

use beadmux_beads::BeadId;

use super::record::{FindingState, ProposalRecord, ProposalStore};
use super::verdict::{Verdict, VerdictInput, verdict};
use crate::config::CheckConfig;
use crate::decisions::{Backend, Record, State};
use crate::delegate::run::{RunRecord, RunStore};
use crate::delegate::{DelegateError, Result};
use crate::promoter::repo::Repo;
use crate::pull_request::Runner;

/// A decision of a proposal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProposalDecision {
    /// The id of the decision record.
    pub id: String,
    /// The question. It is untrusted. `None`: `bd` has no such record.
    pub title: Option<String>,
    /// The state of the record. `None`: `bd` has no such record.
    pub state: Option<State>,
    /// True when a finding waits for this decision
    /// ([`FindingState::Disputed`]).
    pub disputed: bool,
}

impl ProposalDecision {
    /// Returns true when the operator gave an answer. A record that is
    /// closed without an answer is not answered.
    pub fn is_answered(&self) -> bool {
        self.state == Some(State::Answered)
    }

    /// Returns true when the decision prevents a ready proposal. A question
    /// that was closed without an answer does not count any more after the
    /// coordinator gave its finding another answer.
    pub fn is_open(&self) -> bool {
        let settled = self.state == Some(State::Closed) && !self.disputed;
        !self.is_answered() && !settled
    }
}

/// The records of a deliver run and the facts of the present moment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProposalFacts {
    /// The deliver run.
    pub run: RunRecord,
    /// The source run.
    pub source: RunRecord,
    /// The proposal.
    pub proposal: ProposalRecord,
    /// The commit of the proposal branch in the repository. `None`: the
    /// branch does not exist.
    pub branch: Option<String>,
    /// The commit of the session branch of each bead, by bead id.
    pub branch_heads: BTreeMap<String, String>,
    /// The decisions of the proposal and of its disputed findings, and each
    /// open question that names the run (`bdm decisions ask --run`).
    pub decisions: Vec<ProposalDecision>,
}

impl ProposalFacts {
    /// Reads the records, the local branches and the decision records. It
    /// writes nothing and makes no remote call.
    pub async fn load<R: Runner, B: Backend>(
        runner: &R,
        runs: &RunStore,
        beads: &B,
        id: &str,
    ) -> Result<Self> {
        let run = runs.load_async(id).await?;
        let proposal = ProposalStore::new(runs).load_async(id).await?;
        let source = run
            .source_run
            .as_ref()
            .ok_or_else(|| DelegateError::NoSourceRun { id: id.to_owned() })?;
        let source = runs.load_async(source).await?;
        let repo = Repo {
            runner,
            root: &run.project_root,
        };
        let mut names = vec![proposal.branch.as_str()];
        names.extend(proposal.beads.iter().map(|bead| bead.branch.as_str()));
        let mut heads = repo.session_heads(&names).await?;
        let branch = heads.remove(&proposal.branch);
        let branch_heads = proposal
            .beads
            .iter()
            .filter_map(|bead| Some((bead.bead.clone(), heads.get(&bead.branch)?.clone())))
            .collect();
        let decisions = decisions(beads, &proposal).await?;
        Ok(Self {
            run,
            source,
            proposal,
            branch,
            branch_heads,
            decisions,
        })
    }

    /// The verdict of these facts. `checks` are the checks of the operator
    /// for the project
    /// ([`DelegateConfig::checks_for`](crate::config::DelegateConfig::checks_for)).
    pub fn verdict(&self, checks: &[CheckConfig]) -> Verdict {
        let answered: BTreeSet<String> = self
            .decisions
            .iter()
            .filter(|decision| decision.is_answered())
            .map(|decision| decision.id.clone())
            .collect();
        let mut proposal = self.proposal.clone();
        proposal.decisions = self
            .decisions
            .iter()
            .filter(|decision| decision.is_answered() || decision.is_open())
            .map(|decision| decision.id.clone())
            .collect();
        verdict(&VerdictInput {
            proposal: &proposal,
            run: &self.run,
            source: &self.source,
            branch_heads: &self.branch_heads,
            checks,
            answered_decisions: &answered,
        })
    }
}

async fn decisions<B: Backend>(
    beads: &B,
    proposal: &ProposalRecord,
) -> Result<Vec<ProposalDecision>> {
    let disputes: BTreeSet<&String> = proposal
        .findings
        .iter()
        .filter_map(|finding| match &finding.state {
            FindingState::Disputed { decision } => Some(decision),
            _ => None,
        })
        .collect();
    let all = beads.records().await?;
    let asked: Vec<String> = all
        .iter()
        .filter_map(Record::from_meta)
        .filter(|record| record.is_live() && record.data.run.as_ref() == Some(&proposal.run))
        .map(|record| record.id.0)
        .collect();
    let known = proposal.decisions.iter().chain(&asked);
    let ids: BTreeSet<&String> = known.chain(disputes.iter().copied()).collect();
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let wanted: Vec<BeadId> = ids.iter().map(|id| BeadId::new(id.as_str())).collect();
    let found = beads.beads(&wanted).await?;
    let records: Vec<Record> = found.iter().filter_map(Record::from_meta).collect();
    Ok(ids
        .into_iter()
        .map(|id| {
            let record = records.iter().find(|record| record.id.as_str() == id);
            ProposalDecision {
                id: id.clone(),
                title: record.map(|record| record.title.clone()),
                state: record.map(Record::state),
                disputed: disputes.contains(id),
            }
        })
        .collect())
}

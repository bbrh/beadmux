//! The ready verdict of a proposal.
//!
//! `bdm` computes the verdict from the records and from facts that it reads
//! itself. The record does not have a verdict, so no agent can set it. The
//! functions of this module do no I/O.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use super::record::{
    CheckEvidence, CheckResult, FindingState, HoldKind, ProposalRecord, ReviewEvidence, ReviewState,
};
use crate::config::CheckConfig;
use crate::delegate::run::{BeadState, RunRecord};

/// The inputs of [`verdict`].
#[derive(Debug, Clone, Copy)]
pub struct VerdictInput<'a> {
    /// The proposal record.
    pub proposal: &'a ProposalRecord,
    /// The record of the deliver run.
    pub run: &'a RunRecord,
    /// The record of the source run ([`RunRecord::source_run`]).
    pub source: &'a RunRecord,
    /// The present commit of the session branch of each bead, by bead id. A
    /// branch that does not exist has no entry.
    pub branch_heads: &'a BTreeMap<String, String>,
    /// The checks in the present configuration of the operator, also the
    /// optional checks.
    pub checks: &'a [CheckConfig],
    /// The ids of the decision records that have an answer. Each other
    /// decision of the proposal is open.
    pub answered_decisions: &'a BTreeSet<String>,
}

/// The result of [`verdict`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// The operator can take the proposal.
    Ready {
        /// The full commit id of the proposal.
        commit: String,
    },
    /// The proposal is not ready. The list has all reasons and is not
    /// empty.
    NotReady(Vec<NotReadyReason>),
}

impl Verdict {
    /// Returns true for a ready proposal.
    pub fn is_ready(&self) -> bool {
        matches!(self, Self::Ready { .. })
    }

    /// The reasons of a proposal that is not ready.
    pub fn reasons(&self) -> &[NotReadyReason] {
        match self {
            Self::Ready { .. } => &[],
            Self::NotReady(reasons) => reasons,
        }
    }
}

/// Why a proposal is not ready. A text in a reason can come from an agent:
/// an output must remove its control characters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotReadyReason {
    /// The proposal has no bead.
    NoBead,
    /// The present head does not have the verified commit of a bead.
    BeadNotIntegrated {
        /// The bead id.
        bead: String,
    },
    /// The session branch of a bead is not at the verified commit.
    BranchMoved {
        /// The bead id.
        bead: String,
        /// The verified commit.
        verified: String,
        /// The commit of the branch. `None`: the branch does not exist.
        found: Option<String>,
    },
    /// The worker of a bead got a fix, and no verify passed after it.
    FixNotVerified {
        /// The bead id.
        bead: String,
    },
    /// The last check of a bead failed, and the bead has no open fix. With
    /// an open fix, [`Self::FixNotVerified`] is the reason.
    BeadFailed {
        /// The bead id.
        bead: String,
    },
    /// A bead waits for the operator.
    BeadEscalated {
        /// The bead id.
        bead: String,
    },
    /// The operator took a bead over and did not verify it after that.
    BeadManual {
        /// The bead id.
        bead: String,
    },
    /// The proposal has a hold.
    Hold {
        /// The kind of the hold.
        kind: HoldKind,
        /// The problem.
        detail: String,
    },
    /// The proposal has no review.
    ReviewMissing,
    /// The last review examined another commit than the present head.
    ReviewStale {
        /// The review session.
        session: String,
        /// The commit of the review.
        commit: String,
    },
    /// The reviewer of the present head is a worker or a coordinator.
    ReviewNotIndependent {
        /// The review session.
        session: String,
    },
    /// The review of the present head is in progress.
    ReviewRunning {
        /// The review session.
        session: String,
    },
    /// The review of the present head failed.
    ReviewFailed {
        /// The review session.
        session: String,
        /// The cause.
        reason: String,
    },
    /// A finding is open.
    FindingOpen {
        /// The number of the finding.
        id: u32,
    },
    /// A finding is disputed. The coordinator must mark it fixed or
    /// dismissed after the decision.
    FindingDisputed {
        /// The number of the finding.
        id: u32,
        /// The id of the decision record.
        decision: String,
    },
    /// The configuration has no required check.
    NoRequiredCheck,
    /// A required check has no result.
    CheckMissing {
        /// The name of the check.
        name: String,
    },
    /// The last result of a required check is for another commit.
    CheckStale {
        /// The name of the check.
        name: String,
        /// The commit of the result.
        commit: String,
    },
    /// The present head has only results of another command of a required
    /// check: the operator changed the command.
    CheckCommandChanged {
        /// The name of the check.
        name: String,
    },
    /// A required check failed at the present head.
    CheckFailed {
        /// The name of the check.
        name: String,
        /// The cause.
        reason: String,
    },
    /// A required check could not run at the present head.
    CheckCouldNotRun {
        /// The name of the check.
        name: String,
        /// The cause.
        reason: String,
    },
    /// A decision of the operator is open.
    DecisionOpen {
        /// The id of the decision record.
        id: String,
    },
}

impl NotReadyReason {
    /// The short name in the JSON output.
    pub fn name(&self) -> &'static str {
        match self {
            Self::NoBead => "no_bead",
            Self::BeadNotIntegrated { .. } => "bead_not_integrated",
            Self::BranchMoved { .. } => "branch_moved",
            Self::FixNotVerified { .. } => "fix_not_verified",
            Self::BeadFailed { .. } => "bead_failed",
            Self::BeadEscalated { .. } => "bead_escalated",
            Self::BeadManual { .. } => "bead_manual",
            Self::Hold { .. } => "hold",
            Self::ReviewMissing => "review_missing",
            Self::ReviewStale { .. } => "review_stale",
            Self::ReviewNotIndependent { .. } => "review_not_independent",
            Self::ReviewRunning { .. } => "review_running",
            Self::ReviewFailed { .. } => "review_failed",
            Self::FindingOpen { .. } => "finding_open",
            Self::FindingDisputed { .. } => "finding_disputed",
            Self::NoRequiredCheck => "no_required_check",
            Self::CheckMissing { .. } => "check_missing",
            Self::CheckStale { .. } => "check_stale",
            Self::CheckCommandChanged { .. } => "check_command_changed",
            Self::CheckFailed { .. } => "check_failed",
            Self::CheckCouldNotRun { .. } => "check_could_not_run",
            Self::DecisionOpen { .. } => "decision_open",
        }
    }
}

impl fmt::Display for NotReadyReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoBead => write!(f, "the proposal has no bead"),
            Self::BeadNotIntegrated { bead } => {
                write!(
                    f,
                    "the verified commit of the bead {bead} is not integrated"
                )
            }
            Self::BranchMoved {
                bead,
                verified,
                found: Some(found),
            } => write!(
                f,
                "the session branch of the bead {bead} is at the commit {found}, not at the \
                 verified commit {verified}"
            ),
            Self::BranchMoved {
                bead, found: None, ..
            } => write!(f, "the session branch of the bead {bead} does not exist"),
            Self::FixNotVerified { bead } => {
                write!(f, "the fix of the bead {bead} is not verified")
            }
            Self::BeadFailed { bead } => write!(f, "the last check of the bead {bead} failed"),
            Self::BeadEscalated { bead } => write!(f, "the bead {bead} needs the operator"),
            Self::BeadManual { bead } => write!(
                f,
                "the operator took the bead {bead} over and did not verify it"
            ),
            Self::Hold { kind, detail } => write!(f, "hold ({}): {detail}", kind.as_str()),
            Self::ReviewMissing => write!(f, "the proposal has no review"),
            Self::ReviewStale { session, commit } => write!(
                f,
                "the review {session} is stale: it examined the commit {commit}"
            ),
            Self::ReviewNotIndependent { session } => write!(
                f,
                "the reviewer {session} is a worker or a coordinator of the work"
            ),
            Self::ReviewRunning { session } => write!(f, "the review {session} is not complete"),
            Self::ReviewFailed { session, reason } => {
                write!(f, "the review {session} failed: {reason}")
            }
            Self::FindingOpen { id } => write!(f, "the finding {id} is open"),
            Self::FindingDisputed { id, decision } => write!(
                f,
                "the finding {id} is disputed (decision {decision}) and is not fixed or dismissed"
            ),
            Self::NoRequiredCheck => write!(f, "the configuration has no required check"),
            Self::CheckMissing { name } => write!(f, "the required check {name} has no result"),
            Self::CheckStale { name, commit } => write!(
                f,
                "the result of the required check {name} is stale: it is for the commit {commit}"
            ),
            Self::CheckCommandChanged { name } => write!(
                f,
                "the required check {name} has no result of its present command"
            ),
            Self::CheckFailed { name, reason } => {
                write!(f, "the required check {name} failed: {reason}")
            }
            Self::CheckCouldNotRun { name, reason } => {
                write!(f, "the required check {name} could not run: {reason}")
            }
            Self::DecisionOpen { id } => write!(f, "the decision {id} is open"),
        }
    }
}

/// The sessions that did the work: the coordinators and all worker sessions
/// of `runs`. None of them can review the work.
pub fn participants<'a>(runs: &[&'a RunRecord]) -> BTreeSet<&'a str> {
    let mut sessions = BTreeSet::new();
    for run in runs {
        sessions.extend(run.coordinator_session.as_deref());
        for entry in run.beads.values() {
            sessions.extend(entry.session.as_deref());
            sessions.extend(entry.sessions.iter().map(String::as_str));
        }
    }
    sessions
}

/// Gives the verdict of a proposal: ready, or all reasons against it.
///
/// Only evidence for the present head counts. The last independent review
/// and the last result of each check decide. A finding of an old review
/// prevents ready until it is fixed or dismissed.
pub fn verdict(input: &VerdictInput<'_>) -> Verdict {
    let mut reasons = Vec::new();
    bead_reasons(input, &mut reasons);
    let proposal = input.proposal;
    reasons.extend(proposal.holds.iter().map(|hold| NotReadyReason::Hold {
        kind: hold.kind,
        detail: hold.detail.clone(),
    }));
    reasons.extend(review_reason(input));
    for finding in &proposal.findings {
        match &finding.state {
            FindingState::Open => reasons.push(NotReadyReason::FindingOpen { id: finding.id }),
            FindingState::Disputed { decision } => reasons.push(NotReadyReason::FindingDisputed {
                id: finding.id,
                decision: decision.clone(),
            }),
            FindingState::Fixed { .. } | FindingState::Dismissed { .. } => {}
        }
    }
    let required = || input.checks.iter().filter(|check| check.required);
    if required().next().is_none() {
        reasons.push(NotReadyReason::NoRequiredCheck);
    }
    reasons.extend(required().filter_map(|check| check_reason(proposal, check)));
    let disputes = proposal
        .findings
        .iter()
        .filter_map(|finding| match &finding.state {
            FindingState::Disputed { decision } => Some(decision),
            _ => None,
        });
    let decisions: BTreeSet<&String> = proposal.decisions.iter().chain(disputes).collect();
    reasons.extend(
        decisions
            .into_iter()
            .filter(|id| !input.answered_decisions.contains(*id))
            .map(|id| NotReadyReason::DecisionOpen { id: id.clone() }),
    );
    match &proposal.head {
        Some(commit) if reasons.is_empty() => Verdict::Ready {
            commit: commit.clone(),
        },
        _ => Verdict::NotReady(reasons),
    }
}

fn bead_reasons(input: &VerdictInput<'_>, reasons: &mut Vec<NotReadyReason>) {
    let proposal = input.proposal;
    // A bead of the scope that the proposal does not have.
    let absent = input
        .run
        .scope
        .beads
        .iter()
        .filter(|bead| proposal.bead(bead).is_none());
    reasons.extend(absent.map(|bead| NotReadyReason::BeadNotIntegrated { bead: bead.clone() }));
    if proposal.beads.is_empty() {
        reasons.push(NotReadyReason::NoBead);
    }
    for entry in &proposal.beads {
        // Without a head, nothing is integrated.
        if proposal.head.is_none() || entry.integrated.as_ref() != Some(&entry.verified) {
            reasons.push(NotReadyReason::BeadNotIntegrated {
                bead: entry.bead.clone(),
            });
        }
        let found = input.branch_heads.get(&entry.bead);
        if found != Some(&entry.verified) {
            reasons.push(NotReadyReason::BranchMoved {
                bead: entry.bead.clone(),
                verified: entry.verified.clone(),
                found: found.cloned(),
            });
        }
        let bead = entry.bead.clone();
        if entry.fix_open() {
            reasons.push(NotReadyReason::FixNotVerified { bead: bead.clone() });
        }
        // Each state has an arm, so that a new state cannot pass here.
        match input.run.beads.get(&bead).map(|entry| entry.state) {
            Some(BeadState::Escalated) => reasons.push(NotReadyReason::BeadEscalated { bead }),
            Some(BeadState::Manual) => reasons.push(NotReadyReason::BeadManual { bead }),
            Some(BeadState::Failed | BeadState::Running) if entry.fix_open() => {}
            Some(BeadState::Failed) => reasons.push(NotReadyReason::BeadFailed { bead }),
            // Only a fix gives this state, so the record has lost its fix.
            Some(BeadState::Running) => reasons.push(NotReadyReason::FixNotVerified { bead }),
            Some(BeadState::Verified) | None => {}
        }
    }
}

/// The last review of the present head whose session is not in `authors`.
/// This review decides.
pub(super) fn current_review<'a>(
    proposal: &'a ProposalRecord,
    authors: &BTreeSet<&str>,
) -> Option<&'a ReviewEvidence> {
    proposal.reviews.iter().rev().find(|review| {
        proposal.is_head(&review.commit) && !authors.contains(review.session.as_str())
    })
}

fn review_reason(input: &VerdictInput<'_>) -> Option<NotReadyReason> {
    let proposal = input.proposal;
    let Some(last) = proposal.reviews.last() else {
        return Some(NotReadyReason::ReviewMissing);
    };
    let current: Vec<&ReviewEvidence> = proposal
        .reviews
        .iter()
        .filter(|review| proposal.is_head(&review.commit))
        .collect();
    let Some(last_current) = current.last() else {
        return Some(NotReadyReason::ReviewStale {
            session: last.session.clone(),
            commit: last.commit.clone(),
        });
    };
    let authors = participants(&[input.source, input.run]);
    let Some(review) = current_review(proposal, &authors) else {
        return Some(NotReadyReason::ReviewNotIndependent {
            session: last_current.session.clone(),
        });
    };
    let session = review.session.clone();
    match &review.state {
        ReviewState::Completed => None,
        ReviewState::Running => Some(NotReadyReason::ReviewRunning { session }),
        ReviewState::Failed { reason } => Some(NotReadyReason::ReviewFailed {
            session,
            reason: reason.clone(),
        }),
    }
}

/// The last result of `check` at the present head with its present command.
/// This result decides.
pub(super) fn current_check<'a>(
    proposal: &'a ProposalRecord,
    check: &CheckConfig,
) -> Option<&'a CheckEvidence> {
    proposal.checks.iter().rev().find(|found| {
        found.name == check.name
            && found.command == check.command
            && proposal.is_head(&found.commit)
    })
}

/// Why the required check `required` prevents ready. Only a result of its
/// present command counts.
fn check_reason(proposal: &ProposalRecord, required: &CheckConfig) -> Option<NotReadyReason> {
    let results: Vec<&CheckEvidence> = proposal
        .checks
        .iter()
        .filter(|check| check.name == required.name)
        .collect();
    let name = required.name.clone();
    let Some(last) = results.last() else {
        return Some(NotReadyReason::CheckMissing { name });
    };
    if !results.iter().any(|check| proposal.is_head(&check.commit)) {
        return Some(NotReadyReason::CheckStale {
            name,
            commit: last.commit.clone(),
        });
    }
    let Some(check) = current_check(proposal, required) else {
        return Some(NotReadyReason::CheckCommandChanged { name });
    };
    match &check.result {
        CheckResult::Passed => None,
        CheckResult::Failed { reason } => Some(NotReadyReason::CheckFailed {
            name,
            reason: reason.clone(),
        }),
        CheckResult::CouldNotRun { reason } => Some(NotReadyReason::CheckCouldNotRun {
            name,
            reason: reason.clone(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use chrono::{DateTime, TimeZone, Utc};

    use super::super::record::{
        BaseRevision, BeadFix, Finding, Hold, PROPOSAL_VERSION, ProposalBead, Publication,
        Severity, proposal_branch,
    };
    use super::*;
    use crate::delegate::run::{
        BeadEntry, BeadState, RUN_VERSION, RunAgent, RunLimits, RunMode, RunScope, RunState,
    };

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 29, 10, 0, 0).unwrap()
    }

    fn oid(digit: char) -> String {
        digit.to_string().repeat(40)
    }

    /// All facts of a proposal, so a test can change each of them.
    struct World {
        proposal: ProposalRecord,
        run: RunRecord,
        source: RunRecord,
        branch_heads: BTreeMap<String, String>,
        checks: Vec<CheckConfig>,
        answered_decisions: BTreeSet<String>,
    }

    fn run(id: &str, mode: RunMode, coordinator: &str) -> RunRecord {
        RunRecord {
            version: RUN_VERSION,
            id: id.to_owned(),
            mode,
            source_run: None,
            state: RunState::Active,
            goal: "Deliver.".to_owned(),
            scope: RunScope {
                epic: None,
                beads: vec!["x.1".to_owned(), "x.2".to_owned()],
                excluded: Vec::new(),
            },
            limits: RunLimits {
                max_workers: 1,
                max_attempts: 2,
            },
            coordinator: RunAgent::default(),
            coordinator_session: Some(coordinator.to_owned()),
            coordinator_start: None,
            coordinator_intent: None,
            replaced: Vec::new(),
            worker: RunAgent::default(),
            claimant: "Operator".to_owned(),
            project_root: PathBuf::from("/repo"),
            created_at: now(),
            updated_at: now(),
            ended_at: None,
            note: None,
            beads: BTreeMap::new(),
            applied: BTreeMap::new(),
            decisions: Vec::new(),
            last_visit: None,
            routing: None,
        }
    }

    fn worker(sessions: &[&str]) -> BeadEntry {
        let mut entry = BeadEntry::new(BeadState::Verified, now());
        entry.sessions = sessions.iter().map(|name| (*name).to_owned()).collect();
        entry.session = entry.sessions.last().cloned();
        entry
    }

    fn review(session: &str, commit: char, state: ReviewState) -> ReviewEvidence {
        ReviewEvidence {
            session: session.to_owned(),
            agent: "claude".to_owned(),
            model: None,
            pull_request: None,
            base: oid('a'),
            commit: oid(commit),
            state,
            result: None,
            started_at: now(),
            ended_at: None,
        }
    }

    fn check(name: &str, commit: char, result: CheckResult) -> CheckEvidence {
        CheckEvidence {
            name: name.to_owned(),
            command: vec![name.to_owned()],
            required: true,
            commit: oid(commit),
            session: "bdm-check".to_owned(),
            sandbox: "bubblewrap".to_owned(),
            result,
            duration_ms: None,
            output: None,
            recorded_at: now(),
        }
    }

    /// A check of the configuration with the command of [`check`].
    fn configured(name: &str, required: bool) -> CheckConfig {
        CheckConfig {
            name: name.to_owned(),
            command: vec![name.to_owned()],
            required,
            timeout_secs: 60,
            project: None,
        }
    }

    fn finding(id: u32, commit: char, state: FindingState) -> Finding {
        Finding {
            id,
            review: "bdm-review".to_owned(),
            commit: oid(commit),
            bead: None,
            severity: Severity::Low,
            text: "A problem.".to_owned(),
            state,
        }
    }

    /// A ready proposal of two beads with the head `c`.
    fn ready() -> World {
        let bead = |id: &str, commit: char| ProposalBead {
            bead: id.to_owned(),
            session: None,
            branch: format!("bead/{id}"),
            verified: oid(commit),
            integrated: Some(oid(commit)),
            commits: vec![oid(commit)],
            fix: None,
        };
        let mut source = run("run-0000000a", RunMode::Implement, "bdm-root-a");
        source
            .beads
            .insert("x.1".to_owned(), worker(&["bdm-x_1", "bdm-x_1-2"]));
        let mut deliver = run("run-0000000b", RunMode::Deliver, "bdm-root-b");
        deliver.source_run = Some(source.id.clone());
        deliver
            .beads
            .insert("x.2".to_owned(), worker(&["bdm-x_2-fix"]));
        World {
            proposal: ProposalRecord {
                version: PROPOSAL_VERSION,
                run: deliver.id.clone(),
                base: BaseRevision {
                    branch: "main".to_owned(),
                    commit: oid('a'),
                    moved_to: Some(oid('b')),
                },
                branch: proposal_branch(&deliver.id),
                head: Some(oid('c')),
                pending: None,
                beads: vec![bead("x.1", '1'), bead("x.2", '2')],
                reviews: vec![review("bdm-review", 'c', ReviewState::Completed)],
                findings: Vec::new(),
                validations: Vec::new(),
                checks: vec![check("test", 'c', CheckResult::Passed)],
                holds: Vec::new(),
                decisions: vec!["d-1".to_owned()],
                authority: None,
                publication: Publication::default(),
                created_at: now(),
                updated_at: now(),
            },
            run: deliver,
            source,
            branch_heads: [("x.1", '1'), ("x.2", '2')]
                .map(|(id, commit)| (id.to_owned(), oid(commit)))
                .into(),
            checks: vec![configured("test", true)],
            answered_decisions: BTreeSet::from(["d-1".to_owned()]),
        }
    }

    impl World {
        fn verdict(&self) -> Verdict {
            verdict(&VerdictInput {
                proposal: &self.proposal,
                run: &self.run,
                source: &self.source,
                branch_heads: &self.branch_heads,
                checks: &self.checks,
                answered_decisions: &self.answered_decisions,
            })
        }
    }

    #[test]
    fn a_proposal_with_all_evidence_is_ready() {
        let verdict = ready().verdict();
        assert_eq!(verdict, Verdict::Ready { commit: oid('c') });
        assert!(verdict.is_ready() && verdict.reasons().is_empty());
    }

    type Change = fn(&mut World);

    #[test]
    fn facts_that_do_not_prevent_ready() {
        let table: [(&str, Change); 7] = [
            ("an optional check has no result", |w| {
                w.checks.push(configured("lint", false));
            }),
            ("an optional check failed", |w| {
                let result = CheckResult::Failed {
                    reason: "exit code 1".to_owned(),
                };
                w.proposal.checks.push(check("lint", 'c', result));
                w.checks.push(configured("lint", false));
            }),
            ("a later run of a check passed", |w| {
                let result = CheckResult::Failed {
                    reason: "exit code 1".to_owned(),
                };
                w.proposal.checks.insert(0, check("test", 'c', result));
            }),
            ("a review of an old head after the present one", |w| {
                let old = review("bdm-old", 'd', ReviewState::Running);
                w.proposal.reviews.push(old);
            }),
            ("a worker also gave a review", |w| {
                let own = review("bdm-x_1", 'c', ReviewState::Completed);
                w.proposal.reviews.push(own);
            }),
            ("a fixed finding", |w| {
                let state = FindingState::Fixed {
                    fix_review: "bdm-review".to_owned(),
                    fix_commit: oid('c'),
                };
                w.proposal.findings.push(finding(1, 'd', state));
            }),
            ("a dismissed finding", |w| {
                let state = FindingState::Dismissed {
                    reason: "Not a problem.".to_owned(),
                };
                w.proposal.findings.push(finding(1, 'c', state));
            }),
        ];
        for (name, change) in table {
            let mut world = ready();
            change(&mut world);
            assert!(world.verdict().is_ready(), "{name}: {:?}", world.verdict());
        }
    }

    #[test]
    fn each_problem_gives_its_reason() {
        let table: Vec<(&str, Change, &[&str])> = vec![
            (
                "a bead that is not integrated",
                |w| w.proposal.beads[0].integrated = None,
                &["bead_not_integrated"],
            ),
            (
                "a bead with a new verified commit",
                |w| {
                    w.proposal.beads[0].verified = oid('3');
                    w.branch_heads.insert("x.1".to_owned(), oid('3'));
                },
                &["bead_not_integrated"],
            ),
            (
                "a bead of the scope that the proposal does not have",
                |w| {
                    w.proposal.beads.pop();
                },
                &["bead_not_integrated"],
            ),
            (
                "no bead",
                |w| {
                    w.proposal.beads.clear();
                    w.run.scope.beads.clear();
                },
                &["no_bead"],
            ),
            (
                "a session branch that moved",
                |w| {
                    w.branch_heads.insert("x.2".to_owned(), oid('3'));
                },
                &["branch_moved"],
            ),
            (
                "a session branch that does not exist",
                |w| {
                    w.branch_heads.remove("x.2");
                },
                &["branch_moved"],
            ),
            (
                "a failed check of a bead without a fix",
                |w| w.run.beads.get_mut("x.2").unwrap().state = BeadState::Failed,
                &["bead_failed"],
            ),
            (
                "a failed check of a fix",
                |w| {
                    w.run.beads.get_mut("x.2").unwrap().state = BeadState::Failed;
                    w.proposal.beads[1].fix = Some(BeadFix {
                        findings: vec![1],
                        checks: Vec::new(),
                        decision: None,
                        old_result: None,
                        sent_at: now(),
                        verified: false,
                    });
                },
                &["fix_not_verified"],
            ),
            (
                "a worker with a fix that the proposal does not have",
                |w| w.run.beads.get_mut("x.2").unwrap().state = BeadState::Running,
                &["fix_not_verified"],
            ),
            (
                "a bead that needs the operator",
                |w| w.run.beads.get_mut("x.2").unwrap().state = BeadState::Escalated,
                &["bead_escalated"],
            ),
            (
                "a bead that the operator took over",
                |w| w.run.beads.get_mut("x.2").unwrap().state = BeadState::Manual,
                &["bead_manual"],
            ),
            (
                "a fix without a verify",
                |w| {
                    w.proposal.beads[0].fix = Some(BeadFix {
                        findings: vec![1],
                        checks: Vec::new(),
                        decision: None,
                        old_result: None,
                        sent_at: now(),
                        verified: false,
                    });
                },
                &["fix_not_verified"],
            ),
            (
                "a hold",
                |w| {
                    w.proposal.holds.push(Hold {
                        kind: HoldKind::Conflict,
                        beads: Vec::new(),
                        files: Vec::new(),
                        commit: None,
                        detail: "a.rs".to_owned(),
                        created_at: now(),
                    });
                },
                &["hold"],
            ),
            (
                "no review",
                |w| w.proposal.reviews.clear(),
                &["review_missing"],
            ),
            (
                "a stale review",
                |w| w.proposal.reviews[0].commit = oid('d'),
                &["review_stale"],
            ),
            (
                "a short commit id is not evidence",
                |w| w.proposal.reviews[0].commit.truncate(12),
                &["review_stale"],
            ),
            (
                "a worker of the source run as the reviewer",
                |w| w.proposal.reviews[0].session = "bdm-x_1".to_owned(),
                &["review_not_independent"],
            ),
            (
                "a worker of the deliver run as the reviewer",
                |w| w.proposal.reviews[0].session = "bdm-x_2-fix".to_owned(),
                &["review_not_independent"],
            ),
            (
                "the source coordinator as the reviewer",
                |w| w.proposal.reviews[0].session = "bdm-root-a".to_owned(),
                &["review_not_independent"],
            ),
            (
                "the coordinator as the reviewer",
                |w| w.proposal.reviews[0].session = "bdm-root-b".to_owned(),
                &["review_not_independent"],
            ),
            (
                "a review in progress",
                |w| w.proposal.reviews[0].state = ReviewState::Running,
                &["review_running"],
            ),
            (
                "a review that failed after a complete one",
                |w| {
                    let state = ReviewState::Failed {
                        reason: "no result".to_owned(),
                    };
                    w.proposal.reviews.push(review("bdm-r2", 'c', state));
                },
                &["review_failed"],
            ),
            (
                "an open finding",
                |w| {
                    let open = finding(1, 'c', FindingState::Open);
                    w.proposal.findings.push(open);
                },
                &["finding_open"],
            ),
            (
                "an open finding of an old review",
                |w| {
                    let open = finding(1, 'd', FindingState::Open);
                    w.proposal.findings.push(open);
                },
                &["finding_open"],
            ),
            (
                "a disputed finding without an answer",
                |w| {
                    let decision = "d-2".to_owned();
                    let state = FindingState::Disputed { decision };
                    w.proposal.findings.push(finding(1, 'c', state));
                },
                &["finding_disputed", "decision_open"],
            ),
            (
                "a disputed finding with an answer",
                |w| {
                    let decision = "d-1".to_owned();
                    let state = FindingState::Disputed { decision };
                    w.proposal.findings.push(finding(1, 'c', state));
                },
                &["finding_disputed"],
            ),
            (
                "no required check",
                |w| w.checks.clear(),
                &["no_required_check"],
            ),
            (
                "only an optional check",
                |w| w.checks[0].required = false,
                &["no_required_check"],
            ),
            (
                "a check with another command than its result",
                |w| w.checks[0].command.push("--all".to_owned()),
                &["check_command_changed"],
            ),
            (
                "a required check without a result",
                |w| w.checks.push(configured("lint", true)),
                &["check_missing"],
            ),
            (
                "a stale check",
                |w| w.proposal.checks[0].commit = oid('d'),
                &["check_stale"],
            ),
            (
                "a failed check",
                |w| {
                    w.proposal.checks[0].result = CheckResult::Failed {
                        reason: "exit code 1".to_owned(),
                    };
                },
                &["check_failed"],
            ),
            (
                "a check that could not run",
                |w| {
                    w.proposal.checks[0].result = CheckResult::CouldNotRun {
                        reason: "no program".to_owned(),
                    };
                },
                &["check_could_not_run"],
            ),
            (
                "an open decision",
                |w| w.answered_decisions.clear(),
                &["decision_open"],
            ),
            (
                "no head",
                |w| w.proposal.head = None,
                &[
                    "bead_not_integrated",
                    "bead_not_integrated",
                    "review_stale",
                    "check_stale",
                ],
            ),
        ];
        for (name, change, expected) in table {
            let mut world = ready();
            change(&mut world);
            let verdict = world.verdict();
            assert!(!verdict.is_ready(), "{name}");
            let names: Vec<&str> = verdict.reasons().iter().map(NotReadyReason::name).collect();
            assert_eq!(names, expected, "{name}");
        }
    }

    #[test]
    fn all_reasons_show_together() {
        let mut world = ready();
        world.proposal.beads[0].integrated = None;
        world.branch_heads.insert("x.2".to_owned(), oid('3'));
        world.proposal.holds.push(Hold {
            kind: HoldKind::UnexpectedFile,
            beads: vec!["x.2".to_owned()],
            files: vec!["b.rs".to_owned()],
            commit: None,
            detail: "x.2 changed b.rs".to_owned(),
            created_at: now(),
        });
        world.proposal.reviews.clear();
        world
            .proposal
            .findings
            .push(finding(4, 'd', FindingState::Open));
        world.proposal.checks[0].result = CheckResult::Failed {
            reason: "exit code 1".to_owned(),
        };
        world.checks.push(configured("lint", true));
        world.answered_decisions.clear();
        let texts: Vec<String> = world
            .verdict()
            .reasons()
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(
            texts,
            [
                "the verified commit of the bead x.1 is not integrated".to_owned(),
                format!(
                    "the session branch of the bead x.2 is at the commit {}, not at the verified \
                     commit {}",
                    oid('3'),
                    oid('2')
                ),
                "hold (unexpected_file): x.2 changed b.rs".to_owned(),
                "the proposal has no review".to_owned(),
                "the finding 4 is open".to_owned(),
                "the required check test failed: exit code 1".to_owned(),
                "the required check lint has no result".to_owned(),
                "the decision d-1 is open".to_owned(),
            ]
        );
    }

    #[test]
    fn a_new_head_makes_the_evidence_stale_and_deletes_nothing() {
        let mut world = ready();
        let before = world.proposal.clone();
        world.proposal.head = Some(oid('d'));
        assert_eq!(
            world.verdict(),
            Verdict::NotReady(vec![
                NotReadyReason::ReviewStale {
                    session: "bdm-review".to_owned(),
                    commit: oid('c'),
                },
                NotReadyReason::CheckStale {
                    name: "test".to_owned(),
                    commit: oid('c'),
                },
            ])
        );
        assert_eq!(world.proposal.reviews, before.reviews);
        assert_eq!(world.proposal.checks, before.checks);
        // New evidence for the new head makes the proposal ready again.
        let again = review("bdm-review-2", 'd', ReviewState::Completed);
        world.proposal.reviews.push(again);
        let passed = check("test", 'd', CheckResult::Passed);
        world.proposal.checks.push(passed);
        assert_eq!(world.verdict(), Verdict::Ready { commit: oid('d') });
    }
}

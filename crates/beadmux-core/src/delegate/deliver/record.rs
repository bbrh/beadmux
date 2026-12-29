//! The proposal record of a deliver run and its store.
//!
//! The record is the file `deliver.json` in the run directory, next to
//! `run.json`. It is in the data directory of `bdm`, not in the project, so
//! a checkout cannot change it. The store has the lock and rename rules of
//! [`RunStore`]: each write takes an exclusive lock on `deliver.lock`,
//! reads the file, changes the record, writes a temporary file and renames
//! it. A step with more than one write also holds
//! [`RunStore::lock_steps`].
//!
//! Each piece of evidence names one full commit id. The record keeps old
//! evidence. Evidence for a commit that is not the present head is stale,
//! and the verdict does not count it.

use std::path::PathBuf;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::config::CheckConfig;
use crate::delegate::run::{
    RunMode, RunRecord, RunStore, lock, off_thread, read_record, write_record,
};
use crate::delegate::{DelegateError, Result};

/// The version of the proposal record that this program writes.
pub const PROPOSAL_VERSION: u32 = 1;

const RECORD_FILE: &str = "deliver.json";
const RECORD_LOCK: &str = "deliver.lock";
/// The proposal branches are not below `bead/`, because an agent in a
/// sandbox can write the branches there.
const BRANCH_PREFIX: &str = "bdm-deliver/";

/// The name of the proposal branch of the run `run`.
pub fn proposal_branch(run: &str) -> String {
    format!("{BRANCH_PREFIX}{run}")
}

/// The base of a proposal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BaseRevision {
    /// The name of the base branch.
    pub branch: String,
    /// The full commit id of the base branch at the start of the run.
    pub commit: String,
    /// The commit of the base branch when it is not at `commit` any more.
    /// This is a risk for the operator, not a hold.
    #[serde(default)]
    pub moved_to: Option<String>,
}

/// One bead of a proposal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposalBead {
    /// The bead id.
    pub bead: String,
    /// The worker session of the bead. A finding goes to this session.
    #[serde(default)]
    pub session: Option<String>,
    /// The session branch of the bead.
    pub branch: String,
    /// The full commit id of the session branch at the last verify.
    pub verified: String,
    /// The verified commit that the present head contains. `None`: the bead
    /// is not integrated.
    #[serde(default)]
    pub integrated: Option<String>,
    /// The commits of the bead in the proposal, the oldest first. A commit
    /// that more than one bead has is in one list only.
    #[serde(default)]
    pub commits: Vec<String>,
    /// The last fix that the worker got in this run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fix: Option<BeadFix>,
}

impl ProposalBead {
    /// Returns true when the worker got a fix and no verify passed after it.
    /// Then `verified` is the commit of before the fix.
    pub fn fix_open(&self) -> bool {
        self.fix.as_ref().is_some_and(|fix| !fix.verified)
    }
}

/// A fix that the worker of a bead got.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BeadFix {
    /// The numbers of the findings in the prompt.
    #[serde(default)]
    pub findings: Vec<u32>,
    /// The names of the checks in the prompt.
    #[serde(default)]
    pub checks: Vec<String>,
    /// The decision record about the hold in the prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<String>,
    /// The time of the last change of the result file before the prompt. A
    /// result file with this time is not the result of the fix. `None`: the
    /// session had no result file.
    #[serde(default)]
    pub old_result: Option<DateTime<Utc>>,
    /// The time of the prompt.
    pub sent_at: DateTime<Utc>,
    /// True after a verify that passed.
    #[serde(default)]
    pub verified: bool,
}

/// The state of a review.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ReviewState {
    /// The review session has no accepted result.
    Running,
    /// The review session ended its work and gave a result.
    Completed,
    /// The review gave no usable result.
    Failed {
        /// The cause.
        reason: String,
    },
}

/// One review of the proposal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewEvidence {
    /// The session of the reviewer.
    pub session: String,
    /// The agent definition of the reviewer.
    pub agent: String,
    /// The model of the reviewer, when `bdm` knows it.
    #[serde(default)]
    pub model: Option<String>,
    /// The number of the pull request, for a review of a pull request.
    #[serde(default)]
    pub pull_request: Option<u64>,
    /// The full commit id of the base: the start of the reviewed range.
    pub base: String,
    /// The full commit id that the reviewer examined.
    pub commit: String,
    /// The state of the review.
    #[serde(flatten)]
    pub state: ReviewState,
    /// The result file. Its text is untrusted.
    #[serde(default)]
    pub result: Option<PathBuf>,
    /// The time of the start.
    pub started_at: DateTime<Utc>,
    /// The time when the review was completed or failed.
    #[serde(default)]
    pub ended_at: Option<DateTime<Utc>>,
}

/// How important a finding is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    /// A small problem.
    Low,
    /// A problem that has an effect on some uses.
    Medium,
    /// A problem that breaks the change.
    High,
}

impl Severity {
    /// The name in the record and in the output.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }
}

/// What the coordinator did with a finding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum FindingState {
    /// No answer to the finding.
    Open,
    /// A completed review of a later head confirms the fix.
    Fixed {
        /// The session of the later review.
        fix_review: String,
        /// The full commit id of the later review.
        fix_commit: String,
    },
    /// The finding needs no change.
    Dismissed {
        /// The reason. The summary shows it.
        reason: String,
    },
    /// The operator must decide. After the decision, the coordinator marks
    /// the finding fixed or dismissed.
    Disputed {
        /// The id of the decision record.
        decision: String,
    },
}

impl FindingState {
    /// The name in the record and in the output.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Fixed { .. } => "fixed",
            Self::Dismissed { .. } => "dismissed",
            Self::Disputed { .. } => "disputed",
        }
    }
}

/// One finding of a review.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finding {
    /// The number of the finding in the proposal.
    pub id: u32,
    /// The session of the review that has the finding.
    pub review: String,
    /// The full commit id of that review.
    pub commit: String,
    /// The bead of the finding. `None`: the finding is about the
    /// combination.
    #[serde(default)]
    pub bead: Option<String>,
    /// How important the finding is.
    pub severity: Severity,
    /// The text. It is untrusted.
    pub text: String,
    /// What the coordinator did with the finding.
    #[serde(flatten)]
    pub state: FindingState,
}

/// The result of one check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum CheckResult {
    /// The command ended with the exit code 0.
    Passed,
    /// The command ran and did not pass.
    Failed {
        /// The cause, for example the exit code.
        reason: String,
    },
    /// The command did not run to its end, for example because of a missing
    /// program, a time limit or the sandbox.
    CouldNotRun {
        /// The cause.
        reason: String,
    },
}

/// One validation session of the proposal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidationRun {
    /// The validation session.
    pub session: String,
    /// The agent definition of the session.
    pub agent: String,
    /// The sandbox of the session.
    pub sandbox: String,
    /// The full commit id that the session checks.
    pub commit: String,
    /// The checks of the operator at the start. The session cannot change
    /// this copy.
    pub checks: Vec<CheckConfig>,
    /// The time of the start.
    pub started_at: DateTime<Utc>,
    /// The time when the results went into the record. `None`: the record
    /// has no results of this session.
    #[serde(default)]
    pub ended_at: Option<DateTime<Utc>>,
}

/// One run of one check. A sandboxed session reports the result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckEvidence {
    /// The name of the check in the configuration.
    pub name: String,
    /// The command as argv elements.
    pub command: Vec<String>,
    /// True when the check was required at the time of the run. The verdict
    /// uses the present configuration, not this value.
    pub required: bool,
    /// The full commit id that the check ran on.
    pub commit: String,
    /// The validation session.
    pub session: String,
    /// The sandbox of the validation session.
    pub sandbox: String,
    /// The result.
    #[serde(flatten)]
    pub result: CheckResult,
    /// The run time in milliseconds, when the command ran.
    #[serde(default)]
    pub duration_ms: Option<u64>,
    /// The end of the output. It is untrusted.
    #[serde(default)]
    pub output: Option<String>,
    /// The time of the record.
    pub recorded_at: DateTime<Utc>,
}

/// The kind of a hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HoldKind {
    /// Two changes do not merge.
    Conflict,
    /// No bead of the scope made a commit.
    UnknownCommit,
    /// A bead changed a file outside its expected paths.
    UnexpectedFile,
    /// A session branch moved after the verify.
    BranchMoved,
    /// A verified commit does not exist.
    MissingCommit,
    /// Somebody closed the pull request of the proposal.
    PullRequestClosed,
}

impl HoldKind {
    /// The name in the record and in the output.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Conflict => "conflict",
            Self::UnknownCommit => "unknown_commit",
            Self::UnexpectedFile => "unexpected_file",
            Self::BranchMoved => "branch_moved",
            Self::MissingCommit => "missing_commit",
            Self::PullRequestClosed => "pull_request_closed",
        }
    }
}

/// A problem that stops the proposal until a step removes the hold.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hold {
    /// The kind of the problem.
    pub kind: HoldKind,
    /// The beads of the problem.
    #[serde(default)]
    pub beads: Vec<String>,
    /// The files of the problem.
    #[serde(default)]
    pub files: Vec<String>,
    /// The commit of the problem.
    #[serde(default)]
    pub commit: Option<String>,
    /// The problem as text for the operator.
    pub detail: String,
    /// The time of the hold.
    pub created_at: DateTime<Utc>,
}

/// The permission of the operator to publish the proposal. It also covers
/// the later commits of the same proposal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublishAuthority {
    /// The name of the remote.
    pub remote: String,
    /// The URL of the remote at the start of the run.
    pub url: String,
    /// The target branch of the pull request. `bdm` never pushes to it.
    pub target: String,
}

/// The pull request of a proposal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestRef {
    /// The number.
    pub number: u64,
    /// The web address.
    pub url: String,
}

/// The steps of the publishing that are done. A retry continues after them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Publication {
    /// The commit that the remote proposal branch has.
    #[serde(default)]
    pub pushed: Option<String>,
    /// The pull request.
    #[serde(default)]
    pub pull_request: Option<PullRequestRef>,
    /// The commit that the text of the pull request describes.
    #[serde(default)]
    pub described: Option<String>,
    /// The beads that have the comment with the pull request.
    #[serde(default)]
    pub commented: Vec<String>,
    /// The error of the last try. `None` after a try that worked.
    #[serde(default)]
    pub error: Option<String>,
}

/// A move of the proposal branch that a step started. The record gets it
/// before the branch moves, so a step that stops between the two writes
/// loses nothing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingMove {
    /// The full commit id that the branch gets.
    pub head: String,
    /// The beads as they are after the move.
    pub beads: Vec<ProposalBead>,
}

/// The proposal record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposalRecord {
    /// The version of the record ([`PROPOSAL_VERSION`]).
    pub version: u32,
    /// The id of the deliver run.
    pub run: String,
    /// The base of the proposal.
    pub base: BaseRevision,
    /// The name of the proposal branch.
    pub branch: String,
    /// The full commit id of the proposal branch. `None` before the first
    /// integration.
    #[serde(default)]
    pub head: Option<String>,
    /// The move of the proposal branch that is not complete.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending: Option<PendingMove>,
    /// The beads, in the order of their integration.
    pub beads: Vec<ProposalBead>,
    /// All reviews, the oldest first.
    #[serde(default)]
    pub reviews: Vec<ReviewEvidence>,
    /// The findings of all reviews.
    #[serde(default)]
    pub findings: Vec<Finding>,
    /// All validation sessions, the oldest first.
    #[serde(default)]
    pub validations: Vec<ValidationRun>,
    /// The results of all check runs, the oldest first.
    #[serde(default)]
    pub checks: Vec<CheckEvidence>,
    /// The present holds.
    #[serde(default)]
    pub holds: Vec<Hold>,
    /// The ids of the decision records of the run.
    #[serde(default)]
    pub decisions: Vec<String>,
    /// The publishing authorization. `None`: the run is local only.
    #[serde(default)]
    pub authority: Option<PublishAuthority>,
    /// The state of the publishing.
    #[serde(default)]
    pub publication: Publication,
    /// The time of the start.
    pub created_at: DateTime<Utc>,
    /// The time of the last change.
    pub updated_at: DateTime<Utc>,
}

impl ProposalRecord {
    /// Returns true when `commit` is the present head. Evidence for another
    /// commit is stale.
    pub fn is_head(&self, commit: &str) -> bool {
        self.head.as_deref() == Some(commit)
    }

    /// The entry of the bead `bead`.
    pub fn bead(&self, bead: &str) -> Option<&ProposalBead> {
        self.beads.iter().find(|entry| entry.bead == bead)
    }

    /// The last review of the session `session`.
    pub fn review(&self, session: &str) -> Option<&ReviewEvidence> {
        let mut reviews = self.reviews.iter().rev();
        reviews.find(|review| review.session == session)
    }

    /// The last validation of the session `session`.
    pub fn validation(&self, session: &str) -> Option<&ValidationRun> {
        let mut validations = self.validations.iter().rev();
        validations.find(|validation| validation.session == session)
    }

    /// The finding with the number `id`.
    pub fn finding(&self, id: u32) -> Option<&Finding> {
        self.findings.iter().find(|finding| finding.id == id)
    }
}

/// The inputs of a new proposal record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewProposal {
    /// The base of the proposal.
    pub base: BaseRevision,
    /// The beads, in the order of their integration.
    pub beads: Vec<ProposalBead>,
    /// The publishing authorization of the operator.
    pub authority: Option<PublishAuthority>,
}

/// The proposal records of one workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProposalStore {
    runs: RunStore,
}

impl ProposalStore {
    /// The proposal store of the runs of `runs`.
    pub fn new(runs: &RunStore) -> Self {
        Self { runs: runs.clone() }
    }

    /// The record file of the run `id`.
    pub fn record_file(&self, id: &str) -> Result<PathBuf> {
        Ok(self.runs.run_dir(id)?.join(RECORD_FILE))
    }

    /// Makes the proposal record of the deliver run `run`. A run has one
    /// proposal: a second one gives [`DelegateError::ProposalExists`].
    pub fn create(
        &self,
        run: &RunRecord,
        new: NewProposal,
        now: DateTime<Utc>,
    ) -> Result<ProposalRecord> {
        if run.mode != RunMode::Deliver {
            return Err(DelegateError::NotDeliverRun { id: run.id.clone() });
        }
        let path = self.record_file(&run.id)?;
        let _lock = lock(&path.with_file_name(RECORD_LOCK))?;
        if path.exists() {
            return Err(DelegateError::ProposalExists { id: run.id.clone() });
        }
        let record = ProposalRecord {
            version: PROPOSAL_VERSION,
            run: run.id.clone(),
            base: new.base,
            branch: proposal_branch(&run.id),
            head: None,
            pending: None,
            beads: new.beads,
            reviews: Vec::new(),
            findings: Vec::new(),
            validations: Vec::new(),
            checks: Vec::new(),
            holds: Vec::new(),
            decisions: Vec::new(),
            authority: new.authority,
            publication: Publication::default(),
            created_at: now,
            updated_at: now,
        };
        write_record(&path, &record)?;
        Ok(record)
    }

    /// Reads the proposal record of the run `id`. A run without a record
    /// gives [`DelegateError::NoProposal`].
    pub fn load(&self, id: &str) -> Result<ProposalRecord> {
        let path = self.record_file(id)?;
        let Some(record) = read_record::<ProposalRecord>(&path)? else {
            return Err(DelegateError::NoProposal { id: id.to_owned() });
        };
        if record.version > PROPOSAL_VERSION {
            return Err(DelegateError::UnsupportedVersion {
                path,
                found: record.version,
                supported: PROPOSAL_VERSION,
            });
        }
        Ok(record)
    }

    /// Changes the proposal record of the run `id` under an exclusive file
    /// lock, with the rules of [`RunStore::update`].
    pub fn update<T>(
        &self,
        id: &str,
        now: DateTime<Utc>,
        change: impl FnOnce(&mut ProposalRecord) -> Result<T>,
    ) -> Result<T> {
        let path = self.record_file(id)?;
        let _lock = lock(&path.with_file_name(RECORD_LOCK))?;
        let before = self.load(id)?;
        let mut record = before.clone();
        let value = change(&mut record)?;
        if record != before {
            record.updated_at = now;
            write_record(&path, &record)?;
        }
        Ok(value)
    }

    /// [`ProposalStore::create`] on a blocking thread.
    pub async fn create_async(
        &self,
        run: &RunRecord,
        new: NewProposal,
        now: DateTime<Utc>,
    ) -> Result<ProposalRecord> {
        let (store, run) = (self.clone(), run.clone());
        off_thread(move || store.create(&run, new, now)).await
    }

    /// [`ProposalStore::load`] on a blocking thread.
    pub async fn load_async(&self, id: &str) -> Result<ProposalRecord> {
        let (store, id) = (self.clone(), id.to_owned());
        off_thread(move || store.load(&id)).await
    }

    /// [`ProposalStore::update`] on a blocking thread.
    pub async fn update_async<T, F>(&self, id: &str, now: DateTime<Utc>, change: F) -> Result<T>
    where
        F: FnOnce(&mut ProposalRecord) -> Result<T> + Send + 'static,
        T: Send + 'static,
    {
        let (store, id) = (self.clone(), id.to_owned());
        off_thread(move || store.update(&id, now, change)).await
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use chrono::TimeZone;

    use super::*;
    use crate::delegate::run::{NewRun, RunAgent, RunLimits, RunScope};

    fn at(minute: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 29, 10, minute, 0).unwrap()
    }

    fn oid(digit: char) -> String {
        digit.to_string().repeat(40)
    }

    fn world(mode: RunMode) -> (tempfile::TempDir, RunRecord, ProposalStore) {
        let dir = tempfile::tempdir().unwrap();
        let runs = RunStore::new(dir.path().join("runs"));
        let new = NewRun {
            mode,
            source_run: Some("run-0123abcd".to_owned()),
            goal: "Deliver the epic.".to_owned(),
            scope: RunScope {
                epic: None,
                beads: vec!["x.1".to_owned()],
            },
            limits: RunLimits {
                max_workers: 1,
                max_attempts: 2,
            },
            coordinator: RunAgent::default(),
            worker: RunAgent::default(),
            claimant: "Operator".to_owned(),
            project_root: PathBuf::from("/repo"),
        };
        let run = runs.create(new, at(0)).unwrap();
        let store = ProposalStore::new(&runs);
        (dir, run, store)
    }

    fn new_proposal() -> NewProposal {
        NewProposal {
            base: BaseRevision {
                branch: "main".to_owned(),
                commit: oid('a'),
                moved_to: None,
            },
            beads: vec![ProposalBead {
                bead: "x.1".to_owned(),
                session: Some("bdm-x_1".to_owned()),
                branch: "bead/x.1".to_owned(),
                verified: oid('1'),
                integrated: None,
                commits: Vec::new(),
                fix: None,
            }],
            authority: Some(PublishAuthority {
                remote: "origin".to_owned(),
                url: "/srv/repo.git".to_owned(),
                target: "main".to_owned(),
            }),
        }
    }

    fn check(name: &str, result: CheckResult) -> CheckEvidence {
        CheckEvidence {
            name: name.to_owned(),
            command: vec!["cargo".to_owned(), "test".to_owned()],
            required: true,
            commit: oid('c'),
            session: "bdm-check".to_owned(),
            sandbox: "bubblewrap".to_owned(),
            result,
            duration_ms: Some(12),
            output: Some("ok".to_owned()),
            recorded_at: at(3),
        }
    }

    fn finding(id: u32, state: FindingState) -> Finding {
        Finding {
            id,
            review: "bdm-review".to_owned(),
            commit: oid('c'),
            bead: Some("x.1".to_owned()),
            severity: Severity::High,
            text: "A problem.".to_owned(),
            state,
        }
    }

    #[test]
    fn a_full_record_goes_to_the_file_and_comes_back() {
        let (_dir, run, store) = world(RunMode::Deliver);
        assert!(matches!(
            store.load(&run.id),
            Err(DelegateError::NoProposal { id }) if id == run.id
        ));
        let made = store.create(&run, new_proposal(), at(1)).unwrap();
        assert_eq!(made.branch, format!("bdm-deliver/{}", run.id));
        assert_eq!(made.head, None);
        assert_eq!(store.load(&run.id).unwrap(), made);

        let reason = || "exit code 1".to_owned();
        let review = |state: ReviewState| ReviewEvidence {
            session: "bdm-review".to_owned(),
            agent: "claude".to_owned(),
            model: Some("m".to_owned()),
            pull_request: Some(7),
            base: oid('a'),
            commit: oid('c'),
            state,
            result: Some(PathBuf::from("/data/result.md")),
            started_at: at(2),
            ended_at: Some(at(3)),
        };
        let expected = store
            .update(&run.id, at(4), |record| {
                record.head = Some(oid('c'));
                record.pending = Some(PendingMove {
                    head: oid('d'),
                    beads: record.beads.clone(),
                });
                record.base.moved_to = Some(oid('b'));
                record.beads[0].integrated = Some(oid('1'));
                record.beads[0].commits = vec![oid('1')];
                record.beads[0].fix = Some(BeadFix {
                    findings: vec![1],
                    checks: vec!["test".to_owned()],
                    decision: Some("d-2".to_owned()),
                    old_result: Some(at(1)),
                    sent_at: at(3),
                    verified: false,
                });
                record.reviews = vec![
                    review(ReviewState::Running),
                    review(ReviewState::Failed { reason: reason() }),
                    review(ReviewState::Completed),
                ];
                record.findings = vec![
                    finding(1, FindingState::Open),
                    finding(
                        2,
                        FindingState::Fixed {
                            fix_review: "bdm-review-2".to_owned(),
                            fix_commit: oid('d'),
                        },
                    ),
                    finding(3, FindingState::Dismissed { reason: reason() }),
                    finding(
                        4,
                        FindingState::Disputed {
                            decision: "x-d1".to_owned(),
                        },
                    ),
                ];
                record.checks = vec![
                    check("test", CheckResult::Passed),
                    check("lint", CheckResult::Failed { reason: reason() }),
                    check("e2e", CheckResult::CouldNotRun { reason: reason() }),
                ];
                record.holds.push(Hold {
                    kind: HoldKind::Conflict,
                    beads: vec!["x.1".to_owned()],
                    files: vec!["src/a.rs".to_owned()],
                    commit: Some(oid('1')),
                    detail: "The changes do not merge.".to_owned(),
                    created_at: at(4),
                });
                record.decisions.push("x-d1".to_owned());
                record.publication = Publication {
                    pushed: Some(oid('c')),
                    pull_request: Some(PullRequestRef {
                        number: 7,
                        url: "https://example.com/7".to_owned(),
                    }),
                    described: Some(oid('c')),
                    commented: vec!["x.1".to_owned()],
                    error: Some("gh failed".to_owned()),
                };
                Ok(record.clone())
            })
            .unwrap();
        let loaded = store.load(&run.id).unwrap();
        assert_eq!(loaded.updated_at, at(4));
        assert_eq!(
            loaded,
            ProposalRecord {
                updated_at: at(4),
                ..expected
            }
        );
        assert!(loaded.is_head(&oid('c')) && !loaded.is_head(&oid('d')));
        assert_eq!(loaded.bead("x.1"), loaded.beads.first());
        assert_eq!(loaded.bead("x.2"), None);

        // The names in the file are a contract for other tools.
        let text = fs::read_to_string(store.record_file(&run.id).unwrap()).unwrap();
        for part in [
            "\"state\": \"completed\"",
            "\"state\": \"disputed\"",
            "\"result\": \"could_not_run\"",
            "\"kind\": \"conflict\"",
            "\"severity\": \"high\"",
        ] {
            assert!(text.contains(part), "{part} in {text}");
        }
        assert_eq!(HoldKind::Conflict.as_str(), "conflict");
        assert_eq!(Severity::High.as_str(), "high");
    }

    #[test]
    fn a_record_of_the_first_step_needs_only_its_main_fields() {
        let (_dir, run, store) = world(RunMode::Deliver);
        let text = format!(
            r#"{{"version": 1, "run": "{}", "base": {{"branch": "main", "commit": "a"}},
                "branch": "b", "beads": [],
                "created_at": "2026-12-29T10:00:00Z", "updated_at": "2026-12-29T10:00:00Z"}}"#,
            run.id
        );
        fs::write(store.record_file(&run.id).unwrap(), &text).unwrap();
        let record = store.load(&run.id).unwrap();
        assert_eq!(record.authority, None);
        assert_eq!(record.publication, Publication::default());

        let newer = text.replace("\"version\": 1", "\"version\": 2");
        fs::write(store.record_file(&run.id).unwrap(), newer).unwrap();
        assert!(matches!(
            store.load(&run.id),
            Err(DelegateError::UnsupportedVersion { found: 2, .. })
        ));
    }

    #[test]
    fn only_a_deliver_run_has_one_proposal() {
        let (_dir, run, store) = world(RunMode::Implement);
        assert!(matches!(
            store.create(&run, new_proposal(), at(1)),
            Err(DelegateError::NotDeliverRun { id }) if id == run.id
        ));
        let (_dir, run, store) = world(RunMode::Deliver);
        let first = store.create(&run, new_proposal(), at(1)).unwrap();
        assert!(matches!(
            store.create(&run, new_proposal(), at(2)),
            Err(DelegateError::ProposalExists { id }) if id == run.id
        ));
        assert_eq!(store.load(&run.id).unwrap(), first);
        assert!(matches!(
            store.load("../x"),
            Err(DelegateError::InvalidRunId(_))
        ));
    }

    #[test]
    fn a_change_that_fails_or_changes_nothing_writes_nothing() {
        let (_dir, run, store) = world(RunMode::Deliver);
        let made = store.create(&run, new_proposal(), at(1)).unwrap();
        let failed: Result<()> = store.update(&run.id, at(2), |record| {
            record.head = Some(oid('c'));
            Err(DelegateError::NoOpenRun)
        });
        assert!(failed.is_err());
        store.update(&run.id, at(3), |_| Ok(())).unwrap();
        assert_eq!(store.load(&run.id).unwrap(), made);
    }

    #[test]
    fn updates_at_the_same_time_do_not_lose_a_change() {
        let (_dir, run, store) = world(RunMode::Deliver);
        store.create(&run, new_proposal(), at(1)).unwrap();
        let threads: Vec<_> = (0..8)
            .map(|n| {
                let (store, id) = (store.clone(), run.id.clone());
                std::thread::spawn(move || {
                    for step in 0..10 {
                        store
                            .update(&id, at(2), |record| {
                                record.decisions.push(format!("d-{n}-{step}"));
                                Ok(())
                            })
                            .unwrap();
                    }
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
        let mut decisions = store.load(&run.id).unwrap().decisions;
        decisions.sort();
        decisions.dedup();
        assert_eq!(decisions.len(), 80);
    }

    #[tokio::test]
    async fn the_async_functions_give_the_same_results() {
        let (_dir, run, store) = world(RunMode::Deliver);
        store
            .create_async(&run, new_proposal(), at(1))
            .await
            .unwrap();
        store
            .update_async(&run.id, at(2), |record| {
                record.head = Some(oid('c'));
                Ok(())
            })
            .await
            .unwrap();
        let loaded = store.load_async(&run.id).await.unwrap();
        assert_eq!(loaded, store.load(&run.id).unwrap());
        assert!(loaded.is_head(&oid('c')));
    }
}

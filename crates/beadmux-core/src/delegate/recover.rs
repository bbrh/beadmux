//! The recovery of a delegated run after a crash or a reboot: a new
//! coordinator, a worker again in its worktree, the adoption of a worker,
//! and a clear state for an interrupted step.
//!
//! The rules:
//!
//! - Only the operator recovers a run. Nothing here runs by itself.
//! - Each action takes the step lock, compares the run with the machine
//!   again ([`Steps::reconcile_locked`]), and compares the finding with the
//!   finding that the operator saw. A difference gives
//!   [`DelegateError::StateChanged`], and nothing changes.
//! - A bead that is manual or verified gives [`DelegateError::WrongState`].
//! - A deliver run has no recovery for now (bdd-qqlz). Each action gives
//!   [`DelegateError::DeliverRecovery`], and nothing changes.
//! - No action discards work, removes a worktree or a session, or releases
//!   the claim of another person. When `bdm` is not certain that a claim is
//!   of the run, the bead becomes escalated and keeps the claim.
//! - An action writes an intent before each start, so a crash cannot give
//!   two coordinators or two workers.

use beadmux_beads::{BeadDetail, BeadId, BeadStatus};
use chrono::{DateTime, Duration, Utc};

use super::dispatch::{
    AdoptRequest, Launched, RestartRequest, Started, Steps, WorkerHost, check_can_start,
    check_implement, check_not_ended, enter,
};
use super::git_facts::BranchFact;
use super::reconcile::{
    BeadReport, CoordinatorFinding, Finding, InterruptedWorker, SeenSession, check_recoverable,
    start_commit, unrecorded,
};
use super::run::{Attempt, AttemptKind, AttemptPhase, BeadEntry, BeadState, RunRecord, StepLock};
use super::select::{HoldReason, overlap};
use super::start_point::StartPoint;
use super::{DelegateError, Result};
use crate::worktree::default_branch;

/// `bd` stores its times in full seconds, and it can round them up.
const BD_CLOCK: Duration = Duration::seconds(1);

/// The result of [`Steps::settle`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settled {
    /// The bead id.
    pub bead: String,
    /// The state of the bead in the run after the action.
    pub state: BeadState,
    /// The action released the claim of the run.
    pub released: bool,
    /// The reason of the state. `None`: the worker has its prompt.
    pub note: Option<String>,
}

/// A bead whose finding is the finding that the operator saw.
struct Checked {
    _lock: StepLock,
    run: RunRecord,
    entry: BeadEntry,
    report: BeadReport,
    /// The recorded coordinator session has a session record.
    has_coordinator: bool,
}

/// The new state of an interrupted bead.
struct Outcome {
    state: BeadState,
    /// The phase of the open attempt after the action. The phase
    /// `prompted` keeps the time of the intent.
    phase: AttemptPhase,
    release: bool,
    note: Option<String>,
}

impl Outcome {
    fn failed(note: &str, release: bool) -> Self {
        Self {
            state: BeadState::Failed,
            phase: AttemptPhase::Failed,
            release,
            note: Some(note.to_owned()),
        }
    }

    fn escalated(note: String) -> Self {
        Self {
            state: BeadState::Escalated,
            phase: AttemptPhase::Failed,
            release: false,
            note: Some(note),
        }
    }
}

fn refused(bead: &str, step: &'static str, reason: impl Into<String>) -> DelegateError {
    DelegateError::Refused {
        bead: bead.to_owned(),
        step,
        reason: reason.into(),
    }
}

impl<H: WorkerHost> Steps<'_, H> {
    /// Starts the first coordinator of the new run `id`. A run that has a
    /// coordinator, or whose start is open, gives
    /// [`DelegateError::CannotReplace`].
    pub async fn start_coordinator(&self, id: &str) -> Result<RunRecord> {
        let (lock, run) = self.begin_operator(id, "start a delegated run").await?;
        check_not_ended(&run)?;
        if run.coordinator_session.is_some() || run.coordinator_intent.is_some() {
            return Err(DelegateError::CannotReplace {
                id: run.id,
                finding: "it has a coordinator, or another start began".to_owned(),
            });
        }
        self.launch_coordinator(lock, &run).await
    }

    /// Gives the run `id` a new coordinator. `seen` is the finding that the
    /// operator saw. A paused run stays paused, and no worker starts.
    ///
    /// The recorded coordinator must be gone, exited or not started, or
    /// another session must have its name. A coordinator that lives, that
    /// possibly lives, or that `bdm` cannot read gives
    /// [`DelegateError::CannotReplace`]. The old coordinator then goes to
    /// [`RunRecord::replaced`], and it can do no step.
    pub async fn replace_coordinator(
        &self,
        id: &str,
        seen: &CoordinatorFinding,
    ) -> Result<RunRecord> {
        let what = "give a delegated run a new coordinator";
        let (lock, run) = self.begin_operator(id, what).await?;
        check_recoverable(&run)?;
        check_not_ended(&run)?;
        let found = self.reconcile_locked(id, &lock).await?.coordinator.finding;
        if found != *seen {
            return Err(DelegateError::StateChanged {
                what: "the coordinator".to_owned(),
                seen: seen.to_string(),
                found: found.to_string(),
            });
        }
        let is_replaceable = match &found {
            CoordinatorFinding::NotStarted
            | CoordinatorFinding::ReusedName
            | CoordinatorFinding::Gone
            | CoordinatorFinding::Exited => true,
            CoordinatorFinding::Interrupted { sessions } => sessions.is_empty(),
            CoordinatorFinding::HandedOff
            | CoordinatorFinding::InStep
            | CoordinatorFinding::Unknown
            | CoordinatorFinding::UnknownIdentity
            | CoordinatorFinding::Dialog
            | CoordinatorFinding::Live(_) => false,
        };
        if !is_replaceable {
            return Err(DelegateError::CannotReplace {
                id: run.id,
                finding: found.to_string(),
            });
        }
        self.launch_coordinator(lock, &run).await
    }

    /// Writes the intent, starts a coordinator and records its identity.
    /// After an error, the intent stays: the next reconcile then looks for a
    /// session that started.
    async fn launch_coordinator(&self, lock: StepLock, run: &RunRecord) -> Result<RunRecord> {
        let failed = |reason| DelegateError::CoordinatorStart {
            id: run.id.clone(),
            reason,
        };
        let at = self.host.now();
        self.store
            .update_async(&run.id, at, move |record| {
                record.coordinator_intent = Some(at);
                Ok(())
            })
            .await?;
        let session = self.host.start_coordinator(run).await.map_err(failed)?;
        let name = session.name.clone();
        self.store
            .update_async(&run.id, self.host.now(), move |record| {
                record.set_coordinator(session);
                Ok(())
            })
            .await?;
        // The first command of the coordinator waits for this lock.
        drop(lock);
        if let Some(status) = self.host.exited_at_once(&name).await {
            return Err(failed(format!(
                "the agent in {name} exited at once: {status}"
            )));
        }
        self.store.load_async(&run.id).await
    }

    /// Takes the step lock and does the checks that all actions on one bead
    /// have.
    async fn check_again(
        &self,
        id: &str,
        bead: &str,
        seen: &Finding,
        step: &'static str,
        what: &'static str,
    ) -> Result<Checked> {
        let (lock, run) = self.begin_operator(id, what).await?;
        check_recoverable(&run)?;
        check_implement(&run)?;
        check_not_ended(&run)?;
        let not_in_run = || DelegateError::NotInRun {
            bead: bead.to_owned(),
        };
        let entry = run.beads.get(bead).cloned().ok_or_else(not_in_run)?;
        if matches!(entry.state, BeadState::Manual | BeadState::Verified) {
            return Err(DelegateError::WrongState {
                bead: bead.to_owned(),
                state: entry.state,
                step,
            });
        }
        let found = self.reconcile_locked(id, &lock).await?;
        let has_coordinator = found.coordinator.session.is_some();
        let mut reports = found.beads.into_iter();
        let report = reports
            .find(|report| report.bead == bead)
            .ok_or_else(not_in_run)?;
        if report.finding != *seen {
            return Err(DelegateError::StateChanged {
                what: format!("the bead {bead}"),
                seen: seen.to_string(),
                found: report.finding.to_string(),
            });
        }
        Ok(Checked {
            _lock: lock,
            run,
            entry,
            report,
            has_coordinator,
        })
    }

    /// Starts a worker again on the bead `bead` of the run `id`, whose worker
    /// is gone. `seen` is the finding that the operator saw. The new worker
    /// goes on in the worktree and on the branch of the old one, with all
    /// commits and all changes. The start counts one attempt.
    ///
    /// The coordinator is the owner of the worker. It can be exited, but it must
    /// have a session record.
    ///
    /// A worker that lives, a bead that the claimant of the run does not
    /// have, a bead with all attempts, and a run without a free slot give
    /// [`DelegateError::Refused`], and nothing starts.
    pub async fn restart(&self, id: &str, bead: &str, seen: &Finding) -> Result<Started> {
        const STEP: &str = "restart";
        let checked = self
            .check_again(id, bead, seen, STEP, "start a worker again")
            .await?;
        let Checked { run, entry, .. } = &checked;
        let refuse = |reason: String| refused(bead, STEP, reason);
        check_can_start(run)?;
        let is_live = checked
            .report
            .worker
            .as_ref()
            .is_some_and(SeenSession::is_live);
        let is_stopped = matches!(
            seen,
            Finding::WorkerGone { .. }
                | Finding::Incomplete(_)
                | Finding::StaleResult
                | Finding::CheckFailed
                | Finding::ManualEdit { .. }
        );
        if is_live || !is_stopped {
            return Err(refuse(match is_live {
                true => format!("its worker lives: {seen}"),
                false => seen.to_string(),
            }));
        }
        // The owner of the worker is the coordinator. A session without an
        // owner gets no result file (8.20).
        if !checked.has_coordinator {
            return Err(refuse(
                "the coordinator of the run has no session record. Give the run a new \
                 coordinator first"
                    .to_owned(),
            ));
        }
        if entry.attempts >= run.limits.max_attempts {
            let attempts = entry.attempts;
            return Err(refuse(HoldReason::AttemptsSpent { attempts }.to_string()));
        }
        let detail = self.beads.show(&BeadId::new(bead)).await?;
        if detail.status == BeadStatus::Closed {
            return Err(refuse(
                "it is closed in bd. Record a failed check first, which opens it again".to_owned(),
            ));
        }
        check_claim(run, &detail).map_err(refuse)?;
        // A bead in the state `running` has its slot and its areas.
        if entry.state != BeadState::Running {
            let max_workers = run.limits.max_workers;
            if run.running() >= usize::from(max_workers) {
                return Err(refuse(HoldReason::NoSlot { max_workers }.to_string()));
            }
            let beads = self.beads.list_all().await?;
            if let Some(reason) = overlap(run, &beads, bead) {
                return Err(refuse(reason.to_string()));
            }
        }
        let head = match checked.report.git.as_ref().map(|git| &git.branch) {
            Some(BranchFact::Head { commit, .. }) => commit,
            _ => return Err(refuse("bdm does not know its session branch".to_owned())),
        };
        let (Some(gone), Some(worktree), Some(branch), Some(base)) = (
            entry.identity(),
            &entry.worktree,
            &entry.branch,
            start_commit(entry),
        ) else {
            return Err(refuse(
                "the run record does not have its worker, its worktree, its branch and the \
                 commit where the work started"
                    .to_owned(),
            ));
        };
        let now = self.host.now();
        let attempt = entry.attempts.saturating_add(1);
        let intent = Attempt {
            worktree: Some(worktree.clone()),
            branch: Some(branch.clone()),
            base_commit: Some(base.to_owned()),
            ..Attempt::new(attempt, AttemptKind::Start, AttemptPhase::Launching, now)
        };
        self.change_entry(id, bead, now, move |entry| {
            entry.state = BeadState::Running;
            entry.attempts = attempt;
            entry.note = None;
            entry.history.push(intent);
        })
        .await?;
        let request = RestartRequest {
            run,
            bead: &detail,
            gone: &gone,
            worktree,
            branch,
            head,
            base_commit: base,
        };
        match self.host.restart(request).await {
            Ok(worker) => {
                let worker = Launched {
                    base_commit: Some(base.to_owned()),
                    ..worker
                };
                self.record_worker(id, bead, &worker, self.host.now())
                    .await?;
                Ok(Started {
                    bead: bead.to_owned(),
                    attempt,
                    worker,
                })
            }
            Err(error) => {
                let reason = format!("the worker did not start: {}", error.reason);
                let (note, at) = (reason.clone(), self.host.now());
                self.change_entry(id, bead, at, move |entry| {
                    entry.state = BeadState::Failed;
                    entry.note = Some(note);
                    enter(entry, AttemptPhase::Failed, at);
                    // The session that ended has the worktree now, and
                    // possibly the name of the old worker.
                    if let Some(session) = error.session {
                        entry.session = Some(session.name.clone());
                        entry.sessions.push(session.name.clone());
                        if let Some(attempt) = entry.history.last_mut() {
                            attempt.session = Some(session);
                        }
                    }
                })
                .await?;
                Err(refuse(reason))
            }
        }
    }

    /// Records the session of an interrupted launch as the worker of the bead
    /// `bead`. `seen` is the finding that the operator saw. It must name a
    /// certain worker ([`InterruptedWorker::Certain`]). The host does the
    /// checks of a launch first ([`WorkerHost::check_adoption`]).
    ///
    /// The action starts and stops no session. When the session cannot be the
    /// worker, the result is [`DelegateError::Refused`], and nothing changes.
    pub async fn adopt(&self, id: &str, bead: &str, seen: &Finding) -> Result<Launched> {
        const STEP: &str = "adopt the worker of";
        let checked = self
            .check_again(id, bead, seen, STEP, "adopt a worker")
            .await?;
        let Checked { run, entry, .. } = &checked;
        let refuse = |reason: String| refused(bead, STEP, reason);
        let (
            Finding::Interrupted {
                phase: AttemptPhase::Launching,
                worker: InterruptedWorker::Certain(session),
            },
            Some(attempt),
        ) = (seen, entry.open_attempt())
        else {
            return Err(refuse(seen.to_string()));
        };
        let detail = self.beads.show(&BeadId::new(bead)).await?;
        // The worker possibly closed the bead after the crash.
        if detail.status != BeadStatus::Closed {
            check_claim(run, &detail).map_err(refuse)?;
        }
        let is_restart = entry.session.is_some();
        let point = match &attempt.base_commit {
            Some(commit) => StartPoint::Branch {
                branch: default_branch(bead),
                commit: commit.clone(),
            },
            None => StartPoint::Base,
        };
        let request = AdoptRequest {
            bead,
            session,
            start_point: (!is_restart).then_some(&point),
        };
        let mut worker = self.host.check_adoption(request).await.map_err(refuse)?;
        if is_restart {
            if worker.worktree != attempt.worktree || worker.branch != attempt.branch {
                return Err(refuse(format!(
                    "the session {} is not in the worktree and on the branch of the bead",
                    session.name
                )));
            }
            worker.base_commit = attempt.base_commit.clone();
        }
        self.record_worker(id, bead, &worker, self.host.now())
            .await?;
        Ok(worker)
    }

    /// Gives an interrupted step or an abandoned claim of the bead `bead` a
    /// clear state from the facts. `seen` is the finding that the operator
    /// saw. The action starts no session and sends no prompt.
    ///
    /// - A start without a worker gives the state `failed`. The action
    ///   releases the claim only when the run recorded it and the bead has no
    ///   later change. Else the bead becomes escalated and keeps its claim.
    /// - A restart without a worker gives the state `failed`. The claim, the
    ///   worktree and the branch stay.
    /// - A prompt counts as sent, because the worker possibly has it.
    /// - A bead that another person has becomes escalated.
    ///
    /// A session that is possibly the worker gives [`DelegateError::Refused`].
    pub async fn settle(&self, id: &str, bead: &str, seen: &Finding) -> Result<Settled> {
        const STEP: &str = "settle";
        let checked = self
            .check_again(id, bead, seen, STEP, "settle a step")
            .await?;
        let Checked { run, entry, .. } = &checked;
        let refuse = |reason: String| refused(bead, STEP, reason);
        let bead_id = BeadId::new(bead);
        let outcome = match seen {
            Finding::Interrupted {
                worker: InterruptedWorker::Uncertain(_),
                ..
            } => return Err(refuse(seen.to_string())),
            Finding::Interrupted {
                phase: AttemptPhase::Prompting,
                ..
            } => Outcome {
                state: BeadState::Running,
                phase: AttemptPhase::Prompted,
                release: false,
                note: None,
            },
            Finding::Interrupted {
                worker: InterruptedWorker::Certain(_),
                ..
            } => return Err(refuse(format!("{seen}. Adopt the worker"))),
            Finding::Interrupted { phase, .. } => {
                let detail = self.beads.show(&bead_id).await?;
                settle_start(run, entry, *phase, &detail)
            }
            Finding::AbandonedClaim => {
                let detail = self.beads.show(&bead_id).await?;
                settle_claim(run, entry, &detail)
            }
            Finding::ClaimedByOther { assignee } if entry.open_attempt().is_some() => {
                let sessions = self.host.sessions().await;
                let sessions = sessions
                    .ok_or_else(|| refuse("bdm does not know the agent sessions".to_owned()))?;
                if let Some(live) = unrecorded(bead, entry, &sessions).find(|s| s.is_live()) {
                    return Err(refuse(format!(
                        "the session {} is possibly its worker",
                        live.identity.name
                    )));
                }
                settle_other(entry, assignee)
            }
            _ => return Err(refuse(seen.to_string())),
        };
        if outcome.release && !self.beads.release_claim(&bead_id, &run.claimant).await? {
            return Err(DelegateError::StateChanged {
                what: format!("the bead {bead}"),
                seen: seen.to_string(),
                found: "the bead changed in bd".to_owned(),
            });
        }
        let settled = Settled {
            bead: bead.to_owned(),
            state: outcome.state,
            released: outcome.release,
            note: outcome.note.clone(),
        };
        let at = self.host.now();
        self.change_entry(id, bead, at, move |entry| {
            entry.state = outcome.state;
            entry.note = outcome.note;
            if let Some(attempt) = entry.history.last_mut().filter(|a| a.phase.is_open()) {
                match outcome.phase {
                    // A result counts only when it is newer than the prompt.
                    AttemptPhase::Prompted => attempt.phase = AttemptPhase::Prompted,
                    phase => attempt.enter(phase, at),
                }
            }
        })
        .await?;
        Ok(settled)
    }
}

/// Checks that the claimant of `run` has the bead now. `Err` gives the
/// reason.
fn check_claim(run: &RunRecord, bead: &BeadDetail) -> std::result::Result<(), String> {
    if is_claimed(run, bead) {
        return Ok(());
    }
    let assignee = bead.assignee.as_deref().filter(|a| !a.trim().is_empty());
    Err(format!(
        "{} does not have it in progress (status {}, assignee {})",
        run.claimant,
        bead.status.as_str(),
        assignee.unwrap_or("none")
    ))
}

fn is_claimed(run: &RunRecord, bead: &BeadDetail) -> bool {
    bead.status == BeadStatus::InProgress && bead.assignee.as_deref() == Some(&run.claimant)
}

/// Returns true when the bead has no change in `bd` after `at`.
fn is_unchanged_after(bead: &BeadDetail, at: DateTime<Utc>) -> bool {
    bead.updated_at <= at + BD_CLOCK
}

/// The outcome of a start that stopped in the phase `phase` and has no
/// worker.
fn settle_start(
    run: &RunRecord,
    entry: &BeadEntry,
    phase: AttemptPhase,
    bead: &BeadDetail,
) -> Outcome {
    let is_free = bead.status == BeadStatus::Open
        && bead.assignee.as_deref().is_none_or(|a| a.trim().is_empty());
    let recorded_at = entry.open_attempt().map(|attempt| attempt.phase_at);
    if entry.session.is_some() {
        return Outcome::failed(
            "The restart of the worker stopped before its end. The worktree, the branch and the \
             claim stay.",
            false,
        );
    }
    if is_free {
        return Outcome::failed(
            "The start stopped before its end. The run has no claim.",
            false,
        );
    }
    if !is_claimed(run, bead) {
        return Outcome::escalated(format!(
            "The start stopped before its end, and the bead has the status {} now.",
            bead.status.as_str()
        ));
    }
    if phase == AttemptPhase::Claiming {
        return Outcome::escalated(format!(
            "The start stopped during the claim. {} has the bead, and bdm cannot prove that the \
             run claimed it. The claim stays.",
            run.claimant
        ));
    }
    if !recorded_at.is_some_and(|at| is_unchanged_after(bead, at)) {
        return Outcome::escalated(
            "The start stopped before its end, and the bead changed in bd after it. The claim \
             stays."
                .to_owned(),
        );
    }
    Outcome::failed(
        "The start stopped before its end. The run released its claim.",
        true,
    )
}

/// The outcome of a claim without a worker and without an open step.
fn settle_claim(run: &RunRecord, entry: &BeadEntry, bead: &BeadDetail) -> Outcome {
    let is_of_run = entry.history.last().is_some_and(|attempt| {
        attempt.kind == AttemptKind::Start
            && attempt.phase == AttemptPhase::Failed
            && is_unchanged_after(bead, attempt.phase_at)
    });
    if is_of_run && is_claimed(run, bead) {
        Outcome::failed("The run released the claim of a failed launch.", true)
    } else {
        Outcome::escalated(format!(
            "{} has the bead without a worker, and bdm cannot prove that the run claimed it. The \
             claim stays.",
            run.claimant
        ))
    }
}

/// The outcome of an interrupted step on a bead that `assignee` has now.
fn settle_other(entry: &BeadEntry, assignee: &str) -> Outcome {
    let is_prompt = entry
        .open_attempt()
        .is_some_and(|attempt| attempt.phase == AttemptPhase::Prompting);
    let mut outcome = Outcome::escalated(format!(
        "A step of the run stopped before its end, and {assignee} has the bead now."
    ));
    if is_prompt {
        outcome.phase = AttemptPhase::Prompted;
    }
    outcome
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    use beadmux_beads::fake::{FakeBeadsClient, FakeOp, bead};
    use beadmux_beads::{Bead, BeadEdit, BeadsClient, BeadsError};
    use chrono::TimeDelta;
    use tokio::sync::Notify;

    use super::*;
    use crate::delegate::caller::StepCaller;
    use crate::delegate::dispatch::{Checks, RestartError, WorkerRequest, handoff, pause, resume};
    use crate::delegate::git_facts::{GitFacts, GitQuery, read_git_facts};
    use crate::delegate::outcome::{ResultState, SessionFacts};
    use crate::delegate::run::{
        AttemptCheck, CheckOutcome, NewRun, RunAgent, RunLimits, RunMode, RunScope, RunStore,
        SessionIdentity,
    };
    use crate::delegate::select::Prerequisite;
    use crate::delegate::start_point::StartPointError;
    use crate::session::model::{AgentStatus, Worktree};
    use crate::worktree;

    type HostResult<T> = std::result::Result<T, String>;

    const CLAIMANT: &str = "Operator";
    const BEAD: &str = "x-1";
    const WORKER: &str = "bdm-x-1";
    const COORDINATOR: &str = "bdm-root-repo";

    fn git(dir: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.email=test@example.com", "-c", "user.name=test"])
            .args(args)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .output()
            .unwrap();
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "git {args:?}: {error}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    /// The machine: a real repository, and sessions that exist only here.
    struct Host {
        repo: PathBuf,
        sessions: Mutex<Vec<SeenSession>>,
        /// The names of the sessions that this host started.
        starts: Mutex<Vec<String>>,
        fail_start: Mutex<Option<String>>,
        exits_at_once: Mutex<bool>,
        /// The process stops after the next start.
        stop: Mutex<bool>,
        stopped: Notify,
        adoption: Mutex<HostResult<()>>,
    }

    impl Host {
        fn add(&self, name: &str, bead: &str, tree: Option<Worktree>) -> SessionIdentity {
            let identity = SessionIdentity {
                name: name.to_owned(),
                started_at: Some(Utc::now()),
                resume_id: None,
            };
            let is_worker = !bead.is_empty();
            let mut sessions = self.sessions.lock().unwrap();
            sessions.retain(|session| session.identity.name != name);
            sessions.push(SeenSession {
                identity: identity.clone(),
                bead: bead.to_owned(),
                owner: is_worker.then(|| COORDINATOR.to_owned()),
                status: AgentStatus::Running,
                in_tmux: true,
                ended_at: None,
                worktree: tree,
                is_review: false,
            });
            identity
        }

        /// Starts a session as a real host does, with the faults of a test.
        async fn start(
            &self,
            name: &str,
            bead: &str,
            tree: Option<Worktree>,
        ) -> HostResult<SessionIdentity> {
            if let Some(reason) = self.fail_start.lock().unwrap().take() {
                return Err(reason);
            }
            let identity = self.add(name, bead, tree);
            self.starts.lock().unwrap().push(name.to_owned());
            if *self.stop.lock().unwrap() {
                self.stopped.notify_one();
                std::future::pending::<()>().await;
            }
            Ok(identity)
        }

        fn change(&self, name: &str, change: impl FnOnce(&mut SeenSession)) {
            let mut sessions = self.sessions.lock().unwrap();
            let found = sessions.iter_mut().find(|s| s.identity.name == name);
            change(found.unwrap());
        }

        fn starts(&self) -> Vec<String> {
            self.starts.lock().unwrap().clone()
        }
    }

    impl WorkerHost for Host {
        async fn live_sessions(&self) -> BTreeMap<String, String> {
            BTreeMap::new()
        }

        async fn start_point(
            &self,
            _bead: &str,
            _after: &[Prerequisite],
        ) -> std::result::Result<StartPoint, StartPointError> {
            Ok(StartPoint::Base)
        }

        async fn launch(&self, request: WorkerRequest<'_>) -> HostResult<Launched> {
            let bead = request.bead.id.as_str();
            let session = self.start(&format!("bdm-{bead}"), bead, None).await?;
            Ok(Launched {
                session,
                worktree: None,
                branch: None,
                base_commit: None,
            })
        }

        async fn restart(
            &self,
            request: RestartRequest<'_>,
        ) -> std::result::Result<Launched, RestartError> {
            let failed = |reason| RestartError {
                reason,
                session: None,
            };
            let tree = Worktree {
                path: request.worktree.to_path_buf(),
                branch: request.branch.to_owned(),
                chosen: false,
            };
            let reused = worktree::reuse(&self.repo, &tree, request.head).await;
            reused.map_err(|error| failed(error.to_string()))?;
            let started = self.start(&request.gone.name, request.bead.id.as_str(), Some(tree));
            let session = started.await.map_err(failed)?;
            if *self.exits_at_once.lock().unwrap() {
                self.change(&session.name, |s| s.in_tmux = false);
                return Err(RestartError {
                    reason: "the agent exited at once".to_owned(),
                    session: Some(session),
                });
            }
            Ok(Launched {
                session,
                worktree: Some(request.worktree.to_path_buf()),
                branch: Some(request.branch.to_owned()),
                base_commit: None,
            })
        }

        async fn check_adoption(&self, request: AdoptRequest<'_>) -> HostResult<Launched> {
            self.adoption.lock().unwrap().clone()?;
            let sessions = self.sessions.lock().unwrap();
            let found = sessions
                .iter()
                .find(|s| s.identity.is_same(request.session));
            let tree = found.and_then(|s| s.worktree.clone()).unwrap();
            Ok(Launched {
                session: request.session.clone(),
                worktree: Some(tree.path),
                branch: Some(tree.branch),
                base_commit: Some("000ba5e".to_owned()),
            })
        }

        async fn start_coordinator(&self, run: &RunRecord) -> HostResult<SessionIdentity> {
            let name = format!("{COORDINATOR}-{}", run.replaced.len() + 2);
            self.start(&name, "", None).await
        }

        async fn exited_at_once(&self, name: &str) -> Option<String> {
            let exits = *self.exits_at_once.lock().unwrap();
            exits.then(|| {
                self.change(name, |s| s.in_tmux = false);
                "exited (1)".to_owned()
            })
        }

        async fn facts(&self, session: &str) -> SessionFacts {
            let sessions = self.sessions.lock().unwrap();
            let found = sessions.iter().find(|s| s.identity.name == session);
            SessionFacts {
                identity: found.map(|s| s.identity.clone()),
                status: found.map(|s| s.status),
                result: ResultState::Missing,
                result_at: None,
                worktree: None,
            }
        }

        async fn sessions(&self) -> Option<Vec<SeenSession>> {
            Some(self.sessions.lock().unwrap().clone())
        }

        async fn git_facts(&self, queries: &[GitQuery]) -> Vec<GitFacts> {
            read_git_facts(&self.repo, queries).await
        }

        async fn send(&self, session: &str, _text: &str) -> HostResult<()> {
            panic!("a prompt for {session}")
        }
    }

    struct World {
        _dir: tempfile::TempDir,
        store: RunStore,
        beads: FakeBeadsClient,
        host: Host,
        id: String,
        tree: Worktree,
    }

    impl World {
        /// A run after a reboot: its coordinator and its worker on `x-1` are
        /// gone. The worktree of the worker has a commit, an edit and a new
        /// file.
        fn new() -> World {
            let dir = tempfile::tempdir().unwrap();
            let base = std::fs::canonicalize(dir.path()).unwrap();
            let repo = base.join("repo");
            std::fs::create_dir(&repo).unwrap();
            git(&repo, &["init", "-q", "-b", "main"]);
            std::fs::write(repo.join("a.txt"), "one\n").unwrap();
            git(&repo, &["add", "a.txt"]);
            git(&repo, &["commit", "-q", "-m", "init"]);
            let start = git(&repo, &["rev-parse", "HEAD"]);
            let tree = Worktree {
                path: repo.join(".bdm/worktrees/bdm-x-1"),
                branch: "bead/x-1".to_owned(),
                chosen: false,
            };
            let path = tree.path.to_str().unwrap();
            git(
                &repo,
                &["worktree", "add", "-q", "-b", "bead/x-1", path, "main"],
            );
            std::fs::write(tree.path.join("b.txt"), "commit\n").unwrap();
            git(&tree.path, &["add", "b.txt"]);
            git(&tree.path, &["commit", "-q", "-m", "work"]);
            std::fs::write(tree.path.join("a.txt"), "edit\n").unwrap();
            std::fs::write(tree.path.join("new.txt"), "new\n").unwrap();

            let store = RunStore::new(base.join("runs"));
            let new = NewRun {
                mode: RunMode::Implement,
                source_run: None,
                goal: "Do it.".to_owned(),
                scope: RunScope {
                    epic: None,
                    beads: vec![BEAD.to_owned(), "x-2".to_owned()],
                },
                limits: RunLimits {
                    max_workers: 1,
                    max_attempts: 2,
                },
                coordinator: RunAgent::default(),
                worker: RunAgent::default(),
                claimant: CLAIMANT.to_owned(),
                project_root: repo.clone(),
            };
            let long_ago = Utc::now() - TimeDelta::hours(2);
            let id = store.create(new, long_ago).unwrap().id;
            let identity = |name: &str| SessionIdentity {
                name: name.to_owned(),
                started_at: Some(long_ago + TimeDelta::minutes(1)),
                resume_id: None,
            };
            let mut entry = BeadEntry::new(BeadState::Running, long_ago);
            entry.attempts = 1;
            entry.session = Some(WORKER.to_owned());
            entry.sessions = vec![WORKER.to_owned()];
            entry.worktree = Some(tree.path.clone());
            entry.branch = Some(tree.branch.clone());
            entry.history = vec![Attempt {
                session: Some(identity(WORKER)),
                worktree: Some(tree.path.clone()),
                branch: Some(tree.branch.clone()),
                base_commit: Some(start),
                ..Attempt::new(1, AttemptKind::Start, AttemptPhase::Launched, long_ago)
            }];
            store
                .update(&id, long_ago, |run| {
                    run.set_coordinator(identity(COORDINATOR));
                    run.beads.insert(BEAD.to_owned(), entry);
                    Ok(())
                })
                .unwrap();
            let world = World {
                _dir: dir,
                store,
                beads: FakeBeadsClient::with_beads(vec![claimed(CLAIMANT), bead("x-2", "Two")]),
                host: Host {
                    repo,
                    sessions: Mutex::default(),
                    starts: Mutex::default(),
                    fail_start: Mutex::default(),
                    exits_at_once: Mutex::default(),
                    stop: Mutex::default(),
                    stopped: Notify::new(),
                    adoption: Mutex::new(Ok(())),
                },
                id,
                tree,
            };
            for name in [COORDINATOR, WORKER] {
                let of_worker = name == WORKER;
                let bead = if of_worker { BEAD } else { "" };
                world
                    .host
                    .add(name, bead, of_worker.then(|| world.tree.clone()));
                world.host.change(name, |session| {
                    session.identity = identity(name);
                    session.in_tmux = false;
                    session.status = AgentStatus::Exited { code: None };
                });
            }
            world
        }

        fn steps<'a>(&'a self, caller: &'a StepCaller) -> Steps<'a, Host> {
            Steps {
                store: &self.store,
                beads: &self.beads,
                host: &self.host,
                caller,
            }
        }

        fn operator(&self) -> Steps<'_, Host> {
            self.steps(&StepCaller::Operator)
        }

        fn record(&self) -> RunRecord {
            self.store.load(&self.id).unwrap()
        }

        fn entry(&self) -> BeadEntry {
            self.record().beads[BEAD].clone()
        }

        fn update(&self, change: impl FnOnce(&mut RunRecord)) {
            let changed = self.store.update(&self.id, Utc::now(), |run| {
                change(run);
                Ok(())
            });
            changed.unwrap();
        }

        fn update_entry(&self, change: impl FnOnce(&mut BeadEntry)) {
            self.update(|run| change(run.beads.get_mut(BEAD).unwrap()));
        }

        /// The last attempt is a start that stopped in `phase`.
        fn interrupt(&self, phase: AttemptPhase) {
            self.update_entry(|entry| {
                entry.session = None;
                entry.sessions.clear();
                entry.history = vec![Attempt::new(1, AttemptKind::Start, phase, Utc::now())];
            });
        }

        async fn finding(&self) -> Finding {
            let found = self.operator().reconcile(&self.id).await.unwrap();
            found.beads.into_iter().next().unwrap().finding
        }

        async fn coordinator_finding(&self) -> CoordinatorFinding {
            let found = self.operator().reconcile(&self.id).await.unwrap();
            found.coordinator.finding
        }

        async fn restart(&self) -> Result<Started> {
            let seen = self.finding().await;
            self.operator().restart(&self.id, BEAD, &seen).await
        }

        async fn adopt(&self) -> Result<Launched> {
            let seen = self.finding().await;
            self.operator().adopt(&self.id, BEAD, &seen).await
        }

        async fn settle(&self) -> Result<Settled> {
            let seen = self.finding().await;
            self.operator().settle(&self.id, BEAD, &seen).await
        }

        async fn replace(&self) -> Result<RunRecord> {
            let seen = self.coordinator_finding().await;
            self.operator().replace_coordinator(&self.id, &seen).await
        }

        async fn bead(&self) -> BeadDetail {
            self.beads.show(&BeadId::new(BEAD)).await.unwrap()
        }

        /// The state of the worktree: its commits, its changes and the
        /// content of its files.
        fn work(&self) -> Vec<String> {
            let tree = &self.tree.path;
            let read = |name: &str| std::fs::read_to_string(tree.join(name)).unwrap();
            vec![
                git(tree, &["log", "--format=%H %D"]),
                git(tree, &["status", "--porcelain"]),
                git(tree, &["worktree", "list"]),
                read("a.txt") + &read("b.txt") + &read("new.txt"),
            ]
        }

        /// Runs `step` until the host stops after a start, as a crash.
        async fn crash<T: std::fmt::Debug>(&self, step: impl Future<Output = T>) {
            *self.host.stop.lock().unwrap() = true;
            tokio::select! {
                done = step => panic!("the step came to its end: {done:?}"),
                () = self.host.stopped.notified() => {}
            }
            *self.host.stop.lock().unwrap() = false;
        }
    }

    /// The bead `x-1` in progress for `assignee`, without a later change.
    fn claimed(assignee: &str) -> Bead {
        let mut bead = bead(BEAD, "One");
        bead.status = BeadStatus::InProgress;
        bead.assignee = Some(assignee.to_owned());
        bead.updated_at = Utc::now() - TimeDelta::hours(1);
        bead
    }

    fn session(identity: &SessionIdentity) -> StepCaller {
        StepCaller::Session(identity.clone())
    }

    #[tokio::test]
    async fn two_replacements_at_the_same_time_give_one_coordinator() {
        let world = World::new();
        let seen = world.coordinator_finding().await;
        assert_eq!(seen, CoordinatorFinding::Gone);
        let steps = world.operator();
        let (one, two) = tokio::join!(
            steps.replace_coordinator(&world.id, &seen),
            steps.replace_coordinator(&world.id, &seen)
        );
        let (done, refused) = if one.is_ok() { (one, two) } else { (two, one) };
        assert!(
            matches!(refused, Err(DelegateError::StateChanged { .. })),
            "{refused:?}"
        );
        assert_eq!(world.host.starts(), ["bdm-root-repo-2"]);
        let run = done.unwrap();
        assert_eq!(run, world.record());
        assert_eq!(run.coordinator_session.as_deref(), Some("bdm-root-repo-2"));
        assert_eq!(run.coordinator_intent, None);
        assert_eq!(run.replaced.len(), 1);
        assert_eq!(run.replaced[0].name, COORDINATOR);
        // The new coordinator started no worker, and the work is the same.
        assert_eq!(run.beads[BEAD].attempts, 1);
    }

    #[tokio::test]
    async fn only_the_new_coordinator_does_steps_after_a_replacement() {
        let world = World::new();
        let old = world.record().coordinator_identity().unwrap();
        let new = world.replace().await.unwrap();
        let new = new.coordinator_identity().unwrap();
        let before = world.record();
        let reused = |known: &SessionIdentity| SessionIdentity {
            started_at: Some(Utc::now() + TimeDelta::hours(1)),
            ..known.clone()
        };
        let (id, now) = (&world.id, Utc::now());
        for caller in [
            old.clone(),
            reused(&old),
            reused(&new),
            SessionIdentity::unknown(&new.name),
        ] {
            let is_old = caller == old;
            let caller = session(&caller);
            let steps = world.steps(&caller);
            let note = || "why".to_owned();
            let errors = [
                steps.dispatch(id, &[], now).await.unwrap_err(),
                steps
                    .verify(id, BEAD, Checks::Failed, None, now)
                    .await
                    .unwrap_err(),
                steps.retry(id, BEAD, "more", now).await.unwrap_err(),
                steps.escalate(id, BEAD, note(), now).await.unwrap_err(),
                handoff(&world.store, &caller, id, None, now)
                    .await
                    .unwrap_err(),
            ];
            for error in errors {
                match error {
                    DelegateError::ReplacedCoordinator { .. } if is_old => {}
                    DelegateError::NotCoordinator { .. } if !is_old => {}
                    error => panic!("{caller:?}: {error}"),
                }
            }
            assert_eq!(world.record(), before);
        }
        let caller = session(&new);
        let steps = world.steps(&caller);
        steps
            .escalate(id, BEAD, "why".to_owned(), now)
            .await
            .unwrap();
        assert_eq!(world.entry().state, BeadState::Escalated);
        // The dispatch of the new coordinator starts the next bead.
        let report = steps.dispatch(id, &[], now).await.unwrap();
        assert_eq!(report.started[0].bead, "x-2");
    }

    #[tokio::test]
    async fn a_coordinator_that_lives_gets_no_replacement() {
        let world = World::new();
        world.host.change(COORDINATOR, |session| {
            session.in_tmux = true;
            session.status = AgentStatus::Idle;
        });
        let before = world.record();
        let refused = world.replace().await;
        assert!(
            matches!(refused, Err(DelegateError::CannotReplace { .. })),
            "{refused:?}"
        );
        // The operator saw the coordinator before it came back.
        let steps = world.operator();
        let gone = CoordinatorFinding::Gone;
        let refused = steps.replace_coordinator(&world.id, &gone).await;
        assert!(
            matches!(refused, Err(DelegateError::StateChanged { .. })),
            "{refused:?}"
        );
        // A record of version 1, whose coordinator possibly lives.
        world.update(|run| run.coordinator_start = None);
        let refused = world.replace().await;
        assert!(
            matches!(refused, Err(DelegateError::CannotReplace { .. })),
            "{refused:?}"
        );
        assert!(world.host.starts().is_empty());
        assert_eq!(
            world.record().coordinator_session,
            before.coordinator_session
        );
    }

    #[tokio::test]
    async fn a_crash_during_a_replacement_cannot_give_two_coordinators() {
        let world = World::new();
        let seen = world.coordinator_finding().await;
        let steps = world.operator();
        world
            .crash(steps.replace_coordinator(&world.id, &seen))
            .await;
        assert_eq!(
            world.coordinator_finding().await,
            CoordinatorFinding::Interrupted {
                sessions: vec!["bdm-root-repo-2".to_owned()]
            }
        );
        // bdm cannot prove that the session is the coordinator, so it starts
        // no second one while the session lives.
        let refused = world.replace().await;
        assert!(
            matches!(refused, Err(DelegateError::CannotReplace { .. })),
            "{refused:?}"
        );
        world.host.change("bdm-root-repo-2", |s| s.in_tmux = false);
        let run = world.replace().await.unwrap();
        assert_eq!(run.coordinator_intent, None);
        assert_eq!(world.host.starts().len(), 2);
        assert_eq!(
            world.coordinator_finding().await,
            CoordinatorFinding::Live(AgentStatus::Running)
        );
    }

    #[tokio::test]
    async fn a_coordinator_that_does_not_start_can_be_replaced_again() {
        let world = World::new();
        *world.host.fail_start.lock().unwrap() = Some("tmux failed".to_owned());
        let error = world.replace().await.unwrap_err().to_string();
        assert!(error.ends_with("did not start: tmux failed"), "{error}");
        assert_eq!(
            world.coordinator_finding().await,
            CoordinatorFinding::Interrupted { sessions: vec![] }
        );
        *world.host.exits_at_once.lock().unwrap() = true;
        let error = world.replace().await.unwrap_err().to_string();
        assert!(error.contains("exited at once: exited (1)"), "{error}");
        assert_eq!(world.coordinator_finding().await, CoordinatorFinding::Gone);
        *world.host.exits_at_once.lock().unwrap() = false;
        let run = world.replace().await.unwrap();
        assert_eq!(run.replaced.len(), 2);
    }

    #[tokio::test]
    async fn the_first_coordinator_starts_one_time() {
        let world = World::new();
        let steps = world.operator();
        let refused = steps.start_coordinator(&world.id).await;
        assert!(
            matches!(refused, Err(DelegateError::CannotReplace { .. })),
            "{refused:?}"
        );
        world.update(|run| (run.coordinator_session, run.coordinator_start) = (None, None));
        let run = steps.start_coordinator(&world.id).await.unwrap();
        assert!(run.replaced.is_empty());
        assert!(run.coordinator_identity().unwrap().is_known());
    }

    #[tokio::test]
    async fn the_first_step_of_a_version_1_coordinator_records_its_identity() {
        let world = World::new();
        let old = world.record().coordinator_identity().unwrap();
        world.update(|run| run.coordinator_start = None);
        // A session from before the run and an unknown session are refused.
        let created_at = world.record().created_at;
        let before = SessionIdentity {
            started_at: Some(created_at - TimeDelta::seconds(1)),
            ..old.clone()
        };
        let escalate = async |caller: &SessionIdentity| {
            let caller = session(caller);
            let steps = world.steps(&caller);
            let note = "why".to_owned();
            steps.escalate(&world.id, BEAD, note, Utc::now()).await
        };
        for caller in [&before, &SessionIdentity::unknown(COORDINATOR)] {
            assert!(escalate(caller).await.is_err());
            assert_eq!(world.record().coordinator_start, None);
        }
        escalate(&old).await.unwrap();
        assert_eq!(world.record().coordinator_start, Some(old.clone()));
        assert!(world.record().replaced.is_empty());
        let later = SessionIdentity {
            started_at: Some(Utc::now()),
            ..old
        };
        assert!(escalate(&later).await.is_err());
    }

    #[tokio::test]
    async fn a_restart_in_a_dirty_worktree_keeps_the_edits_and_the_commits() {
        let world = World::new();
        assert_eq!(
            world.finding().await,
            Finding::WorkerGone { has_work: true }
        );
        let work = world.work();
        let base = world.entry().history[0].base_commit.clone();
        let started = world.restart().await.unwrap();
        assert_eq!(started.attempt, 2);
        assert_eq!(world.work(), work);
        assert_eq!(world.host.starts(), [WORKER]);

        let entry = world.entry();
        assert_eq!(entry.state, BeadState::Running);
        assert_eq!(entry.attempts, 2);
        assert_eq!(entry.identity(), Some(started.worker.session));
        assert_eq!(entry.worktree.as_ref(), Some(&world.tree.path));
        assert_eq!(entry.branch.as_ref(), Some(&world.tree.branch));
        let attempt = &entry.history[1];
        assert_eq!(attempt.phase, AttemptPhase::Launched);
        assert_eq!(attempt.base_commit, base);
        assert_eq!(world.finding().await, Finding::Working);
        // The claim did not change.
        assert_eq!(world.bead().await.assignee.as_deref(), Some(CLAIMANT));
    }

    #[tokio::test]
    async fn a_restart_that_is_not_permitted_starts_nothing() {
        type Prepare = fn(&World);
        let table: Vec<(&str, Prepare, &str)> = vec![
            (
                "live worker",
                |w| {
                    w.host.change(WORKER, |s| {
                        (s.in_tmux, s.status) = (true, AgentStatus::Idle);
                    });
                },
                "its worker lives",
            ),
            (
                "worker with a dialog",
                |w| {
                    w.host.change(WORKER, |s| {
                        (s.in_tmux, s.status) = (true, AgentStatus::Waiting);
                    });
                },
                "its worker lives",
            ),
            (
                "session of the operator",
                |w| {
                    w.host.add("bdm-x-1-2", BEAD, None);
                },
                "the run did not record it",
            ),
            (
                "removed coordinator",
                |w| {
                    let mut sessions = w.host.sessions.lock().unwrap();
                    sessions.retain(|session| session.identity.name != COORDINATOR);
                },
                "Give the run a new coordinator first",
            ),
            (
                "all attempts",
                |w| w.update_entry(|entry| entry.attempts = 2),
                "all 2 attempts",
            ),
            (
                "paused",
                |w| w.update(|run| run.state = crate::delegate::RunState::Paused),
                "is paused",
            ),
            (
                "ended",
                |w| w.update(|run| run.state = crate::delegate::RunState::HandedOff),
                "is ended",
            ),
            (
                "no slot",
                |w| {
                    w.update(|run| {
                        let other = BeadEntry::new(BeadState::Running, Utc::now());
                        run.beads.insert("x-2".to_owned(), other);
                        run.beads.get_mut(BEAD).unwrap().state = BeadState::Failed;
                    });
                },
                "all 1 worker slots are in use",
            ),
            (
                "manual",
                |w| w.update_entry(|entry| entry.state = BeadState::Manual),
                "is manual",
            ),
            (
                "verified",
                |w| w.update_entry(|entry| entry.state = BeadState::Verified),
                "is verified",
            ),
            (
                "escalated",
                |w| w.update_entry(|entry| entry.state = BeadState::Escalated),
                "waits for the operator",
            ),
            (
                "another branch",
                |w| {
                    git(&w.tree.path, &["checkout", "-q", "-b", "other"]);
                },
                "does not have the session branch",
            ),
        ];
        for (name, prepare, part) in table {
            let world = World::new();
            prepare(&world);
            let (before, work) = (world.record(), world.work());
            let error = world.restart().await.unwrap_err().to_string();
            assert!(error.contains(part), "{name}: {error}");
            assert!(world.host.starts().is_empty(), "{name}");
            assert_eq!(world.record(), before, "{name}");
            assert_eq!(world.work(), work, "{name}");
        }
    }

    #[tokio::test]
    async fn a_restart_needs_the_claim_of_the_run() {
        let edits = [
            (
                BeadEdit {
                    assignee: Some("alice".to_owned()),
                    ..BeadEdit::default()
                },
                "alice has the bead",
            ),
            (
                BeadEdit {
                    status: Some(BeadStatus::Open),
                    assignee: Some(String::new()),
                    ..BeadEdit::default()
                },
                "does not have it in progress",
            ),
        ];
        for (edit, part) in edits {
            let world = World::new();
            world.beads.edit(&BeadId::new(BEAD), &edit).await.unwrap();
            let before = (world.record(), world.bead().await);
            let error = world.restart().await.unwrap_err().to_string();
            assert!(error.contains(part), "{error}");
            assert!(world.host.starts().is_empty());
            assert_eq!((world.record(), world.bead().await), before);
        }
        let world = World::new();
        let id = BeadId::new(BEAD);
        world.beads.close(&id, "done").await.unwrap();
        let before = world.record();
        let error = world.restart().await.unwrap_err().to_string();
        assert!(error.contains("Record a failed check first"), "{error}");
        assert_eq!(world.record(), before);
        assert!(world.host.starts().is_empty());
    }

    #[tokio::test]
    async fn a_change_after_the_finding_gives_an_error_and_changes_nothing() {
        let world = World::new();
        let seen = world.finding().await;
        let edit = BeadEdit {
            assignee: Some("alice".to_owned()),
            ..BeadEdit::default()
        };
        world.beads.edit(&BeadId::new(BEAD), &edit).await.unwrap();
        let before = (world.record(), world.bead().await);
        let steps = world.operator();
        let id = &world.id;
        let errors = [
            steps.restart(id, BEAD, &seen).await.unwrap_err(),
            steps.adopt(id, BEAD, &seen).await.unwrap_err(),
            steps.settle(id, BEAD, &seen).await.unwrap_err(),
        ];
        for error in errors {
            assert_eq!(
                error.to_string(),
                "the state of the bead x-1 changed, so bdm did nothing. Before: the worker is \
                 gone, and its worktree or its branch has work. Now: alice has the bead"
            );
        }
        assert!(world.host.starts().is_empty());
        assert_eq!((world.record(), world.bead().await), before);
    }

    #[tokio::test]
    async fn only_the_operator_recovers_a_run() {
        let world = World::new();
        let before = world.record();
        let caller = session(&before.coordinator_identity().unwrap());
        let (id, seen) = (&world.id, world.finding().await);
        let gone = CoordinatorFinding::Gone;
        for caller in [caller, StepCaller::Unknown("other".to_owned())] {
            let steps = world.steps(&caller);
            let errors = [
                steps.restart(id, BEAD, &seen).await.unwrap_err(),
                steps.adopt(id, BEAD, &seen).await.unwrap_err(),
                steps.settle(id, BEAD, &seen).await.unwrap_err(),
                steps.replace_coordinator(id, &gone).await.unwrap_err(),
                steps.takeover(id, BEAD, Utc::now()).await.unwrap_err(),
            ];
            for error in errors {
                let is_refused = match &caller {
                    StepCaller::Unknown(_) => {
                        matches!(error, DelegateError::UnknownCaller { .. })
                    }
                    _ => matches!(error, DelegateError::OperatorOnly { .. }),
                };
                assert!(is_refused, "{error}");
            }
        }
        assert_eq!(world.record(), before);
    }

    #[tokio::test]
    async fn no_action_recovers_a_deliver_run() {
        let world = World::new();
        let (id, seen) = (&world.id, world.finding().await);
        world
            .store
            .update(id, Utc::now(), |run| {
                run.mode = RunMode::Deliver;
                Ok(())
            })
            .unwrap();
        let before = (world.record(), world.bead().await);
        let steps = world.operator();
        let gone = CoordinatorFinding::Gone;
        let errors = [
            steps.restart(id, BEAD, &seen).await.unwrap_err(),
            steps.adopt(id, BEAD, &seen).await.unwrap_err(),
            steps.settle(id, BEAD, &seen).await.unwrap_err(),
            steps.replace_coordinator(id, &gone).await.unwrap_err(),
        ];
        for error in errors {
            assert!(
                matches!(error, DelegateError::DeliverRecovery { .. }),
                "{error}"
            );
        }
        assert!(world.host.starts().is_empty());
        assert_eq!((world.record(), world.bead().await), before);
    }

    #[tokio::test]
    async fn a_restart_that_fails_keeps_the_work_and_the_claim() {
        for exits_at_once in [false, true] {
            let world = World::new();
            let work = world.work();
            if exits_at_once {
                *world.host.exits_at_once.lock().unwrap() = true;
            } else {
                *world.host.fail_start.lock().unwrap() = Some("no pane".to_owned());
            }
            let error = world.restart().await.unwrap_err().to_string();
            assert!(error.contains("the worker did not start"), "{error}");
            let entry = world.entry();
            assert_eq!(entry.state, BeadState::Failed);
            assert_eq!(entry.attempts, 2);
            assert_eq!(entry.history[1].phase, AttemptPhase::Failed);
            assert_eq!(entry.session.as_deref(), Some(WORKER));
            assert_eq!(world.bead().await.assignee.as_deref(), Some(CLAIMANT));
            assert_eq!(world.work(), work);
            // The bead can start again only below the limit of attempts.
            assert_eq!(
                world.finding().await,
                Finding::WorkerGone { has_work: true }
            );
            assert!(world.restart().await.is_err());
            world.update(|run| run.limits.max_attempts = 3);
            *world.host.exits_at_once.lock().unwrap() = false;
            world.restart().await.unwrap();
            assert_eq!(world.work(), work);
        }
    }

    #[tokio::test]
    async fn an_interrupted_restart_is_adopted_and_does_not_start_again() {
        let world = World::new();
        let seen = world.finding().await;
        let steps = world.operator();
        world.crash(steps.restart(&world.id, BEAD, &seen)).await;
        let seen = world.finding().await;
        assert!(
            matches!(
                &seen,
                Finding::Interrupted {
                    worker: InterruptedWorker::Certain(_),
                    ..
                }
            ),
            "{seen:?}"
        );
        let before = world.record();
        assert!(world.restart().await.is_err());
        assert!(world.settle().await.is_err());
        assert_eq!(world.record(), before);
        let base = world.entry().history[0].base_commit.clone();
        let worker = world.adopt().await.unwrap();
        assert_eq!(world.host.starts(), [WORKER]);
        let entry = world.entry();
        assert_eq!(entry.identity(), Some(worker.session));
        assert_eq!(entry.attempts, 2);
        assert_eq!(entry.history[1].phase, AttemptPhase::Launched);
        assert_eq!(entry.history[1].base_commit, base);
        assert_eq!(world.finding().await, Finding::Working);
    }

    #[tokio::test]
    async fn an_interrupted_restart_without_a_worker_keeps_the_claim() {
        let world = World::new();
        let seen = world.finding().await;
        let steps = world.operator();
        world.crash(steps.restart(&world.id, BEAD, &seen)).await;
        world.host.sessions.lock().unwrap().clear();
        let settled = world.settle().await.unwrap();
        assert_eq!(settled.state, BeadState::Failed);
        assert!(!settled.released);
        assert_eq!(world.bead().await.assignee.as_deref(), Some(CLAIMANT));
        assert_eq!(
            world.finding().await,
            Finding::WorkerGone { has_work: true }
        );
    }

    #[tokio::test]
    async fn a_launch_is_adopted_after_the_checks_of_a_start() {
        let world = World::new();
        world.interrupt(AttemptPhase::Launching);
        world.host.add(WORKER, BEAD, Some(world.tree.clone()));
        *world.host.adoption.lock().unwrap() = Err("other commits".to_owned());
        let before = world.record();
        let error = world.adopt().await.unwrap_err().to_string();
        assert!(error.contains("other commits"), "{error}");
        assert_eq!(world.record(), before);
        *world.host.adoption.lock().unwrap() = Ok(());
        // The owner of the worker is the coordinator before the replacement.
        world.replace().await.unwrap();
        let worker = world.adopt().await.unwrap();
        let entry = world.entry();
        assert_eq!(entry.session.as_deref(), Some(WORKER));
        assert_eq!(entry.sessions, [WORKER]);
        assert_eq!(entry.identity(), Some(worker.session));
        assert_eq!(entry.worktree.as_ref(), Some(&world.tree.path));
        assert_eq!(world.finding().await, Finding::Working);
    }

    #[tokio::test]
    async fn an_uncertain_worker_is_not_adopted_and_not_settled() {
        let world = World::new();
        world.interrupt(AttemptPhase::Launching);
        world.host.add(WORKER, BEAD, Some(world.tree.clone()));
        world.host.change(WORKER, |session| session.owner = None);
        let before = (world.record(), world.bead().await);
        assert!(world.adopt().await.is_err());
        assert!(world.settle().await.is_err());
        assert_eq!((world.record(), world.bead().await), before);
    }

    #[tokio::test]
    async fn a_settled_start_releases_only_the_claim_of_the_run() {
        use AttemptPhase::{Claimed, Claiming, Launching};
        let changed = |bead: &mut Bead| bead.updated_at = Utc::now() + TimeDelta::minutes(1);
        type Change = fn(&mut Bead);
        let table: Vec<(&str, AttemptPhase, Change, BeadState, bool)> = vec![
            ("claimed", Claimed, |_| {}, BeadState::Failed, true),
            ("launching", Launching, |_| {}, BeadState::Failed, true),
            // The operator has the same actor as the run.
            ("claiming", Claiming, |_| {}, BeadState::Escalated, false),
            ("later", Launching, changed, BeadState::Escalated, false),
            (
                "free",
                Claiming,
                |bead| (bead.status, bead.assignee) = (BeadStatus::Open, None),
                BeadState::Failed,
                false,
            ),
            (
                "closed",
                Launching,
                |bead| bead.status = BeadStatus::Closed,
                BeadState::Escalated,
                false,
            ),
            (
                "claim of another person",
                Launching,
                |bead| bead.assignee = Some("alice".to_owned()),
                BeadState::Escalated,
                false,
            ),
        ];
        for (name, phase, change, state, released) in table {
            let mut world = World::new();
            world.interrupt(phase);
            world.host.sessions.lock().unwrap().clear();
            let mut bead = claimed(CLAIMANT);
            change(&mut bead);
            world.beads = FakeBeadsClient::with_beads(vec![bead]);
            let before = world.bead().await;
            let settled = world.settle().await.unwrap();
            assert_eq!(
                (settled.state, settled.released),
                (state, released),
                "{name}"
            );
            let entry = world.entry();
            assert_eq!(entry.state, state, "{name}");
            assert_eq!(entry.note, settled.note, "{name}");
            assert!(
                entry.note.is_some() && entry.open_attempt().is_none(),
                "{name}"
            );
            let after = world.bead().await;
            if released {
                assert_eq!(after.status, BeadStatus::Open, "{name}");
                assert_eq!(after.assignee.filter(|a| !a.is_empty()), None, "{name}");
            } else {
                assert_eq!(after, before, "{name}");
            }
            assert!(world.host.starts().is_empty(), "{name}");
        }
    }

    #[tokio::test]
    async fn a_release_that_fails_changes_no_record() {
        let world = World::new();
        world.interrupt(AttemptPhase::Claimed);
        world.host.sessions.lock().unwrap().clear();
        let before = world.record();
        world
            .beads
            .fail_next(FakeOp::ReleaseClaim, BeadsError::Closed);
        assert!(matches!(
            world.settle().await,
            Err(DelegateError::Beads(BeadsError::Closed))
        ));
        assert_eq!(world.record(), before);
        world.settle().await.unwrap();
    }

    #[tokio::test]
    async fn an_abandoned_claim_is_released_only_when_it_is_of_the_run() {
        for (phase, state) in [
            (Some(AttemptPhase::Failed), BeadState::Failed),
            (None, BeadState::Escalated),
        ] {
            let world = World::new();
            world.host.sessions.lock().unwrap().clear();
            world.update_entry(|entry| {
                entry.session = None;
                entry.state = BeadState::Failed;
                entry.history.clear();
                let attempt =
                    phase.map(|phase| Attempt::new(1, AttemptKind::Start, phase, Utc::now()));
                entry.history.extend(attempt);
            });
            assert_eq!(world.finding().await, Finding::AbandonedClaim);
            let settled = world.settle().await.unwrap();
            assert_eq!(settled.state, state);
            assert_eq!(settled.released, state == BeadState::Failed);
        }
    }

    #[tokio::test]
    async fn a_settled_prompt_counts_as_sent_at_the_time_of_the_intent() {
        let world = World::new();
        let at = Utc::now();
        world.update_entry(|entry| {
            entry.attempts = 2;
            let intent = Attempt {
                session: entry.identity(),
                ..Attempt::new(2, AttemptKind::Retry, AttemptPhase::Prompting, at)
            };
            entry.history.push(intent);
        });
        let settled = world.settle().await.unwrap();
        assert_eq!(settled.state, BeadState::Running);
        let entry = world.entry();
        assert_eq!(entry.attempts, 2);
        assert_eq!(entry.history[1].phase, AttemptPhase::Prompted);
        assert_eq!(entry.history[1].phase_at, at);
    }

    #[tokio::test]
    async fn a_manual_bead_stays_manual() {
        let world = World::new();
        let (steps, id, now) = (world.operator(), &world.id, Utc::now());
        let seen = world.finding().await;
        steps.takeover(id, BEAD, now).await.unwrap();
        let manual = world.entry();
        let is_refused = |error: DelegateError| {
            let state = BeadState::Manual;
            assert!(
                matches!(&error, DelegateError::WrongState { state: found, .. } if *found == state),
                "{error}"
            );
        };
        for _ in 0..2 {
            let note = "why".to_owned();
            is_refused(steps.escalate(id, BEAD, note, now).await.unwrap_err());
            is_refused(steps.retry(id, BEAD, "more", now).await.unwrap_err());
            is_refused(steps.restart(id, BEAD, &seen).await.unwrap_err());
            is_refused(steps.adopt(id, BEAD, &seen).await.unwrap_err());
            is_refused(steps.settle(id, BEAD, &seen).await.unwrap_err());
            pause(&world.store, id, now).await.unwrap();
            resume(&world.store, id, now).await.unwrap();
            world.replace().await.unwrap();
            steps.takeover(id, BEAD, now).await.unwrap();
            let wanted = [BEAD.to_owned()];
            assert!(
                steps
                    .dispatch(id, &wanted, now)
                    .await
                    .unwrap()
                    .started
                    .is_empty()
            );
            assert_eq!(world.entry(), manual);
            let name = world.record().coordinator_session.unwrap();
            world.host.change(&name, |s| s.in_tmux = false);
        }
        assert_eq!(world.finding().await, Finding::Manual);
    }

    #[tokio::test]
    async fn a_verified_bead_never_starts_again() {
        let world = World::new();
        world.update_entry(|entry| {
            entry.state = BeadState::Verified;
            let head = git(&world.tree.path, &["rev-parse", "HEAD"]);
            entry.commit = Some(head);
            entry.history[0].check = Some(AttemptCheck {
                outcome: CheckOutcome::Passed,
                at: Utc::now(),
            });
        });
        let verified = world.entry();
        let (steps, id, now) = (world.operator(), &world.id, Utc::now());
        // Also after the bead is open again in bd.
        let release = BeadEdit {
            status: Some(BeadStatus::Open),
            assignee: Some(String::new()),
            ..BeadEdit::default()
        };
        for edit in [None, Some(release)] {
            if let Some(edit) = edit {
                world.beads.edit(&BeadId::new(BEAD), &edit).await.unwrap();
            }
            let seen = world.finding().await;
            assert!(steps.restart(id, BEAD, &seen).await.is_err());
            assert!(steps.adopt(id, BEAD, &seen).await.is_err());
            assert!(steps.settle(id, BEAD, &seen).await.is_err());
            assert!(steps.retry(id, BEAD, "more", now).await.is_err());
            let wanted = [BEAD.to_owned()];
            assert!(
                steps
                    .dispatch(id, &wanted, now)
                    .await
                    .unwrap()
                    .started
                    .is_empty()
            );
        }
        assert!(world.host.starts().is_empty());
        assert_eq!(world.entry(), verified);
    }

    #[tokio::test]
    async fn a_paused_run_stays_paused_after_a_replacement() {
        let world = World::new();
        pause(&world.store, &world.id, Utc::now()).await.unwrap();
        let run = world.replace().await.unwrap();
        assert_eq!(run.state, crate::delegate::RunState::Paused);
        assert!(world.restart().await.is_err());
        assert_eq!(world.host.starts().len(), 1);
    }
}

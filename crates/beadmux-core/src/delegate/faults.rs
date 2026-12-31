//! Complete sequences of a run with a fault: a step stops before or after an
//! external action, all state in memory is lost, and the operator recovers the
//! run. The single actions have their tests in [`super::recover`].
//!
//! [`Test::check`] has the rules that hold after each step of a sequence.

use std::collections::BTreeMap;
use std::ops::{Deref, DerefMut};
use std::path::PathBuf;

use beadmux_beads::fake::dependency;
use beadmux_beads::{BeadDetail, BeadEdit, BeadId, BeadStatus, BeadsClient, DepKind};
use chrono::TimeDelta;

use super::dispatch::{Checks, DispatchReport, RetryReport, WorkerHost, handoff, pause, resume};
use super::fixture::{BEAD, CLAIMANT, COORDINATOR, Point, Stop, WORKER, World, git, session};
use super::outcome::WorkerOutcome;
use super::reconcile::{Action, CoordinatorFinding, Finding, InterruptedWorker, VerifiedChange};
use super::route::Tasks;
use super::run::{AttemptPhase, BeadEntry, BeadState, BranchRelease, RunStore, SessionIdentity};
use super::select::{
    HoldReason, HostMerge, ManualBlocker, OpenBlocker, SeparateWork, UnmergedBranch, UnmergedWork,
};
use super::{DelegateError, Result, RunState};
use crate::session::model::AgentStatus;

const SECOND: &str = "x-2";
const DEPENDENT: &str = "x-3";
const NEW_COORDINATOR: &str = "bdm-root-repo-2";

/// A world with a list of all that a recovery must keep.
struct Test {
    world: World,
    /// Each commit with its bead.
    commits: Vec<(String, String)>,
    /// Each file with its content.
    files: BTreeMap<PathBuf, String>,
    /// The beads that another person has.
    others: Vec<BeadDetail>,
    /// The entry of each verified or manual bead, and the starts and the
    /// prompts of its worker.
    done: BTreeMap<String, (BeadEntry, usize)>,
}

impl Deref for Test {
    type Target = World;

    fn deref(&self) -> &World {
        &self.world
    }
}

impl DerefMut for Test {
    fn deref_mut(&mut self) -> &mut World {
        &mut self.world
    }
}

fn worker(bead: &str) -> String {
    format!("bdm-{bead}")
}

fn interrupted(phase: AttemptPhase) -> Finding {
    Finding::Interrupted {
        phase,
        worker: InterruptedWorker::None,
    }
}

fn started(report: &DispatchReport) -> Vec<&str> {
    report.started.iter().map(|s| s.bead.as_str()).collect()
}

fn is_free(bead: &BeadDetail) -> bool {
    bead.status == BeadStatus::Open && bead.assignee.is_none()
}

fn is_of_run(bead: &BeadDetail) -> bool {
    bead.status == BeadStatus::InProgress && bead.assignee.as_deref() == Some(CLAIMANT)
}

impl Test {
    async fn new(max_workers: u8, max_attempts: u8) -> Test {
        Test {
            world: World::fresh(max_workers, max_attempts).await,
            commits: Vec::new(),
            files: BTreeMap::new(),
            others: Vec::new(),
            done: BTreeMap::new(),
        }
    }

    /// The run after its first dispatch with one worker.
    async fn with_worker(max_attempts: u8) -> Test {
        let test = Test::new(1, max_attempts).await;
        assert_eq!(started(&test.dispatch().await), [BEAD]);
        test
    }

    /// The process of `bdm` ends, and a new one opens the run later.
    fn reopen(&mut self) {
        self.world.store = RunStore::new(self.store.dir().to_path_buf());
        self.later();
    }

    fn later(&self) {
        self.host.machine.skip(TimeDelta::minutes(5));
    }

    /// The step stops at `stop`, and a new process of `bdm` opens the run.
    async fn dispatch_stops(&mut self, stop: Stop) {
        let now = self.host.now();
        let step = self.world.operator();
        let tasks = Tasks::new();
        let step = step.dispatch(&self.world.id, &[], &tasks, now);
        self.world.crash_at(stop, step).await;
        self.reopen();
        self.check().await;
    }

    async fn dispatch(&self) -> DispatchReport {
        let now = self.host.now();
        let done = self
            .operator()
            .dispatch(&self.id, &[], &Tasks::new(), now)
            .await;
        done.unwrap()
    }

    async fn verify(&self, bead: &str, checks: Checks) -> Result<BeadState> {
        let (steps, now) = (self.operator(), self.host.now());
        let done = steps.verify(&self.id, bead, checks, None, now).await;
        done.map(|report| report.state)
    }

    async fn retry(&self, bead: &str) -> Result<RetryReport> {
        let (steps, now) = (self.operator(), self.host.now());
        steps.retry(&self.id, bead, "More.", now).await
    }

    fn passed(&self, bead: &str) -> Checks {
        Checks::Passed {
            commit: self.head(bead),
        }
    }

    fn head(&self, bead: &str) -> String {
        git(&self.host.repo, &["rev-parse", &format!("bead/{bead}")])
    }

    fn tree_of(&self, bead: &str) -> PathBuf {
        self.host.repo.join(".bdm/worktrees").join(worker(bead))
    }

    /// Somebody writes a file in the worktree of `bead` and does not commit.
    fn edit(&mut self, bead: &str, name: &str, text: &str) {
        let path = self.tree_of(bead).join(name);
        std::fs::write(&path, text).unwrap();
        self.files.insert(path, text.to_owned());
    }

    /// Somebody makes a commit with a new file in the worktree of `bead`.
    fn commit(&mut self, bead: &str, name: &str) -> String {
        self.edit(bead, name, name);
        let tree = self.tree_of(bead);
        git(&tree, &["add", name]);
        git(&tree, &["commit", "-q", "-m", name]);
        let head = self.head(bead);
        self.commits.push((bead.to_owned(), head.clone()));
        head
    }

    async fn close(&self, bead: &str) {
        let closed = self.beads.close(&BeadId::new(bead), "done").await;
        closed.unwrap();
    }

    /// The worker of `bead` commits, writes its result and closes its bead.
    async fn complete(&mut self, bead: &str, name: &str) {
        self.later();
        self.commit(bead, name);
        self.host.report(&worker(bead));
        self.close(bead).await;
        self.later();
    }

    /// Another person takes `bead` and closes it or not.
    async fn taken_by_alice(&mut self, bead: &str, status: BeadStatus) {
        let edit = BeadEdit {
            assignee: Some("alice".to_owned()),
            status: Some(BeadStatus::InProgress),
            ..BeadEdit::default()
        };
        self.beads.edit(&BeadId::new(bead), &edit).await.unwrap();
        if status == BeadStatus::Closed {
            self.close(bead).await;
        }
        let taken = self.bead_of(bead).await;
        self.others.push(taken);
        self.later();
    }

    /// The result of `bead` is complete. The check passes, and the bead is
    /// done.
    async fn pass(&mut self, bead: &str) {
        let commit = self.head(bead);
        assert_eq!(self.finding_of(bead).await, Finding::Complete { commit });
        let state = self.verify(bead, self.passed(bead)).await.unwrap();
        assert_eq!(state, BeadState::Verified);
        assert_eq!(self.finding_of(bead).await, Finding::Verified);
        self.is_done(bead);
        self.check().await;
    }

    async fn take_over(&mut self, bead: &str) {
        let now = self.host.now();
        let done = self.operator().takeover(&self.id, bead, now).await;
        done.unwrap();
        self.is_done(bead);
        self.check().await;
    }

    /// From now on, the run must not change `bead`.
    fn is_done(&mut self, bead: &str) {
        let known = (self.entry_of(bead), self.uses(bead));
        self.done.insert(bead.to_owned(), known);
    }

    /// The number of starts and prompts of the worker of `bead`.
    fn uses(&self, bead: &str) -> usize {
        let all = [self.host.starts(), self.host.prompts()].concat();
        all.iter().filter(|name| **name == worker(bead)).count()
    }

    fn worker_starts(&self) -> Vec<String> {
        let mut starts = self.host.starts();
        starts.retain(|name| !name.starts_with(COORDINATOR));
        starts
    }

    async fn settle_bead(&self, bead: &str) -> (BeadState, bool) {
        let seen = self.finding_of(bead).await;
        let settled = self.operator().settle(&self.id, bead, &seen).await;
        let settled = settled.unwrap();
        self.check().await;
        (settled.state, settled.released)
    }

    /// The rules that hold at each time:
    ///
    /// - One live worker for each bead, and one live coordinator.
    /// - No commit and no edit is lost.
    /// - The bead of another person does not change.
    /// - A verified bead and a manual bead get no start and no prompt, and
    ///   their entry stays.
    /// - The operator has an action or a reason for each bead.
    async fn check(&self) {
        for bead in [BEAD, SECOND, DEPENDENT, ""] {
            let live = self.host.live_on(bead);
            assert!(live.len() <= 1, "{bead}: {live:?}");
        }
        for (bead, commit) in &self.commits {
            let branch = format!("bead/{bead}");
            let args = ["merge-base", "--is-ancestor", commit, &branch];
            git(&self.host.repo, &args);
        }
        for (path, text) in &self.files {
            assert_eq!(&std::fs::read_to_string(path).unwrap(), text, "{path:?}");
        }
        for bead in &self.others {
            assert_eq!(&self.bead_of(bead.id.as_str()).await, bead);
        }
        for (bead, known) in &self.done {
            assert_eq!(&(self.entry_of(bead), self.uses(bead)), known, "{bead}");
        }
        let before = self.record();
        let found = self.operator().reconcile(&self.id).await.unwrap();
        assert_eq!(self.record(), before);
        for report in &found.beads {
            let entry = &before.beads[&report.bead];
            let has_attempt = entry.attempts < before.limits.max_attempts;
            let has_way = match &report.finding {
                Finding::Manual | Finding::Verified | Finding::Working => true,
                Finding::Escalated => entry.note.is_some(),
                Finding::Unknown(fact) => panic!("{}: {fact:?}", report.bead),
                _ => report.actions.iter().any(|a| *a != Action::Takeover) || !has_attempt,
            };
            assert!(has_way, "{report:?}");
        }
    }
}

fn assert_refused<T: std::fmt::Debug>(result: Result<T>, part: &str) {
    let error = result.unwrap_err().to_string();
    assert!(error.contains(part), "{error}");
}

// The claim.

#[tokio::test]
async fn a_stop_before_the_claim_leaves_a_free_bead_that_starts_again() {
    let mut test = Test::new(1, 2).await;
    test.dispatch_stops(Stop::Before(Point::Claim)).await;
    assert_eq!(test.finding().await, interrupted(AttemptPhase::Claiming));
    assert!(is_free(&test.bead().await));
    // Nothing starts before the operator settles the step.
    assert!(test.dispatch().await.started.is_empty());

    assert_eq!(test.settle_bead(BEAD).await, (BeadState::Failed, false));
    assert_eq!(test.finding().await, Finding::LaunchFailed);
    let report = test.dispatch().await;
    assert_eq!(started(&report), [BEAD]);
    // The claim that did not occur counts no attempt.
    assert_eq!(report.started[0].attempt, 1);
    test.complete(BEAD, "one").await;
    test.pass(BEAD).await;
    assert_eq!(test.worker_starts(), [WORKER]);
}

#[tokio::test]
async fn a_stop_after_the_claim_keeps_the_claim_for_the_operator() {
    let mut test = Test::new(1, 2).await;
    test.dispatch_stops(Stop::After(Point::Claim)).await;
    assert_eq!(test.finding().await, interrupted(AttemptPhase::Claiming));
    // The operator has the same actor, so the claim is possibly not of the
    // run.
    let claimed = test.bead().await;
    assert!(is_of_run(&claimed));
    assert_eq!(test.settle_bead(BEAD).await, (BeadState::Escalated, false));
    assert_eq!(test.bead().await, claimed);
    // The run goes on with the other bead, and never with this one.
    assert_eq!(started(&test.dispatch().await), [SECOND]);
    test.take_over(BEAD).await;
    assert_eq!(test.bead().await, claimed);
}

#[tokio::test]
async fn a_claim_that_the_run_recorded_is_free_again_after_a_stop() {
    let mut test = Test::new(1, 2).await;
    test.dispatch_stops(Stop::Before(Point::Prepare)).await;
    assert_eq!(test.finding().await, interrupted(AttemptPhase::Claimed));
    assert!(is_of_run(&test.bead().await));
    assert_eq!(test.settle_bead(BEAD).await, (BeadState::Failed, true));
    assert!(is_free(&test.bead().await));
    let report = test.dispatch().await;
    assert_eq!(started(&report), [BEAD]);
    assert_eq!(report.started[0].attempt, 1);
    test.check().await;
}

#[tokio::test]
async fn another_person_can_claim_the_bead_of_a_stopped_step() {
    for stop in [
        Stop::Before(Point::Claim),
        Stop::Before(Point::Prepare),
        Stop::Before(Point::Session),
    ] {
        let mut test = Test::new(1, 2).await;
        test.dispatch_stops(stop).await;
        test.taken_by_alice(BEAD, BeadStatus::InProgress).await;
        let assignee = "alice".to_owned();
        assert_eq!(test.finding().await, Finding::ClaimedByOther { assignee });
        assert_eq!(test.settle_bead(BEAD).await, (BeadState::Escalated, false));
        assert_eq!(started(&test.dispatch().await), [SECOND], "{stop:?}");
        test.check().await;
    }
}

// The launch.

#[tokio::test]
async fn a_stop_before_the_session_starts_the_bead_again_with_the_next_attempt() {
    for point in [
        Stop::Before(Point::Worktree),
        Stop::After(Point::Worktree),
        Stop::Before(Point::Session),
    ] {
        let mut test = Test::new(1, 2).await;
        test.dispatch_stops(point).await;
        assert_eq!(test.finding().await, interrupted(AttemptPhase::Launching));
        assert!(test.dispatch().await.started.is_empty());
        assert_eq!(test.settle_bead(BEAD).await, (BeadState::Failed, true));
        let report = test.dispatch().await;
        assert_eq!(started(&report), [BEAD], "{point:?}");
        assert_eq!(report.started[0].attempt, 2);
        test.complete(BEAD, "one").await;
        test.pass(BEAD).await;
        assert_eq!(test.worker_starts(), [WORKER]);
    }
}

#[tokio::test]
async fn a_stop_after_the_launch_gives_the_run_its_live_worker_back() {
    let mut test = Test::new(1, 2).await;
    test.dispatch_stops(Stop::After(Point::Session)).await;
    // The live worker gets no second worker and no other step.
    assert!(test.dispatch().await.started.is_empty());
    assert!(test.restart().await.is_err());
    assert!(test.settle().await.is_err());
    assert!(test.retry(BEAD).await.is_err());
    assert!(is_of_run(&test.bead().await));
    test.adopt().await.unwrap();
    assert_eq!(test.finding().await, Finding::Working);
    test.complete(BEAD, "one").await;
    test.pass(BEAD).await;
    assert_eq!(test.worker_starts(), [WORKER]);
    assert_eq!(test.entry().attempts, 1);
}

#[tokio::test]
async fn a_worker_that_completed_after_the_stop_is_checked_and_not_started_again() {
    let mut test = Test::new(1, 2).await;
    test.dispatch_stops(Stop::After(Point::Session)).await;
    test.complete(BEAD, "one").await;
    test.host.reboot();
    test.reopen();
    test.check().await;
    // The result does not count before the run knows its worker.
    let refused = test.verify(BEAD, test.passed(BEAD)).await;
    assert!(matches!(refused, Err(DelegateError::NotReady { .. })));
    test.adopt().await.unwrap();
    test.pass(BEAD).await;
    assert_eq!(test.worker_starts(), [WORKER]);
}

#[tokio::test]
async fn a_failed_check_does_not_end_an_interrupted_launch() {
    let mut test = Test::new(1, 2).await;
    test.dispatch_stops(Stop::After(Point::Session)).await;
    // The coordinator lives, and it sees a bead without a worker.
    let before = test.record();
    let refused = test.verify(BEAD, Checks::Failed).await;
    assert_refused(refused, "a step stopped in the phase launching");
    assert_eq!(test.record(), before);
    // The slot is in use, because the worker lives.
    assert!(test.dispatch().await.started.is_empty());
    test.adopt().await.unwrap();
    test.complete(BEAD, "one").await;
    test.pass(BEAD).await;
}

#[tokio::test]
async fn the_commits_of_a_worker_without_a_record_stay() {
    let mut test = Test::new(1, 3).await;
    test.dispatch_stops(Stop::After(Point::Session)).await;
    test.commit(BEAD, "one");
    test.edit(BEAD, "a.txt", "edit\n");
    test.host.reboot();
    // bdm also lost its session records.
    test.host.remove(WORKER);
    test.reopen();
    test.check().await;
    assert_eq!(test.settle_bead(BEAD).await, (BeadState::Failed, true));
    // The branch has commits that the run does not know.
    let (steps, tasks, now) = (test.operator(), Tasks::new(), test.host.now());
    let wanted = [BEAD.to_owned()];
    let report = steps.dispatch(&test.id, &wanted, &tasks, now).await;
    let report = report.unwrap();
    assert!(report.started.is_empty());
    let reason = &report.held[0].reason;
    assert_eq!(reason.name(), "old_branch");
    assert!(reason.to_string().contains("bead/x-1 exists"));
    assert_eq!(test.finding().await, Finding::LaunchFailed);
    assert!(is_free(&test.bead().await));
    test.check().await;
}

#[tokio::test]
async fn a_stop_in_the_second_launch_keeps_the_first_worker() {
    let mut test = Test::new(2, 2).await;
    let first = test.operator();
    let wanted = [BEAD.to_owned()];
    let now = test.host.now();
    first
        .dispatch(&test.id, &wanted, &Tasks::new(), now)
        .await
        .unwrap();
    test.dispatch_stops(Stop::After(Point::Session)).await;
    assert_eq!(test.finding().await, Finding::Working);
    assert!(matches!(
        test.finding_of(SECOND).await,
        Finding::Interrupted { .. }
    ));
    let seen = test.finding_of(SECOND).await;
    let steps = test.operator();
    steps.adopt(&test.id, SECOND, &seen).await.unwrap();
    for bead in [SECOND, BEAD] {
        test.complete(bead, bead).await;
        test.pass(bead).await;
    }
    assert_eq!(test.worker_starts(), [WORKER, "bdm-x-2"]);
}

#[tokio::test]
async fn a_stop_in_the_release_of_a_failed_launch_loses_no_claim_and_no_bead() {
    for (stop, released) in [
        (Stop::Before(Point::Release), true),
        (Stop::After(Point::Release), false),
    ] {
        let mut test = Test::new(1, 2).await;
        *test.host.fail_start.lock().unwrap() = Some("no pane".to_owned());
        test.dispatch_stops(stop).await;
        assert_eq!(test.finding().await, interrupted(AttemptPhase::Launching));
        let settled = test.settle_bead(BEAD).await;
        assert_eq!(settled, (BeadState::Failed, released));
        assert!(is_free(&test.bead().await));
        assert_eq!(started(&test.dispatch().await), [BEAD]);
        assert_eq!(test.entry().attempts, 2);
        test.check().await;
    }
}

// The receipt of the result.

#[tokio::test]
async fn a_stop_before_the_result_keeps_the_commits_for_the_next_worker() {
    let mut test = Test::with_worker(2).await;
    let head = test.commit(BEAD, "one");
    test.host.reboot();
    test.reopen();
    test.check().await;
    assert_eq!(test.finding().await, Finding::WorkerGone { has_work: true });
    let refused = test.verify(BEAD, test.passed(BEAD)).await;
    assert!(matches!(refused, Err(DelegateError::NotReady { .. })));
    test.restart().await.unwrap();
    assert_eq!(test.head(BEAD), head);
    test.complete(BEAD, "two").await;
    test.pass(BEAD).await;
}

#[tokio::test]
async fn a_result_without_a_closed_bead_is_not_complete() {
    for reboot in [false, true] {
        let mut test = Test::with_worker(2).await;
        test.commit(BEAD, "one");
        test.host.report(WORKER);
        if reboot {
            test.host.reboot();
        }
        test.reopen();
        test.check().await;
        let expected = match reboot {
            true => Finding::WorkerGone { has_work: true },
            false => Finding::Incomplete(WorkerOutcome::BeadNotClosed {
                status: BeadStatus::InProgress,
            }),
        };
        assert_eq!(test.finding().await, expected);
        assert!(test.verify(BEAD, test.passed(BEAD)).await.is_err());
        // The operator examines the work and closes the bead.
        test.close(BEAD).await;
        test.pass(BEAD).await;
        assert_eq!(test.worker_starts(), [WORKER]);
    }
}

#[tokio::test]
async fn a_stop_in_the_check_after_the_result_does_no_work_again() {
    for reboot in [false, true] {
        let mut test = Test::with_worker(2).await;
        test.complete(BEAD, "one").await;
        let (steps, now) = (test.operator(), test.host.now());
        let checks = test.passed(BEAD);
        let step = steps.verify(&test.id, BEAD, checks, None, now);
        test.crash_at(Stop::After(Point::Facts), step).await;
        if reboot {
            test.host.reboot();
        }
        test.reopen();
        test.check().await;
        assert!(test.dispatch().await.started.is_empty());
        test.pass(BEAD).await;
        assert_eq!(test.worker_starts(), [WORKER]);
    }
}

// The completion.

#[tokio::test]
async fn a_verified_bead_stays_verified_and_its_dependent_bead_starts() {
    let mut test = Test::with_worker(2).await;
    test.complete(BEAD, "one").await;
    test.pass(BEAD).await;
    let verified = test.head(BEAD);
    test.host.reboot();
    test.reopen();
    test.check().await;
    test.replace().await.unwrap();
    let only = [DEPENDENT.to_owned(), BEAD.to_owned()];
    let steps = test.operator();
    let report = steps
        .dispatch(&test.id, &only, &Tasks::new(), test.host.now())
        .await;
    assert_eq!(started(&report.unwrap()), [DEPENDENT]);
    assert_eq!(test.head(DEPENDENT), verified);
    test.complete(DEPENDENT, "three").await;
    test.pass(DEPENDENT).await;
    assert_eq!(test.worker_starts(), [WORKER, "bdm-x-3"]);
}

#[tokio::test]
async fn a_stop_in_a_failed_check_is_never_a_success() {
    for stop in [
        Stop::Before(Point::SetStatus),
        Stop::After(Point::SetStatus),
    ] {
        let mut test = Test::with_worker(2).await;
        test.complete(BEAD, "one").await;
        let (steps, now) = (test.operator(), test.host.now());
        let step = steps.verify(&test.id, BEAD, Checks::Failed, None, now);
        test.crash_at(stop, step).await;
        test.reopen();
        test.check().await;
        let is_open_again = stop == Stop::After(Point::SetStatus);
        assert_eq!(is_of_run(&test.bead().await), is_open_again);
        if is_open_again {
            // The check that found the problem cannot become a success.
            let refused = test.verify(BEAD, test.passed(BEAD)).await;
            assert!(matches!(refused, Err(DelegateError::NotReady { .. })));
        }
        let state = test.verify(BEAD, Checks::Failed).await.unwrap();
        assert_eq!(state, BeadState::Failed);
        assert!(is_of_run(&test.bead().await));
        assert_eq!(test.finding().await, Finding::CheckFailed);
        let sent = test.retry(BEAD).await.unwrap();
        assert!(matches!(sent, RetryReport::Sent { attempt: 2, .. }));
        test.complete(BEAD, "two").await;
        test.pass(BEAD).await;
        assert_eq!(test.worker_starts(), [WORKER]);
    }
}

#[tokio::test]
async fn a_stop_in_a_settle_is_settled_again() {
    for stop in [Stop::Before(Point::Release), Stop::After(Point::Release)] {
        let mut test = Test::new(1, 2).await;
        test.dispatch_stops(Stop::Before(Point::Session)).await;
        let seen = test.finding().await;
        let steps = test.operator();
        test.crash_at(stop, steps.settle(&test.id, BEAD, &seen))
            .await;
        test.reopen();
        test.check().await;
        let is_released = stop == Stop::After(Point::Release);
        assert_eq!(is_free(&test.bead().await), is_released);
        let settled = test.settle_bead(BEAD).await;
        assert_eq!(settled, (BeadState::Failed, !is_released));
        assert!(is_free(&test.bead().await));
        assert_eq!(started(&test.dispatch().await), [BEAD]);
    }
}

#[tokio::test]
async fn a_claim_after_a_stopped_settle_is_not_released() {
    let mut test = Test::new(1, 2).await;
    test.dispatch_stops(Stop::Before(Point::Session)).await;
    let seen = test.finding().await;
    let steps = test.operator();
    let step = steps.settle(&test.id, BEAD, &seen);
    test.crash_at(Stop::After(Point::Release), step).await;
    test.reopen();
    // The operator claims the bead by hand. The actor is the claimant.
    let id = BeadId::new(BEAD);
    assert!(test.beads.claim_unassigned(&id, CLAIMANT).await.unwrap());
    let claimed = test.bead().await;
    assert_eq!(test.settle_bead(BEAD).await, (BeadState::Escalated, false));
    assert_eq!(test.bead().await, claimed);
}

// The prompt of a retry and the restart.

#[tokio::test]
async fn an_old_result_does_not_pass_after_a_stopped_retry() {
    for stop in [Stop::Before(Point::Prompt), Stop::After(Point::Prompt)] {
        let mut test = Test::with_worker(3).await;
        test.complete(BEAD, "one").await;
        // The coordinator wants more before it records a check, so the bead
        // is still closed.
        let (steps, now) = (test.operator(), test.host.now());
        let step = steps.retry(&test.id, BEAD, "More.", now);
        test.crash_at(stop, step).await;
        test.reopen();
        test.check().await;
        let is_sent = stop == Stop::After(Point::Prompt);
        assert_eq!(test.host.prompts().len(), usize::from(is_sent));
        // The turn ends without a new result, for example after an error.
        test.host
            .change(WORKER, |session| session.status = AgentStatus::Idle);
        let before = test.record();
        let refused = test.verify(BEAD, test.passed(BEAD)).await;
        assert_refused(refused, "older than the last attempt");
        assert_eq!(test.record(), before);
        assert_eq!(test.settle_bead(BEAD).await, (BeadState::Running, false));
        assert_eq!(test.finding().await, Finding::StaleResult);
        let refused = test.verify(BEAD, test.passed(BEAD)).await;
        assert_refused(refused, "older than the last attempt");
        // The prompt counted, and a new one completes the work.
        let sent = test.retry(BEAD).await.unwrap();
        assert!(matches!(sent, RetryReport::Sent { attempt: 3, .. }));
        test.complete(BEAD, "two").await;
        test.pass(BEAD).await;
        assert_eq!(test.worker_starts(), [WORKER]);
    }
}

#[tokio::test]
async fn a_stopped_retry_before_a_reboot_keeps_the_work_for_a_restart() {
    let mut test = Test::with_worker(3).await;
    test.complete(BEAD, "one").await;
    test.verify(BEAD, Checks::Failed).await.unwrap();
    let (steps, now) = (test.operator(), test.host.now());
    let step = steps.retry(&test.id, BEAD, "More.", now);
    test.crash_at(Stop::After(Point::Prompt), step).await;
    test.edit(BEAD, "new.txt", "new\n");
    test.host.reboot();
    test.reopen();
    test.check().await;
    assert_eq!(test.settle_bead(BEAD).await, (BeadState::Running, false));
    assert_eq!(test.finding().await, Finding::WorkerGone { has_work: true });
    test.restart().await.unwrap();
    assert_eq!(test.entry().attempts, 3);
    test.commit(BEAD, "new.txt");
    test.complete(BEAD, "two").await;
    test.pass(BEAD).await;
    assert_eq!(test.worker_starts(), [WORKER, WORKER]);
}

#[tokio::test]
async fn an_escalated_bead_stays_escalated_after_a_settle() {
    // The attempts are spent when the prompt stops.
    let mut test = Test::with_worker(2).await;
    test.complete(BEAD, "one").await;
    test.verify(BEAD, Checks::Failed).await.unwrap();
    let (steps, now) = (test.operator(), test.host.now());
    let step = steps.retry(&test.id, BEAD, "More.", now);
    test.crash_at(Stop::Before(Point::Prompt), step).await;
    test.reopen();
    let sent = test.retry(BEAD).await.unwrap();
    assert_eq!(sent, RetryReport::Escalated { attempts: 2 });
    let note = test.entry().note;
    assert_eq!(test.settle_bead(BEAD).await, (BeadState::Escalated, false));
    assert_eq!(test.entry().note, note);
    assert_eq!(test.finding().await, Finding::Escalated);

    // The coordinator escalates a bead whose launch stopped.
    let mut test = Test::new(1, 2).await;
    test.dispatch_stops(Stop::Before(Point::Session)).await;
    let (steps, now) = (test.operator(), test.host.now());
    let note = "No worker came.".to_owned();
    let step = steps.escalate(&test.id, BEAD, note.clone(), now);
    step.await.unwrap();
    assert_eq!(test.settle_bead(BEAD).await, (BeadState::Escalated, false));
    assert_eq!(test.entry().note, Some(note));
    assert!(is_of_run(&test.bead().await));
    // The run does not start the bead again.
    assert_eq!(started(&test.dispatch().await), [SECOND]);
}

#[tokio::test]
async fn a_stop_in_a_restart_starts_no_second_worker() {
    // The session did not start.
    let mut test = Test::with_worker(3).await;
    test.commit(BEAD, "one");
    test.edit(BEAD, "a.txt", "edit\n");
    test.host.reboot();
    let seen = test.finding().await;
    let steps = test.operator();
    let step = steps.restart(&test.id, BEAD, &seen);
    test.crash_at(Stop::Before(Point::Session), step).await;
    test.reopen();
    test.check().await;
    assert_eq!(test.finding().await, interrupted(AttemptPhase::Launching));
    assert_eq!(test.settle_bead(BEAD).await, (BeadState::Failed, false));
    assert!(is_of_run(&test.bead().await));

    // The session started.
    let seen = test.finding().await;
    let steps = test.operator();
    let step = steps.restart(&test.id, BEAD, &seen);
    test.crash_at(Stop::After(Point::Session), step).await;
    test.reopen();
    test.check().await;
    assert!(test.restart().await.is_err());
    test.adopt().await.unwrap();
    assert_eq!(test.entry().attempts, 3);
    git(&test.tree_of(BEAD), &["checkout", "-q", "a.txt"]);
    test.files.clear();
    test.complete(BEAD, "two").await;
    test.pass(BEAD).await;
    assert_eq!(test.worker_starts(), [WORKER, WORKER]);
}

// Two recovery attempts.

#[tokio::test]
async fn two_restarts_give_one_worker() {
    for at_once in [false, true] {
        let mut test = Test::with_worker(3).await;
        test.commit(BEAD, "one");
        test.host.reboot();
        test.reopen();
        let seen = test.finding().await;
        // Two processes have two stores.
        let other = RunStore::new(test.store.dir().to_path_buf());
        let (one, mut two) = (test.operator(), test.operator());
        two.store = &other;
        let (one, two) = if at_once {
            tokio::join!(
                one.restart(&test.id, BEAD, &seen),
                two.restart(&test.id, BEAD, &seen)
            )
        } else {
            let first = one.restart(&test.id, BEAD, &seen).await;
            (first, two.restart(&test.id, BEAD, &seen).await)
        };
        let refused = if one.is_ok() { two } else { one };
        assert!(
            matches!(refused, Err(DelegateError::StateChanged { .. })),
            "{refused:?}"
        );
        assert_eq!(test.worker_starts(), [WORKER, WORKER]);
        assert_eq!(test.entry().attempts, 2);
        // The next attempt sees the live worker.
        assert_refused(test.restart().await, "its worker lives");
        test.check().await;
    }
}

#[tokio::test]
async fn two_settles_and_two_adoptions_at_the_same_time_do_one_action() {
    let mut test = Test::new(1, 2).await;
    test.dispatch_stops(Stop::Before(Point::Session)).await;
    let seen = test.finding().await;
    let steps = test.operator();
    let (one, two) = tokio::join!(
        steps.settle(&test.id, BEAD, &seen),
        steps.settle(&test.id, BEAD, &seen)
    );
    assert_eq!(
        [one.is_ok(), two.is_ok()].iter().filter(|ok| **ok).count(),
        1
    );
    assert_eq!(test.entry().state, BeadState::Failed);
    test.check().await;

    test.dispatch_stops(Stop::After(Point::Session)).await;
    let seen = test.finding().await;
    let steps = test.operator();
    let (one, two) = tokio::join!(
        steps.adopt(&test.id, BEAD, &seen),
        steps.adopt(&test.id, BEAD, &seen)
    );
    assert_eq!(
        [one.is_ok(), two.is_ok()].iter().filter(|ok| **ok).count(),
        1
    );
    assert_eq!(test.entry().sessions, [WORKER]);
    assert_eq!(test.worker_starts(), [WORKER]);
    test.check().await;
}

#[tokio::test]
async fn a_recovery_and_a_dispatch_at_the_same_time_give_one_worker() {
    let mut test = Test::new(1, 3).await;
    test.dispatch_stops(Stop::Before(Point::Session)).await;
    let seen = test.finding().await;
    let (steps, now) = (test.operator(), test.host.now());
    let tasks = Tasks::new();
    let (settled, report) = tokio::join!(
        steps.settle(&test.id, BEAD, &seen),
        steps.dispatch(&test.id, &[], &tasks, now)
    );
    settled.unwrap();
    let mut count = report.unwrap().started.len();
    count += test.dispatch().await.started.len();
    assert_eq!(count, 1);
    test.check().await;
}

// The coordinator.

#[tokio::test]
async fn a_live_worker_continues_without_its_coordinator() {
    let mut test = Test::with_worker(2).await;
    let old = test.record().coordinator_identity().unwrap();
    test.host.exit(COORDINATOR);
    test.reopen();
    test.check().await;
    let work = test.entry();
    assert_eq!(test.coordinator_finding().await, CoordinatorFinding::Gone);
    assert_eq!(test.finding().await, Finding::Working);
    let run = test.replace().await.unwrap();
    let new = run.coordinator_identity().unwrap();
    assert_eq!(test.entry(), work);
    assert_eq!(test.host.live_on(BEAD), [WORKER]);

    // The new coordinator goes on with the worker of the old one.
    let (id, now) = (test.id.clone(), test.host.now());
    let caller = session(&new);
    let steps = test.steps(&caller);
    let report = steps.dispatch(&id, &[], &Tasks::new(), now).await.unwrap();
    assert!(report.started.is_empty());
    test.complete(BEAD, "one").await;

    // The old coordinator comes back and tries each step.
    let before = (test.record(), test.bead().await);
    let caller = session(&old);
    let steps = test.steps(&caller);
    let note = || "why".to_owned();
    let errors = [
        steps
            .dispatch(&id, &[], &Tasks::new(), now)
            .await
            .unwrap_err(),
        steps
            .verify(&id, BEAD, test.passed(BEAD), None, now)
            .await
            .unwrap_err(),
        steps
            .verify(&id, BEAD, Checks::Failed, None, now)
            .await
            .unwrap_err(),
        steps.retry(&id, BEAD, "More.", now).await.unwrap_err(),
        steps.escalate(&id, BEAD, note(), now).await.unwrap_err(),
        handoff(&test.store, &caller, &id, None, now)
            .await
            .unwrap_err(),
    ];
    for error in errors {
        let is_replaced = matches!(error, DelegateError::ReplacedCoordinator { .. });
        assert!(is_replaced, "{error}");
    }
    assert_eq!((test.record(), test.bead().await), before);
    assert!(test.host.prompts().is_empty());

    let caller = session(&new);
    let checks = test.passed(BEAD);
    let steps = test.steps(&caller);
    let now = test.host.now();
    steps.verify(&id, BEAD, checks, None, now).await.unwrap();
    test.is_done(BEAD);
    test.check().await;
    assert_eq!(test.worker_starts(), [WORKER]);
}

#[tokio::test]
async fn a_stop_in_a_replacement_gives_one_coordinator_and_keeps_the_worker() {
    for stop in [Stop::Before(Point::Session), Stop::After(Point::Session)] {
        let mut test = Test::with_worker(2).await;
        test.host.exit(COORDINATOR);
        let work = test.entry();
        let seen = test.coordinator_finding().await;
        let steps = test.operator();
        let step = steps.replace_coordinator(&test.id, &seen);
        test.crash_at(stop, step).await;
        test.reopen();
        test.check().await;
        if stop == Stop::After(Point::Session) {
            // The session that started is not a coordinator of the record.
            let stray = test.host.facts(NEW_COORDINATOR).await.identity.unwrap();
            let caller = session(&stray);
            let (steps, now) = (test.steps(&caller), test.host.now());
            let refused = steps.dispatch(&test.id, &[], &Tasks::new(), now).await;
            assert!(matches!(refused, Err(DelegateError::NotCoordinator { .. })));
            let refused = test.replace().await;
            assert!(matches!(refused, Err(DelegateError::CannotReplace { .. })));
            // The operator stops it.
            test.host.exit(NEW_COORDINATOR);
        }
        let run = test.replace().await.unwrap();
        assert_eq!(run.replaced.len(), 1);
        assert_eq!(test.host.live_on(""), [NEW_COORDINATOR]);
        assert_eq!(test.entry(), work);
        test.complete(BEAD, "one").await;
        test.pass(BEAD).await;
        assert_eq!(test.worker_starts(), [WORKER]);
    }
}

// The reboot.

#[tokio::test]
async fn the_operator_selects_what_starts_again_after_a_reboot() {
    let mut test = Test::new(2, 2).await;
    assert_eq!(started(&test.dispatch().await), [BEAD, SECOND]);
    for bead in [BEAD, SECOND] {
        test.commit(bead, "one");
        test.edit(bead, "a.txt", "edit\n");
        test.edit(bead, "new.txt", "new\n");
    }
    let heads = [test.head(BEAD), test.head(SECOND)];
    test.host.reboot();
    test.reopen();
    test.check().await;
    let gone = Finding::WorkerGone { has_work: true };
    assert_eq!(test.finding().await, gone);
    assert_eq!(test.finding_of(SECOND).await, gone);
    // Neither a read nor a new coordinator starts a worker.
    test.replace().await.unwrap();
    assert!(test.dispatch().await.started.is_empty());
    assert_eq!(test.worker_starts(), [WORKER, "bdm-x-2"]);

    test.restart().await.unwrap();
    assert_eq!(test.worker_starts(), [WORKER, "bdm-x-2", WORKER]);
    assert_eq!(test.finding().await, Finding::Working);
    assert_eq!(test.finding_of(SECOND).await, gone);
    assert_eq!([test.head(BEAD), test.head(SECOND)], heads);
    for bead in [BEAD, SECOND] {
        let status = git(&test.tree_of(bead), &["status", "--porcelain"]);
        assert_eq!(status, "M a.txt\n?? new.txt");
    }
    test.check().await;
}

#[tokio::test]
async fn a_closed_bead_without_a_session_record_can_start_again() {
    let mut test = Test::with_worker(2).await;
    test.complete(BEAD, "one").await;
    let head = test.head(BEAD);
    test.host.reboot();
    test.host.remove(WORKER);
    test.reopen();
    test.check().await;
    // Without the result, the work is not a success.
    assert_eq!(test.finding().await, Finding::WorkerGone { has_work: true });
    assert!(test.verify(BEAD, test.passed(BEAD)).await.is_err());
    assert_refused(test.restart().await, "Record a failed check first");
    test.verify(BEAD, Checks::Failed).await.unwrap();
    assert!(is_of_run(&test.bead().await));
    test.check().await;
    assert_eq!(test.finding().await, Finding::WorkerGone { has_work: true });
    test.restart().await.unwrap();
    assert_eq!(test.head(BEAD), head);
    test.complete(BEAD, "two").await;
    test.pass(BEAD).await;
}

// A manual change.

#[tokio::test]
async fn a_bead_that_another_person_takes_in_a_pause_gets_no_work_of_the_run() {
    for status in [BeadStatus::InProgress, BeadStatus::Closed] {
        let mut test = Test::with_worker(3).await;
        test.complete(BEAD, "one").await;
        pause(&test.store, &test.id, test.host.now()).await.unwrap();
        test.taken_by_alice(BEAD, status).await;
        test.reopen();
        test.check().await;
        let refused = test.retry(BEAD).await;
        assert!(matches!(refused, Err(DelegateError::RunPaused { .. })));
        let (steps, now) = (test.operator(), test.host.now());
        let refused = steps.dispatch(&test.id, &[], &Tasks::new(), now).await;
        assert!(matches!(refused, Err(DelegateError::RunPaused { .. })));

        let run = resume(&test.store, &test.id, test.host.now()).await;
        assert_eq!(run.unwrap().state, RunState::Active);
        let assignee = "alice".to_owned();
        assert_eq!(test.finding().await, Finding::ClaimedByOther { assignee });
        let before = test.record();
        assert_refused(test.retry(BEAD).await, "alice has the bead");
        assert!(test.restart().await.is_err());
        assert!(test.settle().await.is_err());
        assert_eq!(test.record(), before);
        assert!(test.host.prompts().is_empty());
        test.check().await;
        // A failed check is a fact of the run, and the bead stays as it is.
        test.verify(BEAD, Checks::Failed).await.unwrap();
        test.check().await;
        assert_eq!(started(&test.dispatch().await), [SECOND]);
        test.take_over(BEAD).await;
    }
}

#[tokio::test]
async fn a_manual_edit_in_a_pause_is_not_a_result_of_the_worker() {
    let mut test = Test::with_worker(2).await;
    test.complete(BEAD, "one").await;
    let examined = test.passed(BEAD);
    pause(&test.store, &test.id, test.host.now()).await.unwrap();
    test.edit(BEAD, "a.txt", "manual\n");
    test.reopen();
    test.check().await;
    resume(&test.store, &test.id, test.host.now())
        .await
        .unwrap();
    let edited = Finding::ManualEdit {
        files: 1,
        commits: 0,
    };
    assert_eq!(test.finding().await, edited);
    assert_refused(test.verify(BEAD, examined.clone()).await, "not committed");
    // The operator commits the edit. The old check does not hold.
    let tree = test.tree_of(BEAD);
    git(&tree, &["commit", "-q", "-a", "-m", "manual"]);
    let head = test.head(BEAD);
    test.commits.push((BEAD.to_owned(), head));
    let refused = test.verify(BEAD, examined).await;
    assert!(matches!(refused, Err(DelegateError::CommitChanged { .. })));
    test.pass(BEAD).await;
    assert_eq!(test.worker_starts(), [WORKER]);
}

#[tokio::test]
async fn a_verified_bead_that_changes_in_a_pause_starts_no_work() {
    let mut test = Test::with_worker(2).await;
    test.complete(BEAD, "one").await;
    test.pass(BEAD).await;
    pause(&test.store, &test.id, test.host.now()).await.unwrap();
    test.beads.reopen(&BeadId::new(BEAD)).await.unwrap();
    test.reopen();
    resume(&test.store, &test.id, test.host.now())
        .await
        .unwrap();
    assert_eq!(
        test.finding().await,
        Finding::VerifiedChanged(VerifiedChange::NotClosed {
            status: BeadStatus::Open
        })
    );
    // The dependent bead waits for its blocker.
    assert_eq!(started(&test.dispatch().await), [SECOND]);
    test.check().await;
}

// A reused name.

#[tokio::test]
async fn a_reused_name_with_an_old_result_is_not_the_worker() {
    let mut test = Test::with_worker(2).await;
    test.complete(BEAD, "one").await;
    // The operator removes the worker. A manual session gets its name and
    // its worktree, and it also has a complete result.
    test.host.remove(WORKER);
    let tree = test.tree.clone();
    let manual = test.host.add(WORKER, BEAD, Some(tree));
    test.host.report(WORKER);
    test.reopen();
    test.check().await;
    let session = WORKER.to_owned();
    assert_eq!(test.finding().await, Finding::ReusedName { session });
    let before = test.record();
    assert!(!before.beads[BEAD].identity().unwrap().is_same(&manual));
    let refused = test.verify(BEAD, test.passed(BEAD)).await;
    assert!(matches!(refused, Err(DelegateError::NotReady { .. })));
    let refused = test.retry(BEAD).await;
    assert!(matches!(refused, Err(DelegateError::WorkerNotIdle { .. })));
    assert!(test.restart().await.is_err());
    assert!(test.adopt().await.is_err());
    assert!(test.settle().await.is_err());
    assert_eq!(test.record(), before);
    assert!(test.host.prompts().is_empty());
    assert_eq!(test.host.live_on(BEAD), [WORKER]);

    // After a reboot, the old result is also not a result of the run.
    test.host.reboot();
    test.reopen();
    let session = WORKER.to_owned();
    assert_eq!(test.finding().await, Finding::ReusedName { session });
    assert!(test.verify(BEAD, test.passed(BEAD)).await.is_err());
    test.check().await;
}

#[tokio::test]
async fn the_name_of_a_coordinator_gives_no_right_to_a_later_session() {
    let mut test = Test::with_worker(2).await;
    test.host.remove(COORDINATOR);
    let later = test.host.add(COORDINATOR, "", None);
    test.reopen();
    assert_eq!(
        test.coordinator_finding().await,
        CoordinatorFinding::ReusedName
    );
    for caller in [later, SessionIdentity::unknown(COORDINATOR)] {
        let caller = session(&caller);
        let (steps, now) = (test.steps(&caller), test.host.now());
        let refused = steps.verify(&test.id, BEAD, Checks::Failed, None, now);
        let refused = refused.await;
        assert!(matches!(refused, Err(DelegateError::NotCoordinator { .. })));
    }
    test.check().await;
}

// A manual takeover.

#[tokio::test]
async fn a_takeover_stays_after_two_restarts_of_bdm() {
    let mut test = Test::with_worker(3).await;
    test.commit(BEAD, "one");
    test.edit(BEAD, "a.txt", "edit\n");
    let seen = Finding::WorkerGone { has_work: true };
    test.take_over(BEAD).await;
    let claimed = test.bead().await;
    for reboot in [false, true] {
        if reboot {
            test.host.reboot();
            test.replace().await.unwrap();
        }
        test.reopen();
        test.check().await;
        assert_eq!(test.finding().await, Finding::Manual);
        let id = test.id.clone();
        let steps = test.operator();
        for refused in [
            test.verify(BEAD, Checks::Failed).await.unwrap_err(),
            test.retry(BEAD).await.unwrap_err(),
            steps.restart(&id, BEAD, &seen).await.unwrap_err(),
            steps.adopt(&id, BEAD, &seen).await.unwrap_err(),
            steps.settle(&id, BEAD, &seen).await.unwrap_err(),
        ] {
            let is_manual = matches!(
                refused,
                DelegateError::WrongState {
                    state: BeadState::Manual,
                    ..
                }
            );
            assert!(is_manual, "{refused}");
        }
        let report = test.dispatch().await;
        assert!(!started(&report).contains(&BEAD));
        assert_eq!(test.bead().await, claimed);
        test.check().await;
    }
    // The run went on with the other bead.
    assert_eq!(test.worker_starts(), [WORKER, "bdm-x-2"]);
}

#[tokio::test]
async fn a_takeover_of_a_stopped_launch_keeps_its_live_worker() {
    let mut test = Test::new(1, 2).await;
    test.dispatch_stops(Stop::After(Point::Session)).await;
    test.take_over(BEAD).await;
    let claimed = test.bead().await;
    for _ in 0..2 {
        test.reopen();
        assert_eq!(test.finding().await, Finding::Manual);
        assert!(test.adopt().await.is_err());
        assert!(!started(&test.dispatch().await).contains(&BEAD));
        test.check().await;
    }
    assert_eq!(test.host.live_on(BEAD), [WORKER]);
    assert_eq!(test.bead().await, claimed);
}

/// The run after a takeover of `x-1`. The operator then made the commit
/// `operator.txt` in its worktree. The bead is not closed.
async fn taken_over_with_a_commit() -> (Test, String) {
    let mut test = Test::new(2, 2).await;
    assert_eq!(started(&test.dispatch().await), [BEAD, SECOND]);
    test.commit(BEAD, "worker.txt");
    test.take_over(BEAD).await;
    let commit = test.commit(BEAD, "operator.txt");
    // The takeover gives a free slot, but the open blocker holds its bead.
    assert!(test.dispatch().await.started.is_empty());
    (test, commit)
}

/// The branches that hold `x-3` in `report`.
fn unmerged(report: &DispatchReport) -> &[UnmergedBranch] {
    let held = report.held.iter().find(|held| held.bead == DEPENDENT);
    match held.map(|held| &held.reason) {
        Some(HoldReason::Unmerged { by }) => by,
        other => panic!("{other:?}"),
    }
}

/// The hold of `x-3` by `count` commits on the branch of `x-1`.
fn hold_of(count: u32, host: HostMerge, released: Option<&str>) -> [UnmergedBranch; 1] {
    [UnmergedBranch {
        blocker: ManualBlocker {
            bead: BEAD.to_owned(),
            branch: "bead/x-1".to_owned(),
            released: released.map(str::to_owned),
        },
        work: UnmergedWork::Commits {
            count,
            base: "HEAD of the project root".to_owned(),
            host,
        },
    }]
}

fn not_merged(count: u32) -> [UnmergedBranch; 1] {
    hold_of(count, HostMerge::NotMerged, None)
}

impl Test {
    /// The git host has one merged pull request.
    fn merged_on_host(&self, head: &str, merge: &str) {
        let pull = (head.to_owned(), merge.to_owned());
        *self.host.merged.lock().unwrap() = Ok(vec![pull]);
    }

    async fn release(&self, bead: &str) -> Result<BranchRelease> {
        let now = self.host.now();
        self.operator().release(&self.id, bead, now).await
    }
}

#[tokio::test]
async fn an_unmerged_manual_blocker_holds_its_dependent_until_the_release() {
    let (mut test, commit) = taken_over_with_a_commit().await;
    let base = git(&test.host.repo, &["rev-parse", "main"]);
    test.close(BEAD).await;
    for _ in 0..2 {
        let report = test.dispatch().await;
        assert!(report.started.is_empty());
        assert_eq!(unmerged(&report), not_merged(2));
        // The hold comes before the claim: the bead stays free, uses no
        // attempt and is not escalated.
        assert!(is_free(&test.bead_of(DEPENDENT).await));
        assert!(!test.record().beads.contains_key(DEPENDENT));
        test.reopen();
    }

    let released = test.release(BEAD).await.unwrap();
    assert_eq!(released.commit, commit);
    // A second release changes nothing, and the release stays.
    test.reopen();
    assert_eq!(test.release(BEAD).await.unwrap(), released);
    assert_eq!(test.entry().released, Some(released));

    // The release is only for the head of that time.
    let later = test.commit(BEAD, "late.txt");
    let held = hold_of(3, HostMerge::NotMerged, Some(&commit));
    assert_eq!(unmerged(&test.dispatch().await), held);
    assert_eq!(test.release(BEAD).await.unwrap().commit, later);
    test.is_done(BEAD);

    assert_eq!(started(&test.dispatch().await), [DEPENDENT]);
    assert_eq!(test.head(DEPENDENT), base);
    assert_eq!(test.entry_of(DEPENDENT).attempts, 1);
    test.check().await;
}

#[tokio::test]
async fn the_other_beads_of_the_run_continue_during_a_hold() {
    let mut test = Test::with_worker(2).await;
    test.commit(BEAD, "one");
    test.take_over(BEAD).await;
    test.close(BEAD).await;
    let report = test.dispatch().await;
    assert_eq!(started(&report), [SECOND]);
    assert_eq!(unmerged(&report), not_merged(1));
    test.check().await;
}

#[tokio::test]
async fn a_manual_blocker_in_the_base_holds_nothing() {
    let (test, commit) = taken_over_with_a_commit().await;
    test.close(BEAD).await;
    assert_eq!(unmerged(&test.dispatch().await), not_merged(2));

    git(&test.host.repo, &["merge", "-q", "--ff-only", "bead/x-1"]);
    assert_eq!(started(&test.dispatch().await), [DEPENDENT]);
    assert_eq!(test.head(DEPENDENT), commit);
    assert!(test.tree_of(DEPENDENT).join("operator.txt").exists());
    test.check().await;
}

#[tokio::test]
async fn a_merge_commit_ends_the_hold() {
    let (test, commit) = taken_over_with_a_commit().await;
    test.close(BEAD).await;
    let repo = &test.host.repo;
    git(repo, &["merge", "-q", "--no-ff", "-m", "merge", "bead/x-1"]);
    assert_eq!(started(&test.dispatch().await), [DEPENDENT]);
    let head = test.head(DEPENDENT);
    git(repo, &["merge-base", "--is-ancestor", &commit, &head]);
}

#[tokio::test]
async fn a_squash_merge_ends_the_hold_only_for_the_merged_head() {
    let (mut test, commit) = taken_over_with_a_commit().await;
    test.close(BEAD).await;
    let repo = test.host.repo.clone();
    git(&repo, &["merge", "-q", "--squash", "bead/x-1"]);
    git(&repo, &["commit", "-q", "-m", "squash"]);
    let squash = git(&repo, &["rev-parse", "HEAD"]);
    // git alone does not see the squash merge, also not without gh.
    assert_eq!(unmerged(&test.dispatch().await), not_merged(2));
    let error = "gh is not installed".to_owned();
    *test.host.merged.lock().unwrap() = Err(error.clone());
    let held = hold_of(2, HostMerge::Unknown(error), None);
    assert_eq!(unmerged(&test.dispatch().await), held);

    // A commit after the merged head holds again.
    test.merged_on_host(&commit, &squash);
    let last = test.commit(BEAD, "late.txt");
    assert_eq!(unmerged(&test.dispatch().await), not_merged(3));

    test.merged_on_host(&last, &squash);
    assert_eq!(started(&test.dispatch().await), [DEPENDENT]);
    assert_eq!(test.head(DEPENDENT), squash);
    assert!(test.tree_of(DEPENDENT).join("operator.txt").exists());
    test.check().await;
}

#[tokio::test]
async fn a_merge_that_is_only_on_the_git_host_holds_until_the_base_has_it() {
    let (test, commit) = taken_over_with_a_commit().await;
    test.close(BEAD).await;
    let repo = &test.host.repo;
    // The repository does not have the merge commit.
    test.merged_on_host(&commit, &"1".repeat(40));
    let held = hold_of(2, HostMerge::NotInBase, None);
    assert_eq!(unmerged(&test.dispatch().await), held);

    // After a fetch, the repository has it, but the base does not.
    git(repo, &["checkout", "-q", "-b", "fetched"]);
    git(repo, &["merge", "-q", "--squash", "bead/x-1"]);
    git(repo, &["commit", "-q", "-m", "squash"]);
    let squash = git(repo, &["rev-parse", "HEAD"]);
    git(repo, &["checkout", "-q", "main"]);
    test.merged_on_host(&commit, &squash);
    assert_eq!(unmerged(&test.dispatch().await), held);

    git(repo, &["merge", "-q", "--ff-only", "fetched"]);
    assert_eq!(started(&test.dispatch().await), [DEPENDENT]);
    assert!(test.tree_of(DEPENDENT).join("operator.txt").exists());
}

#[tokio::test]
async fn a_manual_blocker_without_a_branch_holds_nothing() {
    // The run started no worker, so no branch exists.
    let mut test = Test::new(3, 2).await;
    test.take_over(BEAD).await;
    test.close(BEAD).await;
    let refused = test.release(BEAD).await;
    assert_refused(refused, "the repository has no branch bead/x-1");
    assert_eq!(started(&test.dispatch().await), [SECOND, DEPENDENT]);
}

#[tokio::test]
async fn a_manual_blocker_without_own_commits_holds_nothing() {
    let mut test = Test::new(3, 2).await;
    test.dispatch().await;
    test.take_over(BEAD).await;
    // An edit is not a commit.
    test.edit(BEAD, "a.txt", "edit\n");
    test.close(BEAD).await;
    assert_eq!(started(&test.dispatch().await), [DEPENDENT]);
}

#[tokio::test]
async fn a_branch_that_was_removed_after_a_merge_holds_nothing() {
    let mut test = Test::new(3, 2).await;
    test.dispatch().await;
    test.take_over(BEAD).await;
    let tree = test.tree_of(BEAD);
    git(&tree, &["commit", "-q", "--allow-empty", "-m", "work"]);
    test.close(BEAD).await;
    assert_eq!(unmerged(&test.dispatch().await), not_merged(1));
    let path = tree.to_str().unwrap();
    git(&test.host.repo, &["worktree", "remove", "--force", path]);
    git(&test.host.repo, &["branch", "-q", "-D", "bead/x-1"]);
    assert_eq!(started(&test.dispatch().await), [DEPENDENT]);
}

#[tokio::test]
async fn only_the_operator_releases_and_only_a_manual_bead() {
    let mut test = Test::with_worker(2).await;
    let refused = test.release(BEAD).await;
    assert_refused(refused, "cannot release the bead x-1");
    let refused = test.release(SECOND).await;
    assert!(matches!(refused, Err(DelegateError::NotInRun { .. })));

    test.take_over(BEAD).await;
    let coordinator = session(&test.record().coordinator_identity().unwrap());
    let (id, now) = (test.id.clone(), test.host.now());
    let refused = test.steps(&coordinator).release(&id, BEAD, now).await;
    assert!(matches!(refused, Err(DelegateError::OperatorOnly { .. })));
    assert_eq!(test.entry().released, None);
}

// Two blockers of one bead.

impl Test {
    /// The run with workers on `x-1` and `x-2`. The bead `x-3` depends on both.
    async fn with_two_blockers() -> Test {
        let test = Test::new(2, 3).await;
        test.second_blocks_dependent().await;
        assert_eq!(started(&test.dispatch().await), [BEAD, SECOND]);
        test
    }

    /// `x-3` depends on `x-2`, and not only on `x-1`.
    async fn second_blocks_dependent(&self) {
        let mut beads = self.beads.list_all().await.unwrap();
        let dependent = beads.iter_mut().find(|bead| bead.id.as_str() == DEPENDENT);
        let on_second = dependency(DEPENDENT, SECOND, DepKind::Blocks);
        let dependencies = &mut dependent.unwrap().dependencies;
        dependencies.as_mut().unwrap().push(on_second);
        self.beads.set_beads(beads);
    }

    /// The worker of `bead` makes the file `<bead>.txt`, and the check passes.
    async fn verified(&mut self, bead: &str) {
        self.complete(bead, &format!("{bead}.txt")).await;
        self.pass(bead).await;
    }

    /// The operator takes `bead` over, makes the file `<bead>.txt` and closes
    /// the bead.
    async fn manual(&mut self, bead: &str) {
        self.commit(bead, &format!("{bead}.txt"));
        self.take_over(bead).await;
        self.close(bead).await;
    }

    /// The operator merges the branch of `bead` into the base.
    fn merge(&self, bead: &str) {
        let branch = format!("bead/{bead}");
        let args = ["merge", "-q", "--no-ff", "-m", "merge", &branch];
        git(&self.host.repo, &args);
    }

    /// The operator makes a squash merge of `bead`. Returns its commit.
    fn squash(&self, bead: &str) -> String {
        let repo = &self.host.repo;
        git(repo, &["merge", "-q", "--squash", &format!("bead/{bead}")]);
        git(repo, &["commit", "-q", "-m", "squash"]);
        git(repo, &["rev-parse", "HEAD"])
    }

    fn open(&self, bead: &str, host: HostMerge) -> OpenBlocker {
        OpenBlocker {
            bead: bead.to_owned(),
            branch: format!("bead/{bead}"),
            commit: self.head(bead),
            host,
        }
    }

    /// A dispatch starts nothing and holds `x-3`: the base has the work of
    /// `missing`, and the operator must merge `open`. The bead stays free, and
    /// the record does not change.
    async fn holds(&self, missing: &[&str], open: &[OpenBlocker]) {
        let before = self.record();
        let report = self.dispatch().await;
        assert_eq!(started(&report), [""; 0]);
        let held = report.held.iter().find(|held| held.bead == DEPENDENT);
        let expected = HoldReason::Separate(SeparateWork::Blockers {
            base: "HEAD of the project root".to_owned(),
            missing: missing.iter().map(|bead| (*bead).to_owned()).collect(),
            open: open.to_vec(),
        });
        assert_eq!(held.unwrap().reason, expected);
        assert!(is_free(&self.bead_of(DEPENDENT).await));
        assert_eq!(self.record().beads, before.beads);
        self.check().await;
    }

    /// A dispatch starts `x-3` with only the files of `present`. Returns the
    /// warning.
    async fn starts_with(&self, present: &[&str]) -> Option<String> {
        let mut report = self.dispatch().await;
        assert_eq!(started(&report), [DEPENDENT], "{:?}", report.held);
        for bead in [BEAD, SECOND] {
            let file = self.tree_of(DEPENDENT).join(format!("{bead}.txt"));
            assert_eq!(file.exists(), present.contains(&bead), "{bead}");
        }
        self.check().await;
        let warning = report.started.remove(0).warning;
        assert_eq!(self.entry_of(DEPENDENT).note, warning);
        warning
    }
}

#[tokio::test]
async fn a_merged_manual_blocker_holds_until_the_verified_one_is_merged() {
    let mut test = Test::with_two_blockers().await;
    test.verified(SECOND).await;
    test.manual(BEAD).await;
    // Before the merge, the manual blocker holds.
    assert_eq!(unmerged(&test.dispatch().await), not_merged(1));
    test.merge(BEAD);
    let open = [test.open(SECOND, HostMerge::NotMerged)];
    test.holds(&[BEAD], &open).await;
    test.reopen();
    test.holds(&[BEAD], &open).await;

    test.merge(SECOND);
    assert_eq!(test.starts_with(&[BEAD, SECOND]).await, None);
    assert_eq!(test.entry_of(DEPENDENT).attempts, 1);
}

#[tokio::test]
async fn a_fast_forward_of_a_manual_blocker_also_holds() {
    let mut test = Test::with_two_blockers().await;
    test.verified(SECOND).await;
    test.manual(BEAD).await;
    git(&test.host.repo, &["merge", "-q", "--ff-only", "bead/x-1"]);
    let open = [test.open(SECOND, HostMerge::NotMerged)];
    test.holds(&[BEAD], &open).await;
}

#[tokio::test]
async fn a_merged_verified_blocker_holds_until_the_other_one_is_merged() {
    for (merged, open) in [(BEAD, SECOND), (SECOND, BEAD)] {
        let mut test = Test::with_two_blockers().await;
        test.verified(BEAD).await;
        test.verified(SECOND).await;
        test.merge(merged);
        let blocker = [test.open(open, HostMerge::NotMerged)];
        test.holds(&[merged], &blocker).await;
        test.merge(open);
        assert_eq!(test.starts_with(&[BEAD, SECOND]).await, None);
    }
}

#[tokio::test]
async fn separate_verified_blockers_hold_until_both_are_merged() {
    let mut test = Test::with_two_blockers().await;
    test.verified(BEAD).await;
    test.verified(SECOND).await;
    let (one, two) = (
        test.open(BEAD, HostMerge::NotMerged),
        test.open(SECOND, HostMerge::NotMerged),
    );
    test.holds(&[], &[one, two.clone()]).await;
    test.merge(BEAD);
    test.holds(&[BEAD], &[two]).await;
    test.merge(SECOND);
    assert_eq!(test.starts_with(&[BEAD, SECOND]).await, None);
}

#[tokio::test]
async fn a_base_that_only_moved_holds_nothing() {
    let mut test = Test::with_worker(2).await;
    test.second_blocks_dependent().await;
    test.verified(BEAD).await;
    test.merge(BEAD);
    // The worker of x-2 starts after the merge.
    assert_eq!(started(&test.dispatch().await), [SECOND]);
    test.verified(SECOND).await;
    let args = ["commit", "-q", "--allow-empty", "-m", "later"];
    git(&test.host.repo, &args);
    assert_eq!(test.starts_with(&[BEAD, SECOND]).await, None);
    assert_eq!(test.head(DEPENDENT), test.head(SECOND));
}

#[tokio::test]
async fn a_manual_blocker_without_work_holds_nothing_after_the_base_moved() {
    let mut test = Test::new(1, 2).await;
    test.second_blocks_dependent().await;
    let only = [SECOND.to_owned()];
    let steps = test.operator();
    let (none, now) = (BTreeMap::new(), test.host.now());
    let report = steps.dispatch(&test.id, &only, &none, now).await.unwrap();
    assert_eq!(started(&report), [SECOND]);
    test.verified(SECOND).await;
    // The branch of x-1 starts at a commit that x-2 does not have.
    let args = ["commit", "-q", "--allow-empty", "-m", "later"];
    git(&test.host.repo, &args);
    assert_eq!(started(&test.dispatch().await), [BEAD]);
    test.take_over(BEAD).await;
    test.close(BEAD).await;
    assert_eq!(test.starts_with(&[SECOND]).await, None);
}

#[tokio::test]
async fn a_squash_merge_of_a_verified_blocker_counts_with_its_pull_request() {
    let mut test = Test::with_two_blockers().await;
    test.verified(BEAD).await;
    test.verified(SECOND).await;
    let one = (test.head(BEAD), test.squash(BEAD));
    // Without gh, bdm does not see the merge, and the text gives the reason.
    let error = "gh is not installed".to_owned();
    *test.host.merged.lock().unwrap() = Err(error.clone());
    let unknown = |bead| test.open(bead, HostMerge::Unknown(error.clone()));
    test.holds(&[], &[unknown(BEAD), unknown(SECOND)]).await;

    test.merged_on_host(&one.0, &one.1);
    let open = [test.open(SECOND, HostMerge::NotMerged)];
    test.holds(&[BEAD], &open).await;

    // The merge of x-2 is on the git host, but not in the base.
    let two = (test.head(SECOND), "1".repeat(40));
    *test.host.merged.lock().unwrap() = Ok(vec![one.clone(), two]);
    let open = [test.open(SECOND, HostMerge::NotInBase)];
    test.holds(&[BEAD], &open).await;

    let two = (test.head(SECOND), test.squash(SECOND));
    *test.host.merged.lock().unwrap() = Ok(vec![one, two.clone()]);
    assert_eq!(test.starts_with(&[BEAD, SECOND]).await, None);
    assert_eq!(test.head(DEPENDENT), two.1);
}

#[tokio::test]
async fn a_verified_blocker_with_the_squash_merge_of_the_other_one_is_a_start() {
    for is_manual in [false, true] {
        let mut test = Test::with_worker(2).await;
        test.second_blocks_dependent().await;
        if is_manual {
            test.manual(BEAD).await;
        } else {
            test.verified(BEAD).await;
        }
        let merge = test.squash(BEAD);
        test.merged_on_host(&test.head(BEAD), &merge);
        assert_eq!(started(&test.dispatch().await), [SECOND]);
        test.verified(SECOND).await;
        assert_eq!(test.starts_with(&[BEAD, SECOND]).await, None);
        assert_eq!(test.head(DEPENDENT), test.head(SECOND));
    }
}

#[tokio::test]
async fn a_squash_merge_of_a_manual_blocker_holds_like_a_merge() {
    let mut test = Test::with_two_blockers().await;
    test.verified(SECOND).await;
    test.manual(BEAD).await;
    let merge = test.squash(BEAD);
    test.merged_on_host(&test.head(BEAD), &merge);
    let open = [test.open(SECOND, HostMerge::NotMerged)];
    test.holds(&[BEAD], &open).await;
}

#[tokio::test]
async fn the_operator_releases_a_verified_blocker() {
    let mut test = Test::with_two_blockers().await;
    test.verified(SECOND).await;
    // A bead that runs has no release.
    let refused = test.release(BEAD).await;
    assert_refused(refused, "cannot release the bead x-1");
    test.verified(BEAD).await;
    test.merge(BEAD);
    let open = [test.open(SECOND, HostMerge::NotMerged)];
    test.holds(&[BEAD], &open).await;

    let coordinator = session(&test.record().coordinator_identity().unwrap());
    let (id, now) = (test.id.clone(), test.host.now());
    let refused = test.steps(&coordinator).release(&id, BEAD, now).await;
    assert!(matches!(refused, Err(DelegateError::OperatorOnly { .. })));

    let released = test.release(BEAD).await.unwrap();
    assert_eq!(released.commit, test.head(BEAD));
    test.is_done(BEAD);
    test.reopen();
    // The second release changes nothing, and the bead stays verified.
    assert_eq!(test.release(BEAD).await.unwrap(), released);
    assert_eq!(test.finding().await, Finding::Verified);
    assert_eq!(test.starts_with(&[SECOND]).await, None);
    assert_eq!(test.head(DEPENDENT), test.head(SECOND));
}

#[tokio::test]
async fn a_release_starts_the_bead_without_the_open_work() {
    // The other blocker is on a separate branch, or is in the base.
    for is_merged in [false, true] {
        let mut test = Test::with_two_blockers().await;
        test.verified(BEAD).await;
        test.verified(SECOND).await;
        if is_merged {
            test.merge(BEAD);
        }
        test.release(SECOND).await.unwrap();
        test.is_done(SECOND);
        assert_eq!(test.starts_with(&[BEAD]).await, None);
    }
}

#[tokio::test]
async fn a_released_manual_blocker_does_not_hold_after_its_merge() {
    let mut test = Test::with_two_blockers().await;
    test.verified(SECOND).await;
    test.manual(BEAD).await;
    test.merge(BEAD);
    test.release(BEAD).await.unwrap();
    test.is_done(BEAD);
    assert_eq!(test.starts_with(&[SECOND]).await, None);
}

/// `x-2` is verified. The operator made a squash merge of the manual `x-1` and
/// removed its branch, so nobody can know if `x-2` has the work.
async fn with_a_removed_branch() -> Test {
    let mut test = Test::with_two_blockers().await;
    test.verified(SECOND).await;
    test.take_over(BEAD).await;
    let tree = test.tree_of(BEAD);
    std::fs::write(tree.join("x-1.txt"), "work").unwrap();
    git(&tree, &["add", "x-1.txt"]);
    git(&tree, &["commit", "-q", "-m", "work"]);
    test.close(BEAD).await;
    test.squash(BEAD);
    let path = tree.to_str().unwrap();
    git(&test.host.repo, &["worktree", "remove", "--force", path]);
    git(&test.host.repo, &["branch", "-q", "-D", "bead/x-1"]);
    test
}

const REMOVED: &str = "bdm cannot know if the worker has the work of the manual blocker x-1: the \
                       repository has no branch bead/x-1. The worker starts at the verified commit \
                       of the blocker x-2, not at HEAD of the project root";

#[tokio::test]
async fn an_unknown_work_starts_with_a_warning_that_stays_after_the_check() {
    let mut test = with_a_removed_branch().await;
    let warning = test.starts_with(&[SECOND]).await;
    assert_eq!(warning.as_deref(), Some(REMOVED));
    test.verified(DEPENDENT).await;
    assert_eq!(test.entry_of(DEPENDENT).note, warning);

    // At the base, the worker has the work.
    let test = with_a_removed_branch().await;
    test.merge(SECOND);
    assert_eq!(test.starts_with(&[BEAD, SECOND]).await, None);
}

#[tokio::test]
async fn a_stopped_start_keeps_the_warning_and_the_worker() {
    let mut test = with_a_removed_branch().await;
    test.dispatch_stops(Stop::After(Point::Session)).await;
    let seen = test.finding_of(DEPENDENT).await;
    let steps = test.operator();
    steps.adopt(&test.id, DEPENDENT, &seen).await.unwrap();
    let entry = test.entry_of(DEPENDENT);
    assert_eq!(entry.note.as_deref(), Some(REMOVED));
    assert_eq!(entry.attempts, 1);
    test.verified(DEPENDENT).await;
}

#[tokio::test]
async fn a_settled_bead_gets_the_hold_and_starts_after_the_merge() {
    for stop in [Stop::Before(Point::Claim), Stop::Before(Point::Prepare)] {
        let mut test = Test::with_two_blockers().await;
        test.verified(SECOND).await;
        test.manual(BEAD).await;
        test.release(BEAD).await.unwrap();
        test.is_done(BEAD);
        test.dispatch_stops(stop).await;
        assert_eq!(test.settle_bead(DEPENDENT).await.0, BeadState::Failed);
        assert!(is_free(&test.bead_of(DEPENDENT).await));

        // The operator goes on with x-1 and merges it.
        test.commit(BEAD, "late.txt");
        test.merge(BEAD);
        let before = test.entry_of(DEPENDENT);
        let open = [test.open(SECOND, HostMerge::NotMerged)];
        test.holds(&[BEAD], &open).await;
        assert_eq!(test.finding_of(DEPENDENT).await, Finding::LaunchFailed);
        assert_eq!(test.entry_of(DEPENDENT), before);

        test.merge(SECOND);
        assert_eq!(test.starts_with(&[BEAD, SECOND]).await, None);
        assert!(test.tree_of(DEPENDENT).join("late.txt").exists());
    }
}

// The old branch of a failed launch.

/// Makes the first launch of `x-1` fail after its worktree. Then the base gets
/// a commit. Returns the commit.
async fn base_moves_after_a_failed_launch(test: &Test) -> String {
    *test.host.fail_start.lock().unwrap() = Some("no pane".to_owned());
    assert_eq!(started(&test.dispatch().await), [""; 0]);
    assert_eq!(test.entry().state, BeadState::Failed);
    let repo = &test.host.repo;
    std::fs::write(repo.join("later.txt"), "later\n").unwrap();
    git(repo, &["add", "later.txt"]);
    git(repo, &["commit", "-q", "-m", "later"]);
    git(repo, &["rev-parse", "HEAD"])
}

#[tokio::test]
async fn a_second_start_gets_the_work_that_came_into_the_base() {
    for keeps_tree in [true, false] {
        let test = Test::new(1, 2).await;
        let base = base_moves_after_a_failed_launch(&test).await;
        let tree = test.tree.path.clone();
        if !keeps_tree {
            let path = tree.to_str().unwrap();
            git(&test.host.repo, &["worktree", "remove", path]);
        }
        assert_eq!(started(&test.dispatch().await), [BEAD]);
        assert_eq!(git(&tree, &["rev-parse", "HEAD"]), base, "{keeps_tree}");
        assert_eq!(git(&tree, &["branch", "--show-current"]), "bead/x-1");
        assert!(tree.join("later.txt").exists());
        assert_eq!(git(&tree, &["status", "--porcelain"]), "");
    }
}

#[tokio::test]
async fn a_dependent_worker_gets_the_blocker_that_came_into_the_base() {
    let mut test = Test::with_worker(2).await;
    test.complete(BEAD, "one").await;
    test.pass(BEAD).await;
    *test.host.fail_start.lock().unwrap() = Some("no pane".to_owned());
    let wanted = [DEPENDENT.to_owned()];
    let dispatch = async || {
        let (steps, tasks, now) = (test.operator(), Tasks::new(), test.host.now());
        let done = steps.dispatch(&test.id, &wanted, &tasks, now).await;
        done.unwrap()
    };
    assert_eq!(dispatch().await.failed.len(), 1);
    // The branch is at the verified commit. The operator merges the blocker.
    let repo = &test.host.repo;
    git(repo, &["merge", "-q", "--no-ff", "-m", "merge", "bead/x-1"]);
    let base = git(repo, &["rev-parse", "HEAD"]);
    assert_eq!(started(&dispatch().await), [DEPENDENT]);
    assert_eq!(git(repo, &["rev-parse", "bead/x-3"]), base);
}

#[tokio::test]
async fn an_old_branch_with_work_holds_the_bead_and_changes_nothing() {
    for committed in [true, false] {
        let test = Test::new(1, 2).await;
        let base = base_moves_after_a_failed_launch(&test).await;
        let tree = test.tree.path.clone();
        let own = tree.join("own.txt");
        std::fs::write(&own, "own\n").unwrap();
        if committed {
            git(&tree, &["add", "own.txt"]);
            git(&tree, &["commit", "-q", "-m", "own"]);
        }
        let head = git(&tree, &["rev-parse", "HEAD"]);
        let (entry, bead) = (test.entry(), test.bead().await);
        let wanted = [BEAD.to_owned()];
        let dispatch = async || {
            let (steps, tasks, now) = (test.operator(), Tasks::new(), test.host.now());
            let done = steps.dispatch(&test.id, &wanted, &tasks, now).await;
            done.unwrap()
        };
        let report = dispatch().await;
        let HoldReason::OldBranch(text) = &report.held[0].reason else {
            panic!("{report:?}");
        };
        let way_out = match committed {
            true => "integrate or remove the branch",
            false => "Save or remove the changes",
        };
        assert!(text.contains(way_out), "{text}");
        assert!(report.held[0].reason.needs_operator());
        assert_eq!(git(&tree, &["rev-parse", "HEAD"]), head);
        assert_eq!(std::fs::read_to_string(&own).unwrap(), "own\n");
        assert_eq!(test.entry(), entry);
        assert_eq!(test.bead().await, bead);

        // The operator follows the text, and the same run starts the bead.
        if committed {
            let path = tree.to_str().unwrap();
            git(&test.host.repo, &["worktree", "remove", path]);
            git(&test.host.repo, &["branch", "-D", "bead/x-1"]);
        } else {
            std::fs::remove_file(&own).unwrap();
        }
        assert_eq!(started(&dispatch().await), [BEAD]);
        assert_eq!(git(&tree, &["rev-parse", "HEAD"]), base);
    }
}

#[tokio::test]
async fn a_commit_between_the_check_and_the_start_gives_the_bead_to_the_operator() {
    let test = Test::new(1, 2).await;
    base_moves_after_a_failed_launch(&test).await;
    let (steps, tasks, now) = (test.operator(), Tasks::new(), test.host.now());
    let tree = &test.tree.path;
    let commit = async {
        git(tree, &["commit", "-q", "--allow-empty", "-m", "own"]);
    };
    let stop = Stop::Before(Point::Prepare);
    let step = steps.dispatch(&test.id, &[], &tasks, now);
    let report = test.host.machine.during(stop, step, commit).await.unwrap();
    assert!(report.started.is_empty());
    assert!(report.skipped[0].reason.contains("bead/x-1 exists"));
    assert_eq!(test.finding().await, Finding::Escalated);
    assert!(is_free(&test.bead().await));
    assert_eq!(git(tree, &["log", "-1", "--format=%s"]), "own");
}

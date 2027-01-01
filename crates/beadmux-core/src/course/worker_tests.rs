//! The navpoint Implement with a fake worker. The repository, the branches and
//! the worktrees are real. The sessions exist only in [`Crew`].

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use beadmux_beads::fake::{FakeBeadsClient, FakeOp, bead, dependency};
use beadmux_beads::{Bead, BeadEdit, BeadId, BeadStatus, BeadsClient, BeadsError, DepKind};
use tokio::sync::Notify;

use super::*;
use crate::course::control::Decided;
use crate::course::question::{Cause, Choice, Revision};
use crate::course::runner::{Actions, Observed, Outcome, Progress, Report, Runner, State, Voyage};
use crate::course::worker::{Launch, Line, Machine as Host, Placed, TaskKind, Worker};
use crate::delegate::fixture::git;
use crate::delegate::reconcile::SeenSession;
use crate::delegate::select::{BlockerCheck, DependentBead};
use crate::delegate::start_point::{check_worker_start, prepare_start_point};
use crate::delegate::{
    GitFacts, GitQuery, HoldReason, Launched, RestartError, StartPoint, StartPointError,
    read_git_facts,
};
use crate::session::model::{AgentStatus, Worktree};
use crate::slots::StartSlot;
use crate::worktree;

const BEAD: &str = "x-1";
const BRANCH: &str = "bead/x-1";
const WORKER: &str = "bdm-x-1";
const TREES: &str = ".bdm/worktrees";

/// What the fake worker does with a prompt.
#[derive(Clone, Copy, Debug)]
enum Turn {
    /// Commits a file and closes the bead.
    Finish(&'static str),
    /// Ends the turn, and the bead stays open.
    Idle,
    /// Closes the bead without a commit.
    CloseOnly,
    /// Commits and closes, and leaves a new file.
    Dirty(&'static str),
    /// Commits, leaves a new file and exits before the close.
    Die(&'static str),
    /// Finishes on another branch.
    Stray(&'static str),
    /// Works on.
    Work,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Crash {
    BeforeClaim,
    BeforeLaunch,
    AfterLaunch,
    BeforePrompt,
    AfterPrompt,
}

#[derive(Default)]
struct Deck {
    sessions: Vec<SeenSession>,
    turns: VecDeque<Turn>,
    /// The texts for the worker: the note of a start, or a prompt.
    texts: Vec<String>,
    launches: Vec<TaskKind>,
    fail_launch: usize,
    /// Each new session ends with the code 0 before the launch returns.
    fast: bool,
    /// Bob gets the bead during the launch.
    taken: bool,
    /// The first read of the bead after the launch fails.
    unreadable: bool,
    blocked: bool,
    /// Another process claims the bead just before the claim of the voyage.
    race: bool,
    /// Somebody commits on the branch during the next check.
    foreign: bool,
    crash: Option<Crash>,
}

#[derive(Clone)]
struct Crew {
    repo: PathBuf,
    beads: Arc<FakeBeadsClient>,
    state: Arc<Mutex<Deck>>,
    stopped: Arc<Notify>,
}

impl Crew {
    fn set<T>(&self, change: impl FnOnce(&mut Deck) -> T) -> T {
        change(&mut self.state.lock().unwrap())
    }

    async fn crash_at(&self, at: Crash) {
        if self.set(|s| s.crash.take_if(|crash| *crash == at).is_some()) {
            self.stopped.notify_one();
            std::future::pending::<()>().await;
        }
    }

    fn tree(&self) -> PathBuf {
        self.repo.join(TREES).join(WORKER)
    }

    fn status(&self, status: AgentStatus) {
        self.set(|s| {
            let session = s.sessions.last_mut().unwrap();
            session.status = status;
            session.in_tmux = status.is_live();
        });
    }

    fn commit(&self, file: &str) -> String {
        commit(&self.tree(), file)
    }

    async fn close(&self) {
        let id = BeadId::new(BEAD);
        self.beads.close(&id, "done").await.unwrap();
    }

    async fn play(&self) {
        let turn = self.set(|s| s.turns.pop_front()).unwrap();
        let mut status = AgentStatus::Idle;
        match turn {
            Turn::Finish(file) => {
                self.commit(file);
                self.close().await;
            }
            Turn::Idle => {}
            Turn::CloseOnly => self.close().await,
            Turn::Dirty(file) => {
                self.commit(file);
                std::fs::write(self.tree().join("left.txt"), "left").unwrap();
                self.close().await;
            }
            Turn::Die(file) => {
                self.commit(file);
                std::fs::write(self.tree().join("left.txt"), "left").unwrap();
                status = AgentStatus::Exited { code: Some(1) };
            }
            Turn::Stray(file) => {
                git(&self.tree(), &["checkout", "-q", "-b", "other"]);
                self.commit(file);
                self.close().await;
            }
            Turn::Work => status = AgentStatus::Running,
        }
        self.status(status);
    }

    fn end_fast(&self) -> Option<String> {
        self.set(|s| s.fast).then(|| {
            self.status(AgentStatus::Exited { code: Some(0) });
            "exited at once: Exited (0)".to_owned()
        })
    }

    fn add(&self, tree: Worktree, kind: TaskKind) -> SessionIdentity {
        let identity = SessionIdentity {
            name: WORKER.to_owned(),
            started_at: Some(Utc::now()),
            resume_id: None,
        };
        self.set(|s| {
            assert!(!s.sessions.iter().any(SeenSession::is_live), "two workers");
            s.sessions.clear();
            s.launches.push(kind);
            s.sessions.push(SeenSession {
                identity: identity.clone(),
                bead: BEAD.to_owned(),
                owner: None,
                status: AgentStatus::Running,
                in_tmux: true,
                ended_at: None,
                worktree: Some(tree),
                is_review: false,
            });
        });
        identity
    }

    async fn placed(&self, session: SessionIdentity) -> Launched {
        Launched {
            session,
            worktree: Some(self.tree()),
            branch: Some(BRANCH.to_owned()),
            base_commit: Some(git(&self.repo, &["merge-base", "main", BRANCH])),
            choice: None,
        }
    }

    async fn is_claimed(&self) -> bool {
        let bead = self.beads.show(&BeadId::new(BEAD)).await.unwrap();
        bead.status == BeadStatus::InProgress && bead.assignee.as_deref() == Some("Alice")
    }
}

fn commit(tree: &Path, file: &str) -> String {
    std::fs::write(tree.join(file), file).unwrap();
    git(tree, &["add", file]);
    git(tree, &["commit", "-q", "-m", file]);
    git(tree, &["rev-parse", "HEAD"])
}

impl Host for Crew {
    async fn sessions(&self) -> Option<Vec<SeenSession>> {
        Some(self.set(|s| s.sessions.clone()))
    }

    async fn check_blockers(&self, bead: &DependentBead) -> BlockerCheck {
        assert!(bead.manual.bead == BEAD);
        self.crash_at(Crash::BeforeClaim).await;
        if self.set(|s| s.race) {
            let id = BeadId::new(BEAD);
            assert!(self.beads.claim_unassigned(&id, "Bob").await.unwrap());
        }
        match self.set(|s| s.blocked) {
            true => BlockerCheck::Hold(HoldReason::NotReady),
            false => BlockerCheck::Start {
                after: Vec::new(),
                warning: None,
            },
        }
    }

    async fn start_point(&self, bead: &str) -> std::result::Result<StartPoint, StartPointError> {
        prepare_start_point(&self.repo, bead, &[], None, Path::new(TREES)).await
    }

    async fn launch(
        &self,
        launch: Launch<'_>,
        point: &StartPoint,
        _slot: Option<StartSlot>,
    ) -> std::result::Result<Placed, String> {
        assert!(self.is_claimed().await, "the claim comes before the launch");
        self.crash_at(Crash::BeforeLaunch).await;
        if self.set(|s| s.fail_launch > 0) {
            self.set(|s| s.fail_launch -= 1);
            return Err("no tmux".to_owned());
        }
        let dir = Path::new(TREES);
        let made = worktree::prepare(&self.repo, dir, WORKER, BEAD, None, None).await;
        let tree = made.unwrap().worktree;
        check_worker_start(&self.repo, &tree.path, point, None)
            .await
            .unwrap();
        let session = self.add(tree, TaskKind::Start);
        self.set(|s| s.texts.push(launch.note.unwrap_or_default().to_owned()));
        let launched = self.placed(session).await;
        self.crash_at(Crash::AfterLaunch).await;
        self.play().await;
        let ended = self.end_fast();
        if self.set(|s| s.taken) {
            let edit = BeadEdit {
                assignee: Some("Bob".to_owned()),
                ..BeadEdit::default()
            };
            self.beads.edit(&launch.bead.id, &edit).await.unwrap();
        }
        if self.set(|s| s.unreadable) {
            self.beads.fail_next(FakeOp::Show, BeadsError::Closed);
        }
        Ok(Placed {
            launched,
            base: Some("main".to_owned()),
            expected_paths: Some(vec!["src".to_owned()]),
            ended,
        })
    }

    async fn replace(
        &self,
        launch: Launch<'_>,
        line: Line<'_>,
        _slot: Option<StartSlot>,
    ) -> std::result::Result<Launched, RestartError> {
        assert!(self.is_claimed().await);
        let tree = Worktree {
            path: line.worktree.clone(),
            branch: line.branch.to_owned(),
            chosen: false,
        };
        let reused = worktree::reuse(&self.repo, &tree, line.head).await;
        reused.unwrap();
        let session = self.add(tree, TaskKind::Replacement);
        self.set(|s| s.texts.push(launch.note.unwrap_or_default().to_owned()));
        self.play().await;
        self.end_fast();
        Ok(self.placed(session).await)
    }

    async fn adopt(
        &self,
        _bead: &str,
        session: &SessionIdentity,
        _point: Option<&StartPoint>,
    ) -> std::result::Result<Placed, String> {
        Ok(Placed {
            launched: self.placed(session.clone()).await,
            base: Some("main".to_owned()),
            expected_paths: None,
            ended: None,
        })
    }

    async fn git_facts(&self, query: GitQuery) -> GitFacts {
        read_git_facts(&self.repo, &[query]).await.remove(0)
    }

    async fn send(&self, session: &str, text: &str) -> std::result::Result<(), String> {
        assert!(session == WORKER);
        assert!(
            self.is_claimed().await,
            "the bead is open for the correction"
        );
        crate::agent::prompt::check_send_prompt(text).unwrap();
        self.crash_at(Crash::BeforePrompt).await;
        self.set(|s| s.texts.push(text.to_owned()));
        self.status(AgentStatus::Running);
        self.crash_at(Crash::AfterPrompt).await;
        self.play().await;
        Ok(())
    }
}

/// The real adapter for Implement, and a script for each other action.
struct Ship<'a> {
    worker: Worker<'a, Crew>,
    crew: Crew,
    checks: Arc<Mutex<Vec<(String, String)>>>,
    script: Arc<Mutex<VecDeque<Outcome>>>,
}

impl Actions for Ship<'_> {
    async fn launch(
        &mut self,
        voyage: &Voyage,
        action: &Action,
        slot: Option<StartSlot>,
    ) -> Report {
        if action.kind == ActionKind::Implement {
            return self.worker.launch(voyage, action, slot).await;
        }
        let facts = &voyage.progress.facts;
        // No old judgment is there for a new commit.
        assert!(!facts.contains_key(&Fact::Tests));
        let commit = facts.get(&Fact::Commit).cloned().unwrap_or_default();
        let crew = &self.crew;
        if action.kind != ActionKind::ReadBead && crew.set(|s| std::mem::take(&mut s.foreign)) {
            crew.commit("foreign.txt");
        }
        let mut checks = self.checks.lock().unwrap();
        checks.push((action.id.to_owned(), commit));
        let gives = action.gives.iter().map(|&fact| (fact, value(fact)));
        let scripted = match action.kind {
            ActionKind::ReadBead => None,
            _ => self.script.lock().unwrap().pop_front(),
        };
        Report {
            outcome: scripted.unwrap_or_else(|| Outcome::Passed(gives.collect())),
            evidence: vec![format!("report/{}", checks.len())],
            session: None,
        }
    }

    async fn poll(&mut self, voyage: &Voyage, action: &Action) -> Report {
        self.worker.poll(voyage, action).await
    }

    async fn observe(&mut self, voyage: &Voyage, action: &Action) -> Observed {
        self.worker.observe(voyage, action).await
    }

    async fn revision(&mut self, voyage: &Voyage) -> std::result::Result<Revision, String> {
        self.worker.revision(voyage).await
    }
}

struct Harbor {
    _dir: tempfile::TempDir,
    store: CourseStore,
    crew: Crew,
    checks: Arc<Mutex<Vec<(String, String)>>>,
    script: Arc<Mutex<VecDeque<Outcome>>>,
    id: String,
}

impl Harbor {
    async fn new(course: Course, turns: &[Turn]) -> Self {
        Self::with_beads(course, turns, vec![bead(BEAD, "One")]).await
    }

    async fn with_beads(course: Course, turns: &[Turn], beads: Vec<Bead>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let repo = std::fs::canonicalize(dir.path()).unwrap().join("repo");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        commit(&repo, "first.txt");
        let store = store(&dir, "app");
        let mut inputs = StartInputs::new();
        inputs.insert(Fact::Bead, BEAD.to_owned());
        let checked = Machine::new().start_with(&course, inputs).unwrap();
        // The record of a simulation runs each course with these actions.
        let voyage = Runner::for_tests(store.clone())
            .begin(&OPERATOR, "Alice".into(), checked)
            .await
            .unwrap();
        let crew = Crew {
            repo,
            beads: Arc::new(FakeBeadsClient::with_beads(beads)),
            state: Arc::default(),
            stopped: Arc::default(),
        };
        crew.set(|s| s.turns = turns.iter().copied().collect());
        Self {
            _dir: dir,
            store,
            crew,
            checks: Arc::default(),
            script: Arc::default(),
            id: voyage.start.id,
        }
    }

    fn progress(&self) -> Progress {
        self.store.status(&self.id).unwrap().progress
    }

    fn record(&self) -> worker::WorkerRecord {
        self.store.worker(&self.id).unwrap().unwrap()
    }

    fn head(&self) -> String {
        git(&self.crew.repo, &["rev-parse", BRANCH])
    }

    async fn bead(&self) -> (BeadStatus, Option<String>) {
        let bead = self.crew.beads.show(&BeadId::new(BEAD)).await.unwrap();
        (bead.status, bead.assignee)
    }

    fn texts(&self) -> Vec<String> {
        self.crew.set(|s| s.texts.clone())
    }

    fn launches(&self) -> Vec<TaskKind> {
        self.crew.set(|s| s.launches.clone())
    }

    /// The actions of a new driver process.
    fn ship(&self) -> Ship<'_> {
        let beads = self.crew.beads.as_ref();
        let worker = Worker::new(self.store.clone(), beads, self.crew.clone());
        Ship {
            worker: worker.without_waits(),
            crew: self.crew.clone(),
            checks: self.checks.clone(),
            script: self.script.clone(),
        }
    }

    async fn drive(&self) -> Progress {
        let runner = Runner::for_tests(self.store.clone());
        let mut ship = self.ship();
        let voyage = runner.drive(&OPERATOR, &self.id, &mut ship).await;
        voyage.unwrap().progress
    }

    async fn crash(&self, at: Crash) {
        self.crew.set(|s| s.crash = Some(at));
        let stopped = self.crew.stopped.clone();
        tokio::select! {
            done = self.drive() => panic!("no crash {at:?}: {}", done.state),
            () = stopped.notified() => {}
        }
    }

    async fn resume(&self) -> Progress {
        let runner = Runner::for_tests(self.store.clone());
        let woken = runner.resume(&OPERATOR, &self.id, None).await.unwrap();
        assert!(woken.needs_driver);
        self.drive().await
    }

    async fn retry(&self, text: &str) -> Progress {
        let decided = Decided {
            question: self.progress().question.unwrap().id,
            choice: Choice::Retry,
            text: Some(text.to_owned()),
        };
        let runner = Runner::for_tests(self.store.clone());
        let mut ship = self.ship();
        runner
            .answer(&OPERATOR, &self.id, decided, "Alice".into(), &mut ship)
            .await
            .unwrap();
        self.drive().await
    }
}

fn implement() -> Course {
    Course::standalone(NavpointDef::plain("implement"))
}

fn held(progress: &Progress) -> String {
    assert_eq!(progress.state, State::Decision);
    let question = progress.question.as_ref().unwrap();
    assert_eq!(question.cause, Cause::Held);
    question.text.clone()
}

#[tokio::test]
async fn a_correction_goes_to_the_same_worker_and_makes_a_second_commit() {
    let turns = [Turn::Finish("one.txt"), Turn::Finish("two.txt")];
    let harbor = Harbor::new(examples::local(), &turns).await;
    // The completeness passes, and then the tests fail.
    harbor.script.lock().unwrap().extend([
        Outcome::Passed([(Fact::Completeness, value(Fact::Completeness))].into()),
        Outcome::Failed(
            FailureKind::Defect,
            "test login ... \u{1b}[31mFAILED\u{1b}[0m\n--help is missing".into(),
        ),
    ]);
    let done = harbor.drive().await;
    assert_eq!(done.state, State::Completed);
    let record = harbor.record();
    let first = git(&harbor.crew.repo, &["rev-parse", "bead/x-1~1"]);
    let second = harbor.head();
    assert!(record.commit() == Some(second.as_str()));
    assert!(done.facts[&Fact::Commit] == second);
    let base = git(&harbor.crew.repo, &["rev-parse", "main"]);
    assert!(record.start_commit.as_ref() == Some(&base));
    assert!(git(&harbor.crew.repo, &["rev-parse", "bead/x-1~2"]) == base);
    assert!(record.branch.as_deref() == Some(BRANCH));
    assert!(record.base.as_deref() == Some("main"));
    assert!(record.expected_paths == Some(vec!["src".to_owned()]));
    let kinds: Vec<_> = record.tasks.iter().map(|task| task.kind).collect();
    assert_eq!(kinds, [TaskKind::Start, TaskKind::Correction]);
    // One session did both, and each check saw the commit of its time.
    assert_eq!(harbor.launches(), [TaskKind::Start]);
    let texts = harbor.texts();
    assert_eq!(texts.len(), 2);
    for part in [
        "run-tests",
        "| test login ... FAILED\n| --help is missing",
        "report/3",
        &first,
    ] {
        assert!(texts[1].contains(part));
    }
    let checks = harbor.checks.lock().unwrap().clone();
    let commits = |name: &str| -> Vec<String> {
        let of = checks.iter().filter(|(action, _)| action == name);
        of.map(|(_, commit)| commit.clone()).collect()
    };
    assert!(commits("verify-completeness") == [first.clone(), second.clone()]);
    assert!(commits("run-tests") == [first, second]);
    assert!(harbor.bead().await == (BeadStatus::Closed, Some("Alice".into())));
}

#[tokio::test]
async fn a_bead_that_is_not_free_and_ready_starts_nothing() {
    let mut epic = bead(BEAD, "One");
    epic.issue_type = "epic".into();
    let mut owned = bead(BEAD, "One");
    owned.assignee = Some("Bob".into());
    let mut blocked = bead(BEAD, "One");
    blocked.dependencies = Some(vec![dependency(BEAD, "x-2", DepKind::Blocks)]);
    let mut closed = bead(BEAD, "One");
    closed.status = BeadStatus::Closed;
    for (one, text) in [
        (epic, "is an epic"),
        (owned, "the assignee Bob"),
        (blocked, "as ready"),
        (closed, "as ready"),
    ] {
        let before = (one.status, one.assignee.clone());
        let beads = vec![one, bead("x-2", "Two")];
        let harbor = Harbor::with_beads(implement(), &[], beads).await;
        let why = held(&harbor.drive().await);
        assert!(why.contains(text));
        assert!(harbor.bead().await == before);
        assert!(harbor.launches().is_empty());
        assert_eq!(harbor.crew.beads.calls(FakeOp::ClaimUnassigned), 0);
    }
    // The work of a closed blocker is not in the base, and a manual session.
    let harbor = Harbor::new(implement(), &[]).await;
    harbor.crew.set(|s| s.blocked = true);
    held(&harbor.drive().await);
    let harbor = Harbor::new(implement(), &[]).await;
    let tree = Worktree {
        path: harbor.crew.tree(),
        branch: BRANCH.into(),
        chosen: false,
    };
    harbor.crew.add(tree, TaskKind::Start);
    assert!(held(&harbor.drive().await).contains("runs on the bead"));
    assert!(harbor.bead().await == (BeadStatus::Open, None));
}

#[tokio::test]
async fn a_racing_claim_keeps_its_owner() {
    let harbor = Harbor::new(implement(), &[]).await;
    harbor.crew.set(|s| s.race = true);
    let why = held(&harbor.drive().await);
    assert!(why.contains("another process took"));
    assert!(harbor.bead().await == (BeadStatus::InProgress, Some("Bob".into())));
    assert!(harbor.launches().is_empty());

    // An error of the claim tells nothing, so nothing releases a claim.
    let harbor = Harbor::new(implement(), &[]).await;
    let beads = &harbor.crew.beads;
    beads.fail_next(FakeOp::ClaimUnassigned, BeadsError::Closed);
    assert!(held(&harbor.drive().await).contains("Check with"));
    assert_eq!(beads.calls(FakeOp::ReleaseClaim), 0);
}

#[tokio::test]
async fn a_failed_start_releases_the_claim_and_uses_the_budget() {
    let harbor = Harbor::new(examples::local(), &[Turn::Finish("one.txt")]).await;
    harbor.crew.set(|s| s.fail_launch = 1);
    let done = harbor.drive().await;
    assert_eq!(done.state, State::Completed);
    assert_eq!(harbor.crew.beads.calls(FakeOp::ReleaseClaim), 1);
    assert_eq!(harbor.launches(), [TaskKind::Start]);

    let harbor = Harbor::new(implement(), &[]).await;
    harbor.crew.set(|s| s.fail_launch = 1);
    assert_eq!(harbor.drive().await.state, State::Failed);
    assert!(harbor.bead().await == (BeadStatus::Open, None));
}

async fn fast(course: Course, turns: &[Turn]) -> Harbor {
    let harbor = Harbor::new(course, turns).await;
    harbor.crew.set(|s| s.fast = true);
    harbor
}

#[tokio::test]
async fn a_worker_that_completes_its_work_and_exits_at_once_gives_its_commit() {
    // The read of the bead can fail one time. It is not a second start.
    for unreadable in [false, true] {
        let harbor = fast(examples::local(), &[Turn::Finish("one.txt")]).await;
        harbor.crew.set(|s| s.unreadable = unreadable);
        let done = harbor.drive().await;
        assert_eq!(done.state, State::Completed);
        let head = harbor.head();
        assert!(done.facts[&Fact::Commit] == head);
        let checks = harbor.checks.lock().unwrap().clone();
        for check in ["verify-completeness", "run-tests"] {
            assert!(checks.contains(&(check.to_owned(), head.clone())));
        }
        assert_eq!(harbor.launches(), [TaskKind::Start]);
        assert_eq!(harbor.record().tasks.len(), 1);
        assert_eq!(harbor.crew.beads.calls(FakeOp::ReleaseClaim), 0);
        assert!(harbor.bead().await == (BeadStatus::Closed, Some("Alice".into())));
    }
}

#[tokio::test]
async fn an_exit_at_once_without_a_valid_result_gives_no_commit() {
    // The claim is unchanged, so a retry can have the bead.
    let harbor = fast(implement(), &[Turn::Idle]).await;
    let failed = harbor.drive().await;
    assert_eq!(failed.state, State::Failed);
    assert!(failed.reason.unwrap().contains("exited at once"));
    assert!(harbor.bead().await == (BeadStatus::Open, None));

    for (turn, state, text) in [
        (Turn::CloseOnly, State::Failed, "no new commit"),
        (Turn::Dirty("one.txt"), State::Failed, "1 files"),
        (
            Turn::Stray("one.txt"),
            State::Decision,
            "does not have the branch",
        ),
    ] {
        let harbor = fast(implement(), &[turn]).await;
        let done = harbor.drive().await;
        assert_eq!(done.state, state, "{turn:?}");
        let question = done.question.map(|question| question.text);
        let why = question.or(done.reason).unwrap();
        assert!(why.contains(text), "{turn:?}: {why}");
        assert!(!done.facts.contains_key(&Fact::Commit));
        assert_eq!(harbor.launches(), [TaskKind::Start]);
        assert_eq!(harbor.crew.beads.calls(FakeOp::ReleaseClaim), 0);
        assert!(harbor.bead().await == (BeadStatus::Closed, Some("Alice".into())));
    }

    // The bead of another person stays, closed or not.
    for (turn, status) in [
        (Turn::Finish("one.txt"), BeadStatus::Closed),
        (Turn::Idle, BeadStatus::InProgress),
    ] {
        let harbor = fast(examples::local(), &[turn]).await;
        harbor.crew.set(|s| s.taken = true);
        held(&harbor.drive().await);
        assert_eq!(harbor.launches(), [TaskKind::Start]);
        assert_eq!(harbor.crew.beads.calls(FakeOp::ReleaseClaim), 0);
        assert!(harbor.bead().await == (status, Some("Bob".into())));
    }
}

#[tokio::test]
async fn an_idle_turn_is_not_a_result() {
    let harbor = Harbor::new(implement(), &[Turn::Idle]).await;
    let play = async {
        while harbor.progress().state != State::Waiting {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let waiting = harbor.progress();
        let reason = waiting.reason.unwrap();
        assert!(reason.contains("is idle") && reason.contains(WORKER));
        // A commit without a close is not a result either.
        harbor.crew.commit("one.txt");
        tokio::time::sleep(Duration::from_millis(1200)).await;
        assert_eq!(harbor.progress().state, State::Waiting);
        // The issue still belongs to the voyage.
        assert!(harbor.store.owners().unwrap()[BEAD] == harbor.id);
        harbor.crew.close().await;
    };
    let (done, ()) = tokio::join!(harbor.drive(), play);
    assert_eq!(done.state, State::Completed);
    assert!(done.facts[&Fact::Commit] == harbor.head());
    assert_eq!(done.attempts.len(), 1);
}

#[tokio::test]
async fn a_lost_worker_gets_a_replacement_only_after_the_operator_saw_the_work() {
    let turns = [Turn::Die("one.txt"), Turn::Finish("two.txt")];
    let harbor = Harbor::new(implement(), &turns).await;
    let why = held(&harbor.drive().await);
    let first = harbor.head();
    for part in [WORKER, "Exited (1)", &first, "1 new commits", "has 1 files"] {
        assert!(why.contains(part));
    }
    assert_eq!(harbor.launches(), [TaskKind::Start]);
    std::fs::rename(
        harbor.crew.tree().join("left.txt"),
        harbor.crew.tree().join("two.txt"),
    )
    .unwrap();
    let done = harbor.retry("use the API").await;
    assert_eq!(done.state, State::Completed);
    assert_eq!(harbor.launches(), [TaskKind::Start, TaskKind::Replacement]);
    assert!(harbor.texts()[1].contains("use the API"));
    // The commit of the lost worker stays.
    assert!(git(&harbor.crew.repo, &["rev-parse", "bead/x-1~1"]) == first);
    assert_eq!(harbor.record().tasks[1].kind, TaskKind::Replacement);
}

#[tokio::test]
async fn a_replacement_can_close_the_completed_work_of_the_lost_worker() {
    let harbor = Harbor::new(implement(), &[Turn::Die("one.txt"), Turn::CloseOnly]).await;
    held(&harbor.drive().await);
    std::fs::remove_file(harbor.crew.tree().join("left.txt")).unwrap();
    let done = harbor.retry("continue").await;
    assert_eq!(done.state, State::Completed);
    assert!(done.facts[&Fact::Commit] == harbor.head());
}

#[tokio::test]
async fn a_worker_that_ended_before_a_correction_is_not_replaced_without_a_question() {
    let turns = [Turn::Finish("one.txt"), Turn::Finish("two.txt")];
    let harbor = Harbor::new(examples::local(), &turns).await;
    let failed = Outcome::Failed(FailureKind::Defect, "no help text".into());
    harbor.script.lock().unwrap().push_back(failed);
    // The driver stops before the correction, and the session ends.
    harbor.crash(Crash::BeforePrompt).await;
    harbor.crew.status(AgentStatus::Exited { code: None });
    assert!(held(&harbor.resume().await).contains("is gone"));
    assert_eq!(harbor.launches(), [TaskKind::Start]);
    assert_eq!(harbor.texts().len(), 1);
    assert_eq!(harbor.retry("go on").await.state, State::Completed);
    assert_eq!(harbor.launches(), [TaskKind::Start, TaskKind::Replacement]);

    // An idle worker with an open bead possibly has no prompt.
    let harbor = Harbor::new(examples::local(), &[Turn::Finish("one.txt")]).await;
    let failed = Outcome::Failed(FailureKind::Defect, "no help text".into());
    harbor.script.lock().unwrap().push_back(failed);
    harbor.crash(Crash::BeforePrompt).await;
    let stopped = harbor.resume().await;
    assert_eq!(stopped.state, State::Interrupted);
    assert!(stopped.reason.unwrap().contains("bdm send"));
    assert_eq!(harbor.texts().len(), 1);
}

#[tokio::test]
async fn a_changed_branch_holds_and_stays() {
    let harbor = Harbor::new(implement(), &[Turn::Stray("one.txt")]).await;
    let why = held(&harbor.drive().await);
    assert!(why.contains("does not have the branch"));
    let tree = harbor.crew.tree();
    assert!(git(&tree, &["branch", "--show-current"]) == "other");

    // Somebody commits on the branch before the correction.
    let harbor = Harbor::new(examples::local(), &[Turn::Finish("one.txt")]).await;
    harbor.crew.set(|s| s.foreign = true);
    let asked = harbor.drive().await;
    let foreign = harbor.head();
    assert!(git(&harbor.crew.repo, &["log", "-1", "--format=%s", BRANCH]) == "foreign.txt");
    assert_eq!(asked.state, State::Decision);
    assert_eq!(asked.question.unwrap().cause, Cause::Changed);
    assert_eq!(harbor.texts().len(), 1, "no prompt");
    // The operator accepts the new commit, and the checks need a new result.
    harbor
        .crew
        .set(|s| s.turns.push_back(Turn::Finish("two.txt")));
    let done = harbor.retry("keep it").await;
    assert_eq!(done.state, State::Completed);
    assert!(git(&harbor.crew.repo, &["rev-parse", "bead/x-1~1"]) == foreign);

    // The worker rewrites the commit that the course has.
    let harbor = Harbor::new(examples::local(), &[Turn::Finish("one.txt"), Turn::Work]).await;
    let failed = Outcome::Failed(FailureKind::Defect, "no help text".into());
    harbor.script.lock().unwrap().push_back(failed);
    let rewrite = async {
        while harbor.texts().len() < 2 || harbor.progress().state != State::Waiting {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let tree = harbor.crew.tree();
        git(&tree, &["commit", "-q", "--amend", "-m", "rewritten"]);
        harbor.crew.close().await;
        harbor.crew.status(AgentStatus::Idle);
    };
    let (asked, ()) = tokio::join!(harbor.drive(), rewrite);
    assert!(held(&asked).contains("does not have the commit"));
}

#[tokio::test]
async fn a_dirty_worktree_goes_back_to_the_worker() {
    let turns = [Turn::Dirty("one.txt"), Turn::Finish("left.txt")];
    let harbor = Harbor::new(examples::local(), &turns).await;
    let asked = harbor.drive().await;
    assert_eq!(asked.state, State::Decision);
    let question = asked.question.unwrap();
    assert_eq!(question.cause, Cause::Dispute);
    assert!(question.text.contains("1 files"));
    assert!(harbor.crew.tree().join("left.txt").exists());
    let done = harbor.retry("commit it").await;
    assert_eq!(done.state, State::Completed);
    assert_eq!(harbor.launches(), [TaskKind::Start]);
    let text = &harbor.texts()[1];
    assert!(text.contains("not committed") && text.contains("| commit it"));

    let harbor = Harbor::new(implement(), &[Turn::CloseOnly]).await;
    let failed = harbor.drive().await;
    assert_eq!(failed.state, State::Failed);
    assert!(failed.reason.unwrap().contains("no new commit"));
}

#[tokio::test]
async fn an_old_branch_moves_to_the_base_and_one_with_work_holds() {
    // The branch of an earlier start, without work and behind its base.
    let harbor = Harbor::new(implement(), &[Turn::Finish("one.txt")]).await;
    git(&harbor.crew.repo, &["branch", BRANCH]);
    let base = commit(&harbor.crew.repo, "second.txt");
    let done = harbor.drive().await;
    assert_eq!(done.state, State::Completed);
    assert!(harbor.record().start_commit == Some(base));

    let harbor = Harbor::new(implement(), &[]).await;
    let repo = &harbor.crew.repo;
    git(repo, &["checkout", "-q", "-b", BRANCH]);
    let work = commit(repo, "old.txt");
    git(repo, &["checkout", "-q", "main"]);
    held(&harbor.drive().await);
    assert!(harbor.head() == work);
    assert!(harbor.bead().await == (BeadStatus::Open, None));
    assert!(harbor.launches().is_empty());
}

#[tokio::test]
async fn a_new_driver_makes_no_second_worker_and_no_second_prompt() {
    for at in [Crash::BeforeClaim, Crash::BeforeLaunch] {
        let harbor = Harbor::new(implement(), &[Turn::Finish("one.txt")]).await;
        harbor.crash(at).await;
        let done = harbor.resume().await;
        assert_eq!(done.state, State::Completed, "{at:?}");
        assert_eq!(harbor.launches(), [TaskKind::Start]);
        assert_eq!(done.attempts.len(), 1);
    }
    let harbor = Harbor::new(implement(), &[]).await;
    harbor.crash(Crash::AfterLaunch).await;
    harbor.crew.commit("one.txt");
    harbor.crew.close().await;
    harbor.crew.status(AgentStatus::Idle);
    let done = harbor.resume().await;
    assert_eq!(done.state, State::Completed);
    assert_eq!(harbor.launches(), [TaskKind::Start]);
    assert_eq!(harbor.record().session.unwrap().name, WORKER);

    // The worker gets the prompt, and the driver stops before it writes that.
    let harbor = Harbor::new(examples::local(), &[Turn::Finish("one.txt")]).await;
    let failed = Outcome::Failed(FailureKind::Defect, "no help text".into());
    harbor.script.lock().unwrap().push_back(failed);
    harbor.crash(Crash::AfterPrompt).await;
    let finish = async {
        while harbor.progress().state != State::Waiting {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        harbor.crew.commit("two.txt");
        harbor.crew.close().await;
        harbor.crew.status(AgentStatus::Idle);
    };
    let (done, ()) = tokio::join!(harbor.resume(), finish);
    assert_eq!(done.state, State::Completed);
    assert_eq!(harbor.texts().len(), 2);
}

#[tokio::test]
async fn only_the_operator_starts_a_real_voyage() {
    let harbor = Harbor::new(examples::local(), &[Turn::Finish("one.txt")]).await;
    let runner = Runner::for_tests(harbor.store.clone());
    let start = |course: &Course, bead: &str| {
        let mut values = inputs(course);
        values.insert(Fact::Bead, bead.to_owned());
        Machine::new().start_with(course, values).unwrap()
    };
    let agent = StepCaller::Unknown("agent".into());
    let refused = runner.begin_real(&agent, "Alice".into(), start(&implement(), "x-9"));
    assert!(refused.await.is_err());

    let mut progress = harbor.progress();
    progress.state = State::Completed;
    harbor.store.save(&progress).unwrap();
    let real = runner.begin_real(&OPERATOR, "Alice".into(), start(&implement(), BEAD));
    let real = real.await.unwrap();
    assert!(!real.progress.simulation);
    let mut ship = harbor.ship();
    let done = runner.drive(&OPERATOR, &real.start.id, &mut ship).await;
    assert_eq!(done.unwrap().progress.state, State::Completed);
    assert_eq!(harbor.launches(), [TaskKind::Start]);
}

#[path = "dispatch_tests.rs"]
mod dispatch_tests;

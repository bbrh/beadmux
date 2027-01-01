//! Verify completeness and Run tests with fake sessions. The repository, the
//! commits, the diff and the judgment of the results are real.

use super::*;
use crate::course::catalog::Adapter;
use crate::course::plan::PlanChange;
use crate::course::verify::{
    Bench, CriterionState, Entry, Examiner, Place, Review, Seat, Sitting, Subject, Unverified,
};
use crate::delegate::deliver::CheckResult;
use crate::delegate::deliver::checks::{
    CHECKS_VERSION, CheckEntry, CheckExit, CheckReport, TreeState,
};

pub(super) const SECRET: &str = "a-secret-of-linear";
const CRITERIA: &str = "- The export has a header\n- The export has all rows";

/// How the next reviewer judges the second criterion. The first is met.
#[derive(Clone, Copy, Debug)]
enum Judgment {
    Met,
    Missing,
    Unverified,
    /// Met, but no place in the change shows it.
    Claimed,
    /// The result does not tell about it.
    Silent,
    /// The session ends without a result.
    Gone,
}

/// What another person does while a session examines the commit.
#[derive(Clone, Copy, Debug)]
enum Event {
    Commit,
    EditBead,
    EditChecks,
    MoveBase,
}

#[derive(Default)]
struct Room {
    checks: Vec<CheckConfig>,
    judgments: VecDeque<Judgment>,
    exits: VecDeque<CheckExit>,
    event: Option<Event>,
    /// The name of the next session instead of a new one.
    name: Option<&'static str>,
    /// The next session gives its result only after this is false.
    works: bool,
    sittings: Vec<(Seat, Sitting)>,
    prompts: Vec<String>,
    diffs: Vec<String>,
    agents: Vec<AgentChoice>,
    stopped: Vec<String>,
}

/// The fake sessions that examine a commit of the crew.
#[derive(Clone)]
pub(super) struct Panel {
    crew: Crew,
    room: Arc<Mutex<Room>>,
}

impl Panel {
    pub(super) fn new(crew: Crew) -> Self {
        let room = Room {
            checks: vec![check("test", None)],
            ..Room::default()
        };
        Self {
            crew,
            room: Arc::new(Mutex::new(room)),
        }
    }

    fn set<T>(&self, change: impl FnOnce(&mut Room) -> T) -> T {
        change(&mut self.room.lock().unwrap())
    }

    /// The commits that a kind of session examined.
    fn commits(&self, is_review: bool) -> Vec<String> {
        self.set(|room| {
            let of_kind = |seat: &Seat| matches!(seat, Seat::Reviewer(_)) == is_review;
            let own = room.sittings.iter().filter(|(seat, _)| of_kind(seat));
            own.map(|(_, sitting)| sitting.commit.clone()).collect()
        })
    }

    fn act(&self, event: Event) {
        let repo = &self.crew.repo;
        match event {
            Event::Commit => add_work(repo, "later.txt"),
            Event::EditBead => {
                let mut changed = the_bead();
                changed.acceptance_criteria = Some("- Another thing".to_owned());
                self.crew.beads.set_beads(vec![changed]);
            }
            Event::EditChecks => self.set(|room| room.checks[0].command.push("--fast".into())),
            // The base has a part of the change now.
            Event::MoveBase => {
                git(repo, &["merge", "-q", "--ff-only", &format!("{BRANCH}~1")]);
            }
        }
    }

    fn sit(&self, seat: Seat, commit: &str, result: Option<String>) {
        let is_ended = result.is_none();
        self.set(|room| {
            let number = room.sittings.len();
            let name = room
                .name
                .take()
                .map_or(format!("examiner-{number}"), str::to_owned);
            let working = AgentStatus::Running;
            let sitting = Sitting {
                examiner: Examiner {
                    session: SessionIdentity {
                        name,
                        started_at: Some(Utc::now()),
                        resume_id: None,
                    },
                    agent: "claude".to_owned(),
                    model: None,
                    sandbox: "claude".to_owned(),
                },
                commit: commit.to_owned(),
                status: match is_ended {
                    true => AgentStatus::Exited { code: Some(1) },
                    false if room.works => working,
                    false => AgentStatus::Idle,
                },
                result: result.filter(|_| !room.works).map(Ok),
            };
            room.sittings.push((seat, sitting));
        });
        if let Some(event) = self.set(|room| room.event.take()) {
            self.act(event);
        }
    }
}

fn judged(operation: Uuid, judgment: Judgment) -> Option<String> {
    let one = |criterion: usize, state: &str, evidence: &[&str]| {
        serde_json::json!({
            "criterion": criterion, "state": state, "requirement": format!("part {criterion}"),
            "detail": format!("the detail {criterion}"), "evidence": evidence,
        })
    };
    let place = ["one.txt:1"];
    let mut criteria = vec![one(1, "met", &place)];
    match judgment {
        Judgment::Met => criteria.push(one(2, "met", &place)),
        Judgment::Missing => criteria.push(one(2, "missing", &[])),
        Judgment::Unverified => criteria.push(one(2, "unverified", &[])),
        Judgment::Claimed => criteria.push(one(2, "met", &[])),
        Judgment::Silent => {}
        Judgment::Gone => return None,
    }
    let result = serde_json::json!({
        "operation": operation, "summary": format!("Seen {SECRET}"), "criteria": criteria,
    });
    Some(result.to_string())
}

impl Bench for Panel {
    async fn place(&self, branch: &str) -> Result<Option<Place>, String> {
        let repo = &self.crew.repo;
        if git(repo, &["branch", "--list", branch]).is_empty() {
            return Ok(None);
        }
        Ok(Some(Place {
            head: git(repo, &["rev-parse", branch]),
            base: git(repo, &["merge-base", "main", branch]),
        }))
    }

    async fn diff(&self, base: &str, commit: &str) -> Result<String, String> {
        let repo = &self.crew.repo;
        let diff = worktree::change(repo, &repo.join(".beads"), base, commit).await;
        diff.map_err(|error| error.to_string())
    }

    async fn checks(&self) -> Result<Vec<CheckConfig>, String> {
        Ok(self.set(|room| room.checks.clone()))
    }

    async fn authors(&self, bead: &str) -> Result<Vec<String>, String> {
        let sessions = self.crew.set(|deck| deck.sessions.clone());
        let own = sessions.into_iter().filter(|session| session.bead == bead);
        Ok(own.map(|session| session.identity.name).collect())
    }

    async fn start_review(
        &self,
        review: Review<'_>,
        _slot: Option<StartSlot>,
    ) -> Result<(), String> {
        let judgment = self.set(|room| {
            room.prompts.push(review.prompt);
            room.diffs.push(review.diff);
            room.agents.push(review.agent.clone());
            room.judgments.pop_front().unwrap_or(Judgment::Met)
        });
        let result = judged(review.operation, judgment);
        self.sit(Seat::Reviewer(review.operation), review.commit, result);
        Ok(())
    }

    async fn start_checks(
        &self,
        run: &str,
        commit: &str,
        checks: &[CheckConfig],
        _slot: Option<StartSlot>,
    ) -> Result<(), String> {
        let entries = checks.iter().map(|check| CheckEntry {
            name: check.name.clone(),
            command: check.command.clone(),
            exit: self
                .set(|room| room.exits.pop_front())
                .unwrap_or(CheckExit::Code { code: 0 }),
            changed_tree: None,
            duration_ms: Some(1),
            output: Some(format!("test rows ... FAILED {SECRET}")),
        });
        let report = CheckReport {
            version: CHECKS_VERSION,
            run: run.to_owned(),
            commit: commit.to_owned(),
            complete: true,
            checks: entries.collect(),
        };
        let text = serde_json::to_string(&report).unwrap();
        self.sit(Seat::Checks(run.to_owned()), commit, Some(text));
        Ok(())
    }

    async fn find(&self, seat: &Seat) -> Result<Option<Sitting>, String> {
        Ok(self.set(|room| {
            let found = room.sittings.iter().find(|(own, _)| own == seat);
            found.map(|(_, sitting)| sitting.clone())
        }))
    }

    async fn tree(&self, session: &str) -> Result<TreeState, String> {
        self.set(|room| {
            let mut all = room.sittings.iter();
            let own = all.find(|(_, sitting)| sitting.examiner.session.name == session);
            let head = own.ok_or("no session")?.1.commit.clone();
            Ok(TreeState { head, changed: 0 })
        })
    }

    async fn stop(&self, session: &str) {
        self.set(|room| room.stopped.push(session.to_owned()));
    }
}

fn the_bead() -> Bead {
    let mut one = bead(BEAD, "One");
    one.acceptance_criteria = Some(CRITERIA.to_owned());
    one
}

/// A commit on the branch of the bead that no worker of a voyage made.
fn add_work(repo: &Path, file: &str) {
    let has_branch = !git(repo, &["branch", "--list", BRANCH]).is_empty();
    let checked_out = repo.join(TREES).join(WORKER);
    if checked_out.exists() {
        commit(&checked_out, file);
        return;
    }
    match has_branch {
        true => git(repo, &["checkout", "-q", BRANCH]),
        false => git(repo, &["checkout", "-q", "-b", BRANCH]),
    };
    commit(repo, file);
    git(repo, &["checkout", "-q", "main"]);
}

/// A port with the bead of these tests.
async fn port(turns: &[Turn]) -> Port {
    let port = Port::new(turns).await;
    port.harbor.crew.beads.set_beads(vec![the_bead()]);
    port
}

/// One action alone on a branch with two commits.
async fn alone(action: &str) -> Port {
    let mut port = port(&[]).await;
    let repo = port.harbor.crew.repo.clone();
    add_work(&repo, "zero.txt");
    add_work(&repo, "one.txt");
    let head = port.harbor.head();
    begin_at(&mut port, action, &head).await;
    port
}

async fn begin_at(port: &mut Port, action: &str, head: &str) {
    let course = Course::standalone(NavpointDef::plain(action)).for_bead();
    let inputs = [
        (Fact::Bead, BEAD.to_owned()),
        (Fact::Commit, head.to_owned()),
    ];
    let checked = Machine::new().start_with(&course, inputs.into()).unwrap();
    let runner = Runner::for_tests(port.harbor.store.clone());
    let voyage = runner.begin_real(&OPERATOR, "Alice".into(), checked).await;
    port.harbor.id = voyage.unwrap().start.id;
}

impl Port {
    fn entries(&self) -> Vec<Entry> {
        let store = &self.harbor.store;
        store.evidence(&self.harbor.id).unwrap().entries
    }

    async fn why(&self) -> String {
        let voyage = self.harbor.store.status(&self.harbor.id).unwrap();
        self.verifier()
            .current(&voyage)
            .await
            .unwrap_err()
            .to_string()
    }

    async fn is_current(&self) -> bool {
        let voyage = self.harbor.store.status(&self.harbor.id).unwrap();
        self.verifier().current(&voyage).await.is_ok()
    }
}

fn outcome(progress: &Progress) -> (FailureKind, String) {
    match progress.attempts.last().unwrap().outcome.clone() {
        Some(Outcome::Failed(kind, why)) => (kind, why),
        _ => panic!("no failure in the state {}", progress.state),
    }
}

#[tokio::test]
async fn a_complete_change_with_passing_tests_gives_evidence_for_one_commit() {
    let mut port = port(&[Turn::Finish("one.txt")]).await;
    port.begin(&OPERATOR, &examples::local()).await.unwrap();
    let done = port.drive().await;
    assert_eq!(done.state, State::Completed);
    let voyage = port.harbor.store.status(&port.harbor.id).unwrap();
    let verified = port.verifier().current(&voyage).await.unwrap();
    let head = port.harbor.head();
    let base = git(&port.harbor.crew.repo, &["rev-parse", "main"]);
    assert!(verified.head == head && verified.base == base);
    assert!(verified.bead == BEAD && verified.branch == BRANCH);
    for entry in [&verified.completeness, &verified.tests] {
        assert!(entry.head == head && entry.base == base);
        let examiner = entry.examiner.as_ref().unwrap();
        assert_ne!(examiner.session.name, WORKER);
        assert!(entry.ended_at.is_some());
    }
    let Subject::Tests { checks, .. } = &verified.tests.subject else {
        panic!("not tests");
    };
    assert_eq!(checks, &[check("test", None)]);
    // The reviewer got the exact change and the criteria, and no credential
    // went into a record.
    port.panel.set(|room| {
        assert!(room.diffs[0].contains("+one.txt") && !room.diffs[0].contains("first.txt"));
        assert!(room.prompts[0].contains("1. The export has a header\n2. The export has all rows"));
        assert_eq!(room.stopped.len(), 2);
    });
    let record = serde_json::to_string(&port.entries()).unwrap();
    assert!(!record.contains(SECRET));
}

#[tokio::test]
async fn passing_tests_do_not_satisfy_a_missing_criterion() {
    // The checks run first and pass.
    let mut port = port(&[Turn::Finish("one.txt")]).await;
    let actions = ["implement", "run-tests", "verify-completeness"];
    let mut course = course(Fact::Bead, &actions);
    course.navpoints[2].on_failure = FailureRules::stop();
    port.panel
        .set(|room| room.judgments.push_back(Judgment::Missing));
    port.begin(&OPERATOR, &course).await.unwrap();
    let failed = port.drive().await;
    assert_eq!(failed.state, State::Failed);
    assert!(failed.facts.contains_key(&Fact::Tests));
    assert!(!failed.facts.contains_key(&Fact::Completeness));
    let (kind, why) = outcome(&failed);
    assert_eq!(kind, FailureKind::Defect);
    assert!(why.contains("criterion 2 missing: part 2. the detail 2"));
    assert!(port.why().await.contains("the voyage has none"));
}

#[tokio::test]
async fn a_correction_gets_a_fresh_review_and_fresh_tests_of_the_new_commit() {
    let turns = ["one.txt", "two.txt", "three.txt"].map(Turn::Finish);
    let mut port = port(&turns).await;
    port.panel.set(|room| {
        room.judgments.push_back(Judgment::Missing);
        room.exits.push_back(CheckExit::Code { code: 101 });
    });
    port.begin(&OPERATOR, &examples::local()).await.unwrap();
    let done = port.drive().await;
    assert_eq!(done.state, State::Completed);
    let expected = [
        "read-bead",
        "implement",
        "verify-completeness",
        "implement",
        "verify-completeness",
        "run-tests",
        "implement",
        "verify-completeness",
        "run-tests",
    ];
    assert_eq!(steps(&done), expected);
    // One worker did all corrections, and it got the findings.
    assert_eq!(port.harbor.launches(), [TaskKind::Start]);
    let texts = port.harbor.texts();
    assert!(texts[1].contains("criterion 2 missing: part 2. the detail 2"));
    assert!(texts[2].contains("exit code 101") && texts[2].contains("test rows ... FAILED"));
    assert!(!texts[2].contains(SECRET));
    let repo = &port.harbor.crew.repo;
    let commits = [2, 1, 0].map(|n| git(repo, &["rev-parse", &format!("{BRANCH}~{n}")]));
    assert!(port.panel.commits(true) == commits);
    assert!(port.panel.commits(false) == commits[1..]);
    let entries = port.entries();
    let sessions = entries
        .iter()
        .map(|e| &e.examiner.as_ref().unwrap().session.name);
    assert_eq!(sessions.collect::<std::collections::BTreeSet<_>>().len(), 5);
    assert!(port.is_current().await);
}

#[tokio::test]
async fn the_corrections_stop_at_their_budget() {
    let turns = ["1.txt", "2.txt", "3.txt", "4.txt"].map(Turn::Finish);
    let mut port = port(&turns).await;
    port.panel
        .set(|room| room.judgments = [Judgment::Missing; 9].into());
    port.begin(&OPERATOR, &examples::local()).await.unwrap();
    let asked = port.drive().await;
    assert_eq!(asked.state, State::Decision);
    assert_eq!(port.panel.commits(true).len(), 4);
    assert_eq!(port.harbor.texts().len(), 4);
}

#[tokio::test]
async fn an_action_alone_stops_with_its_report_and_corrects_nothing() {
    let cases = [
        (Judgment::Met, None, ""),
        (Judgment::Missing, Some(FailureKind::Defect), "missing"),
        (
            Judgment::Unverified,
            Some(FailureKind::Trouble),
            "not verified",
        ),
        (
            Judgment::Claimed,
            Some(FailureKind::Trouble),
            "gave no evidence",
        ),
        (Judgment::Gone, Some(FailureKind::Trouble), "gave no result"),
    ];
    for (judgment, failure, text) in cases {
        let port = alone("verify-completeness").await;
        port.panel.set(|room| room.judgments.push_back(judgment));
        check_alone(&port, failure, text).await;
    }
    let exits = [
        (CheckExit::Code { code: 0 }, None, ""),
        (
            CheckExit::Code { code: 1 },
            Some(FailureKind::Defect),
            "the check test failed: exit code 1",
        ),
        (
            CheckExit::NotStarted {
                error: "no such file".into(),
            },
            Some(FailureKind::Trouble),
            "could not run: the program did not start",
        ),
        (
            CheckExit::TimedOut,
            Some(FailureKind::Trouble),
            "time limit",
        ),
    ];
    for (exit, failure, text) in exits {
        let port = alone("run-tests").await;
        port.panel.set(|room| room.exits.push_back(exit));
        check_alone(&port, failure, text).await;
    }
}

async fn check_alone(port: &Port, failure: Option<FailureKind>, text: &str) {
    let before = port.harbor.bead().await;
    let ended = port.drive().await;
    match failure {
        None => assert_eq!(ended.state, State::Completed),
        Some(kind) => {
            assert_eq!(ended.state, State::Failed);
            let (own, why) = outcome(&ended);
            assert_eq!(own, kind, "{text}");
            assert!(why.contains(text), "expected: {text}");
        }
    }
    assert_eq!(ended.attempts.len(), 1);
    assert!(!ended.attempts[0].evidence.is_empty());
    assert!(ended.question.is_none());
    assert!(port.harbor.launches().is_empty() && port.harbor.texts().is_empty());
    assert!(port.harbor.bead().await == before);
}

#[tokio::test]
async fn a_result_without_all_criteria_is_not_a_review() {
    let port = alone("verify-completeness").await;
    port.panel
        .set(|room| room.judgments.push_back(Judgment::Silent));
    let watch = async {
        // The agent can still write the rest, so the driver waits first.
        while port.harbor.progress().state != State::Waiting {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        port.panel.set(|room| {
            room.sittings[0].1.status = AgentStatus::Exited { code: Some(0) };
        });
    };
    let (ended, ()) = tokio::join!(port.drive(), watch);
    let (kind, why) = outcome(&ended);
    assert_eq!(kind, FailureKind::Trouble);
    assert!(why.contains("does not judge the criterion 2"));
}

#[tokio::test]
async fn a_criterion_that_nobody_can_verify_asks_the_operator() {
    let mut port = port(&[Turn::Finish("one.txt")]).await;
    port.panel
        .set(|room| room.judgments.push_back(Judgment::Unverified));
    port.begin(&OPERATOR, &examples::local()).await.unwrap();
    let asked = port.drive().await;
    assert!(held(&asked).contains("criterion 2 not verified"));
    assert_eq!(port.harbor.texts().len(), 1);
    // The next reviewer gets the answer.
    assert_eq!(port.answer("I saw all rows").await.state, State::Completed);
    port.panel
        .set(|room| assert!(room.prompts[1].contains("I saw all rows")));
}

#[tokio::test]
async fn an_unavailable_required_check_never_goes_to_the_worker() {
    let mut port = port(&[Turn::Finish("one.txt")]).await;
    let missing = CheckExit::NotStarted {
        error: "no such file".into(),
    };
    port.panel.set(|room| room.exits = vec![missing; 9].into());
    port.begin(&OPERATOR, &examples::local()).await.unwrap();
    let ended = port.drive().await;
    assert_ne!(ended.state, State::Completed);
    assert_eq!(outcome(&ended).0, FailureKind::Trouble);
    assert_eq!(port.harbor.texts().len(), 1);
    assert!(!ended.facts.contains_key(&Fact::Tests));
}

#[tokio::test]
async fn an_optional_check_does_not_decide_and_only_optional_checks_do_not_pass() {
    let optional = CheckConfig {
        required: false,
        ..check("lint", None)
    };
    let port = alone("run-tests").await;
    port.panel.set(|room| {
        room.checks.push(optional.clone());
        room.exits = [CheckExit::Code { code: 0 }, CheckExit::Code { code: 1 }].into();
    });
    assert_eq!(port.drive().await.state, State::Completed);
    let entries = port.entries();
    let Subject::Tests { results, .. } = &entries[0].subject else {
        panic!("not tests");
    };
    assert!(matches!(results[1].result, CheckResult::Failed { .. }));

    let port = alone("run-tests").await;
    port.panel.set(|room| room.checks = vec![optional]);
    let (kind, why) = outcome(&port.drive().await);
    assert_eq!(kind, FailureKind::Trouble);
    assert!(why.contains("no selected check is required"));
    assert!(port.panel.commits(false).is_empty());
}

#[tokio::test]
async fn the_author_cannot_be_the_reviewer() {
    let mut port = port(&[Turn::Finish("one.txt")]).await;
    port.panel.set(|room| room.name = Some(WORKER));
    let mut course = course(Fact::Bead, &["implement", "verify-completeness"]);
    course.navpoints[1].on_failure = FailureRules::stop();
    port.begin(&OPERATOR, &course).await.unwrap();
    // The session is gone from the machine, but the voyage knows its worker.
    let ended = port.drive().await;
    let (kind, why) = outcome(&ended);
    assert_eq!(kind, FailureKind::Trouble);
    assert!(why.contains("worked on the bead"));
    assert!(!ended.facts.contains_key(&Fact::Completeness));
}

#[tokio::test]
async fn a_change_during_the_work_rejects_the_result() {
    for (action, event, text) in [
        ("verify-completeness", Event::Commit, "is at the commit"),
        (
            "verify-completeness",
            Event::EditBead,
            "the bead x-1 changed",
        ),
        (
            "verify-completeness",
            Event::MoveBase,
            "the base of the change",
        ),
        ("run-tests", Event::Commit, "is at the commit"),
        (
            "run-tests",
            Event::EditChecks,
            "configuration of the checks",
        ),
    ] {
        let port = alone(action).await;
        port.panel.set(|room| room.event = Some(event));
        let ended = port.drive().await;
        assert_eq!(ended.state, State::Failed, "{event:?}");
        let (kind, why) = outcome(&ended);
        assert_eq!(kind, FailureKind::Trouble);
        assert!(why.contains(text), "{event:?}");
        // The record keeps what the session saw.
        assert_eq!(port.entries().len(), 1);
    }
    // In a course, the runner asks before it accepts a new commit.
    let mut port = port(&[Turn::Finish("one.txt")]).await;
    port.panel.set(|room| room.event = Some(Event::Commit));
    port.begin(&OPERATOR, &examples::local()).await.unwrap();
    let asked = port.drive().await;
    assert_eq!(asked.state, State::Decision);
    assert_eq!(asked.question.unwrap().cause, Cause::Changed);
    assert!(!asked.facts.contains_key(&Fact::Completeness));
}

#[tokio::test]
async fn old_evidence_does_not_count_after_a_change() {
    for (event, text) in [
        (Event::Commit, "is at the commit"),
        (Event::EditBead, "the bead x-1 changed"),
        (Event::EditChecks, "configuration of the checks"),
        (Event::MoveBase, "the base of the change"),
    ] {
        let mut port = port(&[Turn::CloseOnly]).await;
        add_work(&port.harbor.crew.repo.clone(), "zero.txt");
        add_work(&port.harbor.crew.repo.clone(), "one.txt");
        let course = Course {
            starts_with: [Fact::Bead, Fact::Commit].into(),
            ..course(Fact::Bead, &["verify-completeness", "run-tests"])
        };
        let inputs = [
            (Fact::Bead, BEAD.to_owned()),
            (Fact::Commit, port.harbor.head()),
        ];
        let checked = Machine::new().start_with(&course, inputs.into()).unwrap();
        let runner = Runner::for_tests(port.harbor.store.clone());
        let begun = runner.begin_real(&OPERATOR, "Alice".into(), checked).await;
        port.harbor.id = begun.unwrap().start.id;
        assert_eq!(port.drive().await.state, State::Completed);
        assert!(port.is_current().await);
        port.panel.act(event);
        assert!(port.why().await.contains(text), "{event:?}");
    }
}

#[tokio::test]
async fn the_stored_outcome_and_a_foreign_reference_prove_nothing() {
    let mut port = port(&[Turn::Finish("one.txt")]).await;
    port.begin(&OPERATOR, &examples::local()).await.unwrap();
    assert_eq!(port.drive().await.state, State::Completed);
    assert!(port.is_current().await);
    let mut voyage = port.harbor.store.status(&port.harbor.id).unwrap();
    let good = voyage.clone();
    let tests = voyage.progress.facts[&Fact::Tests].clone();
    for (value, text) in [
        ("report/1".to_owned(), "not a reference"),
        (tests, "another bead, commit or action"),
        (
            format!("{}/{}", port.harbor.id, Uuid::new_v4()),
            "did not pass",
        ),
    ] {
        voyage.progress.facts.insert(Fact::Completeness, value);
        let refused = port.verifier().current(&voyage).await.unwrap_err();
        assert!(matches!(&refused, Unverified::Rejected(why) if why.contains(text)));
    }
    // A record whose results are not a pass.
    let dir = port.harbor.store.voyage_dir(&port.harbor.id).unwrap();
    let file = dir.join("evidence.json");
    let text = std::fs::read_to_string(&file).unwrap();
    let mut record: crate::course::verify::Evidence = serde_json::from_str(&text).unwrap();
    for entry in &mut record.entries {
        if let Subject::Completeness { results, .. } = &mut entry.subject {
            results[0].state = CriterionState::Missing;
        }
    }
    std::fs::write(&file, serde_json::to_string(&record).unwrap()).unwrap();
    let refused = port.verifier().current(&good).await.unwrap_err();
    assert!(refused.to_string().contains("not a pass"));
}

#[tokio::test]
async fn a_head_that_is_not_the_branch_starts_no_session() {
    let mut port = port(&[]).await;
    let repo = port.harbor.crew.repo.clone();
    add_work(&repo, "one.txt");
    let old = port.harbor.head();
    add_work(&repo, "two.txt");
    begin_at(&mut port, "verify-completeness", &old).await;
    let (kind, why) = outcome(&port.drive().await);
    assert_eq!(kind, FailureKind::Trouble);
    assert!(why.contains("Give the head of the branch"));
    assert!(port.panel.commits(true).is_empty());
}

#[tokio::test]
async fn a_new_driver_takes_the_result_and_starts_no_second_session() {
    for action in ["verify-completeness", "run-tests"] {
        let port = alone(action).await;
        port.panel.set(|room| room.works = true);
        tokio::select! {
            _ = port.drive() => panic!("the session works"),
            () = async {
                while port.harbor.progress().state != State::Waiting {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            } => {}
        }
        let voyage = port.harbor.store.status(&port.harbor.id).unwrap();
        let entry = port.entries().remove(0);
        // The session ends while no driver runs.
        port.panel.set(|room| {
            let (seat, sitting) = &mut room.sittings[0];
            sitting.status = AgentStatus::Idle;
            let text = match seat {
                Seat::Reviewer(operation) => judged(*operation, Judgment::Met).unwrap(),
                Seat::Checks(run) => serde_json::to_string(&CheckReport {
                    version: CHECKS_VERSION,
                    run: run.clone(),
                    commit: entry.head.clone(),
                    complete: true,
                    checks: vec![CheckEntry {
                        name: "test".to_owned(),
                        command: check("test", None).command,
                        exit: CheckExit::Code { code: 0 },
                        changed_tree: None,
                        duration_ms: None,
                        output: None,
                    }],
                })
                .unwrap(),
            };
            sitting.result = Some(Ok(text));
        });
        let step = ACTIONS.iter().find(|own| own.id == action).unwrap();
        assert_eq!(step.adapter(), Adapter::Verifier);
        let observed = port.adapters().observe(&voyage, step).await;
        assert!(matches!(
            observed.result.unwrap().outcome,
            Outcome::Passed(_)
        ));
        let runner = Runner::for_tests(port.harbor.store.clone());
        runner
            .resume(&OPERATOR, &port.harbor.id, None)
            .await
            .unwrap();
        assert_eq!(port.drive().await.state, State::Completed);
        assert_eq!(port.panel.set(|room| room.sittings.len()), 1);
    }
}

fn claude(model: &str) -> AgentChoice {
    AgentChoice {
        agent: Some("claude".into()),
        model: Some(model.into()),
        ..AgentChoice::default()
    }
}

/// A change of the steps by the operator.
type PlanEdit = fn(&mut Course);

/// `voyage` after a change of its steps, without the checks of the runner.
fn replanned(voyage: &Voyage, change: impl FnOnce(&mut Course)) -> Voyage {
    let mut voyage = voyage.clone();
    let mut course = voyage.course().clone();
    change(&mut course);
    voyage.progress.plans.push(PlanChange {
        by: "Alice".into(),
        at: Utc::now(),
        course,
        authorized: Vec::new(),
    });
    voyage
}

/// A complete voyage whose operator changed both checks before they ran.
async fn revised() -> Port {
    let mut port = port(&[Turn::Finish("one.txt")]).await;
    port.panel.set(|room| room.checks.push(check("lint", None)));
    port.begin(&OPERATOR, &examples::local()).await.unwrap();
    let (store, id) = (port.harbor.store.clone(), port.harbor.id.clone());
    let runner = Runner::for_tests(store.clone());
    let paused = runner.pause(&OPERATOR, &id, "Alice".into(), None);
    paused.await.unwrap();
    assert_eq!(port.drive().await.state, State::Paused);
    let voyage = store.status(&id).unwrap();
    let mut course = voyage.course().clone();
    let review = &mut course.navpoints[2].def.settings;
    review.agent = Some(claude("new-model"));
    review.instructions = Some("Count the rows".into());
    course.navpoints[3].def.settings.checks = vec!["test".into()];
    let machine = Machine::new();
    let env = Environment {
        agents: &machine.agents,
        config: &machine.config,
        project_root: Path::new("/app"),
    };
    let plan = voyage.check_plan(&course, &env).unwrap();
    let revised = runner.revise(&OPERATOR, &id, plan, Vec::new(), "Alice".into());
    revised.await.unwrap();
    runner.resume(&OPERATOR, &id, None).await.unwrap();
    assert_eq!(port.drive().await.state, State::Completed);
    port
}

#[tokio::test]
async fn a_check_uses_the_changed_steps_and_older_evidence_does_not_match_them() {
    let port = revised().await;
    port.panel.set(|room| {
        assert_eq!(room.agents, [claude("new-model")]);
        assert!(room.prompts[0].contains("Count the rows"));
    });
    let entries = port.entries();
    let Subject::Tests { checks, .. } = &entries[1].subject else {
        panic!("not tests");
    };
    assert_eq!(checks, &[check("test", None)]);

    let store = &port.harbor.store;
    let voyage = store.status(&port.harbor.id).unwrap();
    let verifier = port.verifier();
    assert!(verifier.current(&voyage).await.is_ok());
    // A change without an effect on the evidence.
    let same = replanned(&voyage, |course| {
        course.navpoints[2].def.name = "Another name".into();
        course.navpoints[3].timeout_minutes = Some(9);
    });
    assert!(verifier.current(&same).await.is_ok());
    let changes: [(PlanEdit, &str); 5] = [
        (
            |c| c.navpoints[2].def.settings.agent = Some(claude("other")),
            "settings of the navpoint verify-completeness",
        ),
        (
            |c| c.navpoints[2].def.settings.instructions = None,
            "settings of the navpoint verify-completeness",
        ),
        (
            |c| c.navpoints[3].def.settings.checks.clear(),
            "settings of the navpoint run-tests",
        ),
        (
            |c| c.navpoints[2].def = NavpointDef::plain("run-tests"),
            "does not have the navpoint verify-completeness",
        ),
        (
            |c| {
                c.navpoints.pop();
            },
            "does not have the navpoint run-tests",
        ),
    ];
    for (change, text) in changes {
        let changed = replanned(&voyage, change);
        let refused = verifier.current(&changed).await.unwrap_err();
        assert!(
            matches!(&refused, Unverified::Rejected(why) if why.contains(text)),
            "expected: {text}"
        );
        // The caller can have an old read of the voyage.
        store.save(&changed.progress).unwrap();
        assert!(verifier.current(&voyage).await.is_err(), "{text}");
        store.save(&voyage.progress).unwrap();
    }
    // The same navpoint runs again.
    let mut again = voyage.clone();
    let mut attempt = again.progress.attempts[3].clone();
    (attempt.operation, attempt.outcome) = (Uuid::new_v4(), None);
    again.progress.attempts.push(attempt);
    store.save(&again.progress).unwrap();
    let refused = verifier.current(&voyage).await.unwrap_err();
    assert!(refused.to_string().contains("newer attempt"));
}

#[tokio::test]
async fn the_worker_of_a_step_that_a_change_added_cannot_be_the_reviewer() {
    let port = revised().await;
    let mut voyage = port.harbor.store.status(&port.harbor.id).unwrap();
    // Only the changed course has the implementation.
    voyage.start.course.navpoints.remove(1);
    assert!(port.verifier().current(&voyage).await.is_ok());
    let examiner = port.entries()[0].examiner.clone().unwrap();
    voyage.progress.attempts[1].session = Some(examiner.session.name);
    let refused = port.verifier().current(&voyage).await.unwrap_err();
    assert!(refused.to_string().contains("worked on the bead"));
}

#[path = "evidence_tests.rs"]
mod evidence_tests;

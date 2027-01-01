//! The controls, the recovery and the questions of a voyage. The world of
//! the actions stays when a driver stops, as the real one does.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::Notify;
use uuid::Uuid;

use super::*;
use crate::course::control::{Decided, HoldKind};
use crate::course::question::{Cause, Choice, Place, Revision};
use crate::course::runner::{
    Actions, Found, Observed, Outcome, Progress, Report, Runner, State, Voyage,
};
use crate::decisions::memory::{MemoryBackend, Op};
use crate::decisions::{self, DecisionError, Decisions, Reply, scope_of};
use crate::delegate::{NewRun, RunLimits, RunMode, RunRecord, RunScope};
use crate::slots::StartSlot;

/// Where the driver stops.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Crash {
    BeforeLaunch,
    AfterAction,
    BeforeRecord,
}

#[derive(Default)]
struct Facts {
    launches: Vec<(String, Uuid)>,
    polls: usize,
    /// The results of the launches in their order. Without one: passed.
    script: std::collections::VecDeque<Outcome>,
    results: BTreeMap<Uuid, Outcome>,
    crash: Option<Crash>,
    session: Option<Found>,
    effect: Option<Found>,
    revision: Revision,
    /// The commit moves in this action.
    moves: bool,
    /// Holds each launch and each poll until the test ends it.
    held: bool,
    /// The note that the last launch saw.
    note: Option<String>,
}

#[derive(Clone, Default)]
struct World {
    facts: Arc<Mutex<Facts>>,
    stopped: Arc<Notify>,
}

impl World {
    fn set<T>(&self, change: impl FnOnce(&mut Facts) -> T) -> T {
        change(&mut self.facts.lock().unwrap())
    }

    fn launched(&self) -> Vec<String> {
        self.set(|f| f.launches.iter().map(|(name, _)| name.clone()).collect())
    }

    async fn crash_at(&self, at: Crash) {
        let hit = self.set(|f| f.crash == Some(at) && !f.launches.is_empty());
        let hit = hit || (at == Crash::BeforeLaunch && self.set(|f| f.crash == Some(at)));
        if hit {
            self.set(|f| f.crash = None);
            self.stopped.notify_one();
            std::future::pending::<()>().await;
        }
    }

    fn report(&self, operation: Uuid) -> Report {
        let outcome = self.set(|f| f.results.get(&operation).cloned());
        Report {
            outcome: outcome.unwrap_or_else(|| Outcome::Waiting("the agent".into())),
            evidence: vec![format!("report/{operation}")],
            session: Some("bdm-worker".into()),
        }
    }
}

impl Actions for World {
    async fn launch(
        &mut self,
        voyage: &Voyage,
        action: &Action,
        _slot: Option<StartSlot>,
    ) -> Report {
        let operation = voyage.progress.outstanding.unwrap();
        self.crash_at(Crash::BeforeLaunch).await;
        self.set(|f| {
            f.launches.push((action.id.into(), operation));
            let note = voyage.progress.decisions.last();
            f.note = note.and_then(|q| q.answer.as_ref()?.text.clone());
            let gives = action.gives.iter().map(|&fact| (fact, value(fact)));
            let next = f.script.pop_front();
            if !f.held {
                let outcome = next.unwrap_or_else(|| Outcome::Passed(gives.collect()));
                f.results.insert(operation, outcome);
            }
            if f.moves {
                f.revision.commit = Some("b".repeat(40));
            }
        });
        self.crash_at(Crash::AfterAction).await;
        self.report(operation)
    }

    async fn poll(&mut self, voyage: &Voyage, _action: &Action) -> Report {
        self.set(|f| f.polls += 1);
        self.report(voyage.progress.outstanding.unwrap())
    }

    async fn observe(&mut self, voyage: &Voyage, _action: &Action) -> Observed {
        let operation = voyage.progress.outstanding.unwrap();
        let known = self.set(|f| f.results.contains_key(&operation));
        self.set(|f| Observed {
            session: f.session.clone().unwrap_or(Found::No),
            effect: f.effect.clone().unwrap_or(Found::No),
            result: known.then(|| Report {
                outcome: f.results[&operation].clone(),
                evidence: vec!["observed".into()],
                session: None,
            }),
        })
    }

    async fn revision(&mut self, _voyage: &Voyage) -> std::result::Result<Revision, String> {
        self.crash_at(Crash::BeforeRecord).await;
        Ok(self.set(|f| f.revision.clone()))
    }
}

struct Trip {
    dir: tempfile::TempDir,
    store: CourseStore,
    world: World,
    id: String,
}

impl Trip {
    async fn new(course: Course) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = store(&dir, "app");
        let checked = Machine::new().start(&course).unwrap();
        let voyage = Runner::for_tests(store.clone())
            .begin(&OPERATOR, "Alice".into(), checked)
            .await
            .unwrap();
        Self {
            dir,
            store,
            world: World::default(),
            id: voyage.start.id,
        }
    }

    fn open_deliver_run(&self) -> RunRecord {
        let run = NewRun {
            mode: RunMode::Deliver,
            source_run: None,
            goal: "Deliver other beads.".into(),
            scope: RunScope {
                beads: vec!["other".into()],
                epic: None,
                excluded: Vec::new(),
            },
            limits: RunLimits {
                max_workers: 1,
                max_attempts: 1,
            },
            coordinator: Default::default(),
            worker: Default::default(),
            routing: None,
            claimant: "Alice".into(),
            project_root: self.dir.path().into(),
        };
        self.store.runs.create(run, Utc::now()).unwrap()
    }

    fn runner(&self) -> Runner<'static> {
        Runner::for_tests(self.store.clone())
    }

    fn progress(&self) -> Progress {
        self.store.status(&self.id).unwrap().progress
    }

    async fn drive(&self) -> Progress {
        let mut world = self.world.clone();
        let runner = self.runner();
        let voyage = runner.drive(&OPERATOR, &self.id, &mut world).await.unwrap();
        voyage.progress
    }

    fn spawn(&self) -> tokio::task::JoinHandle<Result<Voyage>> {
        let (runner, id, mut world) = (self.runner(), self.id.clone(), self.world.clone());
        tokio::spawn(async move { runner.drive(&OPERATOR, &id, &mut world).await })
    }

    /// Runs a driver that stops at `at`.
    async fn crash(&self, at: Crash) {
        self.world.set(|f| f.crash = Some(at));
        let task = self.spawn();
        tokio::time::timeout(Duration::from_secs(5), self.world.stopped.notified())
            .await
            .unwrap();
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
    }

    async fn until(&self, state: State) -> Progress {
        for _ in 0..500 {
            let progress = self.progress();
            if progress.state == state {
                return progress;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("not {state}: {:?}", self.progress());
    }

    async fn resume(&self) -> Progress {
        let woken = self
            .runner()
            .resume(&OPERATOR, &self.id, None)
            .await
            .unwrap();
        assert!(woken.needs_driver);
        self.drive().await
    }

    async fn answer(&self, question: Uuid, choice: Choice) -> Result<control::Woken> {
        let decided = Decided {
            question,
            choice,
            text: Some("use the API".into()),
        };
        let mut world = self.world.clone();
        self.runner()
            .answer(&OPERATOR, &self.id, decided, "Alice".into(), &mut world)
            .await
    }

    async fn retry(&self, navpoint: &str) -> Result<control::Woken> {
        let mut world = self.world.clone();
        self.runner()
            .retry(
                &OPERATOR,
                &self.id,
                navpoint,
                None,
                "Alice".into(),
                &mut world,
            )
            .await
    }
}

fn single(action: &str) -> Course {
    Course::standalone(NavpointDef::plain(action))
}

fn defect() -> Outcome {
    Outcome::Failed(FailureKind::Defect, "page or API?".into())
}

#[tokio::test]
async fn each_interruption_resumes_without_a_second_effect() {
    for at in [Crash::BeforeLaunch, Crash::AfterAction, Crash::BeforeRecord] {
        let trip = Trip::new(examples::local()).await;
        // The recovery does not need the one of a deliver run.
        let deliver = trip.open_deliver_run();
        trip.crash(at).await;
        let stopped = trip.progress();
        assert_eq!(stopped.state, State::Interrupted, "{at:?}");
        let operation = stopped.outstanding.unwrap();
        let done = trip.resume().await;
        assert_eq!(done.state, State::Completed, "{at:?}");
        // The first operation keeps its identity, and each action ran once.
        assert_eq!(done.attempts[0].operation, operation);
        assert_eq!(done.attempts.len(), 4);
        assert_eq!(
            trip.world.launched(),
            ["read-bead", "implement", "verify-completeness", "run-tests"]
        );
        assert_eq!(trip.store.runs.open_run().unwrap(), Some(deliver));
    }
}

#[tokio::test]
async fn resume_connects_to_a_live_session_and_an_idle_one_is_not_a_result() {
    let trip = Trip::new(single("implement")).await;
    trip.world.set(|f| {
        f.held = true;
        f.session = Some(Found::Yes("bdm-worker".into()));
        f.effect = Some(Found::Yes("a new commit".into()));
    });
    trip.crash(Crash::AfterAction).await;
    trip.runner()
        .resume(&OPERATOR, &trip.id, None)
        .await
        .unwrap();
    let task = trip.spawn();
    let waiting = trip.until(State::Waiting).await;
    assert_eq!(waiting.attempts[0].session.as_deref(), Some("bdm-worker"));
    // The session is idle and the commit exists. The voyage still waits.
    let operation = waiting.outstanding.unwrap();
    let commit = [(Fact::Commit, value(Fact::Commit))].into();
    trip.world
        .set(|f| f.results.insert(operation, Outcome::Passed(commit)));
    let done = task.await.unwrap().unwrap().progress;
    assert_eq!(done.state, State::Completed);
    assert_eq!(trip.world.launched(), ["implement"]);
}

#[tokio::test]
async fn an_ambiguous_effect_holds_for_inspection() {
    for (session, effect) in [
        (Found::No, Found::Yes("the commit abc".into())),
        (Found::Unknown("it ended".into()), Found::No),
        (Found::No, Found::Unknown("no answer".into())),
        (
            Found::Yes("bdm-worker".into()),
            Found::Unknown("no answer".into()),
        ),
    ] {
        let trip = Trip::new(single("implement")).await;
        trip.world.set(|f| {
            f.held = true;
            f.session = Some(session);
            f.effect = Some(effect);
        });
        trip.crash(Crash::AfterAction).await;
        let held = trip.resume().await;
        assert_eq!(held.state, State::Interrupted);
        assert!(held.outstanding.is_some());
        assert!(held.reason.unwrap().contains("inspect"));
        // A retry cannot replace the reconciliation.
        assert!(matches!(
            trip.retry("implement").await,
            Err(CourseError::Refused { .. })
        ));
        assert_eq!(trip.world.launched(), ["implement"]);
    }
}

#[tokio::test]
async fn a_pause_keeps_the_running_action_and_launches_nothing() {
    let trip = Trip::new(examples::local()).await;
    trip.world.set(|f| f.held = true);
    let task = trip.spawn();
    let waiting = trip.until(State::Waiting).await;
    let runner = trip.runner();
    let paused = runner
        .pause(&OPERATOR, &trip.id, "Alice".into(), None)
        .await
        .unwrap();
    assert_eq!(paused.hold.unwrap().kind, HoldKind::Pause);
    assert_eq!(paused.progress.outstanding, waiting.outstanding);
    let passed = Outcome::Passed([(Fact::Requirements, value(Fact::Requirements))].into());
    trip.world.set(|f| {
        f.held = false;
        f.results.insert(waiting.outstanding.unwrap(), passed);
    });
    let stopped = task.await.unwrap().unwrap().progress;
    assert_eq!(stopped.state, State::Paused);
    assert_eq!(stopped.current, "implement");
    assert_eq!(stopped.outstanding, None);
    assert!(stopped.facts.contains_key(&Fact::Requirements));
    assert_eq!(trip.world.launched(), ["read-bead"]);
    // A new driver does not end the pause.
    assert_eq!(trip.drive().await.state, State::Paused);
    assert_eq!(trip.world.launched(), ["read-bead"]);
    assert_eq!(trip.store.owners().unwrap()[&value(Fact::Bead)], trip.id);
    let done = trip.resume().await;
    assert_eq!(done.state, State::Completed);
    assert_eq!(done.attempts.len(), 4);
    assert_eq!(trip.store.status(&trip.id).unwrap().hold, None);
}

#[tokio::test]
async fn a_pause_before_the_driver_and_a_resume_during_an_action() {
    let trip = Trip::new(examples::local()).await;
    let runner = trip.runner();
    let pause = || runner.pause(&OPERATOR, &trip.id, "Alice".into(), None);
    pause().await.unwrap();
    assert_eq!(trip.drive().await.state, State::Paused);
    assert!(trip.world.launched().is_empty());
    trip.world.set(|f| f.held = true);
    runner.resume(&OPERATOR, &trip.id, None).await.unwrap();
    // One start only: the first one has no driver yet.
    assert!(matches!(
        runner.resume(&OPERATOR, &trip.id, None).await,
        Err(CourseError::Refused { .. } | CourseError::Busy(_))
    ));
    let task = trip.spawn();
    let waiting = trip.until(State::Waiting).await;
    pause().await.unwrap();
    let woken = runner.resume(&OPERATOR, &trip.id, None).await.unwrap();
    assert!(!woken.needs_driver);
    assert_eq!(woken.voyage.hold, None);
    assert_eq!(woken.voyage.progress.outstanding, waiting.outstanding);
    task.abort();
}

#[tokio::test]
async fn a_takeover_keeps_the_work_and_is_final() {
    // With a driver that runs, and after its loss.
    for alive in [true, false] {
        let trip = Trip::new(examples::local()).await;
        trip.world.set(|f| f.held = true);
        let task = trip.spawn();
        let waiting = trip.until(State::Waiting).await;
        if !alive {
            task.abort();
            let _ = task.await;
        }
        let runner = trip.runner();
        runner
            .take_over(&OPERATOR, &trip.id, "Alice".into(), None)
            .await
            .unwrap();
        let ended = trip.until(State::HandedOff).await;
        assert_eq!(ended.outstanding, waiting.outstanding);
        assert_eq!(ended.branch.as_deref(), Some("bead/secret-bead-1"));
        assert_eq!(ended.attempts[0].session.as_deref(), Some("bdm-worker"));
        // The evidence and the facts, for example the pull request, stay.
        assert_eq!(ended.attempts, waiting.attempts);
        assert_eq!(ended.facts, waiting.facts);
        assert!(trip.store.owners().unwrap().is_empty());
        assert!(runner.resume(&OPERATOR, &trip.id, None).await.is_err());
        assert!(trip.retry("read-bead").await.is_err());
        assert_eq!(trip.drive().await.state, State::HandedOff);
        assert_eq!(trip.world.launched(), ["read-bead"]);
    }
}

#[tokio::test]
async fn a_dialog_waits_for_the_operator_and_asks_no_question() {
    let trip = Trip::new(single("implement")).await;
    let dialog = Outcome::Dialog("bdm-worker".into());
    trip.world.set(|f| f.script.push_back(dialog.clone()));
    let inbox = MemoryBackend::new();
    inbox.add_task(&value(Fact::Bead), "Work");
    let runner = trip
        .runner()
        .with_inbox(Decisions::new(inbox.clone(), "Alice"));
    let (id, mut world) = (trip.id.clone(), trip.world.clone());
    let task = tokio::spawn(async move { runner.drive(&OPERATOR, &id, &mut world).await });
    let waiting = trip.until(State::Waiting).await;
    let first = waiting.attempts[0].deadline;
    assert!(waiting.reason.unwrap().contains("bdm attach bdm-worker"));
    assert_eq!(waiting.question, None);
    let polls = trip.world.set(|f| f.polls);
    while trip.world.set(|f| f.polls) < polls + 2 {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // The time of the dialog is not the time of the action.
    assert!(trip.progress().attempts[0].deadline > first);
    let commit = [(Fact::Commit, value(Fact::Commit))].into();
    let operation = waiting.outstanding.unwrap();
    trip.world
        .set(|f| f.results.insert(operation, Outcome::Passed(commit)));
    let done = task.await.unwrap().unwrap().progress;
    assert_eq!(done.state, State::Completed);
    assert_eq!(done.attempts.len(), 1);
    assert_eq!(trip.world.launched(), ["implement"]);
    assert_eq!(inbox.writes(), 0);
}

#[tokio::test]
async fn a_failed_import_keeps_its_question_on_the_voyage() {
    let trip = Trip::new(examples::local().from_linear()).await;
    trip.world.set(|f| {
        f.script = vec![Outcome::Failed(FailureKind::Trouble, "Linear is down".into()); 3].into();
    });
    let inbox = MemoryBackend::new();
    let runner = trip
        .runner()
        .with_inbox(Decisions::new(inbox.clone(), "Alice"));
    let mut world = trip.world.clone();
    let asked = runner.drive(&OPERATOR, &trip.id, &mut world).await.unwrap();
    assert_eq!(asked.progress.state, State::Decision);
    let question = asked.progress.question.unwrap();
    assert_eq!(question.place, Place::Voyage);
    assert_eq!(question.cause, Cause::Exhausted);
    assert!(question.text.contains("Linear is down"));
    assert_eq!(question.attempt, Some(3));
    assert_eq!(inbox.writes(), 0);
    assert!(runner.resume(&OPERATOR, &trip.id, None).await.is_err());
    assert!(trip.answer(Uuid::new_v4(), Choice::Retry).await.is_err());
    trip.answer(question.id, Choice::Retry).await.unwrap();
    let done = trip.drive().await;
    assert_eq!(done.state, State::Completed);
    assert_eq!(done.decisions.len(), 1);
    assert!(trip.answer(question.id, Choice::Stop).await.is_err());
}

/// A voyage with an inbox that asks about an unclear bead.
struct Asking {
    trip: Trip,
    inbox: MemoryBackend,
    bead: beadmux_beads::BeadId,
}

impl Asking {
    async fn new() -> Self {
        let trip = Trip::new(examples::local()).await;
        let inbox = MemoryBackend::new();
        let bead = inbox.add_task(&value(Fact::Bead), "Remove the login");
        let asking = Self { trip, inbox, bead };
        asking.read_bead();
        asking.trip.world.set(|f| f.script.push_back(defect()));
        asking
    }

    /// The adapter reads the fingerprint of the real bead.
    fn read_bead(&self) {
        let scope = scope_of(&self.inbox.bead(&self.bead).unwrap().bead);
        self.trip.world.set(|f| f.revision.issue = Some(scope));
    }

    fn edit(&self, text: &str) {
        self.inbox
            .change(&self.bead, |m| m.bead.description = Some(text.into()));
        self.read_bead();
    }

    fn decisions(&self) -> Decisions<MemoryBackend> {
        Decisions::new(self.inbox.clone(), "Alice")
    }

    fn runner(&self) -> Runner<'static, MemoryBackend> {
        self.trip.runner().with_inbox(self.decisions())
    }

    async fn drive(&self) -> Progress {
        let mut world = self.trip.world.clone();
        let runner = self.runner();
        let voyage = runner.drive(&OPERATOR, &self.trip.id, &mut world).await;
        voyage.unwrap().progress
    }

    async fn resume(&self) -> Result<Progress> {
        self.runner().resume(&OPERATOR, &self.trip.id, None).await?;
        Ok(self.drive().await)
    }

    async fn record(&self) -> decisions::Record {
        let mut records = self.decisions().list().await.unwrap();
        assert_eq!(records.len(), 1, "a decision is asked once");
        records.remove(0)
    }

    async fn reply(&self, choice: decisions::Choice) {
        let reply = Reply {
            choice,
            reason: None,
        };
        let id = self.record().await.id;
        self.decisions().answer(&id, &reply).await.unwrap();
    }
}

#[tokio::test]
async fn an_inbox_question_has_its_context_and_its_answer_continues_the_voyage() {
    let asking = Asking::new().await;
    let asked = asking.drive().await;
    assert_eq!(asked.state, State::Decision);
    let record = asking.record().await;
    let question = asked.question.unwrap();
    assert_eq!(question.place, Place::Inbox(record.id.to_string()));
    let data = &record.data;
    assert_eq!(data.kind, Some(decisions::Kind::Intent));
    assert_eq!(data.target.as_ref(), Some(&asking.bead));
    assert_eq!(data.run.as_ref(), Some(&asking.trip.id));
    let context = data.context.as_deref().unwrap();
    for part in [&asking.trip.id, "read-bead", "attempt 1", "page or API?"] {
        assert!(context.contains(part), "{context}");
    }
    assert!(data.evidence.iter().any(|item| item.contains("report/")));
    assert_eq!(data.options.len(), 3);
    let work = asking.inbox.bead(&asking.bead).unwrap().bead;
    assert!(!work.labels.iter().any(|label| label == "human"));

    // Without an answer, nothing continues and nothing asks again.
    assert!(matches!(
        asking.resume().await,
        Err(CourseError::Decision(DecisionError::NotAnswered { .. }))
    ));
    assert!(
        asking
            .trip
            .answer(question.id, Choice::Retry)
            .await
            .is_err()
    );
    // The operator corrects the bead before the answer.
    asking.edit("Remove the API.");
    asking
        .reply(decisions::Choice::Text("Remove the API.".into()))
        .await;
    let done = asking.resume().await.unwrap();
    assert_eq!(done.state, State::Completed);
    assert_eq!(
        done.issue,
        asking.trip.world.set(|f| f.revision.issue.clone())
    );
    let note = asking.trip.world.set(|f| f.note.clone());
    assert_eq!(note.as_deref(), Some("Remove the API."));
    assert_eq!(
        asking.trip.world.launched(),
        [
            "read-bead",
            "read-bead",
            "implement",
            "verify-completeness",
            "run-tests"
        ]
    );
    let record = asking.record().await;
    assert_eq!(record.delivery(), decisions::DeliveryState::Delivered);
}

#[tokio::test]
async fn an_obsolete_answer_cannot_advance() {
    // The bead changes after the answer, or a person closes the record.
    for closed in [false, true] {
        let asking = Asking::new().await;
        let old = asking.drive().await.question.unwrap();
        if closed {
            let id = asking.record().await.id;
            asking
                .inbox
                .change(&id, |m| m.bead.status = beadmux_beads::BeadStatus::Closed);
        } else {
            asking
                .reply(decisions::Choice::Option("retry".into()))
                .await;
            asking.edit("Something else.");
        }
        let held = asking.resume().await.unwrap();
        assert_eq!(held.state, State::Decision);
        assert_eq!(asking.trip.world.launched(), ["read-bead"]);
        let question = held.question.unwrap();
        assert_eq!(question.place, Place::Voyage);
        assert_ne!(question.id, old.id);
        assert!(asking.trip.answer(old.id, Choice::Retry).await.is_err());
        // The answer on the voyage is also for one revision only.
        asking
            .trip
            .answer(question.id, Choice::Retry)
            .await
            .unwrap();
        asking.edit("A third text.");
        let held = asking.drive().await;
        assert_eq!(held.state, State::Decision);
        assert_eq!(asking.trip.world.launched(), ["read-bead"]);
        let question = held.question.unwrap();
        asking
            .trip
            .answer(question.id, Choice::Retry)
            .await
            .unwrap();
        assert_eq!(asking.drive().await.state, State::Completed);
        asking.record().await;
    }
}

#[tokio::test]
async fn a_driver_that_stops_at_the_question_neither_asks_again_nor_loses_the_answer() {
    let asking = Asking::new().await;
    let asked = asking.drive().await;
    // It stopped before it stored the record id.
    let mut lost = asked.clone();
    lost.question.as_mut().unwrap().place = Place::Pending;
    asking.trip.store.save(&lost).unwrap();
    asking
        .reply(decisions::Choice::Option("retry".into()))
        .await;
    let found = asking.resume().await.unwrap();
    assert_eq!(found.state, State::Decision);
    assert_eq!(found.question, asked.question);
    // It stopped after the delivery and before it stored the answer.
    let receiver = decisions::Receiver {
        run: Some(asking.trip.id.clone()),
        ..Default::default()
    };
    let id = asking.record().await.id;
    let inbox = asking.decisions();
    inbox.deliver(&id, &receiver).await.unwrap();
    let other = decisions::Receiver::default();
    assert!(inbox.deliver_again(&id, &other).await.is_err());
    assert_eq!(asking.resume().await.unwrap().state, State::Completed);
    assert_eq!(asking.trip.world.launched().len(), 5);
}

#[tokio::test]
async fn a_failed_question_stays_open_and_a_takeover_closes_it() {
    let asking = Asking::new().await;
    asking
        .inbox
        .fail_next(Op::Create, beadmux_beads::BeadsError::Closed);
    let held = asking.drive().await;
    assert_eq!(held.state, State::Decision);
    assert_eq!(held.question.unwrap().place, Place::Pending);
    let asked = asking.resume().await.unwrap();
    assert!(matches!(asked.question.unwrap().place, Place::Inbox(_)));
    assert!(!asking.inbox.is_ready(&asking.bead));
    let (voyage, warning) = asking
        .runner()
        .take_over(&OPERATOR, &asking.trip.id, "Alice".into(), None)
        .await
        .unwrap();
    assert_eq!(warning, None);
    assert_eq!(voyage.progress.state, State::HandedOff);
    assert_eq!(asking.record().await.state(), decisions::State::Closed);
    assert!(asking.inbox.is_ready(&asking.bead));
}

#[tokio::test]
async fn the_other_answers_end_the_voyage() {
    for (choice, state) in [
        (decisions::Choice::TakeOver, State::HandedOff),
        (decisions::Choice::Option("stop".into()), State::Failed),
    ] {
        let asking = Asking::new().await;
        asking.drive().await;
        asking.reply(choice).await;
        assert_eq!(asking.resume().await.unwrap().state, state);
        assert_eq!(asking.trip.world.launched(), ["read-bead"]);
        assert!(asking.trip.store.owners().unwrap().is_empty());
    }
}

#[tokio::test]
async fn a_result_for_an_old_issue_or_an_old_commit_is_rejected() {
    let trip = Trip::new(examples::local()).await;
    trip.world.set(|f| f.held = true);
    trip.world.set(|f| f.revision.issue = Some("old".into()));
    let task = trip.spawn();
    let operation = trip.until(State::Waiting).await.outstanding.unwrap();
    let passed = Outcome::Passed([(Fact::Requirements, value(Fact::Requirements))].into());
    trip.world.set(|f| {
        f.held = false;
        f.revision.issue = Some("new".into());
        f.results.insert(operation, passed);
    });
    let held = task.await.unwrap().unwrap().progress;
    assert_eq!(held.state, State::Decision);
    assert_eq!(held.question.as_ref().unwrap().cause, Cause::Changed);
    assert!(matches!(
        held.attempts[0].outcome,
        Some(Outcome::Rejected(_))
    ));
    assert!(!held.facts.contains_key(&Fact::Requirements));
    trip.answer(held.question.unwrap().id, Choice::Retry)
        .await
        .unwrap();
    assert_eq!(trip.drive().await.state, State::Completed);

    // The reviewer read a commit that is not the head any more.
    let trip = Trip::new(single("verify-completeness")).await;
    trip.world.set(|f| {
        f.revision.commit = Some(value(Fact::Commit));
        f.moves = true;
    });
    let held = trip.drive().await;
    assert_eq!(held.state, State::Decision);
    assert!(!held.facts.contains_key(&Fact::Completeness));
}

#[tokio::test]
async fn an_edit_during_a_pause_reads_the_issue_again_and_keeps_the_commit() {
    let trip = Trip::new(examples::local()).await;
    trip.world.set(|f| {
        f.revision.issue = Some("old".into());
        let working = Outcome::Waiting("the worker".into());
        f.script = [passed_with(Fact::Requirements), working].into();
    });
    let task = trip.spawn();
    let operation = trip.until(State::Waiting).await.outstanding.unwrap();
    trip.runner()
        .pause(&OPERATOR, &trip.id, "Alice".into(), None)
        .await
        .unwrap();
    trip.world
        .set(|f| f.results.insert(operation, passed_with(Fact::Commit)));
    let ended = task.await.unwrap().unwrap().progress;
    assert_eq!(ended.state, State::Paused);
    assert_eq!(ended.current, "verify-completeness");
    let before = trip.world.launched().len();
    trip.world.set(|f| f.revision.issue = Some("new".into()));
    let held = trip.resume().await;
    assert_eq!(held.state, State::Decision);
    assert_eq!(trip.world.launched().len(), before);
    assert!(held.facts.contains_key(&Fact::Commit));
    trip.answer(held.question.unwrap().id, Choice::Retry)
        .await
        .unwrap();
    assert_eq!(trip.drive().await.state, State::Completed);
    assert_eq!(trip.world.launched()[before], "read-bead");
}

fn passed_with(fact: Fact) -> Outcome {
    Outcome::Passed([(fact, value(fact))].into())
}

#[tokio::test]
async fn a_retry_runs_only_the_last_failed_action_and_reserves_the_issue_again() {
    let trip = Trip::new(single("verify-completeness")).await;
    trip.world.set(|f| f.script.push_back(defect()));
    assert_eq!(trip.drive().await.state, State::Failed);
    assert!(trip.retry("implement").await.is_err());
    // Another voyage has the issue now.
    let checked = Machine::new().start(&examples::local()).unwrap();
    let other = trip
        .runner()
        .begin(&OPERATOR, "Bob".into(), checked)
        .await
        .unwrap();
    assert!(matches!(
        trip.retry("verify-completeness").await,
        Err(CourseError::Owned { .. })
    ));
    let runner = trip.runner();
    let mut world = World::default();
    runner
        .drive(&OPERATOR, &other.start.id, &mut world)
        .await
        .unwrap();
    trip.retry("verify-completeness").await.unwrap();
    let done = trip.drive().await;
    assert_eq!(done.state, State::Completed);
    assert_eq!(done.attempts.len(), 2);
    assert_eq!(done.decisions[0].answer.as_ref().unwrap().by, "Alice");
    assert!(trip.retry("verify-completeness").await.is_err());
}

#[tokio::test]
async fn an_agent_controls_nothing() {
    let trip = Trip::new(examples::local()).await;
    let agent = StepCaller::Unknown("agent".into());
    let before = trip.store.status(&trip.id).unwrap();
    let runner = trip.runner();
    let mut world = trip.world.clone();
    let decided = Decided {
        question: Uuid::new_v4(),
        choice: Choice::Retry,
        text: None,
    };
    let (id, by) = (&trip.id, String::new);
    assert!(runner.pause(&agent, id, by(), None).await.is_err());
    assert!(runner.take_over(&agent, id, by(), None).await.is_err());
    assert!(runner.resume(&agent, id, None).await.is_err());
    let retry = runner.retry(&agent, id, "read-bead", None, by(), &mut world);
    assert!(retry.await.is_err());
    let answer = runner.answer(&agent, id, decided, by(), &mut world);
    assert!(answer.await.is_err());
    assert_eq!(trip.store.status(id).unwrap(), before);
}

#[tokio::test]
async fn a_record_of_the_first_version_is_readable() {
    let trip = Trip::new(examples::local()).await;
    let file = trip
        .store
        .voyage_dir(&trip.id)
        .unwrap()
        .join("progress.json");
    let text = std::fs::read_to_string(&file).unwrap();
    let mut value: serde_json::Value = serde_json::from_str(&text).unwrap();
    let record = value.as_object_mut().unwrap();
    record.insert("version".into(), 1.into());
    for field in ["issue", "question", "decisions", "plans"] {
        assert!(record.remove(field).is_some());
    }
    std::fs::write(&file, value.to_string()).unwrap();
    assert_eq!(trip.drive().await.state, State::Completed);
    assert_eq!(trip.progress().version, 4);
}

impl Trip {
    /// Changes `progress.json`, as another version of `bdm` wrote it.
    fn rewrite(&self, change: impl FnOnce(&mut serde_json::Map<String, serde_json::Value>)) {
        let file = self.store.voyage_dir(&self.id).unwrap();
        let file = file.join("progress.json");
        let text = std::fs::read_to_string(&file).unwrap();
        let mut value: serde_json::Value = serde_json::from_str(&text).unwrap();
        change(value.as_object_mut().unwrap());
        std::fs::write(&file, value.to_string()).unwrap();
    }

    /// Each file of the voyage with its bytes.
    fn files(&self) -> BTreeMap<std::path::PathBuf, Vec<u8>> {
        let dir = self.store.voyage_dir(&self.id).unwrap();
        let entries = std::fs::read_dir(dir).unwrap();
        entries
            .map(|entry| entry.unwrap().path())
            .map(|path| (path.clone(), std::fs::read(path).unwrap()))
            .collect()
    }
}

#[tokio::test]
async fn a_course_and_one_action_have_the_same_controls() {
    for (course, actions) in [
        (
            examples::local(),
            vec!["read-bead", "implement", "verify-completeness", "run-tests"],
        ),
        (single("read-bead"), vec!["read-bead"]),
    ] {
        let trip = Trip::new(course.clone()).await;
        let pause = trip
            .runner()
            .pause(&OPERATOR, &trip.id, "Alice".into(), None)
            .await;
        pause.unwrap();
        assert_eq!(trip.drive().await.state, State::Paused);
        assert!(trip.world.launched().is_empty());
        trip.runner()
            .resume(&OPERATOR, &trip.id, None)
            .await
            .unwrap();
        trip.crash(Crash::AfterAction).await;
        let done = trip.resume().await;
        assert_eq!((done.state, done.id), (State::Completed, trip.id.clone()));
        assert_eq!(trip.world.launched(), actions);

        // The handoff stops all automation and keeps the operation.
        let trip = Trip::new(course).await;
        trip.world.set(|f| f.held = true);
        trip.crash(Crash::AfterAction).await;
        let before = trip.progress();
        let runner = trip.runner();
        let taken = runner.take_over(&OPERATOR, &trip.id, "Alice".into(), None);
        let (ended, _) = taken.await.unwrap();
        assert_eq!(ended.progress.state, State::HandedOff);
        assert_eq!(ended.progress.attempts, before.attempts);
        assert!(runner.resume(&OPERATOR, &trip.id, None).await.is_err());
        assert!(trip.retry("read-bead").await.is_err());
        assert_eq!(trip.drive().await.state, State::HandedOff);
        assert_eq!(trip.world.launched(), ["read-bead"]);
    }
}

#[tokio::test]
async fn starts_and_resumes_at_the_same_time_launch_one_time() {
    for course in [examples::local(), single("read-bead")] {
        let count = course.navpoints.len();
        let trip = Trip::new(course).await;
        // Four drivers start the new voyage. The winner stops in its launch.
        trip.world.set(|f| f.crash = Some(Crash::BeforeLaunch));
        let first: Vec<_> = (0..4).map(|_| trip.spawn()).collect();
        trip.world.stopped.notified().await;
        for task in first {
            task.abort();
            let _ = task.await;
        }
        let stopped = trip.progress();
        assert_eq!(stopped.attempts.len(), 1);

        let resumes: Vec<_> = (0..8)
            .map(|_| {
                let (runner, id) = (trip.runner(), trip.id.clone());
                tokio::spawn(async move { runner.resume(&OPERATOR, &id, None).await })
            })
            .collect();
        let mut accepted = 0;
        for task in resumes {
            accepted += usize::from(task.await.unwrap().is_ok());
        }
        assert_eq!(accepted, 1);
        let drivers: Vec<_> = (0..4).map(|_| trip.spawn()).collect();
        for task in drivers {
            match task.await.unwrap() {
                Ok(_) | Err(CourseError::Busy(_)) => {}
                Err(error) => panic!("{error}"),
            }
        }
        let done = trip.progress();
        assert_eq!(done.state, State::Completed);
        assert_eq!(done.attempts.len(), count);
        assert_eq!(done.attempts[0].operation, stopped.attempts[0].operation);
        assert_eq!(trip.world.launched().len(), count);
    }
}

#[tokio::test]
async fn an_interrupted_record_of_each_old_version_continues() {
    for version in 1..=3 {
        let trip = Trip::new(examples::local()).await;
        trip.crash(Crash::AfterAction).await;
        trip.rewrite(|record| {
            record.insert("version".into(), version.into());
            record.remove("plans");
            if version == 1 {
                for field in ["issue", "question", "decisions"] {
                    record.remove(field);
                }
                let attempt = record["attempts"][0].as_object_mut().unwrap();
                attempt.remove("session");
            }
        });
        // A look does not change the version.
        let before = trip.files();
        assert_eq!(trip.progress().state, State::Interrupted);
        assert_eq!(trip.progress().version, version);
        assert_eq!(trip.files(), before);
        let done = trip.resume().await;
        assert_eq!((done.state, done.attempts.len()), (State::Completed, 4));
        assert_eq!(trip.world.launched().len(), 4);
        assert_eq!(trip.progress().version, 4);
    }
}

#[tokio::test]
async fn a_record_of_a_newer_version_does_not_change() {
    let trip = Trip::new(examples::local()).await;
    trip.crash(Crash::AfterAction).await;
    trip.rewrite(|record| {
        record.insert("version".into(), 5.into());
        record.insert("state".into(), "dreaming".into());
    });
    let before = trip.files();
    let (runner, id) = (trip.runner(), trip.id.as_str());
    let operator = || "Alice".to_owned();
    let refused = [
        trip.store.status(id).map(drop),
        runner
            .pause(&OPERATOR, id, operator(), None)
            .await
            .map(drop),
        runner.resume(&OPERATOR, id, None).await.map(drop),
        trip.retry("read-bead").await.map(drop),
        trip.answer(Uuid::new_v4(), Choice::Retry).await.map(drop),
        runner
            .take_over(&OPERATOR, id, operator(), None)
            .await
            .map(drop),
        runner
            .drive(&OPERATOR, id, &mut trip.world.clone())
            .await
            .map(drop),
    ];
    for result in refused {
        let text = result.unwrap_err().to_string();
        assert!(text.contains("version 5"), "{text}");
    }
    assert_eq!(trip.files(), before);
    assert_eq!(trip.world.launched(), ["read-bead"]);
}

#[path = "plan_tests.rs"]
mod plan_tests;

/// The operator saw one attempt and sent its command two times, or after a
/// newer attempt.
#[tokio::test]
async fn a_command_for_an_old_attempt_changes_nothing() {
    const STEP: &str = "verify-completeness";
    let trip = Trip::new(single(STEP)).await;
    trip.world.set(|f| f.script = [defect(), defect()].into());
    let old = trip.drive().await.mark();
    let retry = async |seen: &str| {
        let (mut world, by) = (trip.world.clone(), "Alice".to_owned());
        let runner = trip.runner();
        let retry = runner.retry(&OPERATOR, &trip.id, STEP, Some(seen), by, &mut world);
        retry.await.map(drop)
    };
    retry(&old).await.unwrap();
    assert!(retry(&old).await.is_err(), "a driver starts already");
    let failed = trip.drive().await;
    assert_eq!((failed.state, failed.attempts.len()), (State::Failed, 2));

    // The same step failed again, so without the mark this is a valid retry.
    let before = trip.store.status(&trip.id).unwrap();
    let error = retry(&old).await.unwrap_err();
    assert!(error.to_string().contains("another attempt"), "{error}");
    assert_eq!(trip.store.status(&trip.id).unwrap(), before);
    assert_eq!(trip.world.launched().len(), 2);
    retry(&failed.mark()).await.unwrap();
    assert_eq!(trip.drive().await.attempts.len(), 3);

    // A resume for an old attempt does not end a later pause.
    let trip = Trip::new(examples::local()).await;
    let runner = trip.runner();
    let none = trip.progress().mark();
    runner
        .pause(&OPERATOR, &trip.id, "Alice".into(), None)
        .await
        .unwrap();
    trip.drive().await;
    runner
        .resume(&OPERATOR, &trip.id, Some(&none))
        .await
        .unwrap();
    trip.world
        .set(|f| f.script = [passed_with(Fact::Requirements), defect()].into());
    trip.world.set(|f| f.held = true);
    let task = trip.spawn();
    trip.until(State::Waiting).await;
    runner
        .pause(&OPERATOR, &trip.id, "Alice".into(), None)
        .await
        .unwrap();
    task.abort();
    let _ = task.await;
    let before = trip.store.status(&trip.id).unwrap();
    assert!(before.hold.is_some());
    let stale = runner.resume(&OPERATOR, &trip.id, Some(&none)).await;
    assert!(matches!(stale, Err(CourseError::Refused { .. })));
    assert_eq!(trip.store.status(&trip.id).unwrap(), before);
}

/// A second answer finds no open question, also while the first one waits for
/// its driver.
#[tokio::test]
async fn a_second_answer_is_not_taken() {
    let trip = Trip::new(single("implement")).await;
    trip.world.set(|f| {
        f.script
            .push_back(Outcome::Held("the worker is gone".into()))
    });
    let held = trip.drive().await;
    let question = held.question.unwrap().id;
    trip.answer(question, Choice::Retry).await.unwrap();
    assert!(trip.answer(question, Choice::Stop).await.is_err());
    let done = trip.drive().await;
    assert!(trip.answer(question, Choice::Retry).await.is_err());
    assert_eq!(done.decisions.len(), 1);
    let answer = done.decisions[0].answer.as_ref().unwrap();
    assert_eq!(answer.choice, Choice::Retry);
    assert_eq!(trip.world.launched().len(), 2);
}

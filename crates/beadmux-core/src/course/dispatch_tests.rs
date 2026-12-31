//! Import from Linear, Read bead and Implement in one real voyage, with fake
//! readers and the fake worker of the parent module.

use beadmux_beads::{
    BeadDetail, Comment, ExternalBead, Guarded, LinearPull, MetaBead, NewRecord, RecordUpdate,
};
use uuid::Uuid;

use super::*;
use crate::course::catalog::ACTIONS;
use crate::course::dispatch::Adapters;
use crate::course::intake::{Intake, IssueSource, Reader, ReaderStatus, Readers, Secrets};
use crate::course::publish::{HostRules, Publisher, Rules};
use crate::course::runner::Found;
use crate::course::verify::Verifier;
use crate::decisions::Backend;
use crate::delegate::deliver::publish::fake::Fake;

#[derive(Default)]
struct Desk {
    link: Option<ExternalBead>,
    pulls: usize,
    /// The problems that the next readers find.
    problems: VecDeque<&'static str>,
    readers: Vec<(Uuid, Reader)>,
}

/// The beads of the crew, a fake Linear and fake readers.
#[derive(Clone)]
struct Office {
    crew: Crew,
    desk: Arc<Mutex<Desk>>,
}

impl IssueSource for Office {
    async fn external(&self, _text: &str) -> Result<Vec<ExternalBead>, BeadsError> {
        Ok(self.desk.lock().unwrap().link.iter().cloned().collect())
    }

    async fn pull(&self, key: &str) -> Result<LinearPull, BeadsError> {
        let mut desk = self.desk.lock().unwrap();
        desk.pulls += 1;
        desk.link = Some(ExternalBead {
            id: BeadId::new(BEAD),
            title: "One".to_owned(),
            status: BeadStatus::Open,
            external_ref: format!("https://linear.app/acme/issue/{key}"),
        });
        Ok(LinearPull::default())
    }

    async fn bead(&self, id: &BeadId) -> Result<Option<Bead>, BeadsError> {
        let found = self.crew.beads.list_some(std::slice::from_ref(id)).await?;
        Ok(found.into_iter().next())
    }

    async fn detail(&self, id: &BeadId) -> Result<BeadDetail, BeadsError> {
        self.crew.beads.show(id).await
    }

    async fn comments(&self, _id: &BeadId) -> Result<Vec<Comment>, BeadsError> {
        Ok(Vec::new())
    }
}

impl Readers for Office {
    async fn start(
        &mut self,
        _bead: &BeadId,
        operation: Uuid,
        _prompt: String,
        _slot: Option<StartSlot>,
    ) -> Result<String, String> {
        let mut desk = self.desk.lock().unwrap();
        let problems = Vec::from_iter(desk.problems.pop_front());
        let result = serde_json::json!({
            "operation": operation, "clear": problems.is_empty(), "problems": problems,
            "summary": "An export",
        });
        let session = format!("reader-{}", desk.readers.len());
        let reader = Reader {
            session: session.clone(),
            status: ReaderStatus::Idle,
            result: Some(Ok(result.to_string())),
        };
        desk.readers.push((operation, reader));
        Ok(session)
    }

    async fn find(&mut self, operation: Uuid) -> Result<Option<Reader>, String> {
        let desk = self.desk.lock().unwrap();
        let found = desk.readers.iter().find(|(own, _)| *own == operation);
        Ok(found.map(|(_, reader)| reader.clone()))
    }

    async fn stop(&mut self, _session: &str) {}
}

/// The rules of the project.
#[derive(Clone, Default)]
struct Board(Arc<Mutex<Rules>>);

impl HostRules for Board {
    async fn rules(&self, _bead: &BeadId) -> Result<Rules, String> {
        Ok(self.0.lock().unwrap().clone())
    }
}

/// The beads of the crew for the publisher.
struct Tracker {
    crew: Crew,
    comments: Mutex<Vec<String>>,
}

impl Backend for Tracker {
    async fn records(&self) -> Result<Vec<MetaBead>, BeadsError> {
        Err(BeadsError::Closed)
    }

    async fn beads(&self, ids: &[BeadId]) -> Result<Vec<MetaBead>, BeadsError> {
        let found = self.crew.beads.list_some(ids).await?.into_iter();
        let meta = |bead| MetaBead {
            bead,
            metadata: None,
        };
        Ok(found.map(meta).collect())
    }

    async fn create(&self, _record: &NewRecord) -> Result<BeadId, BeadsError> {
        Err(BeadsError::Closed)
    }

    async fn update(&self, _id: &BeadId, _update: &RecordUpdate) -> Result<Guarded, BeadsError> {
        Err(BeadsError::Closed)
    }

    async fn comment(&self, _id: &BeadId, text: &str) -> Result<(), BeadsError> {
        self.comments.lock().unwrap().push(text.to_owned());
        Ok(())
    }

    async fn comments(&self, _id: &BeadId) -> Result<Vec<Comment>, BeadsError> {
        Ok(Vec::new())
    }
}

/// A harbor with a real voyage.
struct Port {
    harbor: Harbor,
    office: Office,
    panel: verify_tests::Panel,
    /// A fake `gh`, and git with a local remote.
    programs: Fake,
    tracker: Tracker,
    board: Board,
}

impl Port {
    async fn new(turns: &[Turn]) -> Self {
        let harbor = Harbor::new(implement(), turns).await;
        // The simulation of the harbor must not own the bead.
        let mut progress = harbor.progress();
        progress.state = State::Completed;
        harbor.store.save(&progress).unwrap();
        let office = Office {
            crew: harbor.crew.clone(),
            desk: Arc::default(),
        };
        let panel = verify_tests::Panel::new(harbor.crew.clone());
        let place = harbor.crew.repo.parent().unwrap();
        let tracker = Tracker {
            crew: harbor.crew.clone(),
            comments: Mutex::default(),
        };
        Self {
            programs: Fake::new(place.join("ssh"), place.join("remotes/acme/app.git")),
            harbor,
            office,
            panel,
            tracker,
            board: Board::default(),
        }
    }

    async fn begin(&mut self, caller: &StepCaller, course: &Course) -> Result<()> {
        let mut inputs = inputs(course);
        if let Some(bead) = inputs.get_mut(&Fact::Bead) {
            *bead = BEAD.to_owned();
        }
        if let Some(issue) = inputs.get_mut(&Fact::LinearIssue) {
            *issue = "ENG-123".to_owned();
        }
        let checked = Machine::new().start_with(course, inputs).unwrap();
        let runner = Runner::for_tests(self.harbor.store.clone());
        let voyage = runner.begin_real(caller, "Alice".into(), checked).await?;
        self.harbor.id = voyage.start.id;
        Ok(())
    }

    /// The adapters of a new process.
    fn adapters(
        &self,
    ) -> Adapters<
        Intake<Office, Office>,
        Worker<'_, Crew>,
        Verifier<'_, verify_tests::Panel>,
        impl Actions + Send,
    > {
        let (office, harbor) = (&self.office, &self.harbor);
        let beads = harbor.crew.beads.as_ref();
        let worker = Worker::new(harbor.store.clone(), beads, harbor.crew.clone());
        Adapters {
            intake: Intake::new(office.clone(), office.clone(), Secrets::default()),
            worker: worker.without_waits(),
            verifier: self.verifier(),
            publisher: self.publisher(),
        }
    }

    fn publisher(&self) -> Publisher<'_, Fake, Tracker, Verifier<'_, verify_tests::Panel>, Board> {
        let harbor = &self.harbor;
        let publisher = Publisher::new(
            harbor.store.clone(),
            harbor.crew.repo.clone(),
            &self.programs,
            &self.tracker,
            self.verifier(),
            self.board.clone(),
        );
        publisher.without_waits()
    }

    fn verifier(&self) -> Verifier<'_, verify_tests::Panel> {
        let harbor = &self.harbor;
        let secrets = [("LINEAR_API_KEY".to_owned(), verify_tests::SECRET.to_owned())];
        Verifier::new(
            harbor.store.clone(),
            harbor.crew.beads.as_ref(),
            self.panel.clone(),
            Secrets::new(secrets.into_iter()),
        )
    }

    async fn try_drive(&self) -> Result<Progress> {
        let runner = Runner::for_tests(self.harbor.store.clone());
        let mut adapters = self.adapters();
        let driven = runner.drive(&OPERATOR, &self.harbor.id, &mut adapters);
        Ok(driven.await?.progress)
    }

    async fn drive(&self) -> Progress {
        self.try_drive().await.unwrap()
    }

    async fn answer(&self, text: &str) -> Progress {
        let decided = Decided {
            question: self.harbor.progress().question.unwrap().id,
            choice: Choice::Retry,
            text: Some(text.to_owned()),
        };
        let runner = Runner::for_tests(self.harbor.store.clone());
        let mut adapters = self.adapters();
        let (id, by) = (&self.harbor.id, "Alice".to_owned());
        let answered = runner.answer(&OPERATOR, id, decided, by, &mut adapters);
        answered.await.unwrap();
        self.drive().await
    }

    async fn crash(&self, at: Crash) {
        self.harbor.crew.set(|s| s.crash = Some(at));
        let stopped = self.harbor.crew.stopped.clone();
        tokio::select! {
            _ = self.drive() => panic!("no crash {at:?}"),
            () = stopped.notified() => {}
        }
        let runner = Runner::for_tests(self.harbor.store.clone());
        let woken = runner.resume(&OPERATOR, &self.harbor.id).await.unwrap();
        assert!(woken.needs_driver);
    }

    fn readers(&self) -> usize {
        self.office.desk.lock().unwrap().readers.len()
    }

    /// No session started, and the bead is free.
    async fn is_untouched(&self) -> bool {
        let is_free = self.harbor.bead().await == (BeadStatus::Open, None);
        is_free && self.readers() == 0 && self.harbor.launches().is_empty()
    }
}

/// `actions` in this order. A defect gives one retry to the last one.
fn course(starts_with: Fact, actions: &[&str]) -> Course {
    let mut course = Course::new("Custom", [starts_with]);
    for action in actions {
        let at = course.navpoints.len();
        course.insert(at, NavpointDef::plain(action), FailureRules::default());
    }
    if let Some(last) = course.navpoints.last_mut() {
        last.on_failure.defect = Response::Retry { times: Some(1) };
    }
    course
}

fn steps(progress: &Progress) -> Vec<&str> {
    let attempts = progress.attempts.iter();
    attempts.map(|attempt| attempt.navpoint.as_str()).collect()
}

#[tokio::test]
async fn one_voyage_imports_reads_and_implements_in_order() {
    let mut port = Port::new(&[Turn::CloseOnly, Turn::Finish("one.txt")]).await;
    let course = course(
        Fact::LinearIssue,
        &["import-linear", "read-bead", "implement"],
    );
    let desk = port.office.desk.clone();
    desk.lock().unwrap().problems.push_back("CSV or JSON?");
    port.begin(&OPERATOR, &course).await.unwrap();

    // No worker starts before the requirements are clear.
    let open = port.drive().await;
    assert_eq!(open.state, State::Decision);
    assert_eq!(steps(&open), ["import-linear", "read-bead"]);
    assert_eq!(port.readers(), 1);
    assert!(port.harbor.launches().is_empty());
    assert!(port.harbor.bead().await == (BeadStatus::Open, None));

    // The worker closes the bead without work, and gets one correction.
    let done = port.answer("Only CSV").await;
    assert_eq!(done.state, State::Completed);
    let expected = [
        "import-linear",
        "read-bead",
        "read-bead",
        "implement",
        "implement",
    ];
    assert_eq!(steps(&done), expected);
    assert_eq!(desk.lock().unwrap().pulls, 1);
    assert_eq!(port.readers(), 2);
    assert_eq!(port.harbor.launches(), [TaskKind::Start]);
    let texts = port.harbor.texts();
    assert_eq!(texts.len(), 2);
    assert!(texts[0].contains("| Answer: Only CSV"));
    assert!(texts[0].contains("CSV or JSON?"));
    assert!(texts[1].contains("has no new commit"));
    assert!(done.facts[&Fact::Commit] == port.harbor.head());
    assert_eq!(port.harbor.bead().await.0, BeadStatus::Closed);
}

#[tokio::test]
async fn read_bead_alone_starts_no_worker() {
    let mut port = Port::new(&[]).await;
    let read = Course::standalone(NavpointDef::plain("read-bead"));
    port.begin(&OPERATOR, &read).await.unwrap();
    assert_eq!(port.drive().await.state, State::Completed);
    assert_eq!(port.readers(), 1);
    assert!(port.harbor.launches().is_empty());
    assert!(port.harbor.bead().await == (BeadStatus::Open, None));
    let id = &port.harbor.id;
    assert!(port.harbor.store.worker(id).unwrap().is_none());
}

#[tokio::test]
async fn a_new_driver_finds_the_work_of_the_right_adapter() {
    for at in [Crash::BeforeClaim, Crash::AfterLaunch, Crash::AfterPrompt] {
        let turns = match at {
            Crash::AfterPrompt => vec![Turn::CloseOnly],
            _ => vec![Turn::Finish("one.txt")],
        };
        let mut port = Port::new(&turns).await;
        let course = course(Fact::Bead, &["read-bead", "implement"]);
        port.begin(&OPERATOR, &course).await.unwrap();
        port.crash(at).await;
        // A worker works on without the driver.
        if at != Crash::BeforeClaim {
            port.harbor.crew.commit("one.txt");
            port.harbor.crew.close().await;
            port.harbor.crew.status(AgentStatus::Idle);
        }
        let done = port.drive().await;
        assert_eq!(done.state, State::Completed, "{at:?}");
        assert_eq!(port.readers(), 1, "{at:?}");
        assert_eq!(port.harbor.launches(), [TaskKind::Start], "{at:?}");
    }
}

#[tokio::test]
async fn an_action_without_an_adapter_stops_the_course_before_its_first_step() {
    let mut port = Port::new(&[]).await;
    let unknown = Course {
        starts_with: [Fact::Bead, Fact::PushedCommit].into(),
        ..course(Fact::Bead, &["read-bead", "check-ci", "implement"])
    };
    let refused = port.begin(&OPERATOR, &unknown).await;
    assert!(matches!(refused, Err(CourseError::Unavailable(action)) if action == "check-ci"));
    assert!(
        port.begin(&OPERATOR, &examples::ci_before_pr())
            .await
            .is_err()
    );
    let agent = StepCaller::Unknown("agent".into());
    let known = course(Fact::Bead, &["read-bead", "implement"]);
    assert!(port.begin(&agent, &known).await.is_err());
    assert_eq!(port.harbor.store.snapshots().unwrap().len(), 1);
    assert!(port.is_untouched().await);

    // A record that another version wrote does not run either.
    let checked = Machine::new().start_with(&unknown, inputs(&unknown));
    let runner = Runner::for_tests(port.harbor.store.clone());
    let begun = runner.begin(&OPERATOR, "Alice".into(), checked.unwrap());
    port.harbor.id = begun.await.unwrap().start.id;
    let mut progress = port.harbor.progress();
    progress.simulation = false;
    port.harbor.store.save(&progress).unwrap();
    let refused = port.try_drive().await;
    assert!(matches!(refused, Err(CourseError::Unavailable(_))));
    assert!(port.is_untouched().await);

    // The dispatcher itself also has no way for these actions.
    let voyage = port.harbor.store.status(&port.harbor.id).unwrap();
    let mut adapters = port.adapters();
    let real: Vec<&str> = ACTIONS
        .iter()
        .filter(|action| action.is_available())
        .map(|action| action.id)
        .collect();
    let expected = [
        "import-linear",
        "read-bead",
        "implement",
        "verify-completeness",
        "run-tests",
        "push-branch",
        "open-pr",
        "open-draft-pr",
    ];
    assert_eq!(real, expected);
    for action in ACTIONS.iter().filter(|action| !action.is_available()) {
        let launched = adapters.launch(&voyage, action, None).await;
        assert!(matches!(launched.outcome, Outcome::Held(_)));
        let polled = adapters.poll(&voyage, action).await;
        assert!(matches!(polled.outcome, Outcome::Held(_)));
        let observed = adapters.observe(&voyage, action).await;
        assert!(matches!(observed.effect, Found::Unknown(_)));
    }
    assert!(port.is_untouched().await);
}

#[path = "verify_tests.rs"]
mod verify_tests;

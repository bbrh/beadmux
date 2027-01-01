//! Tests of the runs. The test writes the records, and the reader of the
//! model reads them: nothing starts a driver, an agent or `bd`.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::path::{Path, PathBuf};

use beadmux_core::course::control::{Hold, HoldKind};
use beadmux_core::course::plan::ScopeChange;
use beadmux_core::course::question::{Cause, Place, Question, Revision};
use beadmux_core::course::runner::{Attempt, Next, Outcome as Ended, Progress, State};
use beadmux_core::course::{
    AgentChoice, CourseStore, Environment, Fact, FailureKind, StartInputs, examples,
};
use beadmux_core::delegate::{RunStore, StepCaller};
use beadmux_core::queue::QueueStore;
use beadmux_core::runs::Work;
use beadmux_core::runtime::SessionView;
use beadmux_core::{AgentStatus, Paths};
use chrono::TimeDelta;
use insta::assert_snapshot;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use serde::Serialize;
use serde_json::{Value, json};

use super::*;
use crate::tui::app::{Cmd, DelegateCmd, Msg, Overlay, update};
use crate::tui::decisions::RowKey;
use crate::tui::testutil::{
    beads, clock, extra_session, key, loaded, open_pr, select, session, with_prs,
};

const BEAD: &str = "bdtest-hkd.3";
const OTHER: &str = "bdtest-k2m.1";
const PR: &str = "https://example.test/demo/pull/7";
const DELEGATED: &str = "run-1a2b3c4d";

/// The id of the voyage on `bead`: the id of a real one has a random part.
fn id_of(bead: &str) -> String {
    let sum = bead.bytes().fold(7_u64, |sum, byte| {
        (sum * 31 + u64::from(byte)) & 0xffff_ffff_ffff
    });
    format!("voyage-{sum:012x}")
}

/// A voyage of the local course on `bead`, now at the navpoint `current`.
fn voyage(app: &App, bead: &str, state: State, current: &str) -> Voyage {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::new(dir.path().join("config"), dir.path().join("data"));
    let store = CourseStore::for_workspace(&paths, Path::new("/home/test/demo/.beads"));
    let machine = app.machine.as_ref().unwrap();
    let env = Environment {
        agents: &machine.agents,
        config: &machine.config,
        project_root: &machine.project_root,
    };
    let inputs: StartInputs = [(Fact::Bead, bead.to_owned())].into();
    let checked = examples::local().start(inputs, &env).unwrap();
    let start = store.record_start(&StepCaller::Operator, checked, clock());
    let mut start = start.unwrap();
    start.id = id_of(bead);
    let progress = Progress {
        version: 4,
        id: start.id.clone(),
        operator: "Alice".into(),
        branch: Some(format!("bead/{bead}")),
        simulation: true,
        limits_minutes: BTreeMap::new(),
        state,
        current: current.into(),
        attempt: 1,
        next: Next::Launch,
        reason: None,
        outstanding: None,
        updated_at: clock(),
        facts: start.inputs.clone(),
        attempts: Vec::new(),
        issue: None,
        question: None,
        decisions: Vec::new(),
        plans: Vec::new(),
    };
    Voyage {
        start,
        progress,
        hold: None,
    }
}

fn attempt(voyage: &mut Voyage, navpoint: &str, number: u32, outcome: Option<Ended>) {
    let at = clock() + TimeDelta::minutes(voyage.progress.attempts.len() as i64);
    let is_open = matches!(outcome, None | Some(Ended::Waiting(_) | Ended::Dialog(_)));
    let operation = Uuid::from_u128(voyage.progress.attempts.len() as u128 + 1);
    if is_open {
        voyage.progress.outstanding = Some(operation);
    }
    voyage.progress.attempts.push(Attempt {
        navpoint: navpoint.into(),
        number,
        started_at: at,
        deadline: at + TimeDelta::hours(1),
        operation,
        outcome,
        evidence: vec![format!("reports/{navpoint}-{number}.txt")],
        finished_at: (!is_open).then_some(at),
        session: (navpoint == "implement").then(|| "bdm-worker".to_owned()),
    });
    voyage.progress.current = navpoint.into();
    voyage.progress.attempt = number;
}

fn passed() -> Option<Ended> {
    Some(Ended::Passed(StartInputs::new()))
}

fn failed(text: &str) -> Option<Ended> {
    Some(Ended::Failed(FailureKind::Defect, text.into()))
}

fn pause(voyage: &mut Voyage) {
    voyage.progress.state = State::Paused;
    voyage.hold = Some(Hold {
        kind: HoldKind::Pause,
        by: "Alice".into(),
        at: clock(),
        reason: Some("check the API first".into()),
    });
}

fn ask(voyage: &mut Voyage, place: Place) {
    voyage.progress.state = State::Decision;
    voyage.progress.question = Some(Question {
        id: Uuid::from_u128(9),
        cause: Cause::Unclear,
        navpoint: voyage.progress.current.clone(),
        attempt: Some(1),
        operation: None,
        text: "Page or API?".into(),
        evidence: vec!["src/login.rs".into()],
        revision: Revision::default(),
        asked_at: clock(),
        place,
        answer: None,
    });
}

/// Paused after a return: the check found a defect.
fn returned(app: &App) -> Voyage {
    let mut voyage = voyage(app, BEAD, State::Running, "read-bead");
    attempt(&mut voyage, "read-bead", 1, passed());
    attempt(&mut voyage, "implement", 1, passed());
    attempt(
        &mut voyage,
        "verify-completeness",
        1,
        failed("The logout is missing."),
    );
    voyage.progress.current = "implement".into();
    voyage.progress.attempt = 2;
    pause(&mut voyage);
    voyage
}

/// The records of a workspace.
struct Space {
    _dir: tempfile::TempDir,
    paths: Paths,
    workspace: PathBuf,
    sessions: Vec<SessionView>,
}

impl Space {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        Self {
            paths: Paths::new(dir.path().join("config"), dir.path().join("data")),
            workspace: dir.path().join("demo/.beads"),
            sessions: Vec::new(),
            _dir: dir,
        }
    }

    fn write(&self, file: &Path, value: &impl Serialize) {
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, serde_json::to_string(value).unwrap()).unwrap();
    }

    /// The voyages of the workspace are only `voyages`, and the driver of each
    /// one runs.
    fn read(&self, voyages: &[Voyage]) -> Found {
        let store = CourseStore::for_workspace(&self.paths, &self.workspace);
        let dir = |id: &str| store.voyage_dir(id).unwrap();
        let all = dir(&id_of(BEAD));
        let _ = fs::remove_dir_all(all.parent().unwrap());
        let mut drivers = Vec::new();
        for voyage in voyages {
            let dir = dir(&voyage.start.id);
            self.write(&dir.join("start.json"), &voyage.start);
            self.write(&dir.join("progress.json"), &voyage.progress);
            let control = json!({ "version": 1, "hold": voyage.hold });
            self.write(&dir.join("control.json"), &control);
            let driver = File::create(dir.join("driver.lock")).unwrap();
            driver.lock().unwrap();
            drivers.push(driver);
        }
        let sessions = Ok(self.sessions.clone());
        let work = Work::read(&self.paths, &self.workspace, sessions, Ok(beads()));
        Found {
            runs: work.runs(),
            fleet: store.fleet().unwrap(),
        }
    }

    fn queue(&self, beads: &[&str]) {
        let entry = |bead: &&str| {
            json!({
                "bead": bead, "added_by": "operator", "added_at": clock(), "approved_at": clock(),
            })
        };
        let entries: Vec<Value> = beads.iter().map(entry).collect();
        let file = QueueStore::for_workspace(&self.paths, &self.workspace).record_file();
        self.write(&file, &json!({ "version": 2, "entries": entries }));
    }

    /// A coordinated run on the epic bdtest-hkd. Its coordinator is the
    /// project session `bdm-root-demo`.
    fn delegate(&self) {
        let store = RunStore::for_workspace(&self.paths, &self.workspace);
        let none = json!({ "agent": null, "model": null, "effort": null });
        let run = json!({
            "version": 2, "id": DELEGATED, "mode": "implement", "state": "active",
            "goal": "Finish the epic.",
            "scope": { "epic": "bdtest-hkd", "beads": [] },
            "limits": { "max_workers": 2, "max_attempts": 2 },
            "coordinator": none, "worker": none,
            "coordinator_session": "bdm-root-demo",
            "coordinator_start": {
                "name": "bdm-root-demo", "started_at": started(), "resume_id": null,
            },
            "coordinator_intent": null, "replaced": [], "claimant": "Alice",
            "project_root": "/work/demo",
            "created_at": started(), "updated_at": started(), "ended_at": null, "note": null,
            "beads": {
                "bdtest-hkd.1": {
                    "state": "verified", "attempts": 1, "session": "bdm-gone",
                    "sessions": ["bdm-gone"], "updated_at": started(),
                },
            },
            "applied": {}, "decisions": [], "last_visit": null,
        });
        self.write(&store.record_file(DELEGATED).unwrap(), &run);
    }
}

/// The time of the sessions of the test data.
fn started() -> DateTime<Utc> {
    session(BEAD, AgentStatus::Running).session.created_at
}

struct Tui {
    app: App,
    space: Space,
    /// The voyages of the last read.
    voyages: Vec<Voyage>,
    sent: Vec<Request>,
    copied: Vec<String>,
}

impl Tui {
    fn new(voyages: impl FnOnce(&App) -> Vec<Voyage>) -> Self {
        Self::with(loaded(110, 50), Space::new(), voyages)
    }

    fn with(app: App, space: Space, voyages: impl FnOnce(&App) -> Vec<Voyage>) -> Self {
        let voyages = voyages(&app);
        let mut tui = Self {
            app,
            space,
            voyages: Vec::new(),
            sent: Vec::new(),
            copied: Vec::new(),
        };
        tui.fleet(voyages);
        tui
    }

    /// The reader finds these voyages and the other records.
    fn fleet(&mut self, voyages: Vec<Voyage>) {
        let found = self.space.read(&voyages);
        self.voyages = voyages;
        self.send(Msg::Runs(Box::new(Event::Found(found))));
    }

    /// The reader finds the changed records.
    fn refresh(&mut self) {
        self.fleet(self.voyages.clone());
    }

    fn found(&self) -> &Found {
        self.app.runs.as_ref().unwrap()
    }

    fn window(&self) -> &Window {
        match &self.app.overlay {
            Some(Overlay::Runs(window)) => window,
            other => panic!("{other:?}"),
        }
    }

    /// Selects the run `id` with `j` presses.
    fn go(&mut self, id: &str) {
        self.keys("g");
        for _ in 0..20 {
            if self.selected().unwrap().id == id {
                return;
            }
            self.keys("j");
        }
        panic!("no {id}: {}", self.draw());
    }

    /// The labels of the runs in the list.
    fn labels(&self) -> Vec<&'static str> {
        let rows = self.window().rows(self.found());
        rows.iter().map(|run| run.label()).collect()
    }

    fn selected(&self) -> Option<&Run> {
        self.window().target(self.found())
    }

    fn send(&mut self, msg: Msg) {
        for cmd in update(&mut self.app, msg) {
            match cmd {
                Cmd::Voyage(request) => self.sent.push(request),
                Cmd::Copy { text, .. } => self.copied.push(text),
                // They change no run.
                Cmd::LoadDetail(_) | Cmd::StreamPane(_) | Cmd::LoadSummary | Cmd::Bell => {}
                Cmd::DropInputQueue(_) | Cmd::LoadDecisions => {}
                Cmd::Queue(crate::tui::queue::Request::LoadRoom) => {}
                Cmd::Delegate(_, DelegateCmd::Open) => {}
                cmd => panic!("{cmd:?}"),
            }
        }
    }

    fn keys(&mut self, keys: &str) {
        for c in keys.chars() {
            self.code(KeyCode::Char(c));
        }
    }

    fn code(&mut self, code: KeyCode) {
        self.send(key(code));
    }

    fn message(&self) -> &str {
        self.app.flash.as_ref().map_or("", |f| f.text.as_str())
    }

    fn done(&mut self, result: Result<String, String>) {
        let id = self.sent.last().unwrap().id.clone();
        self.send(Msg::Runs(Box::new(Event::Done { id, result })));
    }

    fn draw(&self) -> String {
        let screen = self.app.screen;
        let mut terminal = Terminal::new(TestBackend::new(screen.width, screen.height)).unwrap();
        terminal
            .draw(|frame| {
                crate::tui::view::render(&self.app, frame);
            })
            .unwrap();
        terminal.backend().to_string()
    }

    fn words(&self) -> String {
        let screen = self.draw().replace(['│', '"'], " ");
        screen.split_whitespace().collect::<Vec<_>>().join(" ")
    }
}

/// One voyage in each state that the operator must tell apart.
fn all(app: &App) -> Vec<Voyage> {
    let mut finished = voyage(app, "bdtest-1", State::Completed, "run-tests");
    attempt(&mut finished, "run-tests", 1, passed());
    finished.progress.facts.insert(Fact::PullRequest, PR.into());
    let mut running = voyage(app, "bdtest-2", State::Running, "run-tests");
    attempt(&mut running, "run-tests", 1, None);
    let mut decision = voyage(app, "bdtest-3", State::Running, "read-bead");
    attempt(&mut decision, "read-bead", 1, failed("Not clear"));
    ask(&mut decision, Place::Inbox("bdtest-dec".into()));
    let mut dialog = voyage(app, "bdtest-4", State::Waiting, "implement");
    let shown = Some(Ended::Dialog("bdm-worker".into()));
    attempt(&mut dialog, "implement", 1, shown);
    let mut all = vec![finished, running, returned(app), dialog, decision];
    for (minutes, voyage) in (0..).zip(&mut all) {
        voyage.start.started_at += TimeDelta::minutes(minutes);
    }
    all
}

#[test]
fn the_list_tells_the_state_of_each_run() {
    let mut tui = Tui::new(all);
    tui.keys("gW");
    assert_snapshot!("list", tui.draw());
    // The runs that need the operator are first.
    let wanted = [
        "needs a decision",
        "dialog in the session",
        "paused",
        "running",
        "completed",
    ];
    assert_eq!(tui.labels(), wanted);
    // To look at the runs does nothing.
    tui.keys("jjkGg");
    for _ in 0..5 {
        if tui.selected().is_some() {
            tui.code(KeyCode::Enter);
            tui.keys("jkGg");
            tui.code(KeyCode::Esc);
        }
        tui.code(KeyCode::Right);
        tui.code(KeyCode::Tab);
        tui.keys("j");
    }
    tui.code(KeyCode::Esc);
    assert!(tui.app.overlay.is_none());
    assert_eq!(tui.sent, []);
}

#[test]
fn the_detail_tells_why_the_work_returned_and_resume_names_its_step() {
    let mut tui = Tui::new(|app| vec![returned(app)]);
    select(&mut tui.app, BEAD);
    tui.keys("W");
    tui.code(KeyCode::Enter);
    assert_snapshot!("detail", tui.draw());
    tui.keys("y");
    assert_eq!(tui.copied, ["reports/verify-completeness-1.txt"]);
    tui.keys("r");
    assert!(tui.words().contains("Resume the voyage at Implement? y/n"));
    assert_eq!(tui.sent, []);
    tui.code(KeyCode::Enter);
    assert_eq!(tui.sent, [], "Enter does not resume");
    tui.keys("y");
    assert_eq!(tui.sent.len(), 1);
    // The command is for the attempt that the operator saw.
    let seen = Control::Resume {
        attempt: Some(Uuid::from_u128(3).to_string()),
    };
    assert_eq!(tui.sent[0].control, seen);
    assert_eq!(tui.sent[0].id, id_of(BEAD));
    // One command at a time.
    tui.keys("r");
    assert!(tui.message().contains("still runs"));
    tui.done(Err("cannot resume it".into()));
    assert_eq!(tui.message(), "cannot resume it");
    // The voyage moves while the question is open: nothing goes out.
    tui.keys("r");
    let mut moved = returned(&tui.app);
    moved.progress.current = "run-tests".into();
    tui.fleet(vec![moved]);
    assert!(tui.message().contains("sent nothing"));
    tui.keys("y");
    assert_eq!(tui.sent.len(), 1);
    // The same step with a new attempt is another question too.
    tui.keys("r");
    let mut again = tui.voyages[0].clone();
    attempt(&mut again, "run-tests", 2, failed("timeout"));
    pause(&mut again);
    tui.fleet(vec![again]);
    assert!(tui.message().contains("sent nothing"));
    tui.keys("y");
    assert_eq!(tui.sent.len(), 1);
}

#[test]
fn pause_retry_answer_and_takeover_go_to_the_selected_voyage() {
    let mut tui = Tui::new(|app| {
        let mut running = voyage(app, BEAD, State::Running, "implement");
        attempt(&mut running, "implement", 1, None);
        vec![running]
    });
    tui.keys("gWR");
    assert!(tui.message().contains("failed last"));
    tui.keys("e");
    assert!(tui.message().contains("pause the run first"));
    tui.keys("pnot now");
    // Another voyage gets the first place. The command keeps its voyage.
    let mut asked = voyage(&tui.app, OTHER, State::Running, "read-bead");
    attempt(&mut asked, "read-bead", 1, failed("Not clear"));
    ask(&mut asked, Place::Voyage);
    tui.fleet(vec![asked, tui.voyages[0].clone()]);
    tui.code(KeyCode::Enter);
    let reason = Some("not now".to_owned());
    assert_eq!(tui.sent[0].control, Control::Pause { reason });
    assert_eq!(tui.sent[0].id, id_of(BEAD));
    tui.done(Ok("paused".into()));
    tui.keys("T");
    assert!(tui.words().contains("This ends the voyage."));
    tui.code(KeyCode::Enter);
    assert_eq!(tui.sent[1].control, Control::TakeOver { reason: None });
    tui.done(Ok("done".into()));

    tui.keys("gr");
    assert!(tui.message().contains("Press a to answer"));
    tui.keys("R");
    assert!(tui.words().contains("Run Read bead one more time? y/n"));
    tui.keys("y");
    let navpoint = "read-bead".to_owned();
    let attempt = Some(Uuid::from_u128(1).to_string());
    assert_eq!(tui.sent[2].control, Control::Retry { navpoint, attempt });
    assert_eq!(tui.sent[2].id, id_of(OTHER));
    tui.done(Ok("done".into()));
    tui.keys("a");
    tui.code(KeyCode::Enter);
    tui.send(Msg::Paste("use the API".into()));
    tui.code(KeyCode::Enter);
    let decided = Decided {
        question: Uuid::from_u128(9),
        choice: Choice::Retry,
        text: Some("use the API".into()),
    };
    assert_eq!(tui.sent[3].control, Control::Answer(decided));
}

#[test]
fn a_dialog_goes_to_its_session_and_a_decision_to_the_inbox() {
    let mut tui = Tui::new(all);
    let view = session(BEAD, AgentStatus::Waiting);
    let name = view.session.name.clone();
    tui.send(Msg::Sessions(std::sync::Arc::new(vec![view])));
    let mut voyages = all(&tui.app);
    voyages[3].progress.attempts[0].session = Some(name.clone());
    voyages[3].progress.attempts[0].outcome = Some(Ended::Dialog(name));
    tui.fleet(voyages);
    // The decision is first, the dialog is second.
    tui.keys("gWa");
    match &tui.app.overlay {
        Some(Overlay::Decisions(inbox)) => {
            let record = RowKey::Record(BeadId::new("bdtest-dec"));
            assert_eq!(inbox.selected, Some(record));
        }
        other => panic!("{other:?}"),
    }
    tui.code(KeyCode::Esc);
    tui.keys("gWgjr");
    assert!(tui.message().contains("answer the dialog in the session"));
    tui.keys("a");
    assert!(tui.app.overlay.is_none());
    assert_eq!(tui.app.selected_bead().unwrap().id.as_str(), BEAD);
    assert_eq!(tui.sent, []);
}

#[test]
fn an_edit_changes_only_the_remaining_steps() {
    let mut tui = Tui::new(|app| vec![returned(app)]);
    tui.keys("We");
    assert!(tui.words().contains("Edit workflow: the remaining steps"));
    // The cursor is on the first step that can change.
    tui.keys("kx");
    assert!(tui.message().contains("did this step already"));
    tui.keys("jK");
    assert!(tui.message().contains("did this step already"));
    tui.keys("r");
    assert!(tui.message().contains("s saves them"));
    tui.keys("s");
    assert!(tui.message().contains("did not change"));
    // Without the tests.
    tui.keys("Gx");
    tui.keys("s");
    let screen = tui.words();
    assert!(screen.contains("Give the run these steps? y/n"), "{screen}");
    assert!(screen.contains("The run stays paused"));
    assert_eq!(tui.sent, []);
    tui.keys("y");
    assert_eq!(tui.sent.len(), 1);
    let Control::Revise(plan, authorized) = &tui.sent[0].control else {
        panic!("{:?}", tui.sent);
    };
    assert_eq!(plan.course().navpoints.len(), 3);
    assert!(authorized.is_empty());
    tui.done(Err("cannot do it".into()));
    // The edit stays for another try.
    assert!(matches!(tui.app.overlay, Some(Overlay::Course(_))));
    tui.keys("sy");
    tui.done(Ok("done".into()));
    assert!(tui.window().detail);
}

#[test]
fn more_external_scope_needs_its_own_key() {
    let mut tui = Tui::new(|app| vec![returned(app)]);
    tui.keys("We");
    let Some(Overlay::Course(window)) = &mut tui.app.overlay else {
        panic!("no editor");
    };
    let editor = window.editor.as_mut().unwrap();
    editor.course.navpoints[1].def.settings.agent = Some(AgentChoice {
        agent: Some("codex".into()),
        ..AgentChoice::default()
    });
    // A key checks the course again.
    tui.keys("jks");
    let screen = tui.words();
    assert!(screen.contains("do more outside this machine"), "{screen}");
    assert!(
        screen.contains("the agent codex sends the bead"),
        "{screen}"
    );
    tui.keys("y");
    assert_eq!(tui.sent, [], "y permits nothing");
    tui.keys("A");
    let Control::Revise(_, authorized) = &tui.sent[0].control else {
        panic!("{:?}", tui.sent);
    };
    assert_eq!(*authorized, [ScopeChange::Agent("codex".into())]);
}

#[test]
fn an_edit_of_a_voyage_that_continues_cannot_go_out() {
    let mut tui = Tui::new(|app| vec![returned(app)]);
    tui.keys("WeGx");
    let mut resumed = returned(&tui.app);
    resumed.hold = None;
    resumed.progress.state = State::Running;
    tui.fleet(vec![resumed]);
    tui.keys("s");
    assert!(
        tui.message().contains("pause the run first"),
        "{}",
        tui.message()
    );
    assert_eq!(tui.sent, []);
}

#[test]
fn the_details_and_the_activity_show_the_run() {
    let mut tui = Tui::new(all);
    select(&mut tui.app, BEAD);
    let screen = tui.words();
    let line = "paused · step 2 of 4 · Implement ·";
    assert!(screen.contains(line), "{screen}");
    assert!(screen.contains("check the API first"));
    let line = activity_line(&tui.app).unwrap();
    let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
    assert_eq!(
        text,
        "Runs · 2 need attention · 2 running · 0 queued  W opens the list"
    );
}

#[test]
fn a_finished_implementation_and_a_finished_voyage_differ() {
    let mut tui = Tui::new(all);
    tui.keys("gWG");
    tui.code(KeyCode::Enter);
    assert!(tui.words().contains(&format!(
        "The voyage is finished. Its pull request is {PR}."
    )));
    tui.keys("y");
    assert_eq!(tui.copied, [PR]);
    tui.code(KeyCode::Esc);
    tui.keys("k");
    tui.code(KeyCode::Enter);
    let text = "The implementation is finished. The voyage is not: 1 step left.";
    assert!(tui.words().contains(text));
}

/// The app of a project with each kind of run: a voyage that waits for its
/// checks, a failed one, a coordinated run with its coordinator and a helper,
/// an idle agent, an agent with a dialog and a queue entry.
fn mixed(app: App) -> Tui {
    let mut space = Space::new();
    let mut coordinator = session("", AgentStatus::Running);
    coordinator.session.name = "bdm-root-demo".into();
    let mut helper = session("bdtest-hkd.3", AgentStatus::Running);
    helper.session.owner = Some("bdm-root-demo".into());
    space.sessions = vec![
        coordinator,
        helper,
        session("bdtest-q7d", AgentStatus::Idle),
        extra_session("bdtest-q7d", AgentStatus::Waiting, 2),
    ];
    space.delegate();
    space.queue(&["bdtest-k2m.1"]);
    Tui::with(app, space, |app| {
        let mut checks = voyage(app, "bdtest-a91", State::Waiting, "run-tests");
        let pending = Some(Ended::Waiting("2 checks did not finish".into()));
        attempt(&mut checks, "run-tests", 1, pending);
        checks
            .progress
            .facts
            .insert(Fact::DraftPullRequest, PR.into());
        let mut broken = voyage(app, "bdtest-k2m", State::Failed, "run-tests");
        attempt(&mut broken, "run-tests", 2, failed("The test login fails."));
        broken.progress.reason = Some("The test login fails.".into());
        vec![checks, broken]
    })
}

#[test]
fn a_mixed_project_shows_each_run_one_time_in_each_filter() {
    let mut tui = mixed(loaded(110, 50));
    tui.keys("gW");
    assert_snapshot!("mixed", tui.draw());
    let wanted: [(&str, &[&str]); 5] = [
        (
            "All",
            &[
                "dialog in the session",
                "running",
                "idle",
                "running",
                "queued",
                "failed",
            ],
        ),
        ("Needs attention", &["dialog in the session"]),
        ("Running", &["running", "idle", "running"]),
        ("Queued", &["queued"]),
        ("Finished", &["failed"]),
    ];
    for (name, labels) in wanted {
        assert_eq!(tui.window().filter.label(), name);
        assert_eq!(tui.labels(), labels, "{name}");
        let count = format!("›{name} {}", labels.len());
        assert!(tui.words().contains(&count), "{}", tui.words());
        // A change of the filter selects a row that the operator sees.
        assert!(tui.selected().is_some());
        tui.code(KeyCode::Right);
    }
    assert_eq!(tui.window().filter, Filter::All);
    tui.code(KeyCode::Left);
    assert_eq!(tui.labels(), ["failed"]);
}

#[test]
fn a_coordinated_run_opens_from_each_of_its_beads() {
    let mut tui = mixed(loaded(110, 50));
    for bead in ["bdtest-hkd", "bdtest-hkd.1", "bdtest-hkd.2", "bdtest-hkd.3"] {
        select(&mut tui.app, bead);
        tui.keys("W");
        let rows = tui.window().rows(tui.found());
        let ids: Vec<&str> = rows.iter().map(|run| run.id.as_str()).collect();
        assert_eq!(ids, [DELEGATED], "{bead}");
        // The other runs are one key away, and the selection stays.
        assert!(tui.words().contains("tab: the project · needs attention 1"));
        tui.code(KeyCode::Tab);
        assert_eq!(tui.labels().len(), 6);
        assert_eq!(tui.selected().unwrap().id, DELEGATED);
        // `b` and `Esc` go back to the same bead.
        tui.keys("b");
        assert!(tui.app.overlay.is_none());
        assert_eq!(tui.app.selected_bead().unwrap().id.as_str(), bead);
        tui.keys("W");
        tui.code(KeyCode::Esc);
        assert_eq!(tui.app.selected_bead().unwrap().id.as_str(), bead);
    }
    tui.keys("W");
    tui.code(KeyCode::Enter);
    assert_snapshot!("coordinated", tui.draw());
    // Two agents on one bead are two runs.
    tui.code(KeyCode::Esc);
    tui.code(KeyCode::Esc);
    select(&mut tui.app, "bdtest-q7d");
    assert!(tui.words().contains("Implement · idle · bdm-bdtest-q7d W"));
    tui.keys("W");
    assert_eq!(tui.labels(), ["dialog in the session", "idle"]);
    tui.code(KeyCode::Esc);
    // A bead without a run opens the project.
    tui.space.queue(&[]);
    tui.refresh();
    select(&mut tui.app, "bdtest-k2m.1");
    tui.keys("W");
    assert!(!tui.window().only_bead);
    tui.code(KeyCode::Tab);
    assert!(tui.words().contains("No run on this bead."));
}

#[test]
fn the_reasons_differ_and_browsing_changes_nothing() {
    let mut tui = mixed(loaded(110, 50));
    let mut asked = voyage(&tui.app, OTHER, State::Running, "read-bead");
    attempt(&mut asked, "read-bead", 1, failed("Not clear"));
    ask(&mut asked, Place::Inbox("bdtest-dec".into()));
    tui.fleet([tui.voyages.clone(), vec![asked]].concat());
    tui.keys("gW");
    let reasons = [
        "the agent waits for a prompt",
        "Page or API?",
        "2 checks did not finish",
        "The test login fails.",
    ];
    for reason in reasons {
        let rows = tui.window().rows(tui.found());
        let has = |run: &&Run| {
            let found = run.reason.as_deref();
            found.is_some_and(|text| text.contains(reason))
        };
        let with: Vec<&&Run> = rows.iter().filter(|run| has(run)).collect();
        assert_eq!(with.len(), 1, "{reason}");
        assert!(tui.words().contains(reason), "{reason}");
    }
    // `Tui::send` stops the test at a command that is not a read.
    for _ in 0..8 {
        tui.code(KeyCode::Enter);
        assert!(tui.words().contains("Steps"));
        tui.code(KeyCode::PageDown);
        tui.code(KeyCode::Esc);
        tui.keys("j");
    }
    assert_eq!(tui.sent, []);
}

#[test]
fn a_narrow_window_keeps_the_filters_and_the_selected_run() {
    let mut tui = mixed(loaded(44, 24));
    tui.keys("gWG");
    assert_snapshot!("narrow", tui.draw());
    assert!(tui.words().contains("› bdtest-k2m"));
}

#[test]
fn a_project_without_runs_tells_how_to_start() {
    let mut app = loaded(110, 50);
    update(&mut app, key(KeyCode::Char('W')));
    let mut tui = Tui {
        app,
        space: Space::new(),
        voyages: Vec::new(),
        sent: Vec::new(),
        copied: Vec::new(),
    };
    assert!(tui.words().contains("Reading the runs…"));
    tui.keys("japrsob");
    tui.code(KeyCode::Enter);
    tui.fleet(Vec::new());
    assert_snapshot!("empty", tui.draw());
    tui.code(KeyCode::Right);
    assert!(tui.words().contains("No run here."));
    tui.keys("jkaprsob");
    assert_eq!(tui.sent, []);
}

#[test]
fn the_selection_stays_on_its_run() {
    let mut tui = mixed(loaded(110, 50));
    tui.keys("gW");
    tui.go(&id_of("bdtest-a91"));
    // A new run gets a place above it.
    let mut asked = voyage(&tui.app, OTHER, State::Running, "read-bead");
    attempt(&mut asked, "read-bead", 1, failed("Not clear"));
    ask(&mut asked, Place::Voyage);
    let old = tui.voyages.clone();
    tui.fleet([old.clone(), vec![asked]].concat());
    assert_eq!(tui.selected().unwrap().id, id_of("bdtest-a91"));

    // It goes away: no other run gets its keys.
    tui.fleet(vec![old[1].clone()]);
    assert!(tui.selected().is_none());
    assert!(tui.words().contains("The selected run is not in this list"));
    tui.keys("prRaTesoby");
    assert!(tui.app.flash.is_none(), "{}", tui.message());
    assert!(matches!(tui.app.overlay, Some(Overlay::Runs(_))));
    assert_eq!(tui.sent, []);
    // It comes back, for example after a short read error.
    tui.fleet(old.clone());
    assert_eq!(tui.selected().unwrap().id, id_of("bdtest-a91"));
    tui.code(KeyCode::Enter);
    tui.fleet(vec![old[1].clone()]);
    assert!(
        tui.words()
            .contains("This run is not in the list any more.")
    );
    tui.keys("pa");
    tui.code(KeyCode::Esc);
    tui.keys("j");
    assert!(tui.selected().is_some());

    // A run that leaves the filter does not give its keys to the next one.
    tui.fleet(old.clone());
    tui.keys("g");
    tui.code(KeyCode::Right);
    tui.code(KeyCode::Right);
    tui.go(&id_of("bdtest-a91"));
    let mut stopped = old.clone();
    stopped[0].progress.state = State::Interrupted;
    tui.fleet(stopped);
    assert!(tui.selected().is_none());
}

#[test]
fn a_new_agent_with_an_old_name_is_not_the_agent_of_the_old_run() {
    let mut tui = mixed(loaded(110, 50));
    select(&mut tui.app, BEAD);
    // The project session is a later one with the same name.
    for view in &mut tui.space.sessions {
        view.session.created_at += TimeDelta::hours(1);
        view.session.owner = None;
    }
    tui.refresh();
    tui.keys("W");
    tui.go(DELEGATED);
    tui.keys("s");
    assert_eq!(tui.message(), "This run has no agent session now.");
    tui.code(KeyCode::Enter);
    assert!(tui.words().contains("coordinator bdm-root-demo · gone"));
}

#[test]
fn the_keys_open_the_present_places_of_the_other_runs() {
    let mut tui = mixed(loaded(110, 50));
    let to = |tui: &mut Tui, source: Source, label: &str| {
        tui.app.overlay = None;
        tui.keys("gWg");
        for _ in 0..6 {
            let run = tui.selected().unwrap();
            if run.source == source && run.label() == label {
                return;
            }
            tui.keys("j");
        }
        panic!("no {label}");
    };
    let views = tui.space.sessions.clone();
    tui.send(Msg::Sessions(std::sync::Arc::new(views)));
    to(&mut tui, Source::Session, "dialog in the session");
    tui.keys("p");
    assert!(tui.message().contains("press s"));
    tui.keys("a");
    assert!(tui.app.overlay.is_none());
    let shown = tui.app.selected_session().unwrap();
    assert_eq!(shown.session.name, "bdm-bdtest-q7d-2");

    to(&mut tui, Source::Queue, "queued");
    tui.keys("r");
    assert!(tui.message().contains("press o"));
    tui.keys("b");
    let bead = tui.app.selected_bead().unwrap();
    assert_eq!(bead.id.as_str(), "bdtest-k2m.1");
    to(&mut tui, Source::Queue, "queued");
    tui.keys("o");
    assert!(tui.app.overlay.is_none());
    assert!(tui.app.queue.focus);
    tui.code(KeyCode::Esc);

    to(&mut tui, Source::Delegated, "running");
    tui.keys("T");
    assert!(tui.message().contains("press o"));
    tui.keys("o");
    assert!(matches!(tui.app.overlay, Some(Overlay::Delegate(_))));
    assert_eq!(tui.sent, []);
}

#[test]
fn the_details_show_the_checks_of_the_pull_request() {
    let mut app = with_prs(110, 50);
    app.set_machine(crate::tui::testutil::machine());
    let mut tui = mixed(app);
    select(&mut tui.app, "bdtest-hkd");
    tui.keys("W");
    tui.code(KeyCode::Tab);
    tui.go(&id_of("bdtest-a91"));
    tui.code(KeyCode::Enter);
    let screen = tui.words();
    assert!(screen.contains(&format!("PR {PR} y copies it")), "{screen}");
    assert!(screen.contains("Checks ✓ passing"), "{screen}");
    let mut pr = open_pr(7, "Session store", "bead/bdtest-hkd.2", 5);
    pr.checks = Some(beadmux_core::pr_list::Checks::NonePassed);
    tui.send(Msg::PullRequests {
        scope: beadmux_core::config::PrScope::Mine,
        result: Ok(vec![pr]),
    });
    assert!(tui.words().contains("Checks – none passed"));
}

#[test]
fn a_record_that_bdm_cannot_read_does_not_hide_the_others() {
    let mut tui = mixed(loaded(110, 50));
    let store = RunStore::for_workspace(&tui.space.paths, &tui.space.workspace);
    fs::write(store.record_file(DELEGATED).unwrap(), "{").unwrap();
    tui.refresh();
    tui.keys("gW");
    let text = format!("bdm cannot read {DELEGATED}: ");
    assert!(tui.words().contains(&text), "{}", tui.words());
    assert!(tui.labels().contains(&"queued"));
}

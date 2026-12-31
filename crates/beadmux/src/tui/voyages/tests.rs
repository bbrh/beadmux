//! Tests of the voyages. The records are values of the test: nothing starts a
//! driver, an agent or `bd`.

use std::collections::BTreeMap;
use std::path::Path;

use beadmux_core::course::control::{Hold, HoldKind};
use beadmux_core::course::plan::ScopeChange;
use beadmux_core::course::question::{Cause, Revision};
use beadmux_core::course::runner::{Attempt, Next, Progress};
use beadmux_core::course::{
    AgentChoice, CourseStore, Environment, Fact, FailureKind, StartInputs, examples,
};
use beadmux_core::delegate::StepCaller;
use beadmux_core::{AgentStatus, Paths};
use chrono::TimeDelta;
use insta::assert_snapshot;
use ratatui::Terminal;
use ratatui::backend::TestBackend;

use super::*;
use crate::tui::app::{Cmd, Msg, Overlay, update};
use crate::tui::decisions::RowKey;
use crate::tui::testutil::{clock, key, loaded, select, session};

const BEAD: &str = "bdtest-hkd.3";
const OTHER: &str = "bdtest-k2m.1";
const PR: &str = "https://example.test/pull/7";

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
    // The id has a random part.
    start.id = format!("voyage-{bead}");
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
        session: (navpoint == "implement").then(|| format!("bdm-{}", voyage.start.id)),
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

struct Tui {
    app: App,
    sent: Vec<Request>,
    copied: Vec<String>,
}

impl Tui {
    fn new(voyages: impl FnOnce(&App) -> Vec<Voyage>) -> Self {
        let app = loaded(110, 50);
        let voyages = voyages(&app);
        let mut tui = Self {
            app,
            sent: Vec::new(),
            copied: Vec::new(),
        };
        tui.fleet(voyages);
        tui
    }

    fn fleet(&mut self, voyages: Vec<Voyage>) {
        let fleet = Fleet {
            voyages,
            unreadable: 0,
        };
        self.send(Msg::Voyage(Box::new(Event::Fleet(Ok(fleet)))));
    }

    fn send(&mut self, msg: Msg) {
        for cmd in update(&mut self.app, msg) {
            match cmd {
                Cmd::Voyage(request) => self.sent.push(request),
                Cmd::Copy { text, .. } => self.copied.push(text),
                Cmd::StartAgent { .. } | Cmd::StartAgents { .. } | Cmd::Course(_) => {
                    panic!("{cmd:?}")
                }
                _ => {}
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
        self.send(Msg::Voyage(Box::new(Event::Done { id, result })));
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
    let shown = Some(Ended::Dialog("bdm-voyage-bdtest-4".into()));
    attempt(&mut dialog, "implement", 1, shown);
    vec![finished, running, returned(app), decision, dialog]
}

#[test]
fn the_list_tells_the_state_of_each_voyage() {
    let mut tui = Tui::new(all);
    tui.keys("gW");
    assert_snapshot!("list", tui.draw());
    // The voyages that need the operator are first.
    let Some(Ok(fleet)) = &tui.app.voyages else {
        panic!("no voyages");
    };
    let labels: Vec<&str> = ordered(fleet).iter().map(|(_, s)| s.label()).collect();
    let wanted = [
        "needs a decision",
        "dialog in the session",
        "paused",
        "running",
        "finished",
    ];
    assert_eq!(labels, wanted);
    // To look at the voyages does nothing.
    tui.keys("jjkGg");
    for _ in 0..5 {
        tui.code(KeyCode::Enter);
        tui.keys("jkGg");
        tui.code(KeyCode::Esc);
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
    assert_eq!(tui.sent[0].control, Control::Resume);
    assert_eq!(tui.sent[0].id, format!("voyage-{BEAD}"));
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
}

#[test]
fn pause_retry_answer_and_takeover_go_to_the_selected_voyage() {
    let mut tui = Tui::new(|app| {
        let mut running = voyage(app, BEAD, State::Running, "implement");
        attempt(&mut running, "implement", 1, None);
        vec![running]
    });
    tui.keys("WR");
    assert!(tui.message().contains("failed last"));
    tui.keys("e");
    assert!(tui.message().contains("pause the voyage first"));
    tui.keys("pnot now");
    // Another voyage gets the first place. The command keeps its voyage.
    let mut asked = voyage(&tui.app, OTHER, State::Running, "read-bead");
    attempt(&mut asked, "read-bead", 1, failed("Not clear"));
    ask(&mut asked, Place::Voyage);
    let Some(Ok(fleet)) = tui.app.voyages.clone() else {
        panic!("no voyages");
    };
    tui.fleet(vec![asked, fleet.voyages[0].clone()]);
    tui.code(KeyCode::Enter);
    let reason = Some("not now".to_owned());
    assert_eq!(tui.sent[0].control, Control::Pause { reason });
    assert_eq!(tui.sent[0].id, format!("voyage-{BEAD}"));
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
    assert_eq!(tui.sent[2].control, Control::Retry { navpoint });
    assert_eq!(tui.sent[2].id, format!("voyage-{OTHER}"));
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
    voyages[4].progress.attempts[0].session = Some(name);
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
    tui.keys("Wgjr");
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
    assert!(tui.words().contains("Change the remaining steps"));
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
    assert!(
        screen.contains("Give the voyage these steps? y/n"),
        "{screen}"
    );
    assert!(screen.contains("The voyage stays paused"));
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
    match &tui.app.overlay {
        Some(Overlay::Voyages(window)) => assert!(window.detail),
        other => panic!("{other:?}"),
    }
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
        tui.message().contains("pause the voyage first"),
        "{}",
        tui.message()
    );
    assert_eq!(tui.sent, []);
}

#[test]
fn the_details_and_the_activity_show_the_voyage() {
    let mut tui = Tui::new(all);
    select(&mut tui.app, BEAD);
    let screen = tui.words();
    let line = "paused · step 2 of 4 · Implement ·";
    assert!(screen.contains(line), "{screen}");
    assert!(screen.contains("check the API first"));
    // One line, without a second call for the dialog and the decision.
    let line = activity_line(&tui.app).unwrap();
    let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
    assert_eq!(text, "Voyages · 1 running · 3 waiting  W opens the list");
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

//! Tests of the workflow editor. The answers come from a course library
//! in a temporary directory. No test starts a driver, an agent or `bd`.

use std::path::Path;

use beadmux_core::Paths;
use beadmux_core::course::runner::{Next, Progress};
use beadmux_core::course::{CourseStore, Response};
use beadmux_core::delegate::StepCaller;
use chrono::TimeDelta;
use ratatui::Terminal;
use ratatui::backend::TestBackend;

use super::*;
use crate::tui::app::{App, Cmd, Msg, Overlay, update};
use crate::tui::testutil::{
    beads, beads_closed, clock, ctrl, key, loaded, press, press_start, select, session, type_text,
};
use beadmux_core::AgentStatus;
use std::sync::Arc;

const BEAD: &str = "bdtest-hkd.3";
const OTHER: &str = "bdtest-k2m.1";

/// The TUI, with a library that answers at once.
struct Tui {
    app: App,
    store: CourseStore,
    /// The simulations that the operator confirmed.
    starts: Vec<CheckedStart>,
    /// The number of saves.
    saves: usize,
    /// The commands that are not for the editor.
    other: Vec<String>,
    voyages: Vec<Voyage>,
    /// The next start fails with this text.
    fail: Option<String>,
    _dir: tempfile::TempDir,
}

impl Tui {
    fn new(width: u16, height: u16) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::new(dir.path().join("config"), dir.path().join("data"));
        Self {
            app: loaded(width, height),
            store: CourseStore::for_workspace(&paths, Path::new("/home/test/demo/.beads")),
            starts: Vec::new(),
            saves: 0,
            other: Vec::new(),
            voyages: Vec::new(),
            fail: None,
            _dir: dir,
        }
    }

    /// The window on `bead`.
    fn open(bead: &str) -> Self {
        let mut tui = Self::new(110, 60);
        select(&mut tui.app, bead);
        tui.press('V');
        tui
    }

    fn send(&mut self, msg: Msg) {
        let mut cmds = update(&mut self.app, msg);
        while !cmds.is_empty() {
            let mut next = Vec::new();
            for cmd in cmds {
                match cmd {
                    Cmd::Course(request) => {
                        let event = self.answer(request);
                        next.extend(update(&mut self.app, Msg::Course(Box::new(event))));
                    }
                    // The commands of a change of the selection or the beads.
                    Cmd::LoadDetail { .. } | Cmd::ReloadBeads => {}
                    cmd => self.other.push(format!("{cmd:?}")),
                }
            }
            cmds = next;
        }
    }

    fn answer(&mut self, request: Request) -> Event {
        let operator = StepCaller::Operator;
        match request {
            Request::Load => Event::Loaded(Ok(Found {
                library: self.store.load().unwrap(),
                voyages: Ok(self.voyages.clone()),
            })),
            Request::Save {
                window,
                course,
                seen,
            } => {
                self.saves += 1;
                let saved = self.store.save_course(&operator, &course, seen.as_deref());
                Event::Saved {
                    window,
                    course,
                    result: saved.map_err(|e| e.to_string()),
                }
            }
            Request::Start { window, start } => Event::Started {
                window,
                name: start.course().name.clone(),
                result: match self.fail.take() {
                    Some(error) => Err(error),
                    None => {
                        self.starts.push(start.as_ref().clone());
                        let started = self.store.record_start(&operator, *start, clock());
                        Ok(started.unwrap().id)
                    }
                },
            },
        }
    }

    fn press(&mut self, c: char) {
        self.send(key(KeyCode::Char(c)));
    }

    fn keys(&mut self, keys: &str) {
        keys.chars().for_each(|c| self.press(c));
    }

    fn code(&mut self, code: KeyCode) {
        self.send(key(code));
    }

    fn enter(&mut self) {
        self.code(KeyCode::Enter);
    }

    /// Replaces the text of the active input.
    fn text(&mut self, text: &str) {
        self.send(ctrl('u'));
        self.keys(text);
    }

    fn window(&self) -> &Window {
        match &self.app.overlay {
            Some(Overlay::Course(window)) => window,
            other => panic!("{other:?}"),
        }
    }

    fn editor(&self) -> &Editor {
        self.window().editor.as_ref().expect("an open editor")
    }

    fn ids(&self) -> Vec<&str> {
        let steps = self.editor().course.navpoints.iter();
        steps.map(|n| n.id.as_str()).collect()
    }

    /// Selects the row with this section and name in the start list.
    fn row(&mut self, section: Section, name: &str) {
        let rows = self.window().rows();
        let at = rows
            .iter()
            .position(|row| row.section() == section && row.name() == name)
            .unwrap_or_else(|| panic!("no row {name:?} in {rows:?}"));
        self.press('g');
        (0..at).for_each(|_| self.press('j'));
    }

    /// Adds the action with this title after the selected navpoint.
    fn add(&mut self, title: &str) {
        self.press('a');
        let library = self.window().navpoints();
        let at = library.iter().position(|def| def.name == title).unwrap();
        (0..at).for_each(|_| self.press('j'));
        self.enter();
    }

    /// Selects a field in the form of a navpoint.
    fn field(&mut self, field: StepField) {
        for _ in 0..20 {
            match &self.window().dialog {
                Some(Dialog::Step(form)) if form.field == field => return,
                Some(Dialog::Step(_)) => self.code(KeyCode::Tab),
                other => panic!("{other:?}"),
            }
        }
        panic!("no field {field:?}");
    }

    fn message(&self) -> &str {
        self.app.flash.as_ref().map_or("", |f| f.text.as_str())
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

    /// The words on the screen, without the borders and the line ends.
    fn words(&self) -> String {
        let screen = self.draw().replace(['│', '"'], " ");
        screen.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    /// A voyage of one action alone on `bead`, `minutes` after the clock.
    fn ran(&mut self, action: &str, bead: &str, state: State, minutes: i64) {
        let course = Course::standalone(NavpointDef::plain(action)).for_bead();
        let window = Window::new(0, Issue::None);
        let mut values = StartInputs::new();
        for fact in &course.starts_with {
            values.insert(*fact, "a1".repeat(20));
        }
        values.insert(Fact::Bead, bead.to_owned());
        let machine = self.app.machine.as_ref().unwrap();
        let env = Environment {
            agents: &machine.agents,
            config: &machine.config,
            project_root: &machine.project_root,
        };
        assert_eq!(window.issue, Issue::None);
        let checked = course.start(values, &env).unwrap();
        let at = clock() + TimeDelta::minutes(minutes);
        let start = self
            .store
            .record_start(&StepCaller::Operator, checked, at)
            .unwrap();
        let progress = Progress {
            version: 1,
            id: start.id.clone(),
            operator: "secret-operator".to_owned(),
            branch: None,
            simulation: true,
            limits_minutes: BTreeMap::new(),
            state,
            current: action.to_owned(),
            attempt: 1,
            next: Next::Stop,
            reason: None,
            outstanding: None,
            updated_at: at,
            facts: start.inputs.clone(),
            attempts: Vec::new(),
            issue: None,
            question: None,
            decisions: Vec::new(),
            plans: Vec::new(),
        };
        self.voyages.insert(
            0,
            Voyage {
                start,
                progress,
                hold: None,
            },
        );
    }
}

#[test]
fn chart_repeat_adjust_save_run_a_copy_and_reuse_on_another_issue() {
    let mut tui = Tui::open(BEAD);
    // The first row is the empty course.
    tui.enter();
    assert_eq!(tui.ids(), Vec::<&str>::new());
    tui.add("Implement");
    tui.add("Verify completeness");
    tui.add("Run tests");
    // A second check after the tests, with its own identity.
    tui.press('k');
    tui.press('c');
    tui.press('J');
    assert_eq!(
        tui.ids(),
        [
            "implement",
            "verify-completeness",
            "run-tests",
            "verify-completeness-2"
        ]
    );

    // Another reviewer, and a return to the implementation at most 3 times.
    tui.enter();
    tui.text("Second opinion");
    tui.field(StepField::Agent);
    tui.code(KeyCode::Right);
    tui.field(StepField::Instructions);
    tui.keys("Look for omissions.");
    tui.field(StepField::Defect);
    tui.code(KeyCode::Left);
    tui.field(StepField::DefectTo);
    tui.code(KeyCode::Right);
    tui.field(StepField::DefectTimes);
    tui.code(KeyCode::Right);
    tui.enter();
    let step = tui.editor().course.navpoints[3].clone();
    assert_eq!(step.def.name, "Second opinion");
    let settings = &step.def.settings;
    assert_eq!(
        settings.instructions.as_deref(),
        Some("Look for omissions.")
    );
    assert!(settings.agent.as_ref().unwrap().agent.is_some());
    assert_eq!(
        step.on_failure.defect,
        Response::ReturnTo {
            navpoint: "implement".to_owned(),
            times: Some(3)
        }
    );
    // The first check did not change.
    let first = &tui.editor().course.navpoints[1];
    assert_eq!(first.def, NavpointDef::plain("verify-completeness"));
    let screen = tui.words();
    assert!(screen.contains("defect → return to implement up to 3 times"));
    assert!(tui.starts.is_empty());

    tui.press('s');
    tui.text("Two reviews");
    tui.enter();
    assert_eq!(tui.message(), "Saved the workflow Two reviews.");
    let saved = tui.store.load().unwrap().courses;
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0], tui.editor().course);
    assert!(!tui.editor().changed());

    // A one-off copy: the library keeps the saved course.
    tui.press('G');
    tui.press('x');
    assert_eq!(tui.ids().len(), 3);
    assert!(tui.editor().changed());
    tui.press('r');
    assert!(tui.starts.is_empty(), "only y starts");
    tui.enter();
    assert!(tui.starts.is_empty(), "Enter does not start");
    tui.press('y');
    assert!(tui.app.overlay.is_none());
    assert!(tui.message().starts_with("Started the simulation voyage-"));
    assert!(tui.message().ends_with(" of Two reviews. W shows it."));
    assert_eq!(tui.starts.len(), 1);
    assert_eq!(tui.starts[0].inputs()[&Fact::Bead], BEAD);
    assert_eq!(tui.starts[0].course().navpoints.len(), 3);
    assert_eq!(tui.store.load().unwrap().courses, saved);

    // The recent copy and the saved course run on another issue.
    select(&mut tui.app, OTHER);
    tui.press('V');
    tui.row(Section::Recent, "Two reviews");
    tui.press('r');
    assert_eq!(tui.starts.len(), 1);
    tui.press('y');
    assert_eq!(tui.starts[1].inputs()[&Fact::Bead], OTHER);
    assert_eq!(tui.starts[1].course(), tui.starts[0].course());
    tui.press('V');
    tui.row(Section::Saved, "Two reviews");
    tui.press('r');
    tui.press('y');
    assert_eq!(tui.starts[2].course(), &saved[0]);
}

#[test]
fn a_move_that_changes_a_return_asks_first() {
    let mut tui = Tui::open(BEAD);
    tui.row(Section::Start, "Local implementation");
    tui.enter();
    let before = tui.editor().course.clone();
    // The tests move before the completeness check.
    tui.press('G');
    tui.press('K');
    let screen = tui.words();
    assert!(screen.contains("This change gives a return another meaning"));
    assert!(screen.contains("now runs implement, verify-completeness again"));
    assert!(screen.contains("after runs implement, run-tests, verify-completeness again"));
    tui.press('n');
    assert_eq!(tui.editor().course, before);
    tui.press('K');
    tui.press('y');
    assert_eq!(tui.ids()[2..], ["run-tests", "verify-completeness"]);

    // The target after its source: the order is not valid, so nothing runs.
    tui.press('K');
    assert!(tui.words().contains("not valid: implement is not earlier"));
    tui.press('y');
    tui.press('r');
    assert!(tui.window().dialog.is_none());
    assert!(
        tui.message().starts_with("Not ready: "),
        "{}",
        tui.message()
    );
    assert!(tui.words().contains("Not ready"));
    tui.press('S');
    tui.text("Bad order");
    tui.enter();
    assert!(
        tui.message().starts_with("Not saved: "),
        "{}",
        tui.message()
    );
    assert!(tui.store.load().unwrap().courses.is_empty());

    // A remove of the target asks too. The remove of another one does not.
    tui.code(KeyCode::Esc);
    tui.press('y');
    tui.enter();
    tui.press('x');
    assert_eq!(tui.ids()[0], "implement");
    tui.press('x');
    assert!(tui.words().contains("implement is not in the workflow"));
}

#[test]
fn a_wrong_order_names_the_missing_input() {
    let mut tui = Tui::open(BEAD);
    tui.enter();
    tui.add("Implement");
    tui.add("Verify completeness");
    tui.press('K');
    assert_eq!(tui.ids(), ["verify-completeness", "implement"]);
    let problems = tui.editor().check.clone().unwrap_err();
    assert_eq!(
        problems,
        ["verify-completeness needs a commit: only the later step implement gives it."]
    );
    tui.press('r');
    assert!(tui.window().dialog.is_none());
}

#[test]
fn one_action_runs_alone_after_its_prerequisites() {
    let mut tui = Tui::open(BEAD);
    tui.row(Section::Navpoints, "Read bead");
    assert!(
        tui.words()
            .contains("Ready: p shows the plan, r simulates it.")
    );
    tui.press('r');
    let screen = tui.words();
    assert!(screen.contains("one attempt: each failure ends the run"));
    assert!(screen.contains("nothing leaves the machine"), "{screen}");
    tui.press('y');
    let start = tui.starts.pop().unwrap();
    assert!(start.course().is_standalone());
    assert_eq!(start.inputs().len(), 1);

    tui.press('V');
    tui.row(Section::Navpoints, "Verify completeness");
    assert!(tui.words().contains("Not ready: It needs a commit."));
    tui.press('r');
    assert!(tui.message().contains("It needs a commit"));
    // The editor shows the value to type.
    tui.press('G');
    tui.enter();
    tui.text("abc");
    tui.enter();
    assert!(tui.message().contains("use the full commit id"));
    tui.text(&"a1".repeat(20));
    tui.enter();
    // One action has no other navpoint.
    tui.press('a');
    assert!(tui.window().dialog.is_none());
    tui.press('r');
    tui.press('y');
    assert_eq!(tui.starts[0].inputs()[&Fact::Commit], "a1".repeat(20));

    tui.press('V');
    tui.row(Section::Navpoints, "Import from Linear");
    assert!(tui.words().contains("It starts from a Linear issue."));
    tui.row(Section::Start, "Branch CI before PR");
    tui.press('r');
    assert!(tui.message().contains("It needs a target branch"));
    tui.press('G');
    tui.enter();
    tui.keys("main");
    tui.enter();
    assert!(tui.words().contains("writes to a remote service"));
    let order = "push the branch → wait for the CI of the branch → open the PR";
    assert!(tui.words().contains(order));
    tui.press('r');
    assert!(tui.message().starts_with("Cannot simulate: it writes"));
    assert_eq!(tui.starts.len(), 1);
}

#[test]
fn a_linear_reference_starts_a_course_with_an_import() {
    let mut tui = Tui::new(110, 60);
    // The project root has no bead.
    tui.press('g');
    tui.press('V');
    assert!(tui.words().contains("none: press i"));
    tui.press('i');
    tui.keys("nothing here");
    tui.enter();
    assert!(tui.message().starts_with("No bead has this id"));
    tui.send(ctrl('u'));
    let address = "https://linear.app/team/issue/eng-42/a-title?x=1";
    tui.send(Msg::Paste(address.to_owned()));
    tui.enter();
    assert_eq!(tui.window().issue, Issue::Linear("ENG-42".to_owned()));
    tui.row(Section::Navpoints, "Read bead");
    assert!(tui.words().contains("Run Import from Linear first."));

    tui.row(Section::Start, "Local implementation");
    tui.enter();
    assert!(tui.words().contains("adds Import from Linear"));
    assert_eq!(tui.ids()[0], "read-bead", "the course itself has no import");
    tui.press('r');
    tui.press('y');
    let start = &tui.starts[0];
    assert_eq!(start.inputs()[&Fact::LinearIssue], "ENG-42");
    assert_eq!(start.course().navpoints[0].id, "import-linear");

    // The bead id wins over the form of a Linear key.
    tui.press('V');
    tui.press('i');
    tui.keys(BEAD);
    tui.enter();
    assert_eq!(tui.window().issue.id(), Some(BEAD));
}

#[test]
fn a_bead_that_changes_closes_the_start_question() {
    let mut tui = Tui::open(BEAD);
    tui.row(Section::Start, "Local implementation");
    tui.press('r');
    assert!(matches!(tui.window().dialog, Some(Dialog::Confirm(_))));
    // A reload without a change keeps the question.
    tui.send(Msg::BeadsLoaded(Ok(beads())));
    assert!(matches!(tui.window().dialog, Some(Dialog::Confirm(_))));

    let without = |id: &str| {
        let mut all = beads();
        all.retain(|bead| bead.id.as_str() != id);
        all
    };
    tui.send(Msg::BeadsLoaded(Ok(without(BEAD))));
    assert!(tui.window().dialog.is_none());
    assert!(tui.message().contains("nothing started"));
    // The window keeps its issue, also when the tree selects another bead.
    assert_eq!(tui.window().issue.id(), Some(BEAD));
    tui.press('y');
    tui.press('r');
    assert!(tui.message().contains("is not in the list of beads now"));
    assert!(tui.starts.is_empty());

    // The bead is there again, then a live agent works on it.
    tui.send(Msg::BeadsLoaded(Ok(beads())));
    tui.press('r');
    let live = vec![session(BEAD, AgentStatus::Running)];
    tui.send(Msg::Sessions(Arc::new(live)));
    assert!(tui.window().dialog.is_none());
    assert!(tui.words().contains(&format!("works on {BEAD}")));

    tui.send(Msg::Sessions(Arc::new(Vec::new())));
    tui.send(Msg::BeadsLoaded(Ok(beads_closed(&[BEAD]))));
    assert!(tui.words().contains(&format!("{BEAD} is closed")));
    assert!(tui.starts.is_empty());
}

#[test]
fn cancel_keeps_the_library_and_starts_nothing() {
    let mut tui = Tui::open(BEAD);
    tui.row(Section::Start, "Local implementation");
    tui.enter();
    // The form, a question and an input change nothing after Esc.
    tui.enter();
    tui.text("Other");
    tui.code(KeyCode::Esc);
    tui.press('n');
    tui.text("Other");
    tui.code(KeyCode::Esc);
    tui.press('r');
    tui.code(KeyCode::Esc);
    assert!(!tui.editor().changed());
    tui.press('c');
    tui.code(KeyCode::Esc);
    assert!(tui.words().contains("Drop the changes of this workflow?"));
    tui.press('n');
    assert!(tui.editor().changed());
    tui.code(KeyCode::Esc);
    tui.press('y');
    assert!(tui.window().editor.is_none());
    tui.code(KeyCode::Esc);
    assert!(tui.app.overlay.is_none());
    assert!(tui.starts.is_empty());
    assert_eq!(tui.store.load().unwrap(), Library::default());
}

#[test]
fn an_error_of_a_save_or_of_a_start_keeps_the_edit() {
    let mut tui = Tui::open(BEAD);
    tui.row(Section::Start, "Local implementation");
    tui.enter();
    tui.press('c');
    // `bdm` uses this name.
    tui.press('s');
    tui.enter();
    assert!(tui.message().contains("choose another name"));
    assert!(tui.editor().changed());
    tui.fail = Some("bead in use by voyage-1".to_owned());
    tui.press('r');
    tui.press('y');
    assert_eq!(tui.message(), "Nothing started: bead in use by voyage-1");
    assert_eq!(tui.ids().len(), 5);
    tui.press('r');
    tui.press('y');
    assert_eq!(tui.starts.len(), 1);

    // Without tmux, the editor works and nothing starts.
    tui.app.tmux = Err("tmux is not installed.".to_owned());
    tui.press('V');
    tui.row(Section::Navpoints, "Read bead");
    tui.press('r');
    assert_eq!(tui.message(), "Cannot simulate: tmux is not installed.");
}

#[test]
fn an_answer_of_an_old_save_does_not_change_another_course() {
    let mut tui = Tui::open(BEAD);
    tui.row(Section::Start, "Local implementation");
    tui.enter();
    tui.press('S');
    tui.text("Mine");
    // The answer comes after the operator opened another course.
    let mut cmds = update(&mut tui.app, key(KeyCode::Enter));
    let Some(Cmd::Course(request)) = cmds.pop() else {
        panic!("no save");
    };
    // A second save waits, and the first one keeps its course.
    tui.press('s');
    tui.enter();
    assert!(tui.message().contains("still runs"));
    tui.code(KeyCode::Esc);
    tui.row(Section::Start, "Draft PR before CI");
    tui.enter();
    let before = tui.editor().course.clone();
    let event = tui.answer(request);
    tui.send(Msg::Course(Box::new(event)));
    assert_eq!(tui.editor().course, before);
    assert!(tui.editor().seen.is_none());
    assert_eq!(tui.store.load().unwrap().courses[0].name, "Mine");
}

#[test]
fn a_course_from_actions_has_no_retry_and_no_value() {
    let mut tui = Tui::new(110, 60);
    tui.ran("implement", BEAD, State::Failed, 0);
    tui.ran("implement", BEAD, State::Completed, 1);
    tui.ran("verify-completeness", BEAD, State::Completed, 2);
    tui.ran("read-bead", OTHER, State::Completed, 3);
    select(&mut tui.app, BEAD);
    tui.press('V');
    let runs = |tui: &Tui| {
        let rows = tui.window().rows().into_iter();
        rows.filter(|r| r.section() == Section::Runs).count()
    };
    assert_eq!(runs(&tui), 3, "only the actions of this issue");
    tui.press('s');
    assert!(tui.message().starts_with("Mark two or more steps"));
    tui.press('G');
    for _ in 0..3 {
        tui.press(' ');
        tui.press('k');
    }
    tui.press('s');
    // A proposal for an edit: nothing is saved and nothing runs.
    assert_eq!(tui.ids(), ["implement", "verify-completeness"]);
    assert!(tui.editor().changed());
    assert!(tui.store.load().unwrap().courses.is_empty());
    assert!(tui.starts.is_empty());
    tui.press('s');
    tui.text("From actions");
    tui.enter();
    let file = std::fs::read_to_string(tui.store.library_file()).unwrap();
    let library: serde_json::Value = serde_json::from_str(&file).unwrap();
    let course = library["courses"][0].to_string();
    assert!(course.contains("From actions"));
    for secret in [BEAD, "a1a1", "secret-operator", "voyage-"] {
        assert!(
            !course.contains(secret),
            "the saved course has a value of a run"
        );
    }

    // Another issue has other actions.
    tui.code(KeyCode::Esc);
    tui.press('i');
    tui.keys(OTHER);
    tui.enter();
    assert_eq!(runs(&tui), 1);
    assert!(tui.window().marked.is_empty());
}

#[test]
fn a_long_name_and_a_small_terminal_keep_the_selection_visible() {
    let mut tui = Tui::new(50, 14);
    select(&mut tui.app, BEAD);
    tui.press('V');
    tui.row(Section::Start, "Local implementation");
    tui.enter();
    tui.press('S');
    let long = "A long name ".repeat(7)[..79].trim_end().to_owned() + "s";
    tui.text(&format!("{long}{long}"));
    tui.enter();
    assert!(tui.message().contains("1 to 80 visible characters"));
    tui.text(&long);
    tui.enter();
    assert_eq!(tui.store.load().unwrap().courses[0].name, long);
    tui.code(KeyCode::Esc);
    tui.row(Section::Saved, &long);
    assert!(tui.words().contains("› A long name"));
    tui.press('G');
    assert!(tui.words().contains("› Mark PR ready"));

    // The complete plan of the question is in reach.
    tui.row(Section::Saved, &long);
    tui.press('r');
    assert!(tui.words().contains("↓"));
    tui.press('p');
    assert!(tui.words().contains("only a preview"));
    tui.press('r');
    assert!(tui.words().contains("? y/n"));
    let mut seen = String::new();
    for _ in 0..12 {
        seen.push_str(&tui.words());
        tui.code(KeyCode::PageDown);
    }
    for text in [
        "read-bead",
        "run-tests",
        "What may leave the machine",
        "starts no agent and no check",
    ] {
        assert!(seen.contains(text), "{text}");
    }
    assert!(tui.starts.is_empty());
    tui.press('n');
    // Each field of the form is in reach.
    tui.press('G');
    tui.enter();
    tui.field(StepField::Exhausted);
    assert!(tui.words().contains("› At the limit"));
}

#[test]
fn the_direct_start_keys_do_not_change() {
    let mut app = loaded(110, 34);
    select(&mut app, BEAD);
    let cmds = press_start(&mut app);
    let started = cmds
        .iter()
        .any(|cmd| matches!(cmd, Cmd::StartAgent { bead, .. } if bead.as_str() == BEAD));
    assert!(started, "{cmds:?}");
    let mut app = loaded(110, 34);
    select(&mut app, BEAD);
    assert!(
        press(&mut app, 'w')
            .iter()
            .any(|cmd| matches!(cmd, Cmd::StartAgent { .. }))
    );
    // Text in an input of the window is text.
    let mut tui = Tui::open(BEAD);
    tui.press('i');
    type_text(&mut tui.app, "tw");
    let Some(Dialog::Input(_, input)) = &tui.window().dialog else {
        panic!("no input");
    };
    assert_eq!(input.value(), "tw");
}

#[test]
fn the_window_shows_the_list_the_editor_the_form_and_the_question() {
    let mut tui = Tui::new(100, 44);
    select(&mut tui.app, BEAD);
    tui.press('V');
    tui.press('j');
    insta::assert_snapshot!("list", tui.draw());
    tui.enter();
    insta::assert_snapshot!("editor", tui.draw());
    tui.press('G');
    tui.press('k');
    tui.enter();
    insta::assert_snapshot!("form", tui.draw());
    tui.code(KeyCode::Esc);
    tui.press('r');
    insta::assert_snapshot!("question", tui.draw());
    tui.press('p');
    insta::assert_snapshot!("preview", tui.draw());
}

/// A library file of an earlier `bdm`: one workflow with a repeated check and
/// a correction route.
const OLD_LIBRARY: &str = r#"{
  "version": 1,
  "courses": [{
    "name": "Two checks",
    "starts_with": ["bead"],
    "navpoints": [
      {"id": "implement", "def": {"name": "Implement", "action": "implement"}},
      {"id": "verify-completeness",
       "def": {"name": "First", "action": "verify-completeness",
               "settings": {"instructions": "Be strict.", "agent": {"agent": "codex"}}},
       "on_failure": {"defect": {"return-to": {"navpoint": "implement", "times": 3}},
                      "trouble": {"retry": {"times": 2}}, "exhausted": "stop"},
       "timeout_minutes": 30},
      {"id": "run-tests", "def": {"name": "Run tests", "action": "run-tests"}},
      {"id": "verify-completeness-2",
       "def": {"name": "Second", "action": "verify-completeness"},
       "on_failure": {"defect": {"return-to": {"navpoint": "implement", "times": 1}},
                      "trouble": "ask", "exhausted": "ask"}}
    ]
  }],
  "recent": [],
  "navpoints": []
}"#;

#[test]
fn an_old_course_opens_as_a_workflow_and_a_copy_keeps_the_original_and_the_run() {
    let mut tui = Tui::new(110, 60);
    let file = tui.store.library_file();
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, OLD_LIBRARY).unwrap();
    let old = tui.store.load().unwrap().courses;
    select(&mut tui.app, BEAD);
    tui.press('V');
    assert!(tui.words().contains("Saved workflows"));
    tui.row(Section::Saved, "Two checks");
    tui.enter();
    let screen = tui.words();
    assert!(screen.contains("Edit workflow"), "{screen}");
    assert!(screen.contains("Workflow Two checks saved"), "{screen}");
    assert!(screen.contains("defect → return to implement up to 3 times"));
    assert_eq!(tui.editor().course, old[0]);

    // A run has a snapshot of this workflow.
    tui.keys("ry");
    let id = tui.store.snapshots().unwrap()[0].id.clone();
    let running = tui.store.voyage_dir(&id).unwrap().join("start.json");
    let snapshot = std::fs::read(&running).unwrap();

    // A copy of the saved one: the first check goes after the tests.
    tui.press('V');
    tui.row(Section::Saved, "Two checks");
    tui.enter();
    tui.keys("jJ");
    assert!(tui.words().contains("after runs implement, run-tests"));
    tui.press('y');
    let ids = [
        "implement",
        "run-tests",
        "verify-completeness",
        "verify-completeness-2",
    ];
    assert_eq!(tui.ids(), ids);
    tui.press('S');
    tui.text("Tests first");
    tui.enter();
    let courses = tui.store.load().unwrap().courses;
    assert_eq!(courses.len(), 2);
    assert_eq!(courses[0], old[0]);
    // The steps keep their settings, limits and destinations.
    for step in &old[0].navpoints {
        assert_eq!(courses[1].navpoint(&step.id), Some(step));
    }

    // A change of the recent one changes neither.
    tui.code(KeyCode::Esc);
    tui.row(Section::Recent, "Two checks");
    tui.enter();
    assert_eq!(tui.editor().course, old[0]);
    tui.keys("Gx");
    assert_eq!(tui.ids().len(), 3);
    tui.keys("ry");
    let library = tui.store.load().unwrap();
    assert_eq!(library.courses, courses);
    assert_eq!(library.recent.len(), 2);
    assert_eq!(library.recent[1].course, old[0]);
    assert_eq!(std::fs::read(&running).unwrap(), snapshot);
}

#[test]
fn a_preview_and_a_simulation_change_into_each_other() {
    let mut tui = Tui::open(BEAD);
    tui.row(Section::Start, "Local implementation");
    tui.press('p');
    let preview = tui.words();
    assert!(preview.contains("This is only a preview. Nothing starts."));
    assert!(preview.contains("The plan of Local implementation on bdtest-hkd.3"));
    // No key that confirms works in the preview.
    tui.keys("yA");
    tui.enter();
    assert_eq!(tui.words(), preview);
    assert!(tui.starts.is_empty());
    tui.press('r');
    let question = tui.words();
    assert!(question.contains("Simulate Local implementation on bdtest-hkd.3? y/n"));
    assert!(!question.contains("only a preview"));
    tui.press('p');
    assert_eq!(tui.words(), preview);
    tui.code(KeyCode::Esc);
    assert!(tui.window().dialog.is_none());
    assert!(tui.starts.is_empty());

    // A preview of an issue that changes goes away.
    tui.press('p');
    tui.send(Msg::BeadsLoaded(Ok(beads_closed(&[BEAD]))));
    assert!(tui.window().dialog.is_none());
    assert!(tui.message().contains("nothing started"));
    tui.send(Msg::BeadsLoaded(Ok(beads())));
    tui.keys("pry");
    assert_eq!(tui.starts.len(), 1);
}

#[test]
fn a_workflow_that_publishes_has_a_preview_and_no_simulation() {
    let mut tui = Tui::open(BEAD);
    tui.row(Section::Start, "Branch CI before PR");
    tui.press('p');
    assert!(tui.message().contains("It needs a target branch"));
    tui.press('G');
    tui.enter();
    tui.keys("main");
    tui.enter();
    tui.press('p');
    let screen = tui.words();
    assert!(screen.contains("push-branch writes to a remote service. Each run needs"));
    tui.press('r');
    assert!(tui.window().dialog.is_none());
    assert!(tui.message().starts_with("Cannot simulate: "));
    tui.press('y');
    assert!(tui.starts.is_empty());

    // The value is only for this issue, and no save keeps it.
    tui.press('S');
    tui.text("Mine");
    tui.enter();
    let file = std::fs::read_to_string(tui.store.library_file()).unwrap();
    assert!(!file.contains("main") && !file.contains(BEAD), "{file}");
    tui.press('i');
    tui.keys(OTHER);
    tui.enter();
    assert!(tui.editor().values.is_empty());
    tui.press('p');
    assert!(tui.message().contains("It needs a target branch"));
}

#[test]
fn the_editor_gives_a_plan_and_starts_nothing() {
    let mut tui = Tui::open(BEAD);
    tui.row(Section::Navpoints, "Read bead");
    let machine = tui.app.machine.clone().unwrap();
    let screen = tui.app.screen;
    let mut window = tui.window().clone();
    let find = |_: &str| None;
    let press = |window: &mut Window, c: char| {
        let ctx = Ctx {
            screen,
            machine: &machine,
            find: &find,
        };
        window.on_key(KeyEvent::from(KeyCode::Char(c)), &ctx)
    };
    let out = press(&mut window, 'r');
    let Some(Proposal::Start(start)) = out.proposal else {
        panic!("{out:?}");
    };
    assert!(start.course().is_standalone());
    assert_eq!(start.inputs()[&Fact::Bead], BEAD);
    assert!(out.requests.is_empty() && out.confirmed.is_none());
    assert!(window.dialog.is_none(), "the opener asks, not the editor");
    // Without a question, no key confirms the plan.
    let out = press(&mut window, 'y');
    assert!(out.confirmed.is_none() && out.requests.is_empty());
    window.ask(Proposal::Start(start.clone()));
    let out = press(&mut window, 'y');
    assert_eq!(out.confirmed, Some(Proposal::Start(start)));
    assert!(out.requests.is_empty());
}

#[test]
fn an_open_an_edit_and_a_save_send_only_library_requests() {
    let mut tui = Tui::open(BEAD);
    tui.row(Section::Start, "Draft PR before CI");
    tui.enter();
    tui.keys("c");
    tui.enter();
    tui.text("Again");
    tui.enter();
    tui.press('S');
    tui.text("Mine");
    tui.enter();
    tui.press('n');
    tui.text("Mine too");
    tui.enter();
    tui.press('s');
    assert_eq!(tui.saves, 2);
    assert_eq!(tui.store.load().unwrap().courses[0].name, "Mine too");
    assert!(tui.starts.is_empty());
    assert!(tui.store.snapshots().unwrap().is_empty());
    assert_eq!(tui.other, Vec::<String>::new());
}

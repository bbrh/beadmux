//! Tests of the task and the recommendation in the start window.

use beadmux_core::capacity::Report;
use beadmux_core::routing::{Complexity, RoutingMode};
use chrono::TimeDelta;
use crossterm::event::KeyCode;
use insta::assert_snapshot;
use ratatui::Terminal;
use ratatui::backend::TestBackend;

use super::*;
use crate::capacity::tests::full;
use crate::recommend::tests::{fix_routing, one_free};
use crate::recommend::view;
use crate::tui::testutil::{self, beads, key, model, models_loaded, press, select};

fn app(mode: RoutingMode, width: u16, height: u16) -> App {
    let mut init = testutil::init(width, height);
    init.project.routing = fix_routing();
    init.project.routing.mode = mode;
    let mut app = App::new(init);
    update(&mut app, Msg::BeadsLoaded(Ok(beads())));
    select(&mut app, "bdtest-k2m.1");
    app
}

fn form(app: &App) -> &StartForm {
    match &app.overlay {
        Some(Overlay::StartForm(form)) => form,
        other => panic!("no start window: {other:?}"),
    }
}

fn draw(app: &App) -> String {
    let backend = TestBackend::new(app.screen.width, app.screen.height);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|frame| {
            crate::tui::view::render(app, frame);
        })
        .unwrap();
    terminal.backend().to_string()
}

fn words(screen: &str) -> String {
    let clean = screen.replace(['│', '"'], " ");
    clean.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Opens the window and selects the type `fix`.
fn open(app: &mut App) -> Vec<Cmd> {
    let mut cmds = press(app, 't');
    // `Advanced` is the last field, and the task is its first one.
    cmds.extend(update(app, key(KeyCode::BackTab)));
    assert_eq!(form(app).field, StartField::Advanced);
    cmds.extend(press(app, 'l'));
    cmds.extend(update(app, key(KeyCode::Tab)));
    assert_eq!(form(app).field, StartField::Task);
    cmds.extend(press(app, 'l'));
    cmds
}

fn lists(app: &mut App) {
    for id in ["claude", "codex"] {
        let models = ["model-a", "model-b", "model-c"];
        let models = models.map(|name| model(name, name, Some(&["low", "high"])));
        models_loaded(app, id, models.to_vec());
    }
}

fn limits(app: &mut App, report: Report) {
    update(app, Msg::Capacity(Box::new(report)));
}

/// The values that a start uses.
fn values(app: &App) -> (usize, Option<usize>, Option<String>, Option<usize>) {
    let form = form(app);
    (
        form.start,
        form.profile_index(),
        form.model.clone(),
        form.effort(),
    )
}

#[test]
fn without_the_mode_the_window_has_no_task() {
    let mut app = app(RoutingMode::Off, 100, 30);
    press(&mut app, 't');
    update(&mut app, key(KeyCode::BackTab));
    press(&mut app, 'l');
    let fields = form(&app).fields();
    assert_eq!(fields[3..5], [StartField::Advanced, StartField::Profile]);
    assert!(!fields.contains(&StartField::Task));
    let now = app.clock + TimeDelta::seconds(1_000);
    let cmds = update(&mut app, Msg::Tick(now));
    assert!(!cmds.contains(&Cmd::ReadCapacity) && !cmds.contains(&Cmd::RefreshCapacity));
}

#[test]
fn the_window_shows_the_text_of_the_command_and_changes_nothing() {
    let mut app = app(RoutingMode::Recommend, 120, 60);
    let first = press(&mut app, 't');
    assert_eq!(first, [Cmd::LoadModels("claude".to_owned())]);
    update(&mut app, key(KeyCode::BackTab));
    press(&mut app, 'l');
    assert!(!form(&app).fields().contains(&StartField::Complexity));
    let before = values(&app);
    assert_eq!(before.1, None);
    update(&mut app, key(KeyCode::Esc));

    let cmds = open(&mut app);
    // The limits, and the model list of the other candidate.
    for cmd in [
        Cmd::ReadCapacity,
        Cmd::RefreshCapacity,
        Cmd::LoadModels("codex".to_owned()),
    ] {
        assert!(cmds.contains(&cmd), "{cmd:?}: {cmds:?}");
    }
    assert!(draw(&app).contains("reading the usage limits…"));
    assert_eq!(form(&app).recommendation(), None);
    lists(&mut app);
    limits(&mut app, one_free());
    let shown = words(&draw(&app));
    assert!(shown.contains("asking Codex for new limits…"), "{shown}");
    update(&mut app, Msg::CapacityRefreshed);
    assert!(!words(&draw(&app)).contains("asking Codex"));

    for complexity in Complexity::ALL {
        let answer = form(&app).recommendation().expect("an answer");
        assert_eq!(answer.task.complexity, complexity);
        // `bdm recommend` gives the same lines, and its JSON the same reasons.
        let shown = words(&draw(&app));
        for line in view(&answer) {
            assert!(shown.contains(&words(&line.text)), "{}: {shown}", line.text);
        }
        let json = serde_json::to_value(&answer).expect("JSON");
        for rejected in json["rejected"].as_array().expect("a list") {
            for reason in rejected["reasons"].as_array().expect("a list") {
                let reason = words(reason["reason"].as_str().expect("a text"));
                assert!(shown.contains(&reason), "{reason}: {shown}");
            }
        }
        assert_eq!(answer.choice().map(|c| c.name.as_str()), Some("deep"));
        if form(&app).field == StartField::Task {
            update(&mut app, key(KeyCode::Tab));
        }
        press(&mut app, 'l');
    }
    // No key above changed a value of the start.
    assert_eq!(values(&app), before);
    let cmds = update(&mut app, key(KeyCode::Enter));
    let default = |cmd: &Cmd| {
        matches!(cmd, Cmd::StartAgent { options, .. }
            if options.agent.as_deref() == Some("claude")
                && options.model.is_none() && options.effort.is_none())
    };
    assert!(cmds.iter().any(default), "{cmds:?}");
}

#[test]
fn only_the_key_a_selects_the_recommended_profile() {
    let mut app = app(RoutingMode::Recommend, 120, 40);
    open(&mut app);
    lists(&mut app);
    // A hold gives no profile, and the operator can start by hand.
    limits(&mut app, full());
    assert_eq!(
        form(&app).recommendation().map(|a| a.status()),
        Some("hold")
    );
    let before = values(&app);
    assert!(press(&mut app, 'a').is_empty());
    assert_eq!(values(&app), before);
    let flash = app.flash.as_ref().map(|flash| flash.text.clone());
    assert!(flash.is_some_and(|text| text.starts_with("bdm recommends no profile now")));

    limits(&mut app, one_free());
    press(&mut app, 'a');
    let chosen = form(&app);
    assert_eq!(chosen.field, StartField::Profile);
    assert_eq!(
        chosen.profile().map(|(name, _)| name.as_str()),
        Some("deep")
    );
    // A new answer does not change the choice of the operator.
    limits(&mut app, full());
    assert_eq!(form(&app).profile_index(), Some(0));
    // The other fields show only the first line.
    let shown = words(&draw(&app));
    assert!(shown.contains("Hold: no profile") && !shown.contains("Rejected:"));

    // A project that permits no profile of the list gets a hold with the reason.
    update(&mut app, key(KeyCode::Esc));
    app.project.routing.allowed_profiles = Some(vec!["other".to_owned()]);
    open(&mut app);
    limits(&mut app, one_free());
    let shown = words(&draw(&app));
    assert!(shown.contains("does not permit it"), "{shown}");
}

/// The end of a load counts also while no type is selected.
#[test]
fn the_loads_continue_after_a_change_to_no_task() {
    let mut app = app(RoutingMode::Recommend, 120, 40);
    open(&mut app);
    press(&mut app, 'h');
    assert_eq!(form(&app).recommendation(), None);
    limits(&mut app, one_free());
    update(&mut app, Msg::CapacityRefreshed);
    let loads = |cmds: &[Cmd]| {
        let has = |cmd| cmds.contains(&cmd);
        (has(Cmd::ReadCapacity), has(Cmd::RefreshCapacity))
    };
    let later = app.clock + TimeDelta::seconds(100);
    assert_eq!(loads(&update(&mut app, Msg::Tick(later))), (false, false));
    assert_eq!(loads(&press(&mut app, 'l')), (true, true));
}

/// Two starts in one batch: the second one sees the first one.
#[test]
fn the_picked_beads_count_as_agents_that_work() {
    let mut app = app(RoutingMode::Recommend, 120, 40);
    for id in ["bdtest-k2m.1", "bdtest-q7d"] {
        select(&mut app, id);
        press(&mut app, ' ');
    }
    open(&mut app);
    lists(&mut app);
    let mut report = full();
    report.snapshot = one_free().snapshot;
    limits(&mut app, report);
    let answer = form(&app).recommendation().expect("an answer");
    let choice = answer.choice().expect("a profile");
    // The report has 3 sessions of Claude Code and 1 start.
    assert_eq!(choice.needed.workers, Some(5));
}

#[test]
fn the_start_window_with_a_recommendation() {
    let mut app = app(RoutingMode::Recommend, 80, 34);
    press(&mut app, 't');
    let none = draw(&app);
    update(&mut app, key(KeyCode::Esc));
    open(&mut app);
    lists(&mut app);
    update(&mut app, Msg::CapacityRefreshed);
    limits(&mut app, one_free());
    let recommended = draw(&app);
    limits(&mut app, full());
    let hold = draw(&app);
    // On a small screen, the border tells that the text is longer.
    update(&mut app, Msg::Resize(80, 18));
    let small = draw(&app);
    assert!(small.contains(" more "), "{small}");
    assert_snapshot!([none, recommended, hold, small].join("\n"));
}

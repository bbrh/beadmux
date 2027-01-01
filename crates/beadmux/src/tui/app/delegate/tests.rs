use beadmux_core::delegate::{
    Action, RunAgent, RunMode, RunScope, RunState, RunStatus, default_goal,
};
use chrono::TimeDelta;
use crossterm::event::KeyCode;

use super::*;
use crate::delegate::fixtures::{
    deliver_options, deliver_plan, deliver_status, healthy_reconciliation, implement_status,
    plan_status, reconciliation, recovery_plan,
};
use crate::tui::app::{Msg, update};
use crate::tui::testutil::{
    beads, beads_closed, init, key, loaded, press, select, sessions, type_text,
};

const EPIC: &str = "bdtest-hkd";

fn window(app: &App) -> &DelegateWindow {
    match &app.overlay {
        Some(Overlay::Delegate(window)) => window,
        other => panic!("no Delegate window: {other:?}"),
    }
}

fn form(app: &App) -> &DelegateForm {
    window(app).form.as_ref().expect("the start form")
}

fn run_view(app: &App) -> &RunView {
    match &window(app).view {
        DelegateView::Run(view) => view,
        other => panic!("no run view: {other:?}"),
    }
}

fn flash(app: &App) -> Option<(Level, &str)> {
    app.flash.as_ref().map(|f| (f.level, f.text.as_str()))
}

fn delegate(app: &mut App, msg: DelegateMsg) -> Vec<Cmd> {
    let request = match &app.overlay {
        Some(Overlay::Delegate(window)) => window.waits.unwrap_or_default(),
        _ => 0,
    };
    update(app, Msg::Delegate(request, msg))
}

/// The one command of the window in `cmds`.
fn sent(mut cmds: Vec<Cmd>) -> DelegateCmd {
    match (cmds.pop(), cmds.is_empty()) {
        (Some(Cmd::Delegate(_, cmd)), true) => cmd,
        other => panic!("not one command of the window: {other:?}"),
    }
}

/// The run for the window, without a comparison.
fn data(status: RunStatus) -> Box<RunData> {
    Box::new(RunData {
        status,
        found: None,
    })
}

/// The executor answers `Open`.
fn opened(app: &mut App, run: Option<RunStatus>) -> Vec<Cmd> {
    opened_with(app, run, None)
}

fn opened_with(app: &mut App, run: Option<RunStatus>, deliver: Option<DeliverOptions>) -> Vec<Cmd> {
    let msg = DelegateMsg::Opened {
        run: run.map(data),
        claimant: "Operator".to_owned(),
        deliver,
    };
    delegate(app, msg)
}

/// A command of the window did its work.
fn done(app: &mut App, text: &str, run: Option<RunStatus>) -> Vec<Cmd> {
    let msg = DelegateMsg::Done {
        text: text.to_owned(),
        run: run.map(data),
        deliver: None,
    };
    delegate(app, msg)
}

/// `O` on the bead `id`, then the answer of the executor: `run`.
fn open(app: &mut App, id: &str, run: Option<RunStatus>) {
    select(app, id);
    assert_eq!(sent(press(app, 'O')), DelegateCmd::Open);
    assert!(matches!(window(app).view, DelegateView::Loading));
    assert!(opened(app, run).is_empty());
}

fn in_state(mut status: RunStatus, state: RunState) -> RunStatus {
    status.run.state = state;
    status
}

fn epic_scope() -> RunScope {
    RunScope {
        epic: Some(EPIC.to_owned()),
        beads: Vec::new(),
        excluded: Vec::new(),
    }
}

#[test]
fn a_profile_for_each_bead_is_off_and_needs_the_start_text() {
    // Without a list, the form has no such choice.
    let mut app = loaded(110, 30);
    open(&mut app, EPIC, None);
    press(&mut app, 'l');
    assert!(!form(&app).fields().contains(&DelegateField::Profiles));

    let mut app = loaded(110, 30);
    app.project.routing = crate::recommend::tests::fix_routing();
    open(&mut app, EPIC, None);
    assert!(!form(&app).fields().contains(&DelegateField::Profiles));
    press(&mut app, 'l');
    assert_eq!(form(&app).mode, RunMode::Implement);
    assert!(form(&app).fields().contains(&DelegateField::Profiles));
    assert!(!form(&app).routes() && !form(&app).request().route_workers);

    for _ in 0..3 {
        update(&mut app, key(KeyCode::Tab));
    }
    assert_eq!(form(&app).field, DelegateField::Profiles);
    press(&mut app, 'l');
    assert!(form(&app).routes());
    assert!(!form(&app).fields().contains(&DelegateField::Workers));

    // A change of the mode turns it off.
    for _ in 0..3 {
        update(&mut app, key(KeyCode::BackTab));
    }
    press(&mut app, 'l');
    press(&mut app, 'l');
    assert_eq!(form(&app).mode, RunMode::Implement);
    assert!(!form(&app).routes());
    for _ in 0..3 {
        update(&mut app, key(KeyCode::Tab));
    }
    press(&mut app, ' ');

    // `Enter` starts nothing. Only `y` below the start text does.
    let DelegateCmd::Plan(request) = sent(update(&mut app, key(KeyCode::Enter))) else {
        panic!("no plan");
    };
    assert!(request.route_workers);
    assert_eq!(request.worker, RunAgent::default());
    let mut plan = deliver_plan(false, |_| {});
    plan.new.mode = RunMode::Implement;
    delegate(&mut app, DelegateMsg::Planned(Box::new(plan.clone())));
    assert!(update(&mut app, key(KeyCode::Enter)).is_empty());
    update(&mut app, key(KeyCode::End));
    let DelegateCmd::StartPlan { plan: started, .. } = sent(press(&mut app, 'y')) else {
        panic!("no start");
    };
    assert_eq!(*started, plan);
}

#[test]
fn o_opens_the_form_with_the_defaults_of_the_settings() {
    let mut app = loaded(110, 30);
    open(&mut app, EPIC, None);
    let window = window(&app);
    assert!(matches!(window.view, DelegateView::Form));
    assert_eq!(window.claimant, "Operator");
    assert_eq!(window.bead.as_deref(), Some(EPIC));
    let form = form(&app);
    assert_eq!(form.mode, RunMode::Plan);
    assert_eq!(form.scope, epic_scope());
    assert_eq!(form.counts, (3, 3));
    assert_eq!(form.field, DelegateField::Mode);
    let fields = [
        DelegateField::Mode,
        DelegateField::Goal,
        DelegateField::Coordinator,
    ];
    assert_eq!(form.fields(), fields);
    assert_eq!(form.agents[form.coordinator].id, app.default_agent);
    assert_eq!(form.agents[form.worker].id, app.default_agent);
    let settings = &app.project.delegate;
    let limits = (settings.max_workers, settings.max_attempts);
    assert_eq!((form.max_workers, form.max_attempts), limits);
    assert_eq!(form.limits, limits);
    assert_eq!(form.goal.value(), "");
    assert_eq!(
        form.default_goal(),
        default_goal(RunMode::Plan, &epic_scope())
    );

    // `Enter` starts a plan run with the defaults: only the scope has a
    // value.
    let cmds = update(&mut app, key(KeyCode::Enter));
    let request = CoordinatedRequest {
        epic: Some(EPIC.to_owned()),
        ..CoordinatedRequest::new(RunMode::Plan)
    };
    let start = DelegateCmd::Start {
        request: Box::new(request),
        size: app.pane_size(),
    };
    assert_eq!(sent(cmds), start);
    assert!(matches!(self::window(&app).view, DelegateView::Starting));
    // The start continues when the window closes.
    assert!(update(&mut app, key(KeyCode::Esc)).is_empty());
    assert!(app.overlay.is_none());
}

#[test]
fn the_fields_change_with_the_keys_and_enter_starts_with_the_selected_values() {
    let mut app = loaded(110, 30);
    open(&mut app, EPIC, None);
    // Mode: Implement. The form then has the fields of the workers.
    assert!(press(&mut app, 'l').is_empty());
    assert_eq!(form(&app).mode, RunMode::Implement);
    assert_eq!(form(&app).fields().len(), 6);
    // Goal: each character goes into the text, also `q`, `h` and space.
    update(&mut app, key(KeyCode::Tab));
    assert_eq!(form(&app).field, DelegateField::Goal);
    type_text(&mut app, "Make the login quick. hjkl");
    assert_eq!(form(&app).goal.value(), "Make the login quick. hjkl");
    assert!(
        window(&app)
            .form
            .as_ref()
            .is_some_and(|form| form.field == DelegateField::Goal)
    );
    update(&mut app, Msg::Paste(" Use\nredis.".to_owned()));
    let goal = "Make the login quick. hjkl Use redis.";
    assert_eq!(form(&app).goal.value(), goal);
    // Coordinator: the next agent.
    update(&mut app, key(KeyCode::Tab));
    press(&mut app, 'l');
    // Workers: the previous agent. The order wraps around.
    update(&mut app, key(KeyCode::Down));
    assert_eq!(form(&app).field, DelegateField::Workers);
    update(&mut app, key(KeyCode::Left));
    // Max workers: 2 to 1. A limit cannot go above the setting.
    update(&mut app, key(KeyCode::Tab));
    press(&mut app, 'h');
    assert_eq!(form(&app).max_workers, 1);
    press(&mut app, 'h');
    assert_eq!(form(&app).max_workers, 2);
    press(&mut app, ' ');
    assert_eq!(form(&app).max_workers, 1);
    // Max attempts: 2 to 1.
    update(&mut app, key(KeyCode::Tab));
    assert_eq!(form(&app).field, DelegateField::MaxAttempts);
    update(&mut app, key(KeyCode::Right));
    assert_eq!(form(&app).max_attempts, 1);
    // The order of the fields wraps around.
    update(&mut app, key(KeyCode::Tab));
    assert_eq!(form(&app).field, DelegateField::Mode);
    update(&mut app, key(KeyCode::BackTab));
    assert_eq!(form(&app).field, DelegateField::MaxAttempts);

    let agent = |index: usize| RunAgent {
        agent: Some(app.agents[index].id.clone()),
        ..RunAgent::default()
    };
    assert!(app.agents.len() >= 3, "{:?}", app.agents);
    let request = CoordinatedRequest {
        goal: Some(goal.to_owned()),
        epic: Some(EPIC.to_owned()),
        max_workers: Some(1),
        max_attempts: Some(1),
        coordinator: agent(1),
        worker: agent(app.agents.len() - 1),
        ..CoordinatedRequest::new(RunMode::Implement)
    };
    let size = app.pane_size();
    let cmds = update(&mut app, key(KeyCode::Enter));
    let request = Box::new(request);
    assert_eq!(sent(cmds), DelegateCmd::Start { request, size });

    // A start that fails shows the form again, with its values.
    delegate(
        &mut app,
        DelegateMsg::Failed("the epic is closed".to_owned()),
    );
    assert_eq!(flash(&app), Some((Level::Error, "the epic is closed")));
    assert!(matches!(window(&app).view, DelegateView::Form));
    assert_eq!(form(&app).goal.value(), goal);
    // A start that works shows the run.
    update(&mut app, key(KeyCode::Enter));
    done(&mut app, "Started the run.", Some(implement_status()));
    assert_eq!(flash(&app), Some((Level::Info, "Started the run.")));
    assert_eq!(
        run_view(&app).lines[0],
        "Delegated run run-0123abcd (implement): active"
    );
}

#[test]
fn a_plan_form_gives_no_worker_values() {
    let mut app = loaded(110, 30);
    open(&mut app, EPIC, None);
    // Implement, lower limits and another worker agent, then Plan again.
    press(&mut app, 'l');
    for _ in 0..3 {
        update(&mut app, key(KeyCode::Tab));
    }
    assert_eq!(form(&app).field, DelegateField::Workers);
    press(&mut app, 'l');
    update(&mut app, key(KeyCode::Tab));
    press(&mut app, 'l');
    assert_eq!(form(&app).max_workers, 1);
    update(&mut app, key(KeyCode::Tab));
    update(&mut app, key(KeyCode::Tab));
    assert_eq!(form(&app).field, DelegateField::Mode);
    press(&mut app, 'l');
    assert_eq!(form(&app).mode, RunMode::Plan);
    let cmds = update(&mut app, key(KeyCode::Enter));
    let request = CoordinatedRequest {
        epic: Some(EPIC.to_owned()),
        ..CoordinatedRequest::new(RunMode::Plan)
    };
    let size = app.pane_size();
    let request = Box::new(request);
    assert_eq!(sent(cmds), DelegateCmd::Start { request, size });
}

#[test]
fn esc_and_q_close_the_window_without_a_command() {
    for code in [KeyCode::Esc, KeyCode::Char('q')] {
        // While the executor reads the runs.
        let mut app = loaded(110, 30);
        select(&mut app, EPIC);
        press(&mut app, 'O');
        assert!(update(&mut app, key(code)).is_empty());
        assert!(app.overlay.is_none());
        // A late answer does not open the window again.
        assert!(opened(&mut app, Some(implement_status())).is_empty());
        assert!(app.overlay.is_none());

        // In the form.
        open(&mut app, EPIC, None);
        assert!(update(&mut app, key(code)).is_empty());
        assert!(app.overlay.is_none());

        // In the run view.
        open(&mut app, EPIC, Some(implement_status()));
        assert!(update(&mut app, key(code)).is_empty());
        assert!(app.overlay.is_none());
    }
    // In the goal field, `q` is a character, and `Esc` closes the window.
    let mut app = loaded(110, 30);
    open(&mut app, EPIC, None);
    update(&mut app, key(KeyCode::Tab));
    press(&mut app, 'q');
    assert_eq!(form(&app).goal.value(), "q");
    assert!(update(&mut app, key(KeyCode::Esc)).is_empty());
    assert!(app.overlay.is_none());
}

#[test]
fn a_project_without_delegated_runs_gets_no_window() {
    let mut app = loaded(110, 30);
    app.project.delegate.enabled = false;
    select(&mut app, EPIC);
    assert!(press(&mut app, 'O').is_empty());
    assert!(app.overlay.is_none());
    assert_eq!(flash(&app), Some((Level::Info, DELEGATE_OFF)));

    // Without tmux, a run cannot start a session.
    let mut app = loaded(110, 30);
    app.tmux = Err("tmux is not installed.".to_owned());
    select(&mut app, EPIC);
    assert!(press(&mut app, 'O').is_empty());
    assert!(app.overlay.is_none());
    assert_eq!(flash(&app), Some((Level::Error, "tmux is not installed.")));
}

#[test]
fn the_scope_is_the_picked_beads_or_the_selected_bead() {
    // A bead that is not an epic.
    let mut app = loaded(110, 30);
    open(&mut app, "bdtest-hkd.1", None);
    let scope = RunScope {
        epic: None,
        beads: vec!["bdtest-hkd.1".to_owned()],
        excluded: Vec::new(),
    };
    assert_eq!(form(&app).scope, scope);
    assert_eq!(form(&app).counts, (1, 1));
    update(&mut app, key(KeyCode::Esc));

    // The picked beads, in the order of the tree. The selected bead is not
    // in the scope.
    for id in ["bdtest-hkd.3", "bdtest-hkd.1"] {
        select(&mut app, id);
        press(&mut app, ' ');
    }
    open(&mut app, "bdtest-k2m.1", None);
    let mut beads = form(&app).scope.beads.clone();
    beads.sort();
    assert_eq!(beads, ["bdtest-hkd.1", "bdtest-hkd.3"]);
    assert_eq!(form(&app).scope.epic, None);
    assert_eq!(form(&app).counts, (2, 2));
    assert_eq!(window(&app).bead.as_deref(), Some("bdtest-k2m.1"));
    update(&mut app, key(KeyCode::Esc));

    // A picked epic is the epic of the run.
    select(&mut app, "bdtest-k2m");
    press(&mut app, ' ');
    open(&mut app, EPIC, None);
    assert_eq!(form(&app).scope.epic.as_deref(), Some("bdtest-k2m"));
    assert_eq!(form(&app).scope.beads.len(), 2);
    // The child of the epic and the two picked beads.
    assert_eq!(form(&app).counts, (3, 3));
    let cmds = update(&mut app, key(KeyCode::Enter));
    let DelegateCmd::Start { request, .. } = sent(cmds) else {
        panic!("no start");
    };
    assert_eq!(request.epic.as_deref(), Some("bdtest-k2m"));
    assert_eq!(request.beads, form(&app).scope.beads);
}

#[test]
fn without_a_bead_the_window_shows_only_a_run() {
    let mut app = loaded(110, 30);
    press(&mut app, 'g');
    assert!(app.selected_bead().is_none());
    assert_eq!(sent(press(&mut app, 'O')), DelegateCmd::Open);
    assert!(window(&app).form.is_none());
    assert!(opened(&mut app, None).is_empty());
    assert!(app.overlay.is_none());
    assert_eq!(flash(&app), Some((Level::Info, NO_SCOPE)));

    // An ended run shows, because the window has no form.
    press(&mut app, 'O');
    let ended = in_state(implement_status(), RunState::HandedOff);
    opened(&mut app, Some(ended));
    assert!(!run_view(&app).is_open());
    let keys: Vec<&str> = window(&app)
        .hints(app.screen)
        .iter()
        .map(|hint| hint.0)
        .collect();
    assert_eq!(keys, ["j k", "r", "esc"]);
    // `n` has no form to show.
    press(&mut app, 'n');
    assert!(matches!(window(&app).view, DelegateView::Run(_)));
}

#[test]
fn a_run_that_is_not_ended_comes_before_the_form() {
    let mut app = loaded(110, 30);
    open(&mut app, EPIC, Some(implement_status()));
    assert!(run_view(&app).is_open());
    update(&mut app, key(KeyCode::Esc));
    // An ended run does not hide the form of a new run.
    let ended = in_state(implement_status(), RunState::HandedOff);
    open(&mut app, EPIC, Some(ended.clone()));
    assert!(matches!(window(&app).view, DelegateView::Form));
    update(&mut app, key(KeyCode::Esc));

    // A reload of the run view shows the run, also when it is ended.
    open(&mut app, EPIC, Some(implement_status()));
    assert_eq!(sent(press(&mut app, 'r')), DelegateCmd::Open);
    assert!(run_view(&app).busy);
    assert!(press(&mut app, 'r').is_empty());
    opened(&mut app, Some(ended));
    assert!(!run_view(&app).is_open());
    assert!(!run_view(&app).busy);
    // `n` shows the form for a new run.
    assert!(press(&mut app, 'n').is_empty());
    assert!(matches!(window(&app).view, DelegateView::Form));
}

#[test]
fn the_run_view_pauses_takes_over_and_ends_the_run() {
    let mut app = loaded(110, 30);
    open(&mut app, "bdtest-hkd.2", Some(implement_status()));
    let keys = |app: &App| -> Vec<&'static str> {
        window(app)
            .hints(app.screen)
            .iter()
            .map(|hint| hint.0)
            .collect()
    };
    assert_eq!(keys(&app), ["j k", "r", "p", "m", "H", "esc"]);

    // `p` pauses. A second key waits for the result.
    assert_eq!(sent(press(&mut app, 'p')), DelegateCmd::Pause);
    assert!(run_view(&app).busy);
    for c in ['p', 'H', 'm', 'a'] {
        assert!(press(&mut app, c).is_empty(), "{c}");
        assert_eq!(run_view(&app).ask, None, "{c}");
    }
    let paused = in_state(implement_status(), RunState::Paused);
    done(&mut app, "The run is paused.", Some(paused));
    assert_eq!(flash(&app), Some((Level::Info, "The run is paused.")));
    assert!(
        window(&app)
            .hints(app.screen)
            .contains(&("p", "continue the run"))
    );
    assert_eq!(sent(press(&mut app, 'p')), DelegateCmd::Resume);
    done(
        &mut app,
        "The run is active again.",
        Some(implement_status()),
    );

    // `m` asks first. `n` cancels.
    let bead = "bdtest-hkd.2".to_owned();
    assert!(press(&mut app, 'm').is_empty());
    assert_eq!(run_view(&app).ask, Some(Ask::Takeover(bead.clone())));
    assert_eq!(keys(&app), ["y", "n"]);
    assert!(press(&mut app, 'n').is_empty());
    assert_eq!(run_view(&app).ask, None);
    press(&mut app, 'm');
    let takeover = DelegateCmd::Takeover(bead);
    assert_eq!(sent(press(&mut app, 'y')), takeover);
    // A command that fails keeps the run view.
    delegate(&mut app, DelegateMsg::Failed("cannot write".to_owned()));
    assert_eq!(flash(&app), Some((Level::Error, "cannot write")));
    assert!(!run_view(&app).busy);

    // `a` is for a plan run.
    assert!(press(&mut app, 'a').is_empty());
    assert_eq!(run_view(&app).ask, None);

    // `H` asks first. `Esc` cancels and does not close the window.
    press(&mut app, 'H');
    assert_eq!(run_view(&app).ask, Some(Ask::Handoff));
    assert!(update(&mut app, key(KeyCode::Esc)).is_empty());
    assert_eq!(run_view(&app).ask, None);
    press(&mut app, 'H');
    assert_eq!(sent(press(&mut app, 'y')), DelegateCmd::Handoff);
    let ended = in_state(implement_status(), RunState::HandedOff);
    done(&mut app, "The run is ended.", Some(ended));
    // An ended run takes no command.
    assert_eq!(keys(&app), ["j k", "r", "n", "esc"]);
    for c in ['p', 'H', 'm', 'a'] {
        assert!(press(&mut app, c).is_empty(), "{c}");
        assert_eq!(run_view(&app).ask, None, "{c}");
    }
}

#[test]
fn m_takes_over_only_a_bead_of_the_run() {
    let mut app = loaded(110, 30);
    // The epic of the run, and a bead that the run does not have.
    for (id, status) in [
        (EPIC, implement_status()),
        ("bdtest-k2m.1", implement_status()),
    ] {
        open(&mut app, id, Some(status));
        assert_eq!(window(&app).takeover_bead(), None, "{id}");
        assert!(press(&mut app, 'm').is_empty());
        assert_eq!(run_view(&app).ask, None, "{id}");
        update(&mut app, key(KeyCode::Esc));
    }
    open(&mut app, "bdtest-hkd.3", Some(implement_status()));
    assert_eq!(window(&app).takeover_bead(), Some("bdtest-hkd.3"));
    // A plan run has no worker.
    update(&mut app, key(KeyCode::Esc));
    open(&mut app, "bdtest-hkd.3", Some(plan_status()));
    assert_eq!(window(&app).takeover_bead(), None);
}

#[test]
fn the_accept_of_a_proposal_shows_what_it_writes_and_asks_first() {
    let mut app = loaded(110, 30);
    open(&mut app, EPIC, Some(plan_status()));
    let keys: Vec<&str> = window(&app)
        .hints(app.screen)
        .iter()
        .map(|hint| hint.0)
        .collect();
    assert_eq!(keys, ["j k", "r", "p", "a", "H", "esc"]);
    assert_eq!(sent(press(&mut app, 'a')), DelegateCmd::Preview);
    assert!(run_view(&app).busy);
    let text = "[[bead]]\nkey = \"parser\"\ntitle = \"Parse\"\n".to_owned();
    let preview = DelegateMsg::Preview {
        text: text.clone(),
        summary: "Beads: 1 (1 to make)\n  parser [make] P2 task: Parse\u{1b}[31m\n".to_owned(),
    };
    assert!(delegate(&mut app, preview).is_empty());
    // The summary has no control character.
    let summary = vec![
        "Beads: 1 (1 to make)".to_owned(),
        "  parser [make] P2 task: Parse [31m".to_owned(),
    ];
    let ask = Ask::Accept {
        text: text.clone(),
        summary: summary.clone(),
    };
    assert_eq!(run_view(&app).ask, Some(ask));
    assert_eq!(run_view(&app).shown(), summary);
    assert!(!run_view(&app).busy);
    // The scroll keys move the summary. Another key does nothing.
    press(&mut app, 'j');
    assert_eq!(run_view(&app).scroll, 1);
    press(&mut app, 'j');
    assert_eq!(run_view(&app).scroll, 1);
    assert!(press(&mut app, 'x').is_empty());
    assert!(run_view(&app).ask.is_some());
    // `n` shows the report again and writes nothing.
    assert!(press(&mut app, 'n').is_empty());
    assert_eq!(run_view(&app).ask, None);
    assert_eq!(run_view(&app).scroll, 0);
    assert_eq!(run_view(&app).shown(), run_view(&app).lines);

    // `y` writes the text that the operator read.
    press(&mut app, 'a');
    let preview = DelegateMsg::Preview {
        text: text.clone(),
        summary: "Beads: 1 (1 to make)\n".to_owned(),
    };
    delegate(&mut app, preview);
    let apply = DelegateCmd::Apply(text);
    assert_eq!(sent(press(&mut app, 'y')), apply);
    done(&mut app, "The accept made 1 bead.", Some(plan_status()));
    assert_eq!(run_view(&app).ask, None);
    assert!(!run_view(&app).busy);
}

#[test]
fn the_report_scrolls_in_its_lines() {
    let mut app = loaded(110, 30);
    open(&mut app, EPIC, Some(implement_status()));
    let last = run_view(&app).lines.len() - 1;
    assert!(last > 12, "{last}");
    press(&mut app, 'k');
    assert_eq!(run_view(&app).scroll, 0);
    press(&mut app, 'j');
    update(&mut app, key(KeyCode::Down));
    assert_eq!(run_view(&app).scroll, 2);
    update(&mut app, key(KeyCode::PageDown));
    assert_eq!(run_view(&app).scroll, 12);
    press(&mut app, 'G');
    assert_eq!(run_view(&app).scroll, last);
    press(&mut app, 'j');
    assert_eq!(run_view(&app).scroll, last);
    update(&mut app, key(KeyCode::PageUp));
    assert_eq!(run_view(&app).scroll, last - 10);
    press(&mut app, 'g');
    assert_eq!(run_view(&app).scroll, 0);
}

/// What a manual key gives on the bead `bdtest-hkd.2`, which has a live
/// agent: its commands, the overlay and the focus.
fn manual_key(app: &mut App, code: KeyCode) -> (Vec<Cmd>, String, String) {
    select(app, "bdtest-hkd.2");
    let cmds = update(app, key(code));
    (
        cmds,
        format!("{:?}", app.overlay),
        format!("{:?}", app.focus),
    )
}

#[test]
fn the_manual_keys_give_the_same_commands_with_and_without_a_run() {
    let codes = [
        KeyCode::Char('t'),
        KeyCode::Enter,
        KeyCode::Char('w'),
        KeyCode::Char('P'),
        KeyCode::Char('S'),
    ];
    for code in codes {
        let mut plain = loaded(110, 30);
        let expected = manual_key(&mut plain, code);
        // Each key does something, so the comparison has a meaning.
        let (cmds, overlay, focus) = &expected;
        assert!(
            !cmds.is_empty() || overlay != "None" || focus != "None",
            "{code:?}"
        );
        let ended = in_state(implement_status(), RunState::HandedOff);
        let runs = [
            None,
            Some(implement_status()),
            Some(plan_status()),
            Some(ended),
            Some(deliver_status(true, |_, _| {})),
        ];
        for run in runs {
            let mut app = loaded(110, 30);
            open(&mut app, EPIC, run);
            update(&mut app, key(KeyCode::Esc));
            assert!(app.overlay.is_none());
            assert_eq!(manual_key(&mut app, code), expected, "{code:?}");
        }
        // A project that turns the delegated runs off.
        let mut app = loaded(110, 30);
        app.project.delegate.enabled = false;
        select(&mut app, EPIC);
        press(&mut app, 'O');
        assert_eq!(manual_key(&mut app, code), expected, "{code:?}");
    }
}

/// `O` on the epic with the choices for a deliver run, then the mode
/// `Deliver`.
fn open_deliver(app: &mut App) {
    select(app, EPIC);
    press(app, 'O');
    opened_with(app, None, Some(deliver_options()));
    assert_eq!(form(app).mode, RunMode::Plan);
    press(app, 'l');
    assert_eq!(form(app).mode, RunMode::Implement);
    press(app, 'l');
    assert_eq!(form(app).mode, RunMode::Deliver);
}

fn go_to(app: &mut App, field: DelegateField) {
    for _ in 0..form(app).fields().len() {
        if form(app).field == field {
            return;
        }
        update(app, key(KeyCode::Tab));
    }
    panic!("no field {field:?}");
}

/// `Enter` in the form of a deliver run: the request that the window checks.
fn planned_request(app: &mut App) -> CoordinatedRequest {
    let cmds = update(app, key(KeyCode::Enter));
    let DelegateCmd::Plan(request) = sent(cmds) else {
        panic!("no request");
    };
    assert!(matches!(window(app).view, DelegateView::Checking));
    *request
}

fn question(app: &App) -> &StartQuestion {
    match &window(app).view {
        DelegateView::Confirm(question) => question,
        other => panic!("no start text: {other:?}"),
    }
}

#[test]
fn a_deliver_run_is_local_only_without_a_choice_of_the_operator() {
    let mut app = loaded(110, 40);
    open_deliver(&mut app);
    // A change of each other field does not turn the publishing on.
    for field in form(&app).fields() {
        if !matches!(field, DelegateField::Mode | DelegateField::Publishing) {
            go_to(&mut app, field);
            press(&mut app, 'l');
            assert!(
                form(&app).delivers().unwrap().remote().is_none(),
                "{field:?}"
            );
        }
    }
    assert!(!form(&app).fields().contains(&DelegateField::Target));
    let agent = RunAgent {
        agent: Some(app.agents[1].id.clone()),
        ..RunAgent::default()
    };
    let expected = CoordinatedRequest {
        goal: Some("l".to_owned()),
        base: Some("l".to_owned()),
        source: Some("run-0000000b".to_owned()),
        beads: vec!["bdtest-hkd.3".to_owned()],
        coordinator: agent.clone(),
        worker: agent,
        max_attempts: Some(1),
        ..CoordinatedRequest::new(RunMode::Deliver)
    };
    assert_eq!(planned_request(&mut app), expected);
}

#[test]
fn the_operator_chooses_the_remote_and_the_target_of_the_publishing() {
    let mut app = loaded(110, 40);
    open_deliver(&mut app);
    go_to(&mut app, DelegateField::Publishing);
    press(&mut app, 'l');
    let publish = |remote: &str, target: &str| {
        Some(PublishChoice {
            remote: remote.to_owned(),
            target: target.to_owned(),
        })
    };
    let choice = |app: &App| form(app).request().publish;
    // Without a target, the base branch is the target.
    assert_eq!(choice(&app), publish("origin", "main"));
    go_to(&mut app, DelegateField::Base);
    update(&mut app, Msg::Paste("origin/dev".to_owned()));
    assert_eq!(choice(&app), publish("origin", "dev"));
    go_to(&mut app, DelegateField::Target);
    type_text(&mut app, "release/1");
    assert_eq!(choice(&app), publish("origin", "release/1"));
    go_to(&mut app, DelegateField::Publishing);
    press(&mut app, 'l');
    assert_eq!(choice(&app), publish("backup", "release/1"));
    press(&mut app, 'l');
    assert_eq!(choice(&app), None);

    // A change of the mode turns the publishing off.
    press(&mut app, 'l');
    assert!(choice(&app).is_some());
    go_to(&mut app, DelegateField::Mode);
    press(&mut app, 'l');
    assert_eq!((form(&app).mode, choice(&app)), (RunMode::Plan, None));
    press(&mut app, 'h');
    assert_eq!((form(&app).mode, choice(&app)), (RunMode::Deliver, None));
    // Also a new answer of the executor.
    go_to(&mut app, DelegateField::Publishing);
    press(&mut app, 'l');
    update(&mut app, key(KeyCode::Esc));
    press(&mut app, 'O');
    opened_with(&mut app, None, Some(deliver_options()));
    assert_eq!(form(&app).mode, RunMode::Plan);
    assert_eq!(form(&app).field, DelegateField::Mode);
    press(&mut app, 'h');
    assert_eq!((form(&app).mode, choice(&app)), (RunMode::Deliver, None));
}

#[test]
fn the_picked_beads_are_the_scope_of_a_deliver_run() {
    let mut app = loaded(110, 40);
    select(&mut app, "bdtest-hkd.1");
    press(&mut app, ' ');
    open_deliver(&mut app);
    let request = planned_request(&mut app);
    assert_eq!(request.beads, ["bdtest-hkd.1"]);
    assert_eq!(request.epic, None);
    assert_eq!(request.source.as_deref(), Some("run-0000000a"));
}

fn pick(app: &mut App, ids: &[&str]) {
    for id in ids {
        select(app, id);
        press(app, ' ');
    }
}

fn close_beads(app: &mut App, ids: &[&str]) {
    update(app, Msg::BeadsLoaded(Ok(beads_closed(ids))));
}

#[test]
fn a_bead_that_leaves_the_picked_beads_leaves_the_scope() {
    let mut app = loaded(110, 40);
    pick(&mut app, &["bdtest-hkd.1", "bdtest-hkd.3"]);
    open(&mut app, "bdtest-k2m.1", None);
    press(&mut app, 'l');
    go_to(&mut app, DelegateField::Goal);
    type_text(&mut app, "My goal");
    close_beads(&mut app, &["bdtest-hkd.3"]);
    assert_eq!(form(&app).scope.beads, ["bdtest-hkd.1"]);
    assert_eq!(form(&app).counts, (1, 1));
    let DelegateCmd::Start { request, .. } = sent(update(&mut app, key(KeyCode::Enter))) else {
        panic!("no start");
    };
    assert_eq!(request.beads, ["bdtest-hkd.1"]);
    assert_eq!(request.mode, RunMode::Implement);
    assert_eq!(request.goal.as_deref(), Some("My goal"));

    // Without a picked bead, the selected bead is not the scope.
    let mut app = loaded(110, 40);
    pick(&mut app, &["bdtest-hkd.3", "bdtest-q7d"]);
    open(&mut app, "bdtest-k2m.1", None);
    close_beads(&mut app, &["bdtest-hkd.3", "bdtest-q7d"]);
    assert!(update(&mut app, key(KeyCode::Enter)).is_empty());
    assert_eq!(flash(&app), Some((Level::Info, NO_PICKS)));
    assert_eq!(form(&app).run_scope(), RunScope::default());
}

#[test]
fn a_deliver_run_without_a_picked_bead_does_not_get_all_verified_beads() {
    // The beads leave the list before and after the answer of the executor.
    for early in [true, false] {
        let mut app = loaded(110, 40);
        pick(&mut app, &["bdtest-q7d"]);
        if early {
            select(&mut app, EPIC);
            press(&mut app, 'O');
            close_beads(&mut app, &["bdtest-q7d"]);
            opened_with(&mut app, None, Some(deliver_options()));
            press(&mut app, 'h');
        } else {
            open_deliver(&mut app);
            close_beads(&mut app, &["bdtest-q7d"]);
        }
        assert_eq!(form(&app).mode, RunMode::Deliver);
        assert_eq!(form(&app).run_scope(), RunScope::default());
        assert!(update(&mut app, key(KeyCode::Enter)).is_empty());
        assert_eq!(flash(&app), Some((Level::Info, NO_PICKS)));
    }
}

#[test]
fn a_start_text_with_a_dropped_bead_goes_away() {
    let plan = || DelegateMsg::Planned(Box::new(deliver_plan(false, |_| {})));
    for shown in [true, false] {
        let mut app = loaded(110, 40);
        pick(&mut app, &["bdtest-hkd.1", "bdtest-hkd.3"]);
        open_deliver(&mut app);
        planned_request(&mut app);
        let late = window(&app).waits.expect("a request");
        if shown {
            delegate(&mut app, plan());
            question(&app);
        }
        // The same picked beads keep the start text.
        update(&mut app, Msg::BeadsLoaded(Ok(beads())));
        assert!(!matches!(window(&app).view, DelegateView::Form));
        app.flash = None;
        close_beads(&mut app, &["bdtest-hkd.3"]);
        assert!(matches!(window(&app).view, DelegateView::Form));
        assert!(app.notices.iter().any(|(_, text)| text == SCOPE_CHANGED));
        assert!(press(&mut app, 'y').is_empty());
        update(&mut app, Msg::Delegate(late, plan()));
        assert!(matches!(window(&app).view, DelegateView::Form));
        assert_eq!(planned_request(&mut app).beads, ["bdtest-hkd.1"]);
    }
}

#[test]
fn a_deliver_run_starts_only_after_the_operator_saw_the_end_of_the_text() {
    let mut app = loaded(80, 24);
    open_deliver(&mut app);
    planned_request(&mut app);
    let plan = Box::new(deliver_plan(true, |facts| {
        facts.hooks = vec!["pre-push".to_owned()];
    }));
    assert!(delegate(&mut app, DelegateMsg::Planned(plan.clone())).is_empty());
    // A second `Enter` and an early `y` start nothing.
    assert!(update(&mut app, key(KeyCode::Enter)).is_empty());
    assert!(press(&mut app, 'y').is_empty());
    assert_eq!(flash(&app), Some((Level::Info, READ_FIRST)));
    let keys = |app: &App| -> Vec<&'static str> {
        let hints = window(app).hints(app.screen);
        hints.iter().map(|hint| hint.0).collect()
    };
    assert_eq!(keys(&app), ["j k", "n"]);
    // The operator can see each row of the text.
    let mut seen = std::collections::BTreeSet::new();
    let total = question(&app).rows(app.screen).len();
    while question(&app).scroll < question(&app).last(app.screen) {
        let first = question(&app).scroll;
        seen.extend(first..first + StartQuestion::page(app.screen));
        assert!(press(&mut app, 'y').is_empty());
        press(&mut app, 'j');
        assert_eq!(question(&app).scroll, first + 1);
    }
    let first = question(&app).scroll;
    seen.extend(first..first + StartQuestion::page(app.screen));
    assert!((0..total).all(|row| seen.contains(&row)));
    assert_eq!(keys(&app), ["y", "j k", "n"]);

    // A smaller screen hides the end again.
    let screen = app.screen;
    app.screen.height -= 4;
    assert!(press(&mut app, 'y').is_empty());
    app.screen = screen;

    // `n` shows the form with its values, and starts nothing.
    assert!(press(&mut app, 'n').is_empty());
    assert_eq!(form(&app).mode, RunMode::Deliver);
    planned_request(&mut app);
    delegate(&mut app, DelegateMsg::Planned(plan.clone()));
    press(&mut app, 'G');
    let size = app.pane_size();
    let start = DelegateCmd::StartPlan { plan, size };
    assert_eq!(sent(press(&mut app, 'y')), start);
    assert!(matches!(window(&app).view, DelegateView::Starting));
    done(&mut app, "Started.", Some(deliver_status(true, |_, _| {})));
    assert!(run_view(&app).is_open());
}

#[test]
fn a_plan_that_nobody_waits_for_shows_nothing() {
    let mut app = loaded(110, 40);
    let plan = || DelegateMsg::Planned(Box::new(deliver_plan(true, |_| {})));
    open_deliver(&mut app);
    planned_request(&mut app);
    update(&mut app, key(KeyCode::Esc));
    delegate(&mut app, plan());
    assert!(app.overlay.is_none());
    open_deliver(&mut app);
    delegate(&mut app, plan());
    assert!(matches!(window(&app).view, DelegateView::Form));
    // A refused request shows the form again.
    planned_request(&mut app);
    delegate(&mut app, DelegateMsg::Failed("not verified".to_owned()));
    assert_eq!(flash(&app), Some((Level::Error, "not verified")));
    assert!(matches!(window(&app).view, DelegateView::Form));
    assert_eq!(form(&app).mode, RunMode::Deliver);
}

#[test]
fn the_view_of_a_deliver_run_rejects_only_after_a_question() {
    let mut app = loaded(110, 30);
    let status = || deliver_status(true, |_, _| {});
    open(&mut app, "bdtest-hkd.1", Some(status()));
    let keys = |app: &App| -> Vec<&'static str> {
        let hints = window(app).hints(app.screen);
        hints.iter().map(|hint| hint.0).collect()
    };
    assert_eq!(keys(&app), ["j k", "r", "p", "m", "X", "H", "esc"]);
    assert!(press(&mut app, 'X').is_empty());
    assert_eq!(run_view(&app).ask, Some(Ask::Reject));
    assert_eq!(keys(&app), ["y", "n"]);
    assert!(press(&mut app, 'n').is_empty());
    assert_eq!(run_view(&app).ask, None);
    press(&mut app, 'X');
    let reject = DelegateCmd::Reject("run-0123abcd".to_owned());
    assert_eq!(sent(press(&mut app, 'y')), reject);
    done(
        &mut app,
        "Rejected.",
        Some(in_state(status(), RunState::HandedOff)),
    );
    assert!(press(&mut app, 'X').is_empty());
    assert_eq!(run_view(&app).ask, None);

    // The other modes have no proposal to reject.
    for status in [implement_status(), plan_status()] {
        update(&mut app, key(KeyCode::Esc));
        open(&mut app, "bdtest-hkd.1", Some(status));
        assert!(!keys(&app).contains(&"X"));
        assert!(press(&mut app, 'X').is_empty());
        assert_eq!(run_view(&app).ask, None);
    }
}

#[test]
fn the_form_offers_a_deliver_run_after_the_end_of_the_implement_run() {
    let mut app = loaded(110, 30);
    open(&mut app, EPIC, Some(implement_status()));
    press(&mut app, 'H');
    assert_eq!(sent(press(&mut app, 'y')), DelegateCmd::Handoff);
    let msg = DelegateMsg::Done {
        text: "The run is ended.".to_owned(),
        run: Some(data(in_state(implement_status(), RunState::HandedOff))),
        deliver: Some(deliver_options()),
    };
    delegate(&mut app, msg);
    press(&mut app, 'n');
    assert_eq!(form(&app).mode, RunMode::Plan);
    assert_eq!(form(&app).modes().last(), Some(&RunMode::Deliver));
}

#[test]
fn the_text_of_a_run_shows_no_hidden_character_and_no_line_of_another_text() {
    let lines = clean_lines("a\u{202e}b\u{2028}Verdict: ready\n  c\u{1b}[31m");
    assert_eq!(lines, ["ab Verdict: ready", "  c [31m"]);
}

/// bdd-qqlz has the recovery of a deliver run.
#[test]
fn the_window_of_a_deliver_run_has_no_recovery() {
    let mut app = loaded(110, 30);
    open(
        &mut app,
        "bdtest-hkd.1",
        Some(deliver_status(true, |_, _| {})),
    );
    let report = run_view(&app).lines.clone();
    for c in ['c', 't', 'w', 's'] {
        app.flash = None;
        assert!(press(&mut app, c).is_empty(), "{c}");
        assert_eq!(flash(&app), Some((Level::Info, NO_RECOVERY)));
        assert_eq!((&run_view(&app).ask, run_view(&app).busy), (&None, false));
    }
    assert!(update(&mut app, key(KeyCode::Tab)).is_empty());
    assert_eq!(run_view(&app).shown(), report);
    // The report is not a recovery summary, so it makes no visit.
    assert_eq!(visits(&tick(&mut app)), 0);
    assert!(window(&app).recovery_keys().is_empty());
    assert!(!window(&app).other_bead_recovers());
}

const LOST: &str = "bdtest-hkd.3";

/// `found` as the answer of the executor.
fn compared(found: Reconciliation) -> DelegateMsg {
    let mut status = implement_status();
    status.run = found.run.clone();
    DelegateMsg::Opened {
        run: Some(Box::new(RunData {
            status,
            found: Some(found),
        })),
        claimant: "Operator".to_owned(),
        deliver: None,
    }
}

/// `O` on the bead `id`, then the comparison `found`.
fn open_recovery(app: &mut App, id: &str, found: Reconciliation) {
    select(app, id);
    assert_eq!(sent(press(app, 'O')), DelegateCmd::Open);
    assert!(delegate(app, compared(found)).is_empty());
}

fn tick(app: &mut App) -> Vec<Cmd> {
    let now = app.clock + TimeDelta::seconds(1);
    update(app, Msg::Tick(now))
}

fn visits(cmds: &[Cmd]) -> usize {
    let visit = |cmd: &&Cmd| matches!(cmd, Cmd::RecordVisit(_));
    cmds.iter().filter(visit).count()
}

fn hint_keys(app: &App) -> Vec<&'static str> {
    window(app)
        .hints(app.screen)
        .iter()
        .map(|hint| hint.0)
        .collect()
}

#[test]
fn an_open_run_shows_the_summary_and_counts_one_visit() {
    let mut app = loaded(110, 30);
    open_recovery(&mut app, LOST, reconciliation());
    assert_eq!(run_view(&app).shown()[2], NEEDS_YOU);
    // The visit counts after the draw, one time.
    let cmds = tick(&mut app);
    let seen = Cmd::RecordVisit(Box::new(reconciliation()));
    assert!(cmds.contains(&seen), "{cmds:?}");
    assert_eq!(visits(&tick(&mut app)), 0);
    assert_eq!(visits(&press(&mut app, 'j')), 0);

    // `Tab` shows the report. A reload behind it is not a visit.
    update(&mut app, key(KeyCode::Tab));
    assert_eq!(run_view(&app).shown(), run_view(&app).lines);
    assert_eq!(sent(press(&mut app, 'r')), DelegateCmd::Open);
    delegate(&mut app, compared(reconciliation()));
    assert!(run_view(&app).report);
    assert_eq!(visits(&tick(&mut app)), 0);
    assert_eq!(visits(&update(&mut app, key(KeyCode::Tab))), 0);
    assert_eq!(visits(&tick(&mut app)), 1);

    // An operator who closes the window at once saw the summary.
    update(&mut app, key(KeyCode::Esc));
    open_recovery(&mut app, LOST, reconciliation());
    assert_eq!(visits(&update(&mut app, key(KeyCode::Esc))), 1);
    assert_eq!(visits(&tick(&mut app)), 0);
}

const NEEDS_YOU: &str = "This run needs you. bdm starts nothing by itself.";

#[test]
fn a_recovery_action_acts_on_the_plan_that_its_question_showed() {
    let mut app = loaded(110, 30);
    open_recovery(&mut app, LOST, reconciliation());
    tick(&mut app);
    let keys = ["j k", "r", "tab", "p", "m", "H", "c", "t", "esc"];
    assert_eq!(hint_keys(&app), keys);

    let restart = RecoveryRequest::Restart(LOST.to_owned());
    assert_eq!(
        sent(press(&mut app, 't')),
        DelegateCmd::PlanRecovery(restart.clone())
    );
    // The window stays usable, and a second action waits.
    assert!(press(&mut app, 'j').is_empty());
    assert_eq!(run_view(&app).scroll, 1);
    for c in ['t', 'c', 'y', 'H'] {
        assert!(press(&mut app, c).is_empty(), "{c}");
    }
    let plan = Box::new(recovery_plan(&reconciliation(), restart.clone()));
    assert!(delegate(&mut app, DelegateMsg::RecoveryPlanned(plan.clone())).is_empty());
    let first = plan.summary.lines().next().unwrap();
    assert_eq!(run_view(&app).shown()[0], first);
    assert_eq!(hint_keys(&app), ["y", "j k", "n"]);
    // `n` does nothing and shows the summary again.
    assert!(press(&mut app, 'n').is_empty());
    assert_eq!(run_view(&app).shown()[2], NEEDS_YOU);

    press(&mut app, 't');
    delegate(&mut app, DelegateMsg::RecoveryPlanned(plan.clone()));
    let size = app.pane_size();
    let recover = DelegateCmd::Recover { plan, size };
    assert_eq!(sent(press(&mut app, 'y')), recover);
    // The state changed: the error shows, and the summary loads again.
    let failed = DelegateMsg::RecoverFailed("the state changed".to_owned());
    assert_eq!(sent(delegate(&mut app, failed)), DelegateCmd::Open);
    assert_eq!(flash(&app), Some((Level::Error, "the state changed")));
    assert!(run_view(&app).busy);
    delegate(&mut app, compared(healthy_reconciliation()));
    assert!(!run_view(&app).busy);
    assert_eq!(
        run_view(&app).shown()[2],
        "The run needs nothing from you now."
    );
    // A healthy run offers no recovery action.
    assert_eq!(hint_keys(&app), ["j k", "r", "tab", "p", "m", "H", "esc"]);
}

#[test]
fn each_recovery_key_reads_the_state_before_its_question() {
    let mut app = loaded(110, 30);
    let bead = || LOST.to_owned();
    let mut found = reconciliation();
    found.beads[2].actions = vec![Action::Adopt, Action::Settle];
    open_recovery(&mut app, LOST, found);
    tick(&mut app);
    let keys = ["j k", "r", "tab", "p", "m", "H", "c", "w", "s", "esc"];
    assert_eq!(hint_keys(&app), keys);
    for (c, request) in [
        ('c', RecoveryRequest::ReplaceCoordinator),
        ('t', RecoveryRequest::Restart(bead())),
        ('w', RecoveryRequest::Adopt(bead())),
        ('s', RecoveryRequest::Settle(bead())),
    ] {
        assert_eq!(sent(press(&mut app, c)), DelegateCmd::PlanRecovery(request));
        // A refusal shows its reason and keeps the summary.
        let refused = DelegateMsg::ReadFailed("not possible".to_owned());
        assert!(delegate(&mut app, refused).is_empty());
        assert_eq!(flash(&app), Some((Level::Error, "not possible")));
        assert_eq!(run_view(&app).ask, None);
        assert!(!run_view(&app).busy);
    }

    // Without a selected bead, only the coordinator key works.
    update(&mut app, key(KeyCode::Esc));
    press(&mut app, 'g');
    press(&mut app, 'O');
    delegate(&mut app, compared(reconciliation()));
    tick(&mut app);
    assert!(window(&app).other_bead_recovers());
    for c in ['t', 'w', 's'] {
        assert!(press(&mut app, c).is_empty(), "{c}");
        assert_eq!(flash(&app), Some((Level::Info, NO_BEAD)));
    }
    let replace = DelegateCmd::PlanRecovery(RecoveryRequest::ReplaceCoordinator);
    assert_eq!(sent(press(&mut app, 'c')), replace);
}

#[test]
fn a_late_answer_does_not_change_another_window() {
    let request = |cmds: &[Cmd]| match cmds {
        [Cmd::Delegate(request, _)] => *request,
        other => panic!("{other:?}"),
    };
    let mut app = loaded(110, 30);
    open_recovery(&mut app, LOST, reconciliation());
    tick(&mut app);
    let late = request(&press(&mut app, 't'));
    update(&mut app, key(KeyCode::Esc));
    let restart = RecoveryRequest::Restart(LOST.to_owned());
    let plan = Box::new(recovery_plan(&reconciliation(), restart));
    let reads = || {
        [
            DelegateMsg::RecoveryPlanned(plan.clone()),
            DelegateMsg::ReadFailed("late".to_owned()),
            compared(reconciliation()),
        ]
    };
    // The window is closed.
    for msg in reads() {
        assert!(update(&mut app, Msg::Delegate(late, msg)).is_empty());
        assert!(app.overlay.is_none());
        assert_eq!(app.flash, None);
    }
    // Another window is open. It waits for its own answer.
    select(&mut app, EPIC);
    let own = request(&press(&mut app, 'O'));
    assert_ne!(own, late);
    for msg in reads() {
        assert!(update(&mut app, Msg::Delegate(late, msg)).is_empty());
        assert!(matches!(window(&app).view, DelegateView::Loading));
        assert_eq!(app.flash, None);
    }
    // The result of an action shows, but does not change the window.
    let failed = DelegateMsg::RecoverFailed("late".to_owned());
    assert!(update(&mut app, Msg::Delegate(late, failed)).is_empty());
    assert_eq!(flash(&app), Some((Level::Error, "late")));
    let done = DelegateMsg::Done {
        text: "Started.".to_owned(),
        run: Some(data(implement_status())),
        deliver: None,
    };
    assert!(update(&mut app, Msg::Delegate(late, done)).is_empty());
    assert_eq!(flash(&app), Some((Level::Info, "Started.")));
    assert!(matches!(window(&app).view, DelegateView::Loading));
    update(
        &mut app,
        Msg::Delegate(own, compared(healthy_reconciliation())),
    );
    assert!(run_view(&app).found.is_some());
}

/// A new TUI: its state, and the commands of the first messages.
fn start_tui(enabled: bool) -> (App, Vec<Cmd>) {
    let mut init = init(110, 30);
    init.project.delegate.enabled = enabled;
    let mut app = App::new(init);
    let mut cmds = Vec::new();
    for msg in [
        Msg::Resize(110, 30),
        Msg::BeadsLoaded(Ok(beads())),
        Msg::Sessions(sessions()),
        Msg::BeadsLoaded(Ok(beads())),
    ] {
        cmds.extend(update(&mut app, msg));
    }
    (app, cmds)
}

#[test]
fn a_tui_that_opens_again_starts_no_session_of_the_run() {
    let mut all = Vec::new();
    // The sessions have live workers. The operator closes and opens the TUI.
    for found in [healthy_reconciliation(), reconciliation()] {
        let (mut app, cmds) = start_tui(true);
        assert!(app.sessions.iter().any(|session| session.is_live()));
        all.extend(cmds);
        all.extend(update(&mut app, Msg::RunNeedsAttention("run-1".into())));
        select(&mut app, LOST);
        // No `y` and no `Enter`: each action stops at its question.
        for c in "ctwspamHnjkgGrx".chars() {
            all.extend(press(&mut app, 'O'));
            delegate(&mut app, compared(found.clone()));
            all.extend(tick(&mut app));
            all.extend(press(&mut app, c));
            let request = RecoveryRequest::ReplaceCoordinator;
            let plan = Box::new(recovery_plan(&reconciliation(), request));
            all.extend(delegate(&mut app, DelegateMsg::RecoveryPlanned(plan)));
            all.extend(press(&mut app, 'n'));
            app.overlay = None;
        }
        all.extend(press(&mut app, 'q'));
    }
    for cmd in &all {
        let starts = matches!(
            cmd,
            Cmd::StartAgent { .. }
                | Cmd::StartAgents { .. }
                | Cmd::StartProject { .. }
                | Cmd::StartReview { .. }
                | Cmd::ResumeAgent { .. }
                | Cmd::Delegate(
                    _,
                    DelegateCmd::Start { .. } | DelegateCmd::Recover { .. } | DelegateCmd::Resume
                )
        );
        assert!(!starts, "{cmd:?}");
    }
    let plans = all
        .iter()
        .filter(|cmd| matches!(cmd, Cmd::Delegate(_, DelegateCmd::PlanRecovery(_))));
    assert_eq!(plans.count(), 8, "each recovery key asks for its plan");
}

#[test]
fn a_project_without_a_run_keeps_its_startup_commands() {
    let (off, expected) = start_tui(false);
    let (on, mut cmds) = start_tui(true);
    // The check for a run record is the only difference. It runs one time.
    let checks = cmds.iter().filter(|cmd| **cmd == Cmd::CheckRun).count();
    assert_eq!(checks, 1);
    cmds.retain(|cmd| *cmd != Cmd::CheckRun);
    assert_eq!(cmds, expected);
    assert_eq!((on.flash, off.flash), (None, None));

    // Without tmux, `O` opens no window, so there is no check.
    let mut init = init(110, 30);
    init.tmux = Err("tmux is not installed.".to_owned());
    let mut app = App::new(init);
    let cmds = update(&mut app, Msg::BeadsLoaded(Ok(beads())));
    assert!(!cmds.contains(&Cmd::CheckRun));
}

#[test]
fn the_notice_names_the_key_and_opens_nothing() {
    let run = || Msg::RunNeedsAttention("run-0123abcd".to_owned());
    let mut app = loaded(110, 30);
    assert!(update(&mut app, run()).is_empty());
    let text = "Press O: the delegated run run-0123abcd needs you.";
    assert_eq!(flash(&app), Some((Level::Warn, text)));
    assert!(app.overlay.is_none());
    // An open Delegate window shows the run already.
    let mut app = loaded(110, 30);
    press(&mut app, 'O');
    update(&mut app, run());
    assert_eq!(app.flash, None);
}

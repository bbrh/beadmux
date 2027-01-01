//! Tests of the start window for a workflow, one step, a coordinated run and the
//! queue. The tests answer as the executor, so nothing starts.

use std::collections::BTreeSet;
use std::sync::Arc;

use beadmux_core::course::CheckedStart;
use beadmux_core::delegate::{RunAgent, RunMode, RunScope, RunState};
use beadmux_core::start::{
    CoordinatedRequest, Mode, Preview, PublishChoice, Request as Start, WorkflowPreview,
    WorkflowRequest,
};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

use super::*;
use crate::delegate::DeliverOptions;
use crate::delegate::fixtures::{deliver_options, deliver_plan, implement_status};
use crate::tui::app::delegate::{DelegateCmd, DelegateMsg, NO_PICKS, RunData, SCOPE_CHANGED};
use crate::tui::app::{Msg, update};
use crate::tui::testutil::{
    beads, beads_closed, key, loaded, press, select, type_text, with_team_run,
};

const EPIC: &str = "bdtest-hkd";
/// A bead without a live agent, and a bead with one.
const READY: &str = "bdtest-k2m.1";
const LIVE: &str = "bdtest-hkd.2";
const CHILD: &str = "bdtest-hkd.1";
const BLOCKED: &str = "bdtest-hkd.3";

fn draw(app: &App) -> String {
    let backend = TestBackend::new(app.screen.width, app.screen.height);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|frame| {
            view::render(app, frame);
        })
        .unwrap();
    terminal.backend().to_string()
}

fn form(app: &App) -> &StartForm {
    match &app.overlay {
        Some(Overlay::StartForm(form)) => form,
        other => panic!("no start window: {other:?}"),
    }
}

fn team(app: &App) -> &CoordinatedForm {
    form(app).team().expect("the coordinated work")
}

fn question(app: &App) -> &StartQuestion {
    match &form(app).view {
        StartView::Question(question) => question,
        other => panic!("no question: {other:?}"),
    }
}

fn is_form(app: &App) -> bool {
    matches!(form(app).view, StartView::Form)
}

fn flash(app: &App) -> &str {
    app.flash.as_ref().map_or("", |flash| flash.text.as_str())
}

fn enter(app: &mut App) -> Vec<Cmd> {
    update(app, key(KeyCode::Enter))
}

fn open(app: &mut App, id: &str) -> Vec<Cmd> {
    select(app, id);
    press(app, 't')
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

/// `Tab` to `field`. It opens `Advanced` when that hides the field.
fn go_to(app: &mut App, field: StartField) -> Vec<Cmd> {
    let mut cmds = Vec::new();
    if !form(app).fields().contains(&field) {
        go_to(app, StartField::Advanced);
        press(app, 'l');
    }
    for _ in 0..form(app).fields().len() {
        if form(app).field == field {
            return cmds;
        }
        cmds.extend(update(app, key(KeyCode::Tab)));
    }
    panic!("no field {field:?} in {:?}", form(app).fields());
}

/// Selects `work` with the keys.
fn work(app: &mut App, work: Work) -> Vec<Cmd> {
    go_to(app, StartField::Work);
    let mut cmds = Vec::new();
    while form(app).work != work {
        cmds.extend(press(app, 'l'));
    }
    cmds
}

/// Selects the definition `name` with the keys.
fn steps_of(app: &mut App, name: &str) {
    go_to(app, StartField::Workflow);
    for _ in 0..40 {
        let form = form(app);
        let single = form.work == Work::Step;
        let steps = form.steps().unwrap();
        if steps.names(single)[steps.selected(single)] == name {
            return;
        }
        press(app, 'l');
    }
    panic!("no definition {name}");
}

/// True when `cmds` has a start of any kind.
fn starts(cmds: &[Cmd]) -> bool {
    let is_start = |cmd: &Cmd| {
        matches!(
            cmd,
            Cmd::StartAgent { .. }
                | Cmd::StartAgents { .. }
                | Cmd::StartTerminal { .. }
                | Cmd::Start(Request::Start { .. })
                | Cmd::Queue(_)
        )
    };
    cmds.iter().any(is_start)
}

/// The one request for a plan in `cmds`.
fn planned(cmds: Vec<Cmd>) -> (u64, Order) {
    assert!(!starts(&cmds), "{cmds:?}");
    let mut plans = cmds.into_iter().filter_map(|cmd| match cmd {
        Cmd::Start(Request::Preview { id, order }) => Some((id, *order)),
        _ => None,
    });
    let plan = plans.next().expect("a request for a plan");
    assert!(plans.next().is_none());
    plan
}

fn workflow(order: &Order) -> &WorkflowRequest {
    match &order.work {
        Start::Workflow(request) => request,
        other => panic!("{other:?}"),
    }
}

fn coordinated(order: &Order) -> &CoordinatedRequest {
    match &order.work {
        Start::Coordinated(request) => request,
        other => panic!("{other:?}"),
    }
}

/// The plan of the executor for the workflow in the window.
fn workflow_plan(app: &App) -> Box<Preview> {
    let steps = form(app).steps().unwrap();
    let start: CheckedStart = steps.check.as_ref().unwrap().as_ref().clone();
    Box::new(Preview::Workflow(Box::new(WorkflowPreview {
        start,
        is_simulation: steps.simulates,
        publishing: None,
        refusal: None,
    })))
}

fn run_plan(mode: RunMode, authorized: bool) -> Box<Preview> {
    let mut plan = deliver_plan(authorized, |_| {});
    plan.new.mode = mode;
    Box::new(Preview::Coordinated(Box::new(plan)))
}

fn answer(app: &mut App, id: u64, plan: Box<Preview>) -> Vec<Cmd> {
    let result = Ok(plan);
    update(app, Msg::Start(Box::new(Event::Previewed { id, result })))
}

fn started(app: &mut App, id: u64, result: Result<&str, &str>) -> Vec<Cmd> {
    let result = result.map(str::to_owned).map_err(str::to_owned);
    update(
        app,
        Msg::Start(Box::new(Event::Started {
            id,
            result,
            run: None,
        })),
    )
}

/// The accepted start in `cmds`.
fn accepted(cmds: Vec<Cmd>) -> (u64, Order, Preview) {
    match &cmds[..] {
        [
            Cmd::Start(Request::Start {
                id,
                order,
                seen,
                consent,
            }),
        ] => {
            assert_eq!(**consent, seen.accept());
            (*id, (**order).clone(), (**seen).clone())
        }
        other => panic!("no start: {other:?}"),
    }
}

/// `y` starts nothing before the end of the text is on the screen.
fn say_yes(app: &mut App) -> Vec<Cmd> {
    update(app, key(KeyCode::End));
    press(app, 'y')
}

/// The executor answers the read of the runs of the project.
fn runs_read(app: &mut App, cmds: &[Cmd], deliver: Option<DeliverOptions>) {
    let request = cmds.iter().find_map(|cmd| match cmd {
        Cmd::Delegate(request, DelegateCmd::Open(None)) => Some(*request),
        _ => None,
    });
    let msg = DelegateMsg::Opened {
        run: None,
        claimant: "Operator".to_owned(),
        deliver,
    };
    update(app, Msg::Delegate(request.expect("a read"), msg));
}

/// The window on `id` with the coordinated work in `mode`.
fn open_team(app: &mut App, id: &str, mode: RunMode) {
    open(app, id);
    let cmds = work(app, Work::Coordinated);
    runs_read(app, &cmds, Some(deliver_options()));
    set_mode(app, mode);
}

fn set_mode(app: &mut App, mode: RunMode) {
    go_to(app, StartField::Team(CoordinatedField::Mode));
    while team(app).mode != mode {
        press(app, 'l');
    }
}

fn changes(cmds: &[Cmd]) -> Vec<Change> {
    let change = |cmd: &Cmd| match cmd {
        Cmd::Queue(crate::tui::queue::Request::Change(change)) => Some(change.clone()),
        _ => None,
    };
    cmds.iter().filter_map(change).collect()
}

/// The bead, the agent and the chosen stage of each add.
fn added(cmds: &[Cmd]) -> Vec<(String, Option<String>, bool)> {
    match &changes(cmds)[..] {
        [Change::Add(beads)] => beads
            .iter()
            .map(|add| (add.bead.clone(), add.agent.clone(), add.confirmed.is_some()))
            .collect(),
        other => panic!("no add: {other:?}"),
    }
}

fn with_stage(app: &mut App, ids: &[&str]) {
    app.project.promote.stages = vec![beadmux_core::promote::Stage {
        name: "main".to_owned(),
        branch: "main".to_owned(),
        via: beadmux_core::promote::Via::Merge,
    }];
    let mut all = beads();
    for bead in all
        .iter_mut()
        .filter(|bead| ids.contains(&bead.id.as_str()))
    {
        let metadata = &mut bead.metadata;
        metadata.insert("bdm_promote".to_owned(), "main".to_owned());
    }
    update(app, Msg::BeadsLoaded(Ok(all)));
}

#[test]
fn t_and_enter_start_one_agent_without_a_question() {
    let mut app = loaded(110, 30);
    let cmds = open(&mut app, READY);
    // The window reads no workflow, no run and no plan for an agent.
    let extra = |cmd: &&Cmd| matches!(cmd, Cmd::Course(_) | Cmd::Delegate(..) | Cmd::Start(_));
    assert_eq!(cmds.iter().filter(extra).count(), 0);
    let form = form(&app);
    assert_eq!((form.work, form.when), (Work::Agent, Timing::Now));
    assert_eq!(form.field, StartField::Start);
    assert!(form.problems.is_empty() && !form.advanced);
    let cmds = enter(&mut app);
    assert!(app.overlay.is_none());
    let [Cmd::StartAgent { bead, options, .. }] = &cmds[..] else {
        panic!("{cmds:?}");
    };
    assert_eq!(bead.as_str(), READY);
    assert_eq!(options.agent.as_deref(), Some(app.default_agent.as_str()));
    assert!(options.model.is_none() && options.worktree.is_none());
    assert_eq!(app.selected_id().map(BeadId::as_str), Some(READY));
}

#[test]
fn picked_beads_get_independent_agents() {
    let mut app = loaded(110, 30);
    pick(&mut app, &[READY, BLOCKED]);
    press(&mut app, 't');
    let cmds = enter(&mut app);
    let [Cmd::StartAgents { beads, .. }] = &cmds[..] else {
        panic!("{cmds:?}");
    };
    assert_eq!(beads.len(), 2);

    // No workflow starts on more than one bead.
    for kind in [Work::Workflow, Work::Step] {
        let mut app = loaded(110, 30);
        pick(&mut app, &[READY, BLOCKED]);
        press(&mut app, 't');
        work(&mut app, kind);
        assert_eq!(form(&app).problems, [workflow::ONE_BEAD]);
        assert!(draw(&app).contains("run on one bead"));
        assert!(enter(&mut app).is_empty());
        assert!(flash(&app).starts_with("Nothing started:"));
    }
}

#[test]
fn a_workflow_starts_only_after_its_plan_and_the_yes() {
    let mut app = loaded(110, 40);
    open(&mut app, READY);
    let cmds = work(&mut app, Work::Workflow);
    let loads = |cmd: &&Cmd| matches!(cmd, Cmd::Course(course::Request::Load));
    assert_eq!(cmds.iter().filter(loads).count(), 1);
    let screen = draw(&app);
    for text in ["Real work", "Simulation", "Steps", "Finish at", " → "] {
        assert!(screen.contains(text), "no {text}: {screen}");
    }

    insta::assert_snapshot!("workflow_form", screen);

    let (id, order) = planned(enter(&mut app));
    assert_eq!(order.timing, Timing::Now);
    assert_eq!(workflow(&order).mode, Mode::Real(None));
    assert!(matches!(form(&app).view, StartView::Reading { .. }));
    // A second Enter asks for no second plan.
    assert!(enter(&mut app).is_empty());
    let plan = workflow_plan(&app);
    assert!(answer(&mut app, id, plan.clone()).is_empty());
    let screen = draw(&app);
    assert!(screen.contains(" REAL WORK "), "{screen}");
    assert!(screen.contains("Start this real work? y/n"), "{screen}");
    insta::assert_snapshot!("workflow_plan", screen);
    assert!(enter(&mut app).is_empty(), "Enter is no yes");

    let (id, accepted_order, seen) = accepted(say_yes(&mut app));
    assert_eq!((accepted_order, seen), (order, *plan));
    started(&mut app, id, Ok("Started the workflow."));
    assert!(app.overlay.is_none());
    assert_eq!(flash(&app), "Started the workflow.");
    assert_eq!(app.selected_id().map(BeadId::as_str), Some(READY));
}

#[test]
fn a_saved_workflow_starts_with_its_steps() {
    let mut app = loaded(110, 40);
    open(&mut app, READY);
    work(&mut app, Work::Workflow);
    let mut mine = beadmux_core::course::examples::local();
    mine.name = "Mine".to_owned();
    let mut library = beadmux_core::course::Library::default();
    library.courses.push(mine.clone());
    let found = course::Found {
        library,
        voyages: Ok(Vec::new()),
    };
    update(
        &mut app,
        Msg::Course(Box::new(course::Event::Loaded(Ok(found)))),
    );
    steps_of(&mut app, "Mine");
    let (id, order) = planned(enter(&mut app));
    assert!(format!("{:?}", workflow(&order).steps).contains("Mine"));
    let plan = workflow_plan(&app);
    answer(&mut app, id, plan);
    assert!(draw(&app).contains("Workflow: Mine"));
    accepted(say_yes(&mut app));
}

#[test]
fn a_library_that_cannot_be_read_keeps_the_built_in_workflows() {
    let mut app = loaded(110, 40);
    open(&mut app, READY);
    work(&mut app, Work::Workflow);
    assert!(draw(&app).contains("reading the saved definitions"));
    let failed = course::Event::Loaded(Err("version 9".to_owned()));
    update(&mut app, Msg::Course(Box::new(failed)));
    assert!(draw(&app).contains("cannot read the saved definitions: version 9"));
    planned(enter(&mut app));
}

#[test]
fn one_check_starts_alone() {
    let mut app = loaded(110, 40);
    open(&mut app, READY);
    work(&mut app, Work::Step);
    steps_of(&mut app, "Run tests");
    let typed: Vec<StartField> = form(&app)
        .fields()
        .into_iter()
        .filter(|field| matches!(field, StartField::Value(_)))
        .collect();
    for field in typed {
        assert!(enter(&mut app).is_empty(), "a value is missing");
        go_to(&mut app, field);
        let value = match field {
            StartField::Value(Fact::Commit) => "a".repeat(40),
            _ => "main".to_owned(),
        };
        type_text(&mut app, &value);
    }
    assert!(form(&app).problems.is_empty(), "{:?}", form(&app).problems);
    let (id, order) = planned(enter(&mut app));
    assert_eq!(order.timing, Timing::Now);
    let plan = workflow_plan(&app);
    let Preview::Workflow(shown) = plan.as_ref() else {
        unreachable!()
    };
    assert_eq!(shown.start.course().navpoints.len(), 1);
    answer(&mut app, id, plan);
    accepted(say_yes(&mut app));
}

#[test]
fn a_simulation_and_real_work_do_not_look_the_same() {
    let mut app = loaded(110, 40);
    open(&mut app, READY);
    work(&mut app, Work::Workflow);
    go_to(&mut app, StartField::Run);
    press(&mut app, 'l');
    assert!(draw(&app).contains(" Simulate on "));
    // A simulation cannot wait in the queue.
    assert!(!form(&app).fields().contains(&StartField::When));
    let (id, order) = planned(enter(&mut app));
    assert_eq!(workflow(&order).mode, Mode::Simulation);
    let plan = workflow_plan(&app);
    answer(&mut app, id, plan);
    let screen = draw(&app);
    for text in [
        " SIMULATION ",
        "Simulation: no bead, no agent and no service changes.",
        "Simulate this plan? No real work starts. y/n",
        "simulate this plan",
    ] {
        assert!(screen.contains(text), "no {text}: {screen}");
    }
    assert!(!screen.contains("REAL WORK"));
    insta::assert_snapshot!("workflow_simulation", screen);
    let (_, order, _) = accepted(say_yes(&mut app));
    assert_eq!(workflow(&order).mode, Mode::Simulation);
}

#[test]
fn a_queued_workflow_says_so_and_starts_nothing_now() {
    let mut app = loaded(110, 40);
    open(&mut app, READY);
    work(&mut app, Work::Workflow);
    go_to(&mut app, StartField::When);
    press(&mut app, 'l');
    let (id, order) = planned(enter(&mut app));
    assert_eq!(order.timing, Timing::Queue);
    let plan = workflow_plan(&app);
    answer(&mut app, id, plan);
    let screen = draw(&app);
    for text in [
        " REAL WORK in the queue ",
        "Start: when an agent slot is free.",
        "Add this real work to the queue? y/n",
    ] {
        assert!(screen.contains(text), "no {text}: {screen}");
    }
    let (_, order, _) = accepted(say_yes(&mut app));
    assert_eq!(order.timing, Timing::Queue);
}

#[test]
fn cancel_a_changed_bead_and_a_late_plan_start_nothing() {
    let mut app = loaded(110, 40);
    open(&mut app, READY);
    work(&mut app, Work::Workflow);
    for no in [KeyCode::Char('n'), KeyCode::Char('q'), KeyCode::Esc] {
        let (id, _) = planned(enter(&mut app));
        let plan = workflow_plan(&app);
        answer(&mut app, id, plan);
        question(&app);
        assert!(update(&mut app, key(no)).is_empty());
        assert!(is_form(&app));
        assert!(press(&mut app, 'y').is_empty());
    }
    // The operator goes back before the plan is there.
    let (id, _) = planned(enter(&mut app));
    let plan = workflow_plan(&app);
    update(&mut app, key(KeyCode::Esc));
    answer(&mut app, id, plan.clone());
    assert!(is_form(&app));
    // An older plan does not answer a newer request.
    let (new, _) = planned(enter(&mut app));
    answer(&mut app, id, plan.clone());
    assert!(matches!(form(&app).view, StartView::Reading { .. }));
    answer(&mut app, new, plan.clone());
    // The same beads keep the question, and a change of the bead removes it.
    update(&mut app, Msg::BeadsLoaded(Ok(beads())));
    question(&app);
    close_beads(&mut app, &[READY]);
    assert!(is_form(&app));
    assert_eq!(flash(&app), BEAD_CHANGED);
    assert!(press(&mut app, 'y').is_empty());
    assert!(enter(&mut app).is_empty());
    assert!(!form(&app).problems.is_empty());
    update(&mut app, key(KeyCode::Esc));
    assert!(app.overlay.is_none());
}

#[test]
fn a_refused_plan_and_a_failed_start_keep_the_values() {
    let mut app = loaded(110, 40);
    open(&mut app, READY);
    work(&mut app, Work::Workflow);
    let (id, _) = planned(enter(&mut app));
    let result = Err("the remote is gone".to_owned());
    update(
        &mut app,
        Msg::Start(Box::new(Event::Previewed { id, result })),
    );
    assert_eq!(flash(&app), "Nothing started: the remote is gone");
    assert!(is_form(&app));
    let (id, _) = planned(enter(&mut app));
    let plan = workflow_plan(&app);
    answer(&mut app, id, plan);
    let (id, ..) = accepted(say_yes(&mut app));
    started(&mut app, id, Err("the plan changed"));
    assert_eq!(flash(&app), "Nothing started: the plan changed");
    assert!(is_form(&app));
    assert_eq!(form(&app).work, Work::Workflow);
}

#[test]
fn a_permission_needs_a_remote_and_goes_away_with_the_workflow() {
    let publishes = beadmux_core::course::examples::ci_before_pr().name;
    let mut app = loaded(110, 50);
    open(&mut app, READY);
    work(&mut app, Work::Workflow);
    assert!(!form(&app).fields().contains(&StartField::Remote));
    steps_of(&mut app, &publishes);
    go_to(&mut app, StartField::Value(Fact::Target));
    type_text(&mut app, "main");
    assert!(draw(&app).contains("Type the name of the remote in Push to."));
    assert!(enter(&mut app).is_empty());
    go_to(&mut app, StartField::Remote);
    type_text(&mut app, "origin");
    go_to(&mut app, StartField::AnyPath);
    press(&mut app, 'l');
    let (_, order) = planned(enter(&mut app));
    let Mode::Real(Some(grant)) = &workflow(&order).mode else {
        panic!("{order:?}");
    };
    assert_eq!((grant.remote.as_str(), grant.any_path), ("origin", true));
    assert!(!grant.update && !grant.accept_commits);
    update(&mut app, key(KeyCode::Esc));

    go_to(&mut app, StartField::Workflow);
    press(&mut app, 'l');
    steps_of(&mut app, &publishes);
    assert!(!form(&app).fields().contains(&StartField::Paths) || enter(&mut app).is_empty());
    let steps = form(&app).steps().unwrap();
    assert!(steps.remote.value().is_empty() && !steps.any_path);

    // A simulation of it is refused, and it is no real work.
    go_to(&mut app, StartField::Run);
    press(&mut app, 'l');
    assert!(draw(&app).contains("A simulation cannot write to a remote service."));
    assert!(enter(&mut app).is_empty());
}

#[test]
fn a_missing_setup_shows_before_enter() {
    // No configured check.
    let mut app = loaded(110, 40);
    let mut machine = crate::tui::testutil::machine();
    machine.config.delegate.checks.clear();
    app.set_machine(machine);
    open(&mut app, READY);
    work(&mut app, Work::Step);
    steps_of(&mut app, "Run tests");
    let problems = form(&app).problems.join(" ");
    assert!(problems.contains("check"), "{problems}");
    assert!(enter(&mut app).is_empty());

    // Delegated runs are off.
    let mut app = loaded(110, 40);
    app.project.delegate.enabled = false;
    open(&mut app, EPIC);
    let cmds = work(&mut app, Work::Coordinated);
    assert!(!cmds.iter().any(|cmd| matches!(cmd, Cmd::Delegate(..))));
    let off = crate::tui::app::delegate::DELEGATE_OFF;
    assert_eq!(form(&app).problems, [off]);
    assert!(enter(&mut app).is_empty());

    // A closed bead.
    let mut app = loaded(110, 40);
    open(&mut app, READY);
    close_beads(&mut app, &[READY]);
    work(&mut app, Work::Workflow);
    assert!(!form(&app).problems.is_empty());
    assert!(enter(&mut app).is_empty());
}

#[test]
fn an_epic_starts_one_coordinated_run_after_the_yes() {
    let mut app = loaded(110, 50);
    open(&mut app, EPIC);
    let cmds = work(&mut app, Work::Coordinated);
    // The runs of the project are not read yet.
    assert!(enter(&mut app).is_empty());
    assert_eq!(flash(&app), RUNS_WAIT);
    runs_read(&mut app, &cmds, None);
    set_mode(&mut app, RunMode::Implement);
    go_to(&mut app, StartField::Team(CoordinatedField::Exclude));
    type_text(&mut app, "bdtest-hkd.2");
    assert_eq!(team(&app).counts, (3, 3));
    let (id, order) = planned(enter(&mut app));
    let expected = CoordinatedRequest {
        epic: Some(EPIC.to_owned()),
        excluded: vec!["bdtest-hkd.2".to_owned()],
        size: app.pane_size(),
        ..CoordinatedRequest::new(RunMode::Implement)
    };
    assert_eq!(coordinated(&order), &expected);
    answer(&mut app, id, run_plan(RunMode::Implement, false));
    let title = question(&app).title();
    assert_eq!(title, " REAL WORK: start an implement run ");
    let (id, ..) = accepted(say_yes(&mut app));
    // The details of the run show then.
    let status = implement_status();
    with_team_run(&mut app, &status.run);
    let result = Ok("Started the run.".to_owned());
    let run = Some(status.run.id.clone());
    let event = Event::Started { id, result, run };
    update(&mut app, Msg::Start(Box::new(event)));
    let Some(Overlay::Runs(runs)) = &app.overlay else {
        panic!("{:?}", app.overlay);
    };
    assert_eq!(runs.selected, Some(status.run.id));
    assert_eq!(flash(&app), "Started the run.");
}

#[test]
fn an_open_run_refuses_a_second_run() {
    let mut app = loaded(110, 40);
    open(&mut app, EPIC);
    let cmds = work(&mut app, Work::Coordinated);
    let Some(Cmd::Delegate(request, DelegateCmd::Open(None))) = cmds.last() else {
        panic!("{cmds:?}");
    };
    let run = Some(Box::new(RunData {
        status: implement_status(),
        found: None,
    }));
    let msg = DelegateMsg::Opened {
        run,
        claimant: String::new(),
        deliver: None,
    };
    update(&mut app, Msg::Delegate(*request, msg));
    assert!(form(&app).problems[0].contains("is not ended"));
    assert!(enter(&mut app).is_empty());
}

#[test]
fn the_coordinated_work_opens_with_the_settings() {
    let mut app = loaded(110, 40);
    open_team(&mut app, EPIC, RunMode::Plan);
    let team = team(&app);
    assert_eq!(team.scope.epic.as_deref(), Some(EPIC));
    assert_eq!(team.agents[team.coordinator].id, app.default_agent);
    let settings = &app.project.delegate;
    let limits = (settings.max_workers, settings.max_attempts);
    assert_eq!((team.max_workers, team.max_attempts), limits);
    let (_, order) = planned(enter(&mut app));
    let expected = CoordinatedRequest {
        epic: Some(EPIC.to_owned()),
        size: app.pane_size(),
        ..CoordinatedRequest::new(RunMode::Plan)
    };
    assert_eq!(coordinated(&order), &expected);
}

#[test]
fn the_advanced_values_of_a_run_go_into_the_request() {
    use CoordinatedField::{Coordinator, Goal, MaxAttempts, MaxWorkers, Workers};
    let mut app = loaded(110, 50);
    open_team(&mut app, EPIC, RunMode::Implement);
    go_to(&mut app, StartField::Team(Goal));
    type_text(&mut app, "Make it quick. hjkl q");
    update(&mut app, Msg::Paste(" Use\nredis.".to_owned()));
    let goal = "Make it quick. hjkl q Use redis.";
    go_to(&mut app, StartField::Team(Coordinator));
    press(&mut app, 'l');
    go_to(&mut app, StartField::Team(Workers));
    press(&mut app, 'h');
    // A limit cannot go above the setting.
    go_to(&mut app, StartField::Team(MaxWorkers));
    press(&mut app, 'h');
    assert_eq!(team(&app).max_workers, 1);
    press(&mut app, 'h');
    assert_eq!(team(&app).max_workers, 2);
    press(&mut app, ' ');
    go_to(&mut app, StartField::Team(MaxAttempts));
    update(&mut app, key(KeyCode::Right));
    let agent = |index: usize| RunAgent {
        agent: Some(app.agents[index].id.clone()),
        ..RunAgent::default()
    };
    let expected = CoordinatedRequest {
        goal: Some(goal.to_owned()),
        epic: Some(EPIC.to_owned()),
        max_workers: Some(1),
        max_attempts: Some(1),
        coordinator: agent(1),
        worker: agent(app.agents.len() - 1),
        size: app.pane_size(),
        ..CoordinatedRequest::new(RunMode::Implement)
    };
    let (_, order) = planned(enter(&mut app));
    assert_eq!(coordinated(&order), &expected);
    update(&mut app, key(KeyCode::Esc));

    // A plan run has no worker value.
    set_mode(&mut app, RunMode::Plan);
    let (_, order) = planned(enter(&mut app));
    let request = coordinated(&order);
    assert_eq!(request.worker, RunAgent::default());
    assert_eq!((request.max_workers, request.max_attempts), (None, None));
}

#[test]
fn a_profile_for_each_bead_is_off_at_first() {
    let profiles = StartField::Team(CoordinatedField::Profiles);
    // Without a list, the form has no such choice.
    let mut app = loaded(110, 40);
    open_team(&mut app, EPIC, RunMode::Implement);
    assert!(!form(&app).advanced_fields().contains(&profiles));

    let mut app = loaded(110, 40);
    app.project.routing = crate::recommend::tests::fix_routing();
    open_team(&mut app, EPIC, RunMode::Implement);
    assert!(!team(&app).routes());
    go_to(&mut app, profiles);
    press(&mut app, 'l');
    assert!(team(&app).routes());
    let workers = StartField::Team(CoordinatedField::Workers);
    assert!(!form(&app).fields().contains(&workers));
    // A change of the mode turns it off.
    set_mode(&mut app, RunMode::Plan);
    set_mode(&mut app, RunMode::Implement);
    assert!(!team(&app).routes());
    go_to(&mut app, profiles);
    press(&mut app, ' ');
    let (_, order) = planned(enter(&mut app));
    assert!(coordinated(&order).route_workers);
    assert_eq!(coordinated(&order).worker, RunAgent::default());
}

#[test]
fn the_scope_is_the_picked_beads_or_the_selected_bead() {
    let mut app = loaded(110, 40);
    open_team(&mut app, CHILD, RunMode::Plan);
    assert_eq!(team(&app).scope.beads, [CHILD]);
    assert_eq!((&team(&app).scope.epic, team(&app).counts), (&None, (1, 1)));
    update(&mut app, key(KeyCode::Esc));

    pick(&mut app, &[BLOCKED, CHILD]);
    open_team(&mut app, READY, RunMode::Plan);
    let found: BTreeSet<&str> = team(&app).scope.beads.iter().map(String::as_str).collect();
    assert_eq!(found, [CHILD, BLOCKED].into());
    update(&mut app, key(KeyCode::Esc));
    // A picked epic is the epic of the run.
    pick(&mut app, &["bdtest-k2m"]);
    open_team(&mut app, EPIC, RunMode::Plan);
    assert_eq!(team(&app).scope.epic.as_deref(), Some("bdtest-k2m"));
    assert_eq!(team(&app).counts, (3, 3));
}

#[test]
fn a_deliver_run_publishes_only_after_a_choice() {
    use CoordinatedField::{Base, Mode as Preset, Publishing, Target};
    let mut app = loaded(110, 50);
    open_team(&mut app, EPIC, RunMode::Deliver);
    go_to(&mut app, StartField::Team(Base));
    for field in form(&app).fields() {
        let kept = [StartField::Work, StartField::Advanced];
        let publishes = [Preset, Publishing].map(StartField::Team);
        if kept.contains(&field) || publishes.contains(&field) {
            continue;
        }
        go_to(&mut app, field);
        press(&mut app, 'l');
        assert!(team(&app).delivers().unwrap().remote().is_none());
    }
    let (_, order) = planned(enter(&mut app));
    let request = coordinated(&order);
    assert_eq!(request.publish, None);
    assert_eq!(request.source.as_deref(), Some("run-0000000b"));
    assert_eq!(request.beads, [BLOCKED]);
    let mut app = loaded(110, 50);

    let choice = |app: &App| team(app).request((80, 24)).publish;
    let publish = |remote: &str, target: &str| {
        Some(PublishChoice {
            remote: remote.to_owned(),
            target: target.to_owned(),
        })
    };
    open_team(&mut app, EPIC, RunMode::Deliver);
    go_to(&mut app, StartField::Team(Publishing));
    press(&mut app, 'l');
    assert_eq!(choice(&app), publish("origin", "main"));
    go_to(&mut app, StartField::Team(Target));
    type_text(&mut app, "release/1");
    assert_eq!(choice(&app), publish("origin", "release/1"));
    // A change of the mode turns the publishing off.
    set_mode(&mut app, RunMode::Plan);
    set_mode(&mut app, RunMode::Deliver);
    assert_eq!(choice(&app), None);
}

#[test]
fn a_bead_that_leaves_the_picked_beads_leaves_the_plan() {
    for shown in [true, false] {
        let mut app = loaded(110, 40);
        pick(&mut app, &[READY, BLOCKED]);
        open_team(&mut app, EPIC, RunMode::Implement);
        let (id, _) = planned(enter(&mut app));
        let plan = run_plan(RunMode::Implement, false);
        if shown {
            answer(&mut app, id, plan.clone());
            question(&app);
        }
        app.flash = None;
        close_beads(&mut app, &[BLOCKED]);
        assert!(is_form(&app));
        assert!(flash(&app) == SCOPE_CHANGED || app.notices.iter().any(|n| n.1 == SCOPE_CHANGED));
        assert!(press(&mut app, 'y').is_empty());
        answer(&mut app, id, plan);
        assert!(is_form(&app));
        let (_, order) = planned(enter(&mut app));
        assert_eq!(coordinated(&order).beads, [READY]);
        update(&mut app, key(KeyCode::Esc));
        // Without a picked bead, the selected bead is not the scope.
        close_beads(&mut app, &[READY, BLOCKED]);
        let cmds = enter(&mut app);
        assert!(!starts(&cmds) && is_form(&app), "{cmds:?}");
        assert!(flash(&app).contains(NO_PICKS));
        assert_eq!(team(&app).run_scope(), RunScope::default());
    }
}

#[test]
fn a_permission_starts_only_after_the_end_of_the_text() {
    let mut app = loaded(80, 24);
    open_team(&mut app, EPIC, RunMode::Deliver);
    let (id, _) = planned(enter(&mut app));
    let plan = run_plan(RunMode::Deliver, true);
    answer(&mut app, id, plan.clone());
    assert!(enter(&mut app).is_empty());
    assert!(press(&mut app, 'y').is_empty());
    assert_eq!(flash(&app), READ_FIRST);
    // The operator can see each row of the text.
    let mut seen = BTreeSet::new();
    let total = question(&app).text.rows(app.screen).len();
    while question(&app).text.scroll < question(&app).text.last(app.screen) {
        let first = question(&app).text.scroll;
        seen.extend(first..first + Reader::page(app.screen));
        assert!(press(&mut app, 'y').is_empty());
        press(&mut app, 'j');
        assert_eq!(question(&app).text.scroll, first + 1);
    }
    let first = question(&app).text.scroll;
    seen.extend(first..first + Reader::page(app.screen));
    assert!((0..total).all(|row| seen.contains(&row)));
    app.flash = None;
    assert!(draw(&app).contains("start and authorize"));
    // A smaller screen hides the end again.
    let screen = app.screen;
    app.screen.height -= 4;
    assert!(press(&mut app, 'y').is_empty());
    app.screen = screen;
    let (_, _, accepted) = accepted(press(&mut app, 'y'));
    assert_eq!(accepted, *plan);
}

#[test]
fn the_queue_gets_one_agent_or_each_picked_bead() {
    let mut app = loaded(110, 40);
    with_stage(&mut app, &[READY, BLOCKED]);
    open(&mut app, READY);
    go_to(&mut app, StartField::When);
    press(&mut app, 'l');
    assert!(draw(&app).contains("add to the queue"));
    let cmds = enter(&mut app);
    assert_eq!(added(&cmds), [(READY.to_owned(), None, false)]);
    assert!(app.overlay.is_none());
    app.queue.changing = false;

    // The live agent is refused, and the other beads go in with their stage.
    pick(&mut app, &[LIVE, BLOCKED, READY]);
    press(&mut app, 'Q');
    press(&mut app, '+');
    assert!(form(&app).queues());
    press(&mut app, 'l');
    let agent = form(&app).agent().map(|agent| agent.id.clone());
    go_to(&mut app, StartField::Promote);
    press(&mut app, 'l');
    let cmds = enter(&mut app);
    let expected = [
        (BLOCKED.to_owned(), agent.clone(), true),
        (READY.to_owned(), agent, true),
    ];
    assert_eq!(added(&cmds), expected);
    assert_eq!(app.picked_count(), 0);
}

#[test]
fn a_queued_bead_with_a_live_agent_shows_the_reason() {
    let mut app = loaded(110, 40);
    open(&mut app, LIVE);
    go_to(&mut app, StartField::When);
    press(&mut app, 'l');
    assert!(draw(&app).contains("live agent session"));
    assert!(changes(&enter(&mut app)).is_empty());
    assert!(flash(&app).starts_with("Not added:"));
}

#[test]
fn a_changed_pick_resets_the_stage_and_an_empty_pick_adds_nothing() {
    let mut app = loaded(110, 40);
    with_stage(&mut app, &[READY, BLOCKED]);
    update(&mut app, Msg::Sessions(Arc::default()));
    pick(&mut app, &[READY, BLOCKED]);
    press(&mut app, 't');
    go_to(&mut app, StartField::When);
    press(&mut app, 'l');
    go_to(&mut app, StartField::Promote);
    press(&mut app, 'l');
    assert!(form(&app).promote);
    close_beads(&mut app, &[READY]);
    assert!(!form(&app).promote);
    close_beads(&mut app, &[READY, BLOCKED]);
    assert!(changes(&enter(&mut app)).is_empty());
    assert!(flash(&app).contains("No bead of the window is picked."));
}

#[test]
fn the_editor_opens_the_window_and_gets_its_steps_back() {
    let mut app = loaded(110, 40);
    open(&mut app, READY);
    work(&mut app, Work::Workflow);
    go_to(&mut app, StartField::Workflow);
    let name = form(&app).steps().unwrap().names(false)[0].clone();
    press(&mut app, 'e');
    let Some(Overlay::Course(window)) = &app.overlay else {
        panic!("{:?}", app.overlay);
    };
    assert_eq!(window.issue.id(), Some(READY));
    assert_eq!(window.editor.as_ref().unwrap().course.name, name);
    // `r` only simulates, and `t` opens the window with these steps.
    press(&mut app, 't');
    let steps = form(&app).steps().unwrap();
    assert!(steps.names(false)[0].ends_with("(editor)"));
    assert!(!steps.simulates);
    let (_, order) = planned(enter(&mut app));
    assert_eq!(workflow(&order).mode, Mode::Real(None));
    update(&mut app, key(KeyCode::Esc));
    update(&mut app, key(KeyCode::Esc));
    assert!(matches!(app.overlay, Some(Overlay::Course(_))));
}

#[test]
fn small_screens_show_the_active_field_and_each_problem() {
    for size in [(80, 24), (60, 16), (40, 12)] {
        for kind in Work::ALL {
            let mut app = loaded(size.0, size.1);
            open(&mut app, EPIC);
            let cmds = work(&mut app, kind);
            if kind == Work::Coordinated {
                runs_read(&mut app, &cmds, Some(deliver_options()));
                set_mode(&mut app, RunMode::Implement);
            }
            if form(&app).fields().contains(&StartField::Advanced) {
                go_to(&mut app, StartField::Advanced);
                press(&mut app, 'l');
            }
            for field in form(&app).fields() {
                go_to(&mut app, field);
                let screen = draw(&app);
                assert!(
                    screen.contains('›'),
                    "{size:?} {kind:?} {field:?}: {screen}"
                );
            }
            // The keys for the page show the rest, and the next key goes back.
            let mut seen = String::new();
            for _ in 0..20 {
                update(&mut app, key(KeyCode::PageUp));
            }
            for _ in 0..20 {
                seen.push_str(&draw(&app));
                update(&mut app, key(KeyCode::PageDown));
            }
            // A narrow screen wraps a label.
            for field in form(&app).fields() {
                let word = field.label().split(' ').next().unwrap();
                assert!(seen.contains(word), "{size:?} {field:?}");
            }
        }
    }
}

#[test]
fn the_end_of_a_run_lets_the_operator_start_the_next_one() {
    let mut app = loaded(110, 40);
    select(&mut app, EPIC);
    let cmds = press(&mut app, 'O');
    let mut status = implement_status();
    status.run.state = RunState::HandedOff;
    let Some(Cmd::Delegate(request, DelegateCmd::Open(None))) = cmds.last() else {
        panic!("{cmds:?}");
    };
    let msg = DelegateMsg::Opened {
        run: Some(Box::new(RunData {
            status,
            found: None,
        })),
        claimant: "Operator".to_owned(),
        deliver: Some(deliver_options()),
    };
    update(&mut app, Msg::Delegate(*request, msg));
    assert_eq!(form(&app).work, Work::Coordinated);
    assert_eq!(team(&app).mode, RunMode::Plan);
    set_mode(&mut app, RunMode::Deliver);
    assert!(team(&app).delivers().is_some());
    assert!(form(&app).problems.is_empty(), "{:?}", form(&app).problems);
}

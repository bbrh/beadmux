use beadmux_core::delegate::{Action, RunRecord, RunState, RunStatus};
use chrono::TimeDelta;
use crossterm::event::KeyCode;

use super::*;
use crate::delegate::fixtures::{
    deliver_status, healthy_reconciliation, implement_status, plan_status, reconciliation,
    recovery_plan,
};
use crate::tui::app::{CoordinatedForm, Msg, update};
use crate::tui::testutil::{beads, init, key, loaded, press, select, sessions, with_team_run};

const EPIC: &str = "bdtest-hkd";

fn window(app: &App) -> &DelegateWindow {
    match &app.overlay {
        Some(Overlay::Delegate(window)) => window,
        other => panic!("no Delegate window: {other:?}"),
    }
}

/// The coordinated part of the start window.
fn form(app: &App) -> &CoordinatedForm {
    match &app.overlay {
        Some(Overlay::StartForm(form)) => form.team().expect("the coordinated work"),
        other => panic!("no start window: {other:?}"),
    }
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
fn opened(app: &mut App, run: RunStatus) -> Vec<Cmd> {
    let msg = DelegateMsg::Opened {
        run: Some(data(run)),
        claimant: "Operator".to_owned(),
        deliver: None,
    };
    delegate(app, msg)
}

/// The read of the run on the screen.
fn read(run: &str) -> DelegateCmd {
    DelegateCmd::Open(Some(run.to_owned()))
}

/// `O` on the bead `id`, then `c` in the details of the run `run`.
fn report_of(app: &mut App, id: &str, run: &RunRecord) -> Vec<Cmd> {
    with_team_run(app, run);
    app.flash = None;
    select(app, id);
    assert!(press(app, 'O').is_empty());
    assert!(matches!(app.overlay, Some(Overlay::Runs(_))));
    press(app, 'c')
}

/// The report of the run `status`, opened from the bead `id`.
fn open(app: &mut App, id: &str, status: RunStatus) {
    let cmds = report_of(app, id, &status.run);
    assert_eq!(sent(cmds), read(&status.run.id));
    assert!(matches!(window(app).view, DelegateView::Loading));
    assert!(opened(app, status).is_empty());
}

fn close(app: &mut App) {
    while app.overlay.is_some() {
        assert!(update(app, key(KeyCode::Esc)).iter().all(is_visit));
    }
}

fn is_visit(cmd: &Cmd) -> bool {
    matches!(cmd, Cmd::RecordVisit(_))
}

fn in_state(mut status: RunStatus, state: RunState) -> RunStatus {
    status.run.state = state;
    status
}

#[test]
fn esc_and_q_go_back_to_the_run_without_a_command() {
    for code in [KeyCode::Esc, KeyCode::Char('q')] {
        // While the executor reads the run.
        let mut app = loaded(110, 30);
        report_of(&mut app, EPIC, &implement_status().run);
        assert!(update(&mut app, key(code)).is_empty());
        assert!(matches!(app.overlay, Some(Overlay::Runs(_))));
        // A late answer does not open the window again.
        assert!(opened(&mut app, implement_status()).is_empty());
        assert!(matches!(app.overlay, Some(Overlay::Runs(_))));
        close(&mut app);

        // In the report.
        open(&mut app, EPIC, implement_status());
        assert!(update(&mut app, key(code)).is_empty());
        let Some(Overlay::Runs(runs)) = &app.overlay else {
            panic!("{:?}", app.overlay);
        };
        assert_eq!(runs.selected.as_deref(), Some("run-0123abcd"));
    }
    // In the goal field of the start window, `q` is a character, and `Esc`
    // closes the window.
    let mut app = loaded(110, 30);
    select(&mut app, EPIC);
    press(&mut app, 'O');
    for _ in 0..2 {
        update(&mut app, key(KeyCode::Tab));
    }
    press(&mut app, 'l');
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
fn without_a_bead_the_key_shows_only_a_run() {
    let mut app = loaded(110, 30);
    press(&mut app, 'g');
    assert!(app.selected_bead().is_none());
    assert!(press(&mut app, 'O').is_empty());
    assert!(app.overlay.is_none());
    assert_eq!(flash(&app), Some((Level::Info, NO_SCOPE)));

    with_team_run(&mut app, &implement_status().run);
    assert!(press(&mut app, 'O').is_empty());
    let Some(Overlay::Runs(runs)) = &app.overlay else {
        panic!("{:?}", app.overlay);
    };
    assert_eq!(runs.selected.as_deref(), Some("run-0123abcd"));
}

#[test]
fn a_run_that_is_not_ended_comes_before_the_form() {
    let mut app = loaded(110, 30);
    open(&mut app, EPIC, implement_status());
    assert!(run_view(&app).is_open());
    // A reload shows the run, also when it is ended.
    assert_eq!(sent(press(&mut app, 'r')), read("run-0123abcd"));
    assert!(run_view(&app).busy);
    assert!(press(&mut app, 'r').is_empty());
    let ended = in_state(implement_status(), RunState::HandedOff);
    opened(&mut app, ended.clone());
    assert!(!run_view(&app).is_open());
    assert!(!run_view(&app).busy);
    close(&mut app);

    // An ended run does not hide the form of a new run.
    with_team_run(&mut app, &ended.run);
    press(&mut app, 'O');
    form(&app);
}

/// The window shows only the run that the operator selected.
#[test]
fn the_report_of_another_run_does_not_show() {
    let mut app = loaded(110, 30);
    report_of(&mut app, EPIC, &implement_status().run);
    let mut other = implement_status();
    other.run.id = "run-0000000b".to_owned();
    opened(&mut app, other);
    assert!(matches!(window(&app).view, DelegateView::Loading));
}

#[test]
fn the_report_scrolls_in_its_lines() {
    let mut app = loaded(110, 30);
    open(&mut app, EPIC, implement_status());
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
            if let Some(run) = run {
                with_team_run(&mut app, &run.run);
                app.flash = None;
            }
            select(&mut app, EPIC);
            press(&mut app, 'O');
            close(&mut app);
            assert_eq!(manual_key(&mut app, code), expected, "{code:?}");
        }
        // A project that turns the delegated runs off.
        let mut app = loaded(110, 30);
        app.project.delegate.enabled = false;
        select(&mut app, EPIC);
        press(&mut app, 'O');
        // Only the reason in the coordinated part of the start window is new.
        let same = |found: (Vec<Cmd>, String, String)| {
            let overlay = found.1.replace("enabled: false", "enabled: true");
            (found.0, overlay, found.2)
        };
        let found = manual_key(&mut app, code);
        assert_eq!(same(found), same(expected), "{code:?}");
    }
}

#[test]
fn the_text_of_a_run_shows_no_hidden_character_and_no_line_of_another_text() {
    let lines = clean_lines("a\u{202e}b\u{2028}Verdict: ready\n  c\u{1b}[31m");
    assert_eq!(lines, ["ab Verdict: ready", "  c [31m"]);
}

/// bdd-qqlz has the recovery of a deliver run.
#[test]
fn the_report_of_a_deliver_run_has_no_repair() {
    let mut app = loaded(110, 30);
    let status = deliver_status(true, |_, _| {});
    open(&mut app, "bdtest-hkd.1", status);
    let report = run_view(&app).lines.clone();
    let refusal = window(&app).refusal.clone().unwrap();
    assert!(refusal.starts_with("Cannot "), "{refusal}");
    for c in ['c', 't', 'w', 's'] {
        app.flash = None;
        assert!(press(&mut app, c).is_empty(), "{c}");
        assert_eq!(flash(&app), Some((Level::Info, refusal.as_str())));
        assert_eq!((&run_view(&app).ask, run_view(&app).busy), (&None, false));
    }
    assert!(update(&mut app, key(KeyCode::Tab)).is_empty());
    assert_eq!(run_view(&app).shown(), report);
    // The report is not a recovery summary, so it makes no visit.
    assert_eq!(visits(&tick(&mut app)), 0);
    assert!(window(&app).recovery_keys().is_empty());
    assert!(!window(&app).has_other_bead());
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

/// The report from the bead `id`, with the comparison `found`.
fn open_recovery(app: &mut App, id: &str, found: Reconciliation) {
    let cmds = report_of(app, id, &found.run);
    assert_eq!(sent(cmds), read(&found.run.id));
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
    window(app).hints().iter().map(|hint| hint.0).collect()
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
    assert_eq!(sent(press(&mut app, 'r')), read("run-0123abcd"));
    delegate(&mut app, compared(reconciliation()));
    assert!(run_view(&app).report);
    assert_eq!(visits(&tick(&mut app)), 0);
    assert_eq!(visits(&update(&mut app, key(KeyCode::Tab))), 0);
    assert_eq!(visits(&tick(&mut app)), 1);

    // An operator who closes the window at once saw the summary.
    close(&mut app);
    open_recovery(&mut app, LOST, reconciliation());
    assert_eq!(visits(&update(&mut app, key(KeyCode::Esc))), 1);
    assert_eq!(visits(&tick(&mut app)), 0);
}

/// The question for a repair of the run on the screen.
fn repair(request: RecoveryRequest) -> DelegateCmd {
    DelegateCmd::PlanRecovery {
        run: "run-0123abcd".to_owned(),
        request,
    }
}

const NEEDS_YOU: &str = "This run needs you. bdm starts nothing by itself.";

#[test]
fn a_recovery_action_acts_on_the_plan_that_its_question_showed() {
    let mut app = loaded(110, 30);
    open_recovery(&mut app, LOST, reconciliation());
    tick(&mut app);
    let keys = ["j k", "r", "tab", "c", "t", "esc"];
    assert_eq!(hint_keys(&app), keys);

    let restart = RecoveryRequest::Restart(LOST.to_owned());
    assert_eq!(sent(press(&mut app, 't')), repair(restart.clone()));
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
    assert_eq!(sent(delegate(&mut app, failed)), read("run-0123abcd"));
    assert_eq!(flash(&app), Some((Level::Error, "the state changed")));
    assert!(run_view(&app).busy);
    delegate(&mut app, compared(healthy_reconciliation()));
    assert!(!run_view(&app).busy);
    assert_eq!(
        run_view(&app).shown()[2],
        "The run needs nothing from you now."
    );
    // A healthy run offers no recovery action.
    assert_eq!(hint_keys(&app), ["j k", "r", "tab", "esc"]);
}

#[test]
fn each_recovery_key_reads_the_state_before_its_question() {
    let mut app = loaded(110, 30);
    let bead = || LOST.to_owned();
    let mut found = reconciliation();
    found.beads[2].actions = vec![Action::Adopt, Action::Settle];
    open_recovery(&mut app, LOST, found);
    tick(&mut app);
    let keys = ["j k", "r", "tab", "c", "w", "s", "esc"];
    assert_eq!(hint_keys(&app), keys);
    for (c, request) in [
        ('c', RecoveryRequest::ReplaceCoordinator),
        ('t', RecoveryRequest::Restart(bead())),
        ('w', RecoveryRequest::Adopt(bead())),
        ('s', RecoveryRequest::Settle(bead())),
    ] {
        assert_eq!(sent(press(&mut app, c)), repair(request));
        // A refusal shows its reason and keeps the summary.
        let refused = DelegateMsg::ReadFailed("not possible".to_owned());
        assert!(delegate(&mut app, refused).is_empty());
        assert_eq!(flash(&app), Some((Level::Error, "not possible")));
        assert_eq!(run_view(&app).ask, None);
        assert!(!run_view(&app).busy);
    }

    // `[` and `]` go to the other beads with a repair, in a circle.
    close(&mut app);
    let mut found = reconciliation();
    found.beads[0].actions = vec![Action::Settle];
    open_recovery(&mut app, LOST, found);
    tick(&mut app);
    assert!(window(&app).has_other_bead());
    assert!(hint_keys(&app).contains(&"[ ]"));
    press(&mut app, ']');
    let settle = RecoveryRequest::Settle("bdtest-hkd.1".to_owned());
    assert_eq!(sent(press(&mut app, 's')), repair(settle));
    delegate(&mut app, DelegateMsg::ReadFailed(String::new()));
    press(&mut app, '[');
    assert_eq!(window(&app).bead.as_deref(), Some(LOST));

    // From the epic, the first bead with a repair shows. Without one, only
    // the coordinator key works.
    close(&mut app);
    open_recovery(&mut app, EPIC, reconciliation());
    assert_eq!(window(&app).bead.as_deref(), Some(LOST));
    close(&mut app);
    let mut found = reconciliation();
    for bead in &mut found.beads {
        bead.actions.clear();
    }
    open_recovery(&mut app, EPIC, found);
    tick(&mut app);
    for c in ['t', 'w', 's'] {
        assert!(press(&mut app, c).is_empty(), "{c}");
        assert_eq!(flash(&app), Some((Level::Info, NO_BEAD)));
    }
    let replace = repair(RecoveryRequest::ReplaceCoordinator);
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
    close(&mut app);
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
    let own = request(&report_of(&mut app, EPIC, &reconciliation().run));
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
        with_team_run(&mut app, &found.run);
        select(&mut app, LOST);
        // No `y` and no `Enter`: each action stops at its question.
        for c in "ctwspamHnjkgGrx[]".chars() {
            all.extend(press(&mut app, 'O'));
            all.extend(press(&mut app, 'c'));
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
                | Cmd::Start(_)
                | Cmd::Delegate(_, DelegateCmd::Recover { .. })
                | Cmd::Runs(_)
        );
        assert!(!starts, "{cmd:?}");
    }
    let plans = all
        .iter()
        .filter(|cmd| matches!(cmd, Cmd::Delegate(_, DelegateCmd::PlanRecovery { .. })));
    assert_eq!(plans.count(), 8, "each recovery key asks for its plan");
}

#[test]
fn a_project_without_a_run_keeps_its_startup_commands() {
    let (off, expected) = start_tui(false);
    let (on, cmds) = start_tui(true);
    assert_eq!(cmds, expected);
    assert_eq!((on.flash, off.flash), (None, None));
}

#[test]
fn the_notice_names_the_key_and_opens_nothing() {
    // The fixture of the app has no session of this coordinator.
    let run = implement_status().run;
    let mut app = loaded(110, 30);
    with_team_run(&mut app, &run);
    let text = "Press O: the delegated run run-0123abcd needs you.";
    assert_eq!(flash(&app), Some((Level::Warn, text)));
    assert!(app.overlay.is_none());
    // It shows one time.
    app.flash = None;
    with_team_run(&mut app, &run);
    assert_eq!(app.flash, None);

    // An ended run, and a project that turns the delegated runs off.
    let mut app = loaded(110, 30);
    let ended = in_state(implement_status(), RunState::HandedOff);
    with_team_run(&mut app, &ended.run);
    assert_eq!(app.flash, None);
    let mut app = loaded(110, 30);
    app.project.delegate.enabled = false;
    with_team_run(&mut app, &run);
    assert_eq!(app.flash, None);
}

use beadmux_core::delegate::{Action, RunState, RunStatus};
use chrono::TimeDelta;
use crossterm::event::KeyCode;

use super::*;
use crate::delegate::fixtures::{
    deliver_status, healthy_reconciliation, implement_status, plan_status, reconciliation,
    recovery_plan,
};
use crate::tui::app::{CoordinatedForm, Msg, update};
use crate::tui::testutil::{beads, init, key, loaded, press, select, sessions};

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

/// The id of the run on the screen.
fn shown(app: &App) -> String {
    run_view(app).status.run.id.clone()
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
    let msg = DelegateMsg::Opened {
        run: run.map(data),
        claimant: "Operator".to_owned(),
        deliver: None,
    };
    delegate(app, msg)
}

/// A command of the window did its work.
fn done(app: &mut App, text: &str, run: Option<RunStatus>) -> Vec<Cmd> {
    let msg = DelegateMsg::Done {
        text: text.to_owned(),
        run: run.map(data),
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
fn without_a_bead_the_window_shows_only_a_run() {
    let mut app = loaded(110, 30);
    press(&mut app, 'g');
    assert!(app.selected_bead().is_none());
    assert_eq!(sent(press(&mut app, 'O')), DelegateCmd::Open);
    assert!(!window(&app).has_scope);
    assert!(opened(&mut app, None).is_empty());
    assert!(app.overlay.is_none());
    assert_eq!(flash(&app), Some((Level::Info, NO_SCOPE)));

    // An ended run shows, because the window has no form.
    press(&mut app, 'O');
    let ended = in_state(implement_status(), RunState::HandedOff);
    opened(&mut app, Some(ended));
    assert!(!run_view(&app).is_open());
    let keys: Vec<&str> = window(&app).hints().iter().map(|hint| hint.0).collect();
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
    form(&app);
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
    assert_eq!(sent(press(&mut app, 'n')), DelegateCmd::Open);
    form(&app);
}

#[test]
fn the_run_view_pauses_takes_over_and_ends_the_run() {
    let mut app = loaded(110, 30);
    open(&mut app, "bdtest-hkd.2", Some(implement_status()));
    let keys = |app: &App| -> Vec<&'static str> {
        window(app).hints().iter().map(|hint| hint.0).collect()
    };
    assert_eq!(keys(&app), ["j k", "r", "p", "m", "H", "esc"]);

    // `p` pauses. A second key waits for the result.
    assert_eq!(sent(press(&mut app, 'p')), DelegateCmd::Pause(shown(&app)));
    assert!(run_view(&app).busy);
    for c in ['p', 'H', 'm', 'a'] {
        assert!(press(&mut app, c).is_empty(), "{c}");
        assert_eq!(run_view(&app).ask, None, "{c}");
    }
    let paused = in_state(implement_status(), RunState::Paused);
    done(&mut app, "The run is paused.", Some(paused));
    assert_eq!(flash(&app), Some((Level::Info, "The run is paused.")));
    assert!(window(&app).hints().contains(&("p", "continue the run")));
    assert_eq!(sent(press(&mut app, 'p')), DelegateCmd::Resume(shown(&app)));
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
    let takeover = DelegateCmd::Takeover {
        run: shown(&app),
        bead,
    };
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
    assert_eq!(
        sent(press(&mut app, 'y')),
        DelegateCmd::Handoff(shown(&app))
    );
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
    let keys: Vec<&str> = window(&app).hints().iter().map(|hint| hint.0).collect();
    assert_eq!(keys, ["j k", "r", "p", "a", "H", "esc"]);
    assert_eq!(
        sent(press(&mut app, 'a')),
        DelegateCmd::Preview(shown(&app))
    );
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
    let apply = DelegateCmd::Apply {
        run: shown(&app),
        text,
    };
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
fn the_view_of_a_deliver_run_rejects_only_after_a_question() {
    let mut app = loaded(110, 30);
    let status = || deliver_status(true, |_, _| {});
    open(&mut app, "bdtest-hkd.1", Some(status()));
    let keys = |app: &App| -> Vec<&'static str> {
        let hints = window(app).hints();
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
                | Cmd::Start(_)
                | Cmd::Delegate(_, DelegateCmd::Recover { .. } | DelegateCmd::Resume(_))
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

use beadmux_core::delegate::RunStatus;
use crossterm::event::KeyCode;
use insta::assert_snapshot;
use ratatui::Terminal;
use ratatui::backend::TestBackend;

use crate::delegate::fixtures::{implement_status, plan_status};
use crate::tui::app::{App, DelegateMsg, Msg, update};
use crate::tui::testutil::{key, loaded, press, select, type_text};
use crate::tui::view::render;

fn draw(app: &App) -> String {
    let backend = TestBackend::new(app.screen.width, app.screen.height);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| render(app, frame)).unwrap();
    terminal.backend().to_string()
}

/// `O` on the bead `id`, then the answer of the executor: `run`.
fn open(app: &mut App, id: &str, run: Option<RunStatus>) {
    select(app, id);
    press(app, 'O');
    let msg = DelegateMsg::Opened {
        run: run.map(Box::new),
        claimant: "Operator".to_owned(),
    };
    update(app, Msg::Delegate(msg));
}

#[test]
fn the_window_while_the_executor_reads_the_runs() {
    let mut app = loaded(110, 24);
    select(&mut app, "bdtest-hkd");
    press(&mut app, 'O');
    assert_snapshot!(draw(&app));
}

#[test]
fn the_start_form_of_a_plan_run() {
    let mut app = loaded(110, 24);
    open(&mut app, "bdtest-hkd", None);
    assert_snapshot!(draw(&app));
}

#[test]
fn the_start_form_of_an_implement_run_with_a_goal() {
    let mut app = loaded(110, 24);
    open(&mut app, "bdtest-hkd", None);
    press(&mut app, 'l');
    update(&mut app, key(KeyCode::Tab));
    type_text(&mut app, "Make the login quick.");
    assert_snapshot!("implement_form", draw(&app));
    // The start is in progress.
    update(&mut app, key(KeyCode::Enter));
    assert_snapshot!("implement_form_starting", draw(&app));
}

#[test]
fn a_run_with_independent_held_and_verified_beads() {
    let mut app = loaded(120, 44);
    open(&mut app, "bdtest-hkd.2", Some(implement_status()));
    assert_snapshot!("implement_run", draw(&app));
    // The question before the end of the run.
    press(&mut app, 'H');
    assert_snapshot!("implement_run_handoff_question", draw(&app));
}

#[test]
fn a_long_report_shows_the_number_of_hidden_lines() {
    let mut app = loaded(110, 20);
    open(&mut app, "bdtest-hkd.2", Some(implement_status()));
    press(&mut app, 'j');
    press(&mut app, 'j');
    assert_snapshot!(draw(&app));
}

#[test]
fn a_plan_run_with_the_accept_question() {
    let mut app = loaded(110, 24);
    open(&mut app, "bdtest-hkd", Some(plan_status()));
    assert_snapshot!("plan_run", draw(&app));
    press(&mut app, 'a');
    let preview = DelegateMsg::Preview {
        text: "[[bead]]\n".to_owned(),
        summary: "Beads: 2 (2 to make)\n  parser [make] P2 task: Parse the list\n      parent: bdtest-hkd\n  docs [make] P2 chore: Document the list\n      parent: bdtest-hkd\n      after: parser\nQuestions: 1\n  1. Which format?\n".to_owned(),
    };
    update(&mut app, Msg::Delegate(preview));
    assert_snapshot!("plan_run_accept_question", draw(&app));
}

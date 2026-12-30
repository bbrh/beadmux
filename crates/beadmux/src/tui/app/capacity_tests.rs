//! Tests of the Capacity window (`%`).

use beadmux_core::capacity::Reason;
use chrono::TimeDelta;
use crossterm::event::KeyCode;
use insta::assert_snapshot;
use ratatui::Terminal;
use ratatui::backend::TestBackend;

use super::*;
use crate::capacity::tests::{empty, full, report};
use crate::capacity::view;
use crate::tui::testutil::{ctrl, key, loaded, press};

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

/// The words on the screen, without the borders and the line breaks.
fn words(screen: &str) -> String {
    let clean = screen.replace(['│', '"'], " ");
    clean.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn open(width: u16, height: u16, report: Report) -> App {
    let mut app = loaded(width, height);
    press(&mut app, '%');
    update(&mut app, Msg::Capacity(Box::new(report)));
    app
}

fn loads(cmds: &[Cmd]) -> (bool, bool) {
    let has = |cmd| cmds.contains(&cmd);
    (has(Cmd::ReadCapacity), has(Cmd::RefreshCapacity))
}

fn tick(app: &mut App, seconds: i64) -> (bool, bool) {
    let now = app.clock + TimeDelta::seconds(seconds);
    loads(&update(app, Msg::Tick(now)))
}

#[test]
fn the_window_shows_the_text_of_the_command() {
    // Wide and high: only the right side of the screen is cut by no line.
    for report in [full(), empty()] {
        let app = open(120, 60, report.clone());
        let shown = words(&draw(&app));
        for line in view(&report) {
            assert!(shown.contains(&words(&line.text)), "{}: {shown}", line.text);
        }
    }
    assert_snapshot!(draw(&open(120, 34, full())));
}

#[test]
fn a_narrow_window_wraps_the_text_and_scrolls_to_its_end() {
    let mut app = open(40, 16, full());
    let first = draw(&app);
    assert_snapshot!(first);
    let mut seen = first.clone();
    for _ in 0..100 {
        press(&mut app, 'j');
        seen.push_str(&draw(&app));
    }
    let end = draw(&app);
    assert!(end.contains("limits.") && end.contains("↑"), "{end}");
    let seen = words(&seen);
    for part in ["RESET", "STALE", "LIMIT REACHED", "this project: 3"] {
        assert!(seen.contains(part), "{part}");
    }
    // A shorter report keeps the text on the screen.
    update(&mut app, Msg::Capacity(Box::new(empty())));
    assert!(draw(&app).contains("limits."));
    press(&mut app, 'g');
    assert!(draw(&app).contains("Sampled at"));
    update(&mut app, ctrl('d'));
    assert!(!draw(&app).contains("Sampled at"));
    // The smallest screen.
    draw(&open(24, 8, full()));
}

#[test]
fn the_loads_run_only_while_the_window_is_open() {
    let mut app = loaded(120, 30);
    assert_eq!(tick(&mut app, 1_000), (false, false));
    assert_eq!(loads(&press(&mut app, '%')), (true, true));
    let screen = draw(&app);
    assert!(screen.contains("Reading the usage limits…"), "{screen}");
    // The stored values show while Codex has the question.
    update(&mut app, Msg::Capacity(Box::new(full())));
    let screen = draw(&app);
    assert!(screen.contains("asking Codex…") && screen.contains("RESET"));
    assert_eq!(tick(&mut app, 4), (false, false));
    assert_eq!(tick(&mut app, 1), (true, false));
    // A read that runs does not start again.
    assert_eq!(tick(&mut app, 50), (false, false));
    update(&mut app, Msg::Capacity(Box::new(full())));
    // The answer gives a read at once.
    let cmds = update(&mut app, Msg::CapacityRefreshed);
    assert_eq!(loads(&cmds), (true, false));
    assert!(!draw(&app).contains("asking Codex"));
    assert_eq!(tick(&mut app, 59), (false, false));
    assert_eq!(tick(&mut app, 1), (false, true));
    for close in [KeyCode::Esc, KeyCode::Char('q'), KeyCode::Char('%')] {
        if app.overlay.is_none() {
            press(&mut app, '%');
        }
        update(&mut app, key(close));
        assert!(app.overlay.is_none());
        update(&mut app, Msg::Capacity(Box::new(full())));
        assert_eq!(
            loads(&update(&mut app, Msg::CapacityRefreshed)),
            (false, false)
        );
        assert_eq!(tick(&mut app, 1_000), (false, false));
    }
}

#[test]
fn the_window_shows_the_reason_without_tmux() {
    let app = open(120, 40, report("", "", Err(Reason::NoTmux)));
    let screen = words(&draw(&app));
    assert!(screen.contains("not known: tmux does not work"), "{screen}");
    assert!(screen.contains("no values: no agent gave its limits yet (never read)"));
}

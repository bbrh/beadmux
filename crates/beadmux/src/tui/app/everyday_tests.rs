//! The everyday experience: the tree, the agent pane, Start and Runs. The
//! hints and the help lead with the next action, and the secondary views stay
//! one key or one search away.

use std::sync::Arc;

use beadmux_core::AgentStatus;
use beadmux_core::delegate::SessionIdentity;
use beadmux_core::queue::{Adder, QueueEntry, QueueRecord};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use insta::assert_snapshot;
use ratatui::Terminal;
use ratatui::backend::TestBackend;

use super::*;
use crate::tui::history::Setting;
use crate::tui::keymap::{EVERYDAY, MORE, OLD_NAMES};
use crate::tui::testutil::{
    clock, ctrl, extra_session, init, key, loaded, machine, press, press_start, select, type_text,
    with_queue,
};

const BEAD: &str = "bdtest-k2m.1";

/// The most keys of the first line and of the first help. Before the common
/// run model, they had 13 and 106.
const HINTS: usize = 9;
const HELP_ROWS: usize = 18;

fn draw(app: &App) -> String {
    let area = app.screen;
    let mut terminal = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
    let draw = |f: &mut ratatui::Frame<'_>| {
        view::draw(app, f.area(), f.buffer_mut());
    };
    terminal.draw(draw).unwrap();
    terminal.backend().to_string()
}

fn status_line(app: &App) -> String {
    let screen = draw(app);
    screen.lines().rev().nth(1).unwrap_or_default().to_owned()
}

/// The name of the open window.
fn window(app: &App) -> String {
    let text = format!("{:?}", app.overlay.as_ref());
    let name = text.trim_start_matches("Some(");
    let end = name.find(|c: char| !c.is_alphanumeric());
    name[..end.unwrap_or(name.len())].to_owned()
}

fn fresh(width: u16, height: u16) -> App {
    let mut app = App::new(init(width, height));
    app.set_machine(machine());
    update(&mut app, Msg::BeadsLoaded(Ok(Vec::new())));
    update(&mut app, Msg::Sessions(Arc::new(Vec::new())));
    app
}

/// A project with work that runs, waits and asks for an approval.
fn active(width: u16, height: u16) -> App {
    let mut app = loaded(width, height);
    with_queue(
        &mut app,
        QueueRecord {
            entries: vec![asked()],
            ..QueueRecord::default()
        },
    );
    app
}

/// An entry that an agent added, so it waits for the approval.
fn asked() -> QueueEntry {
    QueueEntry {
        bead: BEAD.to_owned(),
        agent: None,
        added_by: Adder::Session(SessionIdentity::unknown("bdm-root-demo")),
        added_at: clock(),
        approved_at: None,
        confirmed: None,
        start: None,
        paused: false,
        workflow: None,
    }
}

/// The first key of a row of the help, as the operator presses it.
fn message(key: &str) -> Msg {
    let first = key.split(' ').next().unwrap();
    let chars: Vec<char> = first.chars().collect();
    let code = |c: char| match c {
        '⏎' => KeyCode::Enter,
        c => KeyCode::Char(c),
    };
    match chars.as_slice() {
        ['^', c] => ctrl(*c),
        ['⌥', c, ..] if c.is_ascii_digit() => {
            Msg::Key(KeyEvent::new(KeyCode::Char(*c), KeyModifiers::ALT))
        }
        [c] => self::key(code(*c)),
        _ => match first {
            "tab" => self::key(KeyCode::Tab),
            "space" => press_space(),
            _ => self::key(KeyCode::Esc),
        },
    }
}

fn press_space() -> Msg {
    key(KeyCode::Char(' '))
}

/// Commands that start work, or that change work, beads or agents.
fn changes(cmd: &Cmd) -> bool {
    match cmd {
        Cmd::StartAgent { .. }
        | Cmd::StartAgents { .. }
        | Cmd::StartReview { .. }
        | Cmd::StartProject { .. }
        | Cmd::ResumeAgent { .. }
        | Cmd::StopAgent(_)
        | Cmd::RemoveWorktree { .. }
        | Cmd::ForgetSession(_)
        | Cmd::UnlockSession { .. }
        | Cmd::ApproveRootPull(_)
        | Cmd::RefuseRootPull(_)
        | Cmd::Bead(_)
        | Cmd::CreateBead(_) => true,
        Cmd::Course(request) => !matches!(request, crate::tui::course::Request::Load),
        Cmd::Queue(_) | Cmd::Runs(_) | Cmd::Start(_) => true,
        _ => false,
    }
}

#[test]
fn a_fresh_project_leads_to_the_first_work() {
    for (width, height) in [(110, 24), (60, 16)] {
        let mut app = fresh(width, height);
        assert_snapshot!(format!("fresh_{width}"), draw(&app));
        press(&mut app, '?');
        assert_snapshot!(format!("fresh_help_{width}"), draw(&app));
        update(&mut app, key(KeyCode::Esc));
        // The hints do what they say.
        press(&mut app, '+');
        assert!(app.overlay.is_some());
        update(&mut app, key(KeyCode::Esc));
        let cmds = press(&mut app, 'P');
        let starts = cmds.iter().any(|c| matches!(c, Cmd::StartProject { .. }));
        assert!(starts || app.overlay.is_some(), "{cmds:?}");
    }
}

#[test]
fn an_active_project_leads_with_what_needs_the_operator() {
    for (width, height) in [(110, 24), (60, 16)] {
        let mut app = active(width, height);
        select(&mut app, BEAD);
        assert_snapshot!(format!("active_{width}"), draw(&app));
        press(&mut app, '?');
        assert_snapshot!(format!("active_help_{width}"), draw(&app));
        update(&mut app, key(KeyCode::Esc));
        press(&mut app, 'i');
        assert_snapshot!(format!("active_attention_{width}"), draw(&app));
    }
}

#[test]
fn the_first_line_and_the_first_help_have_fewer_entries() {
    let rows = |groups: &[keymap::HelpGroup]| groups.iter().map(|(_, r)| r.len()).sum::<usize>();
    assert_eq!(rows(EVERYDAY), HELP_ROWS);
    assert!(rows(MORE) > 80, "the other keys stay in the help");

    let app = active(200, 40);
    let every_row = |mut app: App| {
        for _ in 0..30 {
            // Two spaces are between two hints, and more before the right side.
            let line = status_line(&app);
            let hints = line.trim_matches(['"', '│', ' ']).split("   ").next();
            let count = hints.unwrap().split("  ").count();
            assert!(count <= HINTS, "{count}: {line}");
            for old in ["V workflow", "S next ready", "w no worktree", "O ", "Q "] {
                assert!(!line.contains(old), "{old}: {line}");
            }
            press(&mut app, 'j');
        }
    };
    every_row(app);
    every_row(fresh(200, 40));
}

#[test]
fn the_everyday_keys_start_follow_and_finish_work() {
    let mut app = loaded(120, 30);
    select(&mut app, BEAD);
    assert!(status_line(&app).contains("t start"));
    let cmds = press_start(&mut app);
    let is_start = |c: &Cmd| matches!(c, Cmd::StartAgent { bead, .. } if bead.as_str() == BEAD);
    assert!(cmds.iter().any(is_start), "{cmds:?}");

    // The agent runs: its pane has the next keys, and `W` has the controls.
    let running = extra_session(BEAD, AgentStatus::Running, 2);
    let name = running.session.name.clone();
    update(&mut app, Msg::Sessions(Arc::new(vec![running])));
    app.flash = None;
    for hint in ["⏎ focus", "W runs", "x stop"] {
        assert!(status_line(&app).contains(hint), "{hint}");
    }
    update(&mut app, key(KeyCode::Enter));
    assert_eq!(app.focus.as_ref().map(|f| &f.name), Some(&name));
    update(&mut app, ctrl('q'));
    press(&mut app, 'W');
    assert_eq!(window(&app), "Runs");
    update(&mut app, key(KeyCode::Esc));

    // The agent ended: publish, remove and close.
    let ended = extra_session(BEAD, AgentStatus::Exited { code: Some(0) }, 2);
    update(&mut app, Msg::Sessions(Arc::new(vec![ended])));
    app.flash = None;
    let line = status_line(&app);
    for hint in ["r resume", "W runs", "C close"] {
        assert!(line.contains(hint), "{hint}: {line}");
    }
    press(&mut app, 'D');
    assert!(app.overlay.is_some(), "a question comes before the removal");
    update(&mut app, key(KeyCode::Esc));
    press(&mut app, 'C');
    assert!(app.overlay.is_some());
}

#[test]
fn a_secondary_view_opens_directly_and_starts_and_enables_nothing() {
    let views = [
        ('Q', "Runs"),
        ('i', "Runs"),
        ('W', "Runs"),
        ('V', "Course"),
        ('%', "Capacity"),
    ];
    for (c, expected) in views {
        let mut app = active(120, 30);
        select(&mut app, BEAD);
        let cmds = press(&mut app, c);
        assert_eq!(window(&app), expected, "{c}");
        assert!(!cmds.iter().any(changes), "{c}: {cmds:?}");
    }

    // A project without the delegated runs keeps them off.
    let mut app = active(120, 30);
    app.project.delegate.enabled = false;
    let cmds = press(&mut app, 'O');
    assert!(app.overlay.is_none() && !app.project.delegate.enabled);
    assert!(!cmds.iter().any(changes), "{cmds:?}");

    // The history stays off, and its window reads no conversation.
    let mut app = active(120, 30);
    app.set_history(Setting {
        enabled: false,
        config_file: "/config.toml".into(),
    });
    let cmds = press(&mut app, 'B');
    let reads = |c: &Cmd| matches!(c, Cmd::History(_)) || changes(c);
    assert!(!cmds.iter().any(reads), "{cmds:?}");
    assert!(draw(&app).contains("/config.toml"), "{}", draw(&app));
}

#[test]
fn no_everyday_key_and_no_secondary_view_changes_work_at_once() {
    for (group, rows) in EVERYDAY.iter().chain(MORE.iter().take(1)) {
        for (key, action, _) in *rows {
            let mut app = active(120, 30);
            select(&mut app, BEAD);
            let cmds = update(&mut app, message(key));
            assert!(
                !cmds.iter().any(changes),
                "{group} {key} {action}: {cmds:?}"
            );
        }
    }
}

#[test]
fn a_search_finds_each_key_and_each_old_name() {
    let app = active(120, 30);
    for (group, rows) in EVERYDAY.iter().chain(MORE) {
        for (key, action, _) in *rows {
            // One letter finds only a key.
            let words = action.split(' ').filter(|word| word.chars().count() > 1);
            let query: Vec<&str> = words.collect();
            let found = help::build(&app, &query.join(" "), false);
            assert!(found.matches >= Some(1), "{group} {key} {action}");
        }
    }
    for (old, _) in OLD_NAMES {
        let found = help::build(&app, old, false);
        assert!(found.matches >= Some(1), "{old}");
    }
    let found = help::build(&app, "voyage", false);
    let runs = found.lines.iter().find(|l| l.to_string().starts_with('W'));
    let key = &runs.unwrap().spans[0];
    assert_eq!(key.style.fg, Some(theme::ACCENT), "the row of W matches");
}

#[test]
fn tab_shows_all_keys_and_a_search_needs_no_tab() {
    let mut app = active(110, 150);
    press(&mut app, '?');
    assert!(!draw(&app).contains("Secondary views"));
    update(&mut app, key(KeyCode::Tab));
    assert!(draw(&app).contains("Secondary views"));
    update(&mut app, key(KeyCode::Tab));
    assert!(!draw(&app).contains("Secondary views"));
    type_text(&mut app, "capacity");
    assert!(draw(&app).contains("Secondary views"));
}

#[test]
fn the_keys_of_a_window_come_before_the_number_of_the_runs_that_wait() {
    let mut app = active(110, 24);
    assert!(status_line(&app).contains("i 2 need you"));
    app.overlay = Some(Overlay::ConfirmQuit);
    assert!(status_line(&app).contains("i 2 need you"));
    press(&mut app, 'n');
    press(&mut app, 'W');
    update(&mut app, Msg::Resize(72, 24));
    let line = status_line(&app);
    assert!(
        line.contains("esc close") && !line.contains("i 2"),
        "{line}"
    );
}

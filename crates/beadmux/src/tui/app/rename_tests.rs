//! The rename dialog (`E`) of an agent session or a terminal.

use std::sync::Arc;

use beadmux_core::AgentStatus;
use crossterm::event::KeyCode;

use super::*;
use crate::tui::testutil::{self, ctrl, key, loaded, press, select, session, type_text};

const STORE: &str = "bdm-bdtest-hkd_2";
const NODE: &str = "bdmsh-bdm-bdtest-hkd_2-1a2b3c4d";

fn flash_text(app: &App) -> &str {
    app.flash.as_ref().map_or("", |f| f.text.as_str())
}

fn dialog(app: &App) -> Option<&RenameDialog> {
    match &app.overlay {
        Some(Overlay::Rename(dialog)) => Some(dialog),
        _ => None,
    }
}

fn renames(cmds: &[Cmd]) -> Vec<(RenameTarget, Option<String>)> {
    cmds.iter()
        .filter_map(|cmd| match cmd {
            Cmd::Rename { target, name } => Some((target.clone(), name.clone())),
            _ => None,
        })
        .collect()
}

fn session_target() -> RenameTarget {
    RenameTarget::Session(STORE.to_owned())
}

/// The app of [`loaded`] where the agent on `bdtest-hkd.2` has the pane
/// title `Task` and the custom name `name`.
fn named(name: Option<&str>) -> App {
    let mut app = loaded(120, 30);
    let mut view = session("bdtest-hkd.2", AgentStatus::Running);
    view.pane_title = Some("Task".to_owned());
    view.session.custom_name = name.map(str::to_owned);
    let list = vec![view, session("bdtest-hkd.1", AgentStatus::Waiting)];
    update(&mut app, Msg::Sessions(Arc::new(list)));
    select(&mut app, "bdtest-hkd.2");
    app
}

#[test]
fn enter_gives_the_agent_of_the_row_the_typed_name() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.2");
    press(&mut app, 'E');
    let open = dialog(&app).expect("the rename dialog");
    assert_eq!(open.target, session_target());
    assert_eq!(open.input.value(), "");
    assert_eq!(open.current, None);
    // Without a pane title, the default label is the agent and the start
    // time.
    assert_eq!(open.default, "claude · started 10:00");
    // The keys of the tree go to the field.
    type_text(&mut app, " Web server ");
    let cmds = update(&mut app, key(KeyCode::Enter));
    assert!(app.overlay.is_none());
    assert_eq!(
        renames(&cmds),
        [(session_target(), Some("Web server".to_owned()))]
    );
    assert_eq!(
        flash_text(&app),
        "Renaming the agent bdm-bdtest-hkd_2 to Web server…"
    );
}

#[test]
fn the_dialog_starts_with_the_custom_name_and_ctrl_r_resets_it() {
    let mut app = named(Some("Old"));
    press(&mut app, 'E');
    let open = dialog(&app).expect("the rename dialog");
    assert_eq!(open.input.value(), "Old");
    assert_eq!(open.current.as_deref(), Some("Old"));
    assert_eq!(open.default, "Task");
    let cmds = update(&mut app, ctrl('r'));
    assert!(app.overlay.is_none());
    assert_eq!(renames(&cmds), [(session_target(), None)]);
    assert_eq!(
        flash_text(&app),
        "Resetting the name of the agent bdm-bdtest-hkd_2…"
    );

    // An empty name also resets the name.
    press(&mut app, 'E');
    for _ in 0..3 {
        update(&mut app, key(KeyCode::Backspace));
    }
    let cmds = update(&mut app, key(KeyCode::Enter));
    assert_eq!(renames(&cmds), [(session_target(), None)]);
}

#[test]
fn a_name_without_a_change_and_esc_send_nothing() {
    let mut app = named(Some("Old"));
    press(&mut app, 'E');
    let cmds = update(&mut app, key(KeyCode::Enter));
    assert!(app.overlay.is_none());
    assert!(renames(&cmds).is_empty());
    press(&mut app, 'E');
    type_text(&mut app, " new");
    let cmds = update(&mut app, key(KeyCode::Esc));
    assert!(app.overlay.is_none());
    assert!(renames(&cmds).is_empty());

    // A reset of the default label changes nothing.
    let mut app = named(None);
    press(&mut app, 'E');
    assert_eq!(dialog(&app).map(|d| d.input.value()), Some(""));
    let cmds = update(&mut app, ctrl('r'));
    assert!(renames(&cmds).is_empty());
}

#[test]
fn e_on_a_terminal_row_renames_the_terminal() {
    let mut app = loaded(120, 30);
    update(&mut app, Msg::Terminals(testutil::terminals()));
    select(&mut app, "bdtest-hkd.2");
    press(&mut app, 'j');
    press(&mut app, 'j');
    assert_eq!(app.selected_terminal().map(|t| t.name.as_str()), Some(NODE));
    press(&mut app, 'E');
    let target = RenameTarget::Terminal(NODE.to_owned());
    let open = dialog(&app).expect("the rename dialog");
    assert_eq!((&open.target, open.default.as_str()), (&target, "node"));
    update(&mut app, Msg::Paste("Dev\nserver".to_owned()));
    assert_eq!(dialog(&app).map(|d| d.input.value()), Some("Dev server"));
    let cmds = update(&mut app, key(KeyCode::Enter));
    assert_eq!(renames(&cmds), [(target, Some("Dev server".to_owned()))]);
}

#[test]
fn e_without_an_agent_or_a_terminal_or_tmux_shows_a_message() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.3");
    assert!(app.selected_session().is_none());
    press(&mut app, 'E');
    assert!(app.overlay.is_none());
    assert_eq!(
        flash_text(&app),
        "Select an agent or a terminal to rename it."
    );

    let mut app = loaded(120, 30);
    app.tmux = Err("tmux is missing".to_owned());
    select(&mut app, "bdtest-hkd.2");
    press(&mut app, 'E');
    assert!(app.overlay.is_none());
}

#[test]
fn the_messages_of_the_executor_name_the_target() {
    let target = RenameTarget::Terminal(NODE.to_owned());
    assert_eq!(
        target.done_text(true),
        format!("Renamed the terminal {NODE}.")
    );
    assert_eq!(
        session_target().done_text(false),
        "The agent bdm-bdtest-hkd_2 shows its default name again."
    );
}

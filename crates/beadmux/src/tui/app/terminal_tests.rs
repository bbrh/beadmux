//! The terminal rows and the terminal menu (ARCHITECTURE 8.14).

use beadmux_beads::BeadId;
use beadmux_core::AgentStatus;
use beadmux_core::config::PanelView;
use beadmux_core::terminal::WindowMode;
use crossterm::event::KeyCode;

use super::*;
use crate::tui::input::AgentInput;
use crate::tui::testutil::{self, beads, ctrl, key, loaded, press, select, session, sessions};

const NODE: &str = "bdmsh-bdm-bdtest-hkd_2-1a2b3c4d";
const ZSH: &str = "bdmsh-bdm-bdtest-hkd_2-1a2b3c4d-2";
const ROOT: &str = "bdmsh-demo-5e6f7a8b";
const GONE: &str = "bdmsh-gone-9c0d1e2f";

fn flash_text(app: &App) -> &str {
    app.flash.as_ref().map_or("", |f| f.text.as_str())
}

fn selected(app: &App) -> &str {
    app.selected_id().map_or("", BeadId::as_str)
}

fn terminal(app: &App) -> Option<&str> {
    app.selected_terminal().map(|t| t.name.as_str())
}

/// The session name of the selected session row, else of the selected
/// terminal row.
fn sub_row(app: &App) -> Option<&str> {
    match app.selected_session_row() {
        Some(view) => Some(view.session.name.as_str()),
        None => terminal(app),
    }
}

/// Selects the first terminal row of `bdtest-hkd.2`. The session row of
/// its agent is above it.
fn select_node(app: &mut App) {
    select(app, "bdtest-hkd.2");
    press(app, 'j');
    press(app, 'j');
    assert_eq!(terminal(app), Some(NODE));
}

fn names(list: &[&TerminalView]) -> Vec<String> {
    list.iter().map(|t| t.name.clone()).collect()
}

/// The app of [`loaded`] with the terminals of [`testutil::terminals`].
fn with_terminals() -> App {
    let mut app = loaded(120, 30);
    update(&mut app, Msg::Terminals(testutil::terminals()));
    app
}

fn terminal_menu_index(app: &App) -> Option<usize> {
    match &app.overlay {
        Some(Overlay::TerminalMenu { index, .. }) => Some(*index),
        _ => None,
    }
}

fn terminal_dirs_msg() -> Msg {
    Msg::TerminalDirs {
        dirs: testutil::terminal_dirs(),
        error: None,
    }
}

#[test]
fn a_terminal_row_belongs_to_its_bead_or_to_the_project_section() {
    let app = with_terminals();
    let bead = BeadId::from("bdtest-hkd.2");
    assert_eq!(names(&app.terminals_of(&bead)), [NODE, ZSH]);
    // A terminal of a bead that the tree does not have shows in the project
    // section.
    assert_eq!(names(&app.terminals_of(&PROJECT_ID)), [ROOT, GONE]);
    assert!(app.terminals_of(&BeadId::from("bdtest-hkd.1")).is_empty());
    let rows = app.rows();
    let lines = hit::tree_lines(&app, &rows);
    let index = rows.iter().position(|r| r.id == bead).expect("row");
    let at = lines
        .iter()
        .position(|l| *l == TreeLine::Bead(index))
        .expect("line");
    // The agent session of the bead has a row above the terminal rows.
    assert_eq!(
        lines[at + 1..at + 4],
        [
            TreeLine::BeadSession(index, 0),
            TreeLine::Terminal(index, 0),
            TreeLine::Terminal(index, 1),
        ]
    );
    assert_eq!(
        lines[..7],
        [
            TreeLine::ProjectTitle,
            TreeLine::ProjectStart,
            TreeLine::ProjectTerminal(0),
            TreeLine::ProjectTerminal(1),
            TreeLine::Activity,
            TreeLine::Queue,
            TreeLine::ProjectRule,
        ]
    );
}

#[test]
fn j_and_k_move_through_the_terminal_rows() {
    let mut app = with_terminals();
    select(&mut app, "bdtest-hkd.2");
    let mut path = Vec::new();
    for c in ['j', 'j', 'j', 'j', 'k', 'k', 'k', 'k'] {
        press(&mut app, c);
        path.push((selected(&app).to_owned(), sub_row(&app).map(str::to_owned)));
    }
    let row = |id: &str, name: Option<&str>| (id.to_owned(), name.map(str::to_owned));
    let agent = "bdm-bdtest-hkd_2";
    assert_eq!(
        path,
        [
            row("bdtest-hkd.2", Some(agent)),
            row("bdtest-hkd.2", Some(NODE)),
            row("bdtest-hkd.2", Some(ZSH)),
            row("bdtest-hkd.1", None),
            row("bdtest-hkd.2", Some(ZSH)),
            row("bdtest-hkd.2", Some(NODE)),
            row("bdtest-hkd.2", Some(agent)),
            row("bdtest-hkd.2", None),
        ]
    );
    // A terminal row has no agent session, and the tab shows its pane.
    press(&mut app, 'j');
    press(&mut app, 'j');
    assert!(app.selected_session().is_none());
    assert_eq!(app.right_view(), PanelView::Agent);

    // Up from the first bead: Queue, Activity, the terminal rows of the project
    // section, then the start row and the title.
    press(&mut app, 'g');
    press(&mut app, 'j');
    press(&mut app, 'j');
    press(&mut app, 'j');
    assert_eq!(app.project_row(), Some(ProjectRow::Terminal));
    assert_eq!(terminal(&app), Some(GONE));
    press(&mut app, 'j');
    assert_eq!(app.project_row(), Some(ProjectRow::Activity));
    assert_eq!(terminal(&app), None);
    press(&mut app, 'j');
    assert_eq!(app.project_row(), Some(ProjectRow::Queue));
    press(&mut app, 'j');
    assert_eq!(selected(&app), "bdtest-hkd");
    assert_eq!(terminal(&app), None);
    let mut path = Vec::new();
    for _ in 0..6 {
        press(&mut app, 'k');
        path.push((app.project_row(), terminal(&app).map(str::to_owned)));
    }
    assert_eq!(
        path,
        [
            (Some(ProjectRow::Queue), None),
            (Some(ProjectRow::Activity), None),
            (Some(ProjectRow::Terminal), Some(GONE.to_owned())),
            (Some(ProjectRow::Terminal), Some(ROOT.to_owned())),
            (Some(ProjectRow::Session), None),
            (Some(ProjectRow::Title), None),
        ]
    );
}

#[test]
fn enter_focuses_a_terminal_and_f_and_x_act_on_it() {
    let mut app = with_terminals();
    select_node(&mut app);
    let cmds = update(&mut app, key(KeyCode::Enter));
    assert_eq!(app.focus.as_ref().map(|f| f.name.as_str()), Some(NODE));
    let target = cmds.iter().find_map(|c| match c {
        Cmd::StreamPane(Some(t)) => Some(t.clone()),
        _ => None,
    });
    let target = target.expect("stream target");
    assert_eq!(target.name, NODE);
    assert!(target.live && target.focused);
    let cmds = press(&mut app, 'l');
    assert_eq!(
        cmds,
        [Cmd::SendInput {
            name: NODE.to_owned(),
            input: AgentInput::Text("l".to_owned()),
        }]
    );
    update(&mut app, ctrl('q'));
    assert!(app.focus.is_none());

    assert_eq!(press(&mut app, 'f'), [Cmd::Attach(NODE.to_owned())]);
    assert!(press(&mut app, 'r').is_empty());
    assert_eq!(
        flash_text(&app),
        "A terminal row has no agent. Select the row of the agent above it."
    );
    assert!(press(&mut app, 'x').is_empty());
    assert!(matches!(
        &app.overlay,
        Some(Overlay::ConfirmStopTerminal { name, label }) if name == NODE && label == "node"
    ));
    assert!(press(&mut app, 'n').is_empty());
    assert!(app.overlay.is_none());
    press(&mut app, 'x');
    assert_eq!(press(&mut app, 'y'), [Cmd::StopTerminal(NODE.to_owned())]);
    assert_eq!(flash_text(&app), format!("Stopping the terminal {NODE}…"));
}

#[test]
fn a_terminal_that_ends_takes_its_row_and_the_focus_away() {
    let mut app = with_terminals();
    select_node(&mut app);
    update(&mut app, key(KeyCode::Enter));
    let mut list = (*testutil::terminals()).clone();
    list.retain(|t| t.name != NODE);
    let cmds = update(&mut app, Msg::Terminals(Arc::new(list)));
    assert!(cmds.contains(&Cmd::DropInputQueue(NODE.to_owned())));
    assert!(app.focus.is_none());
    assert_eq!(selected(&app), "bdtest-hkd.2");
    assert_eq!(terminal(&app), None);
    assert_eq!(
        flash_text(&app),
        format!("The terminal {NODE} ended. The keys go to bdm again.")
    );
}

#[test]
fn a_started_terminal_gets_its_row_and_the_focus() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-k2m");
    let started = testutil::terminal(NODE, Some("bdtest-hkd.2"), "/w/x", "zsh", 0);
    let cmds = update(&mut app, Msg::TerminalStarted(started));
    assert_eq!(selected(&app), "bdtest-hkd.2");
    assert_eq!(terminal(&app), Some(NODE));
    assert_eq!(app.focus.as_ref().map(|f| f.name.as_str()), Some(NODE));
    assert!(cmds.iter().any(|c| matches!(
        c,
        Cmd::StreamPane(Some(t)) if t.name == NODE && t.focused
    )));

    // A terminal in the project root selects the project section. A dialog
    // keeps the keys.
    update(&mut app, ctrl('q'));
    press(&mut app, '?');
    let root = testutil::terminal(ROOT, None, "/home/test/demo", "zsh", 1);
    update(&mut app, Msg::TerminalStarted(root.clone()));
    assert_eq!(terminal(&app), Some(NODE));
    assert!(app.focus.is_none());
    assert_eq!(
        flash_text(&app),
        format!("The terminal {ROOT} runs in /home/test/demo.")
    );
    update(&mut app, key(KeyCode::Esc));
    update(&mut app, Msg::TerminalStarted(root));
    assert_eq!(app.project_row(), Some(ProjectRow::Terminal));
    assert_eq!(terminal(&app), Some(ROOT));
    assert_eq!(app.focus.as_ref().map(|f| f.name.as_str()), Some(ROOT));
}

#[test]
fn the_terminal_menu_starts_a_terminal_or_opens_a_window() {
    let mut app = loaded(120, 30);
    let mut list = (*sessions()).clone();
    list.push(testutil::extra_session(
        "bdtest-hkd.2",
        AgentStatus::Waiting,
        2,
    ));
    update(&mut app, Msg::Sessions(Arc::new(list)));
    select(&mut app, "bdtest-hkd.2");
    assert!(press(&mut app, 'T').contains(&Cmd::LoadTerminalDirs));
    assert!(app.overlay.is_none(), "the menu waits for the list");
    update(&mut app, terminal_dirs_msg());
    assert_eq!(
        terminal_menu_index(&app),
        Some(1),
        "the worktree of the selected session"
    );
    press(&mut app, 'j');
    press(&mut app, 'j');
    assert_eq!(terminal_menu_index(&app), Some(2), "the last directory");
    press(&mut app, 'k');
    assert!(press(&mut app, 'x').is_empty(), "other keys do nothing");
    let cmds = update(&mut app, key(KeyCode::Enter));
    assert!(app.overlay.is_none());
    assert_eq!(
        cmds.first(),
        Some(&Cmd::StartTerminal {
            dir: "/work/demo/.bdm/worktrees/bdm-bdtest-hkd_2-2".into(),
            label: "bdm-bdtest-hkd_2-2".to_owned(),
            size: app.pane_size(),
        })
    );
    assert_eq!(
        flash_text(&app),
        "Starting a terminal in bdm-bdtest-hkd_2-2…"
    );

    // Without a window mode, `w` keeps the menu open.
    select(&mut app, "bdtest-k2m.1");
    press(&mut app, 'T');
    update(&mut app, terminal_dirs_msg());
    assert_eq!(terminal_menu_index(&app), Some(0));
    assert!(press(&mut app, 'w').is_empty());
    assert_eq!(terminal_menu_index(&app), Some(0));
    assert_eq!(
        flash_text(&app),
        "No window: bdm runs outside tmux, and ui.terminal_command is not set."
    );
    let cmds = update(&mut app, key(KeyCode::Esc));
    assert!(app.overlay.is_none());
    assert!(cmds.is_empty() || !cmds.iter().any(|c| matches!(c, Cmd::StartTerminal { .. })));

    let mode = WindowMode::Command(vec!["open".to_owned(), "{dir}".to_owned()]);
    app.window = Some(mode.clone());
    press(&mut app, 'T');
    update(&mut app, terminal_dirs_msg());
    let cmds = press(&mut app, 'w');
    assert_eq!(
        cmds.first(),
        Some(&Cmd::OpenWindow {
            dir: "/work/demo".into(),
            label: "the project root".to_owned(),
            mode,
        })
    );
    assert_eq!(
        flash_text(&app),
        "Opening the project root in ui.terminal_command…"
    );
}

#[test]
fn the_terminal_menu_selects_the_directory_of_the_selected_terminal() {
    let mut app = with_terminals();
    let mut list = (*testutil::terminals()).clone();
    list[0].dir = "/work/other".into();
    update(&mut app, Msg::Terminals(Arc::new(list)));
    select_node(&mut app);
    press(&mut app, 'T');
    update(&mut app, terminal_dirs_msg());
    assert_eq!(terminal_menu_index(&app), Some(2));
}

#[test]
fn the_terminal_menu_keeps_a_later_dialog_and_shows_a_git_error() {
    let mut app = loaded(120, 30);
    press(&mut app, 'T');
    press(&mut app, '?');
    update(&mut app, terminal_dirs_msg());
    assert!(matches!(app.overlay, Some(Overlay::Help { .. })));
    update(&mut app, key(KeyCode::Esc));
    assert!(app.overlay.is_none());
    let error = Some("git worktree list failed".to_owned());
    let dirs = vec![TerminalDir::root(std::path::Path::new("/work/demo"))];
    update(&mut app, Msg::TerminalDirs { dirs, error });
    assert_eq!(terminal_menu_index(&app), Some(0));
    assert_eq!(
        flash_text(&app),
        "Cannot list the worktrees: git worktree list failed"
    );
}

#[test]
fn the_terminal_menu_needs_tmux() {
    let mut init = testutil::init(120, 30);
    init.tmux = Err("tmux is not installed.".to_owned());
    let mut app = App::new(init);
    update(&mut app, Msg::BeadsLoaded(Ok(beads())));
    assert!(!press(&mut app, 'T').contains(&Cmd::LoadTerminalDirs));
    assert_eq!(flash_text(&app), "tmux is not installed.");
}

#[test]
fn the_remove_dialog_counts_the_terminals_of_the_worktree() {
    let mut app = with_terminals();
    let mut exited = session("bdtest-hkd.2", AgentStatus::Exited { code: Some(0) });
    exited.session.worktree = Some(beadmux_core::Worktree {
        path: "/work/demo/.bdm/worktrees/bdm-bdtest-hkd_2".into(),
        branch: "bead/bdtest-hkd.2".to_owned(),
        chosen: false,
    });
    update(&mut app, Msg::Sessions(Arc::new(vec![exited.clone()])));
    select(&mut app, "bdtest-hkd.2");
    press(&mut app, 'D');
    assert!(matches!(
        &app.overlay,
        Some(Overlay::ConfirmRemove { terminals: 2, .. })
    ));
    update(&mut app, key(KeyCode::Esc));
    let removed = RemovedWorktree {
        worktree: exited.session.worktree.clone().expect("worktree"),
        branch: beadmux_core::runtime::BranchOutcome::Deleted,
        terminals: 2,
    };
    update(
        &mut app,
        Msg::WorktreeRemoved {
            name: "bdm-bdtest-hkd_2".to_owned(),
            result: Ok(removed),
        },
    );
    assert_eq!(
        flash_text(&app),
        "Removed the worktree of bdm-bdtest-hkd_2, stopped its 2 terminals and deleted the \
         branch bead/bdtest-hkd.2."
    );
}

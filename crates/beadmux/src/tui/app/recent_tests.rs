//! The last pane: `Alt-Tab` (ARCHITECTURE 9.12).

use beadmux_beads::BeadId;
use beadmux_core::AgentStatus;
use beadmux_core::config::PanelView;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

use super::*;
use crate::tui::testutil::{self, ctrl, key, loaded, press, select, session};

const STORE: &str = "bdm-bdtest-hkd_2";
const LOGIN: &str = "bdm-bdtest-hkd_1";
const NODE: &str = "bdmsh-bdm-bdtest-hkd_2-1a2b3c4d";
const ROOT: &str = "bdmsh-demo-5e6f7a8b";
const NO_LAST_PANE: &str = "No agent, terminal, Activity or Queue to go back to.";

fn alt_tab() -> Msg {
    Msg::Key(KeyEvent::new(KeyCode::Tab, KeyModifiers::ALT))
}

fn selected(app: &App) -> &str {
    app.selected_id().map_or("", BeadId::as_str)
}

fn shown(app: &App) -> Option<&str> {
    app.live_pane()
}

fn focus(app: &App) -> Option<&str> {
    app.focus.as_ref().map(|f| f.name.as_str())
}

fn flash_text(app: &App) -> &str {
    app.flash.as_ref().map_or("", |f| f.text.as_str())
}

/// The history entry of the pane `name`.
fn pane(name: &str) -> RecentEntry {
    RecentEntry::Pane(name.to_owned())
}

/// A key that does not move the selection: `Tab` twice keeps the view.
fn use_pane(app: &mut App) {
    update(app, key(KeyCode::Tab));
    update(app, key(KeyCode::Tab));
}

#[test]
fn alt_tab_goes_back_and_forth_between_two_agents() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.2");
    use_pane(&mut app);
    press(&mut app, 'j');
    assert_eq!(shown(&app), Some(LOGIN));
    update(&mut app, key(KeyCode::Tab));
    assert_eq!(app.right_view(), PanelView::Details);

    update(&mut app, alt_tab());
    assert_eq!(selected(&app), "bdtest-hkd.2");
    assert_eq!(shown(&app), Some(STORE));
    assert_eq!(app.right_view(), PanelView::Agent, "Alt-Tab shows the pane");
    update(&mut app, alt_tab());
    assert_eq!(shown(&app), Some(LOGIN));
    update(&mut app, alt_tab());
    assert_eq!(shown(&app), Some(STORE));
    assert!(app.focus.is_none());
}

#[test]
fn a_pane_that_the_selection_only_passes_does_not_count() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.2");
    press(&mut app, 'j');
    press(&mut app, 'j');
    assert_eq!(shown(&app), None, "bdtest-hkd.3 has no agent");
    let cmds = update(&mut app, alt_tab());
    assert!(cmds.is_empty());
    assert_eq!(selected(&app), "bdtest-hkd.3");
    assert_eq!(flash_text(&app), NO_LAST_PANE);

    // A key that is not a move makes the pane count, also as the key that
    // leaves it.
    select(&mut app, "bdtest-hkd.2");
    press(&mut app, 'g');
    update(&mut app, alt_tab());
    assert_eq!(shown(&app), Some(STORE), "g left bdtest-hkd.2");
    press(&mut app, 'j');
    assert_eq!(shown(&app), Some(LOGIN));
    update(&mut app, alt_tab());
    assert_eq!(shown(&app), Some(STORE));
    update(&mut app, alt_tab());
    assert_eq!(shown(&app), Some(LOGIN), "Alt-Tab left bdtest-hkd.1");
}

#[test]
fn alt_tab_during_the_focus_moves_the_focus() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.1");
    update(&mut app, key(KeyCode::Enter));
    update(&mut app, ctrl('q'));
    press(&mut app, 'k');
    update(&mut app, key(KeyCode::Enter));
    assert_eq!(focus(&app), Some(STORE));

    let cmds = update(&mut app, alt_tab());
    assert_eq!(focus(&app), Some(LOGIN));
    assert_eq!(selected(&app), "bdtest-hkd.1");
    assert!(
        !cmds.iter().any(|c| matches!(c, Cmd::SendInput { .. })),
        "Alt-Tab stays in bdm"
    );
    update(&mut app, alt_tab());
    assert_eq!(focus(&app), Some(STORE));
    assert_eq!(selected(&app), "bdtest-hkd.2");
}

#[test]
fn alt_tab_without_another_pane_goes_to_the_focused_pane() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.1");
    update(&mut app, key(KeyCode::Enter));
    let cmds = update(&mut app, alt_tab());
    assert!(
        matches!(
            cmds.as_slice(),
            [Cmd::SendInput { name, input: AgentInput::Key(key) }]
                if name == LOGIN && key == "M-Tab"
        ),
        "the agent gets the key"
    );
    assert_eq!(focus(&app), Some(LOGIN));
    assert_eq!(flash_text(&app), "", "no message during the focus");
}

fn mouse(kind: MouseEventKind, column: u16, row: u16) -> Msg {
    Msg::Mouse(MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    })
}

/// Asserts that `Alt-Tab` finds no pane.
fn assert_no_last_pane(app: &mut App) {
    assert_eq!(app.last_pane(), None);
    update(app, alt_tab());
    assert_eq!(flash_text(app), NO_LAST_PANE);
}

#[test]
fn a_background_message_does_not_make_a_passed_pane_count() {
    // The message changes the shown agent of a bead that a move passes.
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.3");
    press(&mut app, 'k');
    assert_eq!(shown(&app), Some(LOGIN));
    let second = testutil::extra_session("bdtest-hkd.1", AgentStatus::Waiting, 2);
    let name = second.session.name.clone();
    let list = vec![
        session("bdtest-hkd.2", AgentStatus::Running),
        session("bdtest-hkd.1", AgentStatus::Running),
        second,
    ];
    update(&mut app, Msg::Sessions(Arc::new(list)));
    assert_eq!(shown(&app), Some(name.as_str()), "the waiting agent");
    press(&mut app, 'K');
    assert_eq!(shown(&app), None);
    assert_no_last_pane(&mut app);

    // The message starts the pane of a bead that a move passes.
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.2");
    press(&mut app, 'j');
    press(&mut app, 'j');
    assert_eq!(shown(&app), None, "bdtest-hkd.3 has no agent");
    let mut list = testutil::sessions().to_vec();
    list.push(session("bdtest-hkd.3", AgentStatus::Running));
    update(&mut app, Msg::Sessions(Arc::new(list)));
    assert!(shown(&app).is_some());
    press(&mut app, 'j');
    assert_eq!(shown(&app), None);
    assert_no_last_pane(&mut app);
}

#[test]
fn a_mouse_event_that_does_nothing_does_not_make_a_passed_pane_count() {
    let events = [
        mouse(MouseEventKind::ScrollLeft, 5, 5),
        mouse(MouseEventKind::ScrollRight, 100, 5),
        mouse(MouseEventKind::Down(MouseButton::Right), 5, 5),
        mouse(MouseEventKind::Down(MouseButton::Middle), 100, 5),
        mouse(MouseEventKind::Up(MouseButton::Left), 5, 5),
        // The last row of the tree panel has no bead.
        mouse(MouseEventKind::Down(MouseButton::Left), 5, 27),
        Msg::Paste("text".to_owned()),
    ];
    for event in events {
        let mut app = loaded(120, 30);
        select(&mut app, "bdtest-hkd.3");
        press(&mut app, 'k');
        assert_eq!(shown(&app), Some(LOGIN));
        let label = format!("{event:?}");
        update(&mut app, event);
        assert_eq!(shown(&app), Some(LOGIN), "{label}");
        press(&mut app, 'j');
        assert_eq!(app.last_pane(), None, "{label}");
    }

    // The wheel under a dialog.
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.3");
    press(&mut app, 'k');
    press(&mut app, 'q');
    assert!(app.overlay.is_some(), "the quit dialog");
    update(&mut app, mouse(MouseEventKind::ScrollDown, 100, 5));
    update(&mut app, key(KeyCode::Esc));
    press(&mut app, 'j');
    // Esc in the dialog is a key press: it makes the pane count.
    assert_eq!(app.last_pane(), Some(&pane(LOGIN)));
}

#[test]
fn a_mouse_event_that_changes_something_makes_the_pane_count() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.3");
    press(&mut app, 'k');
    assert_eq!(shown(&app), Some(LOGIN));
    // The wheel over the right panel scrolls it.
    update(&mut app, mouse(MouseEventKind::ScrollUp, 100, 5));
    press(&mut app, 'j');
    assert_eq!(app.last_pane(), Some(&pane(LOGIN)));
}

#[test]
fn alt_tab_goes_between_terminals_and_agents() {
    let mut app = loaded(120, 30);
    update(&mut app, Msg::Terminals(testutil::terminals()));
    select(&mut app, "bdtest-hkd.2");
    press(&mut app, 'j');
    press(&mut app, 'j');
    assert_eq!(shown(&app), Some(NODE));
    update(&mut app, key(KeyCode::Enter));
    update(&mut app, ctrl('q'));
    // The terminal of the project root is below the start row.
    press(&mut app, 'g');
    press(&mut app, 'j');
    press(&mut app, 'j');
    assert_eq!(shown(&app), Some(ROOT));
    update(&mut app, key(KeyCode::Enter));

    update(&mut app, alt_tab());
    assert_eq!(focus(&app), Some(NODE));
    assert_eq!(selected(&app), "bdtest-hkd.2");
    assert_eq!(app.selected_terminal().map(|t| t.name.as_str()), Some(NODE));
    update(&mut app, alt_tab());
    assert_eq!(focus(&app), Some(ROOT));
    assert_eq!(app.project_row(), Some(ProjectRow::Terminal));
    update(&mut app, ctrl('q'));

    // An agent row and a terminal row of the same bead.
    press(&mut app, 'G');
    select(&mut app, "bdtest-hkd.2");
    press(&mut app, 'j');
    assert_eq!(shown(&app), Some(STORE));
    use_pane(&mut app);
    update(&mut app, alt_tab());
    assert_eq!(shown(&app), Some(ROOT), "G left the terminal of the root");
    update(&mut app, alt_tab());
    assert_eq!(shown(&app), Some(STORE));
    assert!(app.selected_session_row().is_some());
}

#[test]
fn alt_tab_skips_a_pane_that_stopped() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.2");
    use_pane(&mut app);
    select(&mut app, "bdtest-hkd.1");
    use_pane(&mut app);
    select(&mut app, "bdtest-k2m");
    update(
        &mut app,
        Msg::Sessions(Arc::new(vec![
            session("bdtest-hkd.2", AgentStatus::Running),
            session("bdtest-hkd.1", AgentStatus::Exited { code: Some(0) }),
        ])),
    );
    assert_eq!(app.last_pane(), Some(&pane(STORE)));
    update(&mut app, alt_tab());
    assert_eq!(shown(&app), Some(STORE));
    update(&mut app, alt_tab());
    assert_eq!(selected(&app), "bdtest-hkd.2", "the agent of LOGIN exited");
    assert_eq!(flash_text(&app), NO_LAST_PANE);
}

#[test]
fn alt_tab_reveals_a_collapsed_bead_and_skips_a_hidden_one() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.2");
    use_pane(&mut app);
    select(&mut app, "bdtest-hkd");
    press(&mut app, 'h');
    assert!(!app.rows().iter().any(|r| r.id.as_str() == "bdtest-hkd.2"));
    update(&mut app, alt_tab());
    assert_eq!(shown(&app), Some(STORE));

    press(&mut app, 'g');
    press(&mut app, '/');
    for c in "billing".chars() {
        press(&mut app, c);
    }
    update(&mut app, key(KeyCode::Enter));
    assert_eq!(app.last_pane(), None, "the filter hides bdtest-hkd.2");
}

/// Selects the Activity row with moves by rows from the title row.
fn step_to_activity(app: &mut App) {
    press(app, 'g');
    for _ in 0..10 {
        if app.activity_selected() {
            return;
        }
        press(app, 'j');
    }
    panic!("no Activity row");
}

#[test]
fn alt_tab_goes_between_an_agent_and_activity() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.2");
    use_pane(&mut app);
    step_to_activity(&mut app);
    for _ in 0..2 {
        update(&mut app, alt_tab());
        assert_eq!(selected(&app), "bdtest-hkd.2");
        assert_eq!(shown(&app), Some(STORE));
        assert_eq!(app.right_view(), PanelView::Agent);
        assert!(app.focus.is_none());
        update(&mut app, alt_tab());
        assert!(app.activity_selected(), "the second key");
        assert!(!app.activity.focus, "the tree keeps the keys");
    }
}

#[test]
fn alt_tab_goes_back_to_activity_after_enter_on_an_item() {
    let mut app = loaded(120, 30);
    step_to_activity(&mut app);
    update(&mut app, key(KeyCode::Enter));
    assert_no_last_pane(&mut app);
    assert!(app.activity.focus, "the panel keeps the focus");
    press(&mut app, 'j');
    update(&mut app, key(KeyCode::Enter));
    assert_eq!(selected(&app), "bdtest-k2m.1");
    assert_eq!(shown(&app), None, "the bead has no agent");

    update(&mut app, alt_tab());
    assert!(app.activity_selected() && !app.activity.focus);
    // The panel keeps the item of the last focus.
    update(&mut app, key(KeyCode::Enter));
    update(&mut app, key(KeyCode::Enter));
    assert_eq!(selected(&app), "bdtest-k2m.1");
}

#[test]
fn the_focus_goes_between_a_pane_and_activity() {
    for (width, name) in [(120, LOGIN), (80, LOGIN), (120, NODE), (80, NODE)] {
        let mut app = loaded(width, 30);
        update(&mut app, Msg::Terminals(testutil::terminals()));
        step_to_activity(&mut app);
        use_pane(&mut app);
        if name == LOGIN {
            select(&mut app, "bdtest-hkd.1");
        } else {
            select(&mut app, "bdtest-hkd.2");
            press(&mut app, 'j');
            press(&mut app, 'j');
        }
        update(&mut app, key(KeyCode::Enter));
        assert_eq!(focus(&app), Some(name));
        for _ in 0..2 {
            let cmds = update(&mut app, alt_tab());
            assert!(
                !cmds.iter().any(|c| matches!(c, Cmd::SendInput { .. })),
                "Alt-Tab stays in bdm"
            );
            assert_eq!(focus(&app), None);
            assert!(app.activity_selected());
            assert!(app.activity.focus);
            assert!(app.right_visible());
            update(&mut app, alt_tab());
            assert_eq!(focus(&app), Some(name));
            assert!(!app.activity.focus);
        }
    }
}

#[test]
fn alt_tab_shows_activity_on_a_narrow_screen() {
    let mut app = loaded(80, 30);
    step_to_activity(&mut app);
    use_pane(&mut app);
    press(&mut app, 'j');
    assert!(!app.activity_selected());
    assert!(!app.right_visible());
    update(&mut app, alt_tab());
    assert!(app.activity_selected());
    assert!(app.right_visible());
    assert!(!app.activity.focus);
    update(&mut app, key(KeyCode::Esc));
    assert!(app.activity_selected());
    assert!(!app.right_visible());
}

#[test]
fn moves_by_rows_over_activity_do_not_count() {
    let moves = [
        (key(KeyCode::Char('k')), key(KeyCode::Char('j'))),
        (key(KeyCode::Up), key(KeyCode::Down)),
        (
            mouse(MouseEventKind::ScrollUp, 5, 5),
            mouse(MouseEventKind::ScrollDown, 5, 5),
        ),
    ];
    for (up, down) in moves {
        let label = format!("{up:?}");
        let mut app = loaded(120, 30);
        // From the first bead over the Queue row to Activity and back.
        let steps = [(&up, false), (&up, true), (&down, false), (&down, false)];
        for (step, row) in steps {
            update(&mut app, step.clone());
            assert_eq!(app.activity_selected(), row, "{label}");
            assert_eq!(app.last_pane(), None, "{label}");
            // A message of a background task is not an input, and the wheel
            // does nothing on Activity and Queue without the focus.
            update(&mut app, Msg::Sessions(testutil::sessions()));
            update(&mut app, mouse(MouseEventKind::ScrollDown, 100, 5));
        }
        assert_eq!(selected(&app), "bdtest-hkd", "{label}");
        assert_no_last_pane(&mut app);
    }
}

#[test]
fn an_input_on_the_row_makes_activity_count() {
    let areas = loaded(120, 30).areas();
    let (tree, right) = (areas.tree.unwrap(), areas.right.unwrap());
    let click = MouseEventKind::Down(MouseButton::Left);
    let inputs = [
        key(KeyCode::Enter),
        key(KeyCode::Char('v')),
        key(KeyCode::Char('[')),
        mouse(click, right.x, right.y),
        mouse(click, tree.x + 2, tree.y + 2),
    ];
    for input in inputs {
        let label = format!("{input:?}");
        let mut app = loaded(120, 30);
        step_to_activity(&mut app);
        update(&mut app, input);
        assert!(app.activity_selected(), "{label}");
        // The wheel over the tree moves by rows, also during the focus on
        // Activity.
        update(&mut app, mouse(MouseEventKind::ScrollDown, 5, 5));
        assert!(!app.activity_selected(), "{label}");
        update(&mut app, alt_tab());
        assert!(app.activity_selected(), "{label}");
    }
}

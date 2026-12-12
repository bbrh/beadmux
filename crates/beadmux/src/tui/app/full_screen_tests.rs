//! The full-screen mode of the active panel (ARCHITECTURE 9.14).

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::*;
use crate::tui::testutil::{self, beads, ctrl, key, loaded, press, select, sessions};

const LOGIN: &str = "bdm-bdtest-hkd_1";

fn flash_text(app: &App) -> &str {
    app.flash.as_ref().map_or("", |f| f.text.as_str())
}

fn stream_size(cmds: &[Cmd]) -> Option<(u16, u16)> {
    cmds.iter().find_map(|c| match c {
        Cmd::StreamPane(Some(target)) => Some(target.size),
        _ => None,
    })
}

fn sent(cmds: &[Cmd]) -> usize {
    cmds.iter()
        .filter(|c| matches!(c, Cmd::SendInput { .. }))
        .count()
}

#[test]
fn the_key_gives_the_screen_to_the_tree_panel_and_gives_it_back() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.1");
    let wide = app.pane_size();
    let cmds = update(&mut app, ctrl('z'));
    assert!(app.full_screen);
    assert_eq!(app.panel, Panel::Tree);
    let areas = app.areas();
    assert_eq!((areas.separator, areas.right), (None, None));
    assert_eq!(areas.tree.map(|r| r.width), Some(116));
    assert!(!app.right_visible());
    // The stream of the hidden pane stops, as in the narrow layout.
    assert!(cmds.iter().any(|c| matches!(c, Cmd::StreamPane(None))));
    let cmds = update(&mut app, key(KeyCode::Tab));
    assert_eq!(app.panel, Panel::Right);
    assert_eq!(stream_size(&cmds), Some((116, 25)));
    let cmds = update(&mut app, ctrl('z'));
    assert!(!app.full_screen);
    assert!(app.areas().separator.is_some());
    assert_eq!(stream_size(&cmds), Some(wide));
}

#[test]
fn the_key_stays_in_bdm_during_the_focus_and_resizes_the_pane() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.1");
    update(&mut app, key(KeyCode::Enter));
    let wide = app.pane_size();
    let cmds = update(&mut app, ctrl('z'));
    assert_eq!(sent(&cmds), 0, "the agent does not get the key");
    assert!(app.full_screen);
    assert_eq!(app.panel, Panel::Right, "the right panel is active");
    assert_eq!(app.focus.as_ref().map(|f| f.name.as_str()), Some(LOGIN));
    let areas = app.areas();
    assert_eq!((areas.separator, areas.tree), (None, None));
    assert_eq!(stream_size(&cmds), Some((116, 25)));
    let cmds = update(&mut app, ctrl('z'));
    assert_eq!(sent(&cmds), 0);
    assert!(!app.full_screen);
    assert!(app.focus.is_some(), "the focus stays");
    assert_eq!(stream_size(&cmds), Some(wide));
}

#[test]
fn the_keys_of_the_narrow_layout_change_the_panel_in_the_mode() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.1");
    update(&mut app, ctrl('z'));
    update(&mut app, key(KeyCode::Tab));
    assert_eq!(app.panel, Panel::Right, "Tab shows the other panel");
    assert!(app.full_screen);
    assert!(app.areas().tree.is_none());
    update(&mut app, key(KeyCode::Esc));
    assert_eq!(app.panel, Panel::Tree);
    update(&mut app, key(KeyCode::Enter));
    assert_eq!(app.panel, Panel::Right, "the focus shows the agent");
    assert!(app.focus.is_some());
    update(&mut app, ctrl('q'));
    assert_eq!(app.panel, Panel::Right);
    assert!(app.full_screen, "the end of the focus keeps the mode");
    // Without the mode, the keys go to the tree again.
    update(&mut app, ctrl('z'));
    press(&mut app, 'j');
    assert_ne!(app.selected_id().map(BeadId::as_str), Some("bdtest-hkd.1"));
}

#[test]
fn the_diff_view_and_the_map_focus_make_the_right_panel_active() {
    let mut app = testutil::with_map(120, 30);
    press(&mut app, 'g');
    press(&mut app, 'j');
    press(&mut app, 'j');
    assert!(app.map_selected());
    update(&mut app, key(KeyCode::Enter));
    assert!(app.map.focus);
    update(&mut app, ctrl('z'));
    assert_eq!(app.panel, Panel::Right);
    assert!(app.areas().tree.is_none());
}

#[test]
fn a_narrow_screen_has_no_full_screen_mode() {
    let mut app = loaded(80, 24);
    update(&mut app, ctrl('z'));
    assert!(!app.full_screen);
    assert!(flash_text(&app).starts_with("The screen shows one panel."));
    assert_eq!(app.full_screen_hint(), None);
    // The mode stays through a narrow screen, and the key ends it there.
    update(&mut app, Msg::Resize(120, 30));
    update(&mut app, ctrl('z'));
    update(&mut app, Msg::Resize(80, 24));
    assert!(app.full_screen);
    update(&mut app, ctrl('z'));
    assert!(!app.full_screen);
}

#[test]
fn a_dialog_keeps_the_layout() {
    let mut app = loaded(120, 30);
    press(&mut app, '?');
    update(&mut app, ctrl('z'));
    assert!(!app.full_screen);
}

#[test]
fn the_tree_width_keys_need_the_two_panels() {
    let mut app = loaded(120, 30);
    let percent = app.tree_percent;
    update(&mut app, ctrl('z'));
    press(&mut app, '>');
    assert_eq!(app.tree_percent, percent);
    assert_eq!(
        flash_text(&app),
        "The tree panel width changes only with the two panels. Ctrl-z shows them."
    );
}

#[test]
fn the_full_screen_key_comes_from_the_config() {
    let mut init = testutil::init(120, 30);
    init.ui.full_screen_key = "alt-z".to_owned();
    let mut app = App::new(init);
    update(&mut app, Msg::BeadsLoaded(Ok(beads())));
    update(&mut app, Msg::Sessions(sessions()));
    select(&mut app, "bdtest-hkd.1");
    update(&mut app, key(KeyCode::Enter));
    let cmds = update(&mut app, ctrl('z'));
    assert_eq!(sent(&cmds), 1, "the agent gets Ctrl-z");
    assert!(!app.full_screen);
    let alt_z = Msg::Key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::ALT));
    update(&mut app, alt_z);
    assert!(app.full_screen);

    let mut init = testutil::init(120, 30);
    init.ui.full_screen_key = "z".to_owned();
    let app = App::new(init);
    assert_eq!(app.full_screen_key, HotKey::FULL_SCREEN);
    assert!(flash_text(&app).starts_with("ui.full_screen_key: \"z\" has no Ctrl or Alt"));
    assert!(flash_text(&app).ends_with("bdm uses Ctrl-z."));

    let mut init = testutil::init(120, 30);
    init.ui.full_screen_key = "ctrl-q".to_owned();
    let app = App::new(init);
    assert!(flash_text(&app).starts_with("ui.full_screen_key: Ctrl-q is also ui.focus_exit_key."));
}

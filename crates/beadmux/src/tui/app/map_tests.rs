//! The map of the beads (ARCHITECTURE 9.13).

use super::*;
use crate::tui::testutil::{self, bead_map, beads, key, loaded, press, with_map};

fn layout_of(cmds: &[Cmd]) -> Option<(usize, bool)> {
    cmds.iter().find_map(|c| match c {
        Cmd::LayoutMap { docs, fresh } => Some((docs.len(), *fresh)),
        _ => None,
    })
}

fn cursor(app: &App) -> &str {
    app.map_cursor().map_or("", |(_, bead)| bead.id.as_str())
}

fn flash_text(app: &App) -> &str {
    app.flash.as_ref().map_or("", |f| f.text.as_str())
}

fn click(app: &mut App, at: (u16, u16)) -> Vec<Cmd> {
    let event = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: at.0,
        row: at.1,
        modifiers: KeyModifiers::NONE,
    };
    update(app, Msg::Mouse(event))
}

#[test]
fn the_row_asks_for_one_layout_and_again_when_a_text_changes() {
    let mut app = loaded(120, 30);
    assert_eq!(layout_of(&press(&mut app, 'g')), None, "another row");
    let cmds = press(&mut app, 'G');
    assert_eq!(layout_of(&cmds), None, "a bead row");
    press(&mut app, 'g');
    press(&mut app, 'j');
    let cmds = press(&mut app, 'j');
    assert!(app.map_selected());
    assert_eq!(layout_of(&cmds), Some((8, false)), "closed beads too");
    assert!(app.map_loading());
    let at = Msg::Tick(testutil::clock());
    assert_eq!(layout_of(&update(&mut app, at)), None, "one at a time");

    let cmds = update(&mut app, Msg::MapReady(bead_map()));
    assert_eq!(layout_of(&cmds), None);
    assert!(!app.map_loading());
    assert_eq!(app.map_grid().map(|g| g.hidden()), Some(0));

    // A reload with the same texts asks for no layout.
    let cmds = update(&mut app, Msg::BeadsLoaded(Ok(beads())));
    assert_eq!(layout_of(&cmds), None);
    let mut changed = beads();
    changed[2].status = BeadStatus::Closed;
    let cmds = update(&mut app, Msg::BeadsLoaded(Ok(changed)));
    assert_eq!(layout_of(&cmds), None, "a status is not a text");

    let mut changed = beads();
    changed[2].title = "Login page".to_owned();
    let cmds = update(&mut app, Msg::BeadsLoaded(Ok(changed)));
    assert_eq!(layout_of(&cmds), Some((8, false)));
    // The old map stays on the screen while the layout runs.
    assert!(!app.map_loading() && app.map_grid().is_some());
}

#[test]
fn beads_that_change_on_another_row_give_a_layout_when_the_row_is_selected() {
    let mut app = with_map(120, 30);
    press(&mut app, 'G');
    let mut changed = beads();
    changed.push(beadmux_beads::fake::bead("bdtest-new", "A new bead"));
    let cmds = update(&mut app, Msg::BeadsLoaded(Ok(changed)));
    assert_eq!(layout_of(&cmds), None, "the map is not on the screen");
    press(&mut app, 'g');
    press(&mut app, 'j');
    let cmds = press(&mut app, 'j');
    assert_eq!(layout_of(&cmds), Some((9, false)));
}

#[test]
fn enter_gives_the_focus_and_the_arrows_move_the_highlight() {
    let mut app = with_map(120, 30);
    assert!(!app.map.focus);
    assert_eq!(cursor(&app), "", "no highlight before the focus");
    let cmds = update(&mut app, key(KeyCode::Enter));
    assert!(cmds.iter().all(|c| !matches!(c, Cmd::StartProject { .. })));
    assert!(app.map.focus);
    // The bead with the newest change that is not closed.
    assert_eq!(cursor(&app), "bdtest-hkd.2");

    update(&mut app, key(KeyCode::Right));
    assert_eq!(cursor(&app), "bdtest-hkd.1");
    update(&mut app, key(KeyCode::Right));
    assert_eq!(cursor(&app), "bdtest-hkd.1", "no bead on the right");
    press(&mut app, 'h');
    assert_eq!(cursor(&app), "bdtest-hkd.2");
    update(&mut app, key(KeyCode::Left));
    assert_eq!(cursor(&app), "bdtest-hkd");
    press(&mut app, 'l');
    update(&mut app, key(KeyCode::Up));
    assert_eq!(cursor(&app), "bdtest-k2m.1");
    press(&mut app, 'j');
    press(&mut app, 'j');
    assert_eq!(cursor(&app), "bdtest-hkd.3");
    press(&mut app, 'k');
    assert_eq!(cursor(&app), "bdtest-hkd.2");
    assert!(app.map_selected() && app.map.focus, "the row stays");

    update(&mut app, key(KeyCode::Esc));
    assert!(!app.map.focus && app.map_selected());
    assert_eq!(cursor(&app), "bdtest-hkd.2", "the highlight stays");
    // Without the focus, j leaves the row.
    press(&mut app, 'j');
    assert!(!app.map_selected());
}

#[test]
fn enter_in_the_focus_selects_the_bead_in_the_tree() {
    let mut app = with_map(120, 30);
    update(&mut app, key(KeyCode::Enter));
    update(&mut app, key(KeyCode::Down));
    update(&mut app, key(KeyCode::Enter));
    assert!(!app.map_selected() && !app.map.focus);
    assert_eq!(app.selected_id().map(BeadId::as_str), Some("bdtest-hkd.3"));

    // A closed bead: the tree shows the closed beads.
    let mut app = with_map(120, 30);
    assert!(!app.filter.show_closed);
    update(&mut app, key(KeyCode::Enter));
    update(&mut app, key(KeyCode::Right));
    update(&mut app, key(KeyCode::Down));
    assert_eq!(cursor(&app), "bdtest-a91");
    update(&mut app, key(KeyCode::Enter));
    assert!(app.filter.show_closed);
    assert_eq!(app.selected_id().map(BeadId::as_str), Some("bdtest-a91"));
}

#[test]
fn a_bead_that_the_filter_hides_keeps_the_focus_on_the_map() {
    let mut app = with_map(120, 30);
    press(&mut app, '/');
    testutil::type_text(&mut app, "billing");
    update(&mut app, key(KeyCode::Enter));
    assert!(app.map_selected(), "the filter keeps the row");
    update(&mut app, key(KeyCode::Enter));
    assert_eq!(cursor(&app), "bdtest-hkd.2");
    update(&mut app, key(KeyCode::Enter));
    assert!(app.map.focus && app.map_selected());
    assert_eq!(
        flash_text(&app),
        "The filter of the tree hides bdtest-hkd.2."
    );
}

#[test]
fn r_in_the_focus_asks_for_a_new_layout_of_all_beads() {
    let mut app = with_map(120, 30);
    assert_eq!(layout_of(&press(&mut app, 'r')), None, "not without focus");
    update(&mut app, key(KeyCode::Enter));
    let cmds = press(&mut app, 'r');
    assert_eq!(layout_of(&cmds), Some((8, true)));
    assert_eq!(flash_text(&app), "Making a new layout of the map…");
    // A second request waits for the result of the first.
    assert_eq!(layout_of(&press(&mut app, 'r')), None);
    let cmds = update(&mut app, Msg::MapReady(bead_map()));
    assert_eq!(layout_of(&cmds), Some((8, true)));
}

#[test]
fn a_selection_change_ends_the_focus() {
    let mut app = with_map(120, 30);
    update(&mut app, key(KeyCode::Enter));
    press(&mut app, 'G');
    assert!(!app.map.focus && !app.map_selected());
    press(&mut app, 'g');
    press(&mut app, 'j');
    press(&mut app, 'j');
    assert!(app.map_selected() && !app.map.focus);
}

#[test]
fn a_click_on_the_row_selects_it_and_a_click_on_a_cell_highlights_its_bead() {
    let mut app = loaded(120, 30);
    let tree = app.areas().tree.unwrap();
    let cmds = click(&mut app, (tree.x + 3, tree.y + 2));
    assert!(app.map_selected());
    assert_eq!(layout_of(&cmds), Some((8, false)));
    update(&mut app, Msg::MapReady(bead_map()));

    let right = app.areas().right.unwrap();
    let grid = app.map_grid().unwrap().clone();
    let point = bead_map()
        .points
        .iter()
        .position(|p| p.id.as_str() == "bdtest-q7d")
        .unwrap();
    let (column, line) = grid.cell(point).unwrap();
    click(&mut app, (right.x + column, right.y + line));
    assert!(app.map.focus);
    assert_eq!(cursor(&app), "bdtest-q7d");
    // A click on an empty cell keeps the highlight.
    click(&mut app, (right.x + column - 2, right.y + line + 2));
    assert_eq!(cursor(&app), "bdtest-q7d");
}

#[test]
fn a_narrow_screen_shows_the_map_in_the_focus_and_the_tree_after_it() {
    let mut app = with_map(80, 30);
    assert!(app.is_narrow());
    assert_eq!(app.map_grid(), None, "the tree panel is on the screen");
    update(&mut app, key(KeyCode::Enter));
    assert!(app.map.focus && app.right_visible());
    assert_eq!(cursor(&app), "bdtest-hkd.2");
    update(&mut app, key(KeyCode::Esc));
    assert!(!app.map.focus && !app.right_visible());
}

#[test]
fn esc_and_the_exit_key_end_the_focus_in_the_wide_and_the_narrow_layout() {
    let alt_g = || Msg::Key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::ALT));
    for width in [120, 80] {
        let narrow = width == 80;
        for exit in [key(KeyCode::Esc), testutil::ctrl('q')] {
            let mut app = with_map(width, 30);
            assert_eq!(app.is_narrow(), narrow);
            update(&mut app, key(KeyCode::Enter));
            assert!(app.map.focus && app.right_visible());
            update(&mut app, exit);
            assert!(!app.map.focus && app.map_selected(), "the row stays");
            assert_eq!(app.right_visible(), !narrow);
            assert!(app.overlay.is_none());
        }

        // A configured exit key replaces Ctrl-q. Esc continues to work.
        let mut init = testutil::init(width, 30);
        init.ui.focus_exit_key = "alt-g".to_owned();
        let mut app = App::new(init);
        update(&mut app, Msg::BeadsLoaded(Ok(beads())));
        update(&mut app, Msg::Sessions(testutil::sessions()));
        press(&mut app, 'k');
        assert!(app.map_selected());
        update(&mut app, Msg::MapReady(bead_map()));
        update(&mut app, key(KeyCode::Enter));
        update(&mut app, testutil::ctrl('q'));
        assert!(app.map.focus, "Ctrl-q is not the exit key now");
        update(&mut app, alt_g());
        assert!(!app.map.focus && app.map_selected());
        assert_eq!(app.right_visible(), !narrow);
        update(&mut app, key(KeyCode::Enter));
        update(&mut app, key(KeyCode::Esc));
        assert!(!app.map.focus && app.map_selected());
    }
}

#[test]
fn the_exit_key_does_nothing_on_the_row_without_the_focus() {
    let mut app = with_map(120, 30);
    update(&mut app, testutil::ctrl('q'));
    assert!(app.map_selected() && !app.map.focus);
    assert!(app.overlay.is_none());
}

#[test]
fn a_new_size_gives_new_cells() {
    let mut app = with_map(120, 30);
    let before = app.map_grid().unwrap().size();
    update(&mut app, Msg::Resize(140, 40));
    let after = app.map_grid().unwrap().size();
    assert!(after.0 > before.0 && after.1 > before.1);
}

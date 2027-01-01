//! The mouse (ARCHITECTURE 9.9). The tests draw the screen with the view
//! and click at the drawn text, so they also check that `update` and the
//! view use the same geometry.

use beadmux_beads::fake::FakeBeadsClient;
use beadmux_beads::{BeadId, TreeRow};
use beadmux_core::AgentStatus;
use beadmux_core::config::PanelView;
use beadmux_core::runtime::SessionView;
use crossterm::event::{KeyCode, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier};
use ratatui::text::Text;

use super::*;
use crate::tui::layout::Panel;
use crate::tui::testutil::{
    self, beads, clock, ctrl, grouped_beads, key, loaded, press, select, session,
};
use crate::tui::{theme, view};

fn selected(app: &App) -> &str {
    app.selected_id().map_or("", BeadId::as_str)
}

fn flash_text(app: &App) -> &str {
    app.flash.as_ref().map_or("", |f| f.text.as_str())
}

fn ids(app: &App) -> Vec<String> {
    app.rows()
        .iter()
        .map(|r: &TreeRow<AgentMark>| r.id.to_string())
        .collect()
}

fn mouse(kind: MouseEventKind, (column, row): (u16, u16)) -> Msg {
    Msg::Mouse(MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    })
}

fn click(app: &mut App, at: (u16, u16)) -> Vec<Cmd> {
    update(app, mouse(MouseEventKind::Down(MouseButton::Left), at))
}

/// Clicks the first position of `text` inside `area`.
fn click_on(app: &mut App, text: &str, area: Rect) -> Vec<Cmd> {
    let at = locate(app, text, area);
    click(app, at)
}

/// Clicks the first position of `text` in the top border.
fn click_title(app: &mut App, text: &str) -> Vec<Cmd> {
    let area = title_row(app);
    click_on(app, text, area)
}

fn drag(app: &mut App, at: (u16, u16)) -> Vec<Cmd> {
    update(app, mouse(MouseEventKind::Drag(MouseButton::Left), at))
}

fn release(app: &mut App, at: (u16, u16)) -> Vec<Cmd> {
    update(app, mouse(MouseEventKind::Up(MouseButton::Left), at))
}

/// The texts of the copy commands.
fn copied(cmds: &[Cmd]) -> Vec<&str> {
    cmds.iter()
        .filter_map(|c| match c {
            Cmd::Copy { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

fn saves(cmds: &[Cmd]) -> Vec<UiState> {
    cmds.iter()
        .filter_map(|c| match c {
            Cmd::SaveUiState(state) => Some(*state),
            _ => None,
        })
        .collect()
}

/// The cells in reverse video on the drawn screen: the selection.
fn reversed(app: &App) -> Vec<(u16, u16)> {
    let buf = screen(app);
    let area = buf.area;
    (area.y..area.bottom())
        .flat_map(|y| (area.x..area.right()).map(move |x| (x, y)))
        .filter(|&at| buf[at].modifier.contains(Modifier::REVERSED))
        .collect()
}

/// The pane sizes of the new stream targets.
fn pane_sizes(cmds: &[Cmd]) -> Vec<(u16, u16)> {
    cmds.iter()
        .filter_map(|c| match c {
            Cmd::StreamPane(Some(target)) => Some(target.size),
            _ => None,
        })
        .collect()
}

fn separator(app: &App) -> u16 {
    app.areas().separator.expect("the wide layout")
}

/// The color of the drawn separator at `row`.
fn separator_color(app: &App, row: u16) -> Option<Color> {
    Some(screen(app)[(separator(app), row)].fg)
}

fn wheel(app: &mut App, up: bool, at: (u16, u16)) -> Vec<Cmd> {
    let kind = if up {
        MouseEventKind::ScrollUp
    } else {
        MouseEventKind::ScrollDown
    };
    update(app, mouse(kind, at))
}

fn screen(app: &App) -> Buffer {
    let backend = TestBackend::new(app.screen.width, app.screen.height);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|frame| {
            view::render(app, frame);
        })
        .unwrap();
    terminal.backend().buffer().clone()
}

/// The first position of `text` on the drawn screen inside `area`.
fn find(app: &App, text: &str, area: Rect) -> Option<(u16, u16)> {
    let buf = screen(app);
    let chars: Vec<String> = text.chars().map(String::from).collect();
    let len = u16::try_from(chars.len()).unwrap();
    for y in area.y..area.bottom() {
        for x in area.x..area.right().saturating_sub(len - 1) {
            let found = (x..).zip(&chars).all(|(cx, c)| buf[(cx, y)].symbol() == c);
            if found {
                return Some((x, y));
            }
        }
    }
    None
}

fn locate(app: &App, text: &str, area: Rect) -> (u16, u16) {
    find(app, text, area).unwrap_or_else(|| panic!("{text} is not on the screen"))
}

fn tree_area(app: &App) -> Rect {
    app.areas().tree.unwrap()
}

fn right_area(app: &App) -> Rect {
    app.areas().right.unwrap()
}

/// The top border, with the panel titles and the view tabs.
fn title_row(app: &App) -> Rect {
    Rect::new(0, 0, app.screen.width, 1)
}

fn starts_something(cmds: &[Cmd]) -> bool {
    cmds.iter().any(|c| {
        matches!(
            c,
            Cmd::StartAgent { .. } | Cmd::StartProject { .. } | Cmd::ResumeAgent { .. }
        )
    })
}

fn inputs(cmds: &[Cmd]) -> Vec<AgentInput> {
    cmds.iter()
        .filter_map(|c| match c {
            Cmd::SendInput { name, input } => {
                assert_eq!(name, "bdm-bdtest-hkd_1");
                Some(input.clone())
            }
            _ => None,
        })
        .collect()
}

fn key_input(s: &str) -> AgentInput {
    AgentInput::Key(s.to_owned())
}

/// Project session `n` with the pane title `Root <n>`.
fn root_session(n: i64) -> SessionView {
    let mut view = session("", AgentStatus::Idle);
    view.session.name = format!("bdm-root-demo-{n}");
    view.session.created_at += chrono::TimeDelta::minutes(n);
    view.last_activity = view.session.created_at;
    view.pane_title = Some(format!("Root {n}"));
    view
}

#[test]
fn a_click_selects_a_bead_and_the_arrow_collapses_or_expands_it() {
    let mut app = loaded(120, 30);
    let tree = tree_area(&app);
    let cmds = click_on(&mut app, "bdtest-hkd.3", tree);
    assert_eq!(selected(&app), "bdtest-hkd.3");
    assert!(!starts_something(&cmds));

    // All columns of the row select the bead, also the padding.
    let (_, y) = locate(&app, "bdtest-k2m.1", tree);
    click(&mut app, (tree.right(), y));
    assert_eq!(selected(&app), "bdtest-k2m.1");
    click(&mut app, (tree.x - 1, y - 1));
    assert_eq!(selected(&app), "bdtest-k2m");

    // The first arrow is on the epic bdtest-hkd.
    let arrow = locate(&app, "▾", tree);
    assert_eq!(arrow.1, locate(&app, "bdtest-hkd", tree).1);
    click(&mut app, arrow);
    assert_eq!(selected(&app), "bdtest-hkd");
    assert_eq!(
        ids(&app),
        ["bdtest-hkd", "bdtest-k2m", "bdtest-k2m.1", "bdtest-q7d"]
    );
    assert_eq!(locate(&app, "▸", tree), arrow);
    // The space after the arrow is a part of it.
    click(&mut app, (arrow.0 + 1, arrow.1));
    assert_eq!(ids(&app).len(), 7);
    click(&mut app, (arrow.0 + 2, arrow.1));
    assert_eq!(ids(&app).len(), 7, "the status glyph only selects");

    // A bead without children has no arrow: the click only selects.
    let (_, y) = locate(&app, "bdtest-hkd.1", tree);
    click(&mut app, (tree.x + 2, y));
    assert_eq!(selected(&app), "bdtest-hkd.1");
    assert_eq!(ids(&app).len(), 7);
}

#[test]
fn a_click_on_the_project_section_selects_a_row_and_starts_no_agent() {
    let mut app = loaded(120, 30);
    let tree = tree_area(&app);
    let cmds = click_on(&mut app, "Start in the project root", tree);
    assert!(app.project_selected() && !app.title_selected());
    assert!(!starts_something(&cmds));
    let title = locate(&app, "Project root", tree);
    click(&mut app, title);
    assert!(app.title_selected());

    update(
        &mut app,
        Msg::Sessions(Arc::new(vec![root_session(0), root_session(1)])),
    );
    let cmds = click_on(&mut app, "Root 0", tree);
    assert_eq!(app.project_row(), Some(ProjectRow::Session));
    assert_eq!(app.project_index(), Some(0));
    assert!(!starts_something(&cmds));
    click_on(&mut app, "Root 1", tree);
    assert_eq!(app.project_index(), Some(1));
}

#[test]
fn a_click_on_a_helper_row_selects_it_and_enter_gives_it_the_focus() {
    let mut app = loaded(120, 30);
    let tree = tree_area(&app);
    let mut helper = root_session(2);
    helper.session.owner = Some("bdm-root-demo-0".to_owned());
    let list = vec![root_session(0), root_session(1), helper];
    update(&mut app, Msg::Sessions(Arc::new(list)));
    // The helper row is below the row of its owner.
    let (_, owner) = locate(&app, "Root 0", tree);
    let (x, y) = locate(&app, "Root 2", tree);
    assert_eq!(y, owner + 1);
    assert_eq!(locate(&app, "Root 1", tree).1, owner + 2);
    assert_eq!(x, locate(&app, "Root 0", tree).0 + 2, "more indent");

    let cmds = click(&mut app, (x, y));
    assert!(!starts_something(&cmds));
    assert_eq!(app.project_row(), Some(ProjectRow::Session));
    assert_eq!(app.project_index(), Some(1));
    let name = app.selected_session().map(|s| s.session.name.clone());
    assert_eq!(name.as_deref(), Some("bdm-root-demo-2"));
    assert!(app.focus.is_none(), "a click gives no focus");
    update(&mut app, key(KeyCode::Enter));
    assert_eq!(
        app.focus,
        Some(Focus {
            bead: PROJECT_ID.clone(),
            name: "bdm-root-demo-2".to_owned(),
        })
    );
    update(&mut app, ctrl('q'));
    click_on(&mut app, "Root 1", tree);
    assert_eq!(app.project_index(), Some(2));
    let name = app.selected_session().map(|s| s.session.name.clone());
    assert_eq!(name.as_deref(), Some("bdm-root-demo-1"));
}

#[test]
fn a_click_outside_the_rows_has_no_effect() {
    let mut app = loaded(120, 30);
    let tree = tree_area(&app);
    select(&mut app, "bdtest-hkd.2");
    let (_, title) = locate(&app, "Project root", tree);
    let (_, last) = locate(&app, "bdtest-q7d", tree);
    let areas = app.areas();
    let places = [
        (tree.x, title + 4),
        (tree.x, 0),
        (tree.x + 5, last + 1),
        (tree.x + 5, tree.bottom() - 1),
        (tree.x, areas.rule),
        (tree.x, areas.status.y),
    ];
    for at in places {
        app.take_dirty();
        let cmds = click(&mut app, at);
        assert!(cmds.is_empty(), "{at:?}: {cmds:?}");
        assert_eq!(selected(&app), "bdtest-hkd.2", "{at:?}");
        assert!(!app.take_dirty(), "{at:?}");
    }
}

#[test]
fn clicks_follow_a_scrolled_tree_with_gaps_and_a_project_window() {
    let mut app = App::new(testutil::init(120, 18));
    update(&mut app, Msg::BeadsLoaded(Ok(grouped_beads())));
    press(&mut app, 'a');
    let list = (0..6).map(root_session).collect();
    update(&mut app, Msg::Sessions(Arc::new(list)));
    select(&mut app, "x-g");
    assert_eq!(app.project_window(), 3..6);
    assert_eq!(app.tree_offset, 2, "the tree scrolled");
    let tree = tree_area(&app);
    assert!(find(&app, "x-b", tree).is_none());
    assert!(find(&app, "Root 1", tree).is_none());

    click_on(&mut app, "x-e", tree);
    assert_eq!(selected(&app), "x-e");
    // The empty line between the open group and the closed group.
    let (_, closed) = locate(&app, "x-g", tree);
    let (_, open) = locate(&app, "x-f", tree);
    assert_eq!(closed, open + 2);
    assert!(click(&mut app, (tree.x + 4, open + 1)).is_empty());
    assert_eq!(selected(&app), "x-e");
    click(&mut app, (tree.x + 4, closed));
    assert_eq!(selected(&app), "x-g");

    // The wheel moves one row for each event, over the empty line too.
    wheel(&mut app, true, (tree.x, closed));
    assert_eq!(selected(&app), "x-f");
    wheel(&mut app, false, (tree.x, open + 1));
    assert_eq!(selected(&app), "x-g");

    let cmds = click_on(&mut app, "Root 4", tree);
    assert_eq!(app.project_index(), Some(4));
    assert!(!starts_something(&cmds));
    click_on(&mut app, "Root 3", tree);
    assert_eq!(app.project_index(), Some(3));
}

#[test]
fn clicks_and_the_wheel_select_terminal_rows() {
    let mut app = loaded(120, 30);
    update(&mut app, Msg::Terminals(testutil::terminals()));
    let tree = tree_area(&app);
    let terminal = |app: &App| app.selected_terminal().map(|t| t.name.clone());

    let cmds = click_on(&mut app, "$ zsh · demo", tree);
    assert_eq!(app.project_row(), Some(ProjectRow::Terminal));
    assert_eq!(terminal(&app).as_deref(), Some("bdmsh-demo-5e6f7a8b"));
    assert!(!starts_something(&cmds));
    assert!(app.focus.is_none(), "a click gives no focus");

    let (x, node) = locate(&app, "$ node", tree);
    click(&mut app, (x, node + 1));
    assert_eq!(selected(&app), "bdtest-hkd.2");
    assert_eq!(app.project_row(), None);
    assert_eq!(
        terminal(&app).as_deref(),
        Some("bdmsh-bdm-bdtest-hkd_2-1a2b3c4d-2")
    );

    // The wheel moves through the terminal rows and the session row of the
    // agent as `j` and `k` do.
    wheel(&mut app, true, (x, node));
    assert_eq!(
        terminal(&app).as_deref(),
        Some("bdmsh-bdm-bdtest-hkd_2-1a2b3c4d")
    );
    wheel(&mut app, true, (x, node));
    assert_eq!(selected(&app), "bdtest-hkd.2");
    assert_eq!(terminal(&app), None);
    assert!(app.selected_session_row().is_some());
    wheel(&mut app, true, (x, node));
    assert!(app.selected_session_row().is_none());
    for _ in 0..4 {
        wheel(&mut app, false, (x, node));
    }
    assert_eq!(selected(&app), "bdtest-hkd.1");
    assert_eq!(terminal(&app), None);

    // A click on the bead row leaves its terminal rows.
    click_on(&mut app, "$ node", tree);
    click_on(&mut app, "bdtest-hkd.2", tree);
    assert_eq!(terminal(&app), None);
}

#[test]
fn a_click_selects_a_session_row_and_its_session() {
    let mut app = loaded(120, 30);
    let list = vec![
        session("bdtest-hkd.2", AgentStatus::Running),
        testutil::extra_session("bdtest-hkd.2", AgentStatus::Idle, 2),
    ];
    update(&mut app, Msg::Sessions(Arc::new(list)));
    let tree = tree_area(&app);
    let row = |app: &App| app.selected_session_row().map(|s| s.session.name.clone());
    let name = |app: &App| app.selected_session().map(|s| s.session.name.clone());

    let cmds = click_on(&mut app, "claude · started 10:00", tree);
    assert_eq!(selected(&app), "bdtest-hkd.2");
    assert_eq!(row(&app).as_deref(), Some("bdm-bdtest-hkd_2"));
    assert!(!starts_something(&cmds));
    assert!(app.focus.is_none(), "a click gives no focus");
    click_on(&mut app, "claude · started 10:02", tree);
    assert_eq!(row(&app).as_deref(), Some("bdm-bdtest-hkd_2-2"));
    assert_eq!(name(&app).as_deref(), Some("bdm-bdtest-hkd_2-2"));

    // The bead row keeps its own session: the running one.
    click_on(&mut app, "bdtest-hkd.2", tree);
    assert_eq!(row(&app), None);
    assert_eq!(name(&app).as_deref(), Some("bdm-bdtest-hkd_2"));
}

#[test]
fn a_click_on_the_other_tab_changes_the_view() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.2");
    assert_eq!(app.right_view(), PanelView::Agent);
    click_title(&mut app, "Details");
    assert_eq!(app.right_view(), PanelView::Details);
    let agent = locate(&app, "Agent", title_row(&app));
    let details = locate(&app, "Details", title_row(&app));
    let (_, y) = locate(&app, "bdtest-hkd.2 · Session store", title_row(&app));
    let places = [
        (details, "the current tab"),
        ((agent.0 + 6, agent.1), "the tab separator"),
        ((right_area(&app).x, y), "the panel title"),
    ];
    for (at, place) in places {
        app.take_dirty();
        assert!(click(&mut app, at).is_empty(), "{place}");
        assert!(!app.take_dirty(), "{place}");
        assert_eq!(app.right_view(), PanelView::Details, "{place}");
    }
    let cmds = click(&mut app, (agent.0 + 4, agent.1));
    assert_eq!(app.right_view(), PanelView::Agent, "the last column");
    assert!(app.focus.is_none(), "the other tab gives no focus");
    assert!(inputs(&cmds).is_empty());

    // Without an agent, the click gives the message of Tab.
    select(&mut app, "bdtest-k2m");
    click_title(&mut app, "Agent");
    assert_eq!(app.right_view(), PanelView::Details);
    assert_eq!(
        flash_text(&app),
        "No agent on bdtest-k2m. Press t to start one."
    );
}

#[test]
fn the_narrow_layout_sends_the_mouse_to_the_visible_panel() {
    let mut app = loaded(80, 24);
    let tree = tree_area(&app);
    let row = locate(&app, "bdtest-hkd.1", tree);
    let other = locate(&app, "bdtest-hkd.3", tree);
    click(&mut app, row);
    assert_eq!(selected(&app), "bdtest-hkd.1");
    wheel(&mut app, true, row);
    assert_eq!(selected(&app), "bdtest-hkd.2");
    wheel(&mut app, false, (tree.x, tree.bottom() - 1));
    assert_eq!(selected(&app), "bdtest-hkd.1");

    update(&mut app, key(KeyCode::Tab));
    assert_eq!(app.panel, Panel::Right);
    assert_eq!(app.right_view(), PanelView::Agent);
    wheel(&mut app, true, row);
    assert_eq!(app.agent_scroll, 3, "the wheel scrolls the right panel");
    assert_eq!(selected(&app), "bdtest-hkd.1");
    wheel(&mut app, false, row);
    assert_eq!(app.agent_scroll, 0);

    click_title(&mut app, "Details");
    assert_eq!(app.right_view(), PanelView::Details);
    assert_eq!(app.panel, Panel::Right);
    assert!(click(&mut app, other).is_empty());
    assert_eq!(selected(&app), "bdtest-hkd.1", "the tree is not visible");
    update(&mut app, key(KeyCode::Tab));
    assert_eq!(app.panel, Panel::Tree, "the view changed on this visit");

    // A click in the Agent view of the right panel gives the live focus.
    update(&mut app, key(KeyCode::Tab));
    click_title(&mut app, "Agent");
    click(&mut app, other);
    assert_eq!(
        app.focus.as_ref().map(|f| f.name.as_str()),
        Some("bdm-bdtest-hkd_1")
    );
    assert_eq!(app.panel, Panel::Right);
}

#[tokio::test]
async fn the_wheel_scrolls_the_details_view_three_lines() {
    let mut app = loaded(120, 10);
    select(&mut app, "bdtest-hkd.2");
    update(&mut app, key(KeyCode::Tab));
    let client = FakeBeadsClient::with_beads(beads());
    update(&mut app, testutil::detail(&client, "bdtest-hkd.2").await);
    let max = app.detail_max_scroll();
    assert!(max > 6, "{max}");
    let right = right_area(&app);
    let at = (right.x + 4, right.y + 4);
    wheel(&mut app, false, at);
    assert_eq!(app.detail_scroll, 3);
    wheel(&mut app, false, (right.right(), 0));
    assert_eq!(app.detail_scroll, 6, "the title row is in the panel");
    wheel(&mut app, true, at);
    assert_eq!(app.detail_scroll, 3);
    for _ in 0..20 {
        wheel(&mut app, false, at);
    }
    assert_eq!(app.detail_scroll, max);
    assert_eq!(selected(&app), "bdtest-hkd.2");
}

#[test]
fn the_wheel_scrolls_the_pane_history_and_pages_an_alternate_screen() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.1");
    let right = right_area(&app);
    let at = (right.x + 10, right.y + 10);
    wheel(&mut app, true, at);
    wheel(&mut app, true, at);
    assert_eq!(app.agent_scroll, 6);
    let cmds = wheel(&mut app, false, at);
    assert_eq!(app.agent_scroll, 3);
    assert!(inputs(&cmds).is_empty());
    wheel(&mut app, false, at);
    assert_eq!(app.agent_scroll, 0);

    update(
        &mut app,
        Msg::PaneFrame {
            name: "bdm-bdtest-hkd_1".to_owned(),
            scrollback: 0,
            text: Text::raw("> hi"),
            cursor: None,
            alternate: true,
            history: None,
            mouse: false,
        },
    );
    let mut send = |up: bool| inputs(&wheel(&mut app, up, at));
    assert!(send(true).is_empty());
    assert!(send(true).is_empty());
    assert_eq!(send(true), [key_input("PPage")]);
    assert!(send(true).is_empty());
    assert!(send(false).is_empty(), "a new direction counts from 1");
    assert!(send(false).is_empty());
    assert_eq!(send(false), [key_input("NPage")]);
    assert_eq!(app.agent_scroll, 0, "the pane has no history");
    assert!(app.pane_scrolled.contains("bdm-bdtest-hkd_1"));

    // A new selection starts the count again.
    wheel(&mut app, true, at);
    wheel(&mut app, true, at);
    press(&mut app, 'k');
    press(&mut app, 'j');
    assert_eq!(selected(&app), "bdtest-hkd.1");
    assert!(inputs(&wheel(&mut app, true, at)).is_empty());
    assert!(inputs(&wheel(&mut app, true, at)).is_empty());
    assert_eq!(inputs(&wheel(&mut app, true, at)), [key_input("PPage")]);
}

#[test]
fn the_wheel_goes_to_an_alternate_screen_that_reads_the_mouse() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.1");
    update(
        &mut app,
        Msg::PaneFrame {
            name: "bdm-bdtest-hkd_1".to_owned(),
            scrollback: 0,
            text: Text::raw("> hi"),
            cursor: None,
            alternate: true,
            history: None,
            mouse: true,
        },
    );
    let pane = pane_area(right_area(&app));
    let at = (pane.x + 10, pane.y + 4);
    // One wheel event for each wheel event, at the pane cell below the
    // mouse.
    assert_eq!(
        inputs(&wheel(&mut app, true, at)),
        [input::wheel(true, 10, 4)]
    );
    assert_eq!(
        inputs(&wheel(&mut app, false, at)),
        [input::wheel(false, 10, 4)]
    );
    assert_eq!(app.agent_scroll, 0, "the pane has no history");
    assert!(app.pane_scrolled.contains("bdm-bdtest-hkd_1"));
    // The status line above the pane gives the first pane row.
    let status = (pane.x + 3, pane.y - 1);
    assert_eq!(
        inputs(&wheel(&mut app, true, status)),
        [input::wheel(true, 3, 0)]
    );
}

#[test]
fn the_wheel_scrolls_the_help_and_clicks_do_nothing() {
    let mut app = loaded(120, 30);
    press(&mut app, '?');
    update(&mut app, key(KeyCode::Tab));
    let help_scroll = |app: &App| match app.overlay {
        Some(Overlay::Help { scroll, .. }) => scroll,
        _ => panic!("the help is not open"),
    };
    wheel(&mut app, false, (60, 10));
    assert_eq!(help_scroll(&app), 3);
    wheel(&mut app, false, (0, 29));
    assert_eq!(help_scroll(&app), 6, "the wheel works at each position");
    wheel(&mut app, true, (60, 10));
    assert_eq!(help_scroll(&app), 3);
    assert!(click(&mut app, (60, 10)).is_empty());
    assert_eq!(help_scroll(&app), 3);
    for _ in 0..50 {
        wheel(&mut app, false, (60, 10));
    }
    assert_eq!(help_scroll(&app), help::max_scroll(&app, "", true));
}

#[test]
fn the_live_focus_takes_the_wheel_over_the_right_panel_and_a_click_on_the_tree() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.1");
    update(&mut app, key(KeyCode::Enter));
    assert!(app.focus.is_some());
    let tree = tree_area(&app);
    let other = locate(&app, "bdtest-hkd.3", tree);
    assert!(find(&app, "Details", title_row(&app)).is_none(), "no tabs");
    let right = right_area(&app);
    let tab = (right.right() - 3, 0);
    let at = (right.x + 10, right.y + 10);
    let status = app.areas().status;
    app.take_dirty();
    assert!(wheel(&mut app, true, other).is_empty());
    assert!(click(&mut app, tab).is_empty());
    assert!(click(&mut app, at).is_empty());
    assert!(click(&mut app, (status.x + 2, status.y)).is_empty());
    assert!(!app.take_dirty());
    assert_eq!(selected(&app), "bdtest-hkd.1");
    assert_eq!(app.right_view(), PanelView::Agent);

    wheel(&mut app, true, at);
    assert_eq!(app.agent_scroll, 3);
    assert!(app.focus.is_some());
    // Input brings the view back to the live end.
    update(&mut app, key(KeyCode::Char('x')));
    assert_eq!(app.agent_scroll, 0);

    // A click on a row of the tree ends the focus and selects the row.
    let cmds = click(&mut app, other);
    assert!(app.focus.is_none());
    assert!(inputs(&cmds).is_empty(), "the agent gets no input");
    assert_eq!(selected(&app), "bdtest-hkd.3");
    assert_eq!(flash_text(&app), "", "no message");

    // A click on an empty place of the tree also ends the focus.
    select(&mut app, "bdtest-hkd.1");
    update(&mut app, key(KeyCode::Enter));
    assert!(app.focus.is_some());
    app.take_dirty();
    click(&mut app, (tree.x + 5, tree.bottom() - 1));
    assert!(app.take_dirty());
    assert!(app.focus.is_none());
    assert_eq!(selected(&app), "bdtest-hkd.1");
    assert_eq!(app.right_view(), PanelView::Agent);
}

#[test]
fn a_click_in_the_agent_view_gives_the_live_focus() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.2");
    assert_eq!(app.right_view(), PanelView::Agent);
    let right = right_area(&app);
    let at = (right.x + 10, right.y + 10);
    let focused = |app: &App| app.focus.as_ref().map(|f| f.name.clone());
    let tree = tree_area(&app);

    let cmds = click(&mut app, at);
    assert_eq!(focused(&app).as_deref(), Some("bdm-bdtest-hkd_2"));
    assert!(!starts_something(&cmds));
    assert_eq!(selected(&app), "bdtest-hkd.2");
    update(&mut app, ctrl('q'));
    assert!(app.focus.is_none());

    // The current tab is a part of the panel.
    click_title(&mut app, "Agent");
    assert_eq!(focused(&app).as_deref(), Some("bdm-bdtest-hkd_2"));
    update(&mut app, ctrl('q'));

    // The Details view has no focus.
    click_title(&mut app, "Details");
    app.take_dirty();
    assert!(click(&mut app, at).is_empty());
    assert!(!app.take_dirty());
    assert!(app.focus.is_none());
    click_title(&mut app, "Agent");

    // A terminal row gives the focus to the terminal.
    update(&mut app, Msg::Terminals(testutil::terminals()));
    click_on(&mut app, "$ node", tree);
    click(&mut app, at);
    assert_eq!(
        focused(&app).as_deref(),
        Some("bdmsh-bdm-bdtest-hkd_2-1a2b3c4d")
    );
    update(&mut app, ctrl('q'));

    // A click does not start or resume an agent.
    let exited = session("bdtest-k2m", AgentStatus::Exited { code: Some(0) });
    let list = vec![exited, session("bdtest-hkd.2", AgentStatus::Running)];
    update(&mut app, Msg::Sessions(Arc::new(list)));
    select(&mut app, "bdtest-k2m");
    assert_eq!(app.right_view(), PanelView::Agent);
    let cmds = click(&mut app, at);
    assert!(app.focus.is_none());
    assert!(!starts_something(&cmds));
    assert_eq!(
        flash_text(&app),
        "The agent on bdtest-k2m exited. Press r to resume it."
    );
    click_on(&mut app, "Start in the project root", tree);
    assert_eq!(app.right_view(), PanelView::Agent);
    app.take_dirty();
    assert!(click(&mut app, at).is_empty());
    assert!(!app.take_dirty());
    assert!(app.focus.is_none());
}

#[test]
fn dialogs_other_than_the_help_take_no_mouse_events() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.2");
    let tree = tree_area(&app);
    let row = locate(&app, "bdtest-k2m", tree);
    let right = right_area(&app);
    for open in ['/', 'q', 'm', 'C'] {
        press(&mut app, open);
        assert!(app.overlay.is_some(), "{open}");
        app.take_dirty();
        for at in [row, (right.x + 5, right.y + 5)] {
            assert!(click(&mut app, at).is_empty());
            assert!(wheel(&mut app, true, at).is_empty());
            assert!(wheel(&mut app, false, at).is_empty());
        }
        assert!(!app.take_dirty(), "{open}");
        assert_eq!(selected(&app), "bdtest-hkd.2");
        update(&mut app, key(KeyCode::Esc));
        assert!(app.overlay.is_none(), "{open}");
    }
}

#[test]
fn moves_other_buttons_and_drags_without_a_press_have_no_effect() {
    let mut app = loaded(120, 30);
    let row = locate(&app, "bdtest-k2m", tree_area(&app));
    app.take_dirty();
    for kind in [
        MouseEventKind::Moved,
        MouseEventKind::Drag(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
        MouseEventKind::Down(MouseButton::Right),
        MouseEventKind::Down(MouseButton::Middle),
        MouseEventKind::ScrollLeft,
        MouseEventKind::ScrollRight,
    ] {
        assert!(update(&mut app, mouse(kind, row)).is_empty(), "{kind:?}");
        assert!(!app.take_dirty(), "{kind:?}");
    }
    assert_eq!(selected(&app), "bdtest-hkd");

    // The screen is too small to draw: no panel is on the screen.
    let mut app = loaded(20, 6);
    app.take_dirty();
    assert!(click(&mut app, (3, 4)).is_empty());
    assert!(wheel(&mut app, false, (3, 4)).is_empty());
    assert!(!app.take_dirty());
}

/// Opens the Details view of bdtest-hkd.2 with its description.
async fn details(width: u16, height: u16) -> App {
    let mut app = loaded(width, height);
    select(&mut app, "bdtest-hkd.2");
    update(&mut app, key(KeyCode::Tab));
    let client = FakeBeadsClient::with_beads(beads());
    update(&mut app, testutil::detail(&client, "bdtest-hkd.2").await);
    app
}

#[tokio::test]
async fn a_drag_selects_text_and_the_release_copies_it() {
    let mut app = details(120, 30).await;
    let right = right_area(&app);
    let (x, y) = locate(&app, "Store the", right);
    assert!(click(&mut app, (x, y)).is_empty());
    assert!(reversed(&app).is_empty(), "a press selects nothing");
    app.take_dirty();
    assert!(drag(&mut app, (x + 8, y)).is_empty());
    assert!(app.take_dirty());
    let cells: Vec<(u16, u16)> = (x..=x + 8).map(|cx| (cx, y)).collect();
    assert_eq!(reversed(&app), cells);
    let cmds = release(&mut app, (x + 8, y));
    assert_eq!(copied(&cmds), ["Store the"]);
    assert!(app.selection.is_none());
    assert!(app.take_dirty());
    assert!(reversed(&app).is_empty());
    assert_eq!(selected(&app), "bdtest-hkd.2");
    assert_eq!(app.right_view(), PanelView::Details);
}

#[tokio::test]
async fn a_selection_stays_in_the_content_area_of_its_panel() {
    let mut app = details(120, 30).await;
    let right = right_area(&app);
    let areas = app.areas();
    let border = app.screen.right() - 1;

    // Past the right border: the rows go to the end of the panel content.
    let start = locate(&app, "Description", right);
    let (_, ttl) = locate(&app, "• a TTL", right);
    click(&mut app, start);
    drag(&mut app, (border, ttl));
    assert!(
        reversed(&app)
            .iter()
            .all(|&(x, _)| right.x <= x && x < right.right())
    );
    let cmds = release(&mut app, (border, ttl));
    assert_eq!(
        copied(&cmds),
        ["Description\nStore the sessions in redis.\n\n• one key per session\n• a TTL of 24h"]
    );

    // Into the tree panel: the row starts at the left side of the content.
    let redis = locate(&app, "redis", right);
    let (_, key_row) = locate(&app, "• one key", right);
    click(&mut app, redis);
    drag(&mut app, (areas.separator.unwrap() - 3, key_row));
    let cmds = release(&mut app, (5, key_row));
    assert_eq!(
        cmds,
        [Cmd::Copy {
            text: "redis.\n\n•".to_owned(),
            label: "3 lines".to_owned(),
            feature: Feature::ScreenCopyText,
        }]
    );

    // Below the panel: the selection goes to the end of the last row. The
    // empty rows at the end are not in the copy.
    let tests = locate(&app, "1. Tests", right);
    click(&mut app, tests);
    drag(&mut app, (10, areas.status.y));
    let last = (right.right() - 1, right.bottom() - 1);
    assert_eq!(reversed(&app).last(), Some(&last));
    let cmds = release(&mut app, (10, areas.status.y));
    assert_eq!(copied(&cmds), ["1. Tests pass\n2. No data loss"]);

    // Above the panel: the selection goes to the start of the first row.
    let (_, labels) = locate(&app, "labels", right);
    click(&mut app, (right.x + 3, labels));
    drag(&mut app, (right.x + 20, 0));
    let cmds = release(&mut app, (right.x + 20, 0));
    assert_eq!(
        copied(&cmds),
        ["bdtest-hkd.2 · task · ◐ in progress · P2 · alice\nlabe"]
    );
}

#[test]
fn a_drag_in_the_tree_selects_text_of_the_tree_only() {
    let mut app = loaded(120, 30);
    let tree = tree_area(&app);
    let at = locate(&app, "bdtest-hkd.1", tree);
    click(&mut app, at);
    assert_eq!(selected(&app), "bdtest-hkd.1", "the press selects the bead");
    let right = right_area(&app);
    drag(&mut app, (right.x + 10, at.1));
    let cmds = release(&mut app, (right.x + 10, at.1));
    assert_eq!(copied(&cmds), ["bdtest-hkd.1  Login form          4m"]);
    assert_eq!(selected(&app), "bdtest-hkd.1");
}

#[test]
fn the_live_focus_takes_the_selection_in_the_right_panel() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.1");
    update(
        &mut app,
        Msg::PaneFrame {
            name: "bdm-bdtest-hkd_1".to_owned(),
            scrollback: 0,
            text: Text::raw("hello world\n> "),
            cursor: None,
            alternate: false,
            history: None,
            mouse: false,
        },
    );
    update(&mut app, key(KeyCode::Enter));
    assert!(app.focus.is_some());
    let (x, y) = locate(&app, "world", right_area(&app));
    assert!(click(&mut app, (x, y)).is_empty());
    assert!(drag(&mut app, (x + 4, y)).is_empty());
    let cmds = release(&mut app, (x + 4, y));
    assert_eq!(
        cmds,
        [Cmd::Copy {
            text: "world".to_owned(),
            label: "1 line".to_owned(),
            feature: Feature::ScreenCopyText,
        }],
        "no input to the agent"
    );
    assert!(app.focus.is_some());
}

#[tokio::test]
async fn a_click_or_an_empty_selection_copies_nothing() {
    let mut app = details(120, 30).await;
    let right = right_area(&app);
    let (x, y) = locate(&app, "Store the", right);

    // A click: the press and the release are on the same cell.
    click(&mut app, (x, y));
    app.take_dirty();
    assert!(drag(&mut app, (x, y)).is_empty());
    assert!(app.selection.as_ref().is_some_and(|s| !s.is_active()));
    assert!(release(&mut app, (x, y)).is_empty());
    assert!(!app.take_dirty());
    assert!(app.selection.is_none());
    assert!(
        release(&mut app, (x, y)).is_empty(),
        "a release without a press"
    );
    assert!(
        drag(&mut app, (x + 3, y)).is_empty(),
        "a drag without a press"
    );
    assert!(!app.take_dirty());

    // Only spaces: the highlight goes away, and nothing is copied.
    let blank = (right.x + 10, right.bottom() - 3);
    click(&mut app, blank);
    drag(&mut app, (blank.0 + 5, blank.1 + 1));
    assert!(!reversed(&app).is_empty());
    app.take_dirty();
    assert!(release(&mut app, blank).is_empty());
    assert!(app.take_dirty());
    assert!(reversed(&app).is_empty());
}

#[tokio::test]
async fn a_dialog_a_resize_or_a_new_press_ends_the_selection() {
    let mut app = details(120, 30).await;
    let right = right_area(&app);
    let (x, y) = locate(&app, "Store the", right);

    click(&mut app, (x, y));
    drag(&mut app, (x + 4, y));
    press(&mut app, '?');
    app.take_dirty();
    drag(&mut app, (x + 6, y));
    assert!(app.selection.is_none());
    assert!(app.take_dirty());
    assert!(release(&mut app, (x + 6, y)).is_empty());
    update(&mut app, key(KeyCode::Esc));

    click(&mut app, (x, y));
    drag(&mut app, (x + 4, y));
    update(&mut app, Msg::Resize(120, 30));
    assert!(app.selection.is_none());
    assert!(release(&mut app, (x + 4, y)).is_empty());

    // A press after a lost release starts a new selection.
    click(&mut app, (x, y));
    drag(&mut app, (x + 4, y));
    app.take_dirty();
    assert!(click(&mut app, (x, y + 2)).is_empty());
    assert!(app.take_dirty(), "the old highlight goes away");
    assert!(reversed(&app).is_empty());
    drag(&mut app, (x + 2, y + 2));
    let cmds = release(&mut app, (x + 2, y + 2));
    assert_eq!(copied(&cmds), ["• o"]);
}

#[test]
fn a_drag_of_the_separator_changes_the_tree_width_and_the_pane_size() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.2");
    assert_eq!(app.right_view(), PanelView::Agent);
    assert_eq!(separator(&app), 48);
    assert_eq!(
        separator_color(&app, 10),
        Some(theme::ACCENT),
        "the tree is active"
    );
    let before = app.pane_size();
    app.take_dirty();
    assert!(click(&mut app, (48, 10)).is_empty());
    assert!(app.separator_drag());
    assert!(app.take_dirty());
    assert_eq!(separator_color(&app, 10), Some(theme::ACCENT_BRIGHT));

    // The pane of the shown session gets the new size.
    let cmds = drag(&mut app, (60, 12));
    assert_eq!(app.tree_percent, 50);
    assert_eq!(separator(&app), 60);
    assert_eq!(locate(&app, "┬", title_row(&app)), (60, 0));
    assert_eq!(app.pane_size(), (before.0 - 12, before.1));
    assert_eq!(pane_sizes(&cmds), [app.pane_size()]);
    assert!(saves(&cmds).is_empty(), "the save waits for the release");
    app.take_dirty();
    assert!(drag(&mut app, (60, 3)).is_empty(), "the same column");
    assert!(!app.take_dirty());

    // The drag keeps the minimum widths of the panels.
    drag(&mut app, (119, 12));
    assert_eq!(separator(&app), 120 - layout::MIN_RIGHT_WIDTH);
    assert_eq!(app.tree_percent, 67);
    drag(&mut app, (0, 29));
    assert_eq!(separator(&app), layout::MIN_TREE_WIDTH);
    assert_eq!(app.tree_percent, 27);
    let cmds = drag(&mut app, (45, 12));
    assert_eq!(separator(&app), 45);
    assert_eq!(pane_sizes(&cmds), [(before.0 + 3, before.1)]);

    // The release saves the width at once and ends the drag.
    app.take_dirty();
    let cmds = release(&mut app, (45, 12));
    let state = testutil::ui_state(38, 40);
    assert_eq!(saves(&cmds), [state]);
    assert!(!app.separator_drag());
    assert!(app.take_dirty());
    assert_eq!(separator_color(&app, 10), Some(theme::ACCENT));
    assert!(drag(&mut app, (70, 12)).is_empty());
    assert_eq!(separator(&app), 45);
    let later = clock() + chrono::TimeDelta::seconds(5);
    assert!(saves(&update(&mut app, Msg::Tick(later))).is_empty());
}

#[test]
fn only_a_press_on_the_separator_starts_a_drag() {
    let mut app = loaded(120, 30);
    let areas = app.areas();
    for row in [0, 10, areas.rule] {
        assert!(click(&mut app, (48, row)).is_empty());
        assert!(app.separator_drag(), "{row}");
        let cmds = release(&mut app, (48, row));
        assert!(cmds.is_empty(), "no change, no save: {cmds:?}");
        assert!(!app.separator_drag());
    }
    let row = locate(&app, "bdtest-k2m", tree_area(&app));
    let right = right_area(&app);
    for at in [row, (right.x, 10), (48, areas.status.y), (47, 10), (49, 10)] {
        click(&mut app, at);
        assert!(!app.separator_drag(), "{at:?}");
        assert!(drag(&mut app, (60, 10)).is_empty(), "{at:?}");
        release(&mut app, (60, 10));
    }
    assert_eq!(separator(&app), 48);
    assert_eq!(app.tree_percent, 40);
}

#[test]
fn a_press_ends_a_drag_without_a_release() {
    let mut app = loaded(120, 30);
    click(&mut app, (48, 10));
    drag(&mut app, (60, 10));
    // The release came outside the terminal window, and bdm did not get it.
    let status = app.areas().status.y;
    app.take_dirty();
    assert!(click(&mut app, (60, status)).is_empty());
    assert!(!app.separator_drag());
    assert!(app.take_dirty(), "the separator loses the accent color");
    assert!(drag(&mut app, (70, 10)).is_empty());
    assert_eq!(separator(&app), 60);

    // The tick saves the width.
    let tick = |app: &mut App, seconds| {
        let now = clock() + chrono::TimeDelta::seconds(seconds);
        saves(&update(app, Msg::Tick(now)))
    };
    assert!(tick(&mut app, 1).is_empty());
    let state = testutil::ui_state(50, 40);
    assert_eq!(tick(&mut app, 2), [state]);
}

#[test]
fn the_narrow_layout_the_live_focus_and_dialogs_stop_the_drag() {
    let mut app = loaded(80, 24);
    assert_eq!(app.areas().separator, None);
    for column in [31, 32, 33] {
        click(&mut app, (column, 10));
        assert!(!app.separator_drag());
        drag(&mut app, (60, 10));
    }
    assert_eq!(app.tree_percent, 40);

    // A drag ends when the screen becomes narrow.
    let mut app = loaded(120, 30);
    click(&mut app, (48, 10));
    update(&mut app, Msg::Resize(80, 24));
    assert!(drag(&mut app, (60, 10)).is_empty());
    update(&mut app, Msg::Resize(120, 30));
    drag(&mut app, (60, 10));
    assert_eq!(separator(&app), 60);
    release(&mut app, (60, 10));

    // A dialog stops the drag until the release.
    click(&mut app, (60, 10));
    press(&mut app, '?');
    assert!(drag(&mut app, (70, 10)).is_empty());
    let cmds = release(&mut app, (70, 10));
    assert!(saves(&cmds).is_empty());
    assert!(!app.separator_drag());
    update(&mut app, key(KeyCode::Esc));
    press(&mut app, '/');
    assert!(click(&mut app, (60, 10)).is_empty());
    assert!(!app.separator_drag());
    update(&mut app, key(KeyCode::Esc));

    // The live focus takes no press on the separator.
    select(&mut app, "bdtest-hkd.1");
    update(&mut app, key(KeyCode::Enter));
    assert!(app.focus.is_some());
    assert!(click(&mut app, (60, 10)).is_empty());
    assert!(!app.separator_drag());
    assert!(drag(&mut app, (70, 10)).is_empty());
    assert_eq!(separator(&app), 60);
}

/// Sends the scroll timer of a drag past an edge until the panel stops.
/// Returns the number of the ticks that changed the state.
fn edge_ticks(app: &mut App, max: usize) -> usize {
    let mut changed = 0;
    for _ in 0..max {
        if !app.edge_scroll_due() {
            break;
        }
        update(app, Msg::EdgeScroll);
        if !app.take_dirty() {
            break;
        }
        changed += 1;
    }
    changed
}

/// The rows of `area` on the drawn screen, without the spaces at the end.
fn rows(app: &App, area: Rect) -> Vec<String> {
    let buf = screen(app);
    (area.y..area.bottom())
        .map(|y| {
            let row: String = (area.x..area.right())
                .map(|x| buf[(x, y)].symbol())
                .collect();
            row.trim_end().to_owned()
        })
        .collect()
}

#[tokio::test]
async fn a_move_without_a_button_ends_a_selection_that_lost_its_release() {
    let mut app = details(120, 14).await;
    let right = right_area(&app);
    let start = locate(&app, "Description", right);
    let below = (right.x + 5, app.areas().status.y);
    click(&mut app, start);
    drag(&mut app, below);
    assert!(app.edge_scroll_due());
    app.take_dirty();

    // The release happened outside the window: the next event is a move.
    let cmds = update(
        &mut app,
        mouse(MouseEventKind::Moved, (right.x + 5, right.y + 2)),
    );
    assert!(copied(&cmds).is_empty());
    assert!(app.selection.is_none());
    assert!(!app.edge_scroll_due(), "the timer stops");
    assert!(app.take_dirty(), "the highlight goes away");
    assert!(reversed(&app).is_empty());
}

#[tokio::test]
async fn a_drag_past_the_bottom_edge_scrolls_the_details_view_and_copies_all_lines() {
    let mut app = details(120, 14).await;
    let right = right_area(&app);
    assert_eq!(app.detail_max_scroll(), 4, "the view hides 4 lines");
    assert!(find(&app, "No data loss", right).is_none());
    let start = locate(&app, "Description", right);
    click(&mut app, start);
    assert!(!app.edge_scroll_due(), "a press does not scroll");

    // Below the panel: the end goes to the end of the last row, and the
    // timer scrolls the view to its end.
    let below = (right.x + 5, app.areas().status.y);
    drag(&mut app, below);
    assert!(app.edge_scroll_due());
    assert_eq!(app.detail_scroll, 0, "only the timer scrolls");
    app.take_dirty();
    assert_eq!(edge_ticks(&mut app, 20), 4, "one line in each tick");
    assert_eq!(app.detail_scroll, 4);
    assert!(app.edge_scroll_due(), "the drag is still past the edge");
    update(&mut app, Msg::EdgeScroll);
    assert!(!app.take_dirty(), "the end of the document");

    // The press scrolled up 4 rows with its text. The last row is selected.
    let (_, row) = locate(&app, "Description", right);
    assert_eq!(row, start.1 - 4);
    let (x, y) = locate(&app, "No data loss", right);
    assert!(reversed(&app).contains(&(x, y)));
    assert_eq!(reversed(&app).first(), Some(&(start.0, row)));
    let cmds = release(&mut app, below);
    assert_eq!(
        copied(&cmds),
        [concat!(
            "Description\n",
            "Store the sessions in redis.\n",
            "\n",
            "• one key per session\n",
            "• a TTL of 24h\n",
            "\n",
            "Acceptance criteria\n",
            "1. Tests pass\n",
            "2. No data loss",
        )]
    );
    assert!(!app.edge_scroll_due());
    assert_eq!(
        app.detail_scroll, 4,
        "the view stays at the scroll position"
    );
}

#[tokio::test]
async fn a_drag_past_the_top_edge_scrolls_the_details_view_up() {
    let mut app = details(120, 14).await;
    let right = right_area(&app);
    app.detail_scroll = 4;
    let (x, y) = locate(&app, "Description", right);
    click(&mut app, (x + 3, y));
    // The wheel during the drag also keeps the selection on its text.
    drag(&mut app, (x + 5, y));
    wheel(&mut app, true, (x, y));
    assert_eq!(app.detail_scroll, 1);
    assert_eq!(
        reversed(&app),
        [(x + 3, y + 3), (x + 4, y + 3), (x + 5, y + 3)]
    );

    drag(&mut app, (x, 0));
    assert_eq!(edge_ticks(&mut app, 20), 1);
    assert_eq!(app.detail_scroll, 0);
    let cmds = release(&mut app, (x, 0));
    let text = copied(&cmds)[0];
    assert!(
        text.starts_with("bdtest-hkd.2 · task · ◐ in progress · P2 · alice\nlabels  backend\n"),
        "{text}"
    );
    assert!(text.ends_with("\n\nDesc"), "{text}");
}

#[tokio::test]
async fn a_new_row_or_view_ends_a_selection_in_the_right_panel() {
    let mut app = details(120, 14).await;
    let right = right_area(&app);
    let (x, y) = locate(&app, "Store the", right);
    click(&mut app, (x, y));
    drag(&mut app, (x + 4, y));
    press(&mut app, 'j');
    assert!(app.selection.is_none(), "another row");
    assert!(reversed(&app).is_empty());
    assert!(release(&mut app, (x + 4, y)).is_empty());

    press(&mut app, 'k');
    assert_eq!(selected(&app), "bdtest-hkd.2");
    let (x, y) = locate(&app, "Store the", right);
    click(&mut app, (x, y));
    drag(&mut app, (x + 4, y));
    update(&mut app, key(KeyCode::Tab));
    assert_eq!(app.right_view(), PanelView::Agent);
    assert!(app.selection.is_none(), "another view");
    assert!(release(&mut app, (x + 4, y)).is_empty());
}

#[test]
fn a_drag_past_the_edge_of_the_tree_does_not_scroll() {
    let mut app = loaded(120, 14);
    let tree = tree_area(&app);
    let at = locate(&app, "bdtest-hkd.1", tree);
    click(&mut app, at);
    let below = app.areas().status.y;
    drag(&mut app, (at.0, below));
    assert!(app.selection.as_ref().is_some_and(Selection::is_active));
    assert!(!app.edge_scroll_due());
    app.take_dirty();
    update(&mut app, Msg::EdgeScroll);
    assert!(!app.take_dirty());
}

const PANE: &str = "bdm-bdtest-hkd_1";

/// A frame of the pane of bdtest-hkd.1 with the pane lines `lines`: a
/// history line `hist <n>` for a negative line, else `line <n>`.
fn pane_frame(scrollback: u32, history: Option<u32>, lines: Range<i64>) -> Msg {
    let text: Vec<String> = lines
        .map(|n| {
            if n < 0 {
                format!("hist {}", -n)
            } else {
                format!("line {n}")
            }
        })
        .collect();
    Msg::PaneFrame {
        name: PANE.to_owned(),
        scrollback,
        text: Text::raw(text.join("\n")),
        cursor: None,
        alternate: false,
        history,
        mouse: false,
    }
}

/// The scroll back of the stream target.
fn stream_scrollback(app: &App) -> Option<u32> {
    app.stream.as_ref().map(|t| t.scrollback)
}

/// The Agent view of bdtest-hkd.1 with a pane of `height` lines.
fn agent_pane(height: u16) -> (App, Rect) {
    let mut app = loaded(120, height + 5);
    select(&mut app, "bdtest-hkd.1");
    assert_eq!(app.right_view(), PanelView::Agent);
    let pane = pane_area(right_area(&app));
    let lines = i64::from(pane.height);
    update(&mut app, pane_frame(0, None, 0..lines));
    assert_eq!(stream_scrollback(&app), Some(0));
    (app, pane)
}

#[test]
fn a_drag_past_the_top_edge_scrolls_the_pane_history() {
    let (mut app, pane) = agent_pane(8);
    assert_eq!(rows(&app, pane)[0], "line 0");
    let (x, y) = locate(&app, "line 2", pane);
    click(&mut app, (x + 3, y));
    // The status line of the Agent view is above the pane.
    drag(&mut app, (x + 3, pane.y - 1));
    assert!(app.edge_scroll_due());
    update(&mut app, Msg::EdgeScroll);
    assert_eq!(app.agent_scroll, 1);
    assert_eq!(stream_scrollback(&app), Some(1));
    // The next step waits for the frame of the history.
    update(&mut app, Msg::EdgeScroll);
    assert_eq!(app.agent_scroll, 1);
    assert_eq!(rows(&app, pane)[0], "line 0", "the old frame");

    update(&mut app, pane_frame(1, Some(2), -1..8));
    assert_eq!(rows(&app, pane)[..2], ["hist 1", "line 0"]);
    assert_eq!(
        reversed(&app).last(),
        Some(&(x + 3, y + 1)),
        "the press moved down"
    );
    update(&mut app, Msg::EdgeScroll);
    assert_eq!(app.agent_scroll, 2);
    update(&mut app, pane_frame(2, Some(2), -2..8));
    update(&mut app, Msg::EdgeScroll);
    assert_eq!(app.agent_scroll, 2, "the top of the history");
    assert_eq!(rows(&app, pane)[0], "hist 2");
    assert_eq!(reversed(&app).first(), Some(&(pane.x, pane.y)));

    let cmds = release(&mut app, (x + 3, pane.y - 1));
    assert_eq!(copied(&cmds), ["hist 2\nhist 1\nline 0\nline 1\nline"]);
    assert_eq!(stream_scrollback(&app), Some(2));
}

#[test]
fn a_drag_past_the_bottom_edge_scrolls_the_pane_to_the_live_end() {
    let (mut app, pane) = agent_pane(8);
    app.agent_scroll = 5;
    update(&mut app, Msg::Tick(clock()));
    assert_eq!(stream_scrollback(&app), Some(5));
    update(&mut app, pane_frame(5, Some(40), -5..8));
    assert_eq!(rows(&app, pane)[0], "hist 5");

    // The first press gives the live focus, and the pane goes to the live
    // end. The selection starts on the text that the screen then shows.
    let (x, y) = locate(&app, "hist 4", pane);
    click(&mut app, (x + 2, y));
    assert!(app.focus.is_some());
    assert_eq!(app.agent_scroll, 0);
    drag(&mut app, (x + 3, y));
    assert_eq!(copied(&release(&mut app, (x + 3, y))), ["ne"]);
    app.agent_scroll = 5;
    update(&mut app, Msg::Tick(clock()));
    update(&mut app, pane_frame(5, Some(40), -5..8));

    // With the live focus, a press keeps the scroll position.
    click(&mut app, (x + 2, y));
    assert_eq!(app.agent_scroll, 5);
    let below = (x, app.areas().status.y);
    drag(&mut app, below);
    update(&mut app, Msg::EdgeScroll);
    assert_eq!(app.agent_scroll, 4);
    assert_eq!(rows(&app, pane)[0], "hist 4", "the old frame has the line");
    assert_eq!(
        stream_scrollback(&app),
        Some(4),
        "the frame keeps the press"
    );
    update(&mut app, pane_frame(4, Some(40), -4..8));
    update(&mut app, Msg::EdgeScroll);
    assert_eq!(app.agent_scroll, 3);
    assert_eq!(rows(&app, pane)[0], "hist 3", "the press is above the pane");
    assert_eq!(stream_scrollback(&app), Some(4));
    assert_eq!(edge_ticks(&mut app, 20), 3, "the frame has the lines");
    assert_eq!(app.agent_scroll, 0, "the live end");
    assert_eq!(rows(&app, pane)[0], "line 0");
    assert_eq!(stream_scrollback(&app), Some(4));

    let cmds = release(&mut app, below);
    let lines: Vec<String> = (0..8).map(|n| format!("line {n}")).collect();
    assert_eq!(
        copied(&cmds),
        [format!(
            "st 4\nhist 3\nhist 2\nhist 1\n{}",
            lines.join("\n")
        )]
    );
    assert_eq!(stream_scrollback(&app), Some(0), "the live end again");
}

#[test]
fn a_pane_in_the_alternate_screen_does_not_scroll_for_a_drag() {
    let (mut app, pane) = agent_pane(8);
    update(
        &mut app,
        Msg::PaneFrame {
            name: PANE.to_owned(),
            scrollback: 0,
            text: Text::raw("full\nscreen"),
            cursor: None,
            alternate: true,
            history: None,
            mouse: false,
        },
    );
    let (x, y) = locate(&app, "screen", pane);
    click(&mut app, (x + 2, y));
    drag(&mut app, (x, pane.y - 1));
    update(&mut app, Msg::EdgeScroll);
    assert_eq!(app.agent_scroll, 0);
    assert!(app.stream.as_ref().is_some_and(|t| t.scrollback == 0));
    let cmds = release(&mut app, (x, pane.y - 1));
    assert_eq!(copied(&cmds), ["full\nscr"]);
}

#[test]
fn a_press_on_the_status_line_selects_the_screen_text() {
    let (mut app, pane) = agent_pane(8);
    let right = right_area(&app);
    click(&mut app, (right.x, right.y));
    drag(&mut app, (right.x + 5, pane.y));
    assert!(!app.edge_scroll_due());
    let cmds = release(&mut app, (right.x + 5, pane.y));
    let text = copied(&cmds)[0];
    assert!(text.ends_with("\nline 0"), "{text}");
}

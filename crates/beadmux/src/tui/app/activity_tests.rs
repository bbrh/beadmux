//! Focus, selection and clicks in Activity.

use beadmux_core::activity::Subject;
use ratatui::Terminal;
use ratatui::backend::TestBackend;

use super::*;
use crate::tui::testutil::{self, beads, clock, ctrl, key, loaded, press, with_prs};

fn enter(app: &mut App) {
    update(app, key(KeyCode::Enter));
}

fn focused(width: u16) -> App {
    let mut app = loaded(width, 24);
    press(&mut app, 'k');
    press(&mut app, 'k');
    assert!(app.activity_selected());
    enter(&mut app);
    assert!(app.activity.focus && app.right_has_keys() && app.right_visible());
    app
}

fn item(app: &App) -> String {
    match app.activity_subject().unwrap() {
        Subject::Bead(b) => b.id.to_string(),
        Subject::PullRequest { number, .. } => format!("#{number}"),
        Subject::Session(s) => s.session.name.clone(),
    }
}

fn click(app: &mut App, x: u16, y: u16) {
    update(
        app,
        Msg::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: x,
            row: y,
            modifiers: KeyModifiers::NONE,
        }),
    );
}

fn merge(head: &str) -> Msg {
    Msg::MergedPrs {
        scope: PrScope::Mine,
        result: Ok(vec![MergedPullRequest {
            number: 31,
            title: "Test".into(),
            url: String::new(),
            merged_at: clock(),
            author: "alice".into(),
            head: head.into(),
            cross_repository: false,
        }]),
    }
}

#[test]
fn the_focus_uses_the_exit_key_and_ends_on_a_selection_change() {
    for width in [120, 80] {
        for exit in [key(KeyCode::Esc), ctrl('q')] {
            let mut app = focused(width);
            update(&mut app, exit);
            assert!(!app.activity.focus && app.activity_selected());
            assert_eq!(app.right_visible(), width == 120);
            assert!(!app.right_has_keys());
        }
    }
    let mut init = testutil::init(120, 24);
    init.ui.focus_exit_key = "alt-0".into();
    let mut app = App::new(init);
    update(&mut app, Msg::BeadsLoaded(Ok(beads())));
    press(&mut app, 'k');
    press(&mut app, 'k');
    enter(&mut app);
    update(&mut app, ctrl('q'));
    assert!(app.activity.focus);
    update(
        &mut app,
        Msg::Key(KeyEvent::new(KeyCode::Char('0'), KeyModifiers::ALT)),
    );
    assert!(app.activity_selected() && !app.activity.focus);
    enter(&mut app);
    press(&mut app, 'G');
    assert!(!app.activity_selected() && !app.activity.focus);
}

#[test]
fn enter_reveals_beads_and_the_period_keys_still_work_in_the_focus() {
    let mut app = loaded(120, 24);
    press(&mut app, 'H');
    press(&mut app, 'k');
    press(&mut app, 'k');
    enter(&mut app);
    assert_eq!(item(&app), "bdtest-hkd.2");
    press(&mut app, 'j');
    assert_eq!(item(&app), "bdtest-k2m.1");
    press(&mut app, 'k');
    enter(&mut app);
    assert!(!app.activity.focus);
    assert_eq!(app.selected_id().unwrap().as_str(), "bdtest-hkd.2");
    assert!(app.tree_state.is_expanded(&BeadId::from("bdtest-hkd")));

    let mut app = focused(80);
    press(&mut app, 'v');
    assert_eq!(item(&app), "bdtest-a91");
    press(&mut app, '[');
    assert_eq!(item(&app), "bdtest-hkd");
    press(&mut app, ']');
    assert!(app.activity.focus && !app.filter.show_closed);
    enter(&mut app);
    assert_eq!(app.selected_id().unwrap().as_str(), "bdtest-a91");
    assert!(app.filter.show_closed && !app.activity.focus && !app.right_visible());
}

#[test]
fn the_filter_keeps_the_highlight_and_the_focus() {
    let mut app = focused(120);
    press(&mut app, '/');
    testutil::type_text(&mut app, "billing");
    enter(&mut app);
    enter(&mut app);
    assert_eq!(
        app.flash.as_ref().unwrap().text,
        "The filter of the tree hides bdtest-hkd.2."
    );
    assert!(app.activity.focus && app.activity_selected());
    assert_eq!(item(&app), "bdtest-hkd.2");
}

#[test]
fn a_new_group_does_not_move_the_highlight_and_enter_opens_the_pr_section() {
    let mut app = with_prs(120, 30);
    app.prs_open = false;
    app.select_activity();
    enter(&mut app);
    for _ in 0..4 {
        press(&mut app, 'j');
    }
    assert_eq!(item(&app), "#7");
    update(&mut app, merge("bead/bdtest-a91"));
    assert_eq!(item(&app), "#7");
    enter(&mut app);
    assert!(app.prs_open && !app.activity.focus);
    assert_eq!(app.project_row(), Some(ProjectRow::Pr));
    assert_eq!(app.selected_pr().unwrap().number(), 7);
}

#[test]
fn a_merge_without_a_pr_row_uses_its_bead_when_it_has_one() {
    for head in ["bead/bdtest-a91", "other"] {
        let mut app = with_prs(120, 30);
        app.select_activity();
        enter(&mut app);
        update(&mut app, merge(head));
        for _ in 0..4 {
            press(&mut app, 'j');
        }
        assert_eq!(item(&app), "#31");
        enter(&mut app);
        if head == "other" {
            assert!(app.activity.focus && app.flash.as_ref().unwrap().text.contains("#31"));
        } else {
            assert!(app.filter.show_closed && !app.activity.focus);
            assert_eq!(app.selected_id().unwrap().as_str(), "bdtest-a91");
        }
    }
}

#[test]
fn clicks_use_the_scrolled_rows_and_skip_the_headings() {
    let mut app = loaded(120, 12);
    let tree = app.areas().tree.unwrap();
    click(&mut app, tree.x + 2, tree.y + 2);
    assert!(app.activity_selected() && !app.activity.focus);
    let right = app.areas().right.unwrap();
    click(&mut app, right.x, right.y);
    assert!(app.activity.focus);
    click(&mut app, right.x, right.y + 2);
    assert_eq!(item(&app), "bdtest-k2m.1");
    let mut terminal = Terminal::new(TestBackend::new(120, 12)).unwrap();
    terminal
        .draw(|frame| {
            view::render(&app, frame);
        })
        .unwrap();
    let buffer = terminal.backend().buffer();
    assert_eq!(buffer[(right.x, right.y + 2)].bg, theme::SELECTION_BG);
    assert_eq!(buffer[(119, 3)].fg, theme::ACCENT);
    for _ in 0..8 {
        press(&mut app, 'j');
    }
    assert_eq!(item(&app), "bdm-bdtest-hkd_1");
    click(&mut app, right.x, right.bottom() - 3);
    assert_eq!(item(&app), "bdm-bdtest-hkd_1", "heading");
    click(&mut app, right.x, right.bottom() - 2);
    assert_eq!(item(&app), "bdm-bdtest-hkd_2");
    enter(&mut app);
    assert!(!app.activity.focus);
    assert_eq!(
        app.selected_session().unwrap().session.name,
        "bdm-bdtest-hkd_2"
    );
}

#[test]
fn a_session_selects_its_project_or_review_row() {
    for review in [false, true] {
        let mut app = loaded(120, 26);
        let mut session = testutil::session("", AgentStatus::Idle);
        session.session.name = "bdm-demo".into();
        if review {
            session.session.review = Some(beadmux_core::Review {
                number: 12,
                url: String::new(),
                head_oid: String::new(),
            });
        }
        update(&mut app, Msg::Sessions(Arc::new(vec![session])));
        update(&mut app, Msg::BeadsLoaded(Ok(Vec::new())));
        app.select_activity();
        enter(&mut app);
        assert_eq!(item(&app), "bdm-demo");
        enter(&mut app);
        assert!(!app.activity.focus);
        assert_eq!(app.selected_session().unwrap().session.name, "bdm-demo");
        if review {
            assert_eq!(app.selected_pr().unwrap().number(), 12);
        } else {
            assert_eq!(app.project_row(), Some(ProjectRow::Session));
        }
    }
}

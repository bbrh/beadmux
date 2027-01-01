//! Focus, highlight and tree selection in the Deployments panel.

use beadmux_core::deployments::{DeploymentState, Environment};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::style::Color;

use super::*;
use crate::tui::testutil::{self, beads, clock, ctrl, key, open_prs, press, select, sessions};

const LOGIN: &str = "bdm-bdtest-hkd_1";
const NO_LAST_PANE: &str = "No agent, terminal, Activity, Queue or Deployments to go back to.";

/// An app with a link, the beads and the sessions. `prs`: the pull request
/// section shows the pull requests of [`open_prs`].
fn linked(width: u16, height: u16, prs: bool) -> App {
    let mut init = testutil::init(width, height);
    init.deployments = Some(DeploymentsLink {
        project: Some("webapp".to_owned()),
    });
    if prs {
        init.ui.pull_requests = PrScope::Mine;
    }
    let mut app = App::new(init);
    update(&mut app, Msg::BeadsLoaded(Ok(beads())));
    update(&mut app, Msg::Sessions(sessions()));
    if prs {
        let result = Ok(open_prs());
        let scope = PrScope::Mine;
        update(&mut app, Msg::PullRequests { scope, result });
    }
    app
}

/// A preview deployment of `branch` that became ready. The creation was
/// `minutes` before [`clock`].
fn deployment(id: &str, branch: &str, minutes: i64) -> Deployment {
    let created_at = clock() - TimeDelta::minutes(minutes);
    Deployment {
        id: format!("dpl_{id}"),
        url: format!("https://webapp-{id}-example-team.vercel.app"),
        project: "webapp".to_owned(),
        state: DeploymentState::Ready,
        environment: Environment::Preview,
        current: false,
        created_at,
        building_at: Some(created_at + TimeDelta::seconds(1)),
        ready_at: Some(created_at + TimeDelta::seconds(53)),
        branch: Some(branch.to_owned()),
        branch_url: None,
        commit: Some(format!("{id}{}", "0".repeat(37))),
        commit_subject: Some(format!("Change {id}")),
        pull_request: None,
        creator: Some("alice".to_owned()),
    }
}

/// The current production deployment `p1`, then 5 preview deployments,
/// the newest first: `a1` to `a5`. The panel shows them on 8 lines: a
/// heading and `p1`, then a heading and the preview deployments. The
/// highlighted deployment has one more line.
fn list() -> Vec<Deployment> {
    let mut production = deployment("p1", "main", 120);
    production.environment = Environment::Production;
    production.current = true;
    let mut store = deployment("a1", "bead/bdtest-hkd.2", 10);
    store.pull_request = Some(7);
    let mut tokio = deployment("a3", "deps/tokio", 30);
    tokio.pull_request = Some(9);
    let mut gone = deployment("a4", "feat/gone", 40);
    gone.pull_request = Some(99);
    vec![
        production,
        store,
        deployment("a2", "bead/bdtest-hkd.1", 20),
        tokio,
        gone,
        deployment("a5", "bead/bdtest-a91", 50),
    ]
}

fn load(app: &mut App, list: Vec<Deployment>) {
    update(app, Msg::Deployments(Ok(list)));
}

fn enter(app: &mut App) {
    update(app, key(KeyCode::Enter));
}

/// Selects the Deployments row and gives the focus to the panel.
fn focus(app: &mut App) {
    app.select_deployments();
    enter(app);
    assert!(app.deployments.focus && app.right_has_keys() && app.right_visible());
}

/// An app with the deployments of [`list`] and the focus on the panel.
fn focused(width: u16, height: u16, prs: bool) -> App {
    let mut app = linked(width, height, prs);
    load(&mut app, list());
    focus(&mut app);
    app
}

/// The id of the highlighted deployment, or the text of the highlighted
/// heading.
fn item(app: &App) -> String {
    match app.highlighted_deployment() {
        Some(deployment) => deployment.id.clone(),
        None => band(app).join("\n"),
    }
}

/// The copies of `cmds`: the text of each one.
fn copies(cmds: Vec<Cmd>) -> Vec<String> {
    let text = |cmd| match cmd {
        Cmd::Copy { text, label, .. } => {
            assert_eq!(text, label);
            Some(text)
        }
        _ => None,
    };
    cmds.into_iter().filter_map(text).collect()
}

const PRODUCTION: &str = "▸ Production · 1";
const PREVIEW: &str = "▾ Preview · 5";

/// Moves the highlight to the deployment `id` with `j`.
fn go_to(app: &mut App, id: &str) {
    for _ in 0..20 {
        if item(app) == id {
            return;
        }
        press(app, 'j');
    }
    panic!("no item {id}");
}

fn selected(app: &App) -> &str {
    app.selected_id().map_or("", BeadId::as_str)
}

fn flash_text(app: &App) -> &str {
    app.flash.as_ref().map_or("", |flash| flash.text.as_str())
}

fn mouse(kind: MouseEventKind, column: u16, row: u16) -> Msg {
    Msg::Mouse(MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    })
}

fn click(app: &mut App, column: u16, row: u16) {
    let kind = MouseEventKind::Down(MouseButton::Left);
    update(app, mouse(kind, column, row));
}

fn alt_tab() -> Msg {
    Msg::Key(KeyEvent::new(KeyCode::Tab, KeyModifiers::ALT))
}

fn terminal(app: &App) -> Terminal<TestBackend> {
    let mut term = Terminal::new(TestBackend::new(app.screen.width, app.screen.height)).unwrap();
    term.draw(|frame| {
        view::render(app, frame);
    })
    .unwrap();
    term
}

fn draw(app: &App) -> String {
    terminal(app).backend().to_string()
}

/// The lines of the right panel, without the borders. Each line has its
/// text, the background color of its first cell and the color of its last
/// character.
fn panel(app: &App) -> Vec<(String, Color, Option<Color>)> {
    let right = app.areas().right.unwrap();
    let term = terminal(app);
    let buffer = term.backend().buffer();
    (right.y..right.bottom())
        .map(|y| {
            let cells: Vec<_> = (right.x..right.right()).map(|x| &buffer[(x, y)]).collect();
            let text: String = cells.iter().map(|cell| cell.symbol()).collect();
            let last = cells.iter().rfind(|cell| cell.symbol() != " ");
            (
                text.trim_end().to_owned(),
                buffer[(right.x, y)].bg,
                last.map(|cell| cell.fg),
            )
        })
        .collect()
}

/// The texts of the lines of the right panel that have the band of the
/// highlight.
fn band(app: &App) -> Vec<String> {
    panel(app)
        .into_iter()
        .filter(|(_, bg, _)| *bg == theme::SELECTION_BG)
        .map(|(text, _, _)| text.trim_start().to_owned())
        .collect()
}

/// The hints of the status bar.
fn hints(app: &App) -> String {
    let frame = draw(app);
    frame.lines().rev().nth(1).unwrap().to_owned()
}

#[test]
fn enter_on_the_row_gives_the_focus_and_esc_or_the_exit_key_ends_it() {
    for width in [120, 80] {
        for exit in [key(KeyCode::Esc), ctrl('q')] {
            let mut app = linked(width, 30, false);
            load(&mut app, list());
            press(&mut app, 'k');
            assert!(app.deployments_selected() && !app.deployments.focus);
            assert!(!app.right_has_keys());
            enter(&mut app);
            assert!(app.deployments.focus && app.right_has_keys() && app.right_visible());
            assert_eq!(item(&app), PRODUCTION);
            update(&mut app, exit);
            assert!(!app.deployments.focus && app.deployments_selected());
            assert_eq!(app.right_visible(), width == 120);
            assert!(!app.right_has_keys());
        }
    }
    // The configured exit key wins over the number key.
    let mut init = testutil::init(120, 30);
    init.ui.focus_exit_key = "alt-0".into();
    init.deployments = Some(DeploymentsLink { project: None });
    let mut app = App::new(init);
    update(&mut app, Msg::BeadsLoaded(Ok(beads())));
    load(&mut app, list());
    focus(&mut app);
    update(&mut app, ctrl('q'));
    assert!(app.deployments.focus);
    update(
        &mut app,
        Msg::Key(KeyEvent::new(KeyCode::Char('0'), KeyModifiers::ALT)),
    );
    assert!(app.deployments_selected() && !app.deployments.focus);
    // A change of the selection ends the focus.
    enter(&mut app);
    press(&mut app, 'G');
    assert!(!app.deployments_selected() && !app.deployments.focus);
}

#[test]
fn a_click_in_the_panel_gives_the_focus_and_a_click_on_an_item_highlights_it() {
    let mut app = linked(120, 30, false);
    load(&mut app, list());
    let tree = app.areas().tree.unwrap();
    click(&mut app, tree.x + 2, tree.y + 4);
    assert!(app.deployments_selected() && !app.deployments.focus);
    assert!(band(&app).is_empty());
    let right = app.areas().right.unwrap();
    // A click on an empty line gives the focus. The first item has the
    // highlight.
    click(&mut app, right.x, right.y + 20);
    assert!(app.deployments.focus && app.right_has_keys());
    assert_eq!(item(&app), PRODUCTION);
    click(&mut app, right.x + 30, right.y + 4);
    assert_eq!(item(&app), "dpl_a2");
    // The line below the second line of the highlighted deployment.
    click(&mut app, right.x, right.y + 6);
    assert_eq!(item(&app), "dpl_a3");
    let lines = panel(&app);
    let bands: Vec<usize> = (0..lines.len())
        .filter(|&i| lines[i].1 == theme::SELECTION_BG)
        .collect();
    assert_eq!(bands, [5, 6], "the two lines of the deployment");
    assert!(lines[5].0.contains("deps/tokio #9 Change a3"));
    assert_eq!(
        lines[6].0,
        "    https://webapp-a3-example-team.vercel.app · a300000 · 52s"
    );
    // The second line and an empty line keep the highlight.
    click(&mut app, right.x, right.y + 6);
    click(&mut app, right.x, right.y + 20);
    assert_eq!(item(&app), "dpl_a3");
    // The border of the right panel has the accent color.
    let term = terminal(&app);
    assert_eq!(term.backend().buffer()[(119, 3)].fg, theme::ACCENT);
    // A click on the name of a heading highlights it.
    click(&mut app, right.x + 4, right.y + 2);
    assert_eq!(item(&app), PREVIEW);
    assert!(app.deployments.focus);
}

#[test]
fn a_click_on_the_arrow_of_a_heading_opens_or_closes_the_section() {
    let mut app = linked(120, 30, false);
    load(&mut app, list());
    press(&mut app, 'k');
    let right = app.areas().right.unwrap();
    // Also the click that gives the focus.
    click(&mut app, right.x, right.y + 2);
    assert!(app.deployments.focus);
    assert_eq!(item(&app), "▸ Preview · 5");
    assert_eq!(panel(&app)[3].0, "");
    click(&mut app, right.x + 1, right.y + 2);
    assert_eq!(item(&app), PREVIEW);
    click(&mut app, right.x + 2, right.y + 2);
    assert_eq!(item(&app), PREVIEW, "the name of the heading");
    click(&mut app, right.x, right.y);
    assert_eq!(item(&app), "▾ Production · 1");
    // The arrow column of a deployment is not an arrow.
    click(&mut app, right.x, right.y + 1);
    assert_eq!(item(&app), "dpl_p1");
    assert_eq!(panel(&app)[0].0, "▾ Production · 1");
}

#[test]
fn the_wheel_moves_the_highlight_only_in_the_focus() {
    let mut app = linked(120, 30, false);
    load(&mut app, list());
    press(&mut app, 'k');
    let right = app.areas().right.unwrap();
    let wheel = |app: &mut App, kind| update(app, mouse(kind, right.x, right.y));
    app.take_dirty();
    wheel(&mut app, MouseEventKind::ScrollDown);
    assert!(!app.take_dirty() && !app.deployments.focus);
    enter(&mut app);
    assert_eq!(item(&app), PRODUCTION);
    for id in ["dpl_a1", "dpl_a4", "dpl_a5"] {
        wheel(&mut app, MouseEventKind::ScrollDown);
        assert_eq!(item(&app), id);
    }
    wheel(&mut app, MouseEventKind::ScrollUp);
    assert_eq!(item(&app), "dpl_a2");
    // PgUp and PgDn move the highlight as the wheel does.
    update(&mut app, key(KeyCode::PageUp));
    assert_eq!(item(&app), "dpl_p1");
    update(&mut app, key(KeyCode::PageDown));
    assert_eq!(item(&app), "dpl_a2");
    // Half a page has more lines than the items.
    update(&mut app, ctrl('u'));
    assert_eq!(item(&app), PRODUCTION);
    update(&mut app, ctrl('d'));
    assert_eq!(item(&app), "dpl_a5");
}

#[test]
fn j_and_k_move_the_highlight_and_the_panel_scrolls_to_keep_it_on_the_screen() {
    // The right panel has 6 lines, and the deployments have 8 lines.
    let mut app = focused(120, 10, false);
    assert_eq!(app.areas().right.unwrap().height, 6);
    let texts = |app: &App| -> Vec<String> {
        let lines = panel(app);
        lines.into_iter().map(|(text, _, _)| text).collect()
    };
    let mut path = vec![item(&app)];
    assert_eq!(band(&app).len(), 1, "a heading has one line");
    assert!(draw(&app).contains("↓ 2 more"));
    for down in [key(KeyCode::Char('j')), key(KeyCode::Down)] {
        update(&mut app, down);
        path.push(item(&app));
        assert_eq!(texts(&app)[0], PRODUCTION, "no scroll is necessary");
    }
    for _ in 0..4 {
        press(&mut app, 'j');
        path.push(item(&app));
    }
    assert_eq!(
        path,
        [
            PRODUCTION, "dpl_p1", PREVIEW, "dpl_a1", "dpl_a2", "dpl_a3", "dpl_a4"
        ]
    );
    // The two lines of the deployment are the last lines of the panel.
    let lines = texts(&app);
    assert!(lines[4].contains("feat/gone #99 Change a4"));
    assert!(lines[5].starts_with("    https://webapp-a4-example-team.vercel.app"));
    assert_eq!(band(&app).len(), 2);
    assert!(draw(&app).contains("↓ 1 more"));
    for _ in 0..2 {
        press(&mut app, 'j');
        assert_eq!(item(&app), "dpl_a5", "the last item");
        assert_eq!(band(&app).len(), 2);
        assert!(!draw(&app).contains("more"));
    }

    press(&mut app, 'k');
    update(&mut app, key(KeyCode::Up));
    assert_eq!(item(&app), "dpl_a3");
    for _ in 0..3 {
        press(&mut app, 'k');
    }
    // The heading is the first line of the panel.
    assert_eq!(item(&app), PREVIEW);
    assert_eq!(texts(&app)[0], PREVIEW);
    for _ in 0..3 {
        press(&mut app, 'k');
    }
    assert_eq!(item(&app), PRODUCTION, "the first item");
    assert_eq!(texts(&app)[0], PRODUCTION);
}

#[test]
fn each_key_opens_or_closes_the_section_of_the_highlighted_item() {
    let closed = "▸ Preview · 5";
    for (close, open) in [
        (KeyCode::Char('h'), KeyCode::Char('l')),
        (KeyCode::Left, KeyCode::Right),
        (KeyCode::Char(' '), KeyCode::Char(' ')),
        (KeyCode::Enter, KeyCode::Enter),
    ] {
        let mut app = focused(120, 30, false);
        press(&mut app, 'j');
        press(&mut app, 'j');
        assert_eq!(item(&app), PREVIEW);
        update(&mut app, key(close));
        assert_eq!(item(&app), closed, "{close:?}");
        assert_eq!(panel(&app)[3].0, "", "no deployment is in progress");
        update(&mut app, key(open));
        assert_eq!(item(&app), PREVIEW, "{open:?}");
        assert!(panel(&app)[3].0.contains("Change a1"));
        // A key on a deployment closes its section. The highlight goes to
        // the heading, and it stays there when the section opens.
        if close != KeyCode::Enter {
            go_to(&mut app, "dpl_a3");
            update(&mut app, key(close));
            assert_eq!(item(&app), closed, "{close:?}");
            update(&mut app, key(open));
            assert_eq!(item(&app), PREVIEW, "{open:?}");
        }
        assert!(app.deployments.focus && app.flash.is_none());
    }

    // A second `h` or `l` changes nothing. `Shift` with an arrow is a key
    // of the tree.
    let mut app = focused(120, 30, false);
    let texts = panel(&app);
    press(&mut app, 'h');
    let shift_right = KeyEvent::new(KeyCode::Right, KeyModifiers::SHIFT);
    update(&mut app, Msg::Key(shift_right));
    assert_eq!(panel(&app), texts);

    // The highlight stays on a deployment that the closed section shows.
    press(&mut app, 'l');
    press(&mut app, 'j');
    press(&mut app, 'h');
    assert_eq!(item(&app), "dpl_p1");

    // The sections keep their state after a load and after the focus.
    go_to(&mut app, "dpl_a1");
    press(&mut app, 'h');
    load(&mut app, list());
    update(&mut app, key(KeyCode::Esc));
    enter(&mut app);
    assert_eq!(item(&app), closed);
}

#[test]
fn the_highlight_stays_on_its_deployment_after_a_load() {
    let mut app = focused(120, 14, false);
    go_to(&mut app, "dpl_a2");
    // A build in progress and a new preview deployment add 2 lines above.
    let mut building = deployment("b1", "feat/new", 0);
    building.state = DeploymentState::Building;
    building.ready_at = None;
    let mut more = list();
    more.push(building);
    more.push(deployment("a0", "feat/other", 5));
    load(&mut app, more.clone());
    assert_eq!(item(&app), "dpl_a2");
    assert!(app.deployments.focus);
    let lines = band(&app);
    assert!(lines[0].contains("Change a2"), "{lines:?}");
    assert!(lines[1].starts_with("https://webapp-a2-example-team.vercel.app"));
    press(&mut app, 'k');
    assert_eq!(item(&app), "dpl_a1");
    press(&mut app, 'j');

    // The lines above go away.
    more.retain(|d| !["dpl_b1", "dpl_p1", "dpl_a1"].contains(&d.id.as_str()));
    load(&mut app, more.clone());
    assert_eq!(item(&app), "dpl_a2");
    assert!(band(&app)[0].contains("Change a2"));

    // An error keeps the list and the highlight.
    let error = DeploymentsError {
        text: "offline".to_owned(),
        unavailable: false,
    };
    update(&mut app, Msg::Deployments(Err(error)));
    assert_eq!(item(&app), "dpl_a2");

    // The deployment goes away: the heading of its section has the
    // highlight, also when a later list has the deployment.
    let with = more.clone();
    more.retain(|d| d.id != "dpl_a2");
    load(&mut app, more);
    assert_eq!(item(&app), "▾ Preview · 4");
    assert!(app.deployments.focus);
    load(&mut app, with);
    assert_eq!(item(&app), PREVIEW);

    // The section goes away: the first item has the highlight.
    load(&mut app, vec![list().remove(0)]);
    assert_eq!(item(&app), PRODUCTION);
}

#[test]
fn enter_on_an_item_selects_the_bead_of_its_branch() {
    // The branch name gives the bead, also with the suffix `-<n>`.
    for (branch, bead) in [
        ("bead/bdtest-hkd.1", "bdtest-hkd.1"),
        ("bead/bdtest-hkd.2-2", "bdtest-hkd.2"),
    ] {
        let mut app = linked(120, 30, false);
        press(&mut app, 'H');
        assert!(!app.tree_state.is_expanded(&BeadId::from("bdtest-hkd")));
        load(&mut app, vec![deployment("a1", branch, 10)]);
        focus(&mut app);
        go_to(&mut app, "dpl_a1");
        enter(&mut app);
        assert!(!app.deployments.focus && !app.deployments_selected());
        assert_eq!(selected(&app), bead, "{branch}");
        assert!(app.tree_state.is_expanded(&BeadId::from("bdtest-hkd")));
        assert!(app.flash.is_none());
    }

    // The session record with the branch comes first: a branch that the
    // operator chose, and a branch with the id of another bead.
    for branch in ["feat/login", "bead/bdtest-hkd.1"] {
        let mut app = linked(120, 30, false);
        let mut view = testutil::session("bdtest-k2m.1", AgentStatus::Idle);
        view.session.worktree = Some(Worktree {
            path: PathBuf::from("/work/demo/.bdm/worktrees/bdm-bdtest-k2m_1"),
            branch: branch.to_owned(),
            chosen: true,
        });
        update(&mut app, Msg::Sessions(Arc::new(vec![view])));
        load(&mut app, vec![deployment("a1", branch, 10)]);
        focus(&mut app);
        go_to(&mut app, "dpl_a1");
        enter(&mut app);
        assert_eq!(selected(&app), "bdtest-k2m.1", "{branch}");
        assert!(!app.deployments.focus);
    }

    // The bead comes before the pull request of the deployment.
    let mut app = focused(120, 30, true);
    go_to(&mut app, "dpl_a1");
    enter(&mut app);
    assert_eq!(selected(&app), "bdtest-hkd.2");
    assert!(app.selected_pr().is_none() && !app.deployments.focus);
}

#[test]
fn enter_shows_a_closed_bead_and_a_filter_keeps_the_focus() {
    let mut app = focused(120, 30, false);
    assert!(!app.filter.show_closed);
    go_to(&mut app, "dpl_a5");
    enter(&mut app);
    assert!(app.filter.show_closed && !app.deployments.focus);
    assert_eq!(selected(&app), "bdtest-a91");

    let mut app = focused(120, 30, false);
    press(&mut app, '/');
    testutil::type_text(&mut app, "billing");
    enter(&mut app);
    assert!(app.deployments.focus, "the filter keeps the focus");
    go_to(&mut app, "dpl_a2");
    enter(&mut app);
    assert_eq!(
        flash_text(&app),
        "The filter of the tree hides bdtest-hkd.1."
    );
    assert!(app.deployments.focus && app.deployments_selected());
    assert_eq!(item(&app), "dpl_a2");
}

#[test]
fn enter_on_an_item_without_a_bead_selects_the_row_of_its_pull_request() {
    let mut app = focused(120, 30, true);
    app.prs_open = false;
    go_to(&mut app, "dpl_a3");
    enter(&mut app);
    assert!(app.prs_open && !app.deployments.focus);
    assert_eq!(app.project_row(), Some(ProjectRow::Pr));
    assert_eq!(app.selected_pr().unwrap().number(), 9);
    assert!(app.flash.is_none());
}

#[test]
fn enter_on_an_item_without_a_bead_and_without_a_pull_request_row_shows_a_message() {
    // The list of open pull requests does not have the pull request.
    let mut app = focused(120, 30, true);
    go_to(&mut app, "dpl_a4");
    enter(&mut app);
    assert_eq!(
        flash_text(&app),
        "The deployment has no bead, and pull request #99 has no row."
    );
    assert!(app.deployments.focus && app.deployments_selected());
    assert_eq!(item(&app), "dpl_a4");

    // The pull request section is off.
    let mut app = focused(120, 30, false);
    go_to(&mut app, "dpl_a3");
    enter(&mut app);
    assert_eq!(
        flash_text(&app),
        "The deployment has no bead, and pull request #9 has no row."
    );
    assert!(app.deployments.focus && app.deployments_selected());

    // The deployment has no pull request, with and without a branch.
    for prs in [true, false] {
        let mut app = focused(120, 30, prs);
        go_to(&mut app, "dpl_p1");
        enter(&mut app);
        assert_eq!(
            flash_text(&app),
            "The deployment has no bead and no pull request."
        );
        assert!(app.deployments.focus && app.deployments_selected());
    }
    let mut no_branch = deployment("n1", "", 5);
    no_branch.branch = None;
    let mut app = linked(120, 30, false);
    load(&mut app, vec![no_branch]);
    focus(&mut app);
    go_to(&mut app, "dpl_n1");
    enter(&mut app);
    assert_eq!(
        flash_text(&app),
        "The deployment has no bead and no pull request."
    );
    assert!(app.deployments.focus);
}

#[test]
fn alt_tab_goes_back_to_the_panel_and_the_next_focus_starts_at_the_same_item() {
    for width in [120, 80] {
        let mut app = linked(width, 30, false);
        load(&mut app, list());
        press(&mut app, 'k');
        assert!(app.deployments_selected());
        // A move by rows over the row does not count.
        press(&mut app, 'j');
        assert_eq!(app.last_pane(), None);
        press(&mut app, 'k');
        enter(&mut app);
        update(&mut app, alt_tab());
        assert_eq!(flash_text(&app), NO_LAST_PANE);
        assert!(app.deployments.focus, "the panel keeps the focus");
        go_to(&mut app, "dpl_a2");
        enter(&mut app);
        assert_eq!(selected(&app), "bdtest-hkd.1");
        assert!(!app.deployments.focus);

        update(&mut app, alt_tab());
        assert!(app.deployments_selected() && !app.deployments.focus);
        assert!(app.right_visible(), "Alt-Tab shows the panel");
        // The panel keeps the item of the last focus.
        enter(&mut app);
        assert!(app.deployments.focus);
        assert_eq!(item(&app), "dpl_a2");
        enter(&mut app);
        assert_eq!(selected(&app), "bdtest-hkd.1");
    }
}

#[test]
fn alt_tab_during_another_focus_gives_the_focus_to_the_panel() {
    for width in [120, 80] {
        let mut app = linked(width, 30, false);
        load(&mut app, list());
        press(&mut app, 'k');
        enter(&mut app);
        go_to(&mut app, "dpl_a1");
        update(&mut app, key(KeyCode::Esc));
        select(&mut app, "bdtest-hkd.1");
        enter(&mut app);
        let live = |app: &App| app.focus.as_ref().map(|focus| focus.name.clone());
        assert_eq!(live(&app).as_deref(), Some(LOGIN));
        for _ in 0..2 {
            let cmds = update(&mut app, alt_tab());
            assert!(
                !cmds.iter().any(|c| matches!(c, Cmd::SendInput { .. })),
                "Alt-Tab stays in bdm"
            );
            assert_eq!(live(&app), None);
            assert!(app.deployments_selected() && app.deployments.focus);
            assert!(app.right_visible());
            assert_eq!(item(&app), "dpl_a1");
            update(&mut app, alt_tab());
            assert_eq!(live(&app).as_deref(), Some(LOGIN));
            assert!(!app.deployments.focus);
        }
    }

    // The focus goes between the Activity panel and the Deployments panel.
    let mut app = linked(120, 30, false);
    load(&mut app, list());
    press(&mut app, 'k');
    enter(&mut app);
    update(&mut app, key(KeyCode::Esc));
    press(&mut app, 'k');
    press(&mut app, 'k');
    assert!(app.activity_selected());
    enter(&mut app);
    assert!(app.activity.focus);
    update(&mut app, alt_tab());
    assert!(app.deployments_selected() && app.deployments.focus && !app.activity.focus);
    update(&mut app, alt_tab());
    assert!(app.activity_selected() && app.activity.focus && !app.deployments.focus);
}

#[test]
fn y_and_shift_y_copy_the_url_of_the_branch_or_of_the_deployment() {
    let url = |id: &str| format!("https://webapp-{id}-example-team.vercel.app");
    let mut with_branch_urls = list();
    with_branch_urls.push({
        let mut dev = deployment("d1", "dev", 60);
        dev.environment = Environment::Custom("dev".to_owned());
        dev
    });
    for d in &mut with_branch_urls {
        d.branch_url = Some("https://webapp-git-x-example-team.vercel.app".to_owned());
    }
    with_branch_urls[2].branch_url = None;
    let mut app = linked(120, 30, false);
    load(&mut app, with_branch_urls);
    focus(&mut app);
    // A heading copies nothing.
    assert_eq!(item(&app), PRODUCTION);
    for c in ['y', 'Y'] {
        assert!(copies(press(&mut app, c)).is_empty());
        assert!(app.flash.is_none());
    }
    // Only `Preview` has the URL of the branch.
    for (id, y) in [
        ("p1", url("p1")),
        ("d1", url("d1")),
        ("a1", url("git-x")),
        ("a2", url("a2")),
    ] {
        go_to(&mut app, &format!("dpl_{id}"));
        let cmds = press(&mut app, 'y');
        assert!(cmds.iter().all(|cmd| match cmd {
            Cmd::Copy { feature, .. } => *feature == Feature::DeploymentsCopyUrl,
            _ => true,
        }));
        assert_eq!(copies(cmds), [y], "{id}");
        assert_eq!(copies(press(&mut app, 'Y')), [url(id)], "{id}");
        assert!(app.deployments.focus && app.flash.is_none());
    }
    // Without the focus, the key copies nothing.
    update(&mut app, key(KeyCode::Esc));
    assert!(copies(press(&mut app, 'y')).is_empty());

    // A deployment without a URL.
    let mut no_url = deployment("n1", "feat/x", 5);
    no_url.url = String::new();
    for c in ['y', 'Y'] {
        let mut app = linked(120, 30, false);
        load(&mut app, vec![no_url.clone()]);
        focus(&mut app);
        go_to(&mut app, "dpl_n1");
        assert_eq!(band(&app)[1], "n100000 · 52s");
        assert!(copies(press(&mut app, c)).is_empty());
        assert_eq!(flash_text(&app), "The deployment has no URL.");
    }
}

#[test]
fn the_focus_on_a_panel_without_items_changes_nothing() {
    // The first load did not end.
    let mut app = linked(120, 30, false);
    focus(&mut app);
    assert!(app.highlighted_deployment().is_none());
    assert!(band(&app).is_empty());
    for input in [
        key(KeyCode::Char('j')),
        key(KeyCode::Char('k')),
        key(KeyCode::Enter),
        key(KeyCode::Char('h')),
        key(KeyCode::Char('l')),
        key(KeyCode::Char(' ')),
        key(KeyCode::Char('y')),
        key(KeyCode::Char('Y')),
    ] {
        let cmds = update(&mut app, input);
        assert!(!cmds.iter().any(|cmd| matches!(cmd, Cmd::Copy { .. })));
        assert!(app.deployments.focus && app.deployments_selected());
        assert!(app.flash.is_none());
    }
    // The first list comes during the focus.
    load(&mut app, list());
    assert_eq!(item(&app), PRODUCTION);
    update(&mut app, key(KeyCode::Esc));
    assert!(!app.deployments.focus);
}

#[test]
fn tab_and_the_full_screen_key_work_as_on_the_activity_panel() {
    // With two panels, Tab has no other view to show.
    let mut app = focused(120, 30, false);
    update(&mut app, key(KeyCode::Tab));
    assert!(app.deployments.focus && app.flash.is_none());
    // The right panel is the active panel during the focus.
    update(&mut app, ctrl('z'));
    assert!(app.full_screen && app.deployments.focus);
    assert_eq!(app.panel, Panel::Right);
    assert!(app.areas().tree.is_none());
    go_to(&mut app, "dpl_a1");
    // Tab hides the panel, and the focus ends.
    update(&mut app, key(KeyCode::Tab));
    assert_eq!(app.panel, Panel::Tree);
    assert!(app.deployments_selected() && !app.deployments.focus);
    update(&mut app, key(KeyCode::Tab));
    assert_eq!(app.panel, Panel::Right);
    assert!(!app.deployments.focus);
    enter(&mut app);
    assert!(app.deployments.focus);
    assert_eq!(item(&app), "dpl_a1");
    update(&mut app, ctrl('z'));
    assert!(!app.full_screen && app.deployments.focus);

    // Without the focus, the tree panel is the active panel.
    update(&mut app, key(KeyCode::Esc));
    update(&mut app, ctrl('z'));
    assert!(app.full_screen);
    assert_eq!(app.panel, Panel::Tree);

    // A narrow screen: Enter shows the panel, and Tab shows the tree.
    let mut app = linked(80, 30, false);
    load(&mut app, list());
    press(&mut app, 'k');
    assert!(!app.right_visible());
    enter(&mut app);
    assert!(app.right_visible() && app.deployments.focus);
    update(&mut app, key(KeyCode::Tab));
    assert!(!app.right_visible() && !app.deployments.focus);
    assert!(app.deployments_selected());
}

#[test]
fn the_status_bar_shows_the_keys_of_the_row_and_of_the_focus() {
    let mut app = linked(120, 30, false);
    load(&mut app, list());
    press(&mut app, 'k');
    let row = hints(&app);
    assert!(
        row.contains(" ⏎ focus Deployments  R reload  / filter  q quit  "),
        "{row}"
    );
    enter(&mut app);
    let heading = hints(&app);
    let text = " j k move  h l close or open  esc back  ? help ";
    assert!(heading.contains(text), "{heading}");
    press(&mut app, 'j');
    let deployment = hints(&app);
    let text = " j k move  h l close or open  ⏎ select in the tree  y copy URL  esc back  ";
    assert!(deployment.contains(text), "{deployment}");
    update(&mut app, key(KeyCode::Esc));
    assert_eq!(hints(&app), row);
}

#[test]
fn the_help_shows_the_keys_of_the_focus() {
    /// The color of the key on the help row with the action.
    fn key_color(app: &App, action: &str) -> Option<Color> {
        let help = help::build(app, "", true);
        let line = help.lines.iter().find(|l| l.to_string().contains(action))?;
        line.spans.first()?.style.fg
    }
    const ROW: &str = "Give the focus to Deployments";
    const FOCUS: [&str; 2] = [
        "Go to the next or previous deployment",
        "Close or open the section of an environment",
    ];
    const HEADING: &str = "Open or close the section of the heading";
    const DEPLOYMENT: [&str; 3] = [
        "Select the bead or the pull request of the deployment",
        "Copy the URL: in Preview, the URL of the branch",
        "Copy the URL of the deployment",
    ];
    let mut app = linked(120, 30, false);
    load(&mut app, list());
    let all = FOCUS.into_iter().chain(DEPLOYMENT).chain([ROW, HEADING]);
    for action in all {
        assert_eq!(key_color(&app, action), Some(theme::DIM), "{action}");
    }
    press(&mut app, 'k');
    assert_eq!(key_color(&app, ROW), Some(theme::ACCENT));
    assert_eq!(key_color(&app, FOCUS[0]), Some(theme::DIM));
    enter(&mut app);
    assert_eq!(key_color(&app, ROW), Some(theme::DIM));
    for heading in [true, false] {
        let color = |on: bool| Some(if on { theme::ACCENT } else { theme::DIM });
        for action in FOCUS {
            assert_eq!(key_color(&app, action), color(true), "{action}");
        }
        assert_eq!(key_color(&app, HEADING), color(heading));
        for action in DEPLOYMENT {
            assert_eq!(key_color(&app, action), color(!heading), "{action}");
        }
        press(&mut app, 'j');
    }
    // `Alt-Tab` can go back to the panel.
    go_to(&mut app, "dpl_a2");
    enter(&mut app);
    assert_eq!(app.last_pane(), Some(&RecentEntry::Deployments));
    assert_eq!(
        key_color(&app, "Go back to the last agent"),
        Some(theme::ACCENT)
    );

    // A high screen shows all rows of the help.
    let mut app = linked(120, 150, false);
    press(&mut app, '?');
    update(&mut app, key(KeyCode::Tab));
    let frame = draw(&app);
    for text in [
        "⏎           Give the focus to Deployments",
        "j k  ↓ ↑    Go to the next or previous deployment or heading",
        "h l  space  Close or open the section of an environment",
        "⏎           Open or close the section of the heading",
        "⏎           Select the bead or the pull request of the deployment",
        "y           Copy the URL: in Preview, the URL of the branch",
        "Y           Copy the URL of the deployment",
        "⌥tab        Go back to the last agent, terminal, Activity,",
    ] {
        assert!(frame.contains(text), "{text}\n{frame}");
    }
}

//! The pull request section and the pull request rows (ARCHITECTURE 8.16).

use beadmux_beads::BeadId;
use beadmux_core::config::{PanelView, PrScope};
use beadmux_core::pr_list::OpenPullRequest;

use super::*;
use crate::tui::testutil::{
    self, beads, clock, extra_session, loaded, open_pr, open_prs, press, select, sessions, with_prs,
};

fn flash_text(app: &App) -> &str {
    app.flash.as_ref().map_or("", |f| f.text.as_str())
}

/// The text of the lines without the styles, one line for each line.
fn plain(lines: &[ratatui::text::Line<'_>]) -> String {
    let lines: Vec<String> = lines
        .iter()
        .map(|line| line.spans.iter().map(|s| s.content.as_ref()).collect())
        .collect();
    lines.join("\n")
}

fn numbers(list: &[&OpenPullRequest]) -> Vec<u64> {
    list.iter().map(|pr| pr.number).collect()
}

fn prs_msg(scope: PrScope, result: Result<Vec<OpenPullRequest>, PrListError>) -> Msg {
    Msg::PullRequests { scope, result }
}

fn error(text: &str, unavailable: bool) -> PrListError {
    PrListError {
        text: text.to_owned(),
        unavailable,
    }
}

/// The selected row as a short text: `title`, `#<n>` in the section, or
/// the bead id and `#<n>` below a bead.
fn row(app: &App) -> String {
    match (app.project_row(), app.selected_pr()) {
        (Some(ProjectRow::PrTitle), _) => "title".to_owned(),
        (Some(ProjectRow::Pr), Some(pr)) => format!("#{}", pr.number),
        (Some(other), _) => format!("{other:?}"),
        (None, Some(pr)) => format!("{} #{}", app.selected_id().unwrap(), pr.number),
        (None, None) => app.selected_id().map_or("", BeadId::as_str).to_owned(),
    }
}

#[test]
fn the_first_sync_loads_the_list_and_the_section_shows_it() {
    let mut init = testutil::init(120, 30);
    init.ui.pull_requests = PrScope::Mine;
    let mut app = App::new(init);
    let cmds = update(&mut app, Msg::BeadsLoaded(Ok(beads())));
    assert!(cmds.contains(&Cmd::LoadPullRequests(PrScope::Mine)));
    assert!(app.prs.loading);
    // One load at a time.
    let cmds = update(&mut app, Msg::Sessions(sessions()));
    assert!(!cmds.contains(&Cmd::LoadPullRequests(PrScope::Mine)));
    update(&mut app, prs_msg(PrScope::Mine, Ok(open_prs())));
    assert!(!app.prs.loading);
    assert_eq!(app.section_prs().len(), 4);

    // The off setting gives no section and no call of gh.
    let mut app = loaded(120, 30);
    let cmds = update(&mut app, Msg::Tick(clock()));
    assert!(!app.pr_section_shown());
    assert!(cmds.iter().all(|c| !matches!(c, Cmd::LoadPullRequests(_))));
    press(&mut app, 'M');
    assert!(
        flash_text(&app).contains("ui.pull_requests"),
        "{}",
        flash_text(&app)
    );
}

#[test]
fn a_pull_request_of_a_bead_also_has_a_row_below_the_bead() {
    let app = with_prs(120, 30);
    let store = BeadId::from("bdtest-hkd.2");
    // The branch `bead/<id>-<n>` also belongs to the bead.
    assert_eq!(numbers(&app.prs_of(&store)), [7, 12]);
    assert_eq!(numbers(&app.prs_of(&BeadId::from("bdtest-a91"))), [8]);
    assert!(app.prs_of(&PROJECT_ID).is_empty());
    assert_eq!(app.prs.bead_of(9), None);
    let rows = app.rows();
    // A closed bead with an open pull request stays in the tree.
    assert!(!app.filter.show_closed);
    assert!(rows.iter().any(|r| r.id.as_str() == "bdtest-a91"));
    let lines = hit::tree_lines(&app, &rows);
    assert_eq!(
        lines[..8],
        [
            TreeLine::ProjectTitle,
            TreeLine::ProjectStart,
            TreeLine::PrTitle,
            TreeLine::PrRow(0),
            TreeLine::PrRow(1),
            TreeLine::PrRow(2),
            TreeLine::PrRow(3),
            TreeLine::ProjectRule,
        ]
    );
    let index = rows.iter().position(|r| r.id == store).expect("row");
    let at = lines
        .iter()
        .position(|l| *l == TreeLine::Bead(index))
        .expect("line");
    assert_eq!(
        lines[at + 1..at + 3],
        [TreeLine::BeadPr(index, 0), TreeLine::BeadPr(index, 1)]
    );
}

#[test]
fn a_session_record_links_a_branch_that_is_not_the_bead_id() {
    let mut app = with_prs(120, 30);
    let mut view = extra_session("bdtest-k2m.1", AgentStatus::Idle, 2);
    if let Some(tree) = &mut view.session.worktree {
        tree.branch = "bead/invoice".to_owned();
    }
    update(&mut app, Msg::Sessions(Arc::new(vec![view])));
    let mut list = open_prs();
    list.push(open_pr(15, "Invoice export", "bead/invoice", 120));
    let mut fork = open_pr(16, "From a fork", "bead/bdtest-hkd.1", 130);
    fork.cross_repository = true;
    list.push(fork);
    update(&mut app, prs_msg(PrScope::Mine, Ok(list)));
    assert_eq!(app.prs.bead_of(15), Some(&BeadId::from("bdtest-k2m.1")));
    assert_eq!(app.prs.bead_of(16), None, "a fork never links");
}

#[test]
fn j_and_k_move_through_the_section_and_the_rows_below_a_bead() {
    let mut app = with_prs(120, 40);
    press(&mut app, 'g');
    let mut path = Vec::new();
    for _ in 0..9 {
        press(&mut app, 'j');
        path.push(row(&app));
    }
    assert_eq!(
        path,
        [
            "Session",
            "title",
            "#7",
            "#8",
            "#9",
            "#12",
            "bdtest-hkd",
            "bdtest-hkd.2",
            "bdtest-hkd.2 #7"
        ]
    );
    press(&mut app, 'j');
    assert_eq!(row(&app), "bdtest-hkd.2 #12");
    // A pull request row below a bead has no session.
    assert!(app.selected_session().is_none());
    assert_eq!(app.right_view(), PanelView::Details);
    press(&mut app, 'j');
    assert_eq!(row(&app), "bdtest-hkd.1");
    press(&mut app, 'k');
    assert_eq!(row(&app), "bdtest-hkd.2 #12");
    for _ in 0..4 {
        press(&mut app, 'k');
    }
    assert_eq!(row(&app), "#12");
    // `G` and `g` leave the rows.
    press(&mut app, 'G');
    assert_eq!(app.project_row(), None);
    assert!(app.selected_pr().is_none());
}

#[test]
fn h_l_and_space_hide_and_show_the_rows_of_the_section() {
    let mut app = with_prs(120, 30);
    press(&mut app, 'g');
    for _ in 0..4 {
        press(&mut app, 'j');
    }
    assert_eq!(row(&app), "#8");
    press(&mut app, 'h');
    assert!(!app.prs_open);
    assert_eq!(row(&app), "title");
    assert!(app.section_prs().is_empty());
    // The rows below the beads stay.
    assert_eq!(app.prs_of(&BeadId::from("bdtest-hkd.2")).len(), 2);
    press(&mut app, 'j');
    assert_eq!(row(&app), "bdtest-hkd");
    press(&mut app, 'k');
    assert_eq!(row(&app), "title");
    press(&mut app, 'l');
    assert!(app.prs_open);
    press(&mut app, ' ');
    assert!(!app.prs_open);
    press(&mut app, ' ');
    assert!(app.prs_open);
    // The tree keeps its expand state.
    let epic = BeadId::from("bdtest-hkd");
    assert!(app.tree_state.is_expanded(&epic));
}

#[test]
fn m_changes_the_scope_and_an_old_result_only_ends_the_load() {
    let mut app = with_prs(120, 30);
    let cmds = press(&mut app, 'M');
    assert_eq!(app.prs.scope, PrScope::All);
    assert!(cmds.contains(&Cmd::LoadPullRequests(PrScope::All)));
    assert!(app.prs.list.is_none());
    assert!(app.prs_of(&BeadId::from("bdtest-hkd.2")).is_empty());
    // A closed bead without its pull request leaves the tree.
    assert!(!app.rows().iter().any(|r| r.id.as_str() == "bdtest-a91"));
    // `M` again while the load runs: the result for `All` is old.
    let cmds = press(&mut app, 'M');
    assert_eq!(app.prs.scope, PrScope::Mine);
    assert!(cmds.iter().all(|c| !matches!(c, Cmd::LoadPullRequests(_))));
    let cmds = update(&mut app, prs_msg(PrScope::All, Ok(open_prs())));
    assert!(app.prs.list.is_none());
    assert!(cmds.contains(&Cmd::LoadPullRequests(PrScope::Mine)));
    update(&mut app, prs_msg(PrScope::Mine, Ok(open_prs())));
    assert_eq!(app.section_prs().len(), 4);
}

#[test]
fn the_list_loads_again_after_the_interval_r_and_a_new_pull_request() {
    let mut app = with_prs(120, 30);
    let cmds = update(&mut app, Msg::Tick(clock() + TimeDelta::seconds(30)));
    assert!(cmds.iter().all(|c| !matches!(c, Cmd::LoadPullRequests(_))));
    let cmds = update(&mut app, Msg::Tick(clock() + TimeDelta::seconds(61)));
    assert!(cmds.contains(&Cmd::LoadPullRequests(PrScope::Mine)));
    update(&mut app, prs_msg(PrScope::Mine, Ok(open_prs())));

    let cmds = press(&mut app, 'R');
    assert!(cmds.contains(&Cmd::ReloadBeads));
    assert!(cmds.contains(&Cmd::LoadPullRequests(PrScope::Mine)));
    update(&mut app, prs_msg(PrScope::Mine, Ok(open_prs())));

    let opened = pull_request::Done {
        opened: beadmux_core::pull_request::Opened {
            url: "https://example.test/demo/pull/20".to_owned(),
            created: true,
            commits: 1,
        },
        comment: CommentOutcome::Added,
    };
    let cmds = update(
        &mut app,
        Msg::PullRequestDone {
            bead: BeadId::from("bdtest-hkd.1"),
            branch: "bead/bdtest-hkd.1".to_owned(),
            result: Ok(opened),
        },
    );
    assert!(cmds.contains(&Cmd::LoadPullRequests(PrScope::Mine)));

    // `R` while a load runs: the list loads again after the result.
    let cmds = press(&mut app, 'R');
    assert!(!cmds.contains(&Cmd::LoadPullRequests(PrScope::Mine)));
    let cmds = update(&mut app, prs_msg(PrScope::Mine, Ok(open_prs())));
    assert!(cmds.contains(&Cmd::LoadPullRequests(PrScope::Mine)));
    let cmds = update(&mut app, prs_msg(PrScope::Mine, Ok(open_prs())));
    assert!(!cmds.contains(&Cmd::LoadPullRequests(PrScope::Mine)));
}

#[test]
fn an_error_keeps_the_last_list_and_an_unavailable_list_hides_the_section() {
    let mut app = with_prs(120, 30);
    press(&mut app, 'g');
    press(&mut app, 'j');
    press(&mut app, 'j');
    press(&mut app, 'j');
    assert_eq!(row(&app), "#7");
    update(&mut app, Msg::Tick(clock() + TimeDelta::seconds(61)));
    update(
        &mut app,
        prs_msg(PrScope::Mine, Err(error("HTTP 502: Bad gateway", false))),
    );
    assert_eq!(app.section_prs().len(), 4);
    assert_eq!(app.prs.error.as_deref(), Some("HTTP 502: Bad gateway"));
    assert!(
        flash_text(&app).contains("HTTP 502"),
        "{}",
        flash_text(&app)
    );
    assert_eq!(row(&app), "#7");

    update(&mut app, Msg::Tick(clock() + TimeDelta::seconds(130)));
    let cmds = update(
        &mut app,
        prs_msg(PrScope::Mine, Err(error("gh is not installed", true))),
    );
    assert!(!app.pr_section_shown());
    assert!(cmds.iter().all(|c| !matches!(c, Cmd::LoadPullRequests(_))));
    assert_eq!(app.project_row(), None);
    let lines = hit::tree_lines(&app, &app.rows());
    assert!(!lines.contains(&TreeLine::PrTitle));
    assert!(app.prs_of(&BeadId::from("bdtest-hkd.2")).is_empty());
    let cmds = update(&mut app, Msg::Tick(clock() + TimeDelta::seconds(400)));
    assert!(cmds.iter().all(|c| !matches!(c, Cmd::LoadPullRequests(_))));
    press(&mut app, 'M');
    assert!(flash_text(&app).contains("gh is not installed"));
    let cmds = press(&mut app, 'R');
    assert!(cmds.contains(&Cmd::LoadPullRequests(PrScope::Mine)));
}

#[test]
fn a_pull_request_that_closes_moves_the_selection() {
    let mut app = with_prs(120, 30);
    select(&mut app, "bdtest-hkd.2");
    press(&mut app, 'j');
    press(&mut app, 'j');
    assert_eq!(row(&app), "bdtest-hkd.2 #12");
    let list: Vec<OpenPullRequest> = open_prs()
        .into_iter()
        .filter(|pr| pr.number != 12)
        .collect();
    update(&mut app, prs_msg(PrScope::Mine, Ok(list.clone())));
    assert_eq!(row(&app), "bdtest-hkd.2");

    press(&mut app, 'g');
    for _ in 0..5 {
        press(&mut app, 'j');
    }
    assert_eq!(row(&app), "#9");
    let list: Vec<OpenPullRequest> = list.into_iter().filter(|pr| pr.number != 9).collect();
    update(&mut app, prs_msg(PrScope::Mine, Ok(list)));
    assert_eq!(row(&app), "title");
}

#[test]
fn the_details_view_shows_the_pull_request_and_the_list() {
    let mut app = with_prs(120, 30);
    select(&mut app, "bdtest-hkd.2");
    press(&mut app, 'j');
    let all = plain(&details::selected_lines(&app, 70));
    assert!(all.starts_with("#7 Session store"), "{all}");
    assert!(all.contains("bead/bdtest-hkd.2 → main"), "{all}");
    assert!(all.contains("bdtest-hkd.2  Session store"), "{all}");
    assert!(all.contains("https://example.test/demo/pull/7"), "{all}");
    assert!(all.contains("review required"), "{all}");
    assert!(all.contains("✓ passing"), "{all}");

    press(&mut app, 'g');
    press(&mut app, 'j');
    press(&mut app, 'j');
    assert!(app.pr_title_selected());
    let all = plain(&details::selected_lines(&app, 70));
    assert!(all.contains("4 open"), "{all}");
    assert!(all.contains("3 with a bead"), "{all}");
    // The bead keys do nothing on the section.
    let cmds = press(&mut app, 'c');
    assert!(cmds.iter().all(|c| !matches!(c, Cmd::Bead(_))));
    let cmds = press(&mut app, 's');
    assert!(
        cmds.iter()
            .all(|c| !matches!(c, Cmd::StartAgent { .. } | Cmd::StartProject { .. }))
    );
}

#[test]
fn the_sections_share_half_of_the_tree_panel() {
    let mut app = with_prs(120, 16);
    // 12 rows in the tree panel, 6 for the sections: 3 for the titles and
    // the rule, 1 for the start row and 2 for the pull requests.
    assert_eq!(app.areas().tree.map(|r| r.height), Some(12));
    let lines = hit::tree_lines(&app, &app.rows());
    let header: Vec<&TreeLine> = lines.iter().take_while(|l| l.in_project()).collect();
    assert_eq!(header.len(), 6, "{header:?}");
    assert_eq!(app.pr_window(), 0..2);
    press(&mut app, 'g');
    for _ in 0..6 {
        press(&mut app, 'j');
    }
    assert_eq!(row(&app), "#12");
    assert_eq!(app.pr_window(), 2..4);
}

#[test]
fn a_click_selects_a_pull_request_row_and_the_arrow_hides_the_rows() {
    let mut app = with_prs(120, 30);
    let rows = app.rows();
    let lines = hit::tree_lines(&app, &rows);
    let area = app.areas().tree.expect("tree");
    let y = |line: TreeLine| {
        let at = lines.iter().position(|l| *l == line).expect("line");
        area.y + u16::try_from(at).unwrap()
    };
    let store = rows
        .iter()
        .position(|r| r.id.as_str() == "bdtest-hkd.2")
        .expect("row");
    let click = |app: &mut App, column: u16, row: u16| {
        update(
            app,
            Msg::Mouse(crossterm::event::MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column,
                row,
                modifiers: KeyModifiers::NONE,
            }),
        )
    };
    click(&mut app, area.x + 6, y(TreeLine::BeadPr(store, 1)));
    assert_eq!(row(&app), "bdtest-hkd.2 #12");
    click(&mut app, area.x + 6, y(TreeLine::PrRow(2)));
    assert_eq!(row(&app), "#9");
    click(&mut app, area.x + 6, y(TreeLine::PrTitle));
    assert_eq!(row(&app), "title");
    assert!(app.prs_open);
    click(&mut app, area.x, y(TreeLine::PrTitle));
    assert!(!app.prs_open);
}

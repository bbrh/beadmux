//! The pull request section and the pull request rows (ARCHITECTURE 8.16).

use beadmux_beads::BeadId;
use beadmux_core::config::{PanelView, PrScope};
use beadmux_core::pr_list::OpenPullRequest;

use super::*;
use crate::tui::testutil::{
    self, beads, clock, extra_session, key, loaded, model, models_loaded, open_pr, open_prs, press,
    press_start, select, sessions, with_prs,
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

fn numbers(list: &[PrItem<'_>]) -> Vec<u64> {
    list.iter().map(|pr| pr.number()).collect()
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
        (Some(ProjectRow::Pr), Some(pr)) => format!("#{}", pr.number()),
        (Some(other), _) => format!("{other:?}"),
        (None, Some(pr)) => format!("{} #{}", app.selected_id().unwrap(), pr.number()),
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
        lines[..10],
        [
            TreeLine::ProjectTitle,
            TreeLine::ProjectStart,
            TreeLine::Activity,
            TreeLine::Queue,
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
    for _ in 0..11 {
        press(&mut app, 'j');
        path.push(row(&app));
    }
    assert_eq!(
        path,
        [
            "Session",
            "Activity",
            "Queue",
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
    for _ in 0..6 {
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
    for _ in 0..5 {
        press(&mut app, 'j');
    }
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
    for _ in 0..7 {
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
    press(&mut app, 'j');
    press(&mut app, 'j');
    assert!(app.pr_title_selected());
    let all = plain(&details::selected_lines(&app, 70));
    assert!(all.contains("4 open"), "{all}");
    assert!(all.contains("3 with a bead"), "{all}");
    // The bead keys do nothing on the section.
    let cmds = press(&mut app, 'c');
    assert!(cmds.iter().all(|c| !matches!(c, Cmd::Bead(_))));
    let cmds = press_start(&mut app);
    assert!(
        cmds.iter()
            .all(|c| !matches!(c, Cmd::StartAgent { .. } | Cmd::StartProject { .. }))
    );
}

#[test]
fn the_sections_share_half_of_the_tree_panel() {
    let mut app = with_prs(120, 20);
    // 16 rows in the tree panel, 8 for the sections: 5 for the titles,
    // Activity, Queue and the rule, 1 for the start row and 2 for the pull requests.
    assert_eq!(app.areas().tree.map(|r| r.height), Some(16));
    let lines = hit::tree_lines(&app, &app.rows());
    let header: Vec<&TreeLine> = lines.iter().take_while(|l| l.in_project()).collect();
    assert_eq!(header.len(), 8, "{header:?}");
    assert_eq!(app.pr_window(), 0..2);
    press(&mut app, 'g');
    for _ in 0..8 {
        press(&mut app, 'j');
    }
    assert_eq!(row(&app), "#12");
    assert_eq!(app.pr_window(), 2..4);

    update(&mut app, Msg::Resize(120, 16));
    let lines = hit::tree_lines(&app, &app.rows());
    assert!(lines.contains(&TreeLine::PrRow(3)));
    assert_eq!(app.tree_height(), 6);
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

/// A review session of the pull request `number`. `bead` is empty for a
/// pull request without a bead.
fn review_view(number: u64, bead: &str, status: AgentStatus) -> SessionView {
    let mut view = extra_session("bdtest-hkd.2", status, 9);
    view.session.bead_id = bead.to_owned();
    view.session.name = format!("bdm-pr{number}-demo");
    view.session.review = Some(beadmux_core::Review {
        number,
        url: format!("https://example.test/demo/pull/{number}"),
        head_oid: format!("{number:040x}"),
    });
    if let Some(tree) = &mut view.session.worktree {
        tree.branch.clear();
    }
    view
}

/// Moves the selection down from the top until `row(app)` is `target`.
fn select_row(app: &mut App, target: &str) {
    press(app, 'g');
    for _ in 0..40 {
        if row(app) == target {
            return;
        }
        press(app, 'j');
    }
    panic!("no row {target}");
}

fn start_review_cmd(cmds: &[Cmd]) -> Option<(&BeadId, Option<&BeadId>, &ReviewBrief)> {
    cmds.iter().find_map(|cmd| match cmd {
        Cmd::StartReview {
            key, bead, review, ..
        } => Some((key, bead.as_ref(), review)),
        _ => None,
    })
}

#[test]
fn t_and_enter_on_a_pull_request_row_start_a_review_agent() {
    let mut app = with_prs(120, 40);
    select_row(&mut app, "#7");
    let cmds = press_start(&mut app);
    let (key, bead, review) = start_review_cmd(&cmds).expect("a review start");
    assert_eq!(key.as_str(), "#7");
    assert_eq!(bead, Some(&BeadId::from("bdtest-hkd.2")));
    assert_eq!(review.number, 7);
    assert_eq!(review.head, "bead/bdtest-hkd.2");
    assert_eq!(review.base, "main");
    assert_eq!(review.head_oid, format!("{:040x}", 7));
    assert!(app.starting.contains(&review_key(7)));
    assert_eq!(
        flash_text(&app),
        "Starting Claude Code to review the pull request #7…"
    );
    // The start of a review does not start an agent on the bead.
    assert!(!app.starting.contains(&BeadId::from("bdtest-hkd.2")));
    let cmds = press_start(&mut app);
    assert!(start_review_cmd(&cmds).is_none(), "one start at a time");

    // A failed start ends the start and names the pull request.
    update(
        &mut app,
        Msg::AgentFailed {
            bead: review_key(7),
            error: "no commit".to_owned(),
        },
    );
    assert!(app.starting.is_empty());
    assert!(matches!(
        &app.overlay,
        Some(Overlay::Error { title, .. }) if title == "Cannot start an agent on the pull request #7"
    ));

    // The row below the bead, and a pull request without a bead. `w` on a
    // pull request row starts a review too.
    let mut app = with_prs(120, 40);
    select_row(&mut app, "bdtest-hkd.2 #12");
    let (key, bead, _) = start_review_cmd(&press(&mut app, 'w'))
        .map(|(k, b, r)| (k.clone(), b.cloned(), r.clone()))
        .expect("a review start");
    assert_eq!(key.as_str(), "#12");
    assert_eq!(bead, Some(BeadId::from("bdtest-hkd.2")));
    select_row(&mut app, "#9");
    let cmds = press_start(&mut app);
    let (_, bead, _) = start_review_cmd(&cmds).expect("a review start");
    assert_eq!(bead, None);
}

#[test]
fn t_on_a_pull_request_row_selects_the_agent_of_the_review() {
    let mut app = with_prs(120, 40);
    select_row(&mut app, "#8");
    press(&mut app, 't');
    let Some(Overlay::StartForm(form)) = &app.overlay else {
        panic!("no start window: {:?}", app.overlay);
    };
    assert_eq!(form.bead.as_str(), "#8");
    assert_eq!(form.title, "Fix typo in footer");
    assert_eq!(form.row(), StartRow::Review);
    assert!(!form.has_branch(), "the worktree of a review has no branch");
    assert_eq!(
        form.fields(),
        [
            StartField::Start,
            StartField::Model,
            StartField::Effort,
            StartField::Directory,
            StartField::Prompt
        ]
    );
    press(&mut app, 'j');
    models_loaded(&mut app, "codex", vec![model("model-a", "A", None)]);
    update(&mut app, key(KeyCode::Tab));
    update(&mut app, key(KeyCode::Right));
    update(&mut app, key(KeyCode::Tab));
    press(&mut app, 'l');
    // The directory of a review does not change.
    update(&mut app, key(KeyCode::Tab));
    press(&mut app, 'l');
    update(&mut app, key(KeyCode::Tab));
    press(&mut app, 'l');
    let cmds = update(&mut app, key(KeyCode::Enter));
    let options = cmds.iter().find_map(|cmd| match cmd {
        Cmd::StartReview { options, .. } => Some(options),
        _ => None,
    });
    let options = options.expect("a review start");
    assert_eq!(options.worktree, None);
    assert_eq!(options.agent.as_deref(), Some("codex"));
    assert_eq!(options.branch, None);
    assert!(options.no_prompt);
    let low = EffortChoice::Level("low".to_owned());
    assert_eq!(options.effort, Some(low));
    let model = ModelChoice::Model("model-a".to_owned());
    assert_eq!(options.model, Some(model));
}

#[test]
fn a_review_agent_belongs_to_its_pull_request_row_and_not_to_the_bead() {
    let mut app = with_prs(120, 40);
    let mut list = sessions().as_ref().clone();
    list.push(review_view(7, "bdtest-hkd.2", AgentStatus::Waiting));
    list.push(review_view(9, "", AgentStatus::Idle));
    update(&mut app, Msg::Sessions(Arc::new(list)));

    let bead = BeadId::from("bdtest-hkd.2");
    assert_eq!(app.sessions_of(&bead).len(), 1);
    assert_eq!(app.sessions_of(&review_key(7)).len(), 1);
    // A review without a bead is not a project session.
    assert!(app.sessions_of(&PROJECT_ID).is_empty());
    assert_eq!(app.marks().get(&bead).map(Vec::len), Some(1));

    select_row(&mut app, "bdtest-hkd.2");
    assert_eq!(
        app.selected_session().map(|s| s.session.name.as_str()),
        Some("bdm-bdtest-hkd_2")
    );
    select_row(&mut app, "bdtest-hkd.2 #7");
    assert_eq!(
        app.selected_session().map(|s| s.session.name.as_str()),
        Some("bdm-pr7-demo")
    );
    assert_eq!(app.right_view(), app.view);
    // ⏎ focuses the review agent.
    update(&mut app, key(crossterm::event::KeyCode::Enter));
    let focus = app.focus.as_ref().expect("a focus");
    assert_eq!(focus.name, "bdm-pr7-demo");
    assert_eq!(focus.bead.as_str(), "#7");
    app.focus = None;

    // A start with a live review asks first.
    press_start(&mut app);
    assert!(matches!(
        &app.overlay,
        Some(Overlay::ConfirmStart { bead, .. }) if bead.as_str() == "#7"
    ));
    let cmds = press(&mut app, 'y');
    assert!(start_review_cmd(&cmds).is_some());

    // The started review gets the selection of the row.
    let mut second = review_view(7, "bdtest-hkd.2", AgentStatus::Starting);
    second.session.name = "bdm-pr7-demo-2".to_owned();
    update(
        &mut app,
        Msg::AgentStarted {
            view: Box::new(second),
            warnings: Vec::new(),
        },
    );
    assert!(app.starting.is_empty());
    assert!(
        flash_text(&app).starts_with(
            "The agent on the pull request #7 started in bdm-pr7-demo-2 at the commit 0000000"
        ),
        "{}",
        flash_text(&app)
    );
    assert_eq!(app.session_position(), Some((2, 2)));
    let text = plain(&crate::tui::details::selected_lines(&app, 80));
    assert!(text.contains("reviews  2 agents, 2 live"), "{text}");
}

/// The sessions of [`sessions`] and `reviews`.
fn with_reviews(app: &mut App, reviews: Vec<SessionView>) {
    let mut list = sessions().as_ref().clone();
    list.extend(reviews);
    update(app, Msg::Sessions(Arc::new(list)));
}

#[test]
fn a_pull_request_that_is_not_in_the_list_keeps_the_rows_of_its_reviews() {
    let mut app = with_prs(120, 40);
    with_reviews(
        &mut app,
        vec![
            review_view(7, "bdtest-hkd.2", AgentStatus::Waiting),
            review_view(5, "", AgentStatus::Exited { code: Some(0) }),
        ],
    );
    let store = BeadId::from("bdtest-hkd.2");
    assert_eq!(numbers(&app.section_prs()), [7, 8, 9, 12, 5]);
    assert_eq!(numbers(&app.prs_of(&store)), [7, 12]);
    select_row(&mut app, "bdtest-hkd.2 #7");

    // The pull request closes: the rows stay after the rows of the list,
    // and the selection stays on the row.
    let list: Vec<OpenPullRequest> = open_prs().into_iter().filter(|pr| pr.number != 7).collect();
    update(&mut app, prs_msg(PrScope::Mine, Ok(list)));
    assert_eq!(numbers(&app.section_prs()), [8, 9, 12, 7, 5]);
    assert_eq!(numbers(&app.prs_of(&store)), [12, 7]);
    assert!(matches!(app.selected_pr(), Some(PrItem::Gone(gone)) if gone.number == 7));
    assert_eq!(row(&app), "bdtest-hkd.2 #7");
    assert_eq!(
        app.selected_session().map(|s| s.session.name.as_str()),
        Some("bdm-pr7-demo")
    );
    assert_eq!(app.agent_row_key(), Some(review_key(7)));
    let text = plain(&details::selected_lines(&app, 120));
    assert!(text.starts_with("#7 not in the list"), "{text}");
    assert!(text.contains("bead     bdtest-hkd.2"), "{text}");
    assert!(
        text.contains("url      https://example.test/demo/pull/7"),
        "{text}"
    );
    assert!(text.contains("reviews  1 agent, live"), "{text}");

    // A review needs a pull request of the list.
    for c in ['t', 'w'] {
        app.flash = None;
        let cmds = press(&mut app, c);
        assert!(start_review_cmd(&cmds).is_none());
        assert_eq!(
            flash_text(&app),
            "The pull request #7 is not in the list. Start a review on a pull request of the list."
        );
        assert!(app.overlay.is_none(), "{:?}", app.overlay);
    }

    // The rows go with the last review session.
    with_reviews(
        &mut app,
        vec![review_view(5, "", AgentStatus::Exited { code: Some(0) })],
    );
    assert_eq!(row(&app), "bdtest-hkd.2");
    assert_eq!(numbers(&app.section_prs()), [8, 9, 12, 5]);
    select_row(&mut app, "#5");
    with_reviews(&mut app, Vec::new());
    assert_eq!(row(&app), "title");
    assert_eq!(numbers(&app.section_prs()), [8, 9, 12]);
}

#[test]
fn a_closed_bead_stays_while_its_pull_request_that_is_not_in_the_list_has_reviews() {
    let mut app = with_prs(120, 40);
    let typo = BeadId::from("bdtest-a91");
    let shown = |app: &App| app.rows().iter().any(|r| r.id == typo);
    with_reviews(
        &mut app,
        vec![review_view(
            8,
            "bdtest-a91",
            AgentStatus::Exited { code: Some(0) },
        )],
    );
    select_row(&mut app, "bdtest-a91 #8");

    // The pull request merges: the closed bead and the row below it stay,
    // and the selection stays on the row.
    let list: Vec<OpenPullRequest> = open_prs().into_iter().filter(|pr| pr.number != 8).collect();
    update(&mut app, prs_msg(PrScope::Mine, Ok(list)));
    assert!(shown(&app));
    assert_eq!(numbers(&app.prs_of(&typo)), [8]);
    assert_eq!(row(&app), "bdtest-a91 #8");
    assert!(matches!(app.selected_pr(), Some(PrItem::Gone(gone)) if gone.number == 8));

    // Also when the list is not available.
    update(
        &mut app,
        prs_msg(PrScope::Mine, Err(error("gh: not found", true))),
    );
    assert!(!app.pr_list_on());
    assert!(shown(&app));
    assert_eq!(row(&app), "bdtest-a91 #8");

    // The closed bead leaves the tree with the last review record.
    with_reviews(&mut app, Vec::new());
    assert!(!shown(&app));
}

#[test]
fn the_section_shows_the_reviews_also_when_the_list_is_off() {
    let mut app = loaded(120, 30);
    assert!(!app.pr_section_shown());
    with_reviews(&mut app, vec![review_view(5, "", AgentStatus::Idle)]);
    assert!(app.pr_section_shown());
    assert!(!app.pr_list_on());
    let lines = hit::tree_lines(&app, &app.rows());
    assert!(lines.contains(&TreeLine::PrTitle));
    assert!(lines.contains(&TreeLine::PrRow(0)));
    let cmds = update(&mut app, Msg::Tick(clock()));
    assert!(cmds.iter().all(|c| !matches!(c, Cmd::LoadPullRequests(_))));
    select_row(&mut app, "#5");
    assert_eq!(app.agent_row_key(), Some(review_key(5)));
    let text = plain(&details::selected_lines(&app, 120));
    assert!(!text.contains("bead "), "{text}");

    with_reviews(&mut app, Vec::new());
    assert!(!app.pr_section_shown());
    assert!(!app.pr_section_selected());
}

#[test]
fn n_and_shift_n_go_to_the_waiting_review_agents() {
    let mut app = with_prs(120, 40);
    // `sessions` has a waiting agent on bdtest-hkd.1.
    with_reviews(
        &mut app,
        vec![
            review_view(9, "", AgentStatus::Waiting),
            review_view(5, "", AgentStatus::Waiting),
        ],
    );
    press(&mut app, 'g');
    press(&mut app, 'n');
    assert_eq!(row(&app), "#9");
    assert_eq!(
        app.selected_session().map(|s| s.session.name.as_str()),
        Some("bdm-pr9-demo")
    );
    press(&mut app, 'n');
    assert_eq!(row(&app), "#5", "a pull request that is not in the list");
    press(&mut app, 'n');
    assert_eq!(row(&app), "bdtest-hkd.1");
    press(&mut app, 'n');
    assert_eq!(row(&app), "#9", "the search wraps");
    press(&mut app, 'N');
    assert_eq!(row(&app), "bdtest-hkd.1");
    press(&mut app, 'N');
    assert_eq!(row(&app), "#5");

    // From the title row of the section, and with the rows hidden.
    select_row(&mut app, "title");
    press(&mut app, 'h');
    press(&mut app, 'n');
    assert!(app.prs_open);
    assert_eq!(row(&app), "#9");
    select_row(&mut app, "title");
    press(&mut app, 'N');
    assert_eq!(row(&app), "bdtest-hkd.1");

    // Two waiting reviews of a row below a bead: the row stays.
    let mut second = review_view(7, "bdtest-hkd.2", AgentStatus::Waiting);
    second.session.name = "bdm-pr7-demo-2".to_owned();
    with_reviews(
        &mut app,
        vec![review_view(7, "bdtest-hkd.2", AgentStatus::Waiting), second],
    );
    select_row(&mut app, "bdtest-hkd.2 #7");
    press(&mut app, '[');
    assert_eq!(app.session_position(), Some((1, 2)));
    press(&mut app, 'n');
    assert_eq!(row(&app), "bdtest-hkd.2 #7");
    assert_eq!(app.session_position(), Some((2, 2)));
}

/// Picks the closed bead `bdtest-a91`, which the tree shows.
fn pick_closed(app: &mut App) {
    select(app, "bdtest-a91");
    press(app, ' ');
    assert_eq!(app.picked_count(), 1);
    app.flash = None;
}

const DROPPED: &str = "The list does not show 1 picked bead now. It is not picked.";

#[test]
fn a_closed_picked_bead_leaves_the_picked_beads_with_its_pull_request() {
    let mut app = with_prs(120, 40);
    pick_closed(&mut app);
    let mut list = open_prs();
    list.retain(|pr| pr.number != 8);
    update(&mut app, prs_msg(PrScope::Mine, Ok(list)));
    assert_eq!(app.picked_count(), 0);
    assert_eq!(flash_text(&app), DROPPED);
}

#[test]
fn a_change_of_the_marks_and_of_the_kept_beads_counts_a_picked_bead_once() {
    // An agent and a review of a pull request that is not in the list show
    // the closed bead. Both end in one message.
    let mut app = with_prs(120, 40);
    let agent = testutil::session("bdtest-a91", AgentStatus::Idle);
    let review = review_view(5, "bdtest-a91", AgentStatus::Idle);
    with_reviews(&mut app, vec![agent.clone(), review.clone()]);
    update(&mut app, prs_msg(PrScope::Mine, Ok(Vec::new())));
    pick_closed(&mut app);
    with_reviews(&mut app, Vec::new());
    assert_eq!(app.picked_count(), 0);
    assert_eq!(flash_text(&app), DROPPED);
    assert!(app.notices.is_empty(), "one message");

    // The agent ends, and the review keeps the bead in the same message.
    with_reviews(&mut app, vec![agent]);
    pick_closed(&mut app);
    with_reviews(&mut app, vec![review]);
    assert_eq!(app.picked_count(), 1);
    assert_eq!(flash_text(&app), "");
}

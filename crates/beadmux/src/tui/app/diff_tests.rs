//! The diff of a pull request or of a session branch (ARCHITECTURE 8.19).

use std::path::PathBuf;

use beadmux_core::config::PrScope;
use beadmux_core::diff::{DiffSource, split};
use beadmux_core::{Worktree, WorktreeCounts, WorktreeState};
use ratatui::buffer::Buffer;
use ratatui::text::Line;

use super::*;
use crate::tui::testutil::{self, key, loaded, open_prs, press, select, with_prs};
use crate::tui::{details, view};

const PATCH: &str = "\
diff --git a/a.rs b/a.rs
--- a/a.rs
+++ b/a.rs
@@ -1,2 +1,2 @@
 keep
-old
+new
diff --git a/b.rs b/b.rs
--- a/b.rs
+++ b/b.rs
@@ -1 +1,2 @@
 b
+c";

fn flash_text(app: &App) -> &str {
    app.flash.as_ref().map_or("", |f| f.text.as_str())
}

/// The text of the screen, one line for each row.
fn screen(app: &App) -> String {
    let mut buf = Buffer::empty(app.screen);
    view::draw(app, app.screen, &mut buf);
    let rows: Vec<String> = (0..app.screen.height)
        .map(|y| {
            (0..app.screen.width)
                .map(|x| buf[(x, y)].symbol().to_owned())
                .collect()
        })
        .collect();
    rows.join("\n")
}

fn details_text(app: &App) -> String {
    let lines: Vec<String> = details::selected_lines(app, 60)
        .iter()
        .map(|line| line.spans.iter().map(|s| s.content.as_ref()).collect())
        .collect();
    lines.join("\n")
}

/// Selects the row of the pull request `number` in the section. Returns the
/// commands of the last step.
fn select_pr(app: &mut App, number: u64) -> Vec<Cmd> {
    press(app, 'g');
    for _ in 0..20 {
        let cmds = press(app, 'j');
        if app.selected_pr().map(PrItem::number) == Some(number) {
            return cmds;
        }
    }
    panic!("the section has no pull request #{number}");
}

fn head(number: u64) -> String {
    format!("{number:040x}")
}

fn load_of(cmds: &[Cmd]) -> Option<&Cmd> {
    cmds.iter().find(|cmd| matches!(cmd, Cmd::LoadDiff { .. }))
}

fn render_width(cmds: &[Cmd]) -> Option<u16> {
    cmds.iter().find_map(|cmd| match cmd {
        Cmd::RenderDiff { width, .. } => Some(*width),
        _ => None,
    })
}

fn loaded_msg(number: u64, patch: &str) -> Msg {
    Msg::DiffLoaded {
        target: DiffTarget::Pr(number),
        head: head(number),
        result: Ok(split(patch)),
    }
}

/// The app of [`with_prs`] with the pull request 7 selected and its diff
/// loaded.
fn with_diff() -> App {
    let mut app = with_prs(120, 30);
    select_pr(&mut app, 7);
    update(&mut app, loaded_msg(7, PATCH));
    app
}

#[test]
fn a_pull_request_row_loads_its_diff_once_for_each_head_commit() {
    let mut app = with_prs(120, 30);
    let cmds = select_pr(&mut app, 7);
    assert_eq!(
        load_of(&cmds),
        Some(&Cmd::LoadDiff {
            target: DiffTarget::Pr(7),
            head: head(7),
            source: DiffSource::PullRequest { number: 7 },
        })
    );
    assert!(details_text(&app).contains("Loading the files…"));
    let cmds = update(&mut app, Msg::Tick(testutil::clock()));
    assert_eq!(load_of(&cmds), None, "one load at a time");

    let cmds = update(&mut app, loaded_msg(7, PATCH));
    assert_eq!(load_of(&cmds), None);
    assert_eq!(
        render_width(&cmds),
        None,
        "the Details view needs no filter"
    );
    let text = details_text(&app);
    assert!(text.contains("Files (2)"), "{text}");
    assert!(text.contains("+1 -1  a.rs"), "{text}");
    assert!(text.contains("+1 -0  b.rs"), "{text}");
    assert!(text.contains("Press d to show the diff."), "{text}");

    // The cache keeps the diff of the head commit.
    select_pr(&mut app, 8);
    let cmds = select_pr(&mut app, 7);
    assert_eq!(load_of(&cmds), None);

    // A new head commit loads the diff again.
    let mut prs = open_prs();
    prs[0].head_oid = "new".to_owned();
    let cmds = update(
        &mut app,
        Msg::PullRequests {
            scope: PrScope::Mine,
            result: Ok(prs),
        },
    );
    assert!(
        matches!(load_of(&cmds), Some(Cmd::LoadDiff { head, .. }) if head == "new"),
        "{cmds:?}"
    );
    // The result for the old head commit does not apply.
    update(&mut app, loaded_msg(7, ""));
    assert!(details_text(&app).contains("Loading the files…"));
}

#[test]
fn a_failed_load_shows_its_error_and_r_loads_again() {
    let mut app = with_prs(120, 30);
    select_pr(&mut app, 7);
    let failed = Msg::DiffLoaded {
        target: DiffTarget::Pr(7),
        head: head(7),
        result: Err("`gh pr diff 7` failed: HTTP 406".to_owned()),
    };
    let cmds = update(&mut app, failed);
    assert_eq!(load_of(&cmds), None, "no load again without a request");
    assert!(details_text(&app).contains("Cannot load the diff: `gh pr diff 7` failed"));
    press(&mut app, 'd');
    assert!(screen(&app).contains("Cannot load the diff"));
    let cmds = press(&mut app, 'R');
    assert!(load_of(&cmds).is_some(), "{cmds:?}");
}

#[test]
fn d_opens_the_diff_view_and_the_keys_scroll_it() {
    let mut app = with_diff();
    let cmds = press(&mut app, 'd');
    assert!(app.diff_view.is_some());
    let width = app.areas().right_size().0;
    assert_eq!(render_width(&cmds), Some(width), "the filter runs");
    let text = screen(&app);
    assert!(text.contains("diff · 1/2 · a.rs  +1 -1"), "{text}");
    assert!(text.contains("diff --git a/a.rs b/a.rs"), "{text}");
    assert!(text.contains("+new"), "{text}");
    assert!(text.contains("esc close"), "{text}");

    let row = app.selected_pr().map(PrItem::number);
    press(&mut app, 'j');
    assert_eq!(app.diff_scroll(), 1);
    assert_eq!(app.selected_pr().map(PrItem::number), row, "j scrolls");
    update(&mut app, key(KeyCode::Up));
    assert_eq!(app.diff_scroll(), 0);
    press(&mut app, ']');
    assert_eq!(app.diff_scroll(), 7, "the second file starts at the top");
    assert!(screen(&app).contains("diff · 2/2 · b.rs  +1 -0"));
    press(&mut app, ']');
    assert_eq!(app.diff_scroll(), 7, "the last file");
    press(&mut app, 'j');
    assert_eq!(app.diff_scroll(), 7, "the scroll ends at the last file");
    update(&mut app, key(KeyCode::PageUp));
    assert_eq!(app.diff_scroll(), 4);
    press(&mut app, '[');
    assert_eq!(app.diff_scroll(), 0, "the start of the file at the top");
    press(&mut app, 'G');
    assert_eq!(app.diff_scroll(), 7);
    press(&mut app, 'g');
    assert_eq!(app.diff_scroll(), 0);
    assert_eq!(app.selected_pr().map(PrItem::number), row, "g scrolls");

    update(&mut app, key(KeyCode::Esc));
    assert!(app.diff_view.is_none());
    assert!(screen(&app).contains("Files (2)"));
    press(&mut app, 'd');
    press(&mut app, 'd');
    assert!(app.diff_view.is_none(), "d closes the view");
}

#[test]
fn the_view_closes_when_the_selection_changes() {
    let mut app = with_diff();
    press(&mut app, 'd');
    press(&mut app, 'J');
    assert!(app.diff_view.is_none());
    assert_ne!(app.selected_pr().map(PrItem::number), Some(7));
}

#[test]
fn the_view_closes_when_the_right_panel_is_not_on_the_screen() {
    let tab = key(KeyCode::Tab);
    // The width of the screen, and the messages that hide the right panel.
    let cases = [
        (80, vec![tab.clone()]),
        (120, vec![testutil::ctrl('z'), tab]),
        (120, vec![Msg::Resize(80, 30)]),
    ];
    for (width, hide) in cases {
        let label = format!("{width}: {hide:?}");
        let mut app = with_prs(width, 30);
        select_pr(&mut app, 7);
        // On a narrow screen, the diff loads when the right panel shows.
        press(&mut app, 'd');
        update(&mut app, loaded_msg(7, PATCH));
        press(&mut app, 'j');
        assert_eq!(app.diff_scroll(), 1, "{label}");
        for msg in hide {
            assert!(app.diff_view.is_some() && app.right_visible(), "{label}");
            update(&mut app, msg);
        }
        assert!(!app.right_visible(), "{label}");
        assert!(app.diff_view.is_none(), "{label}");
        let text = screen(&app);
        assert!(
            !text.contains("esc close"),
            "the tree hints, {label}: {text}"
        );
        assert_eq!(
            app.selected_pr().map(PrItem::number),
            Some(7),
            "the row stays, {label}"
        );

        // `d` opens the view again at the top.
        press(&mut app, 'd');
        assert!(app.diff_view.is_some() && app.right_visible(), "{label}");
        assert_eq!(app.diff_scroll(), 0, "{label}");
        update(&mut app, key(KeyCode::Tab));
        press(&mut app, 'j');
        assert!(app.diff_view.is_none(), "{label}");
        assert_ne!(
            app.selected_pr().map(PrItem::number),
            Some(7),
            "j moves the selection, {label}"
        );
    }
}

#[test]
fn tab_in_the_diff_view_of_an_agent_shows_the_tree_panel_at_once() {
    let mut app = loaded(80, 30);
    let (list, name) = branch_sessions(Some("abc"));
    update(&mut app, Msg::Sessions(Arc::new(list)));
    select(&mut app, "bdtest-hkd.2");
    assert!(app.has_views());
    press(&mut app, 'd');
    let target = app.diff_view.as_ref().map(|view| view.target.clone());
    assert_eq!(target, Some(DiffTarget::Branch(name)));
    assert_eq!(app.panel, Panel::Right);
    let view = app.right_view();
    update(&mut app, key(KeyCode::Tab));
    assert_eq!(app.panel, Panel::Tree, "one Tab shows the tree panel");
    assert!(app.diff_view.is_none());
    assert_eq!(app.right_view(), view, "the view under the diff stays");
    press(&mut app, 'j');
    assert_ne!(app.selected_id().map(BeadId::as_str), Some("bdtest-hkd.2"));
}

#[test]
fn the_filter_output_shows_and_a_new_width_runs_the_filter_again() {
    let mut app = with_diff();
    let cmds = press(&mut app, 'd');
    let width = render_width(&cmds).unwrap();
    let cmds = press(&mut app, 'j');
    assert_eq!(render_width(&cmds), None, "one filter run at a time");
    let rendered = |width: u16| Msg::DiffRendered {
        target: DiffTarget::Pr(7),
        head: head(7),
        width,
        result: Ok(vec![
            Some(vec![Line::raw("a.rs by the filter"), Line::raw("a line")]),
            None,
        ]),
    };
    let cmds = update(&mut app, rendered(width));
    assert_eq!(render_width(&cmds), None);
    let text = screen(&app);
    assert!(text.contains("a line"), "{text}");
    assert!(
        text.contains("diff --git a/b.rs b/b.rs"),
        "a file without output has plain colors: {text}"
    );
    press(&mut app, ']');
    assert_eq!(app.diff_scroll(), 2);

    let cmds = update(&mut app, Msg::Resize(100, 30));
    let narrow = render_width(&cmds).unwrap();
    assert!(narrow < width);
    press(&mut app, 'g');
    assert!(
        screen(&app).contains("a line"),
        "the old output stays until the new one comes"
    );
    update(&mut app, rendered(narrow));
    let cmds = update(&mut app, Msg::Tick(testutil::clock()));
    assert_eq!(render_width(&cmds), None);
}

#[test]
fn a_missing_filter_gives_plain_colors_and_one_message() {
    let mut app = with_diff();
    let cmds = press(&mut app, 'd');
    let missing = Msg::DiffRendered {
        target: DiffTarget::Pr(7),
        head: head(7),
        width: render_width(&cmds).unwrap(),
        result: Err("delta".to_owned()),
    };
    let cmds = update(&mut app, missing);
    assert_eq!(render_width(&cmds), None, "no second run");
    assert!(flash_text(&app).starts_with("delta (ui.diff_filter) is not on the PATH"));
    assert!(screen(&app).contains("+new"));
    let cmds = update(&mut app, Msg::Resize(100, 30));
    assert_eq!(render_width(&cmds), None);
}

#[test]
fn an_empty_filter_setting_runs_no_filter() {
    let mut init = testutil::init(120, 30);
    init.ui.pull_requests = PrScope::Mine;
    init.ui.diff_filter = Vec::new();
    let mut app = App::new(init);
    update(&mut app, Msg::BeadsLoaded(Ok(testutil::beads())));
    update(
        &mut app,
        Msg::PullRequests {
            scope: PrScope::Mine,
            result: Ok(open_prs()),
        },
    );
    select_pr(&mut app, 7);
    update(&mut app, loaded_msg(7, PATCH));
    let cmds = press(&mut app, 'd');
    assert_eq!(render_width(&cmds), None);
    assert!(screen(&app).contains("+new"));
}

/// The sessions of [`testutil::sessions`] with a worktree for the agent on
/// `bdtest-hkd.2`, and the name of its session. `head` is the head commit
/// of the branch.
fn branch_sessions(head: Option<&str>) -> (Vec<SessionView>, String) {
    let mut list = testutil::sessions().as_ref().clone();
    let view = list
        .iter_mut()
        .find(|s| s.session.bead_id == "bdtest-hkd.2")
        .unwrap();
    let name = view.session.name.clone();
    view.session.worktree = Some(Worktree {
        path: PathBuf::from("/work/demo/.bdm/worktrees/x"),
        branch: "bead/bdtest-hkd.2".to_owned(),
        chosen: false,
    });
    view.worktree_state = Some(WorktreeState::Known(WorktreeCounts {
        base: "main".to_owned(),
        head: head.map(str::to_owned),
        ..WorktreeCounts::default()
    }));
    (list, name)
}

#[test]
fn an_agent_with_a_worktree_shows_the_diff_of_its_branch() {
    let mut app = loaded(120, 30);
    let (list, name) = branch_sessions(None);
    update(&mut app, Msg::Sessions(Arc::new(list)));
    select(&mut app, "bdtest-hkd.2");
    let cmds = press(&mut app, 'd');
    assert_eq!(app.diff_target(), Some(DiffTarget::Branch(name.clone())));
    assert_eq!(load_of(&cmds), None);
    assert!(screen(&app).contains("The head commit of the branch is not known"));

    let (list, _) = branch_sessions(Some("abc"));
    let cmds = update(&mut app, Msg::Sessions(Arc::new(list)));
    assert_eq!(
        load_of(&cmds),
        Some(&Cmd::LoadDiff {
            target: DiffTarget::Branch(name.clone()),
            head: "abc".to_owned(),
            source: DiffSource::Branch {
                worktree: PathBuf::from("/work/demo/.bdm/worktrees/x"),
                base: "main".to_owned(),
            },
        })
    );
    assert!(screen(&app).contains("Loading the diff…"));
    let empty = Msg::DiffLoaded {
        target: DiffTarget::Branch(name),
        head: "abc".to_owned(),
        result: Ok(Vec::new()),
    };
    update(&mut app, empty);
    assert!(screen(&app).contains("No changes."));
}

#[test]
fn a_row_without_a_diff_gives_a_message() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.3");
    let cmds = press(&mut app, 'd');
    assert!(app.diff_view.is_none());
    assert!(cmds.is_empty());
    assert!(flash_text(&app).starts_with("No diff:"));
}

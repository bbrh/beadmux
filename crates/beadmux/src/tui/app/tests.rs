use std::path::Path;

use beadmux_beads::fake::FakeBeadsClient;
use beadmux_beads::{BeadChanges, BeadEdit, BeadId, BeadsClient, BeadsError};
use beadmux_core::config::PanelView;
use beadmux_core::expected::SessionPaths;
use beadmux_core::promote::{SessionPromotion, Stage, Via};
use beadmux_core::promoter::Outlook;
use beadmux_core::runtime::StartWarning;
use beadmux_core::{AgentStatus, LockState, WorktreeCounts};
use chrono::TimeDelta;
use crossterm::event::KeyCode;
use ratatui::text::Text;

use super::*;
use crate::tui::editor::Editor;
use crate::tui::layout::Panel;
use crate::tui::testutil::{
    self, beads, beads_closed, clock, ctrl, key, loaded, model, models_loaded, press, press_start,
    select, session, sessions, type_text,
};

fn ids(app: &App) -> Vec<String> {
    app.rows().iter().map(|r| r.id.to_string()).collect()
}

fn selected(app: &App) -> &str {
    app.selected_id().map_or("", BeadId::as_str)
}

fn flash_text(app: &App) -> &str {
    app.flash.as_ref().map_or("", |f| f.text.as_str())
}

fn stream_target(cmds: &[Cmd]) -> Option<Option<StreamTarget>> {
    cmds.iter().find_map(|c| match c {
        Cmd::StreamPane(t) => Some(t.clone()),
        _ => None,
    })
}

#[test]
fn snapshot_builds_the_tree_and_loads_the_first_detail() {
    let mut app = App::new(testutil::init(120, 30));
    assert!(app.tree.is_none());
    let cmds = update(&mut app, Msg::BeadsLoaded(Ok(beads())));
    assert_eq!(
        ids(&app),
        [
            "bdtest-hkd",
            "bdtest-hkd.2",
            "bdtest-hkd.1",
            "bdtest-hkd.3",
            "bdtest-k2m",
            "bdtest-k2m.1",
            "bdtest-q7d",
        ]
    );
    assert_eq!(selected(&app), "bdtest-hkd");
    let detail = Cmd::LoadDetail(BeadId::from("bdtest-hkd"));
    assert_eq!(cmds, [detail]);
    assert!(app.take_dirty());
    assert!(!app.take_dirty());
}

#[test]
fn sessions_mark_the_tree_and_keep_the_order() {
    let app = loaded(120, 30);
    let rows = app.rows();
    let marks = |id: &str| {
        rows.iter()
            .find(|r| r.id.as_str() == id)
            .map(|r| r.marks.clone())
            .unwrap_or_default()
    };
    assert_eq!(marks("bdtest-hkd.2"), [AgentMark(AgentStatus::Running)]);
    assert_eq!(marks("bdtest-hkd.1"), [AgentMark(AgentStatus::Waiting)]);
    let epic = &rows[0];
    assert!(epic.marks.is_empty());
    assert_eq!(epic.most_urgent, Some(AgentMark(AgentStatus::Waiting)));
    assert_eq!(app.live_agents(), 2);
}

#[test]
fn navigation_keys_move_collapse_and_expand() {
    let mut app = loaded(120, 30);
    press(&mut app, 'j');
    assert_eq!(selected(&app), "bdtest-hkd.2");
    update(&mut app, key(KeyCode::Down));
    assert_eq!(selected(&app), "bdtest-hkd.1");
    press(&mut app, 'k');
    assert_eq!(selected(&app), "bdtest-hkd.2");
    press(&mut app, 'G');
    assert_eq!(selected(&app), "bdtest-q7d");
    press(&mut app, 'g');
    assert!(
        app.title_selected(),
        "g goes to the title row of the project"
    );
    press(&mut app, 'j');
    assert!(
        app.project_selected() && !app.title_selected(),
        "the start row"
    );
    press(&mut app, 'j');
    assert!(app.activity_selected(), "the row of Activity");
    press(&mut app, 'j');
    assert!(app.queue_selected(), "the row of the queue");
    press(&mut app, 'j');
    assert_eq!(selected(&app), "bdtest-hkd");
    press(&mut app, 'h');
    assert_eq!(ids(&app).len(), 4);
    press(&mut app, 'l');
    assert_eq!(ids(&app).len(), 7);
    press(&mut app, 'j');
    press(&mut app, 'h');
    assert_eq!(
        selected(&app),
        "bdtest-hkd",
        "h on a leaf selects the parent"
    );
    press(&mut app, 'h');
    assert_eq!(ids(&app).len(), 4);
}

#[test]
fn shift_arrows_collapse_and_expand_all_beads() {
    use crossterm::event::KeyModifiers;

    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.1");
    update(&mut app, key_with(KeyCode::Left, KeyModifiers::SHIFT));
    assert_eq!(ids(&app), ["bdtest-hkd", "bdtest-k2m", "bdtest-q7d"]);
    assert_eq!(
        selected(&app),
        "bdtest-hkd",
        "the selection goes to the visible parent"
    );
    update(&mut app, key_with(KeyCode::Right, KeyModifiers::SHIFT));
    assert_eq!(ids(&app).len(), 7);
    assert_eq!(selected(&app), "bdtest-hkd");

    press(&mut app, 'H');
    assert_eq!(ids(&app).len(), 3);
    press(&mut app, 'L');
    assert_eq!(ids(&app).len(), 7);

    press(&mut app, 'g');
    assert!(app.project_selected());
    press(&mut app, 'H');
    assert_eq!(ids(&app).len(), 3, "the keys work on the project section");
    assert!(app.project_selected(), "the project section stays selected");
}

#[test]
fn shift_up_and_down_move_13_rows() {
    use crossterm::event::KeyModifiers;

    let mut app = App::new(testutil::init(120, 30));
    let many = (1..=20)
        .map(|i| beadmux_beads::fake::bead(&format!("bdtest-r{i:02}"), "Row"))
        .collect();
    update(&mut app, Msg::BeadsLoaded(Ok(many)));
    let rows = ids(&app);
    assert_eq!(rows.len(), 20);
    assert_eq!(selected(&app), rows[0]);

    update(&mut app, key_with(KeyCode::Down, KeyModifiers::SHIFT));
    assert_eq!(selected(&app), rows[13]);
    update(&mut app, key_with(KeyCode::Down, KeyModifiers::SHIFT));
    assert_eq!(selected(&app), rows[19], "the selection stops at the end");
    update(&mut app, key_with(KeyCode::Up, KeyModifiers::SHIFT));
    assert_eq!(selected(&app), rows[6]);
    update(&mut app, key_with(KeyCode::Up, KeyModifiers::SHIFT));
    assert!(app.project_selected(), "the project section is above");

    assert!(app.title_selected());
    press(&mut app, 'J');
    assert_eq!(
        selected(&app),
        rows[9],
        "the title, start, Activity and Queue rows are above the beads"
    );
    press(&mut app, 'K');
    assert!(app.title_selected());

    press(&mut app, 'G');
    press(&mut app, '/');
    update(&mut app, key_with(KeyCode::Up, KeyModifiers::SHIFT));
    assert_eq!(selected(&app), rows[6], "the filter input keeps the keys");
}

#[test]
fn capital_j_and_k_scroll_the_right_panel_on_a_narrow_screen() {
    let mut app = loaded(80, 10);
    select(&mut app, "bdtest-hkd.2");
    update(&mut app, key(KeyCode::Tab));
    update(&mut app, key(KeyCode::Tab));
    assert_eq!(app.panel, Panel::Right);
    assert_eq!(app.right_view(), PanelView::Details);
    let max = app.detail_max_scroll();
    assert!(max > 1);
    press(&mut app, 'J');
    assert_eq!(app.detail_scroll, max.min(13));
    assert_eq!(selected(&app), "bdtest-hkd.2");
    press(&mut app, 'K');
    assert_eq!(app.detail_scroll, 0);
}

#[test]
fn alt_arrows_move_the_cursor_of_the_filter_one_word() {
    use crossterm::event::KeyModifiers;

    let mut app = loaded(120, 30);
    press(&mut app, '/');
    type_text(&mut app, "one two");
    update(&mut app, key_with(KeyCode::Left, KeyModifiers::ALT));
    type_text(&mut app, "x");
    assert_eq!(app.filter.query, "one xtwo");
    update(&mut app, key_with(KeyCode::Char('b'), KeyModifiers::ALT));
    type_text(&mut app, "y");
    assert_eq!(app.filter.query, "one yxtwo");
    update(&mut app, key_with(KeyCode::Char('b'), KeyModifiers::ALT));
    update(&mut app, key_with(KeyCode::Char('b'), KeyModifiers::ALT));
    update(&mut app, key_with(KeyCode::Right, KeyModifiers::ALT));
    type_text(&mut app, "z");
    assert_eq!(app.filter.query, "one zyxtwo");
}

#[test]
fn filter_narrows_the_tree_and_escape_clears_it() {
    let mut app = loaded(120, 30);
    press(&mut app, '/');
    assert!(matches!(app.overlay, Some(Overlay::Filter(_))));
    type_text(&mut app, "logout");
    assert_eq!(app.filter.query, "logout");
    assert_eq!(ids(&app), ["bdtest-hkd", "bdtest-hkd.3"]);
    assert!(app.rows()[0].dimmed);
    update(&mut app, key(KeyCode::Down));
    assert_eq!(selected(&app), "bdtest-hkd.3");
    update(&mut app, key(KeyCode::Enter));
    assert!(app.overlay.is_none());
    assert_eq!(app.filter.query, "logout", "enter keeps the query");
    update(&mut app, key(KeyCode::Esc));
    assert_eq!(app.filter.query, "");
    assert_eq!(ids(&app).len(), 7);
    assert_eq!(selected(&app), "bdtest-hkd.3", "the selection stays");

    press(&mut app, '/');
    type_text(&mut app, "zzz");
    assert!(ids(&app).is_empty());
    update(&mut app, key(KeyCode::Esc));
    assert!(app.overlay.is_none());
    assert_eq!(ids(&app).len(), 7);
}

#[test]
fn paste_goes_into_the_open_input() {
    let mut app = loaded(120, 30);
    update(&mut app, Msg::Paste("ignored".to_owned()));
    assert_eq!(app.filter.query, "");
    press(&mut app, '/');
    update(&mut app, Msg::Paste("bill\ning".to_owned()));
    assert_eq!(app.filter.query, "bill ing");
}

#[test]
fn closed_and_agents_only_toggles() {
    let mut app = loaded(120, 30);
    assert!(!ids(&app).contains(&"bdtest-a91".to_owned()));
    press(&mut app, 'a');
    assert!(ids(&app).contains(&"bdtest-a91".to_owned()));
    assert_eq!(flash_text(&app), "Closed beads are shown.");
    press(&mut app, 'a');
    assert!(!ids(&app).contains(&"bdtest-a91".to_owned()));

    press(&mut app, 'A');
    assert_eq!(ids(&app), ["bdtest-hkd", "bdtest-hkd.2", "bdtest-hkd.1"]);
    assert!(app.rows()[0].dimmed);
    press(&mut app, 'A');
    assert_eq!(ids(&app).len(), 7);
}

#[test]
fn start_produces_a_command_with_the_pane_size() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-k2m.1");
    assert_eq!(app.right_view(), PanelView::Details);
    let cmds = press_start(&mut app);
    let (w, h) = app.areas().right_size();
    assert!(cmds.contains(&Cmd::StartAgent {
        bead: BeadId::from("bdtest-k2m.1"),
        title: "Invoice export with a long title that does not fit".to_owned(),
        options: StartOptions {
            size: (w, h - 1),
            worktree: None,
            allow_more: false,
            agent: Some("claude".to_owned()),
            no_wrapper: false,
            branch: None,
            no_prompt: false,
            project_prompt: None,
            model: None,
            effort: None,
            caller: None,
            promotion: None,
            stage_confirmed: false,
            paths: None,
            no_earlier_work: false,
            unlock: false,
            slot: None,
            voyage: None,
            run: None,
        },
    }));
    assert_eq!(app.view, PanelView::Agent);
    assert!(press_start(&mut app).is_empty(), "a second start waits");
    assert_eq!(flash_text(&app), "The agent on bdtest-k2m.1 is starting.");

    let started = session("bdtest-k2m.1", AgentStatus::Starting);
    let cmds = update(
        &mut app,
        Msg::AgentStarted {
            view: Box::new(started),
            warnings: Vec::new(),
        },
    );
    assert!(app.starting.is_empty());
    assert_eq!(app.right_view(), PanelView::Agent);
    assert_eq!(
        flash_text(&app),
        "The agent on bdtest-k2m.1 started in bdm-bdtest-k2m_1."
    );
    let target = stream_target(&cmds).flatten();
    assert_eq!(target.map(|t| t.name), Some("bdm-bdtest-k2m_1".to_owned()));
}

#[test]
fn a_start_outside_git_shows_the_warning() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-k2m.1");
    press_start(&mut app);
    update(
        &mut app,
        Msg::AgentStarted {
            view: Box::new(session("bdtest-k2m.1", AgentStatus::Starting)),
            warnings: vec![StartWarning::NotGitRepository.to_string()],
        },
    );
    assert!(app.starting.is_empty());
    assert_eq!(app.flash.as_ref().map(|f| f.level), Some(Level::Warn));
    assert_eq!(
        flash_text(&app),
        format!(
            "The agent on bdtest-k2m.1 started in bdm-bdtest-k2m_1: {}.",
            StartWarning::NotGitRepository
        )
    );
}

#[test]
fn start_on_a_live_agent_and_a_failed_start() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.2");
    assert!(press_start(&mut app).is_empty());
    assert!(matches!(app.overlay, Some(Overlay::ConfirmStart { .. })));
    assert!(press(&mut app, 'n').is_empty());
    assert!(app.overlay.is_none());

    select(&mut app, "bdtest-hkd.3");
    press_start(&mut app);
    update(
        &mut app,
        Msg::AgentFailed {
            bead: BeadId::from("bdtest-hkd.3"),
            error: "claude: not found".to_owned(),
        },
    );
    assert!(app.starting.is_empty());
    assert!(
        matches!(&app.overlay, Some(Overlay::Error { body, .. }) if body == "claude: not found")
    );
    update(&mut app, key(KeyCode::Esc));
    assert!(app.overlay.is_none());
}

#[test]
fn a_start_marks_the_bead_until_the_agent_runs_or_fails() {
    let marks = |app: &App, id: &str| {
        let tree = app.tree.as_ref().unwrap();
        tree.marks(&BeadId::from(id)).to_vec()
    };
    let starting = [AgentMark(AgentStatus::Starting)];
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-k2m.1");
    assert!(marks(&app, "bdtest-k2m.1").is_empty());
    press_start(&mut app);
    assert_eq!(marks(&app, "bdtest-k2m.1"), starting);
    let rows = app.rows();
    let epic = rows.iter().find(|row| row.id.as_str() == "bdtest-k2m");
    let epic = epic.unwrap().most_urgent;
    assert_eq!(epic, Some(AgentMark(AgentStatus::Starting)));

    // A session list without the new session keeps the mark.
    update(&mut app, Msg::Sessions(sessions()));
    assert_eq!(marks(&app, "bdtest-k2m.1"), starting);

    // The session replaces the mark: the bead has one agent, not two.
    update(
        &mut app,
        Msg::AgentStarted {
            view: Box::new(session("bdtest-k2m.1", AgentStatus::Running)),
            warnings: Vec::new(),
        },
    );
    assert_eq!(
        marks(&app, "bdtest-k2m.1"),
        [AgentMark(AgentStatus::Running)]
    );

    select(&mut app, "bdtest-hkd.3");
    press_start(&mut app);
    assert_eq!(marks(&app, "bdtest-hkd.3"), starting);
    update(
        &mut app,
        Msg::AgentFailed {
            bead: BeadId::from("bdtest-hkd.3"),
            error: "claude: not found".to_owned(),
        },
    );
    assert!(marks(&app, "bdtest-hkd.3").is_empty());
}

/// The sessions of [`sessions`], exited: `bdtest-hkd.2` has a worktree
/// with work, `bdtest-hkd.1` has none.
fn exited_sessions() -> Arc<Vec<SessionView>> {
    let exited = AgentStatus::Exited { code: Some(0) };
    let mut tree = session("bdtest-hkd.2", exited);
    tree.session.worktree = Some(beadmux_core::Worktree {
        path: "/work/demo/.bdm/worktrees/bdm-bdtest-hkd_2".into(),
        branch: "bead/bdtest-hkd.2".to_owned(),
        chosen: false,
    });
    tree.worktree_state = Some(beadmux_core::WorktreeState::Known(
        beadmux_core::WorktreeCounts {
            changed_files: 2,
            untracked_files: 1,
            unmerged_commits: 4,
            base: "main".to_owned(),
            head: None,
            outside: None,
        },
    ));
    Arc::new(vec![tree, session("bdtest-hkd.1", exited)])
}

#[test]
fn remove_asks_for_a_confirmation_only_for_an_exited_session() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.2");
    assert!(press(&mut app, 'D').is_empty());
    assert!(app.overlay.is_none());
    assert_eq!(
        flash_text(&app),
        "The agent on bdtest-hkd.2 runs. Stop it with x before you remove it."
    );
    select(&mut app, "bdtest-k2m");
    press(&mut app, 'D');
    assert_eq!(flash_text(&app), "No agent on bdtest-k2m.");

    update(&mut app, Msg::Sessions(exited_sessions()));
    select(&mut app, "bdtest-hkd.1");
    assert!(press(&mut app, 'D').is_empty());
    assert!(matches!(
        &app.overlay,
        Some(Overlay::ConfirmForget { bead, name })
            if bead.as_str() == "bdtest-hkd.1" && name == "bdm-bdtest-hkd_1"
    ));
    assert!(press(&mut app, 'b').is_empty(), "no branch to delete");
    assert!(app.overlay.is_some());
    assert!(press(&mut app, 'n').is_empty());
    assert!(app.overlay.is_none());
    press(&mut app, 'D');
    let cmds = press(&mut app, 'y');
    assert_eq!(cmds, [Cmd::ForgetSession("bdm-bdtest-hkd_1".to_owned())]);
    assert!(app.overlay.is_none());
    assert_eq!(flash_text(&app), "Removing the agent on bdtest-hkd.1…");

    select(&mut app, "bdtest-hkd.2");
    assert!(press(&mut app, 'D').is_empty());
    assert!(matches!(
        &app.overlay,
        Some(Overlay::ConfirmRemove { name, worktree, .. })
            if name == "bdm-bdtest-hkd_2" && worktree.branch == "bead/bdtest-hkd.2"
    ));
    assert!(press(&mut app, 'x').is_empty());
    assert!(app.overlay.is_some());
    assert!(press(&mut app, 'n').is_empty());
    assert!(app.overlay.is_none());

    let name = "bdm-bdtest-hkd_2".to_owned();
    for (key, delete_branch) in [('y', false), ('b', true)] {
        press(&mut app, 'D');
        let cmds = press(&mut app, key);
        let expected = Cmd::RemoveWorktree {
            name: name.clone(),
            delete_branch,
        };
        assert_eq!(cmds, [expected]);
        assert!(app.overlay.is_none());
        assert_eq!(
            flash_text(&app),
            "Removing the worktree of bdm-bdtest-hkd_2…"
        );
    }
}

#[test]
fn a_worktree_removal_shows_the_branch_or_the_error_of_git() {
    let mut app = loaded(120, 30);
    let name = "bdm-bdtest-hkd_2".to_owned();
    let removed = |branch| {
        Ok(RemovedWorktree {
            worktree: beadmux_core::Worktree {
                path: "/work/demo/.bdm/worktrees/bdm-bdtest-hkd_2".into(),
                branch: "bead/bdtest-hkd.2".to_owned(),
                chosen: false,
            },
            branch,
            terminals: 0,
        })
    };
    let cases = [
        (
            beadmux_core::runtime::BranchOutcome::Kept,
            Level::Info,
            "Removed the worktree of bdm-bdtest-hkd_2. The branch bead/bdtest-hkd.2 stays.",
        ),
        (
            beadmux_core::runtime::BranchOutcome::Deleted,
            Level::Info,
            "Removed the worktree of bdm-bdtest-hkd_2 and deleted the branch bead/bdtest-hkd.2.",
        ),
        (
            beadmux_core::runtime::BranchOutcome::NotDeleted("not fully merged".to_owned()),
            Level::Warn,
            "Removed the worktree of bdm-bdtest-hkd_2. The branch bead/bdtest-hkd.2 stays: \
             not fully merged",
        ),
    ];
    for (branch, level, text) in cases {
        let result = removed(branch);
        update(
            &mut app,
            Msg::WorktreeRemoved {
                name: name.clone(),
                result,
            },
        );
        let flash = app.flash.as_ref().expect("flash");
        assert_eq!((flash.level, flash.text.as_str()), (level, text));
    }

    let error = "git worktree remove -- /x: fatal: '/x' contains modified or untracked files";
    update(
        &mut app,
        Msg::WorktreeRemoved {
            name,
            result: Err(error.to_owned()),
        },
    );
    assert!(matches!(
        &app.overlay,
        Some(Overlay::Error { title, body })
            if title == "Cannot remove the worktree of bdm-bdtest-hkd_2" && body == error
    ));
}

#[test]
fn stop_asks_for_a_confirmation() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.2");
    assert!(press(&mut app, 'x').is_empty());
    assert!(matches!(app.overlay, Some(Overlay::ConfirmStop { .. })));
    assert!(press(&mut app, 'n').is_empty());
    assert!(app.overlay.is_none());
    press(&mut app, 'x');
    let cmds = press(&mut app, 'y');
    assert_eq!(cmds, [Cmd::StopAgent("bdm-bdtest-hkd_2".to_owned())]);
    assert!(app.overlay.is_none());

    select(&mut app, "bdtest-k2m");
    assert!(press(&mut app, 'x').is_empty());
    assert!(app.overlay.is_none());
    assert_eq!(
        flash_text(&app),
        "No agent on bdtest-k2m. Press t to start one."
    );
}

#[test]
fn p_opens_no_window_without_expected_paths() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.1");
    assert!(press(&mut app, 'p').is_empty());
    assert!(app.overlay.is_none());
    assert!(app.focus.is_none());
    assert_eq!(flash_text(&app), "The agent has no expected paths.");
}

#[test]
fn mode_rule_and_tab() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.2");
    assert_eq!(app.right_view(), PanelView::Agent);
    let cmds = press(&mut app, 'j');
    assert_eq!(selected(&app), "bdtest-hkd.1");
    let target = stream_target(&cmds).flatten();
    assert_eq!(
        target,
        Some(StreamTarget {
            name: "bdm-bdtest-hkd_1".to_owned(),
            size: app.pane_size(),
            scrollback: 0,
            live: true,
            attached: false,
            focused: false,
        })
    );
    let cmds = press(&mut app, 'j');
    assert_eq!(selected(&app), "bdtest-hkd.3");
    assert_eq!(
        app.right_view(),
        PanelView::Details,
        "no session shows Details"
    );
    assert_eq!(stream_target(&cmds), Some(None));
    assert!(cmds.contains(&Cmd::LoadDetail(BeadId::from("bdtest-hkd.3"))));
    press(&mut app, 'k');
    let cmds = update(&mut app, key(KeyCode::Tab));
    assert_eq!(app.view, PanelView::Details);
    assert_eq!(app.right_view(), PanelView::Details);
    assert_eq!(stream_target(&cmds), Some(None));
    assert!(cmds.contains(&Cmd::LoadDetail(BeadId::from("bdtest-hkd.1"))));
    let cmds = press(&mut app, 'k');
    assert_eq!(selected(&app), "bdtest-hkd.2");
    assert_eq!(
        app.right_view(),
        PanelView::Details,
        "the last selected view stays"
    );
    assert!(cmds.contains(&Cmd::LoadDetail(BeadId::from("bdtest-hkd.2"))));
    let cmds = update(&mut app, key(KeyCode::Tab));
    assert_eq!(app.right_view(), PanelView::Agent);
    let target = stream_target(&cmds).flatten();
    assert_eq!(target.map(|t| t.name), Some("bdm-bdtest-hkd_2".to_owned()));

    select(&mut app, "bdtest-k2m");
    update(&mut app, key(KeyCode::Tab));
    assert_eq!(
        app.view,
        PanelView::Agent,
        "tab without a session changes nothing"
    );
    assert_eq!(
        flash_text(&app),
        "No agent on bdtest-k2m. Press t to start one."
    );
}

#[test]
fn next_and_previous_waiting_agent() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-q7d");
    press(&mut app, 'n');
    assert_eq!(selected(&app), "bdtest-hkd.1");
    press(&mut app, 'N');
    assert_eq!(
        selected(&app),
        "bdtest-hkd.1",
        "one waiting agent wraps to itself"
    );

    let mut list = sessions().as_ref().clone();
    list.push(session("bdtest-k2m.1", AgentStatus::Waiting));
    update(&mut app, Msg::Sessions(Arc::new(list)));
    press(&mut app, 'n');
    assert_eq!(selected(&app), "bdtest-k2m.1");
    press(&mut app, 'n');
    assert_eq!(selected(&app), "bdtest-hkd.1");
    press(&mut app, 'N');
    assert_eq!(selected(&app), "bdtest-k2m.1");

    // A collapsed parent opens for the jump.
    select(&mut app, "bdtest-k2m");
    press(&mut app, 'h');
    select(&mut app, "bdtest-hkd");
    press(&mut app, 'h');
    press(&mut app, 'n');
    assert_eq!(selected(&app), "bdtest-hkd.1");

    update(&mut app, Msg::Sessions(sessions_without_waiting()));
    press(&mut app, 'n');
    assert_eq!(flash_text(&app), "No agent waits for input.");
}

#[test]
fn a_finished_agent_with_a_stage_starts_one_promotion_when_the_setting_is_on() {
    let list = |status, to: &str| {
        let mut view = session("bdtest-hkd.2", status);
        view.session.promotion = Some(SessionPromotion {
            base: "develop".to_owned(),
            to: to.to_owned(),
            route: Vec::new(),
        });
        Msg::Sessions(Arc::new(vec![view]))
    };
    let promotes = |app: &mut App, msg| {
        let cmds = update(app, msg);
        cmds.iter().filter(|c| matches!(c, Cmd::Promote(_))).count()
    };
    let running = || list(AgentStatus::Running, "main");
    let idle = || list(AgentStatus::Idle, "main");
    let mut off = App::new(testutil::init(120, 30));
    update(&mut off, running());
    assert_eq!(promotes(&mut off, idle()), 0);

    let mut init = testutil::init(120, 30);
    init.project.promote.on_finish = true;
    let mut app = App::new(init);
    assert_eq!(promotes(&mut app, idle()), 0, "it was idle at the start");
    assert_eq!(promotes(&mut app, running()), 0);
    assert_eq!(promotes(&mut app, idle()), 1);
    assert_eq!(promotes(&mut app, idle()), 0);
    // The first promotion did not end.
    update(&mut app, running());
    assert_eq!(promotes(&mut app, idle()), 0);
    let name = session("bdtest-hkd.2", AgentStatus::Idle).session.name;
    let done = |result| Msg::PromotionDone {
        name: name.clone(),
        result,
    };
    update(&mut app, done(Some(Err("held".to_owned()))));
    assert_eq!(flash_text(&app), "held");
    update(&mut app, running());
    assert_eq!(promotes(&mut app, idle()), 1);
    update(&mut app, done(None));
    update(&mut app, list(AgentStatus::Running, "none"));
    assert_eq!(promotes(&mut app, list(AgentStatus::Idle, "none")), 0);
}

fn sessions_without_waiting() -> Arc<Vec<SessionView>> {
    Arc::new(vec![session("bdtest-hkd.2", AgentStatus::Running)])
}

#[test]
fn bell_rings_when_an_agent_starts_to_wait() {
    let mut app = App::new(testutil::init(120, 30));
    update(&mut app, Msg::BeadsLoaded(Ok(beads())));
    let cmds = update(&mut app, Msg::Sessions(sessions()));
    assert!(!cmds.contains(&Cmd::Bell), "no bell for the first list");
    let cmds = update(&mut app, Msg::Sessions(sessions()));
    assert!(!cmds.contains(&Cmd::Bell), "no bell without a change");
    update(&mut app, Msg::Sessions(sessions_without_waiting()));
    let cmds = update(&mut app, Msg::Sessions(sessions()));
    assert!(cmds.contains(&Cmd::Bell));
    assert!(flash_text(&app).starts_with("bdtest-hkd.1 waits for input"));

    let mut init = testutil::init(120, 30);
    init.ui.bell_on_waiting = false;
    let mut quiet = App::new(init);
    update(&mut quiet, Msg::Sessions(sessions_without_waiting()));
    let cmds = update(&mut quiet, Msg::Sessions(sessions()));
    assert!(!cmds.contains(&Cmd::Bell));
}

#[test]
fn failed_reload_keeps_the_last_good_snapshot() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.2");
    let error = BeadsError::Locked {
        command: "list --all --limit 0 --json".to_owned(),
        message: "database is locked".to_owned(),
    };
    update(&mut app, Msg::BeadsLoaded(Err(error.clone())));
    assert_eq!(ids(&app).len(), 7);
    assert_eq!(selected(&app), "bdtest-hkd.2");
    assert!(app.beads_error.is_some());
    assert_eq!(app.flash.as_ref().map(|f| f.level), Some(Level::Error));
    assert!(flash_text(&app).contains("database is locked"));

    let mut changed = beads();
    changed.retain(|b| b.id.as_str() != "bdtest-hkd.2");
    update(&mut app, Msg::BeadsLoaded(Ok(changed)));
    assert!(app.beads_error.is_none());
    assert_eq!(ids(&app).len(), 6);
    assert_eq!(
        selected(&app),
        "bdtest-hkd.1",
        "a removed bead selects the row at its index"
    );

    let mut first = App::new(testutil::init(120, 30));
    update(&mut first, Msg::BeadsLoaded(Err(error)));
    assert!(first.tree.is_none());
    assert!(first.beads_error.is_some());
}

#[test]
fn changed_beads_replace_only_their_rows() {
    let changes = || {
        let mut login = beads()
            .into_iter()
            .find(|b| b.id.as_str() == "bdtest-hkd.1")
            .expect("the test bead exists");
        login.title = "Login page".to_owned();
        BeadChanges {
            ids: vec![BeadId::from("bdtest-hkd.1"), BeadId::from("bdtest-k2m.1")],
            beads: vec![login],
        }
    };
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.2");
    update(&mut app, Msg::BeadsChanged(changes()));
    assert_eq!(ids(&app).len(), 6, "an id without a bead is deleted");
    assert_eq!(selected(&app), "bdtest-hkd.2");
    let tree = app.tree.as_ref().expect("the tree is loaded");
    assert!(tree.beads().any(|b| b.title == "Login page"));
    assert_eq!(tree.beads().count(), 7);

    let mut first = App::new(testutil::init(120, 30));
    update(&mut first, Msg::BeadsChanged(changes()));
    assert!(first.tree.is_none(), "a change needs a full snapshot first");
}

#[tokio::test]
async fn detail_cache_uses_the_snapshot_key() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-k2m");
    let client = FakeBeadsClient::with_beads(beads());
    update(&mut app, testutil::detail(&client, "bdtest-k2m").await);
    let entry = app.details.get(&BeadId::from("bdtest-k2m"));
    assert!(entry.is_some_and(|e| !e.loading && matches!(e.data, Some(Ok(_)))));

    press(&mut app, 'j');
    let cmds = press(&mut app, 'k');
    assert!(
        !cmds.iter().any(|c| matches!(c, Cmd::LoadDetail(_))),
        "a fresh detail is cached"
    );

    let mut changed = beads();
    for b in &mut changed {
        if b.id.as_str() == "bdtest-k2m" {
            b.updated_at += TimeDelta::minutes(1);
        }
    }
    let cmds = update(&mut app, Msg::BeadsLoaded(Ok(changed)));
    assert_eq!(cmds, [Cmd::LoadDetail(BeadId::from("bdtest-k2m"))]);
    let cmds = press(&mut app, 'R');
    assert!(cmds.contains(&Cmd::ReloadBeads));
    assert!(cmds.contains(&Cmd::LoadDetail(BeadId::from("bdtest-k2m"))));
}

#[test]
fn skipped_detail_loads_are_requested_again() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-k2m");
    press(&mut app, 'j');
    // The debounce of the loader drops the request of `bdtest-k2m`.
    let cmds = press(&mut app, 'k');
    assert!(cmds.contains(&Cmd::LoadDetail(BeadId::from("bdtest-k2m"))));
}

#[test]
fn agent_keys_without_tmux_show_the_reason() {
    let mut init = testutil::init(120, 30);
    init.tmux = Err("tmux is not installed. Install tmux 3.2 or later.".to_owned());
    let mut app = App::new(init);
    update(&mut app, Msg::BeadsLoaded(Ok(beads())));
    select(&mut app, "bdtest-k2m.1");
    for c in ['t', 'w', 'x', 'r'] {
        app.flash = None;
        assert!(press(&mut app, c).is_empty(), "key {c}");
        assert_eq!(app.flash.as_ref().map(|f| f.level), Some(Level::Error));
        assert!(flash_text(&app).starts_with("tmux is not installed"));
    }
    app.flash = None;
    assert!(update(&mut app, key(KeyCode::Enter)).is_empty());
    assert!(flash_text(&app).starts_with("tmux is not installed"));
    assert!(app.overlay.is_none());
}

fn focused(cmds: &[Cmd]) -> Option<bool> {
    stream_target(cmds).flatten().map(|t| t.focused)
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

fn text_input(s: &str) -> AgentInput {
    AgentInput::Text(s.to_owned())
}

fn key_input(s: &str) -> AgentInput {
    AgentInput::Key(s.to_owned())
}

#[test]
fn enter_focuses_a_live_agent_and_f_attaches() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.1");
    update(&mut app, key(KeyCode::Tab));
    assert_eq!(app.right_view(), PanelView::Details);
    let cmds = update(&mut app, key(KeyCode::Enter));
    assert_eq!(
        app.focus,
        Some(Focus {
            bead: BeadId::from("bdtest-hkd.1"),
            name: "bdm-bdtest-hkd_1".to_owned(),
        })
    );
    assert_eq!(
        app.right_view(),
        PanelView::Agent,
        "the focus shows the agent"
    );
    assert_eq!(focused(&cmds), Some(true), "the stream captures faster");
    assert!(!cmds.iter().any(|c| matches!(c, Cmd::Attach(_))));

    let cmds = update(&mut app, ctrl('q'));
    assert_eq!(app.focus, None);
    assert_eq!(focused(&cmds), Some(false));
    assert!(inputs(&cmds).is_empty(), "the exit key stays in bdm");

    let cmds = press(&mut app, 'f');
    assert_eq!(cmds, [Cmd::Attach("bdm-bdtest-hkd_1".to_owned())]);
    assert_eq!(app.focus, None);

    select(&mut app, "bdtest-hkd");
    update(&mut app, key(KeyCode::Enter));
    assert_eq!(
        ids(&app).len(),
        4,
        "enter on a parent without an agent collapses it"
    );
    assert_eq!(app.focus, None);
    select(&mut app, "bdtest-q7d");
    assert!(update(&mut app, key(KeyCode::Enter)).is_empty());
    assert_eq!(
        flash_text(&app),
        "No agent on bdtest-q7d. Press t to start one."
    );
    assert!(press(&mut app, 'f').is_empty());
}

#[test]
fn focused_keys_and_pastes_go_to_the_agent_in_order() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.1");
    update(&mut app, key(KeyCode::Enter));
    app.agent_scroll = 5;
    let mut cmds = Vec::new();
    for msg in [
        key(KeyCode::Char('h')),
        key(KeyCode::Char('i')),
        key(KeyCode::Backspace),
        key(KeyCode::Enter),
        key(KeyCode::BackTab),
        key(KeyCode::Esc),
        ctrl('c'),
        key(KeyCode::Char('q')),
        key(KeyCode::Char('j')),
        key(KeyCode::Tab),
        key(KeyCode::Char('?')),
        Msg::Paste("two\nlines".to_owned()),
    ] {
        cmds.extend(update(&mut app, msg));
    }
    assert_eq!(
        inputs(&cmds),
        [
            text_input("h"),
            text_input("i"),
            key_input("BSpace"),
            key_input("Enter"),
            key_input("BTab"),
            key_input("Escape"),
            key_input("C-c"),
            text_input("q"),
            text_input("j"),
            key_input("Tab"),
            text_input("?"),
            AgentInput::Paste("two\nlines".to_owned()),
        ]
    );
    assert!(!cmds.contains(&Cmd::Quit), "q and ^c reach the agent");
    assert_eq!(app.agent_scroll, 0, "input snaps to the live end");
    assert_eq!(
        selected(&app),
        "bdtest-hkd.1",
        "j does not move the selection"
    );
    assert_eq!(
        app.right_view(),
        PanelView::Agent,
        "tab does not change the view"
    );
    assert!(app.overlay.is_none(), "? does not open the help");
    assert!(app.focus.is_some());
}

#[test]
fn focus_ends_when_the_agent_exits_or_goes_away() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.1");
    update(&mut app, key(KeyCode::Enter));
    let list = vec![
        session("bdtest-hkd.2", AgentStatus::Running),
        session("bdtest-hkd.1", AgentStatus::Exited { code: Some(0) }),
    ];
    let cmds = update(&mut app, Msg::Sessions(Arc::new(list)));
    assert_eq!(app.focus, None);
    assert_eq!(
        flash_text(&app),
        "The agent on bdtest-hkd.1 exited. The keys go to bdm again."
    );
    assert_eq!(
        stream_target(&cmds).flatten().map(|t| t.focused),
        Some(false)
    );
    assert_eq!(selected(&app), "bdtest-hkd.1");

    select(&mut app, "bdtest-hkd.2");
    update(&mut app, key(KeyCode::Enter));
    assert!(app.focus.is_some());
    update(&mut app, Msg::Sessions(Arc::new(Vec::new())));
    assert_eq!(app.focus, None);
    assert_eq!(
        flash_text(&app),
        "The session bdm-bdtest-hkd_2 is gone. The keys go to bdm again."
    );

    // A reload that removes the bead moves the selection.
    update(&mut app, Msg::Sessions(sessions()));
    select(&mut app, "bdtest-hkd.2");
    update(&mut app, key(KeyCode::Enter));
    let without: Vec<_> = beads()
        .into_iter()
        .filter(|b| b.id.as_str() != "bdtest-hkd.2")
        .collect();
    update(&mut app, Msg::BeadsLoaded(Ok(without)));
    assert_eq!(app.focus, None);
    assert_eq!(
        flash_text(&app),
        "bdtest-hkd.2 is not in the tree. The keys go to bdm again."
    );
}

#[test]
fn focus_shows_errors_without_a_dialog() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.1");
    update(&mut app, key(KeyCode::Enter));
    update(
        &mut app,
        Msg::AgentFailed {
            bead: BeadId::from("bdtest-k2m"),
            error: "no claude".to_owned(),
        },
    );
    assert!(app.overlay.is_none());
    assert_eq!(
        flash_text(&app),
        "Cannot start an agent on bdtest-k2m: no claude"
    );
    update(
        &mut app,
        Msg::InputFailed {
            name: "bdm-bdtest-hkd_1".to_owned(),
            error: "no pane".to_owned(),
        },
    );
    assert_eq!(
        flash_text(&app),
        "Cannot send the keys to bdm-bdtest-hkd_1: no pane"
    );
    assert!(app.focus.is_some());
}

#[test]
fn focus_in_the_narrow_layout_shows_the_agent_panel() {
    let mut app = loaded(80, 24);
    select(&mut app, "bdtest-hkd.1");
    assert_eq!(app.panel, Panel::Tree);
    let cmds = update(&mut app, key(KeyCode::Enter));
    assert_eq!(app.panel, Panel::Right);
    assert_eq!(focused(&cmds), Some(true));
    update(&mut app, ctrl('q'));
    assert_eq!(app.focus, None);
    assert_eq!(app.panel, Panel::Right, "the agent stays on the screen");
}

#[test]
fn exit_key_comes_from_the_config() {
    let mut init = testutil::init(120, 30);
    init.ui.focus_exit_key = "alt-g".to_owned();
    let mut app = App::new(init);
    update(&mut app, Msg::BeadsLoaded(Ok(beads())));
    update(&mut app, Msg::Sessions(sessions()));
    select(&mut app, "bdtest-hkd.1");
    update(&mut app, key(KeyCode::Enter));
    let cmds = update(&mut app, ctrl('q'));
    assert_eq!(inputs(&cmds), [key_input("C-q")]);
    assert!(app.focus.is_some());
    let alt_g = Msg::Key(crossterm::event::KeyEvent::new(
        KeyCode::Char('g'),
        crossterm::event::KeyModifiers::ALT,
    ));
    update(&mut app, alt_g);
    assert_eq!(app.focus, None);

    let mut init = testutil::init(120, 30);
    init.ui.focus_exit_key = "q".to_owned();
    let app = App::new(init);
    assert_eq!(app.exit_key, HotKey::EXIT);
    assert!(flash_text(&app).starts_with("ui.focus_exit_key: \"q\" has no Ctrl or Alt"));
    assert!(flash_text(&app).ends_with("bdm uses Ctrl-q."));
}

#[test]
fn frames_keep_the_cursor() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.1");
    update(&mut app, key(KeyCode::Enter));
    let cursor = PaneCursor {
        x: 4,
        y: 2,
        visible: true,
        style: None,
    };
    update(
        &mut app,
        Msg::PaneFrame {
            name: "bdm-bdtest-hkd_1".to_owned(),
            scrollback: 0,
            text: Text::raw("> hi"),
            cursor: Some(cursor),
            alternate: false,
            history: None,
            mouse: false,
        },
    );
    assert_eq!(app.frames["bdm-bdtest-hkd_1"].cursor, Some(cursor));
}

#[test]
fn resume_an_exited_agent() {
    let mut app = loaded(120, 30);
    let list = vec![session("bdtest-q7d", AgentStatus::Exited { code: Some(1) })];
    update(&mut app, Msg::Sessions(Arc::new(list)));
    select(&mut app, "bdtest-q7d");
    assert!(update(&mut app, key(KeyCode::Enter)).is_empty());
    assert_eq!(
        flash_text(&app),
        "The agent on bdtest-q7d exited. Press r to resume it."
    );
    let cmds = press(&mut app, 'r');
    let size = app.pane_size();
    assert!(cmds.contains(&Cmd::ResumeAgent {
        name: "bdm-bdtest-q7d".to_owned(),
        size,
    }));
    let live = app.stream.as_ref().map(|t| t.live);
    assert_eq!(live, Some(false), "an exited pane is captured once");
}

#[test]
fn scrolling_the_agent_view_changes_the_capture() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.2");
    let lines = u32::try_from(WHEEL_LINES).unwrap_or(0);
    let half = u32::try_from(app.page() / 2).unwrap_or(0);
    let cmds = update(&mut app, key(KeyCode::PageUp));
    let target = stream_target(&cmds).flatten();
    assert_eq!(target.map(|t| t.scrollback), Some(lines), "a few lines");
    update(&mut app, ctrl('u'));
    assert_eq!(app.agent_scroll, lines + half, "a half page");
    update(&mut app, ctrl('d'));
    update(&mut app, key(KeyCode::PageDown));
    assert_eq!(app.agent_scroll, 0);
    update(&mut app, key(KeyCode::PageUp));
    let cmds = update(&mut app, key(KeyCode::Esc));
    assert_eq!(app.agent_scroll, 0, "esc goes back to the live end");
    assert_eq!(
        stream_target(&cmds).flatten().map(|t| t.scrollback),
        Some(0)
    );
}

/// A frame of the agent on `bdtest-hkd.1` in the alternate screen.
fn alternate_frame(scrollback: u32) -> Msg {
    Msg::PaneFrame {
        name: "bdm-bdtest-hkd_1".to_owned(),
        scrollback,
        text: Text::raw("> hi"),
        cursor: None,
        alternate: true,
        history: None,
        mouse: false,
    }
}

/// A frame of the agent on `bdtest-hkd.1` in the alternate screen, with
/// the mouse in the SGR encoding, as Claude Code in the fullscreen mode.
fn mouse_frame() -> Msg {
    Msg::PaneFrame {
        name: "bdm-bdtest-hkd_1".to_owned(),
        scrollback: 0,
        text: Text::raw("> hi"),
        cursor: None,
        alternate: true,
        history: None,
        mouse: true,
    }
}

#[test]
fn scroll_keys_send_wheel_events_to_an_agent_that_reads_the_mouse() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.1");
    update(&mut app, mouse_frame());
    let mut cmds = Vec::new();
    for msg in [
        key(KeyCode::PageUp),
        key(KeyCode::PageDown),
        ctrl('u'),
        ctrl('d'),
    ] {
        cmds.extend(update(&mut app, msg));
    }
    assert_eq!(
        inputs(&cmds),
        [
            input::wheel(true, 0, 0),
            input::wheel(false, 0, 0),
            key_input("PPage"),
            key_input("NPage"),
        ]
    );
    assert_eq!(app.agent_scroll, 0, "the pane has no history");
    assert!(app.pane_scrolled.contains("bdm-bdtest-hkd_1"));
    let cmds = update(&mut app, key(KeyCode::Esc));
    assert_eq!(inputs(&cmds), [key_input("C-End")]);
    assert!(app.pane_scrolled.is_empty());
}

#[test]
fn row_keys_in_a_narrow_agent_panel_send_wheel_events() {
    let mut app = loaded(80, 30);
    select(&mut app, "bdtest-hkd.1");
    update(&mut app, key(KeyCode::Tab));
    update(&mut app, mouse_frame());
    let cmds = [press(&mut app, 'k'), press(&mut app, 'J')].concat();
    let down = input::wheel(false, 0, 0);
    // `J` scrolls 13 lines: one wheel event for each 3 lines.
    assert_eq!(
        inputs(&cmds),
        [
            input::wheel(true, 0, 0),
            down.clone(),
            down.clone(),
            down.clone(),
            down,
        ]
    );
    assert_eq!(selected(&app), "bdtest-hkd.1");
}

#[test]
fn scroll_keys_go_to_an_agent_in_the_alternate_screen() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.1");
    update(&mut app, alternate_frame(0));
    let mut cmds = Vec::new();
    for msg in [
        key(KeyCode::PageUp),
        ctrl('u'),
        ctrl('d'),
        key(KeyCode::PageDown),
    ] {
        cmds.extend(update(&mut app, msg));
    }
    assert_eq!(
        inputs(&cmds),
        [
            key_input("PPage"),
            key_input("PPage"),
            key_input("NPage"),
            key_input("NPage"),
        ]
    );
    assert_eq!(app.agent_scroll, 0, "the pane has no history");
    assert!(app.pane_scrolled.contains("bdm-bdtest-hkd_1"));
    let cmds = update(&mut app, key(KeyCode::Esc));
    assert_eq!(inputs(&cmds), [key_input("C-End")]);
    assert!(app.pane_scrolled.is_empty());
    let cmds = update(&mut app, key(KeyCode::Esc));
    assert!(inputs(&cmds).is_empty(), "the second esc sends nothing");
}

#[test]
fn scroll_keys_in_a_narrow_agent_panel_go_to_the_alternate_screen() {
    let mut app = loaded(80, 30);
    select(&mut app, "bdtest-hkd.1");
    update(&mut app, key(KeyCode::Tab));
    assert_eq!(app.panel, Panel::Right);
    update(&mut app, alternate_frame(0));
    let cmds = [press(&mut app, 'k'), press(&mut app, 'j')].concat();
    assert_eq!(inputs(&cmds), [key_input("PPage"), key_input("NPage")]);
    assert_eq!(selected(&app), "bdtest-hkd.1");
    let cmds = update(&mut app, key(KeyCode::Esc));
    assert_eq!(inputs(&cmds), [key_input("C-End")]);
    assert_eq!(
        app.panel,
        Panel::Right,
        "the first esc goes to the live end"
    );
    update(&mut app, key(KeyCode::Esc));
    assert_eq!(app.panel, Panel::Tree);
    let cmds = update(&mut app, key(KeyCode::PageUp));
    assert!(inputs(&cmds).is_empty(), "the agent panel is not visible");
    assert_eq!(app.agent_scroll, 0);
}

#[test]
fn an_alternate_screen_frame_ends_the_history_scroll() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.1");
    update(&mut app, key(KeyCode::PageUp));
    let scrollback = app.agent_scroll;
    assert!(scrollback > 0, "without a frame, bdm scrolls the history");
    let cmds = update(&mut app, alternate_frame(scrollback));
    assert_eq!(app.agent_scroll, 0);
    assert_eq!(
        stream_target(&cmds).flatten().map(|t| t.scrollback),
        Some(0)
    );
}

#[test]
fn the_live_focus_sends_a_scrolled_pane_to_the_live_end() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.1");
    update(&mut app, alternate_frame(0));
    update(&mut app, key(KeyCode::PageUp));
    let cmds = update(&mut app, key(KeyCode::Enter));
    assert_eq!(inputs(&cmds), [key_input("C-End")]);
    assert!(app.focus.is_some());
    assert!(app.pane_scrolled.is_empty());
}

#[test]
fn an_exited_agent_forgets_the_scrolled_pane() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.1");
    update(&mut app, alternate_frame(0));
    update(&mut app, key(KeyCode::PageUp));
    let list = vec![
        session("bdtest-hkd.2", AgentStatus::Running),
        session("bdtest-hkd.1", AgentStatus::Exited { code: Some(0) }),
    ];
    update(&mut app, Msg::Sessions(Arc::new(list)));
    assert!(app.pane_scrolled.is_empty());
    let cmds = update(&mut app, key(KeyCode::PageUp));
    assert!(inputs(&cmds).is_empty(), "an exited pane gets no keys");
    assert!(app.agent_scroll > 0, "bdm scrolls the last capture");
}

#[test]
fn frames_for_an_old_target_are_dropped() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.2");
    let frame = |scrollback| Msg::PaneFrame {
        name: "bdm-bdtest-hkd_2".to_owned(),
        scrollback,
        text: Text::raw("hello"),
        cursor: None,
        alternate: false,
        history: None,
        mouse: false,
    };
    update(&mut app, frame(7));
    assert!(app.frames.is_empty());
    update(&mut app, frame(0));
    assert!(app.frames.contains_key("bdm-bdtest-hkd_2"));
    update(
        &mut app,
        Msg::PaneError {
            name: "bdm-bdtest-hkd_2".to_owned(),
            error: "no pane".to_owned(),
        },
    );
    assert!(app.pane_errors.contains_key("bdm-bdtest-hkd_2"));
    update(&mut app, frame(0));
    assert!(app.pane_errors.is_empty());
}

#[test]
fn details_scroll_stops_at_the_end() {
    let mut app = loaded(120, 12);
    select(&mut app, "bdtest-hkd.2");
    update(&mut app, key(KeyCode::Tab));
    let max = app.detail_max_scroll();
    assert!(max > 3);
    update(&mut app, key(KeyCode::PageDown));
    assert_eq!(app.detail_scroll, 3, "a few lines");
    update(&mut app, ctrl('d'));
    assert_eq!(
        app.detail_scroll,
        max.min(3 + app.page().unsigned_abs() / 2)
    );
    for _ in 0..20 {
        update(&mut app, key(KeyCode::PageDown));
    }
    assert_eq!(app.detail_scroll, max);
    press(&mut app, 'j');
    assert_eq!(app.detail_scroll, 0, "a new selection scrolls to the top");
}

#[test]
fn narrow_layout_shows_one_panel() {
    let mut app = loaded(80, 24);
    assert!(app.is_narrow());
    select(&mut app, "bdtest-hkd.2");
    let cmds = press(&mut app, 'j');
    assert_eq!(stream_target(&cmds), None, "the right panel is hidden");
    press(&mut app, 'k');
    let cmds = update(&mut app, key(KeyCode::Tab));
    assert_eq!(app.panel, Panel::Right);
    assert!(stream_target(&cmds).flatten().is_some());
    update(&mut app, key(KeyCode::Tab));
    assert_eq!(app.panel, Panel::Right);
    assert_eq!(app.right_view(), PanelView::Details);
    press(&mut app, 'j');
    assert_eq!(selected(&app), "bdtest-hkd.2", "j scrolls the right panel");
    update(&mut app, key(KeyCode::Tab));
    assert_eq!(app.panel, Panel::Tree);
    update(&mut app, key(KeyCode::Tab));
    update(&mut app, key(KeyCode::Esc));
    assert_eq!(app.panel, Panel::Tree, "esc goes back to the tree");

    update(&mut app, Msg::Resize(140, 40));
    assert!(!app.is_narrow());
    assert!(app.right_visible());
}

#[test]
fn quit_keys_and_help() {
    let mut app = loaded(120, 30);
    assert!(press(&mut app, 'q').is_empty(), "q asks first");
    assert!(matches!(app.overlay, Some(Overlay::ConfirmQuit)));
    assert!(press(&mut app, 'j').is_empty(), "other keys do nothing");
    assert!(matches!(app.overlay, Some(Overlay::ConfirmQuit)));
    for cancel in [
        key(KeyCode::Char('n')),
        key(KeyCode::Esc),
        key(KeyCode::Char('q')),
    ] {
        assert!(update(&mut app, cancel).is_empty());
        assert!(app.overlay.is_none());
        press(&mut app, 'q');
    }
    assert_eq!(press(&mut app, 'y'), [Cmd::Quit]);
    assert!(app.overlay.is_none());
    press(&mut app, 'q');
    assert_eq!(update(&mut app, key(KeyCode::Enter)), [Cmd::Quit]);
    assert_eq!(
        update(&mut app, ctrl('c')),
        [Cmd::Quit],
        "ctrl-c does not ask"
    );
    press(&mut app, '?');
    assert!(matches!(app.overlay, Some(Overlay::Help { scroll: 0, .. })));
    assert!(press(&mut app, 'q').is_empty(), "q goes to the search");
    assert_eq!(help_query(&app), "q");
    update(&mut app, key(KeyCode::Esc));
    assert!(app.overlay.is_none());
    press(&mut app, '/');
    assert_eq!(
        update(&mut app, ctrl('c')),
        [Cmd::Quit],
        "ctrl-c quits from an input"
    );
}

#[test]
fn messages_expire_and_warnings_queue() {
    let mut init = testutil::init(120, 30);
    init.warnings = vec!["first warning".to_owned(), "second warning".to_owned()];
    let mut app = App::new(init);
    assert_eq!(flash_text(&app), "first warning");
    app.take_dirty();
    update(&mut app, Msg::Tick(clock() + TimeDelta::seconds(1)));
    assert!(!app.take_dirty(), "a tick without a change does not draw");
    update(&mut app, Msg::Tick(clock() + TimeDelta::seconds(7)));
    assert!(app.take_dirty());
    assert_eq!(flash_text(&app), "second warning");
    update(&mut app, Msg::Tick(clock() + TimeDelta::seconds(14)));
    assert!(app.flash.is_none());

    update(&mut app, Msg::ActionFailed("Cannot stop x".to_owned()));
    assert_eq!(app.flash.as_ref().map(|f| f.level), Some(Level::Error));
    update(&mut app, Msg::ActionDone("Stopped x.".to_owned()));
    assert_eq!(app.flash.as_ref().map(|f| f.level), Some(Level::Info));
}

#[test]
fn a_tick_draws_when_an_age_in_the_tree_changes() {
    let mut app = loaded(110, 20);
    // A bead without an agent: the Agent view shows no session age.
    select(&mut app, "bdtest-hkd.3");
    assert_eq!(app.age_label(), None);
    app.take_dirty();
    // The bead record of bdtest-hkd.2 changed at the clock time: `<1m`.
    update(&mut app, Msg::Tick(clock() + TimeDelta::seconds(30)));
    assert!(!app.take_dirty(), "no age changed");
    update(&mut app, Msg::Tick(clock() + TimeDelta::seconds(60)));
    assert!(app.take_dirty(), "`<1m` changed to `1m`");
}

fn bead_cmds(cmds: &[Cmd]) -> Vec<BeadAction> {
    cmds.iter()
        .filter_map(|c| match c {
            Cmd::Bead(action) => Some(action.clone()),
            _ => None,
        })
        .collect()
}

fn id(s: &str) -> BeadId {
    BeadId::from(s)
}

/// The copy command of `text` with the label `label`: a path or bead ids.
fn copy(text: &str, label: &str) -> Cmd {
    let feature = if text.starts_with('/') {
        Feature::SessionCopyPath
    } else {
        Feature::BeadCopyId
    };
    Cmd::Copy {
        text: text.to_owned(),
        label: label.to_owned(),
        feature,
    }
}

#[test]
fn y_copies_the_id_of_the_selected_bead() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.1");
    let cmds = press(&mut app, 'y');
    assert_eq!(cmds, [copy("bdtest-hkd.1", "bdtest-hkd.1")]);
    // A row of the project section has no bead.
    press(&mut app, 'g');
    assert!(press(&mut app, 'y').is_empty());
}

#[test]
fn shift_y_copies_the_directory_of_the_selected_row() {
    use std::os::unix::ffi::OsStrExt as _;

    let tree = "/home/test/demo/.bdm/worktrees/bdm-bdtest-hkd_2";
    let mut app = loaded(120, 30);
    let mut view = session("bdtest-hkd.2", AgentStatus::Running);
    view.session.workdir = PathBuf::from(tree);
    update(&mut app, Msg::Sessions(Arc::new(vec![view.clone()])));
    update(&mut app, Msg::Terminals(testutil::terminals()));

    // The directory of the agent session.
    select(&mut app, "bdtest-hkd.2");
    let cmds = press(&mut app, 'Y');
    assert_eq!(cmds, [copy(tree, "~/demo/.bdm/worktrees/bdm-bdtest-hkd_2")]);
    // The session row of the agent: the directory of the session.
    press(&mut app, 'j');
    assert!(app.selected_session_row().is_some());
    let cmds = press(&mut app, 'Y');
    assert_eq!(cmds, [copy(tree, "~/demo/.bdm/worktrees/bdm-bdtest-hkd_2")]);
    // The directory of the terminal row.
    press(&mut app, 'j');
    assert!(app.selected_terminal().is_some());
    let dir = "/work/demo/.bdm/worktrees/bdm-bdtest-hkd_2";
    assert_eq!(press(&mut app, 'Y'), [copy(dir, dir)]);
    // A bead without an agent session, and the title row of the project
    // section: the project root.
    select(&mut app, "bdtest-hkd.1");
    assert_eq!(press(&mut app, 'Y'), [copy("/home/test/demo", "~/demo")]);
    press(&mut app, 'g');
    assert!(app.title_selected());
    assert_eq!(press(&mut app, 'Y'), [copy("/home/test/demo", "~/demo")]);

    // A path that is not UTF-8 gives a message and no copy.
    view.session.workdir = PathBuf::from(std::ffi::OsStr::from_bytes(b"/work/\xff"));
    update(&mut app, Msg::Sessions(Arc::new(vec![view])));
    select(&mut app, "bdtest-hkd.2");
    assert!(press(&mut app, 'Y').is_empty());
    assert_eq!(
        flash_text(&app),
        "Cannot copy /work/\u{fffd}: the path is not valid UTF-8."
    );
}

#[test]
fn claim_reloads_after_a_success_and_shows_a_failure() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.1");
    let cmds = press(&mut app, 'c');
    assert_eq!(
        bead_cmds(&cmds),
        [BeadAction::Claim(id("bdtest-hkd.1").into())]
    );
    assert_eq!(flash_text(&app), "Claiming bdtest-hkd.1…");

    let done = Msg::BeadActionDone(BeadAction::Claim(id("bdtest-hkd.1").into()), Ok(()));
    let cmds = update(&mut app, done);
    assert!(cmds.contains(&Cmd::ReloadBeads));
    assert_eq!(flash_text(&app), "You claimed bdtest-hkd.1.");

    let failed = Msg::BeadActionDone(
        BeadAction::Claim(id("bdtest-hkd.1").into()),
        Err("bd: database is locked".to_owned()),
    );
    let cmds = update(&mut app, failed);
    assert!(!cmds.contains(&Cmd::ReloadBeads));
    assert!(matches!(
        &app.overlay,
        Some(Overlay::Error { title, body })
            if title == "Cannot claim bdtest-hkd.1" && body == "bd: database is locked"
    ));
}

#[test]
fn status_menu_sets_a_status() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.1");
    assert!(press(&mut app, 'm').is_empty());
    assert!(matches!(
        app.overlay,
        Some(Overlay::StatusMenu { index: 0, .. })
    ));
    let cmds = update(&mut app, key(KeyCode::Enter));
    assert!(
        bead_cmds(&cmds).is_empty(),
        "the current status changes nothing"
    );
    assert_eq!(flash_text(&app), "bdtest-hkd.1 is open already.");
    assert!(app.overlay.is_none());

    press(&mut app, 'm');
    press(&mut app, 'j');
    update(&mut app, key(KeyCode::Down));
    press(&mut app, 'k');
    assert!(matches!(
        app.overlay,
        Some(Overlay::StatusMenu { index: 1, .. })
    ));
    let cmds = update(&mut app, key(KeyCode::Enter));
    assert_eq!(
        bead_cmds(&cmds),
        [BeadAction::SetStatus(
            id("bdtest-hkd.1").into(),
            BeadStatus::InProgress
        )]
    );
    assert_eq!(
        flash_text(&app),
        "Changing the status of bdtest-hkd.1 to in progress…"
    );

    press(&mut app, 'm');
    let cmds = press(&mut app, 'd');
    assert_eq!(
        bead_cmds(&cmds),
        [BeadAction::SetStatus(
            id("bdtest-hkd.1").into(),
            BeadStatus::Deferred
        )]
    );
    let done = BeadAction::SetStatus(id("bdtest-hkd.1").into(), BeadStatus::Deferred);
    update(&mut app, Msg::BeadActionDone(done, Ok(())));
    assert_eq!(
        flash_text(&app),
        "The status of bdtest-hkd.1 is now deferred."
    );

    press(&mut app, 'm');
    assert!(press(&mut app, 'x').is_empty(), "other keys do nothing");
    assert!(app.overlay.is_some());
    update(&mut app, key(KeyCode::Esc));
    assert!(app.overlay.is_none());

    select(&mut app, "bdtest-hkd.2");
    press(&mut app, 'm');
    assert!(
        matches!(app.overlay, Some(Overlay::StatusMenu { index: 1, .. })),
        "the menu starts on the current status"
    );
}

#[test]
fn close_asks_for_an_optional_reason() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.3");
    assert!(press(&mut app, 'C').is_empty());
    assert!(matches!(app.overlay, Some(Overlay::CloseReason { .. })));
    type_text(&mut app, "  ");
    let cmds = update(&mut app, key(KeyCode::Enter));
    assert_eq!(
        bead_cmds(&cmds),
        [BeadAction::Close {
            beads: id("bdtest-hkd.3").into(),
            reason: String::new(),
        }],
        "an empty reason closes the bead"
    );
    assert!(app.overlay.is_none());

    press(&mut app, 'C');
    type_text(&mut app, "Done in");
    update(&mut app, Msg::Paste(" main\n".to_owned()));
    let cmds = update(&mut app, key(KeyCode::Enter));
    assert_eq!(
        bead_cmds(&cmds),
        [BeadAction::Close {
            beads: id("bdtest-hkd.3").into(),
            reason: "Done in main".to_owned(),
        }]
    );
    assert!(app.overlay.is_none());
    assert_eq!(flash_text(&app), "Closing bdtest-hkd.3…");

    press(&mut app, 'C');
    type_text(&mut app, "q");
    update(&mut app, key(KeyCode::Esc));
    assert!(app.overlay.is_none(), "esc cancels the close");
}

#[test]
fn reopen_only_a_closed_bead() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.1");
    assert!(press(&mut app, 'o').is_empty());
    assert_eq!(
        flash_text(&app),
        "bdtest-hkd.1 is not closed. Only a closed bead can reopen."
    );

    press(&mut app, 'a');
    select(&mut app, "bdtest-a91");
    for c in ['c', 'm'] {
        assert!(press(&mut app, c).is_empty(), "key {c}");
        assert_eq!(
            flash_text(&app),
            "bdtest-a91 is closed. Press o to reopen it."
        );
    }
    assert!(press(&mut app, 'C').is_empty());
    assert_eq!(flash_text(&app), "bdtest-a91 is closed already.");
    assert!(app.overlay.is_none());
    let cmds = press(&mut app, 'o');
    assert_eq!(
        bead_cmds(&cmds),
        [BeadAction::Reopen(id("bdtest-a91").into())]
    );
    let done = Msg::BeadActionDone(BeadAction::Reopen(id("bdtest-a91").into()), Ok(()));
    assert!(update(&mut app, done).contains(&Cmd::ReloadBeads));
    assert_eq!(flash_text(&app), "Reopened bdtest-a91.");
}

#[test]
fn bead_action_failure_with_the_focus_shows_a_message() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.1");
    update(&mut app, key(KeyCode::Enter));
    let failed = Msg::BeadActionDone(
        BeadAction::Reopen(id("bdtest-a91").into()),
        Err("no such bead".to_owned()),
    );
    update(&mut app, failed);
    assert!(app.overlay.is_none());
    assert_eq!(flash_text(&app), "Cannot reopen bdtest-a91: no such bead");
}

/// The ids of the picked beads, in the order of the tree.
fn picked(app: &App) -> Vec<String> {
    let beads = app.picked_beads();
    beads.iter().map(|b| b.id.to_string()).collect()
}

/// Picks each bead of `beads` with `space`.
fn pick(app: &mut App, beads: &[&str]) {
    for bead in beads {
        select(app, bead);
        press(app, ' ');
    }
}

/// The target of an action on picked beads.
fn picked_target(ids: &[&str], skipped: usize) -> BeadTarget {
    BeadTarget::Picked {
        ids: ids.iter().map(|s| id(s)).collect(),
        skipped,
    }
}

/// An app that shows the closed bead `bdtest-a91`, with three picked beads:
/// two open beads and the closed bead.
fn with_picked() -> App {
    let mut app = loaded(120, 30);
    press(&mut app, 'a');
    pick(&mut app, &["bdtest-a91", "bdtest-k2m.1", "bdtest-hkd.1"]);
    assert_eq!(
        picked(&app),
        ["bdtest-hkd.1", "bdtest-k2m.1", "bdtest-a91"],
        "the order of the tree, not the order of the picks"
    );
    app.flash = None;
    app
}

#[test]
fn space_picks_the_bead_and_selects_the_next_bead() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.2");
    let cmds = press(&mut app, ' ');
    assert!(bead_cmds(&cmds).is_empty(), "a pick runs no bd process");
    assert_eq!(picked(&app), ["bdtest-hkd.2"]);
    assert_eq!(selected(&app), "bdtest-hkd.1", "one row down");
    press(&mut app, ' ');
    assert_eq!(picked(&app), ["bdtest-hkd.2", "bdtest-hkd.1"]);
    assert_eq!(selected(&app), "bdtest-hkd.3");
    let flags: Vec<bool> = app.rows().iter().map(|r| r.picked).collect();
    assert_eq!(flags, [false, true, true, false, false, false, false]);
    assert_eq!(app.picked_count(), 2);

    // A second space on the row removes the bead.
    press(&mut app, 'k');
    press(&mut app, ' ');
    assert_eq!(picked(&app), ["bdtest-hkd.2"]);
    assert_eq!(selected(&app), "bdtest-hkd.3");

    // Space does not collapse a bead. `h` and `l` do that.
    select(&mut app, "bdtest-hkd");
    press(&mut app, ' ');
    assert_eq!(ids(&app).len(), 7);
    assert_eq!(picked(&app), ["bdtest-hkd", "bdtest-hkd.2"]);
    press(&mut app, 'h');
    assert_eq!(
        selected(&app),
        "bdtest-hkd",
        "h on a leaf selects the parent"
    );
    press(&mut app, 'h');
    assert_eq!(ids(&app).len(), 4);
    press(&mut app, 'l');
    assert_eq!(ids(&app).len(), 7);

    // The last row keeps the selection.
    select(&mut app, "bdtest-q7d");
    press(&mut app, ' ');
    assert_eq!(selected(&app), "bdtest-q7d");
    assert_eq!(app.picked_count(), 3);
}

#[test]
fn space_on_a_row_that_is_not_a_bead_row_picks_nothing() {
    let mut app = loaded(120, 30);
    update(&mut app, Msg::Sessions(two_sessions(AgentStatus::Waiting)));
    // The title row, the start row, Activity and Queue.
    press(&mut app, 'g');
    for _ in 0..4 {
        assert!(!app.bead_row_selected());
        assert!(press(&mut app, ' ').is_empty());
        press(&mut app, 'j');
    }
    assert_eq!(selected(&app), "bdtest-hkd");
    assert!(app.bead_row_selected());

    // The row of an agent session below a bead.
    select(&mut app, "bdtest-hkd.2");
    press(&mut app, 'j');
    assert_eq!(session_row(&app), Some("bdm-bdtest-hkd_2"));
    assert!(!app.bead_row_selected());
    press(&mut app, ' ');
    assert_eq!(session_row(&app), Some("bdm-bdtest-hkd_2"), "no move");
    assert_eq!(app.picked_count(), 0);

    // Space on the bead row goes to the next bead, not to the session row.
    press(&mut app, 'k');
    press(&mut app, ' ');
    assert_eq!(picked(&app), ["bdtest-hkd.2"]);
    assert_eq!(selected(&app), "bdtest-hkd.1");
    assert_eq!(session_row(&app), None);
}

#[test]
fn y_copies_the_ids_of_the_picked_beads_in_the_order_of_the_tree() {
    let mut app = with_picked();
    select(&mut app, "bdtest-q7d");
    let cmds = press(&mut app, 'y');
    assert_eq!(
        cmds,
        [copy(
            "bdtest-hkd.1 bdtest-k2m.1 bdtest-a91",
            "the ids of 3 beads"
        )]
    );
    assert_eq!(app.picked_count(), 3, "y keeps the picked beads");
    // A row of the project section has no bead, but the beads stay picked.
    press(&mut app, 'g');
    assert_eq!(press(&mut app, 'y'), cmds);

    let mut app = loaded(120, 30);
    pick(&mut app, &["bdtest-k2m"]);
    select(&mut app, "bdtest-hkd.1");
    let cmds = press(&mut app, 'y');
    assert_eq!(cmds, [copy("bdtest-k2m", "bdtest-k2m")], "not the selected");
}

#[test]
fn c_claims_the_picked_beads_that_are_not_closed() {
    let mut app = with_picked();
    select(&mut app, "bdtest-q7d");
    let cmds = press(&mut app, 'c');
    let claim = BeadAction::Claim(picked_target(&["bdtest-hkd.1", "bdtest-k2m.1"], 1));
    assert_eq!(
        bead_cmds(&cmds),
        std::slice::from_ref(&claim),
        "one action for all"
    );
    assert_eq!(flash_text(&app), "Claiming 2 beads…");
    assert_eq!(app.picked_count(), 3);

    let cmds = update(&mut app, Msg::BeadActionDone(claim, Ok(())));
    assert!(cmds.contains(&Cmd::ReloadBeads));
    assert_eq!(
        flash_text(&app),
        "You claimed 2 beads. Skipped 1 closed bead."
    );
    assert_eq!(app.picked_count(), 0, "a success empties the picked beads");

    // With no picked beads, the key applies to the selected bead again.
    let cmds = press(&mut app, 'c');
    assert_eq!(
        bead_cmds(&cmds),
        [BeadAction::Claim(id("bdtest-q7d").into())]
    );
}

#[test]
fn m_sets_the_status_of_the_picked_beads_that_are_not_closed() {
    let mut app = with_picked();
    select(&mut app, "bdtest-hkd.2");
    assert!(press(&mut app, 'm').is_empty());
    let target = picked_target(&["bdtest-hkd.1", "bdtest-k2m.1"], 1);
    assert!(
        matches!(
            &app.overlay,
            Some(Overlay::StatusMenu { beads, index: 0 }) if *beads == target
        ),
        "the menu starts on the first status"
    );
    // `open` is the status of the two beads. It applies all the same.
    let cmds = update(&mut app, key(KeyCode::Enter));
    let open = BeadAction::SetStatus(target.clone(), BeadStatus::Open);
    assert_eq!(bead_cmds(&cmds), [open]);

    press(&mut app, 'm');
    let cmds = press(&mut app, 'b');
    let blocked = BeadAction::SetStatus(target, BeadStatus::Blocked);
    assert_eq!(bead_cmds(&cmds), std::slice::from_ref(&blocked));
    assert_eq!(
        flash_text(&app),
        "Changing the status of 2 beads to blocked…"
    );
    update(&mut app, Msg::BeadActionDone(blocked, Ok(())));
    assert_eq!(
        flash_text(&app),
        "The status of 2 beads is now blocked. Skipped 1 closed bead."
    );
    assert_eq!(app.picked_count(), 0);
}

#[test]
fn shift_c_closes_the_picked_beads_with_one_reason() {
    let mut app = with_picked();
    assert!(press(&mut app, 'C').is_empty());
    let target = picked_target(&["bdtest-hkd.1", "bdtest-k2m.1"], 1);
    assert!(matches!(
        &app.overlay,
        Some(Overlay::CloseReason { beads, .. }) if *beads == target
    ));
    type_text(&mut app, "Done in main");
    let cmds = update(&mut app, key(KeyCode::Enter));
    let close = BeadAction::Close {
        beads: target,
        reason: "Done in main".to_owned(),
    };
    assert_eq!(bead_cmds(&cmds), std::slice::from_ref(&close));
    assert_eq!(flash_text(&app), "Closing 2 beads…");
    update(&mut app, Msg::BeadActionDone(close, Ok(())));
    assert_eq!(flash_text(&app), "Closed 2 beads. Skipped 1 closed bead.");
    assert_eq!(app.picked_count(), 0);

    // No skipped bead: the message has only the number of changed beads.
    pick(&mut app, &["bdtest-hkd.3", "bdtest-q7d"]);
    press(&mut app, 'C');
    update(&mut app, key(KeyCode::Esc));
    assert_eq!(app.picked_count(), 2, "esc in the dialog keeps the beads");
    press(&mut app, 'C');
    let cmds = update(&mut app, key(KeyCode::Enter));
    let close = BeadAction::Close {
        beads: picked_target(&["bdtest-hkd.3", "bdtest-q7d"], 0),
        reason: String::new(),
    };
    assert_eq!(bead_cmds(&cmds), std::slice::from_ref(&close));
    update(&mut app, Msg::BeadActionDone(close, Ok(())));
    assert_eq!(flash_text(&app), "Closed 2 beads.");
}

#[test]
fn o_reopens_the_picked_beads_that_are_closed() {
    let mut app = with_picked();
    let cmds = press(&mut app, 'o');
    let reopen = BeadAction::Reopen(picked_target(&["bdtest-a91"], 2));
    assert_eq!(bead_cmds(&cmds), std::slice::from_ref(&reopen));
    assert_eq!(flash_text(&app), "Reopening 1 bead…");
    update(&mut app, Msg::BeadActionDone(reopen, Ok(())));
    assert_eq!(
        flash_text(&app),
        "Reopened 1 bead. Skipped 2 beads that are not closed."
    );
    assert_eq!(app.picked_count(), 0);
}

#[test]
fn an_action_that_applies_to_no_picked_bead_changes_nothing() {
    let mut app = loaded(120, 30);
    pick(&mut app, &["bdtest-hkd.1", "bdtest-k2m"]);
    assert!(press(&mut app, 'o').is_empty());
    assert_eq!(
        flash_text(&app),
        "Changed 0 beads. Skipped 2 beads that are not closed."
    );
    assert_eq!(app.picked_count(), 2, "the beads stay picked");

    let mut app = loaded(120, 30);
    press(&mut app, 'a');
    pick(&mut app, &["bdtest-a91"]);
    for c in ['c', 'm', 'C'] {
        app.flash = None;
        assert!(press(&mut app, c).is_empty(), "key {c}");
        assert!(app.overlay.is_none(), "key {c}");
        assert_eq!(flash_text(&app), "Changed 0 beads. Skipped 1 closed bead.");
    }
    assert_eq!(app.picked_count(), 1);
    // A reopen skips the beads that are not closed: one bead here.
    select(&mut app, "bdtest-hkd.1");
    press(&mut app, ' ');
    let cmds = press(&mut app, 'o');
    let reopen = BeadAction::Reopen(picked_target(&["bdtest-a91"], 1));
    assert_eq!(bead_cmds(&cmds), std::slice::from_ref(&reopen));
    update(&mut app, Msg::BeadActionDone(reopen, Ok(())));
    assert_eq!(
        flash_text(&app),
        "Reopened 1 bead. Skipped 1 bead that is not closed."
    );
}

#[test]
fn a_failed_action_on_picked_beads_reloads_and_keeps_the_picked_beads() {
    let mut app = with_picked();
    let cmds = press(&mut app, 'c');
    let claim = bead_cmds(&cmds).remove(0);
    let error = "`bd update --claim -- bdtest-hkd.1 bdtest-k2m.1` failed with exit code 1: \
                 Error: 1 of 2 issues failed to update";
    let cmds = update(&mut app, Msg::BeadActionDone(claim, Err(error.to_owned())));
    assert!(
        cmds.contains(&Cmd::ReloadBeads),
        "bd can change some of the beads before it fails"
    );
    let Some(Overlay::Error { title, body }) = &app.overlay else {
        panic!("no error dialog: {:?}", app.overlay);
    };
    assert_eq!(title, "Cannot claim 2 beads");
    assert_eq!(
        *body,
        format!("{error}\n\nSome of the beads can have the change. The picked beads stay picked.")
    );
    assert_eq!(picked(&app), ["bdtest-hkd.1", "bdtest-k2m.1", "bdtest-a91"]);
}

#[tokio::test]
async fn an_action_on_picked_beads_loads_the_detail_of_each_bead_again() {
    let mut app = loaded(120, 30);
    let client = FakeBeadsClient::with_beads(beads());
    // Three beads without an agent: the right panel shows their details.
    pick(&mut app, &["bdtest-k2m.1", "bdtest-q7d"]);
    for bead in ["bdtest-k2m", "bdtest-k2m.1", "bdtest-q7d"] {
        select(&mut app, bead);
        update(&mut app, testutil::detail(&client, bead).await);
    }
    let loads = |cmds: &[Cmd]| -> Vec<BeadId> {
        cmds.iter()
            .filter_map(|c| match c {
                Cmd::LoadDetail(id) => Some(id.clone()),
                _ => None,
            })
            .collect()
    };
    let mut cmds = press(&mut app, 'k');
    cmds.extend(press(&mut app, 'k'));
    assert_eq!(selected(&app), "bdtest-k2m");
    assert!(loads(&cmds).is_empty(), "the fresh details are cached");

    let claim = BeadAction::Claim(picked_target(&["bdtest-k2m.1", "bdtest-q7d"], 0));
    let cmds = update(&mut app, Msg::BeadActionDone(claim, Ok(())));
    assert!(loads(&cmds).is_empty(), "not a bead of the action");
    assert_eq!(loads(&press(&mut app, 'j')), [id("bdtest-k2m.1")]);
    assert_eq!(loads(&press(&mut app, 'j')), [id("bdtest-q7d")]);
}

#[test]
fn escape_empties_the_picked_beads_before_it_clears_the_filter() {
    let mut app = loaded(120, 30);
    press(&mut app, '/');
    type_text(&mut app, "epic");
    update(&mut app, key(KeyCode::Enter));
    assert_eq!(ids(&app), ["bdtest-hkd", "bdtest-k2m"]);
    pick(&mut app, &["bdtest-hkd", "bdtest-k2m"]);

    update(&mut app, key(KeyCode::Esc));
    assert_eq!(
        app.picked_count(),
        0,
        "the first esc empties the picked beads"
    );
    assert_eq!(app.filter.query, "epic");
    assert!(app.rows().iter().all(|r| !r.picked));
    update(&mut app, key(KeyCode::Esc));
    assert_eq!(app.filter.query, "", "the next esc clears the filter");
    assert_eq!(ids(&app).len(), 7);
}

#[test]
fn picked_beads_stay_after_a_filter_a_collapse_and_a_reload() {
    let mut app = loaded(120, 30);
    pick(&mut app, &["bdtest-hkd.1", "bdtest-hkd.3", "bdtest-q7d"]);
    let all = ["bdtest-hkd.1", "bdtest-hkd.3", "bdtest-q7d"];

    // The filter hides two of the picked beads.
    press(&mut app, '/');
    type_text(&mut app, "logout");
    update(&mut app, key(KeyCode::Enter));
    assert_eq!(ids(&app), ["bdtest-hkd", "bdtest-hkd.3"]);
    assert_eq!(picked(&app), all);

    // An action applies also to the picked beads that are not on screen.
    let cmds = press(&mut app, 'c');
    assert_eq!(
        bead_cmds(&cmds),
        [BeadAction::Claim(picked_target(&all, 0))]
    );
    update(&mut app, key(KeyCode::Esc));
    assert_eq!(app.picked_count(), 0);
    update(&mut app, key(KeyCode::Esc));
    assert_eq!(app.filter.query, "");

    // The parent of two picked beads collapses.
    pick(&mut app, &all);
    select(&mut app, "bdtest-hkd");
    press(&mut app, 'h');
    assert_eq!(ids(&app).len(), 4);
    assert_eq!(picked(&app), all);

    // A reload keeps the picked beads that are in the workspace.
    update(&mut app, Msg::BeadsLoaded(Ok(beads())));
    assert_eq!(picked(&app), all);
    let mut changed = beads();
    changed.retain(|b| b.id.as_str() != "bdtest-hkd.3");
    update(&mut app, Msg::BeadsLoaded(Ok(changed)));
    assert_eq!(picked(&app), ["bdtest-hkd.1", "bdtest-q7d"]);
    assert_eq!(app.picked_count(), 2);
}

const ONE_DROPPED: &str = "The list does not show 1 picked bead now. It is not picked.";
const TWO_DROPPED: &str = "The list does not show 2 picked beads now. They are not picked.";

#[test]
fn picked_beads_that_a_snapshot_closes_leave_the_picked_beads() {
    let mut app = loaded(120, 30);
    pick(
        &mut app,
        &["bdtest-hkd.3", "bdtest-k2m.1", "bdtest-hkd", "bdtest-q7d"],
    );
    app.flash = None;
    let closed = beads_closed(&["bdtest-hkd.3", "bdtest-k2m.1"]);
    update(&mut app, Msg::BeadsLoaded(Ok(closed.clone())));
    assert_eq!(flash_text(&app), TWO_DROPPED);
    assert!(app.notices.is_empty(), "one message");
    assert_eq!(
        press(&mut app, 'y'),
        [copy("bdtest-hkd bdtest-q7d", "the ids of 2 beads")]
    );

    // The next load of the same beads shows no message, and the closed
    // beads are not picked when the list shows them again.
    app.flash = None;
    update(&mut app, Msg::BeadsLoaded(Ok(closed)));
    assert_eq!(flash_text(&app), "");
    press(&mut app, 'a');
    assert_eq!(picked(&app), ["bdtest-hkd", "bdtest-q7d"]);
}

#[test]
fn a_picked_bead_that_a_change_closes_or_removes_leaves_the_picked_beads() {
    let mut app = loaded(120, 30);
    pick(&mut app, &["bdtest-hkd.3", "bdtest-k2m.1", "bdtest-q7d"]);
    // The parent of `bdtest-hkd.3` is collapsed: the bead counts as shown.
    select(&mut app, "bdtest-hkd");
    press(&mut app, 'h');
    app.flash = None;
    let mut changed = beads_closed(&["bdtest-hkd.3"]);
    changed.retain(|b| b.id.as_str() == "bdtest-hkd.3");
    let changes = BeadChanges {
        ids: vec![id("bdtest-hkd.3"), id("bdtest-q7d")],
        beads: changed,
    };
    update(&mut app, Msg::BeadsChanged(changes));
    assert_eq!(flash_text(&app), TWO_DROPPED);
    assert_eq!(press(&mut app, 'y'), [copy("bdtest-k2m.1", "bdtest-k2m.1")]);
}

#[test]
fn a_picked_bead_that_loses_its_agent_leaves_the_picked_beads_with_agents_only() {
    let mut app = loaded(120, 30);
    press(&mut app, 'A');
    pick(&mut app, &["bdtest-hkd.2", "bdtest-hkd.1"]);
    app.flash = None;
    let list = vec![session("bdtest-hkd.2", AgentStatus::Running)];
    update(&mut app, Msg::Sessions(Arc::new(list)));
    assert_eq!(flash_text(&app), ONE_DROPPED);
    assert_eq!(press(&mut app, 'y'), [copy("bdtest-hkd.2", "bdtest-hkd.2")]);

    // Without the filter, the end of an agent does not hide its bead.
    press(&mut app, 'A');
    update(&mut app, Msg::Sessions(Arc::default()));
    assert_eq!(picked(&app), ["bdtest-hkd.2"]);
}

#[test]
fn picked_beads_that_the_operator_hides_stay_picked() {
    // The query.
    let mut app = loaded(120, 30);
    let all = ["bdtest-hkd.1", "bdtest-hkd.3", "bdtest-q7d"];
    pick(&mut app, &all);
    app.flash = None;
    press(&mut app, '/');
    type_text(&mut app, "logout");
    update(&mut app, key(KeyCode::Enter));
    assert_eq!(picked(&app), all);
    assert_eq!(flash_text(&app), "");
    // A bead that changes while the query hides it stays picked.
    let changed = beads_closed(&["bdtest-q7d"]);
    update(&mut app, Msg::BeadsLoaded(Ok(changed)));
    assert_eq!(picked(&app), all);
    assert_eq!(flash_text(&app), "");

    // The two toggles.
    let mut app = with_picked();
    let all = ["bdtest-hkd.1", "bdtest-k2m.1", "bdtest-a91"];
    press(&mut app, 'a');
    assert!(!ids(&app).contains(&"bdtest-a91".to_owned()));
    assert_eq!(picked(&app), all);
    press(&mut app, 'A');
    assert_eq!(ids(&app), ["bdtest-hkd", "bdtest-hkd.2", "bdtest-hkd.1"]);
    assert_eq!(picked(&app), all);
    update(&mut app, Msg::BeadsLoaded(Ok(beads())));
    assert_eq!(picked(&app), all, "a load does not remove a hidden bead");
    assert!(app.notices.is_empty());

    // The parent collapses, then the beads load again.
    let mut app = loaded(120, 30);
    pick(&mut app, &["bdtest-hkd.1"]);
    select(&mut app, "bdtest-hkd");
    press(&mut app, 'h');
    update(&mut app, Msg::BeadsLoaded(Ok(beads())));
    assert_eq!(picked(&app), ["bdtest-hkd.1"]);
}

#[test]
fn a_closed_picked_bead_that_the_list_shows_stays_picked() {
    // The open child shows its closed parent.
    let mut app = loaded(120, 30);
    pick(&mut app, &["bdtest-k2m"]);
    app.flash = None;
    let closed = beads_closed(&["bdtest-k2m"]);
    update(&mut app, Msg::BeadsLoaded(Ok(closed)));
    assert_eq!(picked(&app), ["bdtest-k2m"]);
    assert_eq!(flash_text(&app), "");

    // The list shows the closed beads.
    let mut app = with_picked();
    let closed = beads_closed(&["bdtest-k2m.1"]);
    update(&mut app, Msg::BeadsLoaded(Ok(closed)));
    assert_eq!(picked(&app), ["bdtest-hkd.1", "bdtest-k2m.1", "bdtest-a91"]);
    assert_eq!(flash_text(&app), "");
}

#[test]
fn enter_starts_nothing_when_all_picked_beads_left_the_list() {
    let mut app = loaded(120, 30);
    pick(&mut app, &["bdtest-hkd.3", "bdtest-k2m.1"]);
    press(&mut app, 't');
    let closed = beads_closed(&["bdtest-hkd.3", "bdtest-k2m.1"]);
    update(&mut app, Msg::BeadsLoaded(Ok(closed)));
    let cmds = update(&mut app, key(KeyCode::Enter));
    assert!(starts_of(&cmds).is_none());
    assert_eq!(flash_text(&app), "Started 0 agents. No bead is picked.");
}

/// `bdtest-hkd.3` leaves the picked beads `bdtest-hkd.3` and `bdtest-k2m.1`
/// while the dialog of `key` is open. The selected bead is not picked.
fn dialog_with_dropped(key: char, dropped: &[&str]) -> App {
    let mut app = loaded(120, 30);
    pick(&mut app, &["bdtest-hkd.3", "bdtest-k2m.1"]);
    select(&mut app, "bdtest-hkd.1");
    press(&mut app, key);
    app.flash = None;
    update(&mut app, Msg::BeadsLoaded(Ok(beads_closed(dropped))));
    app
}

#[test]
fn a_dialog_does_not_change_a_bead_that_left_the_picked_beads() {
    let dropped = ["bdtest-hkd.3"];
    let rest = picked_target(&["bdtest-k2m.1"], 0);
    let mut app = dialog_with_dropped('m', &dropped);
    assert_eq!(flash_text(&app), ONE_DROPPED);
    assert!(matches!(
        &app.overlay,
        Some(Overlay::StatusMenu { beads, .. }) if *beads == rest
    ));
    let blocked = BeadAction::SetStatus(rest.clone(), BeadStatus::Blocked);
    assert_eq!(bead_cmds(&press(&mut app, 'b')), [blocked]);

    let mut app = dialog_with_dropped('C', &[]);
    type_text(&mut app, "Done");
    update(&mut app, Msg::BeadsLoaded(Ok(beads_closed(&dropped))));
    let close = BeadAction::Close {
        beads: rest,
        reason: "Done".to_owned(),
    };
    assert_eq!(
        bead_cmds(&update(&mut app, key(KeyCode::Enter))),
        [close],
        "the reason stays"
    );
}

#[test]
fn a_dialog_changes_nothing_when_all_its_beads_left_the_picked_beads() {
    for (open, confirm) in [
        ('m', KeyCode::Char('b')),
        ('m', KeyCode::Enter),
        ('C', KeyCode::Enter),
    ] {
        let mut app = dialog_with_dropped(open, &["bdtest-hkd.3", "bdtest-k2m.1"]);
        // The dialog stays open: its next key must not go to the tree.
        assert!(app.overlay.is_some());
        let cmds = update(&mut app, key(confirm));
        assert!(bead_cmds(&cmds).is_empty(), "{open}");
        assert!(app.overlay.is_none());
        assert_eq!(flash_text(&app), "Changed 0 beads. No bead is picked.");
    }

    // One picked bead that is also the selected bead.
    let mut app = loaded(120, 30);
    pick(&mut app, &["bdtest-q7d"]);
    select(&mut app, "bdtest-q7d");
    press(&mut app, 'm');
    update(
        &mut app,
        Msg::BeadsLoaded(Ok(beads_closed(&["bdtest-q7d"]))),
    );
    assert!(bead_cmds(&press(&mut app, 'b')).is_empty());
}

#[test]
fn the_status_menu_follows_the_end_of_an_agent_with_agents_only() {
    let mut app = loaded(120, 30);
    press(&mut app, 'A');
    pick(&mut app, &["bdtest-hkd.2", "bdtest-hkd.1"]);
    press(&mut app, 'm');
    let list = vec![session("bdtest-hkd.2", AgentStatus::Running)];
    update(&mut app, Msg::Sessions(Arc::new(list)));
    let target = picked_target(&["bdtest-hkd.2"], 0);
    let blocked = BeadAction::SetStatus(target, BeadStatus::Blocked);
    assert_eq!(bead_cmds(&press(&mut app, 'b')), [blocked]);
}

#[test]
fn a_dialog_skips_a_picked_bead_that_closes_and_stays_in_the_list() {
    let mut app = with_picked();
    press(&mut app, 'm');
    let closed = beads_closed(&["bdtest-k2m.1"]);
    update(&mut app, Msg::BeadsLoaded(Ok(closed)));
    let target = picked_target(&["bdtest-hkd.1"], 2);
    let blocked = BeadAction::SetStatus(target, BeadStatus::Blocked);
    assert_eq!(bead_cmds(&press(&mut app, 'b')), [blocked]);
}

#[test]
fn a_dialog_keeps_hidden_picks_and_an_explicit_bead() {
    // The query hides both picked beads.
    let mut app = loaded(120, 30);
    pick(&mut app, &["bdtest-hkd.3", "bdtest-k2m.1"]);
    press(&mut app, '/');
    type_text(&mut app, "logout");
    update(&mut app, key(KeyCode::Enter));
    press(&mut app, 'm');
    update(&mut app, Msg::BeadsLoaded(Ok(beads())));
    let target = picked_target(&["bdtest-hkd.3", "bdtest-k2m.1"], 0);
    let blocked = BeadAction::SetStatus(target, BeadStatus::Blocked);
    assert_eq!(bead_cmds(&press(&mut app, 'b')), [blocked]);

    // Without picked beads, the dialog keeps the bead of its row.
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.1");
    press(&mut app, 'm');
    update(&mut app, Msg::BeadsLoaded(Ok(beads())));
    let one = BeadAction::SetStatus(id("bdtest-hkd.1").into(), BeadStatus::Blocked);
    assert_eq!(bead_cmds(&press(&mut app, 'b')), [one]);
}

#[test]
fn a_success_below_an_open_dialog_keeps_its_picked_beads() {
    let mut app = loaded(120, 30);
    pick(&mut app, &["bdtest-hkd.3", "bdtest-k2m.1"]);
    let claim = bead_cmds(&press(&mut app, 'c')).remove(0);
    press(&mut app, 'm');
    update(&mut app, Msg::BeadActionDone(claim, Ok(())));
    let target = picked_target(&["bdtest-hkd.3", "bdtest-k2m.1"], 0);
    let blocked = BeadAction::SetStatus(target, BeadStatus::Blocked);
    assert_eq!(
        bead_cmds(&press(&mut app, 'b')),
        std::slice::from_ref(&blocked)
    );
    update(&mut app, Msg::BeadActionDone(blocked, Ok(())));
    assert_eq!(app.picked_count(), 0);
}

#[test]
fn the_start_window_shows_the_picked_beads_that_stay() {
    let app = dialog_with_dropped('t', &["bdtest-hkd.3"]);
    assert_eq!(
        start_form(&app).picked,
        Some(picked_target(&["bdtest-k2m.1"], 0))
    );
}

/// Two sessions on `bdtest-hkd.2`: the running first session and a second
/// session in a worktree.
fn two_sessions(second: AgentStatus) -> Arc<Vec<SessionView>> {
    Arc::new(vec![
        session("bdtest-hkd.2", AgentStatus::Running),
        testutil::extra_session("bdtest-hkd.2", second, 2),
        session("bdtest-hkd.1", AgentStatus::Waiting),
    ])
}

fn selected_name(app: &App) -> String {
    app.selected_session()
        .map(|s| s.session.name.clone())
        .unwrap_or_default()
}

#[test]
fn the_most_urgent_live_session_is_the_default() {
    let mut app = loaded(120, 30);
    update(&mut app, Msg::Sessions(two_sessions(AgentStatus::Waiting)));
    select(&mut app, "bdtest-hkd.2");
    assert_eq!(selected_name(&app), "bdm-bdtest-hkd_2-2");
    assert_eq!(app.session_position(), Some((2, 2)));

    update(&mut app, Msg::Sessions(two_sessions(AgentStatus::Idle)));
    assert_eq!(
        selected_name(&app),
        "bdm-bdtest-hkd_2",
        "running is more urgent"
    );

    update(&mut app, Msg::Sessions(two_sessions(AgentStatus::Running)));
    assert_eq!(
        selected_name(&app),
        "bdm-bdtest-hkd_2-2",
        "the newest of equals"
    );

    let list = vec![
        session("bdtest-hkd.2", AgentStatus::Running),
        testutil::extra_session("bdtest-hkd.2", AgentStatus::Exited { code: Some(0) }, 2),
    ];
    update(&mut app, Msg::Sessions(Arc::new(list)));
    assert_eq!(
        selected_name(&app),
        "bdm-bdtest-hkd_2",
        "a live session first"
    );

    let list = vec![
        session("bdtest-hkd.2", AgentStatus::Exited { code: Some(0) }),
        testutil::extra_session("bdtest-hkd.2", AgentStatus::Exited { code: Some(1) }, 2),
    ];
    update(&mut app, Msg::Sessions(Arc::new(list)));
    assert_eq!(selected_name(&app), "bdm-bdtest-hkd_2-2", "else the newest");

    let row = app
        .rows()
        .into_iter()
        .find(|r| r.id.as_str() == "bdtest-hkd.2")
        .map(|r| r.marks.len());
    assert_eq!(row, Some(2), "the tree has one mark for each session");
}

#[test]
fn brackets_change_the_selected_session() {
    let mut app = loaded(120, 30);
    update(&mut app, Msg::Sessions(two_sessions(AgentStatus::Waiting)));
    select(&mut app, "bdtest-hkd.2");
    update(&mut app, key(KeyCode::Tab));
    assert_eq!(app.right_view(), PanelView::Details);
    app.agent_scroll = 3;
    let cmds = press(&mut app, ']');
    assert_eq!(app.right_view(), PanelView::Agent, "] shows the agent");
    assert_eq!(app.agent_scroll, 0);
    assert_eq!(selected_name(&app), "bdm-bdtest-hkd_2", "] wraps");
    let target = stream_target(&cmds).flatten();
    assert_eq!(target.map(|t| t.name), Some("bdm-bdtest-hkd_2".to_owned()));
    assert_eq!(app.session_position(), Some((1, 2)));
    press(&mut app, ']');
    assert_eq!(selected_name(&app), "bdm-bdtest-hkd_2-2");
    press(&mut app, '[');
    assert_eq!(selected_name(&app), "bdm-bdtest-hkd_2");

    // The choice stays when the statuses change.
    update(&mut app, Msg::Sessions(two_sessions(AgentStatus::Waiting)));
    assert_eq!(selected_name(&app), "bdm-bdtest-hkd_2");

    // The agent keys act on the selected session.
    press(&mut app, 'x');
    assert_eq!(
        press(&mut app, 'y'),
        [Cmd::StopAgent("bdm-bdtest-hkd_2".to_owned())]
    );
    press(&mut app, ']');
    assert_eq!(
        press(&mut app, 'f'),
        [Cmd::Attach("bdm-bdtest-hkd_2-2".to_owned())]
    );
    update(&mut app, key(KeyCode::Enter));
    assert_eq!(
        app.focus.as_ref().map(|f| f.name.as_str()),
        Some("bdm-bdtest-hkd_2-2")
    );
    update(&mut app, ctrl('q'));

    // A session that goes away gives the default selection back.
    let list = vec![session("bdtest-hkd.2", AgentStatus::Running)];
    update(&mut app, Msg::Sessions(Arc::new(list)));
    assert_eq!(selected_name(&app), "bdm-bdtest-hkd_2");
    assert!(press(&mut app, ']').is_empty());
    assert_eq!(
        flash_text(&app),
        "bdtest-hkd.2 has one agent. Press t to start one more."
    );
    select(&mut app, "bdtest-k2m");
    press(&mut app, '[');
    assert_eq!(
        flash_text(&app),
        "No agent on bdtest-k2m. Press t to start one."
    );
}

#[test]
fn resume_acts_on_the_selected_exited_session() {
    let mut app = loaded(120, 30);
    update(
        &mut app,
        Msg::Sessions(two_sessions(AgentStatus::Exited { code: Some(1) })),
    );
    select(&mut app, "bdtest-hkd.2");
    assert_eq!(selected_name(&app), "bdm-bdtest-hkd_2");
    press(&mut app, 'r');
    assert!(flash_text(&app).starts_with("The agent on bdtest-hkd.2 runs"));
    press(&mut app, ']');
    let cmds = press(&mut app, 'r');
    assert!(cmds.contains(&Cmd::ResumeAgent {
        name: "bdm-bdtest-hkd_2-2".to_owned(),
        size: app.pane_size(),
    }));
}

#[test]
fn n_visits_each_waiting_session() {
    let mut app = loaded(120, 30);
    let list = vec![
        session("bdtest-hkd.2", AgentStatus::Waiting),
        testutil::extra_session("bdtest-hkd.2", AgentStatus::Running, 2),
        testutil::extra_session("bdtest-hkd.2", AgentStatus::Waiting, 3),
        session("bdtest-hkd.1", AgentStatus::Waiting),
    ];
    update(&mut app, Msg::Sessions(Arc::new(list)));
    select(&mut app, "bdtest-q7d");
    let visit = |app: &mut App, c: char| {
        press(app, c);
        (selected(app).to_owned(), selected_name(app))
    };
    let at = |bead: &str, name: &str| (bead.to_owned(), name.to_owned());
    assert_eq!(visit(&mut app, 'n'), at("bdtest-hkd.2", "bdm-bdtest-hkd_2"));
    assert_eq!(
        visit(&mut app, 'n'),
        at("bdtest-hkd.2", "bdm-bdtest-hkd_2-3")
    );
    assert_eq!(visit(&mut app, 'n'), at("bdtest-hkd.1", "bdm-bdtest-hkd_1"));
    assert_eq!(
        visit(&mut app, 'N'),
        at("bdtest-hkd.2", "bdm-bdtest-hkd_2-3")
    );
    assert_eq!(visit(&mut app, 'N'), at("bdtest-hkd.2", "bdm-bdtest-hkd_2"));
    assert_eq!(visit(&mut app, 'N'), at("bdtest-hkd.1", "bdm-bdtest-hkd_1"));
}

/// The session name of the selected session row below a bead.
fn session_row(app: &App) -> Option<&str> {
    app.selected_session_row().map(|s| s.session.name.as_str())
}

#[test]
fn a_bead_with_more_than_one_agent_has_a_row_for_each_agent() {
    let mut app = loaded(120, 30);
    update(&mut app, Msg::Sessions(two_sessions(AgentStatus::Waiting)));
    let store = BeadId::from("bdtest-hkd.2");
    let names = |app: &App, id: &BeadId| -> Vec<String> {
        app.session_rows_of(id)
            .iter()
            .map(|s| s.session.name.clone())
            .collect()
    };
    assert_eq!(
        names(&app, &store),
        ["bdm-bdtest-hkd_2", "bdm-bdtest-hkd_2-2"]
    );
    // One agent and no terminal: the bead row stands for the agent.
    assert!(names(&app, &BeadId::from("bdtest-hkd.1")).is_empty());
    let rows = app.rows();
    let lines = hit::tree_lines(&app, &rows);
    let index = rows.iter().position(|r| r.id == store).expect("row");
    let at = lines
        .iter()
        .position(|l| *l == TreeLine::Bead(index))
        .expect("line");
    assert_eq!(
        lines[at + 1..at + 4],
        [
            TreeLine::BeadSession(index, 0),
            TreeLine::BeadSession(index, 1),
            TreeLine::Bead(index + 1),
        ]
    );

    // The project section keeps its own session rows.
    update(&mut app, Msg::Sessions(with_project(AgentStatus::Running)));
    let mut list = app.sessions.as_ref().clone();
    list.push(project_session(AgentStatus::Idle, 5));
    update(&mut app, Msg::Sessions(Arc::new(list)));
    assert_eq!(app.sessions_of(&PROJECT_ID).len(), 2);
    assert!(app.session_rows_of(&PROJECT_ID).is_empty());
}

#[test]
fn j_and_k_select_the_session_rows_and_their_sessions() {
    let mut app = loaded(120, 30);
    update(&mut app, Msg::Sessions(two_sessions(AgentStatus::Waiting)));
    select(&mut app, "bdtest-hkd.2");
    assert_eq!(session_row(&app), None);
    assert_eq!(selected_name(&app), "bdm-bdtest-hkd_2-2", "the waiting one");
    let mut path = Vec::new();
    for c in ['j', 'j', 'j', 'k', 'k', 'k'] {
        press(&mut app, c);
        path.push((
            selected(&app).to_owned(),
            session_row(&app).map(str::to_owned),
            selected_name(&app),
        ));
    }
    let at = |id: &str, row: Option<&str>, name: &str| {
        (id.to_owned(), row.map(str::to_owned), name.to_owned())
    };
    assert_eq!(
        path,
        [
            at("bdtest-hkd.2", Some("bdm-bdtest-hkd_2"), "bdm-bdtest-hkd_2"),
            at(
                "bdtest-hkd.2",
                Some("bdm-bdtest-hkd_2-2"),
                "bdm-bdtest-hkd_2-2"
            ),
            at("bdtest-hkd.1", None, "bdm-bdtest-hkd_1"),
            at(
                "bdtest-hkd.2",
                Some("bdm-bdtest-hkd_2-2"),
                "bdm-bdtest-hkd_2-2"
            ),
            at("bdtest-hkd.2", Some("bdm-bdtest-hkd_2"), "bdm-bdtest-hkd_2"),
            // The bead row keeps its own session: the waiting one.
            at("bdtest-hkd.2", None, "bdm-bdtest-hkd_2-2"),
        ]
    );

    // The agent keys act on the session of the row.
    press(&mut app, 'j');
    press(&mut app, 'j');
    assert_eq!(app.session_position(), Some((2, 2)));
    assert_eq!(app.right_view(), PanelView::Agent);
    assert_eq!(
        press(&mut app, 'f'),
        [Cmd::Attach("bdm-bdtest-hkd_2-2".to_owned())]
    );
    update(&mut app, key(KeyCode::Enter));
    assert_eq!(
        app.focus.as_ref().map(|f| f.name.as_str()),
        Some("bdm-bdtest-hkd_2-2")
    );
    update(&mut app, ctrl('q'));
    assert_eq!(session_row(&app), Some("bdm-bdtest-hkd_2-2"));

    // `[` and `]` move the selection to the row of the other session.
    press(&mut app, ']');
    assert_eq!(session_row(&app), Some("bdm-bdtest-hkd_2"));
    press(&mut app, 'x');
    assert_eq!(
        press(&mut app, 'y'),
        [Cmd::StopAgent("bdm-bdtest-hkd_2".to_owned())]
    );
    press(&mut app, '[');
    assert_eq!(session_row(&app), Some("bdm-bdtest-hkd_2-2"));

    // Without a second agent, the rows go, and the bead row gets the
    // selection.
    let list = vec![session("bdtest-hkd.2", AgentStatus::Running)];
    update(&mut app, Msg::Sessions(Arc::new(list)));
    assert_eq!(selected(&app), "bdtest-hkd.2");
    assert_eq!(session_row(&app), None);
    assert_eq!(selected_name(&app), "bdm-bdtest-hkd_2");
}

#[test]
fn enter_on_an_exited_session_row_keeps_the_children() {
    let mut app = loaded(120, 30);
    let exited = |n: u32| {
        let status = AgentStatus::Exited { code: Some(0) };
        match n {
            1 => session("bdtest-hkd", status),
            n => testutil::extra_session("bdtest-hkd", status, n),
        }
    };
    update(
        &mut app,
        Msg::Sessions(Arc::new(vec![exited(1), exited(2)])),
    );
    select(&mut app, "bdtest-hkd");
    press(&mut app, 'j');
    assert_eq!(session_row(&app), Some("bdm-bdtest-hkd"));
    let before = ids(&app);
    assert!(update(&mut app, key(KeyCode::Enter)).is_empty());
    assert_eq!(ids(&app), before, "the epic stays expanded");
    assert_eq!(
        flash_text(&app),
        "The agent on bdtest-hkd exited. Press r to resume it."
    );
    // On the bead row, Enter collapses the children.
    press(&mut app, 'k');
    update(&mut app, key(KeyCode::Enter));
    assert_ne!(ids(&app), before);
}

#[test]
fn n_selects_the_row_of_a_waiting_session() {
    let mut app = loaded(120, 30);
    let list = vec![
        session("bdtest-hkd.2", AgentStatus::Waiting),
        testutil::extra_session("bdtest-hkd.2", AgentStatus::Waiting, 2),
        session("bdtest-hkd.1", AgentStatus::Waiting),
    ];
    update(&mut app, Msg::Sessions(Arc::new(list)));
    select(&mut app, "bdtest-hkd.2");
    assert_eq!(selected_name(&app), "bdm-bdtest-hkd_2-2", "the newest");
    // The session rows are below the bead row: `n` goes to the first one.
    let visit = |app: &mut App, c: char| {
        press(app, c);
        (
            selected(app).to_owned(),
            session_row(app).map(str::to_owned),
        )
    };
    let at = |id: &str, row: Option<&str>| (id.to_owned(), row.map(str::to_owned));
    assert_eq!(
        visit(&mut app, 'n'),
        at("bdtest-hkd.2", Some("bdm-bdtest-hkd_2"))
    );
    assert_eq!(
        visit(&mut app, 'n'),
        at("bdtest-hkd.2", Some("bdm-bdtest-hkd_2-2"))
    );
    assert_eq!(visit(&mut app, 'n'), at("bdtest-hkd.1", None));
    assert_eq!(
        visit(&mut app, 'N'),
        at("bdtest-hkd.2", Some("bdm-bdtest-hkd_2-2"))
    );
    // From the bead row, `N` goes to the rows above the bead.
    press(&mut app, 'k');
    press(&mut app, 'k');
    assert_eq!(visit(&mut app, 'N'), at("bdtest-hkd.1", None));
}

fn start_options(cmds: &[Cmd]) -> Option<(String, StartOptions)> {
    cmds.iter().find_map(|c| match c {
        Cmd::StartAgent { bead, options, .. } => Some((bead.to_string(), options.clone())),
        _ => None,
    })
}

#[test]
fn a_second_agent_needs_a_confirmation() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.2");
    assert!(press_start(&mut app).is_empty());
    assert!(matches!(
        app.overlay,
        Some(Overlay::ConfirmStart { ref choice, .. }) if choice.worktree.is_none()
    ));
    assert!(press(&mut app, 'x').is_empty(), "other keys do nothing");
    let cmds = press(&mut app, 'y');
    let expected = StartOptions {
        size: app.pane_size(),
        worktree: None,
        allow_more: true,
        agent: Some("claude".to_owned()),
        no_wrapper: false,
        branch: None,
        no_prompt: false,
        project_prompt: None,
        model: None,
        effort: None,
        caller: None,
        promotion: None,
        stage_confirmed: false,
        paths: None,
        no_earlier_work: false,
        unlock: false,
        slot: None,
        voyage: None,
        run: None,
    };
    assert_eq!(
        start_options(&cmds),
        Some(("bdtest-hkd.2".to_owned(), expected))
    );
    assert_eq!(flash_text(&app), "Starting Claude Code on bdtest-hkd.2…");
    assert!(press_start(&mut app).is_empty());
    assert_eq!(flash_text(&app), "The agent on bdtest-hkd.2 is starting.");

    // The new session becomes the selected session.
    let started = testutil::extra_session("bdtest-hkd.2", AgentStatus::Starting, 2);
    update(
        &mut app,
        Msg::AgentStarted {
            view: Box::new(started),
            warnings: Vec::new(),
        },
    );
    assert!(app.starting.is_empty());
    assert_eq!(selected_name(&app), "bdm-bdtest-hkd_2-2");
    assert_eq!(app.session_position(), Some((2, 2)));
    assert_eq!(
        flash_text(&app),
        "The agent on bdtest-hkd.2 started in bdm-bdtest-hkd_2-2 on the branch bead/bdtest-hkd.2-2."
    );

    press(&mut app, 'w');
    assert!(matches!(
        app.overlay,
        Some(Overlay::ConfirmStart { ref choice, .. }) if choice.worktree == Some(false)
    ));
    let cmds = update(&mut app, key(KeyCode::Enter));
    let options = start_options(&cmds).map(|(_, o)| o);
    assert_eq!(
        options.map(|o| (o.worktree, o.allow_more)),
        Some((Some(false), true))
    );
    assert_eq!(
        flash_text(&app),
        "Starting an agent on bdtest-hkd.2 in the project root…"
    );
}

#[test]
fn w_starts_an_agent_in_the_project_root() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-k2m.1");
    let cmds = press(&mut app, 'w');
    let options = start_options(&cmds).map(|(_, o)| o);
    assert_eq!(
        options.map(|o| (o.worktree, o.allow_more)),
        Some((Some(false), false))
    );
    assert!(app.overlay.is_none());
}

#[tokio::test]
async fn start_next_ready_bead() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-k2m");
    press(&mut app, 'h');
    select(&mut app, "bdtest-hkd.2");
    let cmds = press(&mut app, 'S');
    assert!(cmds.contains(&Cmd::LoadReady));
    assert_eq!(flash_text(&app), "Looking for the next ready bead…");

    // The ready beads: two epics, a bead with a live agent, a bead with an
    // assignee, then the bead for the agent.
    let mut all = beads();
    let mut taken = beadmux_beads::fake::bead("bdtest-b0b", "Taken by bob");
    taken.assignee = Some("bob".to_owned());
    all.push(taken);
    let client = FakeBeadsClient::with_beads(all.clone());
    update(&mut app, Msg::BeadsLoaded(Ok(all)));
    let ready = client.ready().await.unwrap_or_default();
    let ids: Vec<&str> = ready.iter().map(|b| b.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "bdtest-hkd",
            "bdtest-b0b",
            "bdtest-hkd.1",
            "bdtest-k2m",
            "bdtest-k2m.1"
        ]
    );
    let cmds = update(&mut app, Msg::ReadyLoaded(Ok(ready.clone())));
    let (bead, options) = start_options(&cmds).unwrap_or_default();
    assert_eq!(bead, "bdtest-k2m.1");
    assert_eq!((options.worktree, options.allow_more), (None, false));
    assert_eq!(selected(&app), "bdtest-k2m.1", "the collapsed parent opens");
    assert_eq!(app.view, PanelView::Agent);

    // A starting bead is skipped too.
    let cmds = update(&mut app, Msg::ReadyLoaded(Ok(ready)));
    assert!(start_options(&cmds).is_none());
    assert_eq!(flash_text(&app), "No ready bead without an agent.");

    let error = BeadsError::Closed;
    update(&mut app, Msg::ReadyLoaded(Err(error)));
    assert!(matches!(
        &app.overlay,
        Some(Overlay::Error { title, .. }) if title == "Cannot get the ready beads"
    ));
}

#[test]
fn desktop_notification_when_an_agent_waits() {
    let mut init = testutil::init(120, 30);
    init.ui.desktop_notify = true;
    let mut app = App::new(init);
    update(&mut app, Msg::BeadsLoaded(Ok(beads())));
    let notify = |cmds: &[Cmd]| cmds.iter().any(|c| matches!(c, Cmd::Notify { .. }));
    assert!(!notify(&update(&mut app, Msg::Sessions(sessions()))));
    update(&mut app, Msg::Sessions(sessions_without_waiting()));
    let cmds = update(&mut app, Msg::Sessions(sessions()));
    assert!(cmds.contains(&Cmd::Notify {
        title: "bdm · demo".to_owned(),
        body: "bdtest-hkd.1 waits for input: Login form".to_owned(),
    }));
    assert!(cmds.contains(&Cmd::Bell));

    update(&mut app, Msg::Sessions(sessions_without_waiting()));
    let mut list = sessions().as_ref().clone();
    list.push(session("bdtest-k2m.1", AgentStatus::Waiting));
    list.push(testutil::extra_session(
        "bdtest-k2m.1",
        AgentStatus::Waiting,
        2,
    ));
    let cmds = update(&mut app, Msg::Sessions(Arc::new(list)));
    assert!(cmds.contains(&Cmd::Notify {
        title: "bdm · demo".to_owned(),
        body: "bdtest-hkd.1, bdtest-k2m.1 wait for input.".to_owned(),
    }));

    let mut quiet = loaded(120, 30);
    update(&mut quiet, Msg::Sessions(sessions_without_waiting()));
    let cmds = update(&mut quiet, Msg::Sessions(sessions()));
    assert!(cmds.contains(&Cmd::Bell));
    assert!(!notify(&cmds), "desktop_notify is false by default");
}

#[test]
fn input_queues_go_when_their_session_ends() {
    let mut app = loaded(120, 30);
    let drops = |cmds: &[Cmd]| -> Vec<String> {
        cmds.iter()
            .filter_map(|c| match c {
                Cmd::DropInputQueue(name) => Some(name.clone()),
                _ => None,
            })
            .collect()
    };
    assert!(drops(&update(&mut app, Msg::Sessions(sessions()))).is_empty());
    let list = vec![
        session("bdtest-hkd.2", AgentStatus::Running),
        session("bdtest-hkd.1", AgentStatus::Exited { code: Some(0) }),
    ];
    let cmds = update(&mut app, Msg::Sessions(Arc::new(list)));
    assert_eq!(drops(&cmds), ["bdm-bdtest-hkd_1"]);
    let cmds = update(&mut app, Msg::Sessions(Arc::new(Vec::new())));
    assert_eq!(drops(&cmds), ["bdm-bdtest-hkd_2"]);
}

fn help_scroll(app: &App) -> usize {
    match app.overlay {
        Some(Overlay::Help { scroll, .. }) => scroll,
        _ => usize::MAX,
    }
}

fn help_query(app: &App) -> &str {
    match &app.overlay {
        Some(Overlay::Help { query, .. }) => query.value(),
        _ => panic!("the help is not open"),
    }
}

#[test]
fn help_scrolls_when_it_does_not_fit() {
    let mut app = loaded(110, 20);
    press(&mut app, '?');
    update(&mut app, key(KeyCode::Tab));
    let max = help::max_scroll(&app, "", true);
    let page = help::visible_rows(app.screen) - 1;
    assert!(max > page);
    update(&mut app, key(KeyCode::Down));
    update(&mut app, key(KeyCode::Down));
    assert_eq!(help_scroll(&app), 2);
    update(&mut app, key(KeyCode::Up));
    assert_eq!(help_scroll(&app), 1);
    update(&mut app, key(KeyCode::End));
    assert_eq!(help_scroll(&app), max);
    update(&mut app, key(KeyCode::Down));
    assert_eq!(help_scroll(&app), max, "the scroll stops at the end");
    update(&mut app, key(KeyCode::PageUp));
    assert_eq!(help_scroll(&app), max - page);
    update(&mut app, key(KeyCode::Home));
    assert_eq!(help_scroll(&app), 0);
    update(&mut app, key(KeyCode::PageDown));
    assert_eq!(help_scroll(&app), page);
    press(&mut app, '?');
    assert!(app.overlay.is_none());

    let mut tall = loaded(110, 150);
    press(&mut tall, '?');
    assert_eq!(help::max_scroll(&tall, "", false), 0);
    update(&mut tall, key(KeyCode::Down));
    assert_eq!(help_scroll(&tall), 0);
}

#[test]
fn help_search_goes_to_the_first_match() {
    let mut app = loaded(110, 20);
    press(&mut app, '?');
    type_text(&mut app, "t s");
    assert_eq!(
        help_query(&app),
        "t s",
        "letters and spaces go to the search"
    );
    update(&mut app, ctrl('u'));
    update(&mut app, key(KeyCode::Home));
    type_text(&mut app, "coordinated");
    let first = help::build(&app, "coordinated", false).first_match.unwrap();
    assert!(
        help_scroll(&app) <= first,
        "the first match is on the screen"
    );
    update(&mut app, ctrl('u'));
    assert_eq!(help_query(&app), "", "ctrl-u clears the search");
    let visible = help::visible_rows(app.screen);
    let shows = |app: &App, query: &str| {
        let first = help::build(app, query, false).first_match.unwrap();
        let scroll = help_scroll(app);
        (scroll..scroll + visible).contains(&first)
    };
    update(&mut app, key(KeyCode::Home));
    assert!(!shows(&app, "worktree"), "the match is below");
    type_text(&mut app, "worktree");
    assert!(shows(&app, "worktree"));
    let scroll = help_scroll(&app);
    assert!(scroll > 0);
    update(&mut app, key(KeyCode::Backspace));
    assert_eq!(help_query(&app), "worktre");
    assert_eq!(
        help_scroll(&app),
        scroll,
        "a visible match keeps the scroll"
    );
    update(&mut app, ctrl('u'));
    update(&mut app, key(KeyCode::Home));
    update(&mut app, Msg::Paste("quit\n".to_owned()));
    assert_eq!(help_query(&app), "quit ", "a paste goes to the search");
    assert!(shows(&app, "quit"));
    update(&mut app, key(KeyCode::Enter));
    assert!(app.overlay.is_none(), "enter closes the help");
    press(&mut app, '?');
    assert_eq!(help_query(&app), "", "the help opens with an empty search");
}

#[test]
fn shift_enter_in_the_focus_goes_as_s_enter() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.1");
    update(&mut app, key(KeyCode::Enter));
    let shift_enter = Msg::Key(crossterm::event::KeyEvent::new(
        KeyCode::Enter,
        crossterm::event::KeyModifiers::SHIFT,
    ));
    let cmds = update(&mut app, shift_enter);
    assert_eq!(inputs(&cmds), [key_input("S-Enter")]);
}

fn form(app: &App) -> &BeadForm {
    match &app.overlay {
        Some(Overlay::BeadForm(form)) => form,
        other => panic!("no bead form: {other:?}"),
    }
}

/// Presses `Tab` until the field is active.
fn go_to(app: &mut App, field: FormField) {
    for _ in 0..FormField::ALL.len() {
        if form(app).field == field {
            return;
        }
        update(app, key(KeyCode::Tab));
    }
    panic!("no field {field:?}");
}

fn parent_of_form(app: &App) -> Option<&str> {
    form(app).parent_choice().map(|c| c.id.as_str())
}

fn create_cmds(cmds: &[Cmd]) -> Vec<NewBead> {
    cmds.iter()
        .filter_map(|c| match c {
            Cmd::CreateBead(bead) => Some(bead.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn new_bead_form_creates_a_bead_next_to_the_selection() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.1");
    assert!(press(&mut app, '+').is_empty());
    assert_eq!(form(&app).field, FormField::Title);
    assert_eq!(parent_of_form(&app), Some("bdtest-hkd"), "a sibling");

    let cmds = update(&mut app, key(KeyCode::Enter));
    assert!(create_cmds(&cmds).is_empty(), "the title is required");
    assert_eq!(flash_text(&app), "Type a title for the new bead.");

    // Keys such as q and j are text in a text field.
    let cmds = type_text(&mut app, "Fix the login, quickly");
    assert!(!cmds.contains(&Cmd::Quit));
    update(&mut app, key(KeyCode::Tab));
    assert_eq!(form(&app).field, FormField::Description);
    update(&mut app, Msg::Paste(" Line one\r\nline two \n".to_owned()));
    // Tab selects the text fields, then the fields of the right column.
    for field in [FormField::Design, FormField::Acceptance, FormField::Notes] {
        update(&mut app, key(KeyCode::Tab));
        assert_eq!(form(&app).field, field);
    }
    update(&mut app, key(KeyCode::Tab));
    assert_eq!(form(&app).field, FormField::Type);
    press(&mut app, 'b');
    update(&mut app, key(KeyCode::Tab));
    press(&mut app, '0');
    update(&mut app, key(KeyCode::Right));
    press(&mut app, '7');
    assert_eq!((form(&app).issue_type(), form(&app).priority), ("bug", 1));
    update(&mut app, key(KeyCode::Tab));
    update(&mut app, key(KeyCode::Left));
    assert_eq!(parent_of_form(&app), None);
    update(&mut app, key(KeyCode::Left));
    assert_eq!(parent_of_form(&app), Some("bdtest-hkd.1"));
    update(&mut app, key(KeyCode::Right));
    update(&mut app, key(KeyCode::Right));
    assert_eq!(parent_of_form(&app), Some("bdtest-hkd"));
    update(&mut app, key(KeyCode::Down));
    assert_eq!(form(&app).field, FormField::Assignee);
    type_text(&mut app, " alice ");
    go_to(&mut app, FormField::Labels);
    assert_eq!(form(&app).field, FormField::Labels);
    update(&mut app, Msg::Paste("ui, ,backend\n,ui".to_owned()));
    assert_eq!(form(&app).labels.value(), "ui, ,backend ,ui");

    let cmds = update(&mut app, key(KeyCode::Enter));
    assert_eq!(
        create_cmds(&cmds),
        [NewBead {
            title: "Fix the login, quickly".to_owned(),
            issue_type: "bug".to_owned(),
            priority: 1,
            parent: Some(id("bdtest-hkd")),
            description: "Line one\nline two".to_owned(),
            assignee: "alice".to_owned(),
            labels: vec!["backend".to_owned(), "ui".to_owned()],
            ..NewBead::default()
        }]
    );
    assert!(app.overlay.is_none());
    assert_eq!(
        flash_text(&app),
        "Creating the bead \"Fix the login, quickly\"…"
    );

    press(&mut app, '+');
    type_text(&mut app, "x");
    update(&mut app, key(KeyCode::BackTab));
    assert_eq!(
        form(&app).field,
        FormField::Labels,
        "the order wraps around"
    );
    let cmds = update(&mut app, key(KeyCode::Esc));
    assert!(app.overlay.is_none(), "esc cancels the form");
    assert!(create_cmds(&cmds).is_empty());
}

fn key_with(code: KeyCode, modifiers: crossterm::event::KeyModifiers) -> Msg {
    Msg::Key(crossterm::event::KeyEvent::new(code, modifiers))
}

#[test]
fn new_bead_description_has_more_lines() {
    use crossterm::event::KeyModifiers;

    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.1");
    press(&mut app, '+');
    update(&mut app, Msg::Paste("Title\nwith a break".to_owned()));
    assert_eq!(form(&app).title.value(), "Title with a break");
    // Ctrl-j in the title does not add a line.
    update(
        &mut app,
        key_with(KeyCode::Char('j'), KeyModifiers::CONTROL),
    );
    assert_eq!(form(&app).field, FormField::Title);

    update(&mut app, key(KeyCode::Tab));
    assert_eq!(form(&app).field, FormField::Description);
    type_text(&mut app, "one");
    update(
        &mut app,
        key_with(KeyCode::Char('j'), KeyModifiers::CONTROL),
    );
    type_text(&mut app, "two");
    update(&mut app, key_with(KeyCode::Enter, KeyModifiers::SHIFT));
    type_text(&mut app, "three");
    update(&mut app, key_with(KeyCode::Enter, KeyModifiers::ALT));
    type_text(&mut app, "four");
    assert_eq!(form(&app).description.value(), "one\ntwo\nthree\nfour");

    // The arrows move between the lines, and from the first line to the
    // field above.
    for _ in 0..3 {
        update(&mut app, key(KeyCode::Up));
    }
    assert_eq!(form(&app).field, FormField::Description);
    update(&mut app, key(KeyCode::Up));
    assert_eq!(form(&app).field, FormField::Title);
    update(&mut app, key(KeyCode::Down));
    update(&mut app, key(KeyCode::End));
    update(&mut app, key(KeyCode::Delete));
    assert_eq!(form(&app).description.value(), "onetwo\nthree\nfour");
    for _ in 0..2 {
        update(&mut app, key(KeyCode::Down));
    }
    assert_eq!(form(&app).field, FormField::Description);
    update(&mut app, key(KeyCode::Down));
    assert_eq!(form(&app).field, FormField::Design, "the last line");

    // The other multi-line fields also have more lines.
    type_text(&mut app, "plan");
    update(&mut app, key_with(KeyCode::Enter, KeyModifiers::SHIFT));
    type_text(&mut app, "b");
    update(&mut app, key(KeyCode::Tab));
    update(&mut app, Msg::Paste("x\ny".to_owned()));
    update(&mut app, key(KeyCode::Tab));
    type_text(&mut app, "n");
    update(
        &mut app,
        key_with(KeyCode::Char('j'), KeyModifiers::CONTROL),
    );

    let cmds = update(&mut app, key(KeyCode::Enter));
    let created = create_cmds(&cmds);
    assert_eq!(created.len(), 1, "enter creates the bead");
    assert_eq!(created[0].description, "onetwo\nthree\nfour");
    assert_eq!(
        (
            created[0].design.as_str(),
            created[0].acceptance_criteria.as_str(),
            created[0].notes.as_str()
        ),
        ("plan\nb", "x\ny", "n")
    );
}

#[test]
fn alt_arrows_move_the_cursor_by_paragraphs_in_the_form() {
    use crossterm::event::KeyModifiers;

    let alt = KeyModifiers::ALT;
    let mut app = loaded(120, 30);
    press(&mut app, '+');
    update(&mut app, key(KeyCode::Tab));
    update(&mut app, Msg::Paste("one\ntwo\n\nthree".to_owned()));
    update(&mut app, key_with(KeyCode::Up, alt));
    type_text(&mut app, "a");
    update(&mut app, key_with(KeyCode::Up, alt));
    update(&mut app, key_with(KeyCode::Up, alt));
    type_text(&mut app, "b");
    update(&mut app, key_with(KeyCode::Down, alt));
    type_text(&mut app, "c");
    assert_eq!(form(&app).description.value(), "bone\ntwoc\n\nathree");

    update(&mut app, key_with(KeyCode::Up, alt));
    update(&mut app, key_with(KeyCode::Up, alt));
    assert_eq!(form(&app).field, FormField::Title, "no paragraph above");
    update(&mut app, key(KeyCode::Tab));
    update(&mut app, key_with(KeyCode::Down, alt));
    update(&mut app, key_with(KeyCode::Down, alt));
    assert_eq!(form(&app).field, FormField::Description);
    update(&mut app, key_with(KeyCode::Down, alt));
    assert_eq!(form(&app).field, FormField::Design, "no paragraph below");
}

#[test]
fn new_bead_form_defaults_follow_the_selection() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-k2m");
    press(&mut app, '+');
    assert_eq!(
        parent_of_form(&app),
        Some("bdtest-k2m"),
        "a child of the epic"
    );
    assert_eq!((form(&app).issue_type(), form(&app).priority), ("task", 2));
    update(&mut app, key(KeyCode::Esc));

    select(&mut app, "bdtest-q7d");
    press(&mut app, '+');
    assert_eq!(parent_of_form(&app), None, "a root bead");
    assert_eq!(form(&app).parents.len(), 1);

    let mut empty = App::new(testutil::init(120, 30));
    update(&mut empty, Msg::BeadsLoaded(Ok(Vec::new())));
    press(&mut empty, '+');
    go_to(&mut empty, FormField::Parent);
    update(&mut empty, key(KeyCode::Right));
    assert_eq!(parent_of_form(&empty), None, "no bead can be the parent");
}

#[test]
fn created_bead_is_selected_after_the_reload() {
    let mut app = loaded(120, 30);
    let mut new = NewBead::task("Reset password");
    new.parent = Some(id("bdtest-k2m"));
    let created = Msg::BeadCreated(new.clone(), Ok(id("bdtest-k2m.2")));
    let cmds = update(&mut app, created);
    assert!(cmds.contains(&Cmd::ReloadBeads));
    assert_eq!(flash_text(&app), "Created bdtest-k2m.2.");
    assert_eq!(selected(&app), "bdtest-hkd");

    let mut list = beads();
    let mut child = beadmux_beads::fake::bead("bdtest-k2m.2", "Reset password");
    child.parent = Some(id("bdtest-k2m"));
    list.push(child.clone());
    update(&mut app, Msg::BeadsLoaded(Ok(list.clone())));
    assert_eq!(selected(&app), "bdtest-k2m.2");
    update(&mut app, Msg::BeadsLoaded(Ok(list.clone())));
    select(&mut app, "bdtest-hkd");
    update(&mut app, Msg::BeadsLoaded(Ok(list.clone())));
    assert_eq!(
        selected(&app),
        "bdtest-hkd",
        "only the first reload selects"
    );

    // A filter can hide the new bead.
    press(&mut app, 'A');
    update(&mut app, Msg::BeadCreated(new, Ok(id("bdtest-k2m.3"))));
    let mut hidden = child;
    hidden.id = id("bdtest-k2m.3");
    list.push(hidden);
    update(&mut app, Msg::BeadsLoaded(Ok(list)));
    assert_eq!(selected(&app), "bdtest-hkd");
    assert_eq!(
        flash_text(&app),
        "Created bdtest-k2m.3. The filter hides it."
    );
}

#[test]
fn failed_create_keeps_the_values_for_the_next_form() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-q7d");
    let new = NewBead {
        title: "Dark mode toggle".to_owned(),
        issue_type: "feature".to_owned(),
        priority: 3,
        parent: Some(id("bdtest-hkd")),
        description: "In the header\nnext to the logo".to_owned(),
        design: "A CSS variable".to_owned(),
        acceptance_criteria: "The toggle works".to_owned(),
        notes: "See the mockup".to_owned(),
        assignee: "alice".to_owned(),
        labels: vec!["theme".to_owned(), "ui".to_owned()],
        metadata: [("bdm_promote".to_owned(), "none".to_owned())].into(),
    };
    let cmds = update(
        &mut app,
        Msg::BeadCreated(new.clone(), Err("bd: database is locked".to_owned())),
    );
    assert!(!cmds.contains(&Cmd::ReloadBeads));
    assert!(matches!(
        &app.overlay,
        Some(Overlay::Error { title, body })
            if title == "Cannot create the bead" && body.starts_with("bd: database is locked")
    ));
    update(&mut app, key(KeyCode::Esc));

    press(&mut app, '+');
    let shown = form(&app);
    assert_eq!(shown.title.value(), "Dark mode toggle");
    assert_eq!(shown.description.value(), "In the header\nnext to the logo");
    assert_eq!(
        (
            shown.design.value(),
            shown.acceptance.value(),
            shown.notes.value()
        ),
        (
            "A CSS variable".to_owned(),
            "The toggle works".to_owned(),
            "See the mockup".to_owned()
        )
    );
    assert_eq!(
        (shown.assignee.value(), shown.labels.value()),
        ("alice", "theme, ui")
    );
    assert_eq!((shown.issue_type(), shown.priority), ("feature", 3));
    assert_eq!(parent_of_form(&app), Some("bdtest-hkd"));
    let cmds = update(&mut app, key(KeyCode::Enter));
    assert_eq!(create_cmds(&cmds), [new]);

    press(&mut app, '+');
    assert_eq!(form(&app).title.value(), "", "the values are used once");
}

fn edit_of(cmds: &[Cmd]) -> Option<(BeadId, BeadEdit)> {
    bead_cmds(cmds).into_iter().find_map(|a| match a {
        BeadAction::Edit { bead, edit } => Some((bead, *edit)),
        _ => None,
    })
}

fn target_of_form(app: &App) -> Option<&str> {
    form(app).target.as_ref().map(|t| t.id.as_str())
}

#[test]
fn edit_form_shows_the_bead_and_sends_only_the_changes() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.2");
    assert!(press(&mut app, 'e').is_empty());
    assert_eq!(target_of_form(&app), Some("bdtest-hkd.2"));
    let shown = form(&app);
    assert_eq!(shown.field, FormField::Title);
    assert_eq!(shown.title.value(), "Session store");
    assert_eq!((shown.issue_type(), shown.priority), ("task", 2));
    assert_eq!(shown.status_choice(), BeadStatus::InProgress);
    assert!(shown.description.value().starts_with("Store the sessions"));
    assert_eq!(
        (shown.assignee.value(), shown.labels.value()),
        ("alice", "backend")
    );
    assert_eq!(parent_of_form(&app), Some("bdtest-hkd"));
    assert_eq!(form(&app).parents.len(), 1, "the epic is a root bead");

    let cmds = update(&mut app, key(KeyCode::Enter));
    assert_eq!(edit_of(&cmds), None);
    assert!(app.overlay.is_none());
    assert_eq!(flash_text(&app), "No change to bdtest-hkd.2.");

    press(&mut app, 'e');
    type_text(&mut app, " v2");
    go_to(&mut app, FormField::Notes);
    type_text(&mut app, "Use redis 7");
    update(&mut app, key(KeyCode::Tab));
    press(&mut app, 'b');
    go_to(&mut app, FormField::Priority);
    press(&mut app, '1');
    update(&mut app, key(KeyCode::Tab));
    update(&mut app, key(KeyCode::Right));
    assert_eq!(parent_of_form(&app), None);
    update(&mut app, key(KeyCode::Tab));
    update(&mut app, ctrl('u'));
    go_to(&mut app, FormField::Labels);
    type_text(&mut app, ", auth");
    let cmds = update(&mut app, key(KeyCode::Enter));
    assert_eq!(
        edit_of(&cmds),
        Some((
            id("bdtest-hkd.2"),
            BeadEdit {
                title: Some("Session store v2".to_owned()),
                issue_type: Some("bug".to_owned()),
                priority: Some(1),
                parent: Some(None),
                notes: Some("Use redis 7".to_owned()),
                assignee: Some(String::new()),
                labels: Some(vec!["auth".to_owned(), "backend".to_owned()]),
                ..BeadEdit::default()
            }
        ))
    );
    assert!(app.overlay.is_none());
    assert_eq!(flash_text(&app), "Changing bdtest-hkd.2…");

    // The title is required, and esc cancels.
    press(&mut app, 'e');
    update(&mut app, ctrl('u'));
    update(&mut app, key(KeyCode::Tab));
    let cmds = update(&mut app, key(KeyCode::Enter));
    assert_eq!(edit_of(&cmds), None);
    assert_eq!(form(&app).field, FormField::Title);
    assert_eq!(flash_text(&app), "Type a title for the bead.");
    update(&mut app, key(KeyCode::Tab));
    update(&mut app, Msg::Paste("Changed\ntext".to_owned()));
    let cmds = update(&mut app, key(KeyCode::Esc));
    assert!(app.overlay.is_none());
    assert_eq!(edit_of(&cmds), None);
}

#[test]
fn the_form_sets_and_removes_the_promotion() {
    let mut list = beads();
    let bead = list
        .iter_mut()
        .find(|b| b.id == id("bdtest-hkd.2"))
        .unwrap();
    bead.metadata = [
        ("bdm_promote".to_owned(), "gone".to_owned()),
        ("bdm_feature_branch".to_owned(), "a b".to_owned()),
        ("other".to_owned(), "kept".to_owned()),
    ]
    .into();
    let mut app = loaded(120, 30);
    app.project.promote.stages = vec![Stage {
        name: "main".to_owned(),
        branch: "trunk".to_owned(),
        via: Via::Pr,
    }];
    update(&mut app, Msg::BeadsLoaded(Ok(list)));
    select(&mut app, "bdtest-hkd.2");
    press(&mut app, 'e');
    let shown = form(&app);
    assert_eq!(
        shown.promotes,
        ["inherit", "none", "review", "main", "gone"],
        "the value of the bead stays a choice"
    );
    assert_eq!(shown.promote, 4);

    // Values that do not change are not in the edit, also when they are bad.
    go_to(&mut app, FormField::Promote);
    update(&mut app, key(KeyCode::Left));
    let cmds = update(&mut app, key(KeyCode::Enter));
    let edit = |cmds: &[Cmd]| edit_of(cmds).expect("an edit").1;
    assert_eq!(
        edit(&cmds),
        BeadEdit {
            metadata: [("bdm_promote".to_owned(), Some("main".to_owned()))].into(),
            ..BeadEdit::default()
        }
    );

    press(&mut app, 'e');
    go_to(&mut app, FormField::Promote);
    update(&mut app, key(KeyCode::Right));
    assert_eq!(form(&app).promote, 0, "the choices wrap around");
    go_to(&mut app, FormField::Feature);
    update(&mut app, ctrl('u'));
    type_text(&mut app, "trunk");
    let cmds = update(&mut app, key(KeyCode::Enter));
    assert_eq!(edit_of(&cmds), None, "the branch of a stage");
    assert_eq!(form(&app).field, FormField::Feature);
    update(&mut app, ctrl('u'));
    let cmds = update(&mut app, key(KeyCode::Enter));
    assert_eq!(
        edit(&cmds).metadata,
        [
            ("bdm_promote".to_owned(), None),
            ("bdm_feature_branch".to_owned(), None),
        ]
        .into()
    );
}

#[test]
fn edit_form_offers_the_ancestors_as_the_parent() {
    let mut list = beads();
    let mut deep = beadmux_beads::fake::bead("bdtest-hkd.2.1", "Redis client");
    deep.parent = Some(id("bdtest-hkd.2"));
    deep.issue_type = "decision".to_owned();
    list.push(deep);
    let mut app = loaded(120, 30);
    update(&mut app, Msg::BeadsLoaded(Ok(list)));
    press(&mut app, 'L');
    select(&mut app, "bdtest-hkd.2.1");
    press(&mut app, 'e');
    let parents: Vec<&str> = form(&app).parents.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(parents, ["bdtest-hkd.2", "bdtest-hkd"]);
    assert_eq!(parent_of_form(&app), Some("bdtest-hkd.2"));
    assert_eq!(form(&app).issue_type(), "decision", "a type of the bead");

    go_to(&mut app, FormField::Type);
    update(&mut app, key(KeyCode::Right));
    assert_eq!(form(&app).issue_type(), "task");
    update(&mut app, key(KeyCode::Left));
    assert_eq!(form(&app).issue_type(), "decision");
    go_to(&mut app, FormField::Parent);
    update(&mut app, key(KeyCode::Left));
    assert_eq!(parent_of_form(&app), None);
    update(&mut app, key(KeyCode::Left));
    assert_eq!(parent_of_form(&app), Some("bdtest-hkd"));
    let cmds = update(&mut app, key(KeyCode::Enter));
    let parent = Some(Some(id("bdtest-hkd")));
    assert_eq!(
        edit_of(&cmds),
        Some((
            id("bdtest-hkd.2.1"),
            BeadEdit {
                parent,
                ..BeadEdit::default()
            }
        ))
    );

    select(&mut app, "bdtest-q7d");
    press(&mut app, 'e');
    assert!(form(&app).parents.is_empty(), "a root bead");
    assert_eq!(parent_of_form(&app), None);
    update(&mut app, key(KeyCode::Esc));

    // The project section is not a bead.
    update(&mut app, Msg::Sessions(with_project(AgentStatus::Idle)));
    press(&mut app, 'g');
    press(&mut app, 'k');
    assert!(app.project_selected());
    assert!(press(&mut app, 'e').is_empty());
    assert!(app.overlay.is_none());
}

fn status_edit(bead: &str, status: BeadStatus) -> Option<(BeadId, BeadEdit)> {
    Some((
        id(bead),
        BeadEdit {
            status: Some(status),
            ..BeadEdit::default()
        },
    ))
}

#[test]
fn edit_form_changes_the_status_of_a_bead_and_an_epic() {
    let mut app = loaded(120, 30);
    // The new bead form has no Status field: Tab goes from Type to Priority.
    press(&mut app, '+');
    assert!(!form(&app).has_field(FormField::Status));
    go_to(&mut app, FormField::Type);
    update(&mut app, key(KeyCode::Tab));
    assert_eq!(form(&app).field, FormField::Priority);
    update(&mut app, key(KeyCode::BackTab));
    assert_eq!(form(&app).field, FormField::Type);
    update(&mut app, key(KeyCode::Esc));

    // The edit form selects the status of the bead. Tab goes from Type to
    // Status, then to Priority.
    select(&mut app, "bdtest-hkd.2");
    press(&mut app, 'e');
    assert!(form(&app).has_field(FormField::Status));
    go_to(&mut app, FormField::Type);
    update(&mut app, key(KeyCode::Tab));
    assert_eq!(form(&app).field, FormField::Status);
    assert_eq!(form(&app).status_choice(), BeadStatus::InProgress);
    let status = |app: &mut App, code: KeyCode| {
        update(app, key(code));
        form(app).status_choice()
    };
    assert_eq!(status(&mut app, KeyCode::Right), BeadStatus::Blocked);
    assert_eq!(status(&mut app, KeyCode::Right), BeadStatus::Deferred);
    assert_eq!(status(&mut app, KeyCode::Right), BeadStatus::Open, "wraps");
    assert_eq!(status(&mut app, KeyCode::Left), BeadStatus::Deferred);
    assert_eq!(status(&mut app, KeyCode::Char('i')), BeadStatus::InProgress);
    let cmds = update(&mut app, key(KeyCode::Enter));
    assert_eq!(edit_of(&cmds), None, "the same status is no change");
    assert_eq!(flash_text(&app), "No change to bdtest-hkd.2.");

    press(&mut app, 'e');
    go_to(&mut app, FormField::Status);
    assert_eq!(status(&mut app, KeyCode::Char('b')), BeadStatus::Blocked);
    let cmds = update(&mut app, key(KeyCode::Enter));
    let blocked = status_edit("bdtest-hkd.2", BeadStatus::Blocked);
    assert_eq!(edit_of(&cmds), blocked);
    assert_eq!(flash_text(&app), "Changing bdtest-hkd.2…");

    // After a failure, the next form has the status of the change again.
    let (bead, edit) = blocked.clone().unwrap();
    let action = BeadAction::Edit {
        bead,
        edit: Box::new(edit),
    };
    let failed = Msg::BeadActionDone(action, Err("bd: database is locked".to_owned()));
    update(&mut app, failed);
    update(&mut app, key(KeyCode::Esc));
    press(&mut app, 'e');
    assert_eq!(form(&app).status_choice(), BeadStatus::Blocked);
    let cmds = update(&mut app, key(KeyCode::Enter));
    assert_eq!(edit_of(&cmds), blocked);

    // An epic.
    select(&mut app, "bdtest-hkd");
    press(&mut app, 'e');
    assert_eq!(form(&app).status_choice(), BeadStatus::Open);
    go_to(&mut app, FormField::Status);
    assert_eq!(status(&mut app, KeyCode::Char('d')), BeadStatus::Deferred);
    let cmds = update(&mut app, key(KeyCode::Enter));
    assert_eq!(
        edit_of(&cmds),
        status_edit("bdtest-hkd", BeadStatus::Deferred)
    );

    // A closed bead: `closed` is one more choice, and `open` reopens it.
    press(&mut app, 'a');
    select(&mut app, "bdtest-a91");
    press(&mut app, 'e');
    let statuses = &form(&app).statuses;
    assert_eq!(statuses.len(), STATUS_CHOICES.len() + 1);
    assert_eq!(statuses.last(), Some(&BeadStatus::Closed));
    assert_eq!(form(&app).status_choice(), BeadStatus::Closed);
    go_to(&mut app, FormField::Status);
    assert_eq!(status(&mut app, KeyCode::Right), BeadStatus::Open);
    let cmds = update(&mut app, key(KeyCode::Enter));
    assert_eq!(edit_of(&cmds), status_edit("bdtest-a91", BeadStatus::Open));
}

/// Runs the editor of the one `Cmd::OpenEditor` in `cmds`, as the main
/// loop does, and gives the result to `update`.
async fn run_editor(app: &mut App, editor: &Editor, cmds: &[Cmd]) {
    let [
        Cmd::OpenEditor {
            target,
            label,
            text,
        },
    ] = cmds
    else {
        panic!("no editor command: {cmds:?}");
    };
    let result = editor.edit(label, text).await;
    update(
        app,
        Msg::EditorClosed {
            target: *target,
            result,
        },
    );
}

#[tokio::test]
async fn ctrl_g_puts_the_text_of_the_editor_into_the_description() {
    let dir = tempfile::tempdir().unwrap();
    let body = r#"printf 'From the editor\n\nline two\n' > "$1""#;
    let editor = testutil::visual(dir.path(), testutil::fake_editor(dir.path(), "ed.sh", body));
    let text = "From the editor\n\nline two";
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.1");
    press(&mut app, '+');
    // In the title, Ctrl-g does nothing, and g is text.
    assert!(update(&mut app, ctrl('g')).is_empty());
    press(&mut app, 'g');
    assert_eq!(form(&app).title.value(), "g");
    update(&mut app, key(KeyCode::Tab));
    type_text(&mut app, "old text");
    let cmds = update(&mut app, ctrl('g'));
    assert_eq!(
        cmds,
        [Cmd::OpenEditor {
            target: EditorTarget::Form(FormField::Description),
            label: "new-description".to_owned(),
            text: "old text".to_owned(),
        }]
    );
    run_editor(&mut app, &editor, &cmds).await;
    assert_eq!(form(&app).description.value(), text);
    assert_eq!(
        form(&app).field,
        FormField::Description,
        "the form stays open"
    );
    // Ctrl-g also opens the other multi-line fields.
    go_to(&mut app, FormField::Acceptance);
    let cmds = update(&mut app, ctrl('g'));
    assert!(matches!(
        cmds.as_slice(),
        [Cmd::OpenEditor { target: EditorTarget::Form(FormField::Acceptance), label, .. }]
            if label == "new-acceptance criteria"
    ));
    run_editor(&mut app, &editor, &cmds).await;
    assert_eq!(form(&app).acceptance.value(), text);
    // In a one-line field of the right column, Ctrl-g does nothing.
    go_to(&mut app, FormField::Assignee);
    assert!(update(&mut app, ctrl('g')).is_empty());
    let cmds = update(&mut app, key(KeyCode::Enter));
    assert_eq!(create_cmds(&cmds)[0].description, text);
    assert_eq!(create_cmds(&cmds)[0].acceptance_criteria, text);

    select(&mut app, "bdtest-hkd.2");
    press(&mut app, 'e');
    update(&mut app, key(KeyCode::Tab));
    let cmds = update(&mut app, ctrl('g'));
    assert!(matches!(
        cmds.as_slice(),
        [Cmd::OpenEditor { label, text, .. }]
            if label == "bdtest-hkd.2-description" && text.starts_with("Store the sessions")
    ));
    run_editor(&mut app, &editor, &cmds).await;
    assert_eq!(form(&app).description.value(), text);
    let cmds = update(&mut app, key(KeyCode::Enter));
    let edit = BeadEdit {
        description: Some(text.to_owned()),
        ..BeadEdit::default()
    };
    assert_eq!(edit_of(&cmds), Some((id("bdtest-hkd.2"), edit)));
}

#[tokio::test]
async fn a_failed_editor_keeps_the_text_and_tells_why() {
    let dir = tempfile::tempdir().unwrap();
    let script = testutil::fake_editor(dir.path(), "fail.sh", r#"echo new > "$1"; exit 3"#);
    let failing = testutil::visual(dir.path(), script.clone());
    let quick = testutil::fake_editor(dir.path(), "quick.sh", "exit 0");
    let at_once = testutil::visual(dir.path(), quick);
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.2");
    press(&mut app, 'e');
    update(&mut app, key(KeyCode::Tab));
    let before = form(&app).description.value();
    let cmds = update(&mut app, ctrl('g'));
    run_editor(&mut app, &failing, &cmds).await;
    assert_eq!(form(&app).description.value(), before);
    assert_eq!(
        flash_text(&app),
        format!("The editor \"{script}\" exited with exit status: 3. The text did not change.")
    );
    let cmds = update(&mut app, ctrl('g'));
    run_editor(&mut app, &at_once, &cmds).await;
    assert_eq!(form(&app).description.value(), before);
    assert_eq!(flash_text(&app), editor::AT_ONCE_HINT);
}

#[test]
fn edit_reloads_after_a_success_and_keeps_the_values_after_a_failure() {
    let mut app = loaded(120, 30);
    // The selected bead loads its detail again at once.
    select(&mut app, "bdtest-q7d");
    let key_now = Some((clock(), 0));
    for bead in ["bdtest-hkd.2", "bdtest-hkd", "bdtest-k2m", "bdtest-a91"] {
        app.details.insert(
            id(bead),
            DetailEntry {
                key: key_now,
                ..DetailEntry::default()
            },
        );
    }
    let edit = BeadEdit {
        title: Some("Session cache".to_owned()),
        parent: Some(Some(id("bdtest-k2m"))),
        ..BeadEdit::default()
    };
    let action = BeadAction::Edit {
        bead: id("bdtest-hkd.2"),
        edit: Box::new(edit.clone()),
    };
    let cmds = update(&mut app, Msg::BeadActionDone(action.clone(), Ok(())));
    assert!(cmds.contains(&Cmd::ReloadBeads));
    assert_eq!(flash_text(&app), "Changed bdtest-hkd.2.");
    let stale = |app: &App, bead: &str| app.details[&id(bead)].key.is_none();
    assert!(stale(&app, "bdtest-hkd.2"));
    assert!(stale(&app, "bdtest-hkd"), "the old parent");
    assert!(stale(&app, "bdtest-k2m"), "the new parent");
    assert!(!stale(&app, "bdtest-a91"));

    let failed = Msg::BeadActionDone(action, Err("bd: database is locked".to_owned()));
    let cmds = update(&mut app, failed);
    assert!(!cmds.contains(&Cmd::ReloadBeads));
    assert!(matches!(
        &app.overlay,
        Some(Overlay::Error { title, body })
            if title == "Cannot change bdtest-hkd.2"
                && body.starts_with("bd: database is locked")
                && body.ends_with("Press e on bdtest-hkd.2 to open the form again with your values.")
    ));
    update(&mut app, key(KeyCode::Esc));

    select(&mut app, "bdtest-hkd.1");
    press(&mut app, 'e');
    assert_eq!(form(&app).title.value(), "Login form", "a different bead");
    update(&mut app, key(KeyCode::Esc));

    select(&mut app, "bdtest-hkd.2");
    press(&mut app, 'e');
    assert_eq!(form(&app).title.value(), "Session cache");
    assert_eq!(parent_of_form(&app), Some("bdtest-k2m"));
    assert_eq!(form(&app).parents.len(), 2);
    let cmds = update(&mut app, key(KeyCode::Enter));
    assert_eq!(edit_of(&cmds), Some((id("bdtest-hkd.2"), edit)));

    press(&mut app, 'e');
    assert_eq!(
        form(&app).title.value(),
        "Session store",
        "the values are used once"
    );
}

/// A project session: no bead, in the project root.
fn project_session(status: AgentStatus, minute: i64) -> SessionView {
    let mut view = session("", status);
    view.session.name = if minute == 0 {
        "bdm-root-demo".to_owned()
    } else {
        format!("bdm-root-demo-{minute}")
    };
    view.session.created_at += TimeDelta::minutes(minute);
    view.last_activity = view.session.created_at;
    view
}

fn with_project(status: AgentStatus) -> Arc<Vec<SessionView>> {
    let mut list = sessions().as_ref().clone();
    list.push(project_session(status, 0));
    Arc::new(list)
}

fn project_start(cmds: &[Cmd]) -> Option<((u16, u16), bool)> {
    cmds.iter().find_map(|c| match c {
        Cmd::StartProject {
            size,
            allow_more,
            agent: None,
            model: None,
            effort: None,
            unlock: false,
        } => Some((*size, *allow_more)),
        _ => None,
    })
}

#[test]
fn p_starts_a_project_session_and_selects_the_project_section() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-k2m.1");
    let cmds = press(&mut app, 'P');
    assert_eq!(project_start(&cmds), Some((app.pane_size(), false)));
    assert!(start_options(&cmds).is_none());
    assert!(app.project_selected());
    assert_eq!(selected(&app), "");
    assert_eq!(app.right_view(), PanelView::Agent);
    assert_eq!(flash_text(&app), "Starting an agent on the project root…");
    assert!(press(&mut app, 'P').is_empty());
    assert_eq!(
        flash_text(&app),
        "The agent on the project root is starting."
    );

    update(
        &mut app,
        Msg::AgentStarted {
            view: Box::new(project_session(AgentStatus::Starting, 0)),
            warnings: Vec::new(),
        },
    );
    assert!(!app.starting.contains(&PROJECT_ID));
    assert_eq!(selected_name(&app), "bdm-root-demo");
    assert_eq!(
        flash_text(&app),
        "The agent on the project root started in bdm-root-demo."
    );

    // A live project session: P, the start window and w ask before a
    // second start.
    update(&mut app, Msg::Sessions(with_project(AgentStatus::Idle)));
    select(&mut app, "bdtest-q7d");
    assert_eq!(project_start(&press(&mut app, 'P')), None);
    assert!(app.project_selected());
    assert!(matches!(
        &app.overlay,
        Some(Overlay::ConfirmStart { bead, .. }) if *bead == PROJECT_ID
    ));
    let cmds = press(&mut app, 'y');
    assert_eq!(project_start(&cmds), Some((app.pane_size(), true)));
    update(
        &mut app,
        Msg::AgentFailed {
            bead: PROJECT_ID.clone(),
            error: "boom".to_owned(),
        },
    );
    assert!(matches!(
        &app.overlay,
        Some(Overlay::Error { title, .. }) if title == "Cannot start an agent on the project root"
    ));
    update(&mut app, key(KeyCode::Esc));
    assert!(press_start(&mut app).is_empty());
    assert!(matches!(&app.overlay, Some(Overlay::ConfirmStart { .. })));
    update(&mut app, key(KeyCode::Esc));
    // A project session has no worktree, so `w` starts one as `P` does.
    assert!(press(&mut app, 'w').is_empty());
    assert!(matches!(&app.overlay, Some(Overlay::ConfirmStart { .. })));
    let cmds = press(&mut app, 'y');
    assert_eq!(project_start(&cmds), Some((app.pane_size(), true)));
}

#[test]
fn the_project_section_is_above_the_beads_and_takes_the_agent_keys() {
    let mut app = loaded(120, 30);
    update(&mut app, Msg::Sessions(with_project(AgentStatus::Running)));
    assert_eq!(selected(&app), "bdtest-hkd");
    press(&mut app, 'k');
    press(&mut app, 'k');
    assert!(app.activity_selected(), "Activity is above the beads");
    assert_eq!(app.selected_id(), None);
    press(&mut app, 'k');
    assert_eq!(selected_name(&app), "bdm-root-demo");
    press(&mut app, 'k');
    assert!(
        app.title_selected(),
        "the title row is above the session rows"
    );
    press(&mut app, 'k');
    assert!(app.title_selected(), "the title row is at the top");
    press(&mut app, 'j');
    assert_eq!(selected_name(&app), "bdm-root-demo");
    press(&mut app, 'j');
    assert!(app.activity_selected());
    press(&mut app, 'j');
    press(&mut app, 'j');
    assert_eq!(selected(&app), "bdtest-hkd");
    press(&mut app, 'G');
    assert_eq!(selected(&app), "bdtest-q7d");
    press(&mut app, 'g');
    assert!(app.title_selected());

    // Tree keys and bead actions do nothing on the project section.
    let rows = ids(&app);
    for c in ['h', 'l', ' ', 'c', 'm', 'C', 'o'] {
        assert!(press(&mut app, c).is_empty(), "key {c}");
        assert!(app.overlay.is_none(), "key {c}");
    }
    assert_eq!(ids(&app), rows);
    // The title row shows the project summary and has no agent.
    assert_eq!(app.right_view(), PanelView::Details);
    assert!(app.selected_session().is_none());
    update(&mut app, key(KeyCode::Tab));
    assert_eq!(
        flash_text(&app),
        "The title row has no agent. Select a project session below it."
    );
    assert!(update(&mut app, key(KeyCode::Enter)).is_empty());
    assert!(app.focus.is_none());
    assert!(press(&mut app, 'x').is_empty());
    assert!(app.overlay.is_none());

    // On a session row, Tab shows the same summary.
    press(&mut app, 'j');
    assert_eq!(app.right_view(), PanelView::Agent);
    update(&mut app, key(KeyCode::Tab));
    assert_eq!(app.right_view(), PanelView::Details);
    assert!(app.summary_visible());
    update(&mut app, key(KeyCode::Tab));
    assert_eq!(app.right_view(), PanelView::Agent);

    update(&mut app, key(KeyCode::Enter));
    assert_eq!(
        app.focus,
        Some(Focus {
            bead: PROJECT_ID.clone(),
            name: "bdm-root-demo".to_owned(),
        })
    );
    update(&mut app, ctrl('q'));
    assert!(press(&mut app, 'D').is_empty());
    assert_eq!(
        flash_text(&app),
        "The agent on the project root runs. Stop it with x before you remove it."
    );
    assert!(press(&mut app, 'x').is_empty());
    assert!(matches!(
        &app.overlay,
        Some(Overlay::ConfirmStop { bead, name }) if *bead == PROJECT_ID && name == "bdm-root-demo"
    ));
    let cmds = press(&mut app, 'y');
    assert_eq!(cmds, [Cmd::StopAgent("bdm-root-demo".to_owned())]);
    assert_eq!(flash_text(&app), "Stopping the agent on the project root…");

    // An exited project session keeps its row. Without a record, the
    // section shows the start row, and Enter opens the start window.
    update(
        &mut app,
        Msg::Sessions(with_project(AgentStatus::Exited { code: Some(0) })),
    );
    assert!(app.project_selected());
    update(&mut app, key(KeyCode::Enter));
    assert_eq!(
        flash_text(&app),
        "The agent on the project root exited. Press r to resume it."
    );
    let cmds = press(&mut app, 'r');
    assert!(
        cmds.iter()
            .any(|c| matches!(c, Cmd::ResumeAgent { name, .. } if name == "bdm-root-demo"))
    );
    // D removes the record of the exited project session.
    assert!(press(&mut app, 'D').is_empty());
    assert!(matches!(
        &app.overlay,
        Some(Overlay::ConfirmForget { bead, name }) if *bead == PROJECT_ID && name == "bdm-root-demo"
    ));
    let cmds = press(&mut app, 'y');
    assert_eq!(cmds, [Cmd::ForgetSession("bdm-root-demo".to_owned())]);
    assert_eq!(flash_text(&app), "Removing the agent on the project root…");
    update(&mut app, Msg::Sessions(sessions()));
    assert!(app.project_selected() && app.selected_session().is_none());
    assert_eq!(app.right_view(), PanelView::Agent);
    let load = Cmd::LoadModels("claude".to_owned());
    assert_eq!(update(&mut app, key(KeyCode::Enter)), [load]);
    assert_eq!(start_form(&app).row(), StartRow::Project);
    let cmds = update(&mut app, key(KeyCode::Enter));
    assert!(cmds.contains(&Cmd::StartProject {
        size: app.pane_size(),
        allow_more: false,
        agent: Some("claude".to_owned()),
        model: None,
        effort: None,
        unlock: false,
    }));
    assert!(app.overlay.is_none());
    press(&mut app, 'j');
    press(&mut app, 'j');
    press(&mut app, 'j');
    assert_eq!(selected(&app), "bdtest-hkd");
}

#[test]
fn the_project_section_has_a_title_row_and_a_row_for_each_project_session() {
    let mut app = loaded(120, 30);
    assert_eq!(app.project_window(), 0..1, "the start row");
    press(&mut app, 'k');
    press(&mut app, 'k');
    assert!(app.activity_selected() && !app.project_selected());
    press(&mut app, 'k');
    assert!(app.project_selected() && !app.title_selected());
    assert!(app.selected_session().is_none());
    press(&mut app, 'k');
    assert!(
        app.title_selected(),
        "k on the start row selects the title row"
    );
    press(&mut app, 'j');
    assert!(
        app.project_selected() && !app.title_selected(),
        "j on the title row selects the start row"
    );
    press(&mut app, 'j');
    assert!(
        app.activity_selected(),
        "j on the start row selects Activity"
    );
    press(&mut app, 'j');
    press(&mut app, 'j');
    assert_eq!(selected(&app), "bdtest-hkd");

    let mut list = with_project(AgentStatus::Running).as_ref().clone();
    list.push(project_session(AgentStatus::Waiting, 2));
    update(&mut app, Msg::Sessions(Arc::new(list)));
    assert_eq!(app.project_window(), 0..2);
    press(&mut app, 'k');
    press(&mut app, 'k');
    press(&mut app, 'k');
    assert_eq!(
        selected_name(&app),
        "bdm-root-demo-2",
        "k goes to the last row"
    );
    press(&mut app, 'k');
    assert_eq!(selected_name(&app), "bdm-root-demo");
    press(&mut app, 'k');
    assert!(
        app.title_selected(),
        "k on the first session row selects the title row"
    );
    assert_eq!(selected_name(&app), "", "the title row has no session");
    press(&mut app, 'k');
    assert!(app.title_selected(), "the title row is at the top");
    press(&mut app, 'j');
    assert_eq!(
        selected_name(&app),
        "bdm-root-demo",
        "j on the title row selects the first session row"
    );
    press(&mut app, 'j');
    assert_eq!(selected_name(&app), "bdm-root-demo-2");
    press(&mut app, 'j');
    assert!(app.activity_selected());
    press(&mut app, 'j');
    press(&mut app, 'j');
    assert_eq!(selected(&app), "bdtest-hkd");
    press(&mut app, 'g');
    assert!(app.title_selected(), "g selects the title row");
    update(&mut app, key(KeyCode::Home));
    assert!(app.title_selected(), "Home selects the title row");
    press(&mut app, 'j');
    assert_eq!(selected_name(&app), "bdm-root-demo");
}

#[test]
fn the_project_section_keeps_room_for_the_beads() {
    // The tree panel has 24 lines: the section uses at most 12.
    let mut app = loaded(120, 28);
    let mut list = sessions().as_ref().clone();
    list.extend((0..15).map(|i| project_session(AgentStatus::Idle, i)));
    update(&mut app, Msg::Sessions(Arc::new(list)));
    assert_eq!(
        app.project_window(),
        7..15,
        "the newest session is the current one, and its row shows"
    );
    press(&mut app, 'g');
    press(&mut app, 'j');
    assert_eq!(selected_name(&app), "bdm-root-demo");
    assert_eq!(app.project_window(), 0..8);
    assert_eq!(app.tree_height(), 24 - 12);
}

fn loads_summary(cmds: &[Cmd]) -> bool {
    cmds.contains(&Cmd::LoadSummary)
}

#[test]
fn the_summary_loads_when_it_opens_and_again_after_the_worktree_interval() {
    let mut app = loaded(120, 30);
    let at = |seconds: i64| Msg::Tick(clock() + TimeDelta::seconds(seconds));
    assert!(!loads_summary(&update(&mut app, at(0))), "a bead row");
    assert!(loads_summary(&press(&mut app, 'g')));
    assert!(app.summary.loading && app.summary.data.is_none());
    assert!(
        !loads_summary(&update(&mut app, at(6))),
        "one request at a time"
    );
    let git = Err("not a git repository".to_owned());
    assert!(!loads_summary(&update(&mut app, Msg::SummaryLoaded(git))));
    assert!(!app.summary.loading);
    assert!(matches!(&app.summary.data, Some(Err(e)) if e == "not a git repository"));
    // The interval starts when the data comes.
    assert!(!loads_summary(&update(&mut app, at(10))));
    assert!(loads_summary(&update(&mut app, at(11))));
    update(&mut app, Msg::SummaryLoaded(Err("again".to_owned())));

    // The start row shows the Agent view: the summary is closed. It loads
    // again at once when it opens.
    press(&mut app, 'j');
    assert_eq!(app.right_view(), PanelView::Agent);
    assert!(!loads_summary(&update(&mut app, at(30))));
    assert!(loads_summary(&update(&mut app, key(KeyCode::Tab))));
    assert!(app.summary_visible());
    update(&mut app, Msg::SummaryLoaded(Err("again".to_owned())));
    update(&mut app, key(KeyCode::Tab));
    assert!(loads_summary(&press(&mut app, 'k')), "the title row");
}

#[test]
fn enter_on_the_title_row_opens_the_right_panel_of_the_narrow_layout() {
    let mut app = loaded(80, 24);
    assert!(app.is_narrow());
    press(&mut app, 'g');
    assert!(app.title_selected());
    assert!(!app.summary_visible(), "the right panel is hidden");
    let cmds = update(&mut app, key(KeyCode::Enter));
    assert_eq!(app.panel, Panel::Right);
    assert!(app.summary_visible());
    assert!(loads_summary(&cmds));
    assert!(project_start(&cmds).is_none(), "Enter starts no agent");
    update(&mut app, key(KeyCode::Esc));
    assert_eq!(app.panel, Panel::Tree);

    // In the wide layout, the summary is on the screen already.
    update(&mut app, Msg::Resize(140, 40));
    assert!(app.summary_visible());
    assert!(update(&mut app, key(KeyCode::Enter)).is_empty());
}

#[test]
fn the_agent_keys_on_the_title_row_ask_for_a_session_row() {
    let mut app = loaded(120, 30);
    press(&mut app, 'g');
    // Without a project session, the start window starts one and selects
    // its row.
    let cmds = press_start(&mut app);
    assert!(cmds.contains(&Cmd::StartProject {
        size: app.pane_size(),
        allow_more: false,
        agent: Some("claude".to_owned()),
        model: None,
        effort: None,
        unlock: false,
    }));
    assert!(app.project_selected() && !app.title_selected());
    update(
        &mut app,
        Msg::AgentStarted {
            view: Box::new(project_session(AgentStatus::Running, 0)),
            warnings: Vec::new(),
        },
    );
    assert_eq!(selected_name(&app), "bdm-root-demo");

    press(&mut app, 'g');
    for c in ['f', 'r', 'D', ']'] {
        assert!(press(&mut app, c).is_empty(), "key {c}");
        assert!(app.overlay.is_none(), "key {c}");
        assert_eq!(
            flash_text(&app),
            "The title row has no agent. Select a project session below it.",
            "key {c}"
        );
    }
    assert!(app.title_selected());
}

#[test]
fn n_goes_to_a_waiting_project_session() {
    let mut app = loaded(120, 30);
    update(&mut app, Msg::Sessions(with_project(AgentStatus::Running)));
    let mut list = with_project(AgentStatus::Waiting).as_ref().clone();
    list.push(project_session(AgentStatus::Idle, 2));
    update(&mut app, Msg::Sessions(Arc::new(list)));
    assert_eq!(
        flash_text(&app),
        "The project root waits for input. Press n to go there."
    );
    select(&mut app, "bdtest-hkd.1");
    press(&mut app, 'n');
    assert!(
        app.project_selected(),
        "the search wraps to the project row"
    );
    assert_eq!(selected_name(&app), "bdm-root-demo");
    press(&mut app, 'n');
    assert_eq!(selected(&app), "bdtest-hkd.1");
    press(&mut app, 'N');
    assert!(app.project_selected());
    press(&mut app, ']');
    assert_eq!(selected_name(&app), "bdm-root-demo-2");
    assert_eq!(
        app.session_position(),
        Some((2, 2)),
        "[ and ] select the project sessions"
    );
    // The session rows are below the title row.
    press(&mut app, 'g');
    press(&mut app, 'n');
    assert_eq!(selected_name(&app), "bdm-root-demo");
    assert!(!app.title_selected());
}

/// A helper session of `owner` in the project root.
fn helper_session(status: AgentStatus, minute: i64, owner: &str) -> SessionView {
    let mut view = project_session(status, minute);
    view.session.owner = Some(owner.to_owned());
    view
}

/// The session names of the project section in the drawn order, with `+`
/// before the name of a helper row.
fn project_rows(app: &App) -> Vec<String> {
    app.project_sessions()
        .iter()
        .map(|row| {
            let mark = if row.helper { "+" } else { "" };
            format!("{mark}{}", row.view.session.name)
        })
        .collect()
}

#[test]
fn j_and_k_go_through_the_helper_rows_below_their_owner() {
    let mut app = loaded(120, 30);
    let mut list = sessions().as_ref().clone();
    list.extend([
        project_session(AgentStatus::Running, 0),
        project_session(AgentStatus::Idle, 1),
        helper_session(AgentStatus::Waiting, 2, "bdm-root-demo"),
        helper_session(AgentStatus::Idle, 3, "bdm-root-demo"),
    ]);
    update(&mut app, Msg::Sessions(Arc::new(list)));
    assert_eq!(
        project_rows(&app),
        [
            "bdm-root-demo",
            "+bdm-root-demo-2",
            "+bdm-root-demo-3",
            "bdm-root-demo-1"
        ]
    );

    press(&mut app, 'g');
    let mut down = Vec::new();
    for _ in 0..4 {
        press(&mut app, 'j');
        assert_eq!(app.project_row(), Some(ProjectRow::Session));
        down.push(selected_name(&app));
    }
    assert_eq!(
        down,
        [
            "bdm-root-demo",
            "bdm-root-demo-2",
            "bdm-root-demo-3",
            "bdm-root-demo-1"
        ],
        "j selects the rows in the drawn order"
    );
    press(&mut app, 'j');
    assert!(app.activity_selected());
    let mut up = Vec::new();
    for _ in 0..4 {
        press(&mut app, 'k');
        up.push(selected_name(&app));
    }
    down.reverse();
    assert_eq!(up, down, "k selects the rows in the opposite order");
    press(&mut app, 'k');
    assert!(app.title_selected());

    // On a helper row, the selected session of the section is the helper
    // session.
    press(&mut app, 'j');
    press(&mut app, 'j');
    assert_eq!(app.project_index(), Some(1));
    assert_eq!(
        app.session_for(&PROJECT_ID)
            .map(|s| s.session.name.as_str()),
        Some("bdm-root-demo-2")
    );
    assert_eq!(selected_name(&app), "bdm-root-demo-2");
    assert_eq!(app.session_position(), Some((2, 4)));
    assert_eq!(app.right_view(), PanelView::Agent);
    update(&mut app, key(KeyCode::Tab));
    assert!(app.summary_visible(), "Tab works on a helper row");
    update(&mut app, key(KeyCode::Tab));
    update(&mut app, key(KeyCode::Enter));
    assert_eq!(
        app.focus,
        Some(Focus {
            bead: PROJECT_ID.clone(),
            name: "bdm-root-demo-2".to_owned(),
        })
    );
    update(&mut app, ctrl('q'));
    assert!(press(&mut app, 'x').is_empty());
    assert!(matches!(
        &app.overlay,
        Some(Overlay::ConfirmStop { bead, name }) if *bead == PROJECT_ID && name == "bdm-root-demo-2"
    ));
    update(&mut app, key(KeyCode::Esc));

    // `]` and `[` follow the drawn order.
    press(&mut app, ']');
    assert_eq!(selected_name(&app), "bdm-root-demo-3");
    press(&mut app, ']');
    assert_eq!(selected_name(&app), "bdm-root-demo-1");
    press(&mut app, '[');
    assert_eq!(selected_name(&app), "bdm-root-demo-3");

    // `n` from the title row goes to the waiting helper session.
    press(&mut app, 'g');
    press(&mut app, 'n');
    assert_eq!(selected_name(&app), "bdm-root-demo-2");
    assert_eq!(app.project_index(), Some(1));
}

/// A branch review session (`bdm review --branch`) of the bead `bead_id`
/// with a detached worktree. It started `minute` minutes after the first
/// project session.
fn branch_review(
    name: &str,
    status: AgentStatus,
    minute: i64,
    bead_id: &str,
    owner: Option<&str>,
) -> SessionView {
    let mut view = project_session(status, minute);
    view.session.name = name.to_owned();
    view.session.bead_id = bead_id.to_owned();
    view.session.owner = owner.map(str::to_owned);
    view.session.branch_review = Some(beadmux_core::BranchReview {
        branch: format!("bead/{bead_id}"),
        base: "main".to_owned(),
        head_oid: "a".repeat(40),
    });
    view.session.worktree = Some(beadmux_core::Worktree {
        path: format!("/home/test/demo/.bdm/worktrees/{name}").into(),
        branch: String::new(),
        chosen: false,
    });
    view
}

#[test]
fn a_branch_review_has_a_row_in_the_project_section_and_takes_the_live_focus() {
    let mut app = loaded(120, 30);
    let mut list = sessions().as_ref().clone();
    list.extend([
        project_session(AgentStatus::Exited { code: Some(0) }, 0),
        branch_review(
            "bdm-review-bead-bdtest-hkd.1",
            AgentStatus::Running,
            1,
            "bdtest-hkd.1",
            None,
        ),
        branch_review(
            "bdm-review-bead-bdtest-hkd.2",
            AgentStatus::Idle,
            2,
            "bdtest-hkd.2",
            Some("bdm-root-demo"),
        ),
    ]);
    update(&mut app, Msg::Sessions(Arc::new(list)));
    // The review with an owner is below its owner. The review without an
    // owner comes after the project sessions.
    assert_eq!(
        project_rows(&app),
        [
            "bdm-root-demo",
            "+bdm-review-bead-bdtest-hkd.2",
            "bdm-review-bead-bdtest-hkd.1"
        ]
    );
    // A branch review is not an agent of its bead.
    let bead = BeadId::from("bdtest-hkd.1");
    let names: Vec<&str> = app
        .sessions_of(&bead)
        .iter()
        .map(|s| s.session.name.as_str())
        .collect();
    assert_eq!(names, ["bdm-bdtest-hkd_1"]);

    // Enter on the row gives the live focus to the review.
    press(&mut app, 'g');
    for _ in 0..3 {
        press(&mut app, 'j');
    }
    assert_eq!(app.project_row(), Some(ProjectRow::Session));
    assert_eq!(selected_name(&app), "bdm-review-bead-bdtest-hkd.1");
    assert_eq!(app.right_view(), PanelView::Agent);
    update(&mut app, key(KeyCode::Enter));
    assert_eq!(
        app.focus,
        Some(Focus {
            bead: PROJECT_ID.clone(),
            name: "bdm-review-bead-bdtest-hkd.1".to_owned(),
        })
    );
    update(&mut app, ctrl('q'));
    assert!(press(&mut app, 'x').is_empty());
    assert!(matches!(
        &app.overlay,
        Some(Overlay::ConfirmStop { bead, name })
            if *bead == PROJECT_ID && name == "bdm-review-bead-bdtest-hkd.1"
    ));
    update(&mut app, key(KeyCode::Esc));

    // A live branch review is not a live project session: P starts a
    // project session without a question.
    let cmds = press(&mut app, 'P');
    assert_eq!(project_start(&cmds), Some((app.pane_size(), false)));
    assert!(app.overlay.is_none());
}

#[test]
fn the_project_window_contains_a_selected_helper_row() {
    // The tree panel has 24 lines: the section shows 8 session rows.
    let mut app = loaded(120, 28);
    let mut list = sessions().as_ref().clone();
    list.extend((0..11).map(|i| project_session(AgentStatus::Idle, i)));
    // The newest session is a helper of the oldest one, so its row is the
    // second row.
    list.push(helper_session(AgentStatus::Idle, 11, "bdm-root-demo"));
    update(&mut app, Msg::Sessions(Arc::new(list)));
    assert_eq!(project_rows(&app)[1], "+bdm-root-demo-11");
    press(&mut app, 'g');
    press(&mut app, 'j');
    press(&mut app, 'j');
    assert_eq!(selected_name(&app), "bdm-root-demo-11");
    assert_eq!(app.project_index(), Some(1));
    assert_eq!(app.project_window(), 0..8);
    // The last row is the newest session without an owner.
    for _ in 0..10 {
        press(&mut app, 'j');
    }
    assert_eq!(selected_name(&app), "bdm-root-demo-10");
    assert_eq!(app.project_index(), Some(11));
    assert_eq!(app.project_window(), 4..12);
}

#[test]
fn a_helper_session_without_the_record_of_its_owner_has_a_row_of_its_own() {
    let mut app = loaded(120, 30);
    let list = vec![
        project_session(AgentStatus::Idle, 0),
        // The record of the owner is gone.
        helper_session(AgentStatus::Idle, 2, "bdm-root-gone"),
        project_session(AgentStatus::Idle, 3),
        helper_session(AgentStatus::Idle, 4, "bdm-root-demo"),
        // The owner is a helper session, which has no helper rows.
        helper_session(AgentStatus::Idle, 5, "bdm-root-demo-4"),
    ];
    update(&mut app, Msg::Sessions(Arc::new(list)));
    assert_eq!(
        project_rows(&app),
        [
            "bdm-root-demo",
            "+bdm-root-demo-4",
            "bdm-root-demo-2",
            "bdm-root-demo-3",
            "bdm-root-demo-5"
        ],
        "the rows of their own are in the order of the start time"
    );
    // `j` and the drawn rows use the same order.
    press(&mut app, 'g');
    press(&mut app, 'j');
    press(&mut app, 'j');
    press(&mut app, 'j');
    assert_eq!(selected_name(&app), "bdm-root-demo-2");
}

#[test]
fn a_waiting_project_session_gives_a_desktop_notification() {
    let mut init = testutil::init(120, 30);
    init.ui.desktop_notify = true;
    let mut app = App::new(init);
    update(&mut app, Msg::BeadsLoaded(Ok(beads())));
    update(&mut app, Msg::Sessions(with_project(AgentStatus::Running)));
    let mut list = sessions_without_waiting().as_ref().clone();
    list.push(project_session(AgentStatus::Waiting, 0));
    let cmds = update(&mut app, Msg::Sessions(Arc::new(list)));
    assert!(cmds.contains(&Cmd::Notify {
        title: "bdm · demo".to_owned(),
        body: "The project root waits for input.".to_owned(),
    }));
}

#[test]
fn p_without_tmux_shows_the_reason() {
    let mut init = testutil::init(120, 30);
    init.tmux = Err("tmux is not installed.".to_owned());
    let mut app = App::new(init);
    update(&mut app, Msg::BeadsLoaded(Ok(beads())));
    assert!(press(&mut app, 'P').is_empty());
    assert_eq!(flash_text(&app), "tmux is not installed.");
    assert!(!app.project_selected());
}

#[test]
fn tree_width_keys_change_the_layout_and_the_pane_size() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.2");
    assert_eq!(app.right_view(), PanelView::Agent);
    assert_eq!(app.areas().separator, Some(48));
    let before = app.pane_size();
    let cmds = press(&mut app, '>');
    assert_eq!(app.tree_percent, 45);
    assert_eq!(app.areas().separator, Some(54));
    let target = stream_target(&cmds).flatten().expect("a new stream target");
    assert_eq!(target.size, app.pane_size());
    assert_eq!(target.size, (before.0 - 6, before.1));
    press(&mut app, '<');
    press(&mut app, '<');
    assert_eq!(app.tree_percent, 35);
    assert_eq!(app.areas().separator, Some(42));

    for _ in 0..20 {
        press(&mut app, '<');
    }
    assert_eq!(app.areas().separator, Some(layout::MIN_TREE_WIDTH));
    assert_eq!(flash_text(&app), "The tree panel has its minimum width.");
    assert_eq!(
        app.tree_percent, 25,
        "the percent stops at the minimum width"
    );
    press(&mut app, '>');
    assert_eq!(app.areas().separator, Some(36), "one key gives a change");

    for _ in 0..20 {
        press(&mut app, '>');
    }
    assert_eq!(app.areas().separator, Some(120 - layout::MIN_RIGHT_WIDTH));
    assert_eq!(flash_text(&app), "The tree panel has its maximum width.");
    assert_eq!(app.tree_percent, 70);
    press(&mut app, '<');
    assert_eq!(app.areas().separator, Some(78));
}

#[test]
fn tree_width_starts_from_the_setting_and_keeps_the_narrow_layout() {
    let mut init = testutil::init(120, 30);
    init.ui.tree_width = 60;
    let mut app = App::new(init);
    assert_eq!(app.areas().separator, Some(72));
    update(&mut app, Msg::Resize(80, 24));
    let narrow = app.areas();
    press(&mut app, '>');
    assert_eq!(app.tree_percent, 60);
    assert_eq!(app.areas(), narrow);
    assert_eq!(
        flash_text(&app),
        "The tree panel width changes only on a screen of 100 columns or more."
    );
}

fn saved(tree_width: u16, tree_width_setting: u16) -> Cmd {
    Cmd::SaveUiState(testutil::ui_state(tree_width, tree_width_setting))
}

fn saves(cmds: &[Cmd]) -> Vec<Cmd> {
    cmds.iter()
        .filter(|c| matches!(c, Cmd::SaveUiState(_)))
        .cloned()
        .collect()
}

fn tick(app: &mut App, seconds: i64) -> Vec<Cmd> {
    update(app, Msg::Tick(clock() + TimeDelta::seconds(seconds)))
}

#[test]
fn tree_width_starts_from_the_saved_width_of_the_same_setting() {
    let mut init = testutil::init(120, 30);
    init.ui_state = Some(testutil::ui_state(55, 40));
    assert_eq!(App::new(init.clone()).tree_percent, 55);
    init.ui.tree_width = 30;
    assert_eq!(
        App::new(init).tree_percent,
        30,
        "a changed setting wins over the saved width"
    );
}

#[test]
fn tree_width_is_saved_once_after_the_last_key_of_a_series() {
    let mut app = loaded(120, 30);
    assert!(saves(&press(&mut app, '>')).is_empty());
    assert!(saves(&press(&mut app, '>')).is_empty());
    assert!(saves(&tick(&mut app, 1)).is_empty());
    assert!(saves(&press(&mut app, '<')).is_empty());
    assert!(saves(&tick(&mut app, 2)).is_empty(), "the series continues");
    assert_eq!(saves(&tick(&mut app, 3)), [saved(45, 40)]);
    assert!(saves(&tick(&mut app, 10)).is_empty(), "one write");

    // A series back to the saved width gives no write.
    press(&mut app, '>');
    press(&mut app, '<');
    assert!(saves(&tick(&mut app, 20)).is_empty());
}

#[test]
fn quit_saves_a_changed_tree_width_first() {
    let mut app = loaded(120, 30);
    press(&mut app, '>');
    assert_eq!(update(&mut app, ctrl('c')), [saved(45, 40), Cmd::Quit]);

    let mut app = loaded(120, 30);
    press(&mut app, '<');
    press(&mut app, 'q');
    assert_eq!(press(&mut app, 'y'), [saved(35, 40), Cmd::Quit]);

    let mut app = loaded(120, 30);
    press(&mut app, '>');
    tick(&mut app, 5);
    assert_eq!(update(&mut app, ctrl('c')), [Cmd::Quit], "already saved");
}

#[test]
fn beads_in_progress_sort_by_the_newest_agent_start() {
    let mut app = App::new(testutil::init(120, 30));
    update(&mut app, Msg::BeadsLoaded(Ok(testutil::grouped_beads())));
    press(&mut app, 'a');
    assert_eq!(ids(&app), ["x-a", "x-b", "x-c", "x-d", "x-e", "x-f", "x-g"]);
    let gaps: Vec<String> = app
        .rows()
        .iter()
        .filter(|r| r.gap_above)
        .map(|r| r.id.to_string())
        .collect();
    assert_eq!(gaps, ["x-c", "x-g"]);

    let mut a = session("x-a", AgentStatus::Running);
    let mut b = session("x-b", AgentStatus::Idle);
    b.session.created_at += TimeDelta::minutes(2);
    update(
        &mut app,
        Msg::Sessions(Arc::new(vec![a.clone(), b.clone()])),
    );
    assert_eq!(ids(&app)[..2], ["x-b", "x-a"]);

    a.session.resumed_at = Some(b.session.created_at + TimeDelta::minutes(1));
    update(&mut app, Msg::Sessions(Arc::new(vec![a, b])));
    assert_eq!(ids(&app)[..2], ["x-a", "x-b"], "a resume is a new start");

    update(&mut app, Msg::BeadsLoaded(Ok(testutil::grouped_beads())));
    assert_eq!(ids(&app)[..2], ["x-a", "x-b"], "a reload keeps the order");
}

fn gaps(app: &App) -> Vec<String> {
    app.rows()
        .iter()
        .filter(|r| r.gap_above)
        .map(|r| r.id.to_string())
        .collect()
}

#[test]
fn s_selects_the_next_sort_mode_without_a_reload() {
    let mut app = App::new(testutil::init(120, 30));
    update(&mut app, Msg::BeadsLoaded(Ok(testutil::sort_beads())));
    let agent = session("x-a", AgentStatus::Running);
    update(&mut app, Msg::Sessions(Arc::new(vec![agent])));
    press(&mut app, 'a');
    assert_eq!(app.sort, TreeSort::Default);
    assert_eq!(ids(&app), ["x-a", "x-b", "x-d", "x-f", "x-e", "x-c", "x-g"]);
    assert_eq!(gaps(&app), ["x-d", "x-g"]);
    select(&mut app, "x-c");

    for (sort, text, order) in [
        (
            TreeSort::Priority,
            "Sort mode: priority.",
            ["x-b", "x-a", "x-d", "x-f", "x-e", "x-c", "x-g"],
        ),
        (
            TreeSort::Updated,
            "Sort mode: updated. The newest change is first.",
            ["x-a", "x-b", "x-c", "x-f", "x-e", "x-d", "x-g"],
        ),
        (
            TreeSort::Created,
            "Sort mode: created. The newest bead is first.",
            ["x-b", "x-a", "x-f", "x-e", "x-d", "x-c", "x-g"],
        ),
        (
            TreeSort::Default,
            "Sort mode: default.",
            ["x-a", "x-b", "x-d", "x-f", "x-e", "x-c", "x-g"],
        ),
    ] {
        let cmds = press(&mut app, 's');
        assert!(!cmds.contains(&Cmd::ReloadBeads), "{sort:?}: {cmds:?}");
        assert_eq!(app.sort, sort);
        assert_eq!(flash_text(&app), text);
        assert_eq!(ids(&app), order, "{sort:?}");
        // The first bead of the second group, and the closed bead.
        assert_eq!(gaps(&app), [order[2], order[6]], "{sort:?}");
        assert_eq!(selected(&app), "x-c", "{sort:?}: the selection stays");
    }
}

#[test]
fn a_reload_and_a_new_agent_run_keep_the_sort_mode() {
    let mut app = App::new(testutil::init(120, 30));
    update(&mut app, Msg::BeadsLoaded(Ok(testutil::sort_beads())));
    press(&mut app, 'a');
    press(&mut app, 's');
    press(&mut app, 's');
    assert_eq!(app.sort, TreeSort::Updated);
    let updated = ["x-a", "x-b", "x-c", "x-f", "x-e", "x-d", "x-g"];
    assert_eq!(ids(&app), updated);

    update(&mut app, Msg::BeadsLoaded(Ok(testutil::sort_beads())));
    assert_eq!(ids(&app), updated, "a reload");
    // In the default sort mode, the agent puts x-b before x-a.
    let agent = session("x-b", AgentStatus::Running);
    update(&mut app, Msg::Sessions(Arc::new(vec![agent])));
    assert_eq!(ids(&app), updated, "a new agent run");

    // A reload with a new change of x-d.
    let mut beads = testutil::sort_beads();
    beads[3].updated_at = clock();
    update(&mut app, Msg::BeadsLoaded(Ok(beads)));
    assert_eq!(app.sort, TreeSort::Updated);
    assert_eq!(
        ids(&app),
        ["x-a", "x-b", "x-d", "x-c", "x-f", "x-e", "x-g"],
        "the newest change is first in its group"
    );
}

#[test]
fn the_selected_bead_stays_visible_after_a_sort_change() {
    let mut app = App::new(testutil::init(120, 12));
    // 12 open beads. A bead with a larger number has a newer change.
    let beads: Vec<Bead> = (1..=12)
        .map(|n| {
            let mut bead = beadmux_beads::fake::bead(&format!("x-{n}"), "Row");
            bead.updated_at = clock() - TimeDelta::minutes(12 - n);
            bead
        })
        .collect();
    update(&mut app, Msg::BeadsLoaded(Ok(beads)));
    let height = app.tree_height();
    assert!((2..12).contains(&height), "{height}");
    press(&mut app, 'G');
    assert_eq!(selected(&app), "x-12");
    assert_eq!(app.tree_offset, 12 - height);

    press(&mut app, 's');
    assert_eq!(ids(&app)[11], "x-12", "priority: the id decides");
    assert_eq!(app.tree_offset, 12 - height);
    press(&mut app, 's');
    assert_eq!(ids(&app)[0], "x-12", "updated: the newest change is first");
    assert_eq!(selected(&app), "x-12");
    assert_eq!(app.tree_offset, 0, "the tree scrolls to the selected bead");
    press(&mut app, 's');
    assert_eq!(ids(&app)[11], "x-12", "created: the id decides");
    assert_eq!(selected(&app), "x-12");
    assert_eq!(app.tree_offset, 12 - height);
}

#[test]
fn the_sort_mode_starts_from_the_setting_or_from_the_saved_sort_mode() {
    let mut init = testutil::init(120, 30);
    assert_eq!(App::new(init.clone()).sort, TreeSort::Default);
    init.sort = TreeSort::Updated;
    let mut app = App::new(init.clone());
    assert_eq!(app.sort, TreeSort::Updated);
    update(&mut app, Msg::BeadsLoaded(Ok(testutil::sort_beads())));
    assert_eq!(
        ids(&app),
        ["x-a", "x-b", "x-c", "x-f", "x-e", "x-d"],
        "the first tree has the sort mode"
    );

    init.ui_state = Some(UiState {
        sort: TreeSort::Created,
        sort_setting: TreeSort::Updated,
        ..testutil::ui_state(40, 40)
    });
    assert_eq!(
        App::new(init.clone()).sort,
        TreeSort::Created,
        "the saved sort mode wins"
    );
    init.sort = TreeSort::Priority;
    assert_eq!(
        App::new(init).sort,
        TreeSort::Priority,
        "a changed setting wins over the saved sort mode"
    );
}

#[test]
fn the_sort_mode_is_saved_once_after_the_last_key_of_a_series() {
    let mut app = loaded(120, 30);
    assert!(saves(&press(&mut app, 's')).is_empty());
    assert!(saves(&tick(&mut app, 1)).is_empty());
    assert!(saves(&press(&mut app, 's')).is_empty());
    assert!(saves(&tick(&mut app, 2)).is_empty(), "the series continues");
    let state = UiState {
        sort: TreeSort::Updated,
        ..testutil::ui_state(40, 40)
    };
    assert_eq!(saves(&tick(&mut app, 3)), [Cmd::SaveUiState(state)]);
    assert!(saves(&tick(&mut app, 10)).is_empty(), "one write");

    // A series back to the saved sort mode gives no write.
    for _ in 0..4 {
        press(&mut app, 's');
    }
    assert_eq!(app.sort, TreeSort::Updated);
    assert!(saves(&tick(&mut app, 20)).is_empty());

    // One write has the tree panel width and the sort mode.
    press(&mut app, '>');
    press(&mut app, 's');
    let state = UiState {
        tree_width: 45,
        sort: TreeSort::Created,
        ..state
    };
    assert_eq!(
        update(&mut app, ctrl('c')),
        [Cmd::SaveUiState(state), Cmd::Quit]
    );
}

#[test]
fn the_saved_sort_mode_has_the_setting_of_the_write() {
    let mut init = testutil::init(120, 30);
    init.sort = TreeSort::Priority;
    let mut app = App::new(init);
    press(&mut app, 's');
    press(&mut app, 'q');
    let state = UiState {
        sort: TreeSort::Updated,
        sort_setting: TreeSort::Priority,
        ..testutil::ui_state(40, 40)
    };
    assert_eq!(press(&mut app, 'y'), [Cmd::SaveUiState(state), Cmd::Quit]);
}

#[test]
fn tree_scroll_counts_the_empty_lines() {
    let mut app = App::new(testutil::init(120, 12));
    update(&mut app, Msg::BeadsLoaded(Ok(testutil::grouped_beads())));
    press(&mut app, 'a');
    // 7 rows and 2 empty lines.
    let height = app.tree_height();
    assert!((2..9).contains(&height), "{height}");
    press(&mut app, 'G');
    assert_eq!(selected(&app), "x-g");
    assert_eq!(app.tree_offset, 9 - height);
    for _ in 0..4 {
        press(&mut app, 'k');
    }
    assert_eq!(selected(&app), "x-c");
    assert_eq!(app.tree_offset, (9 - height).min(3), "x-c is on line 3");
}

fn start_form(app: &App) -> &StartForm {
    match &app.overlay {
        Some(Overlay::StartForm(form)) => form,
        other => panic!("no start window: {other:?}"),
    }
}

/// The fields of an agent on a bead, while `Advanced` hides the others.
const BEAD_FIELDS: [StartField; 4] = [
    StartField::Start,
    StartField::Work,
    StartField::When,
    StartField::Advanced,
];

/// The fields of `Advanced`, which is open.
fn advanced_fields(app: &App) -> Vec<StartField> {
    let fields = start_form(app).fields();
    assert_eq!(fields[..4], BEAD_FIELDS);
    fields[4..].to_vec()
}

/// Opens `Advanced` and goes back to the first field.
fn open_advanced(app: &mut App) {
    tab_to(app, StartField::Advanced);
    press(app, 'l');
    tab_to(app, StartField::Start);
}

/// Moves to the field `field` of the start window with `Tab`. It opens
/// `Advanced` when that hides the field.
fn tab_to(app: &mut App, field: StartField) {
    let fields = start_form(app).fields();
    if !fields.contains(&field) && fields.last() == Some(&StartField::Advanced) {
        tab_to(app, StartField::Advanced);
        press(app, 'l');
    }
    for _ in 0..start_form(app).fields().len() {
        if start_form(app).field == field {
            return;
        }
        update(app, key(KeyCode::Tab));
    }
    panic!("no field {field:?}");
}

#[test]
fn t_opens_the_start_window_and_enter_starts_with_the_default_values() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-k2m.1");
    let load = Cmd::LoadModels("claude".to_owned());
    assert_eq!(press(&mut app, 't'), [load]);
    let ids: Vec<&str> = app.agents.iter().map(|a| a.id.as_str()).collect();
    assert_eq!(ids, ["claude", "codex", "opencode"]);
    let form = start_form(&app);
    assert_eq!(form.start, 0, "the default agent");
    assert_eq!(form.field, StartField::Start);
    assert_eq!(form.effort(), Some(0), "no setting agents.claude.effort");
    assert!(form.worktree, "the setting agent.worktree");
    assert!(form.prompt);
    assert_eq!(form.default_branch, "bead/bdtest-k2m.1");
    assert_eq!(form.session_name().as_deref(), Some("bdm-bdtest-k2m_1"));
    assert_eq!(form.fields(), BEAD_FIELDS);
    let cmds = update(&mut app, key(KeyCode::Enter));
    assert!(app.overlay.is_none());
    let expected = StartOptions {
        size: app.pane_size(),
        worktree: None,
        allow_more: false,
        agent: Some("claude".to_owned()),
        no_wrapper: false,
        branch: None,
        no_prompt: false,
        project_prompt: None,
        model: None,
        effort: None,
        caller: None,
        promotion: None,
        stage_confirmed: false,
        paths: None,
        no_earlier_work: false,
        unlock: false,
        slot: None,
        voyage: None,
        run: None,
    };
    assert_eq!(
        start_options(&cmds),
        Some(("bdtest-k2m.1".to_owned(), expected))
    );
    assert_eq!(flash_text(&app), "Starting Claude Code on bdtest-k2m.1…");

    // Esc and `q` start nothing. In the branch field, `q` is a letter.
    select(&mut app, "bdtest-q7d");
    press(&mut app, 't');
    assert!(update(&mut app, key(KeyCode::Esc)).is_empty());
    assert!(app.overlay.is_none());
    press(&mut app, 't');
    assert!(press(&mut app, 'q').is_empty());
    assert!(app.overlay.is_none());
    press(&mut app, 't');
    tab_to(&mut app, StartField::Branch);
    press(&mut app, 'q');
    assert_eq!(start_form(&app).branch.value(), "q");
}

#[test]
fn s_changes_only_the_sort_mode_on_each_row() {
    let mut app = loaded(120, 30);
    update(&mut app, prs_loaded(testutil::open_prs()));
    select(&mut app, "bdtest-k2m.1");
    press(&mut app, 'g');
    for _ in 0..app.rows().len() + 10 {
        // Each sort mode, then the default sort mode again.
        for _ in 0..4 {
            assert!(press(&mut app, 's').is_empty());
            assert!(app.overlay.is_none());
            assert!(app.starting.is_empty());
        }
        assert_eq!(app.sort, TreeSort::Default);
        press(&mut app, 'j');
    }
    assert_eq!(selected(&app), "bdtest-q7d", "the last row");
}

#[test]
fn the_start_window_changes_the_agent_the_directory_the_branch_and_the_prompt() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-k2m.1");
    press(&mut app, 't');
    // `j` `k` select the agent, as in the old agent menu.
    press(&mut app, 'j');
    press(&mut app, 'j');
    press(&mut app, 'k');
    assert_eq!(start_form(&app).start, 1);
    tab_to(&mut app, StartField::Model);
    update(&mut app, key(KeyCode::Down));
    assert_eq!(start_form(&app).field, StartField::Effort);
    update(&mut app, key(KeyCode::Down));
    assert_eq!(start_form(&app).field, StartField::Directory);
    update(&mut app, key(KeyCode::Right));
    assert!(!start_form(&app).worktree);
    assert_eq!(
        advanced_fields(&app),
        [
            StartField::Model,
            StartField::Effort,
            StartField::Directory,
            StartField::Prompt
        ],
        "the project root has no branch"
    );
    update(&mut app, key(KeyCode::Left));
    update(&mut app, key(KeyCode::Tab));
    assert_eq!(start_form(&app).field, StartField::Branch);
    // The branch field takes the letters, also `j` and `k`. A space becomes
    // `-`, and other characters do not go in.
    type_text(&mut app, "bug/jk 12!");
    assert_eq!(start_form(&app).branch.value(), "bug/jk-12");
    update(&mut app, key(KeyCode::Backspace));
    update(&mut app, Msg::Paste("2ü3".to_owned()));
    assert_eq!(start_form(&app).branch.value(), "bug/jk-123");
    assert_eq!(
        start_form(&app).session_name().as_deref(),
        Some("bdm-bug-jk-123")
    );
    update(&mut app, key(KeyCode::Tab));
    assert_eq!(start_form(&app).field, StartField::Prompt);
    press(&mut app, ' ');
    assert!(!start_form(&app).prompt);
    update(&mut app, key(KeyCode::Tab));
    assert_eq!(start_form(&app).field, StartField::Start, "the order wraps");
    update(&mut app, key(KeyCode::BackTab));
    assert_eq!(start_form(&app).field, StartField::Prompt);

    let cmds = update(&mut app, key(KeyCode::Enter));
    let (bead, options) = start_options(&cmds).expect("start");
    assert_eq!(bead, "bdtest-k2m.1");
    assert_eq!(options.agent.as_deref(), Some("codex"));
    assert_eq!(options.worktree, None, "the default of agent.worktree");
    assert_eq!(options.branch.as_deref(), Some("bug/jk-123"));
    assert!(options.no_prompt);

    // The project root sends `Some(false)` and no branch.
    select(&mut app, "bdtest-q7d");
    press(&mut app, 't');
    tab_to(&mut app, StartField::Directory);
    press(&mut app, 'l');
    let cmds = update(&mut app, key(KeyCode::Enter));
    let (_, options) = start_options(&cmds).expect("start");
    assert_eq!(options.worktree, Some(false));
    assert_eq!(options.branch, None);
    assert!(!options.no_prompt);
    assert_eq!(
        flash_text(&app),
        "Starting Claude Code on bdtest-q7d in the project root…"
    );
}

#[test]
fn a_branch_that_is_not_valid_keeps_the_start_window_open() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-k2m.1");
    press(&mut app, 't');
    tab_to(&mut app, StartField::Branch);
    type_text(&mut app, "main");
    assert_eq!(start_form(&app).session_name(), None, "no prefix");
    update(&mut app, key(KeyCode::Tab));
    assert!(update(&mut app, key(KeyCode::Enter)).is_empty());
    assert_eq!(start_form(&app).field, StartField::Branch);
    assert_eq!(
        flash_text(&app),
        "Not a valid branch: main. Use prefix/name, for example bug/abc-123."
    );

    // The default branch, typed, is the default branch.
    for _ in 0..4 {
        update(&mut app, key(KeyCode::Backspace));
    }
    type_text(&mut app, "bead/bdtest-k2m.1");
    let cmds = update(&mut app, key(KeyCode::Enter));
    let (_, options) = start_options(&cmds).expect("start");
    assert_eq!(options.branch, None);
}

#[test]
fn the_start_window_sends_a_worktree_only_against_the_setting() {
    let mut init = testutil::init(120, 30);
    init.project.agent.worktree = false;
    let mut app = App::new(init);
    update(&mut app, Msg::BeadsLoaded(Ok(beads())));
    select(&mut app, "bdtest-k2m.1");
    press(&mut app, 't');
    assert!(!start_form(&app).worktree);
    assert!(!start_form(&app).has_branch());
    let cmds = update(&mut app, key(KeyCode::Enter));
    let (_, options) = start_options(&cmds).expect("start");
    assert_eq!(options.worktree, None);
    select(&mut app, "bdtest-q7d");
    press(&mut app, 't');
    tab_to(&mut app, StartField::Directory);
    press(&mut app, 'h');
    let cmds = update(&mut app, key(KeyCode::Enter));
    let (_, options) = start_options(&cmds).expect("start");
    assert_eq!(options.worktree, Some(true));
}

#[test]
fn the_start_window_selects_the_default_agent_first() {
    let mut init = testutil::init(120, 30);
    init.default_agent = "opencode".to_owned();
    let mut app = App::new(init);
    update(&mut app, Msg::BeadsLoaded(Ok(beads())));
    select(&mut app, "bdtest-k2m.1");
    press(&mut app, 't');
    assert_eq!(start_form(&app).start, 2);
}

#[test]
fn the_start_window_starts_a_terminal_in_a_worktree_of_the_bead() {
    let mut app = loaded(120, 30);
    let mut list = sessions().as_ref().clone();
    let exited = AgentStatus::Exited { code: Some(0) };
    list.push(testutil::extra_session("bdtest-hkd.2", exited, 2));
    update(&mut app, Msg::Sessions(Arc::new(list)));
    select(&mut app, "bdtest-hkd.2");
    press(&mut app, 't');
    // The terminal comes after the agents.
    update(&mut app, key(KeyCode::Left));
    let form = start_form(&app);
    assert!(form.terminal());
    assert_eq!(form.fields(), [StartField::Start, StartField::Directory]);
    let names: Vec<String> = form.dirs.iter().map(|d| d.name()).collect();
    assert_eq!(names, ["demo", "bdm-bdtest-hkd_2-2"]);
    assert_eq!(form.dir, 0, "the selected session has no worktree");
    update(&mut app, key(KeyCode::Tab));
    press(&mut app, 'l');
    let cmds = update(&mut app, key(KeyCode::Enter));
    assert!(app.overlay.is_none());
    assert!(cmds.contains(&Cmd::StartTerminal {
        dir: PathBuf::from("/work/demo/.bdm/worktrees/bdm-bdtest-hkd_2-2"),
        label: "bdm-bdtest-hkd_2-2".to_owned(),
        size: app.pane_size(),
    }));
    assert_eq!(
        flash_text(&app),
        "Starting a terminal in bdm-bdtest-hkd_2-2…"
    );

    // On the project section, the terminal starts in the project root.
    press(&mut app, 'g');
    press(&mut app, 't');
    update(&mut app, key(KeyCode::Left));
    let cmds = update(&mut app, key(KeyCode::Enter));
    assert!(cmds.contains(&Cmd::StartTerminal {
        dir: PathBuf::from("/home/test/demo"),
        label: "the project root".to_owned(),
        size: app.pane_size(),
    }));
}

/// An app with the stage `main` (branch `trunk`) and the metadata `values`
/// on the epic `bdtest-hkd`.
fn promoted(values: &[(&str, &str)]) -> App {
    let mut app = loaded(120, 30);
    app.project.promote.stages = vec![Stage {
        name: "main".to_owned(),
        branch: "trunk".to_owned(),
        via: Via::Pr,
    }];
    let mut list = beads();
    let epic = list.iter_mut().find(|b| b.id == id("bdtest-hkd"));
    let values = values.iter().map(|(k, v)| ((*k).into(), (*v).into()));
    epic.unwrap().metadata = values.collect();
    update(&mut app, Msg::BeadsLoaded(Ok(list)));
    app
}

#[test]
fn the_start_window_confirms_the_stage_only_when_the_operator_chooses_it() {
    let mut app = promoted(&[("bdm_promote", "main"), ("bdm_feature_branch", "feature/a")]);
    let start = |app: &mut App, choose: bool| {
        select(app, "bdtest-hkd.3");
        press(app, 't');
        tab_to(app, StartField::Promote);
        if choose {
            press(app, ' ');
            // The operator cannot accept a plan before it is there.
            assert!(update(app, key(KeyCode::Enter)).is_empty());
            assert!(flash_text(app).contains("Press Enter again"));
            let stage = start_form(app).values.clone().unwrap().promotion.unwrap();
            let other = stage.clone().without_stage();
            for stage in [other, stage] {
                assert!(start_form(app).outlook.is_none(), "not for this stage");
                let (bead, found) = (id("bdtest-hkd.3"), Outlook::default());
                update(app, Msg::Outlook { bead, stage, found });
            }
        }
        let cmds = update(app, key(KeyCode::Enter));
        app.starting.clear();
        start_options(&cmds).expect("start").1
    };
    let options = start(&mut app, false);
    let found = options.promotion.expect("promotion");
    assert_eq!(
        (found.base.as_str(), found.to.as_str()),
        ("feature/a", "main")
    );
    assert_eq!(found.route.len(), 2);
    assert!(!options.stage_confirmed, "Enter alone confirms no stage");
    let options = start(&mut app, true);
    assert!(options.stage_confirmed);
    assert!(options.promotion.is_some());

    // The project root has no base branch and no stage.
    select(&mut app, "bdtest-hkd.3");
    press(&mut app, 't');
    tab_to(&mut app, StartField::Promote);
    press(&mut app, ' ');
    tab_to(&mut app, StartField::Directory);
    press(&mut app, 'l');
    assert!(!start_form(&app).fields().contains(&StartField::Promote));
    let cmds = update(&mut app, key(KeyCode::Enter));
    let (_, options) = start_options(&cmds).expect("start");
    assert_eq!((options.promotion, options.stage_confirmed), (None, false));
    app.starting.clear();

    // `S` shows no stage, so it confirms none.
    let (_, options) = start_options(&press_start(&mut app)).expect("start");
    assert_eq!(options.promotion.expect("promotion").to, "main");
    assert!(!options.stage_confirmed);
}

#[test]
fn a_start_takes_the_expected_paths_of_the_epic() {
    let mut app = promoted(&[("bdm_paths", r#"["docs"]"#)]);
    let docs = Some(SessionPaths::new(vec!["docs".to_owned()]));
    select(&mut app, "bdtest-hkd.3");
    press(&mut app, 't');
    let cmds = update(&mut app, key(KeyCode::Enter));
    assert_eq!(start_options(&cmds).expect("start").1.paths, docs);
    app.starting.clear();
    let (_, options) = start_options(&press_start(&mut app)).expect("start");
    assert_eq!(options.paths, docs);

    // Bad paths stop the start: the session must not run without them.
    let mut app = promoted(&[("bdm_paths", r#"["/"]"#)]);
    select(&mut app, "bdtest-hkd.3");
    press(&mut app, 't');
    assert!(update(&mut app, key(KeyCode::Enter)).is_empty());
    assert!(flash_text(&app).contains("expected paths of bdtest-hkd is not valid"));
    update(&mut app, key(KeyCode::Esc));
    assert_eq!(start_options(&press_start(&mut app)), None);
}

/// Opens the edit form of `bdtest-hkd.2` with the value `value`, then the
/// folder picker with some folders.
fn picker_app(value: Option<&str>) -> App {
    let mut app = loaded(120, 30);
    let mut list = beads();
    let bead = list.iter_mut().find(|b| b.id == id("bdtest-hkd.2"));
    if let Some(value) = value {
        let metadata = &mut bead.unwrap().metadata;
        metadata.insert("bdm_paths".to_owned(), value.to_owned());
    }
    update(&mut app, Msg::BeadsLoaded(Ok(list)));
    select(&mut app, "bdtest-hkd.2");
    press(&mut app, 'e');
    go_to(&mut app, FormField::Paths);
    assert!(press(&mut app, ' ').contains(&Cmd::LoadFolders));
    let folders = ["docs", "src", "src-old", "src/a", "src/a/b", "src/ab"];
    let folders = folders.map(str::to_owned).to_vec();
    update(&mut app, Msg::Folders(Ok(folders)));
    app
}

/// The visible rows of the folder picker.
fn folder_rows(app: &App) -> Vec<(String, Check)> {
    let Some(Overlay::Folders(picker)) = &app.overlay else {
        panic!("no folder picker: {:?}", app.overlay);
    };
    let rows = picker.rows();
    rows.iter()
        .map(|row| (row.path.to_owned(), row.check))
        .collect()
}

/// The new value of the paths that `Enter` in the bead form sends. The outer
/// `None`: no change.
fn paths_edit(app: &mut App) -> Option<Option<String>> {
    let cmds = update(app, key(KeyCode::Enter));
    edit_of(&cmds)?.1.metadata.get("bdm_paths").cloned()
}

#[test]
fn the_folder_picker_selects_folders_with_checkboxes() {
    let mut app = picker_app(None);
    let row = |path: &str, check: Check| (path.to_owned(), check);
    let off = |path: &str| row(path, Check::Off);
    assert_eq!(folder_rows(&app), [off("docs"), off("src"), off("src-old")]);
    press(&mut app, 'j');
    press(&mut app, 'l');
    press(&mut app, 'j');
    press(&mut app, ' ');
    let rows = [
        off("docs"),
        row("src", Check::Below),
        row("src/a", Check::On),
        off("src/ab"),
        off("src-old"),
    ];
    assert_eq!(folder_rows(&app), rows);
    // A folder below a selected folder keeps its state.
    press(&mut app, 'l');
    press(&mut app, 'j');
    press(&mut app, ' ');
    assert_eq!(flash_text(&app), "A folder above it is selected.");
    assert_eq!(folder_rows(&app)[3], row("src/a/b", Check::Above));
    // The parent replaces the folders below it.
    press(&mut app, 'h');
    press(&mut app, 'h');
    press(&mut app, 'h');
    press(&mut app, ' ');
    assert_eq!(folder_rows(&app)[1], row("src", Check::On));
    assert_eq!(folder_rows(&app)[2], row("src/a", Check::Above));
    press(&mut app, 'g');
    update(&mut app, key(KeyCode::Up));
    press(&mut app, ' ');
    update(&mut app, key(KeyCode::Enter));
    let expected = Some(Some(r#"["docs","src"]"#.to_owned()));
    assert_eq!(paths_edit(&mut app), expected);
}

#[test]
fn the_folder_picker_keeps_or_removes_the_value_of_the_bead() {
    // A path that the last commit does not have stays in the tree.
    let value = r#"["new/x","src/a/b"]"#;
    let mut app = picker_app(Some(value));
    let on: Vec<String> = folder_rows(&app)
        .into_iter()
        .filter(|(_, check)| *check == Check::On)
        .map(|(path, _)| path)
        .collect();
    assert_eq!(on, ["new/x", "src/a/b"]);
    update(&mut app, key(KeyCode::Enter));
    assert_eq!(paths_edit(&mut app), None);

    // Esc keeps the value. Without a selected folder, the key goes away.
    let mut app = picker_app(Some(r#"["docs"]"#));
    press(&mut app, ' ');
    update(&mut app, key(KeyCode::Esc));
    assert_eq!(paths_edit(&mut app), None);
    let mut app = picker_app(Some(r#"["docs"]"#));
    press(&mut app, ' ');
    update(&mut app, key(KeyCode::Enter));
    assert_eq!(paths_edit(&mut app), Some(None));

    // A value that is not valid shows, and other changes do not touch it.
    let mut app = picker_app(Some("/"));
    let Some(Overlay::Folders(picker)) = &app.overlay else {
        panic!("no folder picker");
    };
    assert!(picker.note.is_some());
    update(&mut app, key(KeyCode::Esc));
    assert_eq!(form(&app).paths.as_deref(), Some("/"));
    assert_eq!(paths_edit(&mut app), None);
    // An error of the list keeps the picker open.
    let mut app = picker_app(None);
    update(&mut app, Msg::Folders(Err("no commit".to_owned())));
    assert!(matches!(app.overlay, Some(Overlay::Folders(_))));
}

#[test]
fn p_accepts_only_the_changes_that_the_window_shows() {
    let mut app = loaded(120, 30);
    let with_outside = |outside: Option<&[&str]>| {
        let mut view = testutil::session("bdtest-hkd.2", AgentStatus::Running);
        view.session.paths = Some(SessionPaths::new(vec!["src".to_owned()]));
        let paths = |paths: &[&str]| paths.iter().map(|p| (*p).to_owned()).collect();
        view.worktree_state = Some(WorktreeState::Known(beadmux_core::WorktreeCounts {
            outside: outside.map(|outside| Arc::new(paths(outside))),
            ..beadmux_core::WorktreeCounts::default()
        }));
        Msg::Sessions(Arc::new(vec![view]))
    };
    update(&mut app, with_outside(Some(&["a", "b"])));
    select(&mut app, "bdtest-hkd.2");
    press(&mut app, 'p');
    // A change that comes while the window is open is not in it.
    update(&mut app, with_outside(Some(&["a", "b", "c"])));
    let accept = Cmd::AcceptPaths {
        name: "bdm-bdtest-hkd_2".to_owned(),
        paths: vec!["a".to_owned(), "b".to_owned()],
    };
    assert!(press(&mut app, 'y').contains(&accept));
    assert!(app.overlay.is_none());
    // `Enter` closes the window and accepts nothing.
    press(&mut app, 'p');
    let cmds = update(&mut app, key(KeyCode::Enter));
    assert!(!cmds.iter().any(|c| matches!(c, Cmd::AcceptPaths { .. })));
    assert!(app.overlay.is_none());
    // Nothing to accept without a change, or without a comparison.
    for outside in [Some(&[][..]), None] {
        update(&mut app, with_outside(outside));
        press(&mut app, 'p');
        assert!(press(&mut app, 'y').is_empty());
        assert!(matches!(app.overlay, Some(Overlay::Paths(_))));
        update(&mut app, key(KeyCode::Esc));
    }
    update(&mut app, Msg::Sessions(sessions()));
    press(&mut app, 'p');
    assert!(app.overlay.is_none());
}

#[test]
fn a_bad_feature_branch_stops_each_start_of_the_tui() {
    let mut app = promoted(&[("bdm_feature_branch", "a b")]);
    select(&mut app, "bdtest-hkd.3");
    press(&mut app, 't');
    assert!(update(&mut app, key(KeyCode::Enter)).is_empty());
    assert_eq!(start_form(&app).field, StartField::Promote);
    assert!(flash_text(&app).contains("feature branch of bdtest-hkd is not valid"));
    update(&mut app, key(KeyCode::Esc));
    assert_eq!(start_options(&press_start(&mut app)), None);
    assert!(app.starting.is_empty());

    // With picked beads, only the bead with the error does not start.
    let mut app = promoted(&[("bdm_feature_branch", "a b")]);
    pick(&mut app, &["bdtest-hkd.3", "bdtest-k2m.1"]);
    press(&mut app, 't');
    let cmds = update(&mut app, key(KeyCode::Enter));
    let values = cmds.iter().find_map(|c| match c {
        Cmd::StartAgents { values, .. } => Some(values.clone()),
        _ => None,
    });
    let values = values.expect("start");
    assert!(values[&id("bdtest-hkd.3")].is_err());
    let other = values[&id("bdtest-k2m.1")].as_ref().unwrap();
    let other = other.promotion.as_ref().unwrap();
    assert_eq!((other.base.as_str(), other.to.as_str()), ("trunk", "none"));
}

#[test]
fn the_start_window_asks_before_a_second_agent_and_keeps_the_choices() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.2");
    press(&mut app, 't');
    press(&mut app, 'l');
    tab_to(&mut app, StartField::Branch);
    type_text(&mut app, "fix/two");
    assert!(update(&mut app, key(KeyCode::Enter)).is_empty());
    assert!(matches!(
        &app.overlay,
        Some(Overlay::ConfirmStart { choice, .. })
            if choice.agent.as_deref() == Some("codex")
                && choice.branch.as_deref() == Some("fix/two")
    ));
    let cmds = press(&mut app, 'y');
    let (_, options) = start_options(&cmds).expect("start");
    assert_eq!(options.agent.as_deref(), Some("codex"));
    assert_eq!(options.branch.as_deref(), Some("fix/two"));
    assert!(options.allow_more);
}

/// The beads and the options of the start of some beads.
fn starts_of(cmds: &[Cmd]) -> Option<(Vec<(String, String)>, StartOptions)> {
    cmds.iter().find_map(|c| match c {
        Cmd::StartAgents { beads, options, .. } => {
            let beads = beads
                .iter()
                .map(|(id, title)| (id.to_string(), title.clone()));
            Some((beads.collect(), options.clone()))
        }
        _ => None,
    })
}

#[test]
fn t_with_picked_beads_starts_an_agent_on_each_picked_bead() {
    let mut app = loaded(120, 30);
    // `bdtest-hkd.2` has a live agent: the start skips it.
    pick(&mut app, &["bdtest-q7d", "bdtest-hkd.2", "bdtest-k2m.1"]);
    // The selected row is not one of the picked beads.
    select(&mut app, "bdtest-hkd.3");
    app.flash = None;
    let load = Cmd::LoadModels("claude".to_owned());
    assert_eq!(press(&mut app, 't'), [load]);
    let form = start_form(&app);
    assert_eq!(form.row(), StartRow::Picked);
    assert_eq!(
        form.picked,
        Some(picked_target(&["bdtest-k2m.1", "bdtest-q7d"], 1)),
        "the order of the tree"
    );
    assert_eq!(form.fields(), BEAD_FIELDS);
    open_advanced(&mut app);
    assert_eq!(
        advanced_fields(&app),
        [
            StartField::Model,
            StartField::Effort,
            StartField::Directory,
            StartField::Prompt
        ],
        "each worktree gets the default branch of its bead"
    );
    // The field `Start` has the three agents and no terminal.
    press(&mut app, 'k');
    assert_eq!(start_form(&app).start, 2);
    assert!(!start_form(&app).terminal());
    press(&mut app, 'j');
    assert_eq!(start_form(&app).start, 0);

    let cmds = update(&mut app, key(KeyCode::Enter));
    assert!(app.overlay.is_none());
    let expected = StartOptions {
        size: app.pane_size(),
        worktree: None,
        allow_more: false,
        agent: Some("claude".to_owned()),
        no_wrapper: false,
        branch: None,
        no_prompt: false,
        project_prompt: None,
        model: None,
        effort: None,
        caller: None,
        promotion: None,
        stage_confirmed: false,
        paths: None,
        no_earlier_work: false,
        unlock: false,
        slot: None,
        voyage: None,
        run: None,
    };
    let beads = vec![
        (
            "bdtest-k2m.1".to_owned(),
            "Invoice export with a long title that does not fit".to_owned(),
        ),
        ("bdtest-q7d".to_owned(), "Dark mode".to_owned()),
    ];
    assert_eq!(starts_of(&cmds), Some((beads, expected)));
    assert_eq!(start_options(&cmds), None, "one command for all beads");
    assert_eq!(
        flash_text(&app),
        "Starting Claude Code on 2 beads… Skipped 1 bead with a live agent."
    );
    let starting: HashSet<BeadId> = [id("bdtest-k2m.1"), id("bdtest-q7d")].into();
    assert_eq!(app.starting, starting);
    assert_eq!(app.picked_count(), 0, "the start empties the picked beads");
    assert_eq!(selected(&app), "bdtest-hkd.3", "the selection stays");

    // With no picked beads, the key applies to the selected row again.
    press(&mut app, 't');
    assert_eq!(start_form(&app).row(), StartRow::Bead);
    assert_eq!(start_form(&app).bead, id("bdtest-hkd.3"));
}

#[test]
fn the_start_window_of_the_picked_beads_keeps_the_choices() {
    let mut app = loaded(120, 30);
    pick(&mut app, &["bdtest-hkd.3", "bdtest-q7d"]);
    press(&mut app, 't');
    assert_eq!(
        start_form(&app).picked,
        Some(picked_target(&["bdtest-hkd.3", "bdtest-q7d"], 0))
    );
    press(&mut app, 'l');
    tab_to(&mut app, StartField::Directory);
    press(&mut app, 'l');
    tab_to(&mut app, StartField::Prompt);
    press(&mut app, ' ');
    let cmds = update(&mut app, key(KeyCode::Enter));
    let (beads, options) = starts_of(&cmds).expect("start");
    let ids: Vec<&str> = beads.iter().map(|(id, _)| id.as_str()).collect();
    assert_eq!(ids, ["bdtest-hkd.3", "bdtest-q7d"]);
    assert_eq!(options.agent.as_deref(), Some("codex"));
    assert_eq!(options.worktree, Some(false));
    assert_eq!(options.branch, None);
    assert!(options.no_prompt);
    assert!(!options.allow_more);
    assert_eq!(
        flash_text(&app),
        "Starting Codex on 2 beads in the project root…"
    );

    // Esc starts nothing and keeps the picked beads.
    let mut app = loaded(120, 30);
    pick(&mut app, &["bdtest-hkd.3", "bdtest-q7d"]);
    press(&mut app, 't');
    assert!(update(&mut app, key(KeyCode::Esc)).is_empty());
    assert!(app.overlay.is_none());
    assert!(app.starting.is_empty());
    assert_eq!(app.picked_count(), 2);
}

#[test]
fn t_starts_nothing_when_each_picked_bead_has_an_agent() {
    let mut app = loaded(120, 30);
    pick(&mut app, &["bdtest-hkd.2", "bdtest-hkd.1"]);
    assert!(press(&mut app, 't').is_empty());
    assert!(app.overlay.is_none());
    assert_eq!(
        flash_text(&app),
        "Started 0 agents. Skipped 2 beads with a live agent."
    );
    assert_eq!(app.picked_count(), 2, "the beads stay picked");

    // An agent that is starting counts as a live agent.
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-q7d");
    press_start(&mut app);
    pick(&mut app, &["bdtest-q7d"]);
    assert!(press(&mut app, 't').is_empty());
    assert_eq!(
        flash_text(&app),
        "Started 0 agents. Skipped 1 bead with a live agent."
    );
}

#[test]
fn an_agent_that_starts_while_the_start_window_is_open_is_skipped() {
    let mut app = loaded(120, 30);
    pick(&mut app, &["bdtest-hkd.3", "bdtest-q7d"]);
    press(&mut app, 't');
    let mut list = sessions().as_ref().clone();
    list.push(session("bdtest-q7d", AgentStatus::Running));
    update(&mut app, Msg::Sessions(Arc::new(list.clone())));
    let cmds = update(&mut app, key(KeyCode::Enter));
    let (beads, _) = starts_of(&cmds).expect("start");
    assert_eq!(beads.len(), 1);
    assert_eq!(beads[0].0, "bdtest-hkd.3");
    assert_eq!(
        flash_text(&app),
        "Starting Claude Code on 1 bead… Skipped 1 bead with a live agent."
    );

    // Each bead has an agent at `Enter`: no start, and the beads stay picked.
    let mut app = loaded(120, 30);
    pick(&mut app, &["bdtest-q7d"]);
    press(&mut app, 't');
    update(&mut app, Msg::Sessions(Arc::new(list)));
    assert!(update(&mut app, key(KeyCode::Enter)).is_empty());
    assert!(app.overlay.is_none());
    assert_eq!(
        flash_text(&app),
        "Started 0 agents. Skipped 1 bead with a live agent."
    );
    assert_eq!(app.picked_count(), 1);
}

#[test]
fn the_other_start_keys_keep_the_selected_row_with_picked_beads() {
    let mut app = loaded(120, 30);
    pick(&mut app, &["bdtest-hkd.3", "bdtest-q7d"]);
    // `w` starts on the selected bead.
    select(&mut app, "bdtest-k2m.1");
    let cmds = press(&mut app, 'w');
    let (bead, options) = start_options(&cmds).expect("start");
    assert_eq!(bead, "bdtest-k2m.1");
    assert_eq!(options.worktree, Some(false));
    assert_eq!(app.picked_count(), 2);

    // `Enter` on the start row of the project section opens its window.
    press(&mut app, 'g');
    press(&mut app, 'j');
    update(&mut app, key(KeyCode::Enter));
    let form = start_form(&app);
    assert_eq!(form.row(), StartRow::Project);
    assert_eq!(form.bead, PROJECT_ID);
    assert_eq!(form.picked, None);
    update(&mut app, key(KeyCode::Esc));

    // `t` on that row applies to the picked beads.
    press(&mut app, 't');
    assert_eq!(start_form(&app).row(), StartRow::Picked);
}

#[test]
fn the_failed_starts_of_some_beads_give_one_dialog() {
    let mut app = loaded(120, 30);
    pick(&mut app, &["bdtest-hkd.3", "bdtest-k2m.1", "bdtest-q7d"]);
    press_start(&mut app);
    assert_eq!(app.starting.len(), 3);
    let failed = |ids: &[(&str, &str)]| Msg::AgentsFailed {
        failures: ids
            .iter()
            .map(|(bead, error)| (id(bead), (*error).to_owned()))
            .collect(),
    };
    update(
        &mut app,
        failed(&[
            ("bdtest-hkd.3", "no claude"),
            ("bdtest-k2m.1", "the branch is checked out"),
            ("bdtest-q7d", "no claude"),
        ]),
    );
    assert!(app.starting.is_empty());
    match &app.overlay {
        Some(Overlay::Error { title, body }) => {
            assert_eq!(title, "Cannot start an agent on 3 beads");
            assert_eq!(
                body,
                "bdtest-hkd.3, bdtest-q7d: no claude\n\n\
                 bdtest-k2m.1: the branch is checked out"
            );
        }
        other => panic!("no error dialog: {other:?}"),
    }
    update(&mut app, key(KeyCode::Esc));

    // One failed start names its bead, as the start of one bead does.
    update(&mut app, failed(&[("bdtest-q7d", "no tmux")]));
    assert!(matches!(
        &app.overlay,
        Some(Overlay::Error { title, body })
            if title == "Cannot start an agent on bdtest-q7d" && body == "no tmux"
    ));
    update(&mut app, key(KeyCode::Esc));

    // With the focus, the status bar shows the errors.
    select(&mut app, "bdtest-hkd.1");
    update(&mut app, key(KeyCode::Enter));
    update(
        &mut app,
        failed(&[("bdtest-hkd.3", "no claude"), ("bdtest-q7d", "no claude")]),
    );
    assert!(app.overlay.is_none());
    assert_eq!(
        flash_text(&app),
        "Cannot start an agent on 2 beads: bdtest-hkd.3, bdtest-q7d: no claude"
    );
}

#[test]
fn the_start_window_on_the_project_section_starts_a_project_session() {
    let mut app = loaded(120, 30);
    press(&mut app, 'g');
    assert!(app.project_selected());
    press(&mut app, 't');
    let form = start_form(&app);
    assert_eq!(form.bead, PROJECT_ID);
    assert_eq!(form.row(), StartRow::Project);
    assert_eq!(
        form.fields(),
        [
            StartField::Start,
            StartField::Model,
            StartField::Effort,
            StartField::Directory,
            StartField::Files
        ],
        "a project session has no worktree and no prompt"
    );
    press(&mut app, 'j');
    // The directory of a project session does not change.
    tab_to(&mut app, StartField::Directory);
    press(&mut app, 'l');
    assert!(!start_form(&app).has_branch());
    let cmds = update(&mut app, key(KeyCode::Enter));
    assert!(cmds.contains(&Cmd::StartProject {
        size: app.pane_size(),
        allow_more: false,
        agent: Some("codex".to_owned()),
        model: None,
        effort: None,
        unlock: false,
    }));
    assert_eq!(flash_text(&app), "Starting Codex on the project root…");
}

#[test]
fn the_start_window_can_unlock_one_project_session() {
    let mut app = loaded(120, 30);
    press(&mut app, 'g');
    press(&mut app, 't');
    assert!(!start_form(&app).unlock, "locked is the default");
    tab_to(&mut app, StartField::Files);
    press(&mut app, 'l');
    let cmds = update(&mut app, key(KeyCode::Enter));
    let unlocked = |cmd: &Cmd| matches!(cmd, Cmd::StartProject { unlock: true, .. });
    assert!(cmds.iter().any(unlocked), "{cmds:?}");

    // The next window starts with the lock again.
    let mut app = loaded(120, 30);
    press(&mut app, 'g');
    press(&mut app, 't');
    assert!(!start_form(&app).unlock);
    press(&mut app, 'q');
    select(&mut app, "bdtest-k2m.1");
    press(&mut app, 't');
    assert!(!start_form(&app).fields().contains(&StartField::Files));
}

/// An app with one selected project session.
fn with_lock(status: AgentStatus, root_lock: Option<LockState>) -> App {
    let mut app = loaded(120, 30);
    let mut view = project_session(status, 0);
    view.session.root_lock = root_lock;
    update(&mut app, Msg::Sessions(Arc::new(vec![view])));
    press(&mut app, 'g');
    press(&mut app, 'j');
    app
}

#[test]
fn u_unlocks_a_project_session_after_a_confirmation() {
    let mut app = with_lock(AgentStatus::Idle, Some(LockState::Locked));
    assert!(press(&mut app, 'U').is_empty());
    assert!(press(&mut app, 'n').is_empty());
    assert!(app.overlay.is_none());
    press(&mut app, 'U');
    let cmds = press(&mut app, 'y');
    let unlock = Cmd::UnlockSession {
        name: "bdm-root-demo".to_owned(),
        size: app.pane_size(),
    };
    assert!(cmds.contains(&unlock), "{cmds:?}");

    // An exited session resumes without the lock.
    let exited = AgentStatus::Exited { code: Some(0) };
    let mut app = with_lock(exited, Some(LockState::Unlocked));
    press(&mut app, 'U');
    let live = matches!(
        app.overlay,
        Some(Overlay::ConfirmUnlock { live: false, .. })
    );
    assert!(live);
}

#[test]
fn u_does_nothing_for_a_session_without_a_lock() {
    // `None` is also a session of an older version.
    for state in [Some(LockState::Unlocked), None] {
        let mut app = with_lock(AgentStatus::Running, state);
        press(&mut app, 'U');
        assert!(app.overlay.is_none());
        assert_eq!(flash_text(&app), "bdm-root-demo runs without the lock.");
    }
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.1");
    press(&mut app, 'U');
    assert_eq!(flash_text(&app), "Select a project session to unlock it.");
}

#[test]
fn only_y_in_the_dialog_approves_a_pull_of_the_project_root() {
    let mut app = loaded(120, 30);
    press(&mut app, 'F');
    assert_eq!(
        flash_text(&app),
        "No agent asks for a pull of the project root."
    );

    let offer = testutil::root_pull(testutil::pull_state());
    let cmds = update(&mut app, Msg::RootPull(Some(offer.clone())));
    assert!(cmds.contains(&Cmd::Bell));
    assert!(app.overlay.is_none(), "a request opens no dialog");
    // The same request with a new git state is not news.
    let changed = testutil::root_pull(Err("no upstream".to_owned()));
    assert!(update(&mut app, Msg::RootPull(Some(changed))).is_empty());
    update(&mut app, Msg::RootPull(Some(offer.clone())));

    press(&mut app, 'F');
    assert!(update(&mut app, key(KeyCode::Enter)).is_empty());
    assert!(app.overlay.is_some(), "Enter does not approve");
    let approve = Cmd::ApproveRootPull(Box::new(offer.clone()));
    assert_eq!(press(&mut app, 'y'), [approve]);
    press(&mut app, 'F');
    let refuse = Cmd::RefuseRootPull(Box::new(offer.clone()));
    assert_eq!(press(&mut app, 'n'), [refuse]);

    // Esc keeps the request. The dialog closes when the request ends.
    press(&mut app, 'F');
    assert!(update(&mut app, key(KeyCode::Esc)).is_empty());
    assert!(app.root_pull.is_some());
    press(&mut app, 'F');
    update(&mut app, Msg::RootPull(None));
    assert!(app.overlay.is_none());
    assert_eq!(flash_text(&app), "The request for the pull ended.");
}

#[test]
fn a_pull_that_git_cannot_run_has_no_approval() {
    let mut app = loaded(120, 30);
    let offer = testutil::root_pull(Err("the branch has no upstream".to_owned()));
    update(&mut app, Msg::RootPull(Some(offer)));
    press(&mut app, 'F');
    assert!(press(&mut app, 'y').is_empty());
    assert!(app.overlay.is_some());
}

fn level(level: &str) -> Option<EffortChoice> {
    Some(EffortChoice::Level(level.to_owned()))
}

/// An app with the setting `agents.claude.effort`.
fn with_claude_effort(effort: &str) -> App {
    let mut init = testutil::init(120, 30);
    let claude = init.agents.iter_mut().find(|a| a.id == "claude");
    claude.expect("claude").effort = Some(effort.to_owned());
    let mut app = App::new(init);
    update(&mut app, Msg::BeadsLoaded(Ok(beads())));
    update(&mut app, Msg::Sessions(sessions()));
    app
}

#[test]
fn the_effort_field_shows_only_for_an_agent_with_effort_levels() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-k2m.1");
    press(&mut app, 't');
    open_advanced(&mut app);
    let has_effort = |app: &App| start_form(app).fields().contains(&StartField::Effort);
    let shown: Vec<(Option<String>, bool)> = (0..4)
        .map(|_| {
            let agent = start_form(&app).agent().map(|a| a.id.clone());
            let shown = (agent, has_effort(&app));
            press(&mut app, 'l');
            shown
        })
        .collect();
    let agent = |id: &str| Some(id.to_owned());
    assert_eq!(
        shown,
        [
            (agent("claude"), true),
            (agent("codex"), true),
            (agent("opencode"), false),
            (None, false),
        ]
    );

    // Without the field, the next field is the directory.
    press(&mut app, 'h');
    assert!(start_form(&app).terminal());
    update(&mut app, key(KeyCode::Tab));
    assert_eq!(start_form(&app).field, StartField::Directory);
    update(&mut app, key(KeyCode::BackTab));
    press(&mut app, 'h');
    tab_to(&mut app, StartField::Model);
    update(&mut app, key(KeyCode::Tab));
    assert_eq!(start_form(&app).field, StartField::Directory);
}

fn given_model(model: &str) -> Option<ModelChoice> {
    Some(ModelChoice::Model(model.to_owned()))
}

/// An app with the setting `agents.claude.model`.
fn with_claude_model(model: &str) -> App {
    let mut init = testutil::init(120, 30);
    let claude = init.agents.iter_mut().find(|a| a.id == "claude");
    claude.expect("claude").model = Some(model.to_owned());
    let mut app = App::new(init);
    update(&mut app, Msg::BeadsLoaded(Ok(beads())));
    update(&mut app, Msg::Sessions(sessions()));
    app
}

/// The models of the tests: one with the level `xhigh`, one with a level
/// that the agent definition does not have, one without levels.
fn claude_models() -> Vec<ModelEntry> {
    vec![
        model("model-a", "Alpha", Some(&["low", "high", "xhigh"])),
        model("model-b", "Beta 4.6", Some(&["low", "high", "extra"])),
        model("model-c", "Gamma", Some(&[])),
    ]
}

/// The names in the model field.
fn model_names(app: &App) -> Vec<String> {
    let models = start_form(app).models();
    models.iter().map(|m| m.name.to_owned()).collect()
}

fn selected_model(app: &App) -> Option<&str> {
    start_form(app).model.as_deref()
}

#[test]
fn the_start_window_asks_one_time_for_the_models_of_each_agent() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-k2m.1");
    let load = |agent: &str| vec![Cmd::LoadModels(agent.to_owned())];
    let failed = |agent: &str| Msg::ModelsLoaded {
        agent: agent.to_owned(),
        result: Err("exit status 1".to_owned()),
    };
    assert_eq!(press(&mut app, 't'), load("claude"));
    // The window is open before the list is there.
    assert_eq!(model_names(&app), ["Default"]);
    assert_eq!(press(&mut app, 'l'), load("codex"));
    assert_eq!(press(&mut app, 'l'), load("opencode"));
    assert!(press(&mut app, 'l').is_empty(), "a terminal");
    assert!(press(&mut app, 'l').is_empty(), "claude loads already");

    // The list arrives after the window closed. Codex gives an error.
    update(&mut app, key(KeyCode::Esc));
    assert!(models_loaded(&mut app, "claude", claude_models()).is_empty());
    update(&mut app, failed("codex"));
    assert!(press(&mut app, 't').is_empty(), "claude has its list");
    assert_eq!(model_names(&app), ["Default", "Alpha", "Beta 4.6", "Gamma"]);
    // A new window tries the failed list again, but only one time.
    assert_eq!(press(&mut app, 'l'), load("codex"));
    update(&mut app, failed("codex"));
    press(&mut app, 'h');
    assert!(press(&mut app, 'l').is_empty());
    assert_eq!(model_names(&app), ["Default"]);
    // The error does not stop the start.
    let cmds = update(&mut app, key(KeyCode::Enter));
    let (_, options) = start_options(&cmds).expect("start");
    assert_eq!(options.agent.as_deref(), Some("codex"));
    assert_eq!(options.model, None);
}

#[test]
fn an_agent_without_model_arguments_has_no_model_field() {
    let mut init = testutil::init(120, 30);
    init.agents[0].takes_model = false;
    init.agents[0].models = ModelList::Unsupported;
    init.agents[1].models = ModelList::Unsupported;
    init.agents[1].model = Some("model-x".to_owned());
    let mut app = App::new(init);
    update(&mut app, Msg::BeadsLoaded(Ok(beads())));
    select(&mut app, "bdtest-k2m.1");
    assert!(press(&mut app, 't').is_empty());
    open_advanced(&mut app);
    assert!(!start_form(&app).fields().contains(&StartField::Model));
    // Without a list command, the field has the default and the setting.
    assert!(press(&mut app, 'l').is_empty());
    assert!(start_form(&app).fields().contains(&StartField::Model));
    assert_eq!(model_names(&app), ["Default", "model-x"]);
}

#[test]
fn the_model_field_opens_with_the_setting() {
    // The list has the setting, with a name.
    let mut app = with_claude_model("model-b");
    select(&mut app, "bdtest-k2m.1");
    press(&mut app, 't');
    assert_eq!(model_names(&app), ["Default", "model-b"]);
    assert_eq!(selected_model(&app), Some("model-b"));
    models_loaded(&mut app, "claude", claude_models());
    assert_eq!(model_names(&app), ["Default", "Alpha", "Beta 4.6", "Gamma"]);
    assert_eq!(selected_model(&app), Some("model-b"));
    // The start without a change uses the setting.
    let cmds = update(&mut app, key(KeyCode::Enter));
    let (_, options) = start_options(&cmds).expect("start");
    assert_eq!(options.model, None);

    // The default gives no model arguments against the setting.
    select(&mut app, "bdtest-q7d");
    press(&mut app, 't');
    tab_to(&mut app, StartField::Model);
    update(&mut app, key(KeyCode::Left));
    update(&mut app, key(KeyCode::Left));
    assert_eq!(selected_model(&app), None);
    let cmds = update(&mut app, key(KeyCode::Enter));
    let (_, options) = start_options(&cmds).expect("start");
    assert_eq!(options.model, Some(ModelChoice::NoFlag));

    // The list does not have the setting, for example a full model name.
    let mut app = with_claude_model("model-x");
    select(&mut app, "bdtest-k2m.1");
    press(&mut app, 't');
    models_loaded(&mut app, "claude", claude_models());
    assert_eq!(
        model_names(&app),
        ["Default", "model-x", "Alpha", "Beta 4.6", "Gamma"]
    );
    assert_eq!(selected_model(&app), Some("model-x"));
    // A change of the agent resets the model.
    press(&mut app, 'l');
    assert_eq!(selected_model(&app), None, "codex has no setting");
    press(&mut app, 'h');
    assert_eq!(selected_model(&app), Some("model-x"));
}

#[test]
fn the_model_goes_into_a_bead_start_and_a_project_start() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-k2m.1");
    press(&mut app, 't');
    models_loaded(&mut app, "claude", claude_models());
    tab_to(&mut app, StartField::Model);
    // The order is Default, Alpha, Beta, Gamma, and it wraps.
    for expected in [Some("model-a"), Some("model-b"), Some("model-c"), None] {
        update(&mut app, key(KeyCode::Right));
        assert_eq!(selected_model(&app), expected);
    }
    update(&mut app, key(KeyCode::Left));
    let cmds = update(&mut app, key(KeyCode::Enter));
    let (_, options) = start_options(&cmds).expect("start");
    assert_eq!(options.model, given_model("model-c"));
    assert_eq!(options.effort, None);

    press(&mut app, 'g');
    press(&mut app, 't');
    tab_to(&mut app, StartField::Model);
    update(&mut app, key(KeyCode::Right));
    let cmds = update(&mut app, key(KeyCode::Enter));
    assert!(cmds.contains(&Cmd::StartProject {
        size: app.pane_size(),
        allow_more: false,
        agent: Some("claude".to_owned()),
        model: given_model("model-a"),
        effort: None,
        unlock: false,
    }));

    // The start confirmation keeps the model.
    select(&mut app, "bdtest-hkd.2");
    press(&mut app, 't');
    tab_to(&mut app, StartField::Model);
    update(&mut app, key(KeyCode::Right));
    assert!(update(&mut app, key(KeyCode::Enter)).is_empty());
    assert!(matches!(app.overlay, Some(Overlay::ConfirmStart { .. })));
    let cmds = press(&mut app, 'y');
    let (_, options) = start_options(&cmds).expect("start");
    assert_eq!(options.model, given_model("model-a"));
}

#[test]
fn the_filter_selects_a_model_of_a_long_list() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-k2m.1");
    press(&mut app, 't');
    press(&mut app, 'l');
    press(&mut app, 'l');
    tab_to(&mut app, StartField::Model);
    // The filter also applies to a list that arrives later.
    type_text(&mut app, "quick");
    assert!(model_names(&app).is_empty());
    let values = (0..78).map(|n| format!("provider-{}/quick-jk-{n}", n % 3));
    let models = values.map(|value| model(&value, &value, None)).collect();
    models_loaded(&mut app, "opencode", models);
    assert_eq!(selected_model(&app), Some("provider-0/quick-jk-0"));
    // The letters and the space go into the filter, also `q`, `j` and `k`.
    // Each word must match, in upper or lower case.
    type_text(&mut app, " JK-7 ");
    update(&mut app, Msg::Paste("provider-2".to_owned()));
    assert_eq!(
        model_names(&app),
        [
            "provider-2/quick-jk-71",
            "provider-2/quick-jk-74",
            "provider-2/quick-jk-77"
        ]
    );
    assert_eq!(selected_model(&app), Some("provider-2/quick-jk-71"));
    update(&mut app, key(KeyCode::Left));
    assert_eq!(selected_model(&app), Some("provider-2/quick-jk-77"));
    // A longer list keeps the selected model.
    for _ in 0.."provider-2".len() {
        update(&mut app, key(KeyCode::Backspace));
    }
    assert_eq!(model_names(&app).len(), 9);
    assert_eq!(selected_model(&app), Some("provider-2/quick-jk-77"));

    // Without a match, the start does not use a model that does not show.
    type_text(&mut app, "zzz");
    assert!(update(&mut app, key(KeyCode::Enter)).is_empty());
    assert_eq!(flash_text(&app), "No model matches \"quick JK-7 zzz\".");
    assert_eq!(start_form(&app).field, StartField::Model);
    // The next field removes the filter and keeps the model.
    update(&mut app, key(KeyCode::Tab));
    assert_eq!(model_names(&app).len(), 79);
    let cmds = update(&mut app, key(KeyCode::Enter));
    let (_, options) = start_options(&cmds).expect("start");
    assert_eq!(options.model, given_model("provider-2/quick-jk-77"));
}

#[test]
fn the_effort_field_follows_the_levels_of_the_model() {
    let mut app = with_claude_effort("xhigh");
    select(&mut app, "bdtest-k2m.1");
    press(&mut app, 't');
    models_loaded(&mut app, "claude", claude_models());
    let effort = |app: &App| {
        let form = start_form(app);
        form.effort().map(|index| match index {
            0 => "Default".to_owned(),
            index => form.efforts()[index - 1].clone(),
        })
    };
    let has_effort = |app: &App| start_form(app).fields().contains(&StartField::Effort);
    // The default model has the levels of the agent definition.
    assert_eq!(start_form(&app).efforts().len(), 5);
    assert_eq!(effort(&app).as_deref(), Some("xhigh"), "the setting");

    tab_to(&mut app, StartField::Model);
    update(&mut app, key(KeyCode::Right));
    assert_eq!(start_form(&app).efforts(), ["low", "high", "xhigh"]);
    assert_eq!(effort(&app).as_deref(), Some("xhigh"));
    // Beta does not have the level, so the effort goes back to the default.
    update(&mut app, key(KeyCode::Right));
    assert_eq!(start_form(&app).efforts(), ["low", "high", "extra"]);
    assert_eq!(effort(&app).as_deref(), Some("Default"));
    // Gamma has no levels.
    update(&mut app, key(KeyCode::Right));
    assert!(!has_effort(&app));
    // The level comes back with a model that has it.
    update(&mut app, key(KeyCode::Left));
    update(&mut app, key(KeyCode::Left));
    assert_eq!(effort(&app).as_deref(), Some("xhigh"));

    let start = |app: &mut App| {
        let cmds = update(app, key(KeyCode::Enter));
        let (_, options) = start_options(&cmds).expect("start");
        (options.model.clone(), options.effort.clone())
    };
    let of_model = |level: &str| Some(EffortChoice::ModelLevel(level.to_owned()));
    assert_eq!(start(&mut app), (given_model("model-a"), of_model("xhigh")));

    // A level that only the model has.
    select(&mut app, "bdtest-q7d");
    press(&mut app, 't');
    tab_to(&mut app, StartField::Model);
    type_text(&mut app, "beta");
    tab_to(&mut app, StartField::Effort);
    press(&mut app, 'h');
    assert_eq!(effort(&app).as_deref(), Some("extra"));
    assert_eq!(start(&mut app), (given_model("model-b"), of_model("extra")));

    // A model without the level of the setting gets no effort arguments.
    for name in ["beta", "gamma"] {
        app.starting.clear();
        press(&mut app, 't');
        tab_to(&mut app, StartField::Model);
        type_text(&mut app, name);
        let (_, effort) = start(&mut app);
        assert_eq!(effort, Some(EffortChoice::NoFlag), "{name}");
    }
}

#[test]
fn a_list_that_arrives_late_can_remove_the_active_effort_field() {
    let mut app = with_claude_model("model-c");
    select(&mut app, "bdtest-k2m.1");
    press(&mut app, 't');
    tab_to(&mut app, StartField::Effort);
    press(&mut app, 'l');
    assert_eq!(start_form(&app).effort(), Some(1));
    models_loaded(&mut app, "claude", claude_models());
    assert_eq!(start_form(&app).field, StartField::Model);
    let cmds = update(&mut app, key(KeyCode::Enter));
    let (_, options) = start_options(&cmds).expect("start");
    assert_eq!(options.model, None, "the setting");
    assert_eq!(options.effort, None, "no level and no setting");
}

#[test]
fn a_change_of_the_agent_resets_the_effort() {
    let mut app = with_claude_effort("high");
    select(&mut app, "bdtest-k2m.1");
    press(&mut app, 't');
    assert_eq!(start_form(&app).effort(), Some(3), "the setting");
    tab_to(&mut app, StartField::Effort);
    // The order is Default, low, medium, high, xhigh, max, and it wraps.
    for expected in [4, 5, 0, 1] {
        press(&mut app, 'l');
        assert_eq!(start_form(&app).effort(), Some(expected));
    }
    update(&mut app, key(KeyCode::Left));
    update(&mut app, key(KeyCode::Left));
    assert_eq!(start_form(&app).effort(), Some(5));
    tab_to(&mut app, StartField::Start);
    press(&mut app, 'l');
    assert_eq!(start_form(&app).effort(), Some(0), "codex has no setting");
    press(&mut app, 'h');
    assert_eq!(start_form(&app).effort(), Some(3), "the setting of claude");
}

#[test]
fn the_effort_goes_into_a_bead_start_and_a_project_start() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-k2m.1");
    press(&mut app, 't');
    tab_to(&mut app, StartField::Effort);
    press(&mut app, 'h');
    let cmds = update(&mut app, key(KeyCode::Enter));
    let (_, options) = start_options(&cmds).expect("start");
    assert_eq!(options.agent.as_deref(), Some("claude"));
    assert_eq!(options.effort, level("max"));

    press(&mut app, 'g');
    press(&mut app, 't');
    press(&mut app, 'j');
    tab_to(&mut app, StartField::Effort);
    press(&mut app, 'l');
    let cmds = update(&mut app, key(KeyCode::Enter));
    assert!(cmds.contains(&Cmd::StartProject {
        size: app.pane_size(),
        allow_more: false,
        agent: Some("codex".to_owned()),
        model: None,
        effort: level("low"),
        unlock: false,
    }));
}

#[test]
fn the_start_confirmation_keeps_the_effort() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.2");
    press(&mut app, 't');
    tab_to(&mut app, StartField::Effort);
    press(&mut app, 'l');
    assert!(update(&mut app, key(KeyCode::Enter)).is_empty());
    assert!(matches!(app.overlay, Some(Overlay::ConfirmStart { .. })));
    let cmds = press(&mut app, 'y');
    let (_, options) = start_options(&cmds).expect("start");
    assert_eq!(options.effort, level("low"));
    assert!(options.allow_more);
}

#[test]
fn the_default_effort_gives_no_flag_against_the_setting() {
    let mut app = with_claude_effort("low");
    select(&mut app, "bdtest-k2m.1");
    press(&mut app, 't');
    tab_to(&mut app, StartField::Effort);
    press(&mut app, 'h');
    assert_eq!(start_form(&app).effort(), Some(0));
    let cmds = update(&mut app, key(KeyCode::Enter));
    let (_, options) = start_options(&cmds).expect("start");
    assert_eq!(options.effort, Some(EffortChoice::NoFlag));

    // The start window without a change, `w` and `P` use the setting.
    select(&mut app, "bdtest-q7d");
    let (_, options) = start_options(&press_start(&mut app)).expect("start");
    assert_eq!(options.effort, None);
    let mut app = with_claude_effort("low");
    select(&mut app, "bdtest-k2m.1");
    let (_, options) = start_options(&press(&mut app, 'w')).expect("start");
    assert_eq!(options.effort, None);
    assert!(project_start(&press(&mut app, 'P')).is_some());
}

#[test]
fn a_setting_with_an_unknown_effort_stays_until_the_operator_selects_one() {
    let mut app = with_claude_effort("huge");
    select(&mut app, "bdtest-k2m.1");
    press(&mut app, 't');
    assert_eq!(start_form(&app).effort(), None, "no choice is selected");
    // The start without a change uses the setting, so it gives the error.
    let cmds = update(&mut app, key(KeyCode::Enter));
    let (_, options) = start_options(&cmds).expect("start");
    assert_eq!(options.effort, None);

    select(&mut app, "bdtest-q7d");
    for (c, index, effort) in [('l', 0, Some(EffortChoice::NoFlag)), ('h', 5, level("max"))] {
        press(&mut app, 't');
        tab_to(&mut app, StartField::Effort);
        press(&mut app, c);
        assert_eq!(start_form(&app).effort(), Some(index));
        let cmds = update(&mut app, key(KeyCode::Enter));
        let (_, options) = start_options(&cmds).expect("start");
        assert_eq!(options.effort, effort);
        app.starting.clear();
    }
}

/// An app with profiles, and with settings of Codex that differ from them.
fn with_profiles() -> App {
    let mut init = testutil::init(120, 40);
    let codex = init.agents.iter_mut().find(|a| a.id == "codex");
    let codex = codex.expect("codex");
    codex.model = Some("setting".to_owned());
    codex.effort = Some("low".to_owned());
    init.project.routing = testutil::routing(&[
        ("deep", "codex", "model-a", "high"),
        ("gone", "nope", "model-a", "high"),
        ("quick", "codex", "model-b", "extra"),
    ]);
    let mut app = App::new(init);
    update(&mut app, Msg::BeadsLoaded(Ok(beads())));
    app
}

fn codex_models() -> Vec<ModelEntry> {
    vec![
        model("model-a", "Alpha", Some(&["low", "high"])),
        model("model-b", "Beta", Some(&["low", "extra"])),
    ]
}

/// Opens the start window and selects the profile `name`.
fn open_profile(app: &mut App, name: &str) -> Vec<Cmd> {
    app.starting.clear();
    select(app, "bdtest-k2m.1");
    let mut cmds = press(app, 't');
    tab_to(app, StartField::Profile);
    while start_form(app).profile().is_none_or(|(n, _)| n != name) {
        cmds.extend(press(app, 'l'));
    }
    cmds
}

fn profile_name(app: &App) -> Option<&str> {
    start_form(app).profile().map(|(name, _)| name.as_str())
}

/// The arguments that the agent of a start with `options` gets, with the
/// settings of [`with_profiles`].
fn launch_argv(options: &StartOptions) -> Vec<String> {
    use beadmux_core::agent::launch::{start_effort, start_model};
    use beadmux_core::{AgentConfig, AgentDef, BeadBrief, LaunchMode, LaunchPlan, LaunchRequest};
    let id = options.agent.as_deref().expect("an agent");
    let def = AgentDef::builtin(id).expect("valid").expect("built-in");
    let config = AgentConfig {
        model: Some("setting".to_owned()),
        effort: Some("low".to_owned()),
        args: ["--model", "of-args"].map(str::to_owned).to_vec(),
        ..AgentConfig::default()
    };
    let model = start_model(&def, &config, options.model.as_ref()).expect("model");
    let effort = start_effort(&def, &config, options.effort.as_ref()).expect("effort");
    let paths = beadmux_core::Paths::new("/cfg", "/data");
    let plan = LaunchPlan::build(&LaunchRequest {
        def: &def,
        config: &config,
        paths: &paths,
        bead_id: "x",
        bead: &BeadBrief::title_only("X"),
        session_name: "bdm-x",
        agent_session_id: None,
        project_root: Path::new("/repo"),
        workspace: Path::new("/repo/.beads"),
        bdm_exe: Path::new("/bin/bdm"),
        tmux_socket: None,
        bd: None,
        mode: LaunchMode::Start,
        sandbox: None,
        root_lock: None,
        review: None,
        wrapper: &[],
        wrapper_bdm: None,
        no_prompt: false,
        project_prompt: None,
        branch: None,
        model: model.as_deref(),
        effort: effort.as_deref(),
        owner: None,
        promotion: None,
        permitted: None,
    });
    plan.expect("plan").argv
}

#[test]
fn a_profile_gives_the_start_exactly_its_three_values() {
    let mut app = with_profiles();
    let cmds = open_profile(&mut app, "deep");
    assert!(cmds.contains(&Cmd::LoadModels("codex".to_owned())));
    let form = start_form(&app);
    assert_eq!(form.agent().map(|a| a.id.as_str()), Some("codex"));
    // The window has the model before and after the list arrives.
    assert_eq!(model_names(&app), ["Default", "setting", "model-a"]);
    models_loaded(&mut app, "codex", codex_models());
    assert_eq!(model_names(&app), ["Default", "setting", "Alpha", "Beta"]);
    assert_eq!(profile_name(&app), Some("deep"));

    for (name, level) in [("deep", "high"), ("quick", "extra")] {
        open_profile(&mut app, name);
        let cmds = update(&mut app, key(KeyCode::Enter));
        let (_, options) = start_options(&cmds).expect("start");
        // `bdm start --profile` uses the same function for its options.
        let routing = &app.project.routing;
        let profile = routing.resolve(name).expect("a profile");
        let codex = app.agents.iter().find(|a| a.id == "codex").expect("codex");
        let start = profile.start(name, Some(codex.traits()), codex.models.known());
        let start = start.expect("supported");
        assert_eq!(start.not_checked, None);
        assert_eq!(options.agent, Some(start.agent));
        assert_eq!(options.model, Some(start.model));
        assert_eq!(options.effort, Some(start.effort));

        let argv = launch_argv(&options);
        let effort = format!("model_reasoning_effort=\"{level}\"");
        let expected = ["--model", profile.model.as_str(), "-c", effort.as_str()];
        assert!(argv.windows(4).any(|args| args == expected), "{argv:?}");
        assert_eq!(argv.iter().filter(|arg| *arg == "--model").count(), 1);
        let setting = |arg: &String| arg == "setting" || arg.contains("effort=\"low\"");
        assert!(!argv.iter().any(setting), "{argv:?}");
    }

    // A project session gets the values too.
    press(&mut app, 'g');
    press(&mut app, 't');
    tab_to(&mut app, StartField::Profile);
    press(&mut app, 'l');
    let cmds = update(&mut app, key(KeyCode::Enter));
    let project = |cmd: &Cmd| {
        matches!(cmd, Cmd::StartProject { agent: Some(agent), model, effort, .. }
            if agent == "codex" && *model == given_model("model-a")
                && *effort == Some(EffortChoice::Level("high".to_owned())))
    };
    assert!(cmds.iter().any(project), "{cmds:?}");
}

#[test]
fn a_change_after_the_choice_of_a_profile_replaces_it() {
    let mut app = with_profiles();
    open_profile(&mut app, "deep");
    models_loaded(&mut app, "codex", codex_models());
    // Another field of the window is not a value of the profile.
    tab_to(&mut app, StartField::Directory);
    press(&mut app, 'l');
    assert_eq!(profile_name(&app), Some("deep"));

    tab_to(&mut app, StartField::Effort);
    press(&mut app, 'h');
    assert_eq!(profile_name(&app), None);
    assert_eq!(start_form(&app).left_profile(), Some("deep"));
    let cmds = update(&mut app, key(KeyCode::Enter));
    let (_, options) = start_options(&cmds).expect("start");
    assert_eq!(options.model, given_model("model-a"));
    let low = EffortChoice::ModelLevel("low".to_owned());
    assert_eq!(options.effort, Some(low));

    // The model and the agent do the same.
    open_profile(&mut app, "deep");
    tab_to(&mut app, StartField::Model);
    update(&mut app, key(KeyCode::Right));
    assert_eq!(start_form(&app).left_profile(), Some("deep"));
    tab_to(&mut app, StartField::Start);
    press(&mut app, 'h');
    assert_eq!(start_form(&app).left_profile(), Some("deep"));
    assert_eq!(selected_model(&app), None, "claude has no setting");
    // The next choice is the first profile again, then `None` gives the
    // default agent with its settings.
    tab_to(&mut app, StartField::Profile);
    press(&mut app, 'l');
    assert_eq!(profile_name(&app), Some("deep"));
    press(&mut app, 'h');
    let form = start_form(&app);
    assert_eq!((form.profile_index(), form.left_profile()), (None, None));
    let cmds = update(&mut app, key(KeyCode::Enter));
    let (_, options) = start_options(&cmds).expect("start");
    assert_eq!(options.agent.as_deref(), Some("claude"));
    assert_eq!((options.model, options.effort), (None, None));
}

#[test]
fn a_profile_that_the_agent_does_not_have_does_not_start() {
    let mut app = with_profiles();
    app.project
        .routing
        .profiles
        .extend(testutil::routing(&[("wrong", "codex", "model-b", "high")]).profiles);
    // The start waits for the model list.
    open_profile(&mut app, "wrong");
    assert!(update(&mut app, key(KeyCode::Enter)).is_empty());
    assert!(flash_text(&app).starts_with("bdm loads the model list"));
    models_loaded(&mut app, "codex", codex_models());
    assert!(update(&mut app, key(KeyCode::Enter)).is_empty());
    assert!(
        flash_text(&app).starts_with(
            "Cannot start: the profile \"wrong\" (agent codex, model model-b, effort high) \
             is not supported:"
        ),
        "{}",
        flash_text(&app)
    );
    assert_eq!(start_form(&app).field, StartField::Profile);
    update(&mut app, key(KeyCode::Esc));

    open_profile(&mut app, "gone");
    assert!(update(&mut app, key(KeyCode::Enter)).is_empty());
    assert!(flash_text(&app).ends_with("no agent definition has this id"));
    update(&mut app, key(KeyCode::Esc));

    // The picked beads have the same check.
    pick(&mut app, &["bdtest-k2m.1", "bdtest-q7d"]);
    press(&mut app, 't');
    tab_to(&mut app, StartField::Profile);
    press(&mut app, 'l');
    press(&mut app, 'l');
    assert_eq!(profile_name(&app), Some("gone"));
    assert!(update(&mut app, key(KeyCode::Enter)).is_empty());
    press(&mut app, 'l');
    let cmds = update(&mut app, key(KeyCode::Enter));
    let quick = |cmd: &Cmd| {
        matches!(cmd, Cmd::StartAgents { options, .. }
            if options.model == given_model("model-b"))
    };
    assert!(cmds.iter().any(quick), "{cmds:?}");
}

#[test]
fn a_missing_model_list_does_not_stop_a_profile() {
    use beadmux_core::routing::{NotChecked, ProfileCheck};
    let mut app = with_profiles();
    open_profile(&mut app, "deep");
    let check = |app: &App| start_form(app).profile_check();
    let not_checked = |reason| Some(ProfileCheck::NotChecked(reason));
    assert_eq!(check(&app), not_checked(NotChecked::ListLoading));
    let failed = Msg::ModelsLoaded {
        agent: "codex".to_owned(),
        result: Err("exit status 1".to_owned()),
    };
    update(&mut app, failed);
    assert_eq!(check(&app), not_checked(NotChecked::ListFailed));
    let cmds = update(&mut app, key(KeyCode::Enter));
    let (_, options) = start_options(&cmds).expect("start");
    assert_eq!(options.model, given_model("model-a"));
    assert_eq!(options.effort, level("high"));

    // Codex can have the level, so the start gives it.
    open_profile(&mut app, "quick");
    let failed = Msg::ModelsLoaded {
        agent: "codex".to_owned(),
        result: Err("exit status 1".to_owned()),
    };
    update(&mut app, failed);
    assert_eq!(
        start_form(&app).effort(),
        None,
        "the window has no choice for it"
    );
    let cmds = update(&mut app, key(KeyCode::Enter));
    let (_, options) = start_options(&cmds).expect("start");
    let argv = launch_argv(&options);
    let extra = "model_reasoning_effort=\"extra\"".to_owned();
    assert!(argv.contains(&extra), "{argv:?}");
}

#[test]
fn the_profile_field_shows_only_the_profiles_of_the_project() {
    let mut app = with_profiles();
    app.project.routing.allowed_profiles = Some(vec!["quick".to_owned()]);
    select(&mut app, "bdtest-k2m.1");
    press(&mut app, 't');
    let names: Vec<&str> = start_form(&app)
        .profiles
        .iter()
        .map(|(name, _)| name.as_str())
        .collect();
    assert_eq!(names, ["quick"]);
    // A terminal has no profile.
    press(&mut app, 'h');
    assert!(!start_form(&app).fields().contains(&StartField::Profile));
    update(&mut app, key(KeyCode::Esc));

    app.project.routing.allowed_profiles = Some(Vec::new());
    press(&mut app, 't');
    open_advanced(&mut app);
    assert!(!start_form(&app).fields().contains(&StartField::Profile));
}

#[test]
fn the_start_window_needs_tmux() {
    let mut init = testutil::init(120, 30);
    init.tmux = Err("tmux is not installed.".to_owned());
    let mut app = App::new(init);
    update(&mut app, Msg::BeadsLoaded(Ok(beads())));
    select(&mut app, "bdtest-k2m.1");
    assert!(press(&mut app, 't').is_empty());
    assert!(app.overlay.is_none());
    assert_eq!(flash_text(&app), "tmux is not installed.");
}

fn base(name: &str, local: bool, remote: bool) -> BaseBranch {
    BaseBranch {
        name: name.to_owned(),
        local,
        remote,
    }
}

/// The base branches of the session `bdm-bdtest-hkd_2-2`: the base branch
/// first, without the session branch.
fn pr_bases_msg() -> Msg {
    Msg::PrBases {
        bead: BeadId::from("bdtest-hkd.2"),
        name: "bdm-bdtest-hkd_2-2".to_owned(),
        branch: "bead/bdtest-hkd.2-2".to_owned(),
        result: Ok(vec![
            base("main", true, true),
            base("feature", true, false),
            base("release", false, true),
        ]),
    }
}

fn pr_menu(app: &App) -> Option<(Vec<&str>, usize)> {
    match &app.overlay {
        Some(Overlay::PrMenu { bases, index, .. }) => {
            Some((bases.iter().map(|b| b.name.as_str()).collect(), *index))
        }
        _ => None,
    }
}

/// An app with a second session on `bdtest-hkd.2` with a worktree, and the
/// worktree state `counts`. The second session is selected.
fn app_with_worktree(counts: Option<WorktreeCounts>) -> App {
    let mut app = loaded(120, 30);
    let mut list = (*sessions()).clone();
    let mut extra = testutil::extra_session("bdtest-hkd.2", AgentStatus::Idle, 2);
    extra.worktree_state = counts.map(WorktreeState::Known);
    list.push(extra);
    update(&mut app, Msg::Sessions(Arc::new(list)));
    select(&mut app, "bdtest-hkd.2");
    update(&mut app, key(KeyCode::Char(']')));
    assert_eq!(
        app.selected_session().map(|s| s.session.name.as_str()),
        Some("bdm-bdtest-hkd_2-2")
    );
    app
}

fn open_pr(bead: &str, branch: &str, base: &str) -> Cmd {
    Cmd::OpenPullRequest {
        bead: BeadId::from(bead),
        branch: branch.to_owned(),
        base: base.to_owned(),
    }
}

#[test]
fn the_base_in_the_record_goes_to_the_base_branch_menu() {
    let mut app = app_with_worktree(None);
    let mut list = (*sessions()).clone();
    let mut extra = testutil::extra_session("bdtest-hkd.2", AgentStatus::Idle, 2);
    extra.session.promotion = Some(SessionPromotion {
        base: "origin/feature/a".to_owned(),
        to: "none".to_owned(),
        route: Vec::new(),
    });
    list.push(extra);
    update(&mut app, Msg::Sessions(Arc::new(list)));
    let cmds = press(&mut app, 'u');
    let base = cmds.iter().find_map(|c| match c {
        Cmd::LoadPrBases { base, .. } => base.as_deref(),
        _ => None,
    });
    assert_eq!(base, Some("feature/a"));
}

#[test]
fn u_opens_the_base_branch_menu_and_enter_gives_the_pull_request() {
    let mut app = app_with_worktree(None);
    let cmds = press(&mut app, 'u');
    assert!(cmds.contains(&Cmd::LoadPrBases {
        bead: BeadId::from("bdtest-hkd.2"),
        name: "bdm-bdtest-hkd_2-2".to_owned(),
        branch: "bead/bdtest-hkd.2-2".to_owned(),
        base: None,
    }));
    assert!(app.overlay.is_none(), "the menu waits for the list");
    update(&mut app, pr_bases_msg());
    assert_eq!(
        pr_menu(&app),
        Some((vec!["main", "feature", "release"], 0)),
        "the base branch first and selected"
    );
    press(&mut app, 'j');
    press(&mut app, 'j');
    press(&mut app, 'j');
    assert_eq!(pr_menu(&app).map(|(_, i)| i), Some(2), "the last branch");
    press(&mut app, 'k');
    assert!(press(&mut app, 'x').is_empty(), "other keys do nothing");
    let cmds = update(&mut app, key(KeyCode::Enter));
    assert!(app.overlay.is_none());
    let expected = open_pr("bdtest-hkd.2", "bead/bdtest-hkd.2-2", "feature");
    assert!(cmds.contains(&expected), "{cmds:?}");
    assert_eq!(
        flash_text(&app),
        "Pushing bead/bdtest-hkd.2-2 and opening a pull request to feature…"
    );

    // A second `u` while the job runs opens no second job.
    assert!(press(&mut app, 'u').is_empty());
    assert_eq!(
        flash_text(&app),
        "bdm pushes bead/bdtest-hkd.2-2 and opens its pull request now."
    );
    let done = pull_request::Done {
        opened: beadmux_core::pull_request::Opened {
            url: "https://example.test/pull/7".to_owned(),
            created: true,
            commits: 2,
        },
        comment: CommentOutcome::Added,
    };
    update(
        &mut app,
        Msg::PullRequestDone {
            bead: BeadId::from("bdtest-hkd.2"),
            branch: "bead/bdtest-hkd.2-2".to_owned(),
            result: Ok(done),
        },
    );
    assert_eq!(
        flash_text(&app),
        "Opened a pull request for bdtest-hkd.2: https://example.test/pull/7"
    );
    assert!(!press(&mut app, 'u').is_empty(), "the job ended");
}

fn pr_done(result: Result<pull_request::Done, String>) -> Msg {
    Msg::PullRequestDone {
        bead: BeadId::from("bdtest-hkd.2"),
        branch: "bead/bdtest-hkd.2-2".to_owned(),
        result,
    }
}

fn opened() -> pull_request::Done {
    pull_request::Done {
        opened: beadmux_core::pull_request::Opened {
            url: "https://example.test/pull/7".to_owned(),
            created: true,
            commits: 2,
        },
        comment: CommentOutcome::Added,
    }
}

fn prs_loaded(list: Vec<OpenPullRequest>) -> Msg {
    Msg::PullRequests {
        scope: PrScope::Mine,
        result: Ok(list),
    }
}

/// Presses `u` on the selected session and pushes to `main`.
fn push_to_main(app: &mut App) {
    press(app, 'u');
    update(app, pr_bases_msg());
    let cmds = update(app, key(KeyCode::Enter));
    let expected = open_pr("bdtest-hkd.2", "bead/bdtest-hkd.2-2", "main");
    assert!(cmds.contains(&expected), "{cmds:?}");
}

#[test]
fn the_push_marker_stays_from_u_to_the_list_after_the_job() {
    let bead = BeadId::from("bdtest-hkd.2");
    let branch = "bead/bdtest-hkd.2-2";
    let mut app = app_with_worktree(None);
    app.prs = PrEntry::new(PrScope::Mine);
    update(&mut app, prs_loaded(Vec::new()));
    assert!(!app.sending_pr(&bead));
    assert!(!app.animates());

    push_to_main(&mut app);
    assert!(app.pushing(branch));
    assert!(app.sending_pr(&bead));
    assert!(!app.sending_pr(&BeadId::from("bdtest-hkd.1")));
    assert!(app.animates());
    // Each step of the animation draws the tree again.
    let step = app.animation;
    app.take_dirty();
    update(&mut app, Msg::Animate);
    assert_eq!(app.animation, step + 1);
    assert!(app.take_dirty());

    // The job ends, and the marker waits for the list.
    let cmds = update(&mut app, pr_done(Ok(opened())));
    assert!(cmds.contains(&Cmd::LoadPullRequests(PrScope::Mine)));
    assert!(!app.pushing(branch), "a second `u` can push again");
    assert!(app.sending_pr(&bead));
    // `R` during the load: the running load can miss the pull request.
    press(&mut app, 'R');
    update(&mut app, prs_loaded(Vec::new()));
    assert!(app.sending_pr(&bead));
    update(&mut app, prs_loaded(testutil::open_prs()));
    assert!(!app.sending_pr(&bead));
    assert!(!app.animates());
    app.take_dirty();
    update(&mut app, Msg::Animate);
    assert!(!app.take_dirty(), "no marker, no animation");

    // A failed job removes the marker at once.
    push_to_main(&mut app);
    update(&mut app, pr_done(Err("the push failed".to_owned())));
    assert!(!app.sending_pr(&bead));
    update(&mut app, key(KeyCode::Esc));

    // A list that is not available loads no more.
    push_to_main(&mut app);
    update(&mut app, pr_done(Ok(opened())));
    press(&mut app, 'R');
    let unavailable = PrListError {
        text: "gh is not installed".to_owned(),
        unavailable: true,
    };
    update(
        &mut app,
        Msg::PullRequests {
            scope: PrScope::Mine,
            result: Err(unavailable),
        },
    );
    assert!(!app.sending_pr(&bead));

    // Without the section, no list comes: the marker goes with the job.
    let mut app = app_with_worktree(None);
    push_to_main(&mut app);
    assert!(app.sending_pr(&bead));
    update(&mut app, pr_done(Ok(opened())));
    assert!(!app.sending_pr(&bead));

    // A review agent of a pull request that is not in the list shows the
    // section without a list, so the marker also goes with the job.
    let mut review = testutil::extra_session("bdtest-hkd.1", AgentStatus::Idle, 9);
    review.session.name = "bdm-pr5-demo".to_owned();
    review.session.review = Some(beadmux_core::Review {
        number: 5,
        url: "https://example.test/demo/pull/5".to_owned(),
        head_oid: "5".repeat(40),
    });
    let mut list = app.sessions.as_ref().clone();
    list.push(review);
    update(&mut app, Msg::Sessions(Arc::new(list)));
    assert!(app.pr_section_shown() && !app.pr_list_on());
    push_to_main(&mut app);
    update(&mut app, pr_done(Ok(opened())));
    assert!(!app.sending_pr(&bead));
    assert!(!app.animates());
}

#[test]
fn esc_closes_the_base_branch_menu_without_a_pull_request() {
    let mut app = app_with_worktree(None);
    press(&mut app, 'u');
    update(&mut app, pr_bases_msg());
    let cmds = update(&mut app, key(KeyCode::Esc));
    assert!(app.overlay.is_none());
    assert!(
        !cmds
            .iter()
            .any(|c| matches!(c, Cmd::OpenPullRequest { .. }))
    );
    // A dialog that came after `u` keeps the keys.
    press(&mut app, 'u');
    press(&mut app, '?');
    update(&mut app, pr_bases_msg());
    assert!(matches!(app.overlay, Some(Overlay::Help { .. })));
}

#[test]
fn changes_that_are_not_committed_need_a_confirmation() {
    let counts = WorktreeCounts {
        changed_files: 2,
        untracked_files: 1,
        unmerged_commits: 1,
        base: "main".to_owned(),
        head: None,
        outside: None,
    };
    let mut app = app_with_worktree(Some(counts));
    press(&mut app, 'u');
    update(&mut app, pr_bases_msg());
    let cmds = update(&mut app, key(KeyCode::Enter));
    assert!(cmds.is_empty(), "{cmds:?}");
    assert!(matches!(
        app.overlay,
        Some(Overlay::ConfirmPr { uncommitted: 3, .. })
    ));
    update(&mut app, key(KeyCode::Char('n')));
    assert!(app.overlay.is_none());

    press(&mut app, 'u');
    update(&mut app, pr_bases_msg());
    update(&mut app, key(KeyCode::Enter));
    let cmds = press(&mut app, 'y');
    assert!(app.overlay.is_none());
    assert!(cmds.contains(&open_pr("bdtest-hkd.2", "bead/bdtest-hkd.2-2", "main")));
}

#[test]
fn a_session_without_a_worktree_and_a_failure_give_messages() {
    let mut app = loaded(120, 30);
    update(&mut app, Msg::Sessions(sessions()));
    select(&mut app, "bdtest-hkd.2");
    assert!(press(&mut app, 'u').is_empty());
    assert_eq!(
        flash_text(&app),
        "The agent bdm-bdtest-hkd_2 on bdtest-hkd.2 has no worktree, so it has no branch \
         for a pull request."
    );
    select(&mut app, "bdtest-k2m.1");
    assert!(press(&mut app, 'u').is_empty());

    // The error of git or gh shows in the error dialog.
    update(
        &mut app,
        Msg::PullRequestDone {
            bead: BeadId::from("bdtest-hkd.2"),
            branch: "bead/bdtest-hkd.2-2".to_owned(),
            result: Err("`gh pr view` failed: HTTP 401: Bad credentials".to_owned()),
        },
    );
    match &app.overlay {
        Some(Overlay::Error { title, body }) => {
            assert_eq!(title, "Cannot open a pull request for bdtest-hkd.2");
            assert!(body.contains("Bad credentials"), "{body}");
        }
        other => panic!("{other:?}"),
    }
    update(&mut app, key(KeyCode::Esc));

    // An open pull request and a comment that failed.
    let done = pull_request::Done {
        opened: beadmux_core::pull_request::Opened {
            url: "https://example.test/pull/7".to_owned(),
            created: false,
            commits: 1,
        },
        comment: CommentOutcome::Failed("bd is busy".to_owned()),
    };
    update(
        &mut app,
        Msg::PullRequestDone {
            bead: BeadId::from("bdtest-hkd.2"),
            branch: "bead/bdtest-hkd.2-2".to_owned(),
            result: Ok(done),
        },
    );
    assert_eq!(
        flash_text(&app),
        "The push updated the open pull request https://example.test/pull/7"
    );
    assert_eq!(
        app.notices.back().map(|(_, text)| text.as_str()),
        Some("Cannot add the comment PR: https://example.test/pull/7 to bdtest-hkd.2: bd is busy")
    );

    // A list error shows in the error dialog.
    let mut app = app_with_worktree(None);
    let msg = Msg::PrBases {
        bead: BeadId::from("bdtest-hkd.2"),
        name: "bdm-bdtest-hkd_2-2".to_owned(),
        branch: "bead/bdtest-hkd.2-2".to_owned(),
        result: Err("the main worktree has no branch checked out".to_owned()),
    };
    update(&mut app, msg);
    assert!(matches!(&app.overlay, Some(Overlay::Error { title, .. })
        if title == "Cannot list the branches for bead/bdtest-hkd.2-2"));
}

fn alt(c: char) -> Msg {
    Msg::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT))
}

fn alt_key(kind: KeyEventKind) -> Msg {
    let mut key = KeyEvent::new(
        KeyCode::Modifier(ModifierKeyCode::LeftAlt),
        KeyModifiers::ALT,
    );
    key.kind = kind;
    Msg::Key(key)
}

#[test]
fn alt_digits_go_to_the_roots_in_progress_then_to_the_closed_roots() {
    let mut app = App::new(testutil::init(120, 30));
    update(&mut app, Msg::BeadsLoaded(Ok(testutil::grouped_beads())));
    assert_eq!(
        app.number_targets(),
        [BeadId::from("x-a"), BeadId::from("x-b")]
    );
    update(&mut app, alt('2'));
    assert_eq!(selected(&app), "x-b");
    update(&mut app, alt('1'));
    assert_eq!(selected(&app), "x-a");
    update(&mut app, alt('3'));
    assert_eq!(selected(&app), "x-a", "no bead has the number 3");
    update(&mut app, alt('0'));
    assert!(app.title_selected());

    press(&mut app, 'a');
    update(&mut app, alt('3'));
    assert_eq!(selected(&app), "x-g", "the closed group follows");
    assert!(!app.title_selected());
}

#[test]
fn alt_digits_take_only_the_first_nine_roots() {
    let mut beads: Vec<Bead> = (0..12)
        .map(|n| {
            let mut b = testutil::grouped_beads().remove(0);
            b.id = BeadId::from(format!("x-{n:02}").as_str());
            b
        })
        .collect();
    beads[0].status = BeadStatus::Closed;
    let mut app = App::new(testutil::init(120, 30));
    update(&mut app, Msg::BeadsLoaded(Ok(beads)));
    press(&mut app, 'a');
    let targets = app.number_targets();
    assert_eq!(targets.len(), 9);
    assert!(
        !targets.contains(&BeadId::from("x-00")),
        "11 roots in progress come first"
    );
}

#[test]
fn alt_digit_ends_the_focus_and_selects_the_bead() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.1");
    update(&mut app, key(KeyCode::Enter));
    assert!(app.focus.is_some());
    update(&mut app, alt('0'));
    assert!(app.focus.is_none());
    assert!(app.title_selected());
}

#[test]
fn a_held_alt_shows_the_number_hints() {
    let mut app = loaded(120, 30);
    assert!(app.wants_all_keys());
    assert!(!app.number_hints_shown());
    update(&mut app, alt_key(KeyEventKind::Press));
    assert!(app.number_hints_shown());
    update(&mut app, alt_key(KeyEventKind::Repeat));
    assert!(app.number_hints_shown());
    update(&mut app, alt_key(KeyEventKind::Release));
    assert!(!app.number_hints_shown());

    update(&mut app, alt_key(KeyEventKind::Press));
    press(&mut app, 'j');
    assert!(
        !app.number_hints_shown(),
        "a key without Alt ends the hints"
    );

    press(&mut app, '/');
    assert!(!app.wants_all_keys(), "text input keeps the plain keys");
}

#[test]
fn the_number_hints_setting_always_and_never() {
    let mut init = testutil::init(120, 30);
    init.ui.number_hints = NumberHints::Always;
    let app = App::new(init);
    assert!(app.number_hints_shown());
    assert!(!app.wants_all_keys());

    let mut init = testutil::init(120, 30);
    init.ui.number_hints = NumberHints::Never;
    let mut app = App::new(init);
    update(&mut app, alt_key(KeyEventKind::Press));
    assert!(!app.number_hints_shown());
    assert!(!app.wants_all_keys());
}

fn modifier(code: ModifierKeyCode, kind: KeyEventKind) -> Msg {
    let mut key = KeyEvent::new(KeyCode::Modifier(code), KeyModifiers::NONE);
    key.kind = kind;
    Msg::Key(key)
}

#[test]
fn the_number_hints_end_when_alt_is_lost() {
    let mut app = loaded(120, 30);
    update(&mut app, alt_key(KeyEventKind::Press));
    update(&mut app, Msg::FocusLost);
    assert!(!app.number_hints_shown(), "another window took the release");

    update(&mut app, alt_key(KeyEventKind::Press));
    update(
        &mut app,
        Msg::Mouse(MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 5,
            row: 5,
            modifiers: KeyModifiers::NONE,
        }),
    );
    assert!(!app.number_hints_shown(), "a mouse event without Alt");

    update(&mut app, alt_key(KeyEventKind::Press));
    update(&mut app, alt('?'));
    assert!(app.overlay.is_some());
    assert!(!app.number_hints_shown(), "the help does not report Alt");
}

#[test]
fn an_alt_digit_without_a_bead_keeps_the_focus() {
    let mut app = loaded(120, 30);
    select(&mut app, "bdtest-hkd.1");
    update(&mut app, key(KeyCode::Enter));
    let cmds = update(&mut app, alt('7'));
    assert!(app.focus.is_some());
    assert!(
        matches!(
            cmds.as_slice(),
            [Cmd::SendInput { input: AgentInput::Key(key), .. }] if key == "M-7"
        ),
        "the agent gets the key"
    );
}

#[test]
fn caps_lock_gives_upper_case_in_the_full_key_mode() {
    let mut app = loaded(120, 30);
    let mut key = KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE);
    key.state = KeyEventState::CAPS_LOCK;
    update(&mut app, Msg::Key(key));
    assert!(!app.title_selected(), "Caps Lock g is G: the last bead");
    assert_eq!(selected(&app), ids(&app).last().map_or("", String::as_str));
}

#[test]
fn a_character_key_with_alt_gr_does_nothing() {
    let mut app = loaded(120, 30);
    let alt_gr = ModifierKeyCode::IsoLevel3Shift;
    update(&mut app, modifier(alt_gr, KeyEventKind::Press));
    press(&mut app, 'q');
    assert!(app.overlay.is_none(), "the composed character is not known");
    update(&mut app, modifier(alt_gr, KeyEventKind::Release));
    press(&mut app, 'q');
    assert!(matches!(app.overlay, Some(Overlay::ConfirmQuit)));
}

#[test]
fn a_key_release_does_not_redraw() {
    let mut app = loaded(120, 30);
    app.take_dirty();
    let mut key = KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE);
    key.kind = KeyEventKind::Release;
    update(&mut app, Msg::Key(key));
    assert!(!app.take_dirty());
    press(&mut app, 'j');
    assert!(app.take_dirty());
}

/// The changes of the project root in the session `name` of `list`.
fn with_root_changes(
    mut list: Vec<SessionView>,
    name: &str,
    branch: Option<&str>,
    files: usize,
) -> Vec<SessionView> {
    use beadmux_core::{RootChanges, RootHead};

    let head = branch.map(|to| {
        let head = |name: &str| RootHead::Branch(name.to_owned());
        (head("main"), head(to))
    });
    let view = list.iter_mut().find(|view| view.session.name == name);
    view.expect("session").root_changes = Some(RootChanges { head, files });
    list
}

/// The project session `name` that started `minutes` after the others.
fn root_session(name: &str, minutes: i64) -> SessionView {
    let mut view = session("", AgentStatus::Running);
    view.session.name = name.to_owned();
    view.session.created_at += TimeDelta::minutes(minutes);
    view
}

#[test]
fn a_change_of_the_project_root_gives_one_message() {
    let mut app = loaded(120, 30);
    // The message for `list`, empty when it gives none.
    let mut message = |list: Vec<SessionView>| {
        app.flash = None;
        update(&mut app, Msg::Sessions(Arc::new(list)));
        flash_text(&app).to_owned()
    };
    let one = || vec![root_session("bdm-root-demo", 0)];
    let changed = |branch, files| with_root_changes(one(), "bdm-root-demo", branch, files);
    assert_eq!(message(one()), "");
    assert_eq!(
        message(changed(None, 1)),
        "Project root: 1 file changed during the session bdm-root-demo."
    );
    // The same state and a new number of files give no message.
    assert_eq!(message(changed(None, 1)), "");
    assert_eq!(message(changed(None, 7)), "");
    assert_eq!(
        message(changed(Some("topic"), 7)),
        "Project root: branch main → topic, 7 files changed during the session bdm-root-demo."
    );
    assert_eq!(message(changed(Some("topic"), 7)), "");
    // The start state again, then a new change.
    assert_eq!(message(one()), "");
    assert!(message(changed(None, 2)).contains("2 files changed"));
}

#[test]
fn the_message_names_no_session_when_more_than_one_is_live_in_the_project_root() {
    let mut app = loaded(120, 30);
    let list = |other: SessionView| vec![root_session("bdm-root-demo", 0), other];
    let mut message = |list: Vec<SessionView>| {
        app.flash = None;
        update(&mut app, Msg::Sessions(Arc::new(Vec::new())));
        update(&mut app, Msg::Sessions(Arc::new(list)));
        flash_text(&app).to_owned()
    };
    // Two project sessions: one message, with the changes since the start
    // of the newest session.
    let two = list(root_session("bdm-root-demo-2", 5));
    let two = with_root_changes(two, "bdm-root-demo", None, 3);
    let two = with_root_changes(two, "bdm-root-demo-2", None, 1);
    assert_eq!(
        message(two),
        "Project root: 1 file changed during 2 live sessions."
    );
    // A bead session without a worktree also works in the project root.
    let bead = list(session("bdtest-hkd.2", AgentStatus::Running));
    let bead = with_root_changes(bead, "bdm-root-demo", None, 1);
    assert!(message(bead).ends_with("during 2 live sessions."));
    // These sessions do not count: a session with a worktree and an exited
    // session.
    for other in [
        crate::tui::testutil::extra_session("bdtest-hkd.2", AgentStatus::Running, 2),
        session("bdtest-hkd.2", AgentStatus::Exited { code: Some(0) }),
    ] {
        let list = with_root_changes(list(other), "bdm-root-demo", None, 1);
        assert!(message(list).ends_with("during the session bdm-root-demo."));
    }
}

#[test]
fn the_message_about_the_project_root_comes_after_the_waiting_message() {
    let mut app = loaded(120, 30);
    app.flash = None;
    let mut view = root_session("bdm-root-demo", 0);
    view.status = AgentStatus::Waiting;
    let list = with_root_changes(vec![view], "bdm-root-demo", None, 1);
    update(&mut app, Msg::Sessions(Arc::new(list)));
    assert!(flash_text(&app).contains("waits for input"));
    update(&mut app, Msg::Tick(clock() + TimeDelta::seconds(7)));
    assert!(flash_text(&app).starts_with("Project root: 1 file changed"));
}

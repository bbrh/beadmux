use std::sync::Arc;

use beadmux_beads::fake::FakeBeadsClient;
use beadmux_beads::{BeadId, Comment};
use beadmux_core::config::PrScope;
use beadmux_core::expected::SessionPaths;
use beadmux_core::promote::{Stage, Via};
use beadmux_core::promoter::{Hold, Outlook};
use beadmux_core::runtime::{CursorStyle, PaneCursor};
use beadmux_core::{AgentStatus, LockState};
use crossterm::event::KeyCode;
use insta::assert_snapshot;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::layout::Position;
use ratatui::style::Modifier;

use super::render;
use crate::tui::app::{App, Cmd, Msg, Overlay, StartField, update};
use crate::tui::exec::to_text;
use crate::tui::layout;
use crate::tui::testutil::{
    self, beads, clock, ctrl, key, loaded, model, models_loaded, press, press_start, select,
    session, type_text,
};
use crate::tui::theme;

fn terminal(app: &App) -> Terminal<TestBackend> {
    let mut terminal =
        Terminal::new(TestBackend::new(app.screen.width, app.screen.height)).unwrap();
    terminal
        .draw(|frame| {
            render(app, frame);
        })
        .unwrap();
    terminal
}

fn draw(app: &App) -> String {
    terminal(app).backend().to_string()
}

const PANE: &str = "\u{1b}[1m╭───────────────────────────────╮\u{1b}[0m
\u{1b}[1m│\u{1b}[0m ✻ Welcome to Claude Code!     \u{1b}[1m│\u{1b}[0m
\u{1b}[1m╰───────────────────────────────╯\u{1b}[0m

> Implement the session store with redis

\u{1b}[32m●\u{1b}[0m Read(src/session/store.rs)
\u{1b}[32m●\u{1b}[0m Update(src/session/store.rs)
  ⎿ Updated src/session/store.rs with 42 additions

";

#[test]
fn tree_with_marks_and_details() {
    let app = loaded(110, 20);
    assert_snapshot!(draw(&app));
}

#[test]
fn tree_styles_marks_and_selection() {
    let mut app = loaded(110, 20);
    select(&mut app, "bdtest-hkd.2");
    let terminal = terminal(&app);
    let buf = terminal.backend().buffer();
    // The project section uses the rows 1 to 5: the title, the start row,
    // Activity, Queue and the rule.
    assert_eq!(buf[(2, 1)].symbol(), "⌂");
    assert_eq!(buf[(2, 1)].fg, crate::tui::theme::ACCENT);
    assert_eq!(buf[(2, 3)].symbol(), "◷");
    assert_eq!(buf[(2, 3)].fg, theme::ACCENT);
    assert_eq!(buf[(2, 4)].symbol(), "≡");
    assert_eq!(buf[(2, 5)].symbol(), "─");
    assert_eq!(buf[(2, 5)].fg, crate::tui::theme::BORDER);
    let row = (0..buf.area.width)
        .map(|x| buf[(x, 7)].symbol().to_owned())
        .collect::<String>();
    assert!(row.contains("bdtest-hkd.2"), "{row}");
    let mark = (0..44).find(|&x| buf[(x, 7)].symbol() == "■").unwrap();
    assert_eq!(buf[(mark, 7)].fg, crate::tui::theme::GREEN);
    assert_eq!(buf[(5, 7)].bg, crate::tui::theme::SELECTION_BG);
    let waiting = (0..44).find(|&x| buf[(x, 8)].symbol() == "◆").unwrap();
    assert_eq!(buf[(waiting, 8)].fg, crate::tui::theme::AMBER);
    assert_ne!(buf[(5, 10)].bg, crate::tui::theme::SELECTION_BG);
    assert_ne!(buf[(5, 2)].bg, crate::tui::theme::SELECTION_BG);
    // The tree panel gets the keys: its border has the accent color.
    assert_eq!(buf[(0, 0)].fg, crate::tui::theme::ACCENT);
    assert_eq!(buf[(0, 6)].fg, crate::tui::theme::ACCENT);
    assert_eq!(buf[(44, 6)].fg, crate::tui::theme::ACCENT, "the separator");
    assert_eq!(
        buf[(109, 6)].fg,
        crate::tui::theme::BORDER,
        "the right border"
    );
}

#[tokio::test]
async fn details_view_with_markdown_dependencies_and_comments() {
    let mut app = loaded(110, 34);
    select(&mut app, "bdtest-hkd.2");
    update(&mut app, key(KeyCode::Tab));
    let client = FakeBeadsClient::with_beads(beads());
    client.set_comments(
        BeadId::from("bdtest-hkd.2"),
        vec![Comment {
            id: "c1".to_owned(),
            issue_id: BeadId::from("bdtest-hkd.2"),
            author: "bob".to_owned(),
            text: "Use the `redis` crate, not a *custom* client.".to_owned(),
            created_at: clock(),
        }],
    );
    let mut blocked = beads();
    for bead in &mut blocked {
        if bead.id.as_str() == "bdtest-hkd.1" {
            bead.dependencies = Some(vec![beadmux_beads::fake::dependency(
                "bdtest-hkd.1",
                "bdtest-hkd.2",
                beadmux_beads::DepKind::Blocks,
            )]);
        }
    }
    client.set_beads(blocked.clone());
    update(&mut app, Msg::BeadsLoaded(Ok(blocked)));
    update(&mut app, testutil::detail(&client, "bdtest-hkd.2").await);
    assert_snapshot!(draw(&app));
}

#[test]
fn agent_view_with_a_frame() {
    let mut app = loaded(110, 20);
    select(&mut app, "bdtest-hkd.2");
    update(
        &mut app,
        Msg::PaneFrame {
            name: "bdm-bdtest-hkd_2".to_owned(),
            scrollback: 0,
            text: to_text(PANE),
            cursor: None,
            alternate: false,
            history: None,
            mouse: false,
        },
    );
    assert_snapshot!(draw(&app));
}

#[test]
fn agent_view_shows_a_scrolled_alternate_screen() {
    let mut app = loaded(160, 20);
    select(&mut app, "bdtest-hkd.2");
    update(
        &mut app,
        Msg::PaneFrame {
            name: "bdm-bdtest-hkd_2".to_owned(),
            scrollback: 0,
            text: to_text(PANE),
            cursor: None,
            alternate: true,
            history: None,
            mouse: false,
        },
    );
    assert!(!draw(&app).contains("scrolled"));
    update(&mut app, key(KeyCode::PageUp));
    let screen = draw(&app);
    assert!(
        screen.contains("bdm-bdtest-hkd_2 · scrolled esc live"),
        "{screen}"
    );
    update(&mut app, key(KeyCode::Esc));
    assert!(!draw(&app).contains("scrolled"));
}

#[test]
fn focused_agent_view_with_the_pane_cursor() {
    let mut app = loaded(110, 20);
    select(&mut app, "bdtest-hkd.2");
    update(&mut app, key(KeyCode::Enter));
    update(
        &mut app,
        Msg::PaneFrame {
            name: "bdm-bdtest-hkd_2".to_owned(),
            scrollback: 0,
            text: to_text(PANE),
            cursor: Some(PaneCursor {
                x: 7,
                y: 4,
                visible: true,
                style: None,
            }),
            alternate: false,
            history: None,
            mouse: false,
        },
    );
    let mut terminal = terminal(&app);
    assert_snapshot!(terminal.backend().to_string());
    // The right panel starts at column 46, and its status line is row 1.
    terminal
        .backend_mut()
        .assert_cursor_position(Position::new(46 + 7, 2 + 4));
    let buf = terminal.backend().buffer();
    assert_eq!(buf[(44, 0)].fg, theme::ACCENT, "the separator is live");
    assert_eq!(buf[(109, 5)].fg, theme::ACCENT, "the right border is live");
    assert_eq!(buf[(0, 5)].fg, theme::BORDER, "the tree border is not");
}

#[test]
fn the_cursor_style_of_the_pane_shows_only_with_its_cursor() {
    let mut app = loaded(110, 20);
    select(&mut app, "bdtest-hkd.2");
    update(&mut app, key(KeyCode::Enter));
    let frame = |visible, style| Msg::PaneFrame {
        name: "bdm-bdtest-hkd_2".to_owned(),
        scrollback: 0,
        text: to_text(PANE),
        cursor: Some(PaneCursor {
            x: 7,
            y: 4,
            visible,
            style,
        }),
        alternate: false,
        history: None,
        mouse: false,
    };
    let style = |app: &App| {
        let mut style = None;
        let backend = TestBackend::new(app.screen.width, app.screen.height);
        Terminal::new(backend)
            .unwrap()
            .draw(|frame| style = Some(render(app, frame)))
            .unwrap();
        style.unwrap()
    };
    update(&mut app, frame(true, Some(CursorStyle::SteadyBar)));
    assert_eq!(style(&app), CursorStyle::SteadyBar);
    update(&mut app, frame(false, Some(CursorStyle::SteadyBar)));
    assert_eq!(style(&app), CursorStyle::Default, "a hidden cursor");
    update(&mut app, frame(true, None));
    assert_eq!(style(&app), CursorStyle::Default, "an unknown style");
    update(&mut app, frame(true, Some(CursorStyle::SteadyBar)));
    // The end of the live focus, then the input of the filter.
    update(&mut app, ctrl('q'));
    assert_eq!(app.focus, None);
    assert_eq!(style(&app), CursorStyle::Default, "no live focus");
    press(&mut app, '/');
    assert_eq!(style(&app), CursorStyle::Default, "an input of bdm");
}

#[test]
fn agent_view_of_an_exited_agent_without_a_frame() {
    let mut app = loaded(110, 12);
    let list = vec![session("bdtest-q7d", AgentStatus::Exited { code: Some(1) })];
    update(&mut app, Msg::Sessions(Arc::new(list)));
    select(&mut app, "bdtest-q7d");
    assert_snapshot!(draw(&app));
}

#[test]
fn narrow_layout_tree_and_right_panel() {
    let mut app = loaded(72, 14);
    select(&mut app, "bdtest-hkd.2");
    let tree = draw(&app);
    update(&mut app, key(KeyCode::Tab));
    update(
        &mut app,
        Msg::PaneFrame {
            name: "bdm-bdtest-hkd_2".to_owned(),
            scrollback: 0,
            text: to_text(PANE),
            cursor: None,
            alternate: false,
            history: None,
            mouse: false,
        },
    );
    let agent = draw(&app);
    assert_snapshot!(format!("{tree}\n{agent}"));
}

/// The end of each bead row, without the frame: the last 5 columns.
fn row_ends(width: u16) -> Vec<String> {
    let app = loaded(width, 20);
    draw(&app)
        .lines()
        .filter(|line| line.contains("bdtest-"))
        .filter_map(|line| line.strip_suffix(" │\""))
        .map(|line| {
            let chars: Vec<char> = line.chars().collect();
            chars[chars.len() - 5..].iter().collect()
        })
        .collect()
}

#[test]
fn a_narrow_tree_hides_the_ages_on_all_rows() {
    // At 43 columns each title keeps 12 columns or its full width.
    let ends = row_ends(43);
    let ages = [" 2d", "<1m", " 4m", " 5h", "12d", "45m", "30d"];
    assert!(ends.len() >= ages.len(), "{ends:?}");
    for (end, age) in ends.iter().zip(ages) {
        assert!(end.ends_with(&format!(" {age}")), "{end:?} has no {age:?}");
    }
    let ends = row_ends(42);
    assert!(ends.len() >= ages.len(), "{ends:?}");
    for (end, age) in ends.iter().zip(ages) {
        assert!(!end.ends_with(age), "{end:?} shows {age:?}");
    }
}

#[test]
fn full_screen_mode_of_the_tree_panel_and_of_the_focused_agent() {
    let mut app = loaded(110, 14);
    select(&mut app, "bdtest-hkd.2");
    let two_panels = draw(&app);
    update(&mut app, ctrl('z'));
    let tree = draw(&app);
    update(&mut app, ctrl('z'));
    update(&mut app, key(KeyCode::Enter));
    update(&mut app, ctrl('z'));
    update(
        &mut app,
        Msg::PaneFrame {
            name: "bdm-bdtest-hkd_2".to_owned(),
            scrollback: 0,
            text: to_text(PANE),
            cursor: None,
            alternate: false,
            history: None,
            mouse: false,
        },
    );
    let agent = draw(&app);
    update(&mut app, ctrl('q'));
    update(&mut app, key(KeyCode::Tab));
    let details = draw(&app);
    assert_snapshot!(format!("{two_panels}\n{tree}\n{agent}\n{details}"));
}

#[test]
fn help_overlay() {
    let mut app = loaded(110, 32);
    press(&mut app, '?');
    assert_snapshot!(draw(&app));
}

#[test]
fn help_search_grays_out_the_rows_that_do_not_match() {
    let mut app = loaded(110, 32);
    select(&mut app, "bdtest-hkd.2");
    press(&mut app, '?');
    type_text(&mut app, "agent");
    let terminal = terminal(&app);
    assert_eq!(terminal.backend().cursor_position(), Position::new(28, 3));
    let buf = terminal.backend().buffer();
    let at = |text: &str| find_text(buf, text).unwrap_or_else(|| panic!("no text {text}"));
    let (x, y) = at("Filter the tree");
    assert_eq!(buf[(x, y)].fg, theme::FAINT, "a row without a match");
    let (x, y) = at("Next or previous agent");
    assert_eq!(buf[(x, y)].fg, ratatui::style::Color::Reset, "a usable key");
    let hit = &buf[(x + 17, y)];
    assert_eq!((hit.symbol(), hit.fg), ("a", theme::ACCENT_BRIGHT));
    assert!(hit.modifier.contains(ratatui::style::Modifier::UNDERLINED));
    let (x, y) = at("Previous or next agent");
    assert_eq!(buf[(x, y)].fg, theme::DIM, "the bead has one agent");
    assert_snapshot!(terminal.backend().to_string());
}

#[test]
fn filter_line_while_typing_and_kept() {
    let mut app = loaded(110, 14);
    press(&mut app, '/');
    type_text(&mut app, "log");
    let typing = draw(&app);
    update(&mut app, key(KeyCode::Enter));
    select(&mut app, "bdtest-hkd.1");
    let kept = draw(&app);
    assert_snapshot!(format!("{typing}\n{kept}"));
}

#[test]
fn status_bar_messages_and_health() {
    let mut init = testutil::init(110, 10);
    init.tools.tmux = tmux_missing();
    init.tmux = Err("tmux is not installed. Install tmux 3.2 or later.".to_owned());
    let mut app = App::new(init);
    let first = draw(&app);
    update(&mut app, Msg::BeadsLoaded(Ok(beads())));
    press(&mut app, 't');
    let second = draw(&app);
    assert_snapshot!(format!("{first}\n{second}"));
}

fn tmux_missing() -> crate::context::ToolState {
    crate::context::ToolState::Missing("Install tmux 3.2 or later.".to_owned())
}

#[test]
fn small_terminal() {
    let mut app = App::new(testutil::init(20, 5));
    update(&mut app, Msg::BeadsLoaded(Ok(beads())));
    assert_snapshot!(draw(&app));
}

#[test]
fn status_menu_and_close_reason_dialogs() {
    let mut app = loaded(110, 14);
    select(&mut app, "bdtest-hkd.2");
    press(&mut app, 'm');
    press(&mut app, 'j');
    let menu = draw(&app);
    update(&mut app, key(KeyCode::Esc));
    press(&mut app, 'C');
    let empty = draw(&app);
    type_text(&mut app, "Done in main");
    let reason = draw(&app);
    assert_snapshot!(format!("{menu}\n{empty}\n{reason}"));
}

/// Picks each bead of `beads` with `space`.
fn pick(app: &mut App, beads: &[&str]) {
    for bead in beads {
        select(app, bead);
        press(app, ' ');
    }
}

#[test]
fn picked_rows_have_a_marker_and_the_status_bar_shows_their_number() {
    let mut app = loaded(110, 20);
    press(&mut app, 'a');
    pick(&mut app, &["bdtest-hkd.1", "bdtest-hkd.3", "bdtest-a91"]);
    select(&mut app, "bdtest-hkd.3");
    // The message of `a` leaves the status bar: the hints show.
    update(
        &mut app,
        Msg::Tick(clock() + chrono::TimeDelta::seconds(10)),
    );
    let tree = draw(&app);
    // The closed bead is skipped: the titles give the two numbers.
    press(&mut app, 'm');
    let menu = draw(&app);
    update(&mut app, key(KeyCode::Esc));
    press(&mut app, 'C');
    type_text(&mut app, "Done in main");
    let reason = draw(&app);
    assert!(reason.contains("⏎ close the beads  esc cancel"), "{reason}");
    assert_snapshot!(format!("{tree}\n{menu}\n{reason}"));
}

#[test]
fn the_picked_marker_shows_together_with_the_selection_highlight() {
    let mut app = loaded(110, 20);
    pick(&mut app, &["bdtest-hkd.2"]);
    select(&mut app, "bdtest-hkd.2");
    let terminal = terminal(&app);
    let buf = terminal.backend().buffer();
    // The rows 7 and 8 are `bdtest-hkd.2` and `bdtest-hkd.1`. The marker is
    // in the padding column between the border and the row.
    assert!(tree_line(buf, 7).contains("bdtest-hkd.2"));
    let marker = &buf[(1, 7)];
    assert_eq!(marker.symbol(), theme::PICKED_GLYPH.to_string());
    assert_eq!(marker.fg, theme::ACCENT_BRIGHT);
    assert_eq!(marker.bg, theme::SELECTION_BG, "the selected row");
    assert_eq!(buf[(1, 8)].symbol(), " ", "a row that is not picked");

    // The marker stays when the selection goes to a different row.
    press(&mut app, 'j');
    let terminal = self::terminal(&app);
    let buf = terminal.backend().buffer();
    assert_eq!(buf[(1, 7)].symbol(), theme::PICKED_GLYPH.to_string());
    assert_ne!(buf[(1, 7)].bg, theme::SELECTION_BG);
    let status = (0..buf.area.width)
        .map(|x| buf[(x, buf.area.height - 2)].symbol().to_owned())
        .collect::<String>();
    assert!(status.contains("▌ 1 picked  bd ✓"), "{status}");
    assert!(
        status.contains("space pick  esc clear  t start  c claim"),
        "{status}"
    );
}

#[test]
fn help_with_picked_beads_marks_the_keys_that_apply_to_them() {
    // The search scrolls to `+` in the group `Queue`. The screen has the
    // rows for the group `Beads` below it.
    let mut app = loaded(110, 120);
    press(&mut app, 'g');
    press(&mut app, '?');
    type_text(&mut app, "picked");
    let terminal = terminal(&app);
    let buf = terminal.backend().buffer();
    let fg = |text: &str| {
        let (x, y) = find_text(buf, text).unwrap_or_else(|| panic!("no text {text}"));
        buf[(x, y)].fg
    };
    // No bead is picked, and the title row of the project is selected.
    assert_eq!(fg("Remove all beads from the"), theme::DIM);
    assert_eq!(fg("Copy the bead id, or"), theme::DIM);
    assert_eq!(fg("Start an agent on each"), theme::DIM);
    update(&mut app, key(KeyCode::Esc));

    // A closed picked bead: `o` applies, and `c` does not.
    press(&mut app, 'a');
    pick(&mut app, &["bdtest-a91"]);
    press(&mut app, 'g');
    press(&mut app, '?');
    type_text(&mut app, "picked");
    let terminal = self::terminal(&app);
    let buf = terminal.backend().buffer();
    let fg = |text: &str| {
        let (x, y) = find_text(buf, text).unwrap_or_else(|| panic!("no text {text}"));
        buf[(x, y)].fg
    };
    let usable = ratatui::style::Color::Reset;
    assert_eq!(fg("Remove all beads from the"), usable);
    assert_eq!(fg("Copy the bead id, or"), usable);
    assert_eq!(fg("Start an agent on each"), usable, "no agent on the bead");
    assert_eq!(fg("Reopen a closed bead, or"), usable);
    assert_eq!(fg("Claim the bead, or"), theme::DIM);
    assert_eq!(fg("Pick the bead, or"), theme::DIM, "not on a bead row");
    assert_snapshot!(terminal.backend().to_string());
}

/// Loads the beads again with these labels: `auth` and `ui` on 3 beads,
/// `backend` on 2 beads, `billing` and `docs` on 1 bead.
fn with_labels(app: &mut App) {
    let mut beads = beads();
    for bead in &mut beads {
        let labels: &[&str] = match bead.id.as_str() {
            "bdtest-hkd" => &["auth"],
            "bdtest-hkd.1" => &["auth", "ui"],
            "bdtest-hkd.2" => &["auth", "backend"],
            "bdtest-hkd.3" => &["ui"],
            "bdtest-k2m.1" => &["backend", "billing"],
            "bdtest-a91" => &["docs", "ui"],
            _ => &[],
        };
        bead.labels = labels.iter().map(|l| (*l).to_owned()).collect();
    }
    update(app, Msg::BeadsLoaded(Ok(beads)));
}

#[test]
fn new_bead_form() {
    let mut app = loaded(110, 24);
    with_labels(&mut app);
    select(&mut app, "bdtest-hkd.1");
    press(&mut app, '+');
    let empty = draw(&app);
    type_text(&mut app, "Fix the login");
    let mut terminal = terminal(&app);
    let title = terminal.backend().to_string();
    // The form starts in the column 2 of the screen. Then come the border,
    // the padding, the pointer and the label `Title` with 2 spaces.
    terminal
        .backend_mut()
        .assert_cursor_position(Position::new(2 + 2 + 2 + 7 + 13, 2));
    update(&mut app, key(KeyCode::BackTab));
    type_text(&mut app, "ui, auth");
    for _ in 0..4 {
        update(&mut app, key(KeyCode::BackTab));
    }
    press(&mut app, 'e');
    update(&mut app, key(KeyCode::Tab));
    let priority = draw(&app);
    assert_snapshot!(format!("{empty}\n{title}\n{priority}"));
}

#[test]
fn edit_bead_form() {
    let mut app = loaded(110, 24);
    with_labels(&mut app);
    select(&mut app, "bdtest-hkd.2");
    press(&mut app, 'e');
    let title = draw(&app);
    update(&mut app, key(KeyCode::Tab));
    let description = draw(&app);
    // From the description to the status, after the type.
    for _ in 0..5 {
        update(&mut app, key(KeyCode::Tab));
    }
    update(&mut app, key(KeyCode::Right));
    let status = draw(&app);
    assert_snapshot!(format!("{title}\n{description}\n{status}"));
}

#[test]
fn narrow_bead_form_puts_the_fields_below_the_text() {
    let mut app = loaded(80, 30);
    with_labels(&mut app);
    select(&mut app, "bdtest-hkd.2");
    press(&mut app, 'e');
    for _ in 0..2 {
        update(&mut app, key(KeyCode::BackTab));
    }
    assert_snapshot!(draw(&app));
}

#[test]
fn small_bead_form_shows_the_top_labels_that_fit() {
    // Two columns: the list stops at the bottom of the right column.
    let mut wide = loaded(110, 15);
    with_labels(&mut wide);
    press(&mut wide, '+');
    let wide = draw(&wide);
    // A narrow form keeps the rows of the text fields: no list.
    let mut narrow = loaded(80, 24);
    with_labels(&mut narrow);
    press(&mut narrow, '+');
    let narrow = draw(&narrow);
    assert_snapshot!(format!("{wide}\n{narrow}"));
}

#[test]
fn a_low_bead_form_scrolls_to_the_active_field() {
    let mut app = loaded(110, 15);
    press(&mut app, '+');
    assert!(!draw(&app).contains("Labels"));
    update(&mut app, key(KeyCode::BackTab));
    let screen = draw(&app);
    assert!(screen.contains("› Labels"), "{screen}");
    update(&mut app, key(KeyCode::BackTab));
    let screen = draw(&app);
    assert!(screen.contains("› Paths"), "{screen}");
    update(&mut app, key(KeyCode::BackTab));
    let screen = draw(&app);
    assert!(screen.contains("› Feature"), "{screen}");
}

#[test]
fn a_change_outside_the_expected_paths_shows_a_marker_and_a_window() {
    let mut app = loaded(120, 24);
    let mut show = |outside: Option<Vec<String>>, accepted: &[&str]| {
        let mut view = session("bdtest-hkd.2", AgentStatus::Running);
        let mut paths = SessionPaths::new(vec!["src/a".to_owned()]);
        paths.accepted = accepted.iter().map(|p| (*p).to_owned()).collect();
        view.session.paths = Some(paths);
        view.session.worktree = Some(beadmux_core::Worktree {
            path: "/repo/.bdm/worktrees/x".into(),
            branch: "bead/x".to_owned(),
            chosen: false,
        });
        let beadmux_core::WorktreeState::Known(mut counts) = counts(1, 0, 0) else {
            panic!("the counts are known");
        };
        counts.outside = outside.map(Arc::new);
        view.worktree_state = Some(beadmux_core::WorktreeState::Known(counts));
        update(&mut app, Msg::Sessions(Arc::new(vec![view])));
        select(&mut app, "bdtest-hkd.2");
        press(&mut app, '2');
        let main = draw(&app);
        press(&mut app, 'p');
        let window = draw(&app);
        update(&mut app, key(KeyCode::Esc));
        (main, window)
    };
    let outside = vec!["docs/a.md".to_owned(), "x\u{1b}[2J".to_owned()];
    let (main, window) = show(Some(outside.clone()), &[]);
    assert!(main.contains(" ±!"), "{main}");
    assert!(window.contains("Accept 2 changes outside? y/n"), "{window}");
    assert!(window.contains("  docs/a.md"), "{window}");
    assert!(window.contains(r#"  "x\u{1b}[2J""#), "{window}");
    // An accepted path is not open.
    let (main, window) = show(Some(vec!["docs/a.md".to_owned()]), &["docs/a.md"]);
    assert!(!main.contains("±!"), "{main}");
    assert!(window.contains("No change outside is open."), "{window}");
    let (main, window) = show(None, &[]);
    assert!(!main.contains("±!"), "{main}");
    assert!(window.contains("unknown"), "{window}");
}

#[test]
fn the_folder_picker_shows_checkboxes() {
    let mut app = loaded(80, 24);
    let mut beads = beads();
    let bead = beads.iter_mut().find(|b| b.id.as_str() == "bdtest-hkd.2");
    let value = r#"["src/a"]"#.to_owned();
    bead.unwrap().metadata.insert("bdm_paths".to_owned(), value);
    update(&mut app, Msg::BeadsLoaded(Ok(beads)));
    select(&mut app, "bdtest-hkd.2");
    press(&mut app, 'e');
    // From the title back to the labels, then to the paths.
    for _ in 0..2 {
        update(&mut app, key(KeyCode::BackTab));
    }
    let screen = draw(&app);
    assert!(screen.contains("src/a"), "{screen}");
    press(&mut app, ' ');
    let folders = ["docs", "src", "src/a", "src/a/b", "src/b"];
    let folders = folders.map(str::to_owned).to_vec();
    update(&mut app, Msg::Folders(Ok(folders)));
    let screen = draw(&app);
    for part in ["›   [ ] docs", "▾ [-] src", "▸ [x] a", "  [ ] b"] {
        assert!(screen.contains(part), "{part:?} is not in {screen}");
    }
}

#[tokio::test]
async fn the_details_show_a_discovered_from_link_in_both_directions() {
    let (origin, found) = ("bdtest-hkd.2", "bdtest-q7d");
    let mut beads = beads();
    let bead = beads.iter_mut().find(|b| b.id.as_str() == found).unwrap();
    bead.dependencies = Some(vec![beadmux_beads::fake::dependency(
        found,
        origin,
        beadmux_beads::DepKind::DiscoveredFrom,
    )]);
    let client = FakeBeadsClient::with_beads(beads.clone());
    let mut app = loaded(120, 30);
    update(&mut app, Msg::BeadsLoaded(Ok(beads)));
    let has_link = |app: &App, id: &str, label: &str, other: &str| {
        let lines = crate::tui::details::lines(app, &BeadId::from(id), 100);
        lines.iter().any(|line| {
            let line = line.to_string();
            line.trim_start().starts_with(&format!("{label:<11}")) && line.contains(other)
        })
    };
    // First with the links of the tree, then with the loaded details.
    for from_details in [false, true] {
        if from_details {
            update(&mut app, testutil::detail(&client, origin).await);
            update(&mut app, testutil::detail(&client, found).await);
        }
        assert!(has_link(&app, found, "found in", origin), "{from_details}");
        assert!(has_link(&app, origin, "found", found), "{from_details}");
    }
}

#[test]
fn the_details_show_the_promotion_and_its_origin() {
    let mut app = loaded(120, 30);
    app.project.promote.stages = vec![Stage {
        name: "main".to_owned(),
        branch: "trunk".to_owned(),
        via: Via::Pr,
    }];
    let mut beads = beads();
    beads[0]
        .metadata
        .insert("bdm_promote".to_owned(), "main".to_owned());
    assert_eq!(beads[0].id.as_str(), "bdtest-hkd");
    update(&mut app, Msg::BeadsLoaded(Ok(beads)));
    let text = |id: &str| {
        let lines = crate::tui::details::lines(&app, &BeadId::from(id), 100);
        let lines: Vec<String> = lines.iter().map(ToString::to_string).collect();
        lines.join("\n")
    };
    let row = "finish at main: trunk (pull request)";
    assert!(text("bdtest-hkd").contains(row));
    assert!(!text("bdtest-hkd").contains("from bdtest-hkd"));
    assert!(text("bdtest-hkd.2").contains(&format!("{row}  from bdtest-hkd")));
    assert!(!text("bdtest-q7d").contains("finish at"));
}

#[test]
fn bead_form_without_labels_shows_no_label_list() {
    let mut app = loaded(80, 30);
    let mut beads = beads();
    for bead in &mut beads {
        bead.labels.clear();
    }
    update(&mut app, Msg::BeadsLoaded(Ok(beads)));
    press(&mut app, '+');
    let screen = draw(&app);
    let lines: Vec<&str> = screen.lines().collect();
    let labels = lines.iter().position(|l| l.contains("Labels")).unwrap();
    assert!(lines[labels + 1].contains('╰'), "{screen}");
}

#[test]
fn new_bead_form_with_a_long_description() {
    let mut app = loaded(110, 24);
    select(&mut app, "bdtest-hkd.1");
    press(&mut app, '+');
    type_text(&mut app, "Fix the login");
    update(&mut app, key(KeyCode::Tab));
    let text = "The login form fails when the password has a space. Check the form \
        and the API handler.\n\nSteps:\n1. Open the login page.\n\
        2. Type a password with a space.\n3. Press Enter.\n4. See the error.\n\n\
        Expected: the login works.";
    update(&mut app, Msg::Paste(text.to_owned()));
    // The active description gets the free rows: 9 of its 10 rows show,
    // and the cursor is on the last row. The text starts in the column
    // 2 + 2 + 2.
    let mut at_end = terminal(&app);
    let end = at_end.backend().to_string();
    at_end
        .backend_mut()
        .assert_cursor_position(Position::new(6 + 26, 13));
    for _ in 0..8 {
        update(&mut app, key(KeyCode::Up));
    }
    let mut at_start = terminal(&app);
    let start = at_start.backend().to_string();
    at_start
        .backend_mut()
        .assert_cursor_position(Position::new(6 + 26, 5));
    // An inactive field shows its first rows.
    update(&mut app, key(KeyCode::Tab));
    let design = draw(&app);
    assert_snapshot!(format!("{end}\n{start}\n{design}"));
}

/// Opens `Advanced` and selects the field `field` of the start window.
fn start_field(app: &mut App, field: StartField) {
    let selected = |app: &App, field| matches!(&app.overlay, Some(Overlay::StartForm(form)) if form.field == field);
    let shows = matches!(&app.overlay, Some(Overlay::StartForm(f)) if f.fields().contains(&field));
    if !shows {
        start_field(app, StartField::Advanced);
        press(app, 'l');
    }
    for _ in 0..20 {
        if selected(app, field) {
            return;
        }
        update(app, key(KeyCode::Tab));
    }
    panic!("no field {field:?}");
}

#[test]
fn start_window_of_the_picked_beads() {
    let mut app = loaded(110, 14);
    // `bdtest-hkd.2` has a live agent: the title gives the two numbers.
    pick(&mut app, &["bdtest-hkd.2", "bdtest-k2m.1", "bdtest-q7d"]);
    press(&mut app, 't');
    let window = draw(&app);
    assert!(
        window.contains(" Start on 2 of 3 picked beads "),
        "{window}"
    );
    assert!(!window.contains("Terminal"), "{window}");
    assert!(!window.contains("Branch"), "{window}");
    update(&mut app, key(KeyCode::Enter));
    let starting = draw(&app);
    assert_snapshot!(format!("{window}\n{starting}"));
}

#[test]
fn start_window_of_a_bead_a_terminal_and_the_project_section() {
    let mut app = loaded(110, 18);
    select(&mut app, "bdtest-k2m.1");
    press(&mut app, 't');
    press(&mut app, 'j');
    start_field(&mut app, StartField::Branch);
    let mut at_branch = terminal(&app);
    let bead = at_branch.backend().to_string();
    // The window starts in the column 17. Then come the border, the
    // padding, the pointer and the label `Directory` with 2 spaces.
    at_branch
        .backend_mut()
        .assert_cursor_position(Position::new(17 + 2 + 2 + 11, 12));
    type_text(&mut app, "bug");
    let invalid = draw(&app);
    type_text(&mut app, "/login fix");
    let named = draw(&app);
    update(&mut app, key(KeyCode::Esc));
    press(&mut app, 't');
    update(&mut app, key(KeyCode::Left));
    let shell = draw(&app);
    update(&mut app, key(KeyCode::Esc));
    press(&mut app, 'g');
    press(&mut app, 't');
    let project = draw(&app);
    assert_snapshot!(format!("{bead}\n{invalid}\n{named}\n{shell}\n{project}"));
}

#[test]
fn start_window_with_a_promotion() {
    let mut app = loaded(110, 24);
    app.project.promote.stages = vec![Stage {
        name: "main".to_owned(),
        branch: "trunk".to_owned(),
        via: Via::Pr,
    }];
    let window = |app: &mut App, stage: &str| {
        let mut beads = beads();
        let bead = beads.iter_mut().find(|b| b.id.as_str() == "bdtest-k2m.1");
        let metadata = &mut bead.unwrap().metadata;
        metadata.insert("bdm_promote".to_owned(), stage.to_owned());
        if stage == "none" {
            metadata.insert("bdm_feature_branch".to_owned(), "a b".to_owned());
        }
        update(app, Msg::BeadsLoaded(Ok(beads)));
        select(app, "bdtest-k2m.1");
        press(app, 't');
        let screen = draw(app);
        update(app, key(KeyCode::Esc));
        screen
    };
    let screen = window(&mut app, "main");
    for part in [
        "Finish at",
        "Finish at: local work",
        "then you: review bead/bdtest-k2m.1",
        "● none",
        "○ main",
        "trunk (pull request)",
        "base branch trunk",
        "paths not set",
    ] {
        assert!(screen.contains(part), "{part:?} is not in {screen}");
    }
    // The chosen stage shows its plan with the holds.
    let mut app = loaded(110, 40);
    app.project.promote.stages = vec![Stage {
        name: "main".to_owned(),
        branch: "trunk".to_owned(),
        via: Via::Pr,
    }];
    let mut list = beads();
    let bead = list.iter_mut().find(|b| b.id.as_str() == "bdtest-k2m.1");
    let metadata = &mut bead.unwrap().metadata;
    metadata.insert("bdm_promote".to_owned(), "main".to_owned());
    update(&mut app, Msg::BeadsLoaded(Ok(list)));
    select(&mut app, "bdtest-k2m.1");
    let cmds = press(&mut app, 't');
    let load = cmds.into_iter().find_map(|cmd| match cmd {
        Cmd::LoadOutlook(bead, stage) => Some((bead, stage)),
        _ => None,
    });
    let (bead, stage) = load.unwrap();
    while !matches!(&app.overlay, Some(Overlay::StartForm(f)) if f.field == StartField::Promote) {
        update(&mut app, key(KeyCode::Tab));
    }
    press(&mut app, 'l');
    assert!(draw(&app).contains("reading the branches for the plan"));
    let found = Outlook {
        has_remote: true,
        holds: vec![Hold::CheckedOut {
            branch: "trunk".to_owned(),
            path: "/app".into(),
            update: false,
        }],
        unread: None,
    };
    update(&mut app, Msg::Outlook { bead, stage, found });
    let screen = draw(&app);
    for part in [
        "Finish at: a pull request to trunk",
        "push bead/bdtest-k2m.1 to origin",
        "held: ",
        "asks you",
        "then you: merge the pull request",
    ] {
        assert!(screen.contains(part), "{part:?} is not in {screen}");
    }

    update(&mut app, key(KeyCode::Esc));
    let screen = window(&mut app, "none");
    assert!(
        screen.contains("the feature branch is not valid"),
        "{screen}"
    );
}

#[test]
fn start_window_with_the_model_list() {
    let mut app = loaded(80, 18);
    select(&mut app, "bdtest-k2m.1");
    press(&mut app, 't');
    let loading = draw(&app);
    let mut first = model("model-a[1m]", "Alpha", Some(&["low", "high"]));
    first.description = Some("The most capable model for complex work".to_owned());
    let others = ["Beta", "Gamma", "Delta"].map(|name| model(name, name, Some(&[])));
    let models = std::iter::once(first).chain(others).collect();
    models_loaded(&mut app, "claude", models);
    start_field(&mut app, StartField::Model);
    start_field(&mut app, StartField::Start);
    let short = draw(&app);
    start_field(&mut app, StartField::Model);
    update(&mut app, key(KeyCode::Right));
    let active = draw(&app);
    start_field(&mut app, StartField::Start);
    press(&mut app, 'l');
    update(
        &mut app,
        Msg::ModelsLoaded {
            agent: "codex".to_owned(),
            result: Err("exit status 1".to_owned()),
        },
    );
    let failed = draw(&app);
    press(&mut app, 'l');
    let values = (0..78).map(|n| format!("provider-{}/model-number-{n}", n % 3));
    let models = values.map(|value| model(&value, &value, None)).collect();
    models_loaded(&mut app, "opencode", models);
    let closed = draw(&app);
    start_field(&mut app, StartField::Model);
    for _ in 0..20 {
        update(&mut app, key(KeyCode::Right));
    }
    let long = draw(&app);
    type_text(&mut app, "r-7");
    let filtered = draw(&app);
    type_text(&mut app, "x");
    let no_match = draw(&app);
    let screens = [
        loading, short, active, failed, closed, long, filtered, no_match,
    ];
    assert_snapshot!(screens.join("\n"));
}

#[test]
fn start_window_with_the_profiles() {
    let mut init = testutil::init(80, 20);
    init.project.routing = testutil::routing(&[
        ("architect", "claude", "model-a", "high"),
        ("quick", "codex", "model-b", "extra"),
    ]);
    let mut app = App::new(init);
    update(&mut app, Msg::BeadsLoaded(Ok(beads())));
    select(&mut app, "bdtest-k2m.1");
    press(&mut app, 't');
    models_loaded(
        &mut app,
        "claude",
        vec![model("model-a", "Alpha", Some(&["low", "high"]))],
    );
    let none = draw(&app);
    start_field(&mut app, StartField::Profile);
    press(&mut app, 'l');
    let supported = draw(&app);
    press(&mut app, 'l');
    let not_checked = draw(&app);
    let entry = model("model-b", "Beta", Some(&["low"]));
    models_loaded(&mut app, "codex", vec![entry]);
    let unsupported = draw(&app);
    press(&mut app, 'h');
    for _ in 0..2 {
        update(&mut app, key(KeyCode::Tab));
    }
    press(&mut app, 'h');
    let changed = draw(&app);
    assert_snapshot!([none, supported, not_checked, unsupported, changed].join("\n"));
}

#[test]
fn the_cursor_is_in_the_filter_of_the_model_field() {
    let mut app = loaded(80, 18);
    select(&mut app, "bdtest-k2m.1");
    press(&mut app, 't');
    start_field(&mut app, StartField::Model);
    type_text(&mut app, "def");
    let mut screen = terminal(&app);
    let text = screen.backend().to_string();
    let row = text.lines().position(|line| line.contains("› Model"));
    let row = u16::try_from(row.expect("the model field")).expect("a row");
    // The border, the padding, the pointer and the label with its spaces.
    screen
        .backend_mut()
        .assert_cursor_position(Position::new(2 + 2 + 2 + 11 + 3, row));
}

#[test]
fn start_window_with_the_effort_of_the_setting() {
    let open = |effort: &str, (width, height): (u16, u16)| {
        let mut init = testutil::init(width, height);
        init.agents[0].effort = Some(effort.to_owned());
        let mut app = App::new(init);
        update(&mut app, Msg::BeadsLoaded(Ok(beads())));
        select(&mut app, "bdtest-k2m.1");
        press(&mut app, 't');
        start_field(&mut app, StartField::Effort);
        app
    };
    let valid = draw(&open("high", (80, 14)));
    // The agent does not have the level: no choice is selected.
    let unknown = draw(&open("huge", (80, 14)));
    // The rows wrap in a narrow window.
    let narrow = draw(&open("huge", (40, 20)));
    assert_snapshot!(format!("{valid}\n{unknown}\n{narrow}"));
    // The smallest screen hides the last fields and their cursor.
    let mut smallest = open("high", layout::MIN_SIZE);
    for _ in 0..5 {
        draw(&smallest);
        update(&mut smallest, key(KeyCode::Tab));
    }
}

#[test]
fn terminal_menu_with_the_branches_and_a_window_of_a_long_list() {
    let mut app = loaded(110, 12);
    let dirs = testutil::terminal_dirs();
    update(&mut app, Msg::TerminalDirs { dirs, error: None });
    press(&mut app, 'j');
    let short = draw(&app);
    update(&mut app, key(KeyCode::Esc));
    let mut dirs = testutil::terminal_dirs();
    dirs.extend((1..=8).map(|n| beadmux_core::terminal::TerminalDir {
        path: format!("/work/demo/.bdm/worktrees/bdm-x_{n}").into(),
        branch: Some(format!("bead/x.{n}")),
        root: false,
    }));
    update(&mut app, Msg::TerminalDirs { dirs, error: None });
    for _ in 0..9 {
        press(&mut app, 'j');
    }
    let long = draw(&app);
    assert_snapshot!(format!("{short}\n{long}"));
}

#[test]
fn terminal_rows_in_the_tree_and_the_pane_of_a_terminal() {
    let mut app = loaded(110, 18);
    update(&mut app, Msg::Terminals(testutil::terminals()));
    select(&mut app, "bdtest-hkd.2");
    // The session row of the agent is above the terminal rows.
    press(&mut app, 'j');
    press(&mut app, 'j');
    update(
        &mut app,
        Msg::PaneFrame {
            name: "bdmsh-bdm-bdtest-hkd_2-1a2b3c4d".to_owned(),
            scrollback: 0,
            text: to_text("~/demo $ npm run dev\n\n  ready on http://localhost:3000\n"),
            cursor: None,
            alternate: false,
            history: None,
            mouse: false,
        },
    );
    let bead = draw(&app);
    press(&mut app, 'g');
    press(&mut app, 'j');
    press(&mut app, 'j');
    let project = draw(&app);
    assert_snapshot!(format!("{bead}\n{project}"));
}

#[test]
fn pull_request_section_and_rows_below_a_bead() {
    let mut app = testutil::with_prs(110, 24);
    select(&mut app, "bdtest-hkd.2");
    press(&mut app, 'j');
    let row = draw(&app);
    press(&mut app, 'g');
    press(&mut app, 'j');
    press(&mut app, 'j');
    press(&mut app, 'j');
    press(&mut app, 'j');
    press(&mut app, 'j');
    let title = draw(&app);
    press(&mut app, 'h');
    let collapsed = draw(&app);
    assert_snapshot!(format!("{row}\n{title}\n{collapsed}"));
}

#[test]
fn pull_request_rows_have_colored_checks() {
    let mut app = testutil::with_prs(110, 24);
    select(&mut app, "bdtest-hkd.2");
    let terminal = terminal(&app);
    let buf = terminal.backend().buffer();
    let find = |glyph: &str| {
        (0..buf.area.height)
            .flat_map(|y| (0..44).map(move |x| (x, y)))
            .find(|&(x, y)| buf[(x, y)].symbol() == glyph)
            .expect("glyph")
    };
    let passing = find("✓");
    assert_eq!(buf[passing].fg, theme::GREEN);
    let failing = find("✕");
    assert_eq!(buf[failing].fg, theme::RED);
    // The title of the section uses the accent color.
    assert_eq!(buf[(4, 5)].symbol(), "P");
    assert_eq!(buf[(4, 5)].fg, theme::ACCENT);
}

#[test]
fn a_pull_request_row_shows_the_mark_of_its_review_agents() {
    let mut app = testutil::with_prs(110, 26);
    let mut list = testutil::sessions().as_ref().clone();
    let mut review = session("bdtest-a91", AgentStatus::Waiting);
    review.session.name = "bdm-pr8-demo".to_owned();
    review.session.review = Some(beadmux_core::Review {
        number: 8,
        url: "https://example.test/demo/pull/8".to_owned(),
        head_oid: format!("{:040x}", 8),
    });
    list.push(review);
    update(&mut app, Msg::Sessions(Arc::new(list)));
    let frame = draw(&app);
    let waiting = AgentStatus::Waiting.glyph();
    let rows: Vec<&str> = frame
        .lines()
        .filter(|line| line.contains("Fix typo"))
        .collect();
    assert_eq!(rows.len(), 3, "{frame}");
    for row in rows {
        let tree = row.split('│').nth(1).unwrap_or_default();
        // The pull request rows have the mark, the bead row does not.
        assert_eq!(tree.contains("#8"), tree.contains(waiting), "{tree:?}");
    }
}

#[test]
fn a_pull_request_that_is_not_in_the_list_keeps_a_row_with_its_review_mark() {
    let mut app = testutil::with_prs(110, 26);
    let mut list = testutil::sessions().as_ref().clone();
    let mut review = session("", AgentStatus::Waiting);
    review.session.name = "bdm-pr5-demo".to_owned();
    review.session.review = Some(beadmux_core::Review {
        number: 5,
        url: "https://example.test/demo/pull/5".to_owned(),
        head_oid: format!("{:040x}", 5),
    });
    list.push(review);
    update(&mut app, Msg::Sessions(Arc::new(list)));
    let frame = draw(&app);
    // The status bar names the pull request too, without the glyph.
    let rows: Vec<&str> = frame.lines().filter(|line| line.contains("· #5")).collect();
    assert_eq!(rows.len(), 1, "{frame}");
    let tree = rows[0].split('│').nth(1).unwrap_or_default();
    assert!(tree.contains("· #5 not in the list"), "{tree:?}");
    assert!(tree.contains(AgentStatus::Waiting.glyph()), "{tree:?}");
}

#[test]
fn stop_terminal_and_remove_dialogs_name_the_terminals() {
    let mut app = loaded(110, 14);
    update(&mut app, Msg::Terminals(testutil::terminals()));
    select(&mut app, "bdtest-hkd.2");
    press(&mut app, 'j');
    press(&mut app, 'j');
    press(&mut app, 'x');
    let stop = draw(&app);
    update(&mut app, key(KeyCode::Esc));
    let mut exited = session("bdtest-hkd.2", AgentStatus::Exited { code: Some(0) });
    exited.session.worktree = Some(beadmux_core::Worktree {
        path: "/work/demo/.bdm/worktrees/bdm-bdtest-hkd_2".into(),
        branch: "bead/bdtest-hkd.2".to_owned(),
        chosen: false,
    });
    update(&mut app, Msg::Sessions(Arc::new(vec![exited])));
    press(&mut app, 'k');
    press(&mut app, 'D');
    let remove = draw(&app);
    assert_snapshot!(format!("{stop}\n{remove}"));
}

#[test]
fn start_confirmation_dialog() {
    let mut app = loaded(110, 12);
    select(&mut app, "bdtest-hkd.2");
    press(&mut app, 'w');
    assert_snapshot!(draw(&app));
}

#[test]
fn remove_confirmation_dialog_and_its_hints() {
    let mut app = loaded(110, 14);
    let exited = AgentStatus::Exited { code: Some(0) };
    let mut view = session("bdtest-hkd.2", exited);
    view.session.worktree = Some(beadmux_core::Worktree {
        path: "/work/demo/.bdm/worktrees/bdm-bdtest-hkd_2".into(),
        branch: "bead/bdtest-hkd.2".to_owned(),
        chosen: false,
    });
    view.worktree_state = Some(beadmux_core::WorktreeState::Known(
        beadmux_core::WorktreeCounts {
            changed_files: 2,
            untracked_files: 1,
            unmerged_commits: 4,
            base: "main".to_owned(),
            head: None,
            outside: None,
        },
    ));
    update(&mut app, Msg::Sessions(Arc::new(vec![view])));
    select(&mut app, "bdtest-hkd.2");
    let hints = draw(&app);
    press(&mut app, 'D');
    let dialog = draw(&app);
    // The status bar is the line above the bottom border.
    let status = hints.lines().rev().nth(1).unwrap_or_default().to_owned();
    assert_snapshot!(format!("{status}\n{dialog}"));
}

#[test]
fn remove_dialog_and_hints_of_an_exited_project_session() {
    let mut app = loaded(110, 14);
    let mut view = session("", AgentStatus::Exited { code: Some(0) });
    view.session.name = "bdm-root-demo".to_owned();
    update(&mut app, Msg::Sessions(Arc::new(vec![view])));
    press(&mut app, 'g');
    press(&mut app, 'j');
    let hints = draw(&app);
    press(&mut app, 'D');
    let dialog = draw(&app);
    // The status bar is the line above the bottom border.
    let status = hints.lines().rev().nth(1).unwrap_or_default().to_owned();
    assert_snapshot!(format!("{status}\n{dialog}"));
}

#[test]
fn the_dialogs_of_the_lock_and_the_state_of_a_locked_session() {
    let mut app = loaded(110, 14);
    let mut view = session("", AgentStatus::Idle);
    view.session.name = "bdm-root-demo".to_owned();
    view.session.root_lock = Some(LockState::Locked);
    update(&mut app, Msg::Sessions(Arc::new(vec![view])));
    press(&mut app, 'g');
    press(&mut app, 'j');
    press(&mut app, 'U');
    let unlock = draw(&app);
    press(&mut app, 'n');
    let offer = testutil::root_pull(testutil::pull_state());
    update(&mut app, Msg::RootPull(Some(offer)));
    let note = draw(&app);
    press(&mut app, 'F');
    let pull = draw(&app);
    assert_snapshot!(format!("{unlock}\n{note}\n{pull}"));
}

#[test]
fn quit_confirmation_dialog() {
    let mut app = loaded(110, 12);
    press(&mut app, 'q');
    assert_snapshot!(draw(&app));
}

#[test]
fn agent_view_with_two_sessions() {
    let mut app = loaded(110, 12);
    let list = vec![
        session("bdtest-hkd.2", AgentStatus::Running),
        testutil::extra_session("bdtest-hkd.2", AgentStatus::Waiting, 2),
        session("bdtest-hkd.1", AgentStatus::Idle),
    ];
    update(&mut app, Msg::Sessions(Arc::new(list)));
    select(&mut app, "bdtest-hkd.2");
    let waiting = draw(&app);
    press(&mut app, ']');
    update(
        &mut app,
        Msg::PaneFrame {
            name: "bdm-bdtest-hkd_2".to_owned(),
            scrollback: 0,
            text: to_text(PANE),
            cursor: None,
            alternate: false,
            history: None,
            mouse: false,
        },
    );
    let running = draw(&app);
    assert_snapshot!(format!("{waiting}\n{running}"));
}

#[test]
fn session_rows_below_a_bead_with_two_agents_and_a_terminal() {
    let mut app = loaded(110, 14);
    let mut first = session("bdtest-hkd.2", AgentStatus::Running);
    first.pane_title = Some("Implement the session store with redis".to_owned());
    let mut second = testutil::extra_session("bdtest-hkd.2", AgentStatus::Waiting, 2);
    second.session.agent = "codex".to_owned();
    let list = vec![first, second, session("bdtest-hkd.1", AgentStatus::Idle)];
    update(&mut app, Msg::Sessions(Arc::new(list)));
    let mut terminals = testutil::terminals().as_ref().clone();
    terminals.truncate(1);
    update(&mut app, Msg::Terminals(Arc::new(terminals)));
    select(&mut app, "bdtest-hkd.2");
    press(&mut app, 'j');
    press(&mut app, 'j');
    assert_snapshot!(draw(&app));
}

/// An app with custom names: the first agent on `bdtest-hkd.2`, a project
/// session and the terminal of `bdtest-hkd.2`. The agents have pane titles.
fn renamed_app() -> App {
    let mut app = loaded(110, 30);
    let mut first = session("bdtest-hkd.2", AgentStatus::Running);
    first.pane_title = Some("Implement the session store".to_owned());
    first.session.custom_name = Some("Store work".to_owned());
    let second = testutil::extra_session("bdtest-hkd.2", AgentStatus::Waiting, 2);
    let mut root = session("", AgentStatus::Idle);
    root.session.name = "bdm-root-demo".to_owned();
    root.pane_title = Some("Root task".to_owned());
    root.session.custom_name = Some("Root work".to_owned());
    let idle = session("bdtest-hkd.1", AgentStatus::Idle);
    update(
        &mut app,
        Msg::Sessions(Arc::new(vec![first, second, idle, root])),
    );
    let mut terminals = testutil::terminals().as_ref().clone();
    terminals.truncate(1);
    terminals[0].custom_name = Some("Dev server".to_owned());
    update(&mut app, Msg::Terminals(Arc::new(terminals)));
    app
}

#[test]
fn custom_names_replace_the_default_labels() {
    let mut app = renamed_app();
    select(&mut app, "bdtest-hkd.2");
    press(&mut app, 'j');
    let screen = draw(&app);
    assert!(screen.contains("■ claude · Store work"), "{screen}");
    assert!(!screen.contains("Implement the session"), "{screen}");
    assert!(screen.contains("◆ claude · started 10:02"), "{screen}");
    assert!(screen.contains("□ Root work"), "{screen}");
    assert!(!screen.contains("Root task"), "{screen}");
    assert!(screen.contains("$ Dev server"), "{screen}");
    // The Agent view shows the custom name after the status.
    assert!(
        screen.contains("■ Running · Store work · claude"),
        "{screen}"
    );

    // The project summary lists the sessions by their custom names.
    press(&mut app, 'g');
    let summary = draw(&app);
    for name in ["Store work", "Root work", "bdtest-hkd.2"] {
        assert!(summary.contains(name), "{name}: {summary}");
    }
}

#[test]
fn the_rename_dialog_shows_the_name_and_the_default_name() {
    let mut app = renamed_app();
    select(&mut app, "bdtest-hkd.2");
    press(&mut app, 'j');
    press(&mut app, 'E');
    let named = draw(&app);
    update(&mut app, key(KeyCode::Esc));
    press(&mut app, 'j');
    press(&mut app, 'E');
    let unnamed = draw(&app);
    assert_snapshot!(format!("{named}\n{unnamed}"));
}

#[test]
fn help_overlay_scrolls_on_a_small_terminal() {
    let mut app = loaded(110, 20);
    press(&mut app, '?');
    let top = draw(&app);
    update(&mut app, key(KeyCode::End));
    let bottom = draw(&app);
    assert_snapshot!(format!("{top}\n{bottom}"));
}

#[test]
fn the_panel_with_the_keys_has_the_accent_border() {
    let on_activity = |width| {
        let mut app = loaded(width, 20);
        press(&mut app, 'k');
        press(&mut app, 'k');
        assert!(app.activity_selected());
        app
    };
    let mut app = on_activity(110);
    update(&mut app, key(KeyCode::Enter));
    let terminal = terminal(&app);
    let buf = terminal.backend().buffer();
    // The right panel gets the keys: its border has the accent color.
    assert_eq!(buf[(44, 0)].fg, theme::ACCENT, "the separator");
    assert_eq!(buf[(109, 5)].fg, theme::ACCENT, "the right border");
    assert_eq!(buf[(0, 5)].fg, theme::BORDER, "the tree border");
    update(&mut app, key(KeyCode::Esc));
    assert!(!app.right_has_keys());
    let terminal = self::terminal(&app);
    let buf = terminal.backend().buffer();
    assert_eq!(
        buf[(0, 5)].fg,
        theme::ACCENT,
        "Esc gives the keys to the tree"
    );
    assert_eq!(buf[(44, 0)].fg, theme::ACCENT, "the separator of the tree");
    assert_eq!(buf[(109, 5)].fg, theme::BORDER, "Esc removes the accent");

    // The one-panel layouts also mark the Activity focus: the narrow layout
    // and the full-screen mode.
    let mut narrow = on_activity(60);
    update(&mut narrow, key(KeyCode::Enter));
    assert!(narrow.activity.focus && narrow.right_visible());
    let terminal = self::terminal(&narrow);
    assert_eq!(terminal.backend().buffer()[(59, 5)].fg, theme::ACCENT);
    let mut full = on_activity(110);
    update(&mut full, key(KeyCode::Enter));
    update(&mut full, testutil::ctrl('z'));
    assert!(full.full_screen && full.activity.focus && full.right_visible());
    let terminal = self::terminal(&full);
    let buf = terminal.backend().buffer();
    assert_eq!(buf[(0, 5)].fg, theme::ACCENT, "the left border");
    assert_eq!(buf[(109, 5)].fg, theme::ACCENT, "the right border");

    // The tree panel in the full-screen mode and in the narrow layout.
    let mut full = on_activity(110);
    update(&mut full, testutil::ctrl('z'));
    assert!(full.full_screen && !full.right_visible());
    let terminal = self::terminal(&full);
    let buf = terminal.backend().buffer();
    assert_eq!(buf[(0, 5)].fg, theme::ACCENT, "the left border");
    assert_eq!(buf[(109, 5)].fg, theme::ACCENT, "the right border");
    let narrow = on_activity(60);
    assert!(!narrow.right_visible());
    let terminal = self::terminal(&narrow);
    assert_eq!(terminal.backend().buffer()[(59, 5)].fg, theme::ACCENT);
}

#[test]
fn project_section_with_the_start_row() {
    let mut app = loaded(110, 14);
    press(&mut app, 'k');
    press(&mut app, 'k');
    press(&mut app, 'k');
    let start = draw(&app);
    press_start(&mut app);
    let starting = draw(&app);
    assert_snapshot!(format!("{start}\n{starting}"));
}

#[test]
fn a_starting_agent_marks_the_bead_row_at_once() {
    let mut app = loaded(110, 20);
    select(&mut app, "bdtest-k2m.1");
    press_start(&mut app);
    let drawn = terminal(&app);
    let buf = drawn.backend().buffer();
    let y = (0..buf.area.height)
        .find(|&y| tree_line(buf, y).contains("bdtest-k2m.1"))
        .unwrap();
    // The starting agent replaces the status of the bead and of its parent.
    for (y, id, x) in [(y, "P2 bdtest-k2m.1", 6), (y - 1, "P2 bdtest-k2m ", 4)] {
        let line = tree_line(buf, y);
        assert!(line.contains(&format!("◧ {id}")), "{line}");
        assert_eq!(line.matches('◧').count(), 1, "{line}");
        assert_eq!(buf[(x, y)].symbol(), "◧", "{line}");
        assert_eq!(buf[(x, y)].fg, theme::TEAL);
    }
}

#[test]
fn project_section_with_its_sessions_and_the_confirmation() {
    let mut app = loaded(110, 16);
    let mut first = session("", AgentStatus::Idle);
    first.session.name = "bdm-root-demo".to_owned();
    let mut second = session("", AgentStatus::Waiting);
    second.session.name = "bdm-root-demo-2".to_owned();
    second.session.created_at += chrono::TimeDelta::minutes(1);
    let mut list = testutil::sessions().as_ref().clone();
    list.extend([first, second]);
    update(&mut app, Msg::Sessions(Arc::new(list)));
    let bead = draw(&app);
    // `g` selects the title row, and `j` the first project session.
    press(&mut app, 'g');
    press(&mut app, 'j');
    update(
        &mut app,
        Msg::PaneFrame {
            name: "bdm-root-demo".to_owned(),
            scrollback: 0,
            text: to_text("> \n"),
            cursor: None,
            alternate: false,
            history: None,
            mouse: false,
        },
    );
    let project = draw(&app);
    press(&mut app, 'P');
    let confirm = draw(&app);
    press(&mut app, 'y');
    let more = draw(&app);
    assert_snapshot!(format!("{bead}\n{project}\n{confirm}\n{more}"));
}

/// A project session with a pane title, `idle` minutes after its last
/// activity.
fn project_session(
    name: &str,
    status: AgentStatus,
    title: Option<&str>,
    idle: i64,
) -> beadmux_core::runtime::SessionView {
    let mut view = session("", status);
    view.session.name = name.to_owned();
    view.pane_title = title.map(str::to_owned);
    view.last_activity = clock() - chrono::TimeDelta::minutes(idle);
    view
}

/// An app with two project sessions with pane titles, and the git state of
/// the project root.
fn project_app(width: u16) -> App {
    let mut app = loaded(width, 16);
    let title = "Worktrees and sandboxing for new agents";
    let list = vec![
        project_session("bdm-root-demo", AgentStatus::Idle, Some(title), 4),
        project_session(
            "bdm-root-demo-2",
            AgentStatus::Running,
            Some("Open beads cleanup"),
            12,
        ),
    ];
    update(&mut app, Msg::Sessions(Arc::new(list)));
    let root = beadmux_core::RootState {
        branch: Some("main".to_owned()),
        uncommitted: 3,
    };
    update(&mut app, Msg::RootState(Some(root)));
    app
}

#[test]
fn project_section_shows_the_pane_titles_the_ages_and_the_git_state() {
    let mut app = project_app(110);
    press(&mut app, 'g');
    press(&mut app, 'j');
    update(
        &mut app,
        Msg::PaneFrame {
            name: "bdm-root-demo".to_owned(),
            scrollback: 0,
            text: to_text("> \n"),
            cursor: None,
            alternate: false,
            history: None,
            mouse: false,
        },
    );
    let wide = draw(&app);
    // A narrow tree hides the ages first. The labels and the statuses stay.
    let narrow = draw(&project_app(34));
    let narrower = draw(&project_app(30));
    for line in [2, 3] {
        let row = |screen: &str| screen.lines().nth(line).unwrap_or_default().to_owned();
        assert!(row(&narrow).contains("m "), "{}", row(&narrow));
        assert!(!row(&narrower).contains("m "), "{}", row(&narrower));
    }
    assert_snapshot!(format!("{wide}\n{narrow}\n{narrower}"));
}

/// A project session of `agent` that started `started` minutes before the
/// clock. With `owner`, it is a helper session.
fn helper_session(
    name: &str,
    agent: &str,
    status: AgentStatus,
    started: i64,
    idle: i64,
    owner: Option<&str>,
) -> beadmux_core::runtime::SessionView {
    let mut view = project_session(name, status, None, idle);
    view.session.agent = agent.to_owned();
    view.session.created_at = clock() - chrono::TimeDelta::minutes(started);
    view.session.owner = owner.map(str::to_owned);
    view
}

/// The project section of ARCHITECTURE 9.7: the owner `bdm-root-demo` with
/// two helper sessions, and one more project session that started before
/// the helper sessions.
fn helper_app(width: u16) -> App {
    let mut app = loaded(width, 24);
    let owner = Some("bdm-root-demo");
    let mut first = helper_session("bdm-root-demo", "claude", AgentStatus::Running, 94, 1, None);
    first.pane_title = Some("Plan the release".to_owned());
    let mut review = helper_session("bdm-root-demo-4", "claude", AgentStatus::Idle, 34, 5, owner);
    review.session.custom_name = Some("Review #7".to_owned());
    let list = vec![
        first,
        helper_session(
            "bdm-root-demo-2",
            "claude",
            AgentStatus::Idle,
            84,
            120,
            None,
        ),
        helper_session(
            "bdm-root-demo-3",
            "codex",
            AgentStatus::Waiting,
            52,
            12,
            owner,
        ),
        review,
    ];
    update(&mut app, Msg::Sessions(Arc::new(list)));
    let root = beadmux_core::RootState {
        branch: Some("main".to_owned()),
        uncommitted: 3,
    };
    update(&mut app, Msg::RootState(Some(root)));
    app
}

/// The first column of `text` on the line `y` of the screen.
fn column_of(buf: &ratatui::buffer::Buffer, y: u16, text: &str) -> Option<u16> {
    let chars: Vec<String> = text.chars().map(String::from).collect();
    let len = u16::try_from(chars.len()).ok()?;
    (0..buf.area.width.saturating_sub(len))
        .find(|&x| (0..len).all(|i| buf[(x + i, y)].symbol() == chars[usize::from(i)]))
}

#[test]
fn project_section_shows_the_helper_sessions_below_their_owner() {
    let mut app = helper_app(140);
    // The title row, then the first helper row.
    press(&mut app, 'g');
    press(&mut app, 'j');
    press(&mut app, 'j');
    let drawn = terminal(&app);
    let buf = drawn.backend().buffer();
    let tree = app.areas().tree.unwrap();
    let rows = [
        ("  ■ Plan the release", "Running"),
        ("    ◆ codex · started 09:12", "Waiting"),
        ("    □ Review #7", "Idle"),
        ("  □ claude · started 08:40", "Idle"),
    ];
    let mut status_columns = Vec::new();
    let mut ends = Vec::new();
    for (y, (label, status)) in (tree.y + 1..).zip(rows) {
        assert_eq!(
            column_of(buf, y, label),
            Some(tree.x),
            "line {y}:\n{}",
            draw(&app)
        );
        let status_x = column_of(buf, y, status).filter(|&x| x < tree.right());
        assert!(status_x.is_some(), "no status on line {y}");
        status_columns.push(status_x);
        let end = (tree.x..tree.right())
            .rev()
            .find(|&x| buf[(x, y)].symbol() != " ");
        ends.push(end);
    }
    assert!(
        status_columns.iter().all(|&x| x == status_columns[0]),
        "the statuses are in one column: {status_columns:?}"
    );
    assert!(
        ends.iter().all(|&x| x == ends[0]),
        "the ages end in one column: {ends:?}"
    );
    assert_snapshot!(draw(&app));
}

#[test]
fn a_changed_project_root_marks_the_project_sessions_and_gives_a_message() {
    use beadmux_core::{RootChanges, RootHead};

    let mut app = helper_app(160);
    app.flash = None;
    let head = |name: &str| RootHead::Branch(name.to_owned());
    let changes = RootChanges {
        head: Some((head("main"), head("bug/parser"))),
        files: 3,
    };
    let mut list = app.sessions.as_ref().clone();
    // The owner and one helper session started before the change.
    for name in ["bdm-root-demo", "bdm-root-demo-3"] {
        let view = list.iter_mut().find(|view| view.session.name == name);
        view.unwrap().root_changes = Some(changes.clone());
    }
    let before = app.sessions.clone();
    update(&mut app, Msg::Sessions(Arc::new(list)));
    press(&mut app, 'g');
    press(&mut app, 'j');
    let changed = draw(&app);
    assert!(changed.contains("  ■± Plan the release"), "{changed}");
    assert!(
        changed.contains("    ◆± codex · started 09:12"),
        "{changed}"
    );
    assert_snapshot!(changed);
    // The mark goes away with the changes.
    update(&mut app, Msg::Sessions(before));
    assert!(!draw(&app).contains('±'));
}

#[test]
fn the_agent_view_of_a_helper_session_names_its_owner() {
    let mut app = helper_app(160);
    press(&mut app, 'g');
    press(&mut app, 'j');
    let header = |app: &App| {
        let drawn = terminal(app);
        let buf = drawn.backend().buffer();
        let right = app.areas().right.unwrap();
        (right.x..right.right())
            .map(|x| buf[(x, right.y)].symbol().to_owned())
            .collect::<String>()
    };
    assert!(!header(&app).contains("helper of"), "{}", header(&app));
    press(&mut app, 'j');
    assert!(
        header(&app).contains("bdm-root-demo-3 · helper of bdm-root-demo"),
        "{}",
        header(&app)
    );
    // The last project session has no owner.
    press(&mut app, 'j');
    press(&mut app, 'j');
    assert!(header(&app).contains("bdm-root-demo-2"), "{}", header(&app));
    assert!(!header(&app).contains("helper of"), "{}", header(&app));
}

/// A branch review session of `branch` (`bdm review --branch`) with a
/// detached worktree, `started` minutes before the clock.
fn branch_review_session(
    name: &str,
    branch: &str,
    status: AgentStatus,
    started: i64,
    owner: Option<&str>,
) -> beadmux_core::runtime::SessionView {
    let mut view = helper_session(name, "claude", status, started, 3, owner);
    view.session.branch_review = Some(beadmux_core::BranchReview {
        branch: branch.to_owned(),
        base: "main".to_owned(),
        head_oid: "0123456789abcdef0123456789abcdef01234567".to_owned(),
    });
    view.session.worktree = Some(beadmux_core::Worktree {
        path: format!("/repo/.bdm/worktrees/{name}").into(),
        branch: String::new(),
        chosen: false,
    });
    view.session.sandbox = Some(true);
    view
}

/// [`helper_app`] with two branch review sessions: the older one has no
/// owner, the newer one is a helper session of `bdm-root-demo`.
fn branch_review_app(width: u16) -> App {
    let mut app = helper_app(width);
    let mut list = app.sessions.as_ref().clone();
    list.extend([
        branch_review_session(
            "bdm-review-bug-parser",
            "bug/parser",
            AgentStatus::Running,
            99,
            None,
        ),
        branch_review_session(
            "bdm-review-bead-x-1",
            "bead/x-1",
            AgentStatus::Waiting,
            20,
            Some("bdm-root-demo"),
        ),
    ]);
    update(&mut app, Msg::Sessions(Arc::new(list)));
    app
}

#[test]
fn project_section_shows_a_branch_review_below_its_owner_or_at_the_end() {
    let mut app = branch_review_app(140);
    press(&mut app, 'g');
    let drawn = terminal(&app);
    let buf = drawn.backend().buffer();
    let tree = app.areas().tree.unwrap();
    // The project sessions and their helper rows come first, the oldest
    // first. The branch review without an owner comes last, also when it
    // is the oldest session.
    let rows = [
        "  ■ Plan the release",
        "    ◆ codex · started 09:12",
        "    □ Review #7",
        "    ◆ review bead/x-1",
        "  □ claude · started 08:40",
        "  ■ review bug/parser",
    ];
    for (y, label) in (tree.y + 1..).zip(rows) {
        assert_eq!(
            column_of(buf, y, label),
            Some(tree.x),
            "line {y}:\n{}",
            draw(&app)
        );
    }
    assert_snapshot!(draw(&app));
}

#[test]
fn the_agent_view_of_a_branch_review_names_the_branch_and_the_commit() {
    let mut app = branch_review_app(160);
    press(&mut app, 'g');
    for _ in 0..6 {
        press(&mut app, 'j');
    }
    let drawn = terminal(&app);
    let buf = drawn.backend().buffer();
    let right = app.areas().right.unwrap();
    let header: String = (right.x..right.right())
        .map(|x| buf[(x, right.y)].symbol().to_owned())
        .collect();
    assert!(
        header.contains("review of bug/parser at 0123456 · "),
        "{header}"
    );
    assert!(header.contains("bdm-review-bug-parser"), "{header}");
    assert!(!header.contains("helper of"), "{header}");
}

#[test]
fn agent_view_with_a_wider_tree_panel() {
    let mut app = loaded(110, 20);
    select(&mut app, "bdtest-hkd.2");
    press(&mut app, '>');
    press(&mut app, '>');
    assert_eq!(app.tree_percent, 50);
    update(
        &mut app,
        Msg::PaneFrame {
            name: "bdm-bdtest-hkd_2".to_owned(),
            scrollback: 0,
            text: to_text(PANE),
            cursor: None,
            alternate: false,
            history: None,
            mouse: false,
        },
    );
    assert_snapshot!(draw(&app));
}

/// The position of the first cell of `text` on the screen.
fn find_text(buf: &ratatui::buffer::Buffer, text: &str) -> Option<(u16, u16)> {
    let chars: Vec<String> = text.chars().map(String::from).collect();
    let len = u16::try_from(chars.len()).ok()?;
    (0..buf.area.height).find_map(|y| {
        (0..buf.area.width.saturating_sub(len))
            .find(|&x| (0..len).all(|i| buf[(x + i, y)].symbol() == chars[usize::from(i)]))
            .map(|x| (x, y))
    })
}

/// The text of the tree panel on line `y`, without the trailing spaces.
fn tree_line(buf: &ratatui::buffer::Buffer, y: u16) -> String {
    let line: String = (1..44).map(|x| buf[(x, y)].symbol()).collect();
    line.trim_end().to_owned()
}

#[test]
fn an_empty_line_separates_the_groups_of_the_tree() {
    let mut app = App::new(testutil::init(110, 20));
    update(&mut app, Msg::BeadsLoaded(Ok(testutil::grouped_beads())));
    press(&mut app, 'a');
    let drawn = terminal(&app);
    let buf = drawn.backend().buffer();
    // The bead rows start below the project section, on line 6.
    let lines: Vec<String> = (6..15).map(|y| tree_line(buf, y)).collect();
    let ids: Vec<&str> = lines
        .iter()
        .map(|l| l.split_whitespace().nth(2).unwrap_or(""))
        .collect();
    assert_eq!(
        ids,
        ["x-a", "x-b", "", "x-c", "x-d", "x-e", "x-f", "", "x-g"]
    );

    let mut app = App::new(testutil::init(110, 12));
    update(&mut app, Msg::BeadsLoaded(Ok(testutil::grouped_beads())));
    press(&mut app, 'a');
    press(&mut app, 'G');
    let drawn = terminal(&app);
    let buf = drawn.backend().buffer();
    let last = 6 + u16::try_from(app.tree_height()).unwrap() - 1;
    assert!(
        tree_line(buf, last).contains("x-g"),
        "{}",
        tree_line(buf, last)
    );
    assert_eq!(tree_line(buf, last - 1), "");
    assert!(tree_line(buf, last - 2).contains("x-f"));
}

/// A session on `bead_id` in the worktree `bead/<id>` with a git state.
fn worktree_session(
    bead_id: &str,
    status: AgentStatus,
    state: beadmux_core::WorktreeState,
) -> beadmux_core::runtime::SessionView {
    let mut view = session(bead_id, status);
    view.session.worktree = Some(beadmux_core::Worktree {
        path: format!("/work/demo/.bdm/worktrees/{}", view.session.name).into(),
        branch: format!("bead/{bead_id}"),
        chosen: false,
    });
    view.worktree_state = Some(state);
    view
}

fn counts(changed: u32, untracked: u32, unmerged: u32) -> beadmux_core::WorktreeState {
    beadmux_core::WorktreeState::Known(beadmux_core::WorktreeCounts {
        changed_files: changed,
        untracked_files: untracked,
        unmerged_commits: unmerged,
        base: "main".to_owned(),
        head: None,
        outside: None,
    })
}

#[test]
fn agent_view_and_tree_show_the_git_state_of_the_worktrees() {
    let mut app = loaded(110, 12);
    let list = vec![
        // Work that is not committed and commits that are not merged.
        worktree_session("bdtest-hkd.2", AgentStatus::Running, counts(3, 1, 2)),
        // An exited agent with a commit that is not merged.
        worktree_session(
            "bdtest-hkd.1",
            AgentStatus::Exited { code: Some(0) },
            counts(0, 0, 1),
        ),
        // A clean and merged worktree has no marker.
        worktree_session("bdtest-hkd.3", AgentStatus::Idle, counts(0, 0, 0)),
        worktree_session(
            "bdtest-a91",
            AgentStatus::Idle,
            beadmux_core::WorktreeState::Unknown,
        ),
    ];
    update(&mut app, Msg::Sessions(Arc::new(list)));
    select(&mut app, "bdtest-hkd.2");
    let running = draw(&app);
    select(&mut app, "bdtest-hkd.1");
    let exited = draw(&app);
    select(&mut app, "bdtest-hkd.3");
    let clean = draw(&app);
    press(&mut app, 'a');
    select(&mut app, "bdtest-a91");
    let unknown = draw(&app);
    assert_snapshot!(format!("{running}\n{exited}\n{clean}\n{unknown}"));
}

/// The tree row of the bead `id`, and its cells.
fn bead_row(app: &App, id: &str) -> (String, Vec<ratatui::buffer::Cell>) {
    let drawn = terminal(app);
    let buf = drawn.backend().buffer();
    let y = (0..buf.area.height)
        .find(|&y| tree_line(buf, y).contains(&format!(" {id} ")))
        .unwrap();
    let cells = (1..44).map(|x| buf[(x, y)].clone()).collect();
    (tree_line(buf, y), cells)
}

/// The work marker on the tree row of the bead `id`. It is after a space, or
/// after `✕` when the agent exited.
fn work_marker(app: &App, id: &str, exited: bool) -> ratatui::buffer::Cell {
    let (line, cells) = bead_row(app, id);
    let x = cells
        .iter()
        .rposition(|cell| ["±", "↑"].contains(&cell.symbol()))
        .unwrap();
    let before = if exited { "✕" } else { " " };
    assert_eq!(cells[x - 1].symbol(), before, "{line}");
    cells[x].clone()
}

#[test]
fn a_live_agent_replaces_the_bead_status() {
    let row = |statuses: &[AgentStatus]| {
        let mut app = loaded(110, 20);
        let views = statuses.iter().enumerate().map(|(i, &status)| {
            let mut view = session("bdtest-hkd.3", status);
            view.session.name.push_str(&format!("-{i}"));
            view
        });
        update(&mut app, Msg::Sessions(Arc::new(views.collect())));
        let (line, cells) = bead_row(&app, "bdtest-hkd.3");
        let (parent, _) = bead_row(&app, "bdtest-hkd");
        (line, cells[5].clone(), parent)
    };
    let exited = AgentStatus::Exited { code: Some(1) };
    // The bead is blocked.
    let (line, status, parent) = row(&[]);
    assert_eq!((status.symbol(), status.fg), ("⊘", theme::RED), "{line}");
    assert!(parent.contains("▾ ○ P1"), "{parent}");
    for (live, glyph, color) in [
        (AgentStatus::Starting, "◧", theme::TEAL),
        (AgentStatus::Running, "■", theme::GREEN),
        (AgentStatus::Waiting, "◆", theme::AMBER),
        (AgentStatus::Idle, "□", theme::TEAL),
    ] {
        // An exited session does not show next to a live session.
        let (line, status, parent) = row(&[exited, live, live]);
        assert_eq!((status.symbol(), status.fg), (glyph, color), "{line}");
        assert_eq!(line.matches(glyph).count(), 1, "{line}");
        assert!(!line.contains(['×', '✕', '⊘']), "{line}");
        assert!(parent.contains(&format!("▾ {glyph} P1")), "{parent}");
        assert_eq!(parent.matches(glyph).count(), 1, "{parent}");
    }
    let (line, status, _) = row(&[AgentStatus::Idle, AgentStatus::Waiting]);
    assert_eq!(status.symbol(), "◆", "the most urgent: {line}");
    // These statuses show on the right, and the parent does not show them.
    for (other, glyph) in [(exited, '✕'), (AgentStatus::Unknown, '?')] {
        let (line, status, parent) = row(&[other]);
        assert_eq!(status.symbol(), "⊘", "{line}");
        assert_eq!(line.matches(glyph).count(), 1, "{line}");
        assert!(parent.contains("▾ ○ P1"), "{parent}");
        assert!(!parent.contains(glyph), "{parent}");
    }
}

#[test]
fn a_parent_shows_the_live_agents_of_its_subtree_when_collapsed_and_dimmed() {
    let mut app = loaded(110, 20);
    let status = |app: &App| {
        let (line, cells) = bead_row(app, "bdtest-hkd");
        (line, cells[3].clone())
    };
    let (line, expanded) = status(&app);
    assert!(line.contains("▾ ◆ P1"), "{line}");
    assert_eq!(expanded.fg, theme::AMBER);
    select(&mut app, "bdtest-hkd");
    press(&mut app, 'h');
    let (line, collapsed) = status(&app);
    assert!(line.contains("▸ ◆ P1"), "{line}");
    assert_eq!(collapsed.fg, theme::AMBER);
    assert_eq!(line.matches('◆').count(), 1, "no count: {line}");
    assert!(!line.contains('■'), "{line}");

    // The filter matches only a child, so the parent is dimmed.
    press(&mut app, '/');
    for c in "login".chars() {
        press(&mut app, c);
    }
    let (line, cells) = bead_row(&app, "bdtest-hkd");
    assert_eq!(
        (cells[3].symbol(), cells[3].fg),
        ("◆", theme::AMBER),
        "{line}"
    );
    assert_eq!(cells[5].fg, theme::FAINT, "{line}");
}

#[test]
fn the_push_marker_replaces_the_worktree_marker_until_the_list_loads() {
    let mut app = testutil::with_prs(110, 24);
    let list = vec![
        worktree_session("bdtest-hkd.2", AgentStatus::Running, counts(3, 1, 2)),
        worktree_session(
            "bdtest-hkd.1",
            AgentStatus::Exited { code: Some(0) },
            counts(0, 0, 1),
        ),
    ];
    update(&mut app, Msg::Sessions(Arc::new(list)));
    let done = crate::pull_request::Done {
        opened: beadmux_core::pull_request::Opened {
            url: "https://example.test/demo/pull/21".to_owned(),
            created: true,
            commits: 1,
        },
        comment: crate::pull_request::CommentOutcome::Added,
    };
    update(
        &mut app,
        Msg::PullRequestDone {
            bead: BeadId::from("bdtest-hkd.1"),
            branch: "bead/bdtest-hkd.1".to_owned(),
            result: Ok(done),
        },
    );
    let bright = work_marker(&app, "bdtest-hkd.1", true);
    assert_eq!(bright.symbol(), "↑");
    assert_eq!(bright.fg, theme::AMBER);
    assert!(bright.modifier.contains(Modifier::BOLD));
    // The marker blinks.
    update(&mut app, Msg::Animate);
    let dim = work_marker(&app, "bdtest-hkd.1", true);
    assert_eq!(dim.symbol(), "↑");
    assert_eq!(dim.fg, theme::DIM);
    assert!(!dim.modifier.contains(Modifier::BOLD));
    // The other bead keeps its worktree marker.
    assert_eq!(work_marker(&app, "bdtest-hkd.2", false).symbol(), "±");

    update(
        &mut app,
        Msg::PullRequests {
            scope: PrScope::Mine,
            result: Ok(testutil::open_prs()),
        },
    );
    let work = work_marker(&app, "bdtest-hkd.1", true);
    assert_eq!(work.symbol(), "±");
    assert_eq!(work.fg, theme::AMBER);
}

/// The git state of a worktree with the branch head commit `head`.
fn with_head(changed: u32, unmerged: u32, head: &str) -> beadmux_core::WorktreeState {
    beadmux_core::WorktreeState::Known(beadmux_core::WorktreeCounts {
        changed_files: changed,
        untracked_files: 0,
        unmerged_commits: unmerged,
        base: "main".to_owned(),
        head: Some(head.to_owned()),
        outside: None,
    })
}

#[test]
fn the_sent_marker_replaces_the_worktree_marker_when_the_pull_request_has_all_the_work() {
    let mut app = testutil::with_prs(110, 24);
    // The pull request #7 of the branch `bead/bdtest-hkd.2`.
    let pr_head = format!("{:040x}", 7);
    let marker = |app: &mut App, sessions: Vec<beadmux_core::runtime::SessionView>| {
        update(app, Msg::Sessions(Arc::new(sessions)));
        work_marker(app, "bdtest-hkd.2", false)
    };
    let running = AgentStatus::Running;

    let sent = marker(
        &mut app,
        vec![worktree_session(
            "bdtest-hkd.2",
            running,
            with_head(0, 2, &pr_head),
        )],
    );
    assert_eq!(sent.symbol(), "↑");
    assert_eq!(sent.fg, theme::GREEN);
    // The marker does not blink.
    update(&mut app, Msg::Animate);
    assert_eq!(work_marker(&app, "bdtest-hkd.2", false).fg, theme::GREEN);

    // A change that is not committed, and a commit that is not in the pull
    // request.
    let changed = with_head(1, 2, &pr_head);
    let local = marker(
        &mut app,
        vec![worktree_session("bdtest-hkd.2", running, changed)],
    );
    assert_eq!((local.symbol(), local.fg), ("±", theme::AMBER));
    let ahead = with_head(0, 3, &"a".repeat(40));
    let local = marker(
        &mut app,
        vec![worktree_session("bdtest-hkd.2", running, ahead)],
    );
    assert_eq!(local.symbol(), "±");

    // A second worktree of the bead with work that no pull request has.
    let mut second = worktree_session("bdtest-hkd.2", running, counts(0, 0, 1));
    second.session.name.push_str("-2");
    if let Some(tree) = &mut second.session.worktree {
        tree.branch.push_str("-2");
    }
    let both = vec![
        worktree_session("bdtest-hkd.2", running, with_head(0, 2, &pr_head)),
        second,
    ];
    update(&mut app, Msg::Sessions(Arc::new(both)));
    assert_eq!(work_marker(&app, "bdtest-hkd.2", false).symbol(), "±");

    // Without the pull request in the list, the work is local.
    let list = vec![worktree_session(
        "bdtest-hkd.2",
        running,
        with_head(0, 2, &pr_head),
    )];
    update(&mut app, Msg::Sessions(Arc::new(list)));
    update(
        &mut app,
        Msg::PullRequests {
            scope: PrScope::Mine,
            result: Ok(Vec::new()),
        },
    );
    assert_eq!(work_marker(&app, "bdtest-hkd.2", false).symbol(), "±");
}

/// Runs git in `dir` with a fixed author, committer and date, so that the
/// commit hashes do not change. The test fails when git fails.
fn git(dir: &std::path::Path, args: &[&str]) {
    let date = "2026-12-04T10:00:00Z";
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .envs([
            ("GIT_AUTHOR_NAME", "test"),
            ("GIT_AUTHOR_EMAIL", "test@example.com"),
            ("GIT_AUTHOR_DATE", date),
            ("GIT_COMMITTER_NAME", "test"),
            ("GIT_COMMITTER_EMAIL", "test@example.com"),
            ("GIT_COMMITTER_DATE", date),
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn commit(root: &std::path::Path, file: &str, message: &str) {
    std::fs::write(root.join(file), format!("{message}\n")).unwrap();
    git(root, &["add", file]);
    git(root, &["commit", "-q", "-m", message]);
}

/// A repository in `home/demo` with a remote with a token, an upstream
/// with one new commit, one changed file and two worktrees. The worktree
/// `session` has a session record, and the worktree `stray` has none.
fn summary_repository(home: &std::path::Path, session: &str) -> std::path::PathBuf {
    let root = home.join("demo");
    std::fs::create_dir(&root).unwrap();
    git(&root, &["init", "-q", "-b", "main"]);
    git(&root, &["config", "core.abbrev", "7"]);
    commit(&root, "README.md", "first");
    git(&root, &["checkout", "-q", "-b", "side"]);
    commit(&root, "side.txt", "side");
    git(&root, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
    git(&root, &["checkout", "-q", "main"]);
    git(&root, &["branch", "-q", "-D", "side"]);
    commit(&root, "main.txt", "Add the session store");
    let url = "https://alex:ghp_secret@example.com/org/demo.git";
    git(&root, &["remote", "add", "origin", url]);
    git(&root, &["config", "branch.main.remote", "origin"]);
    git(&root, &["config", "branch.main.merge", "refs/heads/main"]);
    std::fs::write(root.join("README.md"), "first\nchanged\n").unwrap();
    let trees = root.join(beadmux_core::worktree::DEFAULT_WORKTREE_DIR);
    std::fs::create_dir_all(&trees).unwrap();
    std::fs::write(trees.join(".gitignore"), "*\n").unwrap();
    let path = format!(".bdm/worktrees/{session}");
    git(
        &root,
        &["worktree", "add", "-q", "-b", "bead/bdtest-hkd.2", &path],
    );
    git(
        &root,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "spike",
            ".bdm/worktrees/stray",
        ],
    );
    std::fs::write(trees.join("stray/notes.txt"), "notes\n").unwrap();
    root
}

#[tokio::test]
async fn project_summary_shows_each_section_of_a_repository() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().canonicalize().unwrap();
    let mut running = worktree_session("bdtest-hkd.2", AgentStatus::Running, counts(2, 0, 1));
    let name = running.session.name.clone();
    let root = summary_repository(&home, &name);
    let trees = root.join(beadmux_core::worktree::DEFAULT_WORKTREE_DIR);
    running.session.worktree = Some(beadmux_core::Worktree {
        path: trees.join(&name),
        branch: "bead/bdtest-hkd.2".to_owned(),
        chosen: false,
    });
    let known = std::collections::HashMap::from([(name, counts(2, 0, 1))]);
    let git = beadmux_core::project_git::read(
        &root,
        std::path::Path::new(beadmux_core::worktree::DEFAULT_WORKTREE_DIR),
        None,
        &known,
        &beadmux_core::merged::Merged::default(),
        &[],
    )
    .await
    .unwrap();

    let mut app = loaded(128, 38);
    app.project = crate::tui::app::ProjectInfo {
        root: root.clone(),
        workspace: root.join(".beads"),
        backend: "bd CLI (bd)".to_owned(),
        home: Some(home),
        ..app.project.clone()
    };
    let list = vec![
        running,
        session("bdtest-hkd.1", AgentStatus::Waiting),
        project_session("bdm-root-demo", AgentStatus::Idle, None, 4),
    ];
    update(&mut app, Msg::Sessions(Arc::new(list)));
    press(&mut app, 'g');
    assert!(app.title_selected());
    let loading = draw(&app);
    assert!(loading.contains("Loading the git data…"), "{loading}");
    update(&mut app, Msg::SummaryLoaded(Ok(Arc::new(git))));
    let title = draw(&app);
    assert!(!title.contains("secret"), "{title}");

    // Tab on the project session row shows the same summary.
    press(&mut app, 'j');
    update(&mut app, key(KeyCode::Tab));
    let session = draw(&app);
    // The right panel starts after the border column of the first line,
    // and the status bar uses the last 3 lines.
    let border = title
        .lines()
        .next()
        .and_then(|line| line.chars().position(|c| c == '┬'));
    let right_panel = |screen: &str| -> Vec<String> {
        let lines: Vec<&str> = screen.lines().collect();
        lines[1..lines.len() - 3]
            .iter()
            .map(|line| line.chars().skip(border.unwrap() + 1).collect())
            .collect()
    };
    assert_eq!(right_panel(&session), right_panel(&title));
    assert_snapshot!(title);
}

#[test]
fn pull_request_menu_and_confirmation() {
    let mut app = loaded(110, 12);
    let base = |name: &str, local: bool, remote: bool| beadmux_core::BaseBranch {
        name: name.to_owned(),
        local,
        remote,
    };
    let msg = Msg::PrBases {
        bead: BeadId::from("bdtest-hkd.2"),
        name: "bdm-bdtest-hkd_2-2".to_owned(),
        branch: "bead/bdtest-hkd.2-2".to_owned(),
        result: Ok(vec![
            base("main", true, true),
            base("feature", true, false),
            base("release", false, true),
        ]),
    };
    update(&mut app, msg);
    press(&mut app, 'j');
    let menu = draw(&app);
    app.overlay = Some(crate::tui::app::Overlay::ConfirmPr {
        bead: BeadId::from("bdtest-hkd.2"),
        branch: "bead/bdtest-hkd.2-2".to_owned(),
        base: "main".to_owned(),
        uncommitted: 3,
    });
    let confirm = draw(&app);
    assert_snapshot!(format!("{menu}\n{confirm}"));
}

#[test]
fn number_hints_replace_the_first_cell_of_the_title_and_of_the_roots() {
    let mut init = testutil::init(110, 20);
    init.ui.number_hints = beadmux_core::config::NumberHints::Always;
    let mut app = App::new(init);
    update(&mut app, Msg::BeadsLoaded(Ok(testutil::grouped_beads())));
    let terminal = terminal(&app);
    let buf = terminal.backend().buffer();
    let hints: Vec<(String, String)> = (0..buf.area.height)
        .filter_map(|y| {
            let x = (0..buf.area.width).find(|&x| buf[(x, y)].bg == theme::ACCENT_BRIGHT)?;
            let row = (x..buf.area.width / 2)
                .map(|x| buf[(x, y)].symbol().to_owned())
                .collect::<String>();
            Some((buf[(x, y)].symbol().to_owned(), row.trim_end().to_owned()))
        })
        .collect();
    let digits: Vec<&str> = hints.iter().map(|(d, _)| d.as_str()).collect();
    assert_eq!(digits, ["0", "1", "2"], "{hints:?}");
    assert!(hints[0].1.starts_with("0 Project root"), "{hints:?}");
    assert!(hints[1].1.contains("x-a"), "{hints:?}");
    assert!(hints[2].1.contains("x-b"), "{hints:?}");
}

#[test]
fn the_tree_title_shows_a_sort_mode_that_is_not_the_default() {
    let mut app = loaded(160, 20);
    let title = |app: &App| draw(app).lines().next().unwrap_or_default().to_owned();
    assert!(
        title(&app).contains("╭ beads · demo · 7 open · 2 agents ─"),
        "{}",
        title(&app)
    );
    press(&mut app, 'a');
    for name in ["priority", "updated", "created"] {
        press(&mut app, 's');
        let expected = format!(" · 2 agents · all · by {name} ─");
        assert!(title(&app).contains(&expected), "{}", title(&app));
    }
    press(&mut app, 's');
    assert!(
        title(&app).contains(" · 2 agents · all ─"),
        "{}",
        title(&app)
    );
}

//! Tests of the queue: its row, its key `Q`, the form of an approval and the
//! changes of its keys. The tests of the runs have the filter itself.

use beadmux_core::delegate::SessionIdentity;
use beadmux_core::promote::{Stage, Via};
use beadmux_core::queue::{Adder, ConfirmedStage, QueueEntry, QueueRecord, StartState};
use beadmux_core::slots::{Room, SlotUser};
use crossterm::event::KeyCode;
use insta::assert_snapshot;
use ratatui::Terminal;
use ratatui::backend::TestBackend;

use super::*;
use crate::queue_ops::QueueOps;
use crate::queue_starter::tests::Fixture;
use crate::tui::queue::{Change, Event, Outcome, QueueForm, Request, Target, run_change};
use crate::tui::runs::{self, Dialog, Filter, PlanWork};
use crate::tui::testutil::{beads, clock, key, loaded, press, select, with_queue};

/// The bead that `bdtest-hkd.1` blocks, and a bead without a blocker.
const BLOCKED: &str = "bdtest-hkd.3";
const INVOICE: &str = "bdtest-k2m.1";

fn draw(app: &App) -> String {
    let backend = TestBackend::new(app.screen.width, app.screen.height);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|frame| {
            crate::tui::view::render(app, frame);
        })
        .unwrap();
    terminal.backend().to_string()
}

fn flash_text(app: &App) -> &str {
    app.flash.as_ref().map_or("", |f| f.text.as_str())
}

fn entry(bead: &str) -> QueueEntry {
    QueueEntry {
        bead: bead.to_owned(),
        agent: None,
        added_by: Adder::Operator,
        added_at: clock(),
        approved_at: Some(clock()),
        confirmed: None,
        start: None,
        paused: false,
        workflow: None,
    }
}

/// An entry of a project session that waits for the approval.
fn asked(bead: &str) -> QueueEntry {
    QueueEntry {
        agent: Some("codex".to_owned()),
        added_by: Adder::Session(SessionIdentity::unknown("bdm-root-demo")),
        approved_at: None,
        ..entry(bead)
    }
}

fn room(used: usize) -> Room {
    let agent = |n: usize| SlotUser {
        session: format!("bdm-y-{n}"),
        project: "/other/.beads".to_owned(),
        agent: "claude".to_owned(),
    };
    Room {
        agents: (0..used).map(agent).collect(),
        project: "/home/test/demo/.beads".to_owned(),
        starting: 0,
        project_starting: 0,
        run_starts: 0,
        limit: 3,
        project_limit: None,
        free: None,
        need_mib: 0,
        reserve_mib: 0,
        load: None,
    }
}

fn send(app: &mut App, event: Event) -> Vec<Cmd> {
    update(app, Msg::Queue(Box::new(event)))
}

fn set_record(app: &mut App, entries: Vec<QueueEntry>, paused: bool) {
    let record = QueueRecord {
        paused,
        entries,
        ..QueueRecord::default()
    };
    with_queue(app, record);
}

/// An app with the queue on the screen, `entries` and one of three slots in use.
fn open(size: (u16, u16), entries: Vec<QueueEntry>) -> App {
    let mut app = loaded(size.0, size.1);
    set_record(&mut app, entries, false);
    assert_eq!(press(&mut app, 'Q'), [Cmd::Queue(Request::LoadRoom)]);
    send(&mut app, Event::Room(Ok(Some(room(1)))));
    app
}

fn window(app: &App) -> &runs::Window {
    match &app.overlay {
        Some(Overlay::Runs(window)) => window,
        other => panic!("no runs: {other:?}"),
    }
}

fn form(app: &App) -> &QueueForm {
    match &window(app).dialog {
        Some(Dialog::Form(_, form)) => form,
        other => panic!("no form: {other:?}"),
    }
}

/// The bead of the selected entry.
fn selected(app: &App) -> &str {
    let run = window(app).target(app.runs.as_ref().unwrap());
    run.map_or("", |run| run.scope.beads[0].id.as_str())
}

/// The entry, the agent and the stage of the plan that `cmds` ask for.
fn plan(cmds: &[Cmd]) -> (QueueEntry, Option<String>, Option<ConfirmedStage>) {
    let [
        Cmd::Runs(runs::Request::Plan {
            work:
                PlanWork::Entry {
                    seen,
                    agent,
                    confirmed,
                },
            ..
        }),
    ] = cmds
    else {
        panic!("no plan: {cmds:?}");
    };
    ((**seen).clone(), agent.clone(), confirmed.clone())
}

fn changes(cmds: &[Cmd]) -> Vec<Change> {
    let change = |cmd: &Cmd| match cmd {
        Cmd::Queue(Request::Change(change)) => Some(change.clone()),
        _ => None,
    };
    cmds.iter().filter_map(change).collect()
}

fn with_stage(app: &mut App, ids: &[&str]) {
    app.project.promote.stages = vec![Stage {
        name: "main".to_owned(),
        branch: "main".to_owned(),
        via: Via::Merge,
    }];
    let mut beads = beads();
    for bead in beads.iter_mut().filter(|b| ids.contains(&b.id.as_str())) {
        let metadata = &mut bead.metadata;
        metadata.insert("bdm_promote".to_owned(), "main".to_owned());
    }
    update(app, Msg::BeadsLoaded(Ok(beads)));
}

#[test]
fn an_empty_queue() {
    let mut app = open((100, 20), Vec::new());
    assert!(draw(&app).contains("The queue is empty. + adds a bead."));
    for c in ['a', 'x', 'J', 'K', 'j', 'k', 'G'] {
        assert!(press(&mut app, c).is_empty());
    }
    assert!(window(&app).dialog.is_none());
    press(&mut app, 'Q');
    assert!(app.overlay.is_none());
}

#[test]
fn a_paused_queue() {
    let mut app = open((100, 20), Vec::new());
    set_record(&mut app, vec![entry(INVOICE)], true);
    let screen = draw(&app);
    assert!(screen.contains("P continues it"), "{screen}");
    assert_eq!(changes(&press(&mut app, 'P')), [Change::SetPaused(false)]);
}

#[test]
fn entries_that_wait_for_the_approval_a_blocker_and_a_failed_start() {
    let mut failed = entry("bdtest-hkd");
    failed.start = Some(StartState {
        attempts: 1,
        running: false,
        at: clock(),
        error: Some("git\u{1b}[2J failed".to_owned()),
    });
    let entries = vec![asked(INVOICE), entry(BLOCKED), failed, entry("bdtest-gone")];
    let app = open((110, 30), entries);
    let screen = draw(&app);
    assert!(!screen.contains('\u{1b}'));
    assert_snapshot!(screen);
}

#[test]
fn a_full_limit_shows_the_numbers() {
    let mut app = open((100, 20), vec![entry(INVOICE), entry(BLOCKED)]);
    send(&mut app, Event::Room(Ok(Some(room(3)))));
    assert!(draw(&app).contains("Agent slots: 3 of 3"), "{}", draw(&app));
    send(&mut app, Event::Room(Err("no server".to_owned())));
    assert!(draw(&app).contains("Agent slots: no server"));
}

#[test]
fn a_small_terminal_keeps_the_selected_entry_and_the_question_on_the_screen() {
    let ids = [INVOICE, BLOCKED, "bdtest-k2m", "bdtest-hkd"];
    let mut app = open((44, 14), ids.map(asked).to_vec());
    press(&mut app, 'G');
    assert!(draw(&app).contains("› bdtest-hkd"), "{}", draw(&app));
    press(&mut app, 'x');
    assert!(draw(&app).contains("Remove bdtest-hkd from"));
    // The smallest screen, with each header line and each dialog.
    for size in [(24, 8), (24, 9), (30, 10)] {
        update(&mut app, Msg::Resize(size.0, size.1));
        set_record(&mut app, ids.map(asked).to_vec(), true);
        draw(&app);
        press(&mut app, 'n');
        press(&mut app, 'a');
        draw(&app);
        update(&mut app, key(KeyCode::Esc));
        assert!(draw(&app).contains("bdtest"));
        press(&mut app, 'x');
    }
}

#[test]
fn the_status_bar_shows_the_approvals() {
    let mut app = loaded(100, 20);
    assert!(!draw(&app).contains("need you"));
    set_record(&mut app, vec![asked(INVOICE), entry(BLOCKED)], false);
    let screen = draw(&app);
    let last = screen.lines().rev().nth(1).unwrap();
    // The approval, and the dialog of the agent on bdtest-hkd.1.
    assert!(last.contains("i 2 need you  bd ✓  tmux ✓"), "{last}");
    // The keys of the window need the line.
    press(&mut app, 'Q');
    let screen = draw(&app);
    let last = screen.lines().rev().nth(1).unwrap();
    assert!(last.contains("a approve"), "{last}");
    assert!(last.contains("esc close"), "{last}");
    press(&mut app, 'Q');
    // A narrow screen has only the key and the number.
    update(&mut app, Msg::Resize(44, 12));
    assert!(draw(&app).contains(" i 2  bd ✓  tmux ✓"));
    set_record(&mut app, vec![entry(INVOICE)], false);
    assert!(draw(&app).contains(" i 1  bd ✓"));
}

#[test]
fn a_change_of_another_process_keeps_the_selected_entry() {
    let mut app = open((100, 20), vec![entry("x-1"), entry("x-2"), entry("x-3")]);
    press(&mut app, 'j');
    assert_eq!(selected(&app), "x-2");
    press(&mut app, 'x');
    set_record(&mut app, vec![entry("x-3"), entry("x-2")], false);
    assert_eq!(selected(&app), "x-2");
    assert!(window(&app).dialog.is_some());
    // The entry is gone: no question about it, and no other entry gets its keys.
    set_record(&mut app, vec![entry("x-3")], false);
    assert_eq!(selected(&app), "");
    assert!(window(&app).dialog.is_none());
    assert!(press(&mut app, 'p').is_empty());
    press(&mut app, 'j');
    assert_eq!(selected(&app), "x-3");
    // An error keeps the last entries.
    send(&mut app, Event::Record(Err("version 9".to_owned())));
    let screen = draw(&app);
    assert!(screen.contains("Cannot read the queue: version 9"));
    assert!(screen.contains("x-3"));
}

#[test]
fn the_slots_are_counted_only_while_the_queue_is_on_the_screen() {
    let mut app = open((100, 20), vec![entry(INVOICE)]);
    let tick = |app: &mut App, seconds| {
        let now = clock() + TimeDelta::seconds(seconds);
        let cmds = update(app, Msg::Tick(now));
        cmds.contains(&Cmd::Queue(Request::LoadRoom))
    };
    assert!(!tick(&mut app, 4));
    assert!(tick(&mut app, 5));
    // One count at a time.
    assert!(!tick(&mut app, 60));
    send(&mut app, Event::Room(Ok(None)));
    assert!(draw(&app).contains("tmux is not available"));
    update(&mut app, key(KeyCode::Esc));
    send(&mut app, Event::Room(Ok(None)));
    assert!(!tick(&mut app, 120));

    // The details of a run do not show the slots.
    assert!(!press(&mut app, 'Q').is_empty());
    send(&mut app, Event::Room(Ok(None)));
    update(&mut app, key(KeyCode::Enter));
    assert!(!tick(&mut app, 180));

    // In a one-panel layout, the row can be selected without its panel.
    let mut app = loaded(60, 20);
    press(&mut app, 'g');
    while !app.queue_selected() {
        press(&mut app, 'j');
    }
    assert!(!app.right_visible() && !tick(&mut app, 60));
    let cmds = update(&mut app, key(KeyCode::Tab));
    assert_eq!(cmds, [Cmd::Queue(Request::LoadRoom)]);
}

#[test]
fn the_approval_has_the_stage_of_the_bead_and_chooses_none() {
    let mut app = loaded(100, 24);
    with_stage(&mut app, &[INVOICE]);
    set_record(&mut app, vec![asked(INVOICE), entry(BLOCKED)], false);
    press(&mut app, 'Q');
    send(&mut app, Event::Room(Ok(Some(room(1)))));
    press(&mut app, 'a');
    assert_snapshot!(draw(&app));
    let approve = |cmds: &[Cmd]| {
        let (seen, agent, confirmed) = plan(cmds);
        assert_eq!(seen, asked(INVOICE));
        assert_eq!(agent.as_deref(), Some("codex"));
        confirmed.map(|stage| stage.promotion.to)
    };
    let cmds = update(&mut app, key(KeyCode::Enter));
    assert_eq!(approve(&cmds), None);
    update(&mut app, key(KeyCode::Esc));
    press(&mut app, 'a');
    press(&mut app, 'l');
    let cmds = update(&mut app, key(KeyCode::Enter));
    assert_eq!(approve(&cmds).as_deref(), Some("main"));
    update(&mut app, key(KeyCode::Esc));
    // An approved entry asks for nothing.
    press(&mut app, 'j');
    assert!(press(&mut app, 'a').is_empty());
    assert_eq!(flash_text(&app), "This run asks for nothing.");
}

#[test]
fn the_approval_changes_the_agent() {
    let mut app = open((100, 24), vec![entry(BLOCKED), asked(INVOICE)]);
    press(&mut app, 'j');
    let approved = |app: &mut App| {
        let (seen, agent, _) = plan(&update(app, key(KeyCode::Enter)));
        assert_eq!(seen, asked(INVOICE));
        update(app, key(KeyCode::Esc));
        agent
    };
    // The form starts at the agent of the entry.
    press(&mut app, 'a');
    assert_eq!(form(&app).agent_id().as_deref(), Some("codex"));
    update(&mut app, key(KeyCode::Tab));
    press(&mut app, 'l');
    assert_snapshot!(draw(&app));
    assert!(changes(&update(&mut app, key(KeyCode::Esc))).is_empty());
    assert_eq!(app.queue.record.entries[1], asked(INVOICE));

    press(&mut app, 'a');
    assert_eq!(approved(&mut app).as_deref(), Some("codex"));
    press(&mut app, 'a');
    update(&mut app, key(KeyCode::Up));
    press(&mut app, 'l');
    assert_eq!(approved(&mut app).as_deref(), Some("opencode"));
    // The default agent is a choice, not the agent of the entry.
    press(&mut app, 'a');
    update(&mut app, key(KeyCode::Down));
    press(&mut app, 'h');
    press(&mut app, 'h');
    assert_eq!(approved(&mut app), None);
}

/// The form does not change an agent that has no definition.
#[test]
fn the_approval_shows_an_agent_that_is_not_known() {
    let gone = QueueEntry {
        agent: Some("gone".to_owned()),
        ..asked(INVOICE)
    };
    let mut app = open((100, 24), vec![gone]);
    press(&mut app, 'a');
    assert!(draw(&app).contains("● gone (not known)"));
    assert_eq!(form(&app).agent_id().as_deref(), Some("gone"));
    update(&mut app, key(KeyCode::Tab));
    press(&mut app, 'l');
    assert_eq!(form(&app).agent_id(), None);
}

const SESSION: &str =
    "bdm-root-a-project-with-a-long-name-and-a-session-with-a-long-name-that-ends";

/// An app with a bead that has a long title, long paths and a long feature
/// branch, and its entry from a session with a long name.
fn long_form(size: (u16, u16)) -> App {
    let mut app = loaded(size.0, size.1);
    with_stage(&mut app, &[INVOICE]);
    let mut all = beads();
    let bead = all.iter_mut().find(|b| b.id.as_str() == INVOICE).unwrap();
    bead.title = format!(
        "{}the end of the title",
        "a title with many words ".repeat(5)
    );
    let paths: Vec<String> = (1..6).map(|n| format!("crates/part-{n}/src")).collect();
    for (name, value) in [
        ("bdm_promote", "main".to_owned()),
        ("bdm_paths", serde_json::json!(paths).to_string()),
    ] {
        bead.metadata.insert(name.to_owned(), value);
    }
    update(&mut app, Msg::BeadsLoaded(Ok(all)));
    let long = QueueEntry {
        added_by: Adder::Session(SessionIdentity::unknown(SESSION)),
        ..asked(INVOICE)
    };
    set_record(&mut app, vec![long], false);
    select(&mut app, INVOICE);
    press(&mut app, 'Q');
    app
}

#[test]
fn the_forms_show_long_text_in_full() {
    let mut app = long_form((80, 24));
    press(&mut app, 'a');
    let screen = draw(&app);
    assert!(!screen.contains(" more "), "{screen}");
    assert_snapshot!(screen);
    update(&mut app, key(KeyCode::Esc));
    set_record(&mut app, Vec::new(), false);
    press(&mut app, '+');
    assert_snapshot!(draw(&app));
}

/// The active field is visible, and `PgUp` and `PgDn` show each row.
#[test]
fn a_form_that_is_higher_than_the_screen_scrolls() {
    let mut app = long_form((44, 12));
    press(&mut app, 'a');
    assert_snapshot!(draw(&app));
    for size in [(24, 8), (44, 12), (80, 12)] {
        update(&mut app, Msg::Resize(size.0, size.1));
        for _ in 0..2 {
            update(&mut app, key(KeyCode::Tab));
            // Each choice of the field is visible while it is selected.
            for _ in 0..5 {
                let screen = draw(&app);
                assert!(screen.contains('●'), "{size:?}: {screen}");
                press(&mut app, 'l');
            }
        }
        for _ in 0..60 {
            update(&mut app, key(KeyCode::PageUp));
        }
        let first = draw(&app);
        assert!(first.contains("a title"), "{size:?}: {first}");
        let mut seen = first;
        for _ in 0..60 {
            update(&mut app, key(KeyCode::PageDown));
            seen.push_str(&draw(&app));
        }
        // The smallest screen divides the paths into parts of a word.
        let paths = ["part-1", "part-5"].into_iter().filter(|_| size.0 > 24);
        for text in ["Added by", "Agent", "Finish at"].into_iter().chain(paths) {
            assert!(seen.contains(text), "{size:?}: no {text} in {seen}");
        }
        assert!(draw(&app).contains(" ↑ "), "{size:?}");
        // The next key goes back to the active field.
        update(&mut app, key(KeyCode::Tab));
        assert!(draw(&app).contains('●'));
        update(&mut app, key(KeyCode::Tab));
    }
}

#[test]
fn a_bead_without_a_valid_stage_can_only_get_none() {
    let mut app = open((100, 24), vec![asked("bdtest-gone")]);
    // The entry has two requests: the approval and the bead that is gone.
    press(&mut app, 'a');
    update(&mut app, key(KeyCode::Enter));
    assert!(draw(&app).contains("the tree has no bead bdtest-gone"));
    press(&mut app, 'l');
    assert!(!form(&app).promote);
}

/// The row of the panel is below Activity, also with an empty queue.
#[test]
fn the_row_is_below_activity_and_shows_the_numbers() {
    let mut app = loaded(120, 24);
    let row = |app: &App| {
        let screen = draw(app);
        let mut lines = screen
            .lines()
            .skip_while(|line| !line.contains("◷ Activity"));
        let line = lines.nth(1).unwrap().to_owned();
        assert!(line.contains("≡ Queue"), "{screen}");
        line
    };
    assert!(row(&app).contains("0 beads"));
    set_record(&mut app, vec![entry(INVOICE)], false);
    assert!(row(&app).contains(" 1 bead "));
    set_record(&mut app, vec![asked(INVOICE), entry(BLOCKED)], true);
    assert!(row(&app).contains("paused · 2 beads · 1 to approve"));
    send(&mut app, Event::Record(Err("version 9".to_owned())));
    assert!(row(&app).contains("error · 2 beads · 1 to approve"));
    // The words go away before the numbers.
    update(&mut app, Msg::Resize(24, 12));
    assert!(row(&app).contains("2 · 1"), "{}", row(&app));

    press(&mut app, 'g');
    let mut rows = Vec::new();
    while app.project_row().is_some() {
        rows.push(app.project_row().unwrap());
        press(&mut app, 'j');
    }
    let at = |row| rows.iter().position(|r| *r == row).unwrap();
    assert_eq!(at(ProjectRow::Queue), at(ProjectRow::Activity) + 1);
    press(&mut app, 'k');
    assert!(app.queue_selected());
    press(&mut app, 'k');
    assert!(app.activity_selected());
}

/// The row shows the queue, and the tree keeps its keys.
#[test]
fn the_selected_row_shows_the_queue_and_opens_it() {
    let mut app = loaded(100, 20);
    set_record(&mut app, vec![asked(INVOICE), entry(BLOCKED)], false);
    press(&mut app, 'g');
    while !app.queue_selected() {
        press(&mut app, 'j');
    }
    send(&mut app, Event::Room(Ok(Some(room(1)))));
    assert!(!app.right_has_keys());
    assert_snapshot!(draw(&app));
    update(&mut app, key(KeyCode::Enter));
    assert_eq!(window(&app).filter, Filter::QUEUED);
    assert_eq!(selected(&app), INVOICE);
    update(&mut app, key(KeyCode::Esc));
    assert!(app.queue_selected());
    for c in ['x', 'J', 'k'] {
        assert!(changes(&press(&mut app, c)).is_empty());
        assert!(app.overlay.is_none());
    }
    assert!(!app.queue_selected());
}

#[test]
fn escape_and_q_go_back_to_the_row_before_q() {
    for size in [(100, 24), (60, 24)] {
        for back in [KeyCode::Esc, KeyCode::Char('q'), KeyCode::Char('Q')] {
            let mut app = loaded(size.0, size.1);
            press(&mut app, 'g');
            for _ in 0..12 {
                let place = |app: &App| {
                    let id = app.selected_id().cloned();
                    (app.project_row(), app.sub_row.clone(), id, app.panel)
                };
                let before = place(&app);
                press(&mut app, 'Q');
                assert_eq!(window(&app).filter, Filter::QUEUED);
                update(&mut app, key(back));
                assert!(app.overlay.is_none());
                assert_eq!(place(&app), before);
                press(&mut app, 'j');
            }
        }
    }
}

#[test]
fn a_click_on_the_row_shows_the_queue_and_a_click_on_the_panel_opens_it() {
    let mut app = loaded(100, 24);
    set_record(&mut app, vec![entry("x-1"), entry("x-2")], false);
    let mouse = |app: &mut App, kind, (column, row): (u16, u16)| {
        let modifiers = KeyModifiers::NONE;
        let event = MouseEvent {
            kind,
            column,
            row,
            modifiers,
        };
        update(app, Msg::Mouse(event));
    };
    let place = |app: &App, text: &str| {
        let screen = draw(app);
        let lines = screen.lines().enumerate();
        let mut found = lines.filter_map(|(y, line)| {
            // The backend puts a quote before each row.
            let x = line.trim_start_matches('"').split(text).next()?;
            line.contains(text).then(|| (x.chars().count(), y))
        });
        let (x, y) = found
            .next()
            .unwrap_or_else(|| panic!("no {text}: {screen}"));
        (u16::try_from(x).unwrap(), u16::try_from(y).unwrap())
    };
    let left = MouseEventKind::Down(MouseButton::Left);
    let row = place(&app, "≡ Queue");
    mouse(&mut app, left, row);
    assert!(app.queue_selected() && app.overlay.is_none());
    let entry = place(&app, "x-2");
    mouse(&mut app, MouseEventKind::ScrollDown, entry);
    assert!(app.queue_selected() && app.overlay.is_none());
    mouse(&mut app, left, entry);
    assert_eq!(window(&app).filter, Filter::QUEUED);
}

/// `+` adds the bead that was selected before the Queue row, while the tree
/// has it.
#[test]
fn plus_adds_the_bead_that_was_selected_before() {
    let mut app = loaded(100, 24);
    select(&mut app, INVOICE);
    // A move by rows to the Queue row keeps the last bead.
    press(&mut app, 'g');
    while !app.queue_selected() {
        press(&mut app, 'j');
    }
    update(&mut app, key(KeyCode::Enter));
    press(&mut app, '+');
    let Some(Overlay::StartForm(start)) = &app.overlay else {
        panic!("{:?}", app.overlay);
    };
    assert_eq!(start.bead.as_str(), INVOICE);
    assert!(start.queues());
    // `Esc` goes back to the queue, and then to its row.
    update(&mut app, key(KeyCode::Esc));
    assert_eq!(window(&app).filter, Filter::QUEUED);
    update(&mut app, key(KeyCode::Esc));
    assert!(app.queue_selected());
    // A load changes the title, and then removes the bead.
    let mut all = beads();
    let bead = all.iter_mut().find(|b| b.id.as_str() == INVOICE).unwrap();
    bead.title = "New title".to_owned();
    update(&mut app, Msg::BeadsLoaded(Ok(all.clone())));
    assert_eq!(app.queue_bead().unwrap().title, "New title");
    all.retain(|bead| bead.id.as_str() != INVOICE);
    update(&mut app, Msg::BeadsLoaded(Ok(all)));
    assert!(app.queue_bead().is_none());
    press(&mut app, 'Q');
    press(&mut app, '+');
    assert!(matches!(app.overlay, Some(Overlay::Runs(_))));
    assert!(flash_text(&app).contains("Select a bead"));
}

/// Makes the project a git repository with the branch `branch`.
fn git_project(fx: &Fixture, branch: &str) {
    let user = ["-c", "user.name=t", "-c", "user.email=t@t"];
    let commit = ["commit", "-q", "--allow-empty", "-m", "init"];
    for args in [
        &["init", "-q", "-b", branch][..],
        &[&user[..], &commit].concat(),
    ] {
        let mut git = std::process::Command::new("git");
        let git = git.arg("-C").arg(fx.base.join("project")).args(args);
        assert!(git.status().unwrap().success());
    }
}

/// Runs the change of the keys as the executor does.
async fn run(app: &mut App, fx: &Fixture, cmds: &[Cmd]) -> Level {
    let env = fx.env().await;
    let ops = QueueOps::new(env.delegation(), env.runtime.as_ref().unwrap());
    let [change] = &changes(cmds)[..] else {
        panic!("no change: {cmds:?}");
    };
    let outcome = run_change(&ops, change.clone()).await;
    let level = outcome.level;
    let record = fx.store().load().unwrap();
    with_queue(app, record.clone());
    send(
        app,
        Event::Done {
            outcome,
            record: Ok(record),
        },
    );
    level
}

/// The TUI reads the record again while it is open.
#[tokio::test]
async fn the_change_of_another_process_shows_without_a_restart() {
    let fx = Fixture::new();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let task = tokio::spawn(crate::tui::exec::queue_records(fx.store(), tx));
    let mut app = open((100, 20), Vec::new());
    let session = Adder::Session(SessionIdentity::unknown("bdm-root-project"));
    let store = fx.store();
    store.add(session, "x-1", None, None, clock()).unwrap();
    let wait = std::time::Duration::from_secs(20);
    let msg = tokio::time::timeout(wait, rx.recv()).await.unwrap();
    update(&mut app, msg.unwrap());
    assert_eq!(app.queue.approvals(), 1);
    let operator = beadmux_core::delegate::StepCaller::Operator;
    store.remove(&operator, "x-1").unwrap();
    let msg = tokio::time::timeout(wait, rx.recv()).await.unwrap();
    update(&mut app, msg.unwrap());
    assert!(app.queue.record.entries.is_empty());
    task.abort();
}

/// The queue starts each bead on its default branch, so a branch that the
/// operator typed for a start now has no effect on the add.
#[test]
fn a_branch_that_the_window_hides_has_no_effect_on_an_add() {
    fn start(app: &App) -> &StartForm {
        match &app.overlay {
            Some(Overlay::StartForm(form)) => form,
            other => panic!("no start window: {other:?}"),
        }
    }
    fn go(app: &mut App, field: StartField) {
        for _ in 0..start(app).fields().len() {
            if start(app).field == field {
                return;
            }
            update(app, key(KeyCode::Tab));
        }
        panic!("no field {field:?}");
    }
    let source = |app: &App| start(app).finish().unwrap().source.unwrap();
    let default = "bead/bdtest-k2m.1";
    let default_session = Some("bdm-bdtest-k2m_1".to_owned());
    for (typed, session) in [("bug/abc-1", Some("bdm-bug-abc-1")), ("main", None)] {
        let mut app = loaded(120, 30);
        set_record(&mut app, Vec::new(), false);
        select(&mut app, INVOICE);
        press(&mut app, 't');
        go(&mut app, StartField::Advanced);
        press(&mut app, 'l');
        go(&mut app, StartField::Branch);
        for c in typed.chars() {
            press(&mut app, c);
        }
        assert_eq!(source(&app), typed);
        assert_eq!(start(&app).session_name().as_deref(), session);

        go(&mut app, StartField::When);
        press(&mut app, ' ');
        assert!(start(&app).queues());
        assert!(!start(&app).fields().contains(&StartField::Branch));
        assert_eq!(source(&app), default);
        assert_eq!(start(&app).session_name(), default_session);
        assert!(!draw(&app).contains(typed) || typed == "main");

        // A start now has the typed branch again.
        press(&mut app, ' ');
        assert!(!start(&app).queues());
        assert_eq!(source(&app), typed);
        assert_eq!(start(&app).session_name().as_deref(), session);

        press(&mut app, ' ');
        let cmds = update(&mut app, key(KeyCode::Enter));
        let changes = changes(&cmds);
        let [Change::Add(adds)] = &changes[..] else {
            panic!("no add: {cmds:?} {}", flash_text(&app));
        };
        assert_eq!(adds[0].bead, INVOICE);
    }
}

/// Each key makes the change of its command in the record, for the operator
/// and not for an agent.
#[tokio::test]
async fn each_key_does_the_same_as_its_command() {
    let fx = Fixture::new();
    git_project(&fx, "main");
    let mut app = loaded(100, 24);
    app.project.promote.stages = vec![Stage {
        name: "main".to_owned(),
        branch: "main".to_owned(),
        via: Via::Merge,
    }];
    let mut all = ["x-1", "x-2", "x-3"].map(|id| beadmux_beads::fake::bead(id, "Title"));
    for bead in &mut all {
        let metadata = &mut bead.metadata;
        metadata.insert("bdm_promote".to_owned(), "main".to_owned());
    }
    update(&mut app, Msg::BeadsLoaded(Ok(all.to_vec())));

    app.take_uses();

    // bdm queue add
    for id in ["x-1", "x-2"] {
        select(&mut app, id);
        press(&mut app, 'Q');
        press(&mut app, '+');
        while !matches!(&app.overlay, Some(Overlay::StartForm(f)) if f.field == StartField::Promote)
        {
            update(&mut app, key(KeyCode::Tab));
        }
        press(&mut app, ' ');
        // The holds of the chosen stage come first.
        assert!(changes(&update(&mut app, key(KeyCode::Enter))).is_empty());
        let Some(Overlay::StartForm(form)) = &app.overlay else {
            panic!("{:?}", app.overlay);
        };
        let values = form.values.clone().unwrap();
        let msg = Msg::Outlook {
            bead: id.into(),
            stage: values.promotion.unwrap(),
            found: beadmux_core::promoter::Outlook::default(),
        };
        update(&mut app, msg);
        let cmds = update(&mut app, key(KeyCode::Enter));
        assert_eq!(run(&mut app, &fx, &cmds).await, Level::Info);
        // The add goes back to the queue.
        assert_eq!(window(&app).filter, Filter::QUEUED);
        update(&mut app, key(KeyCode::Esc));
        assert_eq!(app.take_uses(), [Feature::QueueList, Feature::QueueAdd]);
    }
    assert_eq!(fx.queue(), ["x-1", "x-2"]);
    let added = fx.entry("x-1");
    assert_eq!((&added.added_by, added.stage()), (&Adder::Operator, "main"));
    assert!(added.approved_at.is_some());

    // bdm queue approve
    let session = Adder::Session(SessionIdentity::unknown("bdm-root-project"));
    let store = fx.store();
    store.add(session, "x-3", None, None, clock()).unwrap();
    with_queue(&mut app, store.load().unwrap());
    press(&mut app, 'Q');
    press(&mut app, 'G');
    press(&mut app, 'a');
    press(&mut app, 'l');
    update(&mut app, key(KeyCode::Tab));
    for _ in 0..2 {
        press(&mut app, 'l');
    }
    let cmds = update(&mut app, key(KeyCode::Enter));
    let (seen, agent, confirmed) = plan(&cmds);
    update(&mut app, key(KeyCode::Esc));
    let approve = Change::Approve {
        seen: Box::new(seen),
        agent,
        confirmed,
    };
    let cmd = Cmd::Queue(Request::Change(approve));
    assert_eq!(run(&mut app, &fx, &[cmd]).await, Level::Info);
    assert!(fx.entry("x-3").approved_at.is_some());
    assert_eq!(fx.entry("x-3").stage(), "main");
    assert_eq!(fx.entry("x-3").agent.as_deref(), Some("codex"));
    assert_eq!(fx.queue(), ["x-1", "x-2", "x-3"]);
    assert_eq!(app.take_uses(), [Feature::QueueList, Feature::QueueApprove]);

    // bdm queue move
    let cmds = press(&mut app, 'K');
    run(&mut app, &fx, &cmds).await;
    assert_eq!(fx.queue(), ["x-1", "x-3", "x-2"]);
    let cmds = press(&mut app, 'J');
    run(&mut app, &fx, &cmds).await;
    assert_eq!(fx.queue(), ["x-1", "x-2", "x-3"]);
    assert_eq!(app.take_uses(), [Feature::QueueMove; 2]);

    // bdm queue pause and bdm queue resume
    for paused in [true, false] {
        let cmds = press(&mut app, 'P');
        run(&mut app, &fx, &cmds).await;
        assert_eq!(fx.store().load().unwrap().paused, paused);
    }
    assert_eq!(app.take_uses(), [Feature::QueuePause, Feature::QueueResume]);

    // bdm queue remove
    press(&mut app, 'x');
    let cmds = press(&mut app, 'y');
    run(&mut app, &fx, &cmds).await;
    assert_eq!(fx.queue(), ["x-1", "x-2"]);
    assert_eq!(app.take_uses(), [Feature::QueueRemove]);

    // An add of some picked beads is one use.
    let add = |bead: &str| crate::tui::queue::Add {
        bead: bead.to_owned(),
        agent: None,
        confirmed: None,
    };
    fx.store()
        .remove(&beadmux_core::delegate::StepCaller::Operator, "x-2")
        .unwrap();
    let both = Change::Add(["x-2", "x-3"].map(add).to_vec());
    let cmd = Cmd::Queue(Request::Change(both));
    assert_eq!(run(&mut app, &fx, &[cmd]).await, Level::Info);
    assert_eq!(fx.queue(), ["x-1", "x-2", "x-3"]);
    assert_eq!(app.take_uses(), [Feature::QueueAdd]);
}

/// The agent replaces its entry while the operator reads the plan.
#[tokio::test]
async fn an_entry_that_was_replaced_during_the_plan_is_not_approved() {
    let fx = Fixture::new();
    let store = fx.store();
    let session = Adder::Session(SessionIdentity::unknown("bdm-root-project"));
    let add = |agent: &str, seconds| {
        let now = clock() + TimeDelta::seconds(seconds);
        let agent = Some(agent.to_owned());
        store.add(session.clone(), "x-1", agent, None, now).unwrap();
    };
    add("claude", 0);
    let mut app = open((100, 24), store.load().unwrap().entries);
    // The tree has no x-1, so the approval is one of two requests.
    press(&mut app, 'a');
    update(&mut app, key(KeyCode::Enter));
    let (seen, agent, confirmed) = plan(&update(&mut app, key(KeyCode::Enter)));
    let operator = beadmux_core::delegate::StepCaller::Operator;
    store.remove(&operator, "x-1").unwrap();
    add("opencode", 1);
    let replaced = store.load().unwrap();
    // The record changed also for the change that is on its way.
    let approve = Change::Approve {
        seen: Box::new(seen),
        agent,
        confirmed,
    };
    let cmd = Cmd::Queue(Request::Change(approve));
    assert_eq!(run(&mut app, &fx, &[cmd]).await, Level::Error);
    let text = flash_text(&app);
    assert!(text.contains("changed during the approval"), "{text}");
    assert_eq!(store.load().unwrap(), replaced);
    // The question is closed, because its run is gone.
    assert!(window(&app).dialog.is_none());
}

#[tokio::test]
async fn a_change_that_the_command_refuses_changes_nothing() {
    let fx = Fixture::new();
    let store = fx.store();
    store
        .add(Adder::Operator, "x-1", None, None, clock())
        .unwrap();
    let mut env = fx.env().await;
    let add = |bead: &str| crate::tui::queue::Add {
        bead: bead.to_owned(),
        agent: None,
        confirmed: None,
    };
    // One refused bead does not stop the next one.
    let ops = QueueOps::new(env.delegation(), env.runtime.as_ref().unwrap());
    let change = Change::Add(["x-1", "x-9", "x-2"].map(add).to_vec());
    let Outcome { level, text, used } = run_change(&ops, change).await;
    // One bead came into the queue, so the add is a use.
    assert_eq!((level, used), (Level::Error, Some(Feature::QueueAdd)));
    for part in ["Added x-2", "position 1", "does not know the bead x-9"] {
        assert!(text.contains(part), "{text}");
    }
    assert_eq!(fx.queue(), ["x-1", "x-2"]);

    // The project has no base branch `main`, so the stage is not possible.
    git_project(&fx, "other");
    let session = Adder::Session(SessionIdentity::unknown("bdm-root-project"));
    store.add(session, "x-3", None, None, clock()).unwrap();
    let mut app = loaded(100, 24);
    with_stage(&mut app, &[INVOICE]);
    let bead = app.tree.as_ref().unwrap().bead(&BeadId::from(INVOICE));
    let values = app.start_values(bead.unwrap(), None).unwrap();
    let unknown = Change::Approve {
        seen: Box::new(fx.entry("x-3")),
        agent: Some("nope".to_owned()),
        confirmed: None,
    };
    let Outcome { level, text, used } = run_change(&ops, unknown).await;
    assert_eq!((level, used), (Level::Error, None));
    assert!(text.contains("nope"), "{text}");
    assert_eq!(fx.entry("x-3").approved_at, None);
    let approve = Change::Approve {
        seen: Box::new(fx.entry("x-3")),
        agent: None,
        confirmed: Some(beadmux_core::queue::ConfirmedStage {
            promotion: values.promotion.unwrap(),
            paths: values.paths,
        }),
    };
    let Outcome { level, text, used } = run_change(&ops, approve.clone()).await;
    assert_eq!((level, used), (Level::Warn, Some(Feature::QueueApprove)));
    assert!(text.contains("gets the stage none"), "{text}");
    assert_eq!(fx.entry("x-3").stage(), "none");

    // Another process was first: the queue has this state.
    let same = run_change(&ops, Change::SetPaused(false)).await;
    assert_eq!((same.level, same.used), (Level::Info, None));

    // A TUI in an agent session is not the operator.
    drop(ops);
    env.caller = Some("bdm-nope".to_owned());
    let ops = QueueOps::new(env.delegation(), env.runtime.as_ref().unwrap());
    let before = store.load().unwrap();
    let target = Target::from(&before.entries[0]);
    for change in [
        approve,
        Change::Add(vec![add("x-3")]),
        Change::SetPaused(true),
        Change::Remove(target.clone()),
        Change::SetRunPaused(target.clone(), true),
        Change::Move {
            target,
            position: 2,
        },
    ] {
        let Outcome { level, text, used } = run_change(&ops, change).await;
        assert_eq!((level, used), (Level::Error, None), "{text}");
        assert!(text.contains("bdm-nope"), "{text}");
    }
    assert_eq!(store.load().unwrap(), before);
}

//! Tests of the Queue panel: its row, its focus, its keys and its forms.

use beadmux_core::delegate::SessionIdentity;
use beadmux_core::promote::{Stage, Via};
use beadmux_core::queue::{Adder, QueueEntry, QueueRecord, StartState};
use beadmux_core::slots::{Room, SlotUser};
use crossterm::event::KeyCode;
use insta::assert_snapshot;
use ratatui::Terminal;
use ratatui::backend::TestBackend;

use super::*;
use crate::queue_ops::QueueOps;
use crate::queue_starter::tests::Fixture;
use crate::tui::queue::{Change, Event, Outcome, QueueForm, Request, Target, run_change};
use crate::tui::testutil::{beads, beads_closed, clock, key, loaded, press, select};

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
    send(app, Event::Record(Ok(record)));
}

/// An app with the focus on the panel, `entries` and one of three slots in use.
fn open(size: (u16, u16), entries: Vec<QueueEntry>) -> App {
    let mut app = loaded(size.0, size.1);
    set_record(&mut app, entries, false);
    assert_eq!(press(&mut app, 'Q'), [Cmd::Queue(Request::LoadRoom)]);
    send(&mut app, Event::Room(Ok(Some(room(1)))));
    app
}

fn form(app: &App) -> &QueueForm {
    match &app.overlay {
        Some(Overlay::QueueForm(form)) => form,
        other => panic!("no form: {other:?}"),
    }
}

fn selected(app: &App) -> &str {
    app.queue.cursor.selected.as_deref().unwrap_or_default()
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
    assert_snapshot!(draw(&app));
    for c in ['a', 'x'] {
        assert!(changes(&press(&mut app, c)).is_empty());
        assert_eq!(flash_text(&app), "The queue is empty.");
    }
    for c in ['J', 'K', 'j', 'k', 'G'] {
        assert!(press(&mut app, c).is_empty());
    }
    assert!(app.overlay.is_none() && app.queue.focus);
    press(&mut app, 'Q');
    assert!(!app.queue.focus && !app.queue_selected());
}

#[test]
fn a_paused_queue() {
    let mut app = open((100, 20), Vec::new());
    set_record(&mut app, vec![entry(INVOICE)], true);
    assert_snapshot!(draw(&app));
    assert_eq!(changes(&press(&mut app, 'p')), [Change::SetPaused(false)]);
}

#[test]
fn entries_that_wait_for_the_approval_a_blocker_a_live_agent_and_a_failed_start() {
    let mut failed = entry("bdtest-hkd");
    failed.start = Some(StartState {
        attempts: 1,
        running: false,
        at: clock(),
        error: Some("git\u{1b}[2J failed".to_owned()),
    });
    let entries = vec![
        asked(INVOICE),
        entry(BLOCKED),
        entry("bdtest-hkd.2"),
        failed,
        entry("bdtest-gone"),
        entry("bdtest-k2m"),
    ];
    let app = open((110, 26), entries);
    let screen = draw(&app);
    assert!(!screen.contains('\u{1b}'));
    assert_snapshot!(screen);
}

#[test]
fn a_full_limit_shows_the_numbers_and_the_reason() {
    let mut app = open((100, 20), vec![entry(INVOICE), entry(BLOCKED)]);
    assert!(draw(&app).contains("ready to start"));
    send(&mut app, Event::Room(Ok(Some(room(3)))));
    assert_snapshot!(draw(&app));
    // Without a count, the panel does not tell that the bead can start.
    send(&mut app, Event::Room(Err("no server".to_owned())));
    let screen = draw(&app);
    assert!(screen.contains("Agent slots: no server"), "{screen}");
    assert!(!screen.contains("ready to start"), "{screen}");
}

/// The selected entry shows its long title and its reasons in full.
#[test]
fn long_titles() {
    let mut app = loaded(80, 20);
    let mut all = beads();
    for bead in &mut all {
        bead.title = format!(
            "{} and a title that is much longer than one row",
            bead.title
        );
    }
    update(&mut app, Msg::BeadsLoaded(Ok(all)));
    set_record(&mut app, vec![asked(BLOCKED), asked(INVOICE)], false);
    press(&mut app, 'Q');
    send(&mut app, Event::Room(Ok(Some(room(1)))));
    assert_snapshot!(draw(&app));
}

#[test]
fn a_small_terminal_keeps_the_selected_entry_and_the_question_on_the_screen() {
    let ids = [INVOICE, BLOCKED, "bdtest-k2m", "bdtest-hkd"];
    let mut app = open((44, 12), ids.map(asked).to_vec());
    press(&mut app, 'G');
    assert_snapshot!(draw(&app));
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
fn the_status_bar_shows_the_approvals_at_all_times() {
    let mut app = loaded(100, 20);
    assert!(!draw(&app).contains("to approve"));
    set_record(&mut app, vec![asked(INVOICE), entry(BLOCKED)], false);
    let screen = draw(&app);
    let last = screen.lines().rev().nth(1).unwrap();
    assert!(last.contains("Q 1 to approve  bd ✓  tmux ✓"), "{last}");
    press(&mut app, 'Q');
    let screen = draw(&app);
    let last = screen.lines().rev().nth(1).unwrap();
    assert!(last.contains("Q 1 to approve  bd ✓  tmux ✓"), "{last}");
    assert!(screen.contains("1 waits for approval"), "{screen}");
    press(&mut app, 'Q');
    // A narrow screen has only the key and the number.
    update(&mut app, Msg::Resize(44, 12));
    assert!(draw(&app).contains(" Q 1  bd ✓  tmux ✓"));
    set_record(&mut app, vec![entry(INVOICE)], false);
    assert!(!draw(&app).contains("Q 1"));
}

#[test]
fn a_change_of_another_process_keeps_the_selected_entry() {
    let mut app = open((100, 20), vec![entry("x-1"), entry("x-2"), entry("x-3")]);
    press(&mut app, 'j');
    assert_eq!(selected(&app), "x-2");
    press(&mut app, 'x');
    set_record(&mut app, vec![entry("x-3"), entry("x-2")], false);
    assert_eq!(selected(&app), "x-2");
    assert!(matches!(app.overlay, Some(Overlay::QueueRemove(_))));
    // The entry is gone: no question about it, and its place is selected.
    set_record(&mut app, vec![entry("x-3")], false);
    assert_eq!(selected(&app), "x-3");
    assert!(app.overlay.is_none() && app.queue.focus);
    // An error keeps the last entries.
    send(&mut app, Event::Record(Err("version 9".to_owned())));
    let screen = draw(&app);
    assert!(screen.contains("Cannot read the queue: version 9"));
    assert!(screen.contains("x-3"));
}

#[test]
fn the_slots_are_counted_only_while_the_panel_is_on_the_screen() {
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
    assert!(!tick(&mut app, 120));

    // In a one-panel layout, the row can be selected without its panel.
    for (width, full_screen) in [(60, false), (100, true)] {
        let mut app = loaded(width, 20);
        app.full_screen = full_screen;
        assert!(!press(&mut app, 'Q').is_empty());
        send(&mut app, Event::Room(Ok(None)));
        update(&mut app, key(KeyCode::Tab));
        assert!(app.queue_selected() && !app.right_visible() && !app.queue.focus);
        assert!(!tick(&mut app, 60));
        let cmds = update(&mut app, key(KeyCode::Tab));
        assert_eq!(cmds, [Cmd::Queue(Request::LoadRoom)]);
    }
}

#[test]
fn a_second_change_waits_for_the_first() {
    let mut app = open((100, 20), vec![entry("x-1"), entry("x-2"), entry("x-3")]);
    let to = |position| Change::Move {
        target: Target::from(&entry("x-1")),
        position,
    };
    assert_eq!(changes(&press(&mut app, 'J')), [to(2)]);
    assert!(changes(&press(&mut app, 'J')).is_empty());
    assert!(flash_text(&app).contains("still runs"));
    let record = QueueRecord {
        entries: vec![entry("x-2"), entry("x-1"), entry("x-3")],
        ..QueueRecord::default()
    };
    let done = Event::Done {
        outcome: Outcome {
            level: Level::Info,
            text: "Moved x-1 to position 2.".to_owned(),
            used: Some(Feature::QueueMove),
        },
        record: Ok(record),
    };
    send(&mut app, done);
    assert_eq!(flash_text(&app), "Moved x-1 to position 2.");
    assert_eq!(changes(&press(&mut app, 'J')), [to(3)]);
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
    let approve = |cmds: &[Cmd]| match &changes(cmds)[..] {
        [
            Change::Approve {
                seen,
                agent,
                confirmed,
            },
        ] => {
            assert_eq!(**seen, asked(INVOICE));
            assert_eq!(agent.as_deref(), Some("codex"));
            confirmed.as_ref().map(|stage| stage.promotion.to.clone())
        }
        other => panic!("no approval: {other:?}"),
    };
    let cmds = update(&mut app, key(KeyCode::Enter));
    assert_eq!(approve(&cmds), None);
    app.queue.changing = false;
    press(&mut app, 'a');
    press(&mut app, 'l');
    let cmds = update(&mut app, key(KeyCode::Enter));
    assert_eq!(approve(&cmds).as_deref(), Some("main"));
    app.queue.changing = false;
    press(&mut app, 'j');
    assert!(changes(&press(&mut app, 'a')).is_empty());
    assert!(flash_text(&app).ends_with("is approved."));
}

#[test]
fn the_approval_changes_the_agent() {
    let mut app = open((100, 24), vec![entry(BLOCKED), asked(INVOICE)]);
    press(&mut app, 'j');
    let approved = |app: &mut App| match &changes(&update(app, key(KeyCode::Enter)))[..] {
        [Change::Approve { seen, agent, .. }] => {
            assert_eq!(**seen, asked(INVOICE));
            app.queue.changing = false;
            agent.clone()
        }
        other => panic!("no approval: {other:?}"),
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
    press(&mut app, 'a');
    assert!(draw(&app).contains("the tree has no bead bdtest-gone"));
    press(&mut app, 'l');
    assert!(!form(&app).promote);
}

#[test]
fn plus_adds_the_selected_bead_or_asks_for_each_picked_bead() {
    let mut app = loaded(100, 24);
    with_stage(&mut app, &[INVOICE, BLOCKED]);
    set_record(&mut app, vec![entry("bdtest-hkd")], false);
    select(&mut app, INVOICE);
    press(&mut app, 'Q');
    press(&mut app, '+');
    assert_eq!(form(&app).bead, INVOICE);
    let added = |cmds: &[Cmd]| match &changes(cmds)[..] {
        [Change::Add(beads)] => beads
            .iter()
            .map(|add| (add.bead.clone(), add.agent.clone(), add.confirmed.is_some()))
            .collect::<Vec<_>>(),
        other => panic!("no add: {other:?}"),
    };
    let cmds = update(&mut app, key(KeyCode::Enter));
    assert_eq!(added(&cmds), [(INVOICE.to_owned(), None, false)]);
    app.queue.changing = false;
    press(&mut app, 'Q');

    // The live agent of bdtest-hkd.2 and the entry bdtest-hkd are refused.
    for id in ["bdtest-hkd", "bdtest-hkd.2", BLOCKED, INVOICE] {
        select(&mut app, id);
        press(&mut app, ' ');
    }
    press(&mut app, 'Q');
    assert!(draw(&app).contains("+ adds 4 picked beads"));
    press(&mut app, '+');
    let text = flash_text(&app);
    assert!(text.contains("is in the queue, at position 1"), "{text}");
    assert!(text.contains("live agent session"), "{text}");
    assert_eq!(form(&app).bead, BLOCKED);
    press(&mut app, 'l');
    assert_snapshot!(draw(&app));
    let agent = form(&app).agent_id();
    assert!(agent.is_some());
    // Esc in the second form adds nothing and keeps the picked beads.
    assert!(changes(&update(&mut app, key(KeyCode::Enter))).is_empty());
    update(&mut app, key(KeyCode::Esc));
    assert_eq!(app.picked_count(), 4);

    press(&mut app, '+');
    press(&mut app, 'l');
    update(&mut app, key(KeyCode::Tab));
    press(&mut app, 'l');
    update(&mut app, key(KeyCode::Enter));
    assert_eq!(form(&app).bead, INVOICE);
    let cmds = update(&mut app, key(KeyCode::Enter));
    let expected = [
        (BLOCKED.to_owned(), agent.clone(), true),
        (INVOICE.to_owned(), agent, false),
    ];
    assert_eq!(added(&cmds), expected);
    assert_eq!(app.picked_count(), 0);
}

/// The add form for the picked beads `bdtest-hkd.1`, [`BLOCKED`] and
/// [`INVOICE`]. The bead that the tree selected last is not picked.
fn add_picked() -> App {
    let mut app = loaded(100, 24);
    update(&mut app, Msg::Sessions(Arc::default()));
    for id in ["bdtest-hkd.1", BLOCKED, INVOICE] {
        select(&mut app, id);
        press(&mut app, ' ');
    }
    select(&mut app, "bdtest-q7d");
    press(&mut app, 'Q');
    press(&mut app, '+');
    assert_eq!(form(&app).bead, "bdtest-hkd.1");
    app
}

fn close_beads(app: &mut App, ids: &[&str]) {
    update(app, Msg::BeadsLoaded(Ok(beads_closed(ids))));
}

fn added_beads(cmds: &[Cmd]) -> Vec<String> {
    match &changes(cmds)[..] {
        [Change::Add(beads)] => beads.iter().map(|add| add.bead.clone()).collect(),
        other => panic!("no add: {other:?}"),
    }
}

#[test]
fn an_add_skips_the_beads_that_left_the_picked_beads() {
    let enter = || key(KeyCode::Enter);
    // A bead with its answer, and a bead that waits for its form.
    for dropped in ["bdtest-hkd.1", INVOICE] {
        let mut app = add_picked();
        update(&mut app, enter());
        assert_eq!(form(&app).bead, BLOCKED);
        close_beads(&mut app, &[dropped]);
        assert_eq!(form(&app).bead, BLOCKED);
        let mut cmds = update(&mut app, enter());
        let mut rest = vec!["bdtest-hkd.1", BLOCKED];
        if dropped != INVOICE {
            assert_eq!(form(&app).bead, INVOICE);
            cmds = update(&mut app, enter());
            rest = vec![BLOCKED, INVOICE];
        }
        assert_eq!(added_beads(&cmds), rest);
    }

    // The bead of the form: the form stays on it, and Enter skips it.
    let mut app = add_picked();
    update(&mut app, enter());
    close_beads(&mut app, &[BLOCKED]);
    assert_eq!(form(&app).bead, BLOCKED);
    assert!(draw(&app).contains("This bead is not picked now. Enter skips it."));
    assert!(changes(&update(&mut app, enter())).is_empty());
    assert_eq!(form(&app).bead, INVOICE);
    assert!(!draw(&app).contains("This bead is not picked now."));
    let cmds = update(&mut app, enter());
    assert_eq!(added_beads(&cmds), ["bdtest-hkd.1", INVOICE]);
}

#[test]
fn an_add_without_a_picked_bead_changes_nothing() {
    let mut app = add_picked();
    update(&mut app, key(KeyCode::Enter));
    close_beads(&mut app, &["bdtest-hkd.1", BLOCKED, INVOICE]);
    let cmds = update(&mut app, key(KeyCode::Enter));
    assert!(changes(&cmds).is_empty());
    assert!(app.overlay.is_none());
    assert_eq!(
        flash_text(&app),
        "Added 0 beads to the queue. No bead of the form is picked."
    );
}

#[test]
fn enter_goes_to_the_bead() {
    let mut app = open((100, 24), vec![entry(BLOCKED), entry("bdtest-gone")]);
    update(&mut app, key(KeyCode::End));
    update(&mut app, key(KeyCode::Enter));
    assert!(app.queue.focus && flash_text(&app).contains("bdtest-gone"));
    press(&mut app, 'g');
    update(&mut app, key(KeyCode::Enter));
    assert!(!app.queue.focus);
    assert_eq!(app.selected_id().map(BeadId::as_str), Some(BLOCKED));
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

/// Without the focus, the tree keeps its keys and the panel shows no
/// selected entry.
#[test]
fn the_selected_row_shows_the_queue_and_the_tree_keeps_its_keys() {
    let mut app = open((100, 20), vec![asked(INVOICE), entry(BLOCKED)]);
    press(&mut app, 'Q');
    press(&mut app, 'g');
    while !app.queue_selected() {
        press(&mut app, 'j');
    }
    assert!(!app.queue.focus && !app.right_has_keys());
    assert_snapshot!(draw(&app));
    for c in ['x', 'J', 'k'] {
        assert!(changes(&press(&mut app, c)).is_empty());
        assert!(app.overlay.is_none());
    }
    assert!(!app.queue_selected());
}

#[test]
fn escape_and_q_go_back_to_the_row_before_q() {
    for size in [(100, 24), (60, 24)] {
        for back in [key(KeyCode::Esc), key(KeyCode::Char('Q'))] {
            let mut app = loaded(size.0, size.1);
            // The rows of the project section, and the bead rows with the
            // rows below them.
            press(&mut app, 'g');
            for _ in 0..12 {
                let place = |app: &App| {
                    let id = app.selected_id().cloned();
                    (app.project_row(), app.sub_row.clone(), id, app.panel)
                };
                let before = place(&app);
                let on_queue = app.queue_selected();
                press(&mut app, 'Q');
                assert!(app.queue_selected() && app.queue.focus && app.right_visible());
                update(&mut app, back.clone());
                assert!(!app.queue.focus);
                assert_eq!(place(&app), before);
                assert_eq!(app.queue_selected(), on_queue);
                press(&mut app, 'j');
            }
        }
    }
    // The right panel of a narrow screen shows again.
    let mut app = loaded(60, 24);
    select(&mut app, INVOICE);
    update(&mut app, key(KeyCode::Tab));
    assert_eq!(app.panel, Panel::Right);
    press(&mut app, 'Q');
    update(&mut app, key(KeyCode::Esc));
    assert_eq!(app.panel, Panel::Right);
    assert_eq!(app.selected_id().map(BeadId::as_str), Some(INVOICE));
    // In the full-screen mode, the tree shows again.
    let mut app = loaded(100, 24);
    app.full_screen = true;
    press(&mut app, 'Q');
    assert_eq!(app.panel, Panel::Right);
    press(&mut app, 'Q');
    assert_eq!(app.panel, Panel::Tree);
}

/// `Enter` on the row gives the focus, and `Esc` keeps the row.
#[test]
fn enter_on_the_row_and_the_exit_key() {
    for size in [(100, 20), (60, 20)] {
        let mut app = open(size, vec![entry("x-1"), entry("x-2")]);
        press(&mut app, 'Q');
        press(&mut app, 'g');
        while !app.queue_selected() {
            press(&mut app, 'j');
        }
        let exit = Msg::Key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL));
        assert!(
            app.exit_key
                .matches(&KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL))
        );
        for end in [key(KeyCode::Esc), key(KeyCode::Char('Q')), exit] {
            update(&mut app, key(KeyCode::Enter));
            assert!(app.queue.focus && app.right_has_keys());
            press(&mut app, 'G');
            assert_eq!(selected(&app), "x-2");
            update(&mut app, end);
            assert!(!app.queue.focus && app.queue_selected());
            assert_eq!(app.panel, Panel::Tree);
        }
    }
}

#[test]
fn a_click_gives_the_focus_and_the_wheel_moves_the_entry() {
    let entries: Vec<_> = (1..9).map(|n| entry(&format!("x-{n}"))).collect();
    let mut app = open((100, 24), entries);
    press(&mut app, 'Q');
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
    assert!(app.queue_selected() && !app.queue.focus);
    // The wheel needs the focus.
    let x_3 = place(&app, "x-3");
    mouse(&mut app, MouseEventKind::ScrollDown, x_3);
    assert!(!app.queue.focus);
    assert_eq!(selected(&app), "x-1");
    mouse(&mut app, left, x_3);
    assert!(app.queue.focus);
    assert_eq!(selected(&app), "x-3");
    // The second line of an entry, after a scroll of the list.
    press(&mut app, 'G');
    let x_7 = place(&app, "x-7");
    mouse(&mut app, left, (x_7.0, x_7.1 + 1));
    assert_eq!(selected(&app), "x-7");
    mouse(&mut app, MouseEventKind::ScrollUp, x_7);
    assert_eq!(selected(&app), "x-4");
    // A click that is not on an entry keeps the selected entry.
    let slots = place(&app, "Agent slots");
    mouse(&mut app, left, slots);
    assert_eq!(selected(&app), "x-4");
    // The Queue row stays after `Esc`.
    update(&mut app, key(KeyCode::Esc));
    assert!(app.queue_selected());
    // A dialog takes no mouse events.
    update(&mut app, key(KeyCode::Enter));
    press(&mut app, 'x');
    mouse(&mut app, left, slots);
    assert!(matches!(app.overlay, Some(Overlay::QueueRemove(_))));
}

#[test]
fn alt_tab_goes_back_to_the_panel_with_the_focus() {
    let alt_tab = || Msg::Key(KeyEvent::new(KeyCode::Tab, KeyModifiers::ALT));
    for size in [(100, 24), (60, 24)] {
        let mut app = open(size, vec![entry("x-1")]);
        // The numbers go to a row also during the focus.
        update(
            &mut app,
            Msg::Key(KeyEvent::new(KeyCode::Char('0'), KeyModifiers::ALT)),
        );
        assert!(app.title_selected() && !app.queue.focus);
        assert_eq!(app.last_pane(), Some(&RecentEntry::Queue));
        update(&mut app, alt_tab());
        assert!(app.queue_selected() && !app.queue.focus && app.right_visible());
        // From the focus on Activity, the focus goes with the selection.
        press(&mut app, 'g');
        app.panel = Panel::Tree;
        while !app.activity_selected() {
            press(&mut app, 'j');
        }
        update(&mut app, key(KeyCode::Enter));
        assert!(app.activity.focus);
        update(&mut app, alt_tab());
        assert!(app.queue.focus && !app.activity.focus);
        update(&mut app, alt_tab());
        assert!(app.activity.focus && !app.queue.focus);
    }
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
    assert!(draw(&app).contains(&format!("+ adds {INVOICE}")));
    update(&mut app, key(KeyCode::Enter));
    press(&mut app, '+');
    assert_eq!(form(&app).bead, INVOICE);
    update(&mut app, key(KeyCode::Esc));
    assert!(app.queue.focus);
    // A load changes the title, and then removes the bead.
    let mut all = beads();
    let bead = all.iter_mut().find(|b| b.id.as_str() == INVOICE).unwrap();
    bead.title = "New title".to_owned();
    update(&mut app, Msg::BeadsLoaded(Ok(all.clone())));
    assert!(draw(&app).contains(&format!("+ adds {INVOICE}  New title")));
    all.retain(|bead| bead.id.as_str() != INVOICE);
    update(&mut app, Msg::BeadsLoaded(Ok(all)));
    assert!(app.queue_bead().is_none());
    assert!(draw(&app).contains("Select a bead in the tree"));
    press(&mut app, '+');
    assert!(app.overlay.is_none());
    assert!(flash_text(&app).contains("Select a bead"));
}

/// The keys of a form do not reach the list, and its end keeps the focus.
#[test]
fn a_form_keeps_the_focus_and_the_entry_of_the_panel() {
    let mut app = open((44, 12), vec![entry("x-1"), asked(INVOICE), entry("x-3")]);
    press(&mut app, 'j');
    press(&mut app, 'a');
    for code in [KeyCode::PageDown, KeyCode::PageUp, KeyCode::Down] {
        update(&mut app, key(code));
        assert_eq!(selected(&app), INVOICE);
    }
    update(&mut app, key(KeyCode::Esc));
    assert!(app.overlay.is_none() && app.queue.focus);
    // Without a form, the page keys move the selected entry.
    update(&mut app, key(KeyCode::PageDown));
    assert_eq!(selected(&app), "x-3");
    update(&mut app, key(KeyCode::PageUp));
    assert_eq!(selected(&app), "x-1");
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
    let record = fx.store().load().map_err(|e| e.to_string());
    send(app, Event::Done { outcome, record });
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
    assert!(draw(&app).contains("x-1"));
    let operator = beadmux_core::delegate::StepCaller::Operator;
    store.remove(&operator, "x-1").unwrap();
    let msg = tokio::time::timeout(wait, rx.recv()).await.unwrap();
    update(&mut app, msg.unwrap());
    assert!(draw(&app).contains("The queue is empty."));
    task.abort();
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
        update(&mut app, key(KeyCode::Tab));
        press(&mut app, ' ');
        let cmds = update(&mut app, key(KeyCode::Enter));
        assert_eq!(run(&mut app, &fx, &cmds).await, Level::Info);
        press(&mut app, 'Q');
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
    send(&mut app, Event::Record(Ok(store.load().unwrap())));
    press(&mut app, 'Q');
    press(&mut app, 'G');
    press(&mut app, 'a');
    press(&mut app, 'l');
    update(&mut app, key(KeyCode::Tab));
    for _ in 0..2 {
        press(&mut app, 'l');
    }
    let cmds = update(&mut app, key(KeyCode::Enter));
    assert_eq!(run(&mut app, &fx, &cmds).await, Level::Info);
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
        let cmds = press(&mut app, 'p');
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

/// The agent replaces its entry while the operator reads the form.
#[tokio::test]
async fn an_entry_that_was_replaced_during_the_form_is_not_approved() {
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
    press(&mut app, 'a');
    update(&mut app, key(KeyCode::Tab));
    press(&mut app, 'l');
    let operator = beadmux_core::delegate::StepCaller::Operator;
    store.remove(&operator, "x-1").unwrap();
    add("opencode", 1);
    let replaced = store.load().unwrap();
    // The new record does not change the entry of the open form.
    send(&mut app, Event::Record(Ok(replaced.clone())));
    let cmds = update(&mut app, key(KeyCode::Enter));
    assert_eq!(run(&mut app, &fx, &cmds).await, Level::Error);
    let text = flash_text(&app);
    assert!(text.contains("changed during the approval"), "{text}");
    assert_eq!(store.load().unwrap(), replaced);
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

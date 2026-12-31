//! Tests of the queue window (`Q`).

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
use crate::tui::queue::{Change, Event, Outcome, QueueForm, QueueWindow, Request, run_change};
use crate::tui::testutil::{beads, clock, key, loaded, press, select};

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

/// An app with the open window, `entries` and one of three slots in use.
fn open(size: (u16, u16), entries: Vec<QueueEntry>) -> App {
    let mut app = loaded(size.0, size.1);
    set_record(&mut app, entries, false);
    assert_eq!(press(&mut app, 'Q'), [Cmd::Queue(Request::LoadRoom)]);
    send(&mut app, Event::Room(Ok(Some(room(1)))));
    app
}

fn window(app: &App) -> &QueueWindow {
    match &app.overlay {
        Some(Overlay::Queue(window)) => window,
        other => panic!("the queue is not open: {other:?}"),
    }
}

fn form(app: &App) -> &QueueForm {
    window(app).form.as_ref().expect("a form")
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
    press(&mut app, 'Q');
    assert!(app.overlay.is_none());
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
    // Without a count, the window does not tell that the bead can start.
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
fn the_status_bar_shows_the_approvals_without_the_window() {
    let mut app = loaded(100, 20);
    assert!(!draw(&app).contains("to approve"));
    set_record(&mut app, vec![asked(INVOICE), entry(BLOCKED)], false);
    let screen = draw(&app);
    let last = screen.lines().rev().nth(1).unwrap();
    assert!(last.contains("Q 1 to approve  bd ✓  tmux ✓"), "{last}");
    // The window has the number in its title, so the keys get the place.
    press(&mut app, 'Q');
    let screen = draw(&app);
    assert!(!screen.contains("to approve") && screen.contains("1 waits for approval"));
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
    let selected = |app: &App| window(app).selected.clone().unwrap_or_default();
    assert_eq!(selected(&app), "x-2");
    press(&mut app, 'x');
    set_record(&mut app, vec![entry("x-3"), entry("x-2")], false);
    assert_eq!(selected(&app), "x-2");
    assert!(window(&app).removing.is_some());
    // The entry is gone: no question about it, and its place is selected.
    set_record(&mut app, vec![entry("x-3")], false);
    assert_eq!(selected(&app), "x-3");
    assert!(window(&app).removing.is_none());
    // An error keeps the last entries.
    send(&mut app, Event::Record(Err("version 9".to_owned())));
    let screen = draw(&app);
    assert!(screen.contains("Cannot read the queue: version 9"));
    assert!(screen.contains("x-3"));
}

#[test]
fn the_slots_are_counted_only_while_the_window_is_open() {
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
}

#[test]
fn a_second_change_waits_for_the_first() {
    let mut app = open((100, 20), vec![entry("x-1"), entry("x-2"), entry("x-3")]);
    let to = |position| Change::Move {
        bead: "x-1".to_owned(),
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
        for text in ["Added by", "Agent", "Promote"].into_iter().chain(paths) {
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
    press(&mut app, 'q');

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

#[test]
fn enter_goes_to_the_bead() {
    let mut app = open((100, 24), vec![entry(BLOCKED), entry("bdtest-gone")]);
    update(&mut app, key(KeyCode::End));
    update(&mut app, key(KeyCode::Enter));
    assert!(app.overlay.is_some());
    press(&mut app, 'g');
    update(&mut app, key(KeyCode::Enter));
    assert!(app.overlay.is_none());
    assert_eq!(app.selected_id().map(BeadId::as_str), Some(BLOCKED));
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
        press(&mut app, 'q');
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
    for change in [
        approve,
        Change::Add(vec![add("x-3")]),
        Change::SetPaused(true),
        Change::Remove("x-1".to_owned()),
        Change::Move {
            bead: "x-1".to_owned(),
            position: 2,
        },
    ] {
        let Outcome { level, text, used } = run_change(&ops, change).await;
        assert_eq!((level, used), (Level::Error, None), "{text}");
        assert!(text.contains("bdm-nope"), "{text}");
    }
    assert_eq!(store.load().unwrap(), before);
}

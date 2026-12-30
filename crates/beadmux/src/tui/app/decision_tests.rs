//! Tests of the decision inbox (`i`).

use beadmux_beads::fake::bead;
use beadmux_core::decisions::memory::MemoryBackend;
use beadmux_core::decisions::{Choice, HUMAN_LABEL, ISSUE_TYPE, LABEL, Reply};
use crossterm::event::KeyCode;
use insta::assert_snapshot;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::layout::Position;

use super::*;
use crate::tui::decisions::fixture::{
    ASKER, WAITING, backend, later, load, question, records, service,
};
use crate::tui::decisions::{DIALOG_TEXT, PromptKind, RowKey};
use crate::tui::testutil::{beads, ctrl, key, loaded, press, select, type_text};

fn flash_text(app: &App) -> &str {
    app.flash.as_ref().map_or("", |f| f.text.as_str())
}

fn inbox(app: &App) -> &Inbox {
    match &app.overlay {
        Some(Overlay::Decisions(inbox)) => inbox,
        other => panic!("the inbox is not open: {other:?}"),
    }
}

fn actions(cmds: &[Cmd]) -> Vec<DecisionAction> {
    cmds.iter()
        .filter_map(|cmd| match cmd {
            Cmd::Decision(action) => Some(action.clone()),
            _ => None,
        })
        .collect()
}

fn loads(cmds: &[Cmd]) -> usize {
    let loads = cmds.iter().filter(|cmd| **cmd == Cmd::LoadDecisions);
    loads.count()
}

fn selected(app: &App) -> Option<RowKey> {
    let inbox = inbox(app);
    let rows = inbox.rows(&app.sessions, app.clock);
    let keys: Vec<RowKey> = rows.iter().map(|row| row.key()).collect();
    keys.get(inbox.index(&keys)).cloned()
}

fn draw(app: &App) -> Terminal<TestBackend> {
    let backend = TestBackend::new(app.screen.width, app.screen.height);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|frame| {
            crate::tui::view::render(app, frame);
        })
        .unwrap();
    terminal
}

/// An app with the open inbox and the three records of the fixture. The
/// agent on `bdtest-hkd.1` waits at a dialog.
async fn open() -> (App, MemoryBackend) {
    let backend = backend();
    let items = records(&backend).await;
    let mut app = loaded(110, 32);
    update(&mut app, Msg::Tick(later(&backend)));
    let cmds = press(&mut app, 'i');
    assert_eq!(loads(&cmds), 1);
    update(&mut app, Msg::DecisionsLoaded(Ok(items)));
    (app, backend)
}

fn answer(id: &str, choice: Choice, reason: Option<&str>) -> DecisionAction {
    DecisionAction::Answer {
        id: BeadId::from(id),
        reply: Reply {
            choice,
            reason: reason.map(str::to_owned),
        },
    }
}

fn decision_done(result: Result<String, String>) -> Msg {
    let feature = Feature::DecisionsAnswer;
    Msg::DecisionDone { feature, result }
}

#[tokio::test]
async fn i_opens_the_inbox_and_loads_the_records() {
    let backend = backend();
    let items = records(&backend).await;
    let mut app = loaded(110, 32);
    update(&mut app, Msg::Tick(later(&backend)));
    let cmds = press(&mut app, 'i');
    assert_eq!(cmds, [Cmd::LoadDecisions]);
    assert!(!inbox(&app).loaded);
    assert!(
        draw(&app)
            .backend()
            .to_string()
            .contains(" Decisions · 0 open · 0 deferred · 1 dialog · loading… ")
    );
    // One load runs at a time.
    assert_eq!(loads(&update(&mut app, Msg::Tick(later(&backend)))), 0);
    assert_eq!(loads(&update(&mut app, Msg::Resize(110, 32))), 0);

    update(&mut app, Msg::DecisionsLoaded(Ok(items.clone())));
    assert!(inbox(&app).loaded);
    assert_eq!(inbox(&app).items.len(), 3);
    assert_eq!(selected(&app), Some(RowKey::Record(BeadId::from("d-1"))));
    assert_snapshot!(draw(&app).backend().to_string());

    // The same bead data starts no load. A change of a decision record in
    // the bead data loads the records again.
    assert_eq!(loads(&update(&mut app, Msg::BeadsLoaded(Ok(beads())))), 0);
    let mut record = bead("d-1", "Store the sessions in redis or in the database?");
    record.issue_type = ISSUE_TYPE.to_owned();
    record.labels = vec![LABEL.to_owned(), HUMAN_LABEL.to_owned()];
    let mut with_record = beads();
    with_record.push(record);
    assert_eq!(
        loads(&update(&mut app, Msg::BeadsLoaded(Ok(with_record.clone())))),
        1
    );
    assert_eq!(
        loads(&update(&mut app, Msg::BeadsLoaded(Ok(with_record.clone())))),
        0
    );
    update(&mut app, Msg::DecisionsLoaded(Ok(items)));
    assert_eq!(
        loads(&update(&mut app, Msg::BeadsLoaded(Ok(with_record)))),
        0
    );
    // `R` loads them again.
    assert_eq!(loads(&press(&mut app, 'R')), 1);
    assert_eq!(flash_text(&app), "Reloading the decision records…");

    // A failed load keeps the records and shows the error.
    update(&mut app, Msg::DecisionsLoaded(Err("bd stopped".to_owned())));
    assert_eq!(inbox(&app).items.len(), 3);
    assert_eq!(inbox(&app).error.as_deref(), Some("bd stopped"));
    assert_eq!(
        flash_text(&app),
        "Cannot load the decision records: bd stopped"
    );
    assert!(
        draw(&app)
            .backend()
            .to_string()
            .contains(" 1 dialog · stale ")
    );

    // `Esc`, `q` and `i` close the inbox. A late result changes nothing.
    for close in [KeyCode::Esc, KeyCode::Char('q'), KeyCode::Char('i')] {
        update(&mut app, key(close));
        assert!(app.overlay.is_none(), "{close:?}");
        update(&mut app, Msg::DecisionsLoaded(Ok(Vec::new())));
        assert!(app.overlay.is_none());
        press(&mut app, 'i');
    }
}

#[tokio::test]
async fn a_digit_chooses_an_option_and_enter_sends_the_answer() {
    let (mut app, _backend) = open().await;
    assert_eq!(actions(&press(&mut app, '2')), []);
    let prompt = inbox(&app).prompt.as_ref().unwrap();
    assert_eq!(prompt.kind, PromptKind::Option("db".to_owned()));
    assert_eq!(prompt.label(), "Answer d-1 with the option db");
    // The keys go to the input line: `q` and `j` are text.
    type_text(&mut app, "quick ");
    update(&mut app, Msg::Paste("jobs\nfirst".to_owned()));
    let terminal = draw(&app);
    let screen = terminal.backend().to_string();
    assert!(
        screen.contains("Answer d-1 with the option db › quick jobs first"),
        "{screen}"
    );
    assert_eq!(
        terminal.backend().cursor_position(),
        Position::new(5 + 32 + 16, 27)
    );
    assert_eq!(selected(&app), Some(RowKey::Record(BeadId::from("d-1"))));

    let cmds = update(&mut app, key(KeyCode::Enter));
    assert_eq!(
        actions(&cmds),
        [answer(
            "d-1",
            Choice::Option("db".to_owned()),
            Some("quick jobs first")
        )]
    );
    assert!(inbox(&app).prompt.is_none());
    assert_eq!(flash_text(&app), "Answering the decision d-1…");

    // The result shows as a message. The beads and the records load again.
    let done = "Answered the decision d-1: option db: Use the database.".to_owned();
    let cmds = update(&mut app, decision_done(Ok(done.clone())));
    assert_eq!(flash_text(&app), done);
    assert!(cmds.contains(&Cmd::ReloadBeads));
    assert_eq!(loads(&cmds), 1);
    let failed = "Cannot answer the decision d-1: the decision d-1 has an answer already.";
    update(&mut app, Msg::DecisionsLoaded(Ok(Vec::new())));
    let cmds = update(&mut app, decision_done(Err(failed.to_owned())));
    assert_eq!(flash_text(&app), failed);
    assert_eq!(app.flash.as_ref().map(|f| f.level), Some(Level::Error));
    assert_eq!(loads(&cmds), 1);

    // An option without a reason, and a digit without an option.
    let (mut app, _backend) = open().await;
    press(&mut app, '1');
    let cmds = update(&mut app, key(KeyCode::Enter));
    assert_eq!(
        actions(&cmds),
        [answer("d-1", Choice::Option("redis".to_owned()), None)]
    );
    assert_eq!(actions(&press(&mut app, '3')), []);
    assert!(inbox(&app).prompt.is_none());
    assert_eq!(flash_text(&app), "The decision d-1 has no option 3.");
}

#[tokio::test]
async fn a_free_text_answer_and_a_rejection_need_a_text() {
    let (mut app, _backend) = open().await;
    for (open_key, kind, message) in [
        ('a', PromptKind::Text, "Type the answer."),
        ('x', PromptKind::Reject, "A rejection needs a reason."),
    ] {
        press(&mut app, open_key);
        assert_eq!(inbox(&app).prompt.as_ref().unwrap().kind, kind);
        let cmds = update(&mut app, key(KeyCode::Enter));
        assert_eq!(actions(&cmds), []);
        assert_eq!(flash_text(&app), message);
        assert!(inbox(&app).prompt.is_some());
        // `Esc` goes back to the list, and the inbox stays open.
        update(&mut app, key(KeyCode::Esc));
        assert!(inbox(&app).prompt.is_none());
    }

    press(&mut app, 'a');
    type_text(&mut app, "Use both.");
    let cmds = update(&mut app, key(KeyCode::Enter));
    assert_eq!(
        actions(&cmds),
        [answer("d-1", Choice::Text("Use both.".to_owned()), None)]
    );
    press(&mut app, 'x');
    type_text(&mut app, "Not in this release.");
    let cmds = update(&mut app, key(KeyCode::Enter));
    assert_eq!(
        actions(&cmds),
        [answer("d-1", Choice::Reject, Some("Not in this release."))]
    );
    // A take-over needs no reason.
    press(&mut app, 't');
    assert_eq!(
        inbox(&app).prompt.as_ref().unwrap().label(),
        "Take over the work of d-1"
    );
    let cmds = update(&mut app, key(KeyCode::Enter));
    assert_eq!(actions(&cmds), [answer("d-1", Choice::TakeOver, None)]);
}

#[tokio::test]
async fn d_defers_and_u_ends_the_deferral() {
    let (mut app, _backend) = open().await;
    // d-1 is open.
    assert_eq!(actions(&press(&mut app, 'u')), []);
    assert_eq!(flash_text(&app), "The decision d-1 is not deferred.");
    press(&mut app, 'd');
    type_text(&mut app, "After the release.");
    let cmds = update(&mut app, key(KeyCode::Enter));
    assert_eq!(
        actions(&cmds),
        [DecisionAction::Defer {
            id: BeadId::from("d-1"),
            reason: Some("After the release.".to_owned()),
        }]
    );
    assert_eq!(flash_text(&app), "Deferring the decision d-1…");

    // d-2 is deferred.
    press(&mut app, 'j');
    assert_eq!(selected(&app), Some(RowKey::Record(BeadId::from("d-2"))));
    assert_eq!(actions(&press(&mut app, 'd')), []);
    assert!(inbox(&app).prompt.is_none());
    assert_eq!(
        flash_text(&app),
        "The decision d-2 is deferred. u ends the deferral."
    );
    let cmds = press(&mut app, 'u');
    assert_eq!(
        actions(&cmds),
        [DecisionAction::Resume {
            id: BeadId::from("d-2"),
        }]
    );
    // A deferred record accepts an answer.
    press(&mut app, '1');
    let cmds = update(&mut app, key(KeyCode::Enter));
    assert_eq!(
        actions(&cmds),
        [answer("d-2", Choice::Option("redis".to_owned()), None)]
    );
}

#[tokio::test]
async fn a_record_with_an_answer_accepts_no_second_answer() {
    let (mut app, _backend) = open().await;
    press(&mut app, 'j');
    press(&mut app, 'j');
    assert_eq!(selected(&app), Some(RowKey::Record(BeadId::from("d-3"))));
    for answer_key in ['1', 'a', 'd', 'u', 'x', 't'] {
        app.flash = None;
        assert_eq!(actions(&press(&mut app, answer_key)), []);
        assert!(inbox(&app).prompt.is_none());
        assert_eq!(flash_text(&app), "The decision d-3 has an answer.");
    }
}

#[tokio::test]
async fn a_key_with_ctrl_or_alt_starts_no_answer() {
    let (mut app, _backend) = open().await;
    for c in ['1', 'a', 'x', 't', 'q', 'i', 's', 'j', 'R'] {
        for modifiers in [KeyModifiers::CONTROL, KeyModifiers::ALT] {
            let event = KeyEvent::new(KeyCode::Char(c), modifiers);
            let cmds = update(&mut app, Msg::Key(event));
            assert_eq!(cmds, [], "{c} {modifiers:?}");
            assert!(inbox(&app).prompt.is_none(), "{c} {modifiers:?}");
            assert_eq!(selected(&app), Some(RowKey::Record(BeadId::from("d-1"))));
        }
    }
}

#[tokio::test]
async fn a_session_row_accepts_no_answer_and_enter_opens_the_session() {
    let (mut app, _backend) = open().await;
    press(&mut app, 'G');
    assert_eq!(selected(&app), Some(RowKey::Session(WAITING.to_owned())));
    let screen = draw(&app).backend().to_string();
    assert!(
        screen.contains("The agent session bdm-bdtest-hkd_1 shows a dialog"),
        "{screen}"
    );
    assert!(screen.contains(DIALOG_TEXT), "{screen}");

    // No key of the inbox answers the dialog or sends keys to the session.
    for answer_key in ['1', '2', 'a', 'd', 'u', 'x', 't'] {
        app.flash = None;
        let cmds = press(&mut app, answer_key);
        assert_eq!(cmds, [], "{answer_key}");
        assert!(inbox(&app).prompt.is_none());
        assert_eq!(flash_text(&app), DIALOG_TEXT);
    }

    // `Enter` goes to the session. The keys stay with bdm.
    let cmds = update(&mut app, key(KeyCode::Enter));
    assert!(app.overlay.is_none());
    assert_eq!(app.selected_id().map(BeadId::as_str), Some("bdtest-hkd.1"));
    assert_eq!(
        app.selected_session()
            .map(|view| view.session.name.as_str()),
        Some(WAITING)
    );
    assert_eq!(app.view, PanelView::Agent);
    assert!(app.focus.is_none());
    assert_eq!(actions(&cmds), []);
    let sends = cmds.iter().filter(|cmd| {
        matches!(cmd, Cmd::StartAgent { .. } | Cmd::Decision(_))
            || format!("{cmd:?}").contains("Input")
    });
    assert_eq!(sends.count(), 0, "{cmds:?}");
}

#[tokio::test]
async fn enter_goes_to_the_target_bead_and_s_to_the_session_that_asked() {
    let (mut app, backend) = open().await;
    // d-1 is about bdtest-hkd.2, and the agent on that bead asked.
    update(&mut app, key(KeyCode::Enter));
    assert!(app.overlay.is_none());
    assert_eq!(app.selected_id().map(BeadId::as_str), Some("bdtest-hkd.2"));
    assert_eq!(app.view, PanelView::Details);

    select(&mut app, "bdtest-hkd.3");
    press(&mut app, 'i');
    let items = load(&service(&backend)).await;
    update(&mut app, Msg::DecisionsLoaded(Ok(items)));
    press(&mut app, 's');
    assert!(app.overlay.is_none());
    assert_eq!(app.selected_id().map(BeadId::as_str), Some("bdtest-hkd.2"));
    assert_eq!(
        app.selected_session()
            .map(|view| view.session.name.as_str()),
        Some(ASKER)
    );
    assert_eq!(app.view, PanelView::Agent);
    assert!(app.focus.is_none());
}

#[tokio::test]
async fn a_record_without_a_session_or_a_bead_in_the_tree_keeps_the_inbox_open() {
    let (mut app, backend) = open().await;
    // d-2 names no session.
    press(&mut app, 'j');
    press(&mut app, 's');
    assert!(app.overlay.is_some());
    assert_eq!(flash_text(&app), "The decision d-2 names no session.");

    // The tree has no bead with the id of this target.
    backend.add_task("zz-9", "Not in the tree");
    let decisions = service(&backend);
    let mut question = question("zz-9");
    question.session = Some("bdm-zz-9".to_owned());
    decisions.ask(&question).await.unwrap();
    let items = load(&decisions).await;
    update(&mut app, Msg::DecisionsLoaded(Ok(items)));
    press(&mut app, 'g');
    press(&mut app, 'j');
    assert_eq!(selected(&app), Some(RowKey::Record(BeadId::from("d-4"))));
    update(&mut app, key(KeyCode::Enter));
    assert!(app.overlay.is_some());
    assert_eq!(flash_text(&app), "The tree has no bead zz-9.");
    press(&mut app, 's');
    assert!(app.overlay.is_some());
    assert_eq!(flash_text(&app), "bdm has no session bdm-zz-9 that asked.");
}

#[tokio::test]
async fn tab_shows_all_records_and_the_page_keys_scroll_the_detail() {
    let (mut app, backend) = open().await;
    // 8 days later, the answer d-3 still waits for its receiver.
    update(
        &mut app,
        Msg::Tick(backend.now() + chrono::TimeDelta::days(8)),
    );
    assert_eq!(inbox(&app).rows(&app.sessions, app.clock).len(), 4);
    assert!(!inbox(&app).all);
    update(&mut app, key(KeyCode::Tab));
    assert!(inbox(&app).all);
    assert!(draw(&app).backend().to_string().contains("· all records "));
    update(&mut app, key(KeyCode::Tab));
    assert!(!inbox(&app).all);

    // The detail fits on this screen: the page keys change nothing.
    update(&mut app, key(KeyCode::PageDown));
    assert_eq!(inbox(&app).scroll, 0);
    // On a short screen the detail scrolls, and stops at its end.
    update(&mut app, Msg::Resize(110, 20));
    update(&mut app, key(KeyCode::PageDown));
    assert_eq!(inbox(&app).scroll, 6);
    update(&mut app, ctrl('d'));
    assert_eq!(inbox(&app).scroll, 11);
    update(&mut app, ctrl('u'));
    assert_eq!(inbox(&app).scroll, 5);
    update(&mut app, key(KeyCode::PageUp));
    assert_eq!(inbox(&app).scroll, 0);
    // A different row starts at the top of its detail.
    update(&mut app, key(KeyCode::PageDown));
    press(&mut app, 'j');
    assert_eq!(inbox(&app).scroll, 0);
}

#[tokio::test]
async fn the_inbox_selects_the_record_of_the_selected_bead() {
    let backend = backend();
    let items = records(&backend).await;
    let mut app = loaded(110, 32);
    let mut record = bead("d-3", "Keep the password rules?");
    record.issue_type = ISSUE_TYPE.to_owned();
    record.labels = vec![LABEL.to_owned(), HUMAN_LABEL.to_owned()];
    let mut with_record = beads();
    with_record.push(record);
    update(&mut app, Msg::BeadsLoaded(Ok(with_record)));
    update(&mut app, Msg::Tick(later(&backend)));
    select(&mut app, "d-3");
    press(&mut app, 'i');
    assert!(inbox(&app).all);
    update(&mut app, Msg::DecisionsLoaded(Ok(items)));
    assert_eq!(selected(&app), Some(RowKey::Record(BeadId::from("d-3"))));
}

#[test]
fn the_status_bar_and_the_help_show_the_keys_of_the_inbox() {
    let mut app = loaded(110, 32);
    press(&mut app, 'i');
    let screen = draw(&app).backend().to_string();
    let hints = screen.lines().rev().nth(1).unwrap_or_default().to_owned();
    for hint in [
        "1-9 option",
        "a answer",
        "d defer",
        "u resume",
        "x reject",
        "t take over",
        "⏎ source",
        "esc close",
    ] {
        assert!(hints.contains(hint), "{hint}: {hints}");
    }
    // Without a record and without a session that waits, the inbox tells
    // that it is empty.
    update(&mut app, Msg::Sessions(Arc::new(Vec::new())));
    update(&mut app, Msg::DecisionsLoaded(Ok(Vec::new())));
    let screen = draw(&app).backend().to_string();
    assert!(
        screen.contains("No decision waits for the operator. Tab shows all records."),
        "{screen}"
    );
    // The input line has its own hints.
    update(&mut app, Msg::Sessions(crate::tui::testutil::sessions()));
    press(&mut app, 'G');
    update(&mut app, key(KeyCode::Esc));
    press(&mut app, 'i');
    update(&mut app, key(KeyCode::Esc));
    press(&mut app, '?');
    type_text(&mut app, "decision");
    let screen = draw(&app).backend().to_string();
    assert!(
        screen.contains("Open the decision inbox: the questions for the operator"),
        "{screen}"
    );
}

#[test]
fn activity_shows_the_counts_of_the_records_that_wait() {
    let record = |id: &str, status: BeadStatus| {
        let mut record = bead(id, "Which store?");
        record.issue_type = ISSUE_TYPE.to_owned();
        record.labels = vec![LABEL.to_owned(), HUMAN_LABEL.to_owned()];
        record.status = status;
        record
    };
    let activity = |app: &mut App| {
        // The Activity row is below the project root.
        press(app, 'g');
        for _ in 0..4 {
            if !app.activity_selected() {
                press(app, 'j');
            }
        }
        assert!(app.activity_selected());
        draw(app).backend().to_string()
    };
    // Without a decision record, Activity has no row for the inbox, also
    // when an agent waits at a dialog.
    let mut app = loaded(110, 32);
    assert!(!activity(&mut app).contains("Decisions"));

    let mut with_records = beads();
    with_records.extend([
        record("d-1", BeadStatus::Open),
        record("d-2", BeadStatus::InProgress),
        record("d-3", BeadStatus::Deferred),
        record("d-4", BeadStatus::Closed),
    ]);
    // A decision bead without the label is not a decision record.
    let mut adr = record("d-5", BeadStatus::Open);
    adr.labels.clear();
    with_records.push(adr);
    update(&mut app, Msg::BeadsLoaded(Ok(with_records.clone())));
    let screen = activity(&mut app);
    assert!(
        screen.contains("Decisions · 2 open · 1 deferred · 1 dialog  i opens the inbox"),
        "{screen}"
    );
    // The row is a text row: the selection of Activity skips it.
    update(&mut app, key(KeyCode::Enter));
    assert!(app.activity.focus);
    assert!(app.activity_subject().is_some());

    // The key `i` opens the inbox from Activity.
    update(&mut app, key(KeyCode::Esc));
    press(&mut app, 'i');
    assert!(matches!(app.overlay, Some(Overlay::Decisions(_))));
    update(&mut app, key(KeyCode::Esc));

    // The answers remove the row.
    for bead in &mut with_records {
        if bead.issue_type == ISSUE_TYPE {
            bead.status = BeadStatus::Closed;
        }
    }
    update(&mut app, Msg::BeadsLoaded(Ok(with_records)));
    assert!(!activity(&mut app).contains("Decisions ·"));
}

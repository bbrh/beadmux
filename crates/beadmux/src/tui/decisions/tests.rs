//! Tests of the model of the decision inbox.

use beadmux_beads::fake::bead;
use beadmux_core::AgentStatus;
use beadmux_core::decisions::{HUMAN_LABEL, ISSUE_TYPE, LABEL};
use chrono::TimeDelta;

use super::fixture::{ASKER, WAITING, backend, choose, later, load, question, records, service};
use super::*;
use crate::tui::testutil::{session, sessions};

fn text_of(line: &Line<'_>) -> String {
    line.spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect()
}

fn doc_text(lines: &[DocLine]) -> String {
    let lines: Vec<String> = lines
        .iter()
        .map(|line| {
            let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
            text.trim_end().to_owned()
        })
        .collect();
    lines.join("\n")
}

fn inbox(items: Vec<Inspection>) -> Inbox {
    let mut inbox = Inbox::default();
    inbox.set(Ok(items));
    inbox
}

fn keys(rows: &[Row<'_>]) -> Vec<RowKey> {
    rows.iter().map(Row::key).collect()
}

fn record_key(id: &str) -> RowKey {
    RowKey::Record(BeadId::from(id))
}

#[test]
fn a_prompt_gives_the_action_for_its_text() {
    let id = BeadId::from("d-1");
    let prompt = |kind: PromptKind, text: &str| Prompt {
        id: id.clone(),
        kind,
        input: Input::new(text.to_owned()),
    };
    let answer = |choice: Choice, reason: Option<&str>| DecisionAction::Answer {
        id: id.clone(),
        reply: Reply {
            choice,
            reason: reason.map(str::to_owned),
        },
    };
    let option = || PromptKind::Option("db".to_owned());
    assert_eq!(
        prompt(option(), "").action(),
        Ok(answer(Choice::Option("db".to_owned()), None))
    );
    assert_eq!(
        prompt(option(), "  The team knows it. ").action(),
        Ok(answer(
            Choice::Option("db".to_owned()),
            Some("The team knows it.")
        ))
    );
    assert_eq!(
        prompt(PromptKind::Text, "  ").action(),
        Err("Type the answer.")
    );
    assert_eq!(
        prompt(PromptKind::Text, " Use both. ").action(),
        Ok(answer(Choice::Text("Use both.".to_owned()), None))
    );
    assert_eq!(
        prompt(PromptKind::Reject, "").action(),
        Err("A rejection needs a reason.")
    );
    assert_eq!(
        prompt(PromptKind::Reject, "Not now.").action(),
        Ok(answer(Choice::Reject, Some("Not now.")))
    );
    assert_eq!(
        prompt(PromptKind::TakeOver, "").action(),
        Ok(answer(Choice::TakeOver, None))
    );
    assert_eq!(
        prompt(PromptKind::Defer, "After the release.").action(),
        Ok(DecisionAction::Defer {
            id: id.clone(),
            reason: Some("After the release.".to_owned()),
        })
    );
    assert_eq!(
        prompt(option(), "").label(),
        "Answer d-1 with the option db"
    );
    assert_eq!(prompt(PromptKind::Reject, "").hint(), "The reason");
    assert_eq!(
        prompt(PromptKind::Defer, "").hint(),
        "The reason (optional)"
    );
}

#[tokio::test]
async fn an_action_changes_the_record_and_gives_the_message() {
    let backend = backend();
    let decisions = service(&backend);
    let id = decisions
        .ask(&question("bdtest-hkd.2"))
        .await
        .unwrap()
        .record
        .id;

    let defer = DecisionAction::Defer {
        id: id.clone(),
        reason: None,
    };
    assert_eq!(defer.start_text(), "Deferring the decision d-1…");
    assert_eq!(
        run_action(&decisions, &defer).await,
        Ok("Deferred the decision d-1. It still blocks its beads.".to_owned())
    );
    assert!(!backend.is_ready(&BeadId::from("bdtest-hkd.2")));
    let resume = DecisionAction::Resume { id: id.clone() };
    assert_eq!(
        run_action(&decisions, &resume).await,
        Ok("The decision d-1 is open again.".to_owned())
    );

    let answer = DecisionAction::Answer {
        id: id.clone(),
        reply: choose("redis"),
    };
    assert_eq!(answer.start_text(), "Answering the decision d-1…");
    assert_eq!(
        run_action(&decisions, &answer).await,
        Ok("Answered the decision d-1: option redis: Use redis.".to_owned())
    );
    assert!(backend.is_ready(&BeadId::from("bdtest-hkd.2")));
    // A second answer, a deferral and a resume change nothing.
    let writes = backend.writes();
    assert_eq!(
        run_action(&decisions, &answer).await,
        Err(
            "Cannot answer the decision d-1: the decision d-1 has an answer already from \
             Operator."
                .to_owned()
        )
    );
    let error = run_action(&decisions, &defer).await.unwrap_err();
    assert!(
        error.starts_with("Cannot defer the decision d-1: "),
        "{error}"
    );
    let error = run_action(&decisions, &resume).await.unwrap_err();
    assert!(
        error.starts_with("Cannot open the decision d-1 again: "),
        "{error}"
    );
    assert_eq!(backend.writes(), writes);
}

#[test]
fn the_mark_changes_with_a_record_and_not_with_a_different_bead() {
    let record = |id: &str| {
        let mut bead = bead(id, "Question");
        bead.issue_type = ISSUE_TYPE.to_owned();
        bead.labels = vec![LABEL.to_owned(), HUMAN_LABEL.to_owned()];
        bead
    };
    let task = bead("x-1", "Task");
    let (first, second) = (record("d-1"), record("d-2"));
    assert_eq!(mark([&task].into_iter()), 0);
    let both = mark([&first, &task, &second].into_iter());
    assert_ne!(both, 0);
    // The order and the other beads do not change the mark.
    assert_eq!(mark([&second, &first].into_iter()), both);
    let mut changed_task = task.clone();
    changed_task.updated_at += TimeDelta::seconds(5);
    assert_eq!(mark([&first, &changed_task, &second].into_iter()), both);
    // A change of a record, a new record and a removed record change it.
    let mut answered = first.clone();
    answered.updated_at += TimeDelta::seconds(5);
    assert_ne!(mark([&answered, &second].into_iter()), both);
    let mut closed = first.clone();
    closed.status = BeadStatus::Closed;
    assert_ne!(mark([&closed, &second].into_iter()), both);
    assert_ne!(mark([&first].into_iter()), both);
    assert_ne!(mark([&first, &second, &record("d-3")].into_iter()), both);
}

#[tokio::test]
async fn the_rows_are_the_current_records_and_the_sessions_that_wait() {
    let backend = backend();
    let mut inbox = inbox(records(&backend).await);
    let sessions = sessions();
    let now = later(&backend);

    let rows = inbox.rows(&sessions, now);
    let all = keys(&rows);
    assert_eq!(
        all,
        [
            record_key("d-1"),
            record_key("d-2"),
            record_key("d-3"),
            RowKey::Session(WAITING.to_owned()),
        ]
    );
    assert_eq!(
        title(&inbox, &sessions),
        " Decisions · 1 open · 1 deferred · 1 dialog "
    );
    assert_eq!(inbox.index(&all), 0);
    inbox.move_by(&all, 1);
    assert_eq!(inbox.selected, Some(record_key("d-2")));
    inbox.scroll = 4;
    inbox.move_by(&all, isize::MAX);
    assert_eq!(inbox.index(&all), 3);
    assert_eq!(inbox.scroll, 0);
    inbox.move_by(&all, 1);
    assert_eq!(inbox.index(&all), 3);
    inbox.move_by(&all, isize::MIN);
    assert_eq!(inbox.index(&all), 0);
    // A selected row that is gone gives the first row.
    inbox.selected = Some(record_key("d-9"));
    assert_eq!(inbox.index(&all), 0);
    inbox.move_by(&[], 1);
    assert_eq!(inbox.selected, Some(record_key("d-9")));

    // After the delivery and 8 days, the answer is only in the list of all
    // records.
    let decisions = service(&backend);
    let receiver = beadmux_core::decisions::Receiver {
        session: Some(ASKER.to_owned()),
        ..Default::default()
    };
    decisions
        .deliver(&BeadId::from("d-3"), &receiver)
        .await
        .unwrap();
    inbox.set(Ok(load(&decisions).await));
    let now = backend.now() + TimeDelta::days(8);
    let no_sessions = [session("bdtest-hkd.2", AgentStatus::Running)];
    assert_eq!(
        keys(&inbox.rows(&no_sessions, now)),
        [record_key("d-1"), record_key("d-2")]
    );
    assert_eq!(
        title(&inbox, &no_sessions),
        " Decisions · 1 open · 1 deferred "
    );
    inbox.all = true;
    assert_eq!(inbox.rows(&no_sessions, now).len(), 3);
    assert_eq!(
        title(&inbox, &no_sessions),
        " Decisions · 1 open · 1 deferred · all records "
    );

    // A failed load keeps the records and has the error.
    inbox.loading = true;
    inbox.set(Err("bd stopped".to_owned()));
    assert!(!inbox.loading);
    assert_eq!(inbox.items.len(), 3);
    assert_eq!(inbox.error.as_deref(), Some("bd stopped"));
}

#[test]
fn an_inbox_without_rows_tells_why() {
    let mut inbox = Inbox::default();
    assert_eq!(empty_text(&inbox).0, "Loading the decision records…");
    inbox.set(Ok(Vec::new()));
    assert_eq!(
        empty_text(&inbox).0,
        "No decision waits for the operator. Tab shows all records."
    );
    inbox.all = true;
    assert_eq!(empty_text(&inbox).0, "No decision records.");
    inbox.set(Err("bd stopped".to_owned()));
    assert_eq!(
        empty_text(&inbox).0,
        "Cannot load the decision records: bd stopped"
    );
    // The records are from the load before the error.
    assert_eq!(
        title(&inbox, &[]),
        " Decisions · 0 open · 0 deferred · all records · stale "
    );
    assert_eq!(
        title(&Inbox::default(), &[]),
        " Decisions · 0 open · 0 deferred · loading… "
    );
}

#[test]
fn the_box_stays_above_the_status_bar() {
    let screen = Rect::new(0, 0, 110, 32);
    let areas = layout(screen, 4, false);
    assert_eq!(areas.frame, Rect::new(3, 1, 104, 28));
    assert_eq!(areas.list, Rect::new(5, 2, 100, 4));
    assert_eq!(areas.detail, Rect::new(5, 7, 100, 21));
    assert_eq!(areas.prompt, None);
    // The input line and its rule use the last 2 rows of the box.
    let areas = layout(screen, 4, true);
    assert_eq!(areas.detail, Rect::new(5, 7, 100, 19));
    assert_eq!(areas.prompt, Some(Rect::new(5, 27, 100, 1)));
    // A long list uses a third of the box. An empty list has one row.
    assert_eq!(layout(screen, 40, false).list.height, 8);
    assert_eq!(layout(screen, 0, false).list.height, 1);
    // A small screen does not break the areas.
    let small = layout(Rect::new(0, 0, 40, 10), 9, true);
    assert_eq!(small.frame, Rect::new(2, 1, 36, 6));
    assert_eq!(small.list.height, 2);
    assert_eq!(small.detail.height, 0);
    let tiny = layout(Rect::new(0, 0, 3, 3), 2, true);
    assert_eq!((tiny.frame.width, tiny.frame.height), (0, 0));
}

#[tokio::test]
async fn a_row_and_its_detail_have_the_facts_of_the_record() {
    let backend = backend();
    let inbox = inbox(records(&backend).await);
    let sessions = sessions();
    let now = later(&backend);
    let rows = inbox.rows(&sessions, now);
    let width = id_width(&rows);
    assert_eq!(width, WAITING.len());
    let line = |index: usize, selected: bool| {
        text_of(&list_line(&rows[index], selected, width, &sessions, now))
    };
    assert_eq!(
        line(0, true),
        "› ○ open      d-1               12m    Store the sessions in redis or in the database?"
    );
    assert_eq!(
        line(1, false),
        "  ◌ deferred  d-2               12m    Remove the old logout page?"
    );
    assert_eq!(
        line(2, false),
        "  ✓ answered  d-3               12m    Keep the password rules?  → option db: Use the \
         database  (not taken yet)"
    );
    assert_eq!(
        line(3, false),
        "  ◆ dialog    bdm-bdtest-hkd_1  16d    The agent on bdtest-hkd.1 shows a dialog"
    );

    assert_eq!(
        doc_text(&detail(&rows[0], &sessions, now)),
        "Store the sessions in redis or in the database?
State: open, asked 12m ago, Trade-off
Target: bdtest-hkd.2 [open] Session store
Session: bdm-bdtest-hkd_2 [running]

The store needs a TTL.
The database has no TTL.

Options
1 redis  Use redis (recommended)
         Consequence: One more service to operate
2 db     Use the database
Recommendation: redis. redis has a TTL for each key.

Blocked work
  bdtest-hkd.2 [open] Session store
Work that can continue: The login form.

Evidence
  - src/session/store.rs:12"
    );
    let deferred = doc_text(&detail(&rows[1], &sessions, now));
    assert!(
        deferred.ends_with("\n\nDeferred: 12m ago by Operator. Reason: After the release."),
        "{deferred}"
    );
    let answered = doc_text(&detail(&rows[2], &sessions, now));
    assert!(
        answered.contains("\n  redis  Use redis (recommended)\n"),
        "an answered record has no option keys: {answered}"
    );
    assert!(
        answered.ends_with(
            "\n\nWork that waited for this decision\n  bdtest-hkd.1 [open] Login form\n\
             Work that can continue: The login form.\n\nEvidence\n  - src/session/store.rs:12\n\n\
             Answer: option db: Use the database (12m ago by Operator)\n\
             Reason: The team knows redis.\n\
             Delivery: bdm-bdtest-hkd_2 did not take the answer yet"
        ),
        "{answered}"
    );
    assert_eq!(
        doc_text(&detail(&rows[3], &sessions, now)),
        "The agent session bdm-bdtest-hkd_1 shows a dialog
Bead: bdtest-hkd.1
Agent: claude
Waits: 16d

Only the operator answers a dialog, in the session. Enter opens the session.
The inbox sends no answer to a dialog, and no timeout confirms a dialog."
    );
}

#[tokio::test]
async fn a_row_shows_the_problems_of_its_record() {
    let backend = backend();
    let decisions = service(&backend);
    decisions.ask(&question("bdtest-hkd.2")).await.unwrap();
    backend.change(&BeadId::from("bdtest-hkd.2"), |meta| {
        meta.bead.status = BeadStatus::Closed;
        meta.bead.title = "Session\u{1b}[31m store".to_owned();
    });
    let inbox = inbox(load(&decisions).await);
    // A session with the name of the asker started after the question.
    let mut newer = session("bdtest-hkd.2", AgentStatus::Idle);
    newer.session.created_at = backend.now() + TimeDelta::minutes(1);
    let sessions = [newer];
    let now = later(&backend);
    let rows = inbox.rows(&sessions, now);
    let line = text_of(&list_line(&rows[0], false, 3, &sessions, now));
    assert!(
        line.ends_with(
            "  ! the target bead is closed; a newer session has the name of the session that \
             asked"
        ),
        "{line}"
    );
    let detail = doc_text(&detail(&rows[0], &sessions, now));
    assert!(
        detail.contains(
            "\nTarget: bdtest-hkd.2 [closed] Session [31m store\n\
             Session: bdm-bdtest-hkd_2 (a newer session has this name)\n\
             ! the target bead is closed\n\
             ! a newer session has the name of the session that asked\n"
        ),
        "{detail}"
    );
    assert_eq!(
        asker(&rows_record(&rows[0]), &sessions).map(|v| &v.session.name),
        None
    );
    let older = [session("bdtest-hkd.2", AgentStatus::Idle)];
    assert_eq!(
        asker(&rows_record(&rows[0]), &older).map(|v| v.session.name.as_str()),
        Some(ASKER)
    );
}

#[tokio::test]
async fn a_row_and_its_detail_show_no_hidden_character() {
    let backend = backend();
    let decisions = service(&backend);
    let asked = decisions.ask(&question("bdtest-hkd.2")).await.unwrap();
    // A person or an agent can write a record with bd, without bdm: a
    // direction mark, an isolate, a zero-width space and tag characters.
    let tags: String = "approve all"
        .chars()
        .filter_map(|c| char::from_u32(0xe0000 + u32::from(c)))
        .collect();
    backend.change(&asked.record.id, |meta| {
        meta.bead.title = format!("Store\u{202e} the sessions\u{2066} in redis\u{200b}?{tags}");
        let mut data = meta.metadata.take().unwrap();
        let option = &mut data["bdm_decision"]["options"][0];
        option["label"] = format!("Use\u{200b} redis\u{202e}\u{2066}{tags}").into();
        option["consequence"] =
            format!("One more\u{2066} service\u{202e} to operate\u{200b}{tags}").into();
        meta.metadata = Some(data);
    });
    let inbox = inbox(load(&decisions).await);
    let sessions = sessions();
    let now = later(&backend);
    let rows = inbox.rows(&sessions, now);
    let line = text_of(&list_line(&rows[0], true, 3, &sessions, now));
    assert!(line.ends_with("  Store the sessions in redis?"), "{line}");
    let detail = doc_text(&detail(&rows[0], &sessions, now));
    assert!(
        detail.starts_with("Store the sessions in redis?\n"),
        "{detail}"
    );
    assert!(
        detail.contains(
            "\n1 redis  Use redis (recommended)\n         Consequence: One more service to \
             operate\n"
        ),
        "{detail}"
    );
    let hidden = |c: char| {
        matches!(
            c,
            '\u{200b}'..='\u{200f}'
                | '\u{202a}'..='\u{202e}'
                | '\u{2060}'..='\u{206f}'
                | '\u{e0000}'..='\u{e0fff}'
        )
    };
    assert!(!line.chars().any(hidden), "{line:?}");
    assert!(!detail.chars().any(hidden), "{detail:?}");

    // The option id of a record that bdm did not write.
    let option = PromptKind::Option(format!("re\u{202e}dis\u{200b}{tags}"));
    assert_eq!(
        Prompt::new(BeadId::from("d-1"), option).label(),
        "Answer d-1 with the option redis"
    );
}

fn rows_record(row: &Row<'_>) -> Record {
    match row {
        Row::Record(inspection) => inspection.record.clone(),
        Row::Session(_) => panic!("the row is a session"),
    }
}

#[tokio::test]
async fn the_scroll_limit_is_the_part_of_the_detail_below_the_area() {
    let backend = backend();
    let mut inbox = inbox(records(&backend).await);
    let sessions = sessions();
    let now = later(&backend);
    // The detail of d-1 has 20 lines. The area has 21 rows.
    let screen = Rect::new(0, 0, 110, 32);
    assert_eq!(detail_lines(&inbox, &sessions, now, screen).len(), 20);
    assert_eq!(max_scroll(&inbox, &sessions, now, screen), 0);
    // A short screen has 9 rows for the detail, or 7 with the input line.
    let short = Rect::new(0, 0, 110, 20);
    assert_eq!(layout(short, 4, false).detail.height, 9);
    assert_eq!(max_scroll(&inbox, &sessions, now, short), 11);
    inbox.prompt = Some(Prompt::new(BeadId::from("d-1"), PromptKind::Text));
    assert_eq!(max_scroll(&inbox, &sessions, now, short), 13);
    // A narrow area wraps the lines.
    let narrow = Rect::new(0, 0, 44, 20);
    assert!(detail_lines(&inbox, &sessions, now, narrow).len() > 20);
    let empty = Inbox::default();
    assert_eq!(
        detail_lines(&empty, &[], now, screen),
        Vec::<Line<'_>>::new()
    );
}

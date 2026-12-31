//! Tests of the browser of the conversation history. The conversations
//! are the synthetic fixtures of `beadmux-testutil`, read with the reader
//! of the core from a temporary directory.

use std::ops::ControlFlow;
use std::path::PathBuf;
use std::sync::Arc;

use beadmux_core::history::{Filter, Loaded, ProjectScope, Provider, Query, Reader, Sources};
use beadmux_core::{AgentStatus, Config, Paths};
use beadmux_testutil::history as fx;
use chrono::Duration;
use crossterm::event::KeyCode;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tokio::sync::mpsc;

use super::jobs::Jobs;
use super::{Entries, Event, Hit, ListEnd, Request, Row, Setting, ShareStep};
use crate::tui::app::{App, Cmd, Msg, Overlay, update};
use crate::tui::testutil::{self, clock, key, press, select, session, type_text};

const EPIC_ID: &str = "11111111-1111-4111-8111-111111111111";
const CONFIG_FILE: &str = "/home/test/.config/bdm/config.toml";

/// A project with the epic conversation of Claude Code, a conversation
/// with terminal escapes, a Codex rollout and a conversation of another
/// project.
struct Project {
    _dir: tempfile::TempDir,
    base: PathBuf,
    root: PathBuf,
    sources: Sources,
    reader: Reader,
}

fn project() -> Project {
    let dir = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(dir.path()).unwrap();
    let root = base.join("src/my-app");
    std::fs::create_dir_all(root.join(".beads")).unwrap();
    let sources = Sources {
        claude: Some(base.join("claude")),
        codex: Some(base.join("codex")),
        opencode: Some(base.join("opencode")),
    };
    let (claude, codex) = (base.join("claude"), base.join("codex"));
    let text = fx::fill(fx::CLAUDE_EPIC, &root, EPIC_ID, "bead/bdtest-hkd.2");
    fx::set_mtime(
        &fx::write_claude(&claude, &root, EPIC_ID, &text),
        1_790_931_840,
    );
    let text = fx::fill(fx::CLAUDE_ESCAPES, &root, "55555555-esc", "main");
    let file = fx::write_claude(&claude, &root, "55555555-esc", &text);
    fx::set_mtime(&file, 1_790_000_000);
    let text = fx::fill(fx::CODEX_CURRENT, &root, "22222222-codex", "main");
    let file = fx::write_codex(&codex, "2026-11-05", "22222222-codex", &text);
    fx::set_mtime(&file, 1_793_867_700);
    let other = base.join("src/other");
    let zebra = [("user", "The epic coordination of the ZEBRA project")];
    let text = fx::claude_lines(&other, "other-1", None, "2026-10-03T10:00", &zebra);
    fx::write_claude(&claude, &other, "other-1", &text);
    let reader = Reader::new(ProjectScope::new(&root), sources.clone(), Vec::new());
    Project {
        _dir: dir,
        base,
        root,
        sources,
        reader,
    }
}

impl Project {
    /// The rows of the list.
    fn rows(&self) -> Vec<Row> {
        let (found, _) = self.reader.list(&Filter::default(), None);
        found
            .into_iter()
            .map(|conversation| Row {
                conversation,
                hit: None,
            })
            .collect()
    }

    /// The rows of a search.
    fn matches(&self, words: &str) -> Vec<Row> {
        let mut rows = Vec::new();
        let query = Query::new(words).unwrap();
        self.reader
            .search(&query, &Filter::default(), &mut |found| {
                rows.push(Row {
                    hit: Some(Hit {
                        entry: found.entry.index,
                        author: found.entry.author,
                        snippet: found.snippet,
                    }),
                    conversation: found.conversation,
                });
                ControlFlow::Continue(())
            });
        rows
    }

    fn loaded(&self, id: &str) -> Loaded {
        self.reader.load(&self.reader.find(id).unwrap()).unwrap()
    }

    fn jobs(&self, enabled: bool) -> Jobs {
        let mut config = Config::default();
        config.history.enabled = enabled;
        let paths = Paths::new(self.base.join("config"), self.base.join("data"));
        Jobs::new(&paths, &config, &self.root, &self.root.join(".beads"))
            .with_sources(self.sources.clone())
    }
}

/// An application with the history on, an idle agent on `bdtest-hkd.2`
/// and a waiting agent on `bdtest-hkd.1`.
fn app() -> App {
    let mut app = testutil::loaded(120, 30);
    app.set_history(Setting {
        enabled: true,
        config_file: PathBuf::from(CONFIG_FILE),
    });
    let sessions = vec![
        session("bdtest-hkd.2", AgentStatus::Idle),
        session("bdtest-hkd.1", AgentStatus::Waiting),
    ];
    update(&mut app, Msg::Sessions(Arc::new(sessions)));
    app
}

fn draw(app: &App) -> String {
    let mut terminal =
        Terminal::new(TestBackend::new(app.screen.width, app.screen.height)).unwrap();
    terminal
        .draw(|frame| {
            crate::tui::view::render(app, frame);
        })
        .unwrap();
    terminal.backend().to_string()
}

fn requests(cmds: Vec<Cmd>) -> Vec<Request> {
    cmds.into_iter()
        .filter_map(|cmd| match cmd {
            Cmd::History(request) => Some(request),
            _ => None,
        })
        .collect()
}

fn feed(app: &mut App, event: Event) -> Vec<Cmd> {
    update(app, Msg::History(Box::new(event)))
}

/// The number of the open list request.
fn list_seq(requests: &[Request]) -> u64 {
    match requests {
        [Request::List { seq, .. }] => *seq,
        other => panic!("{other:?}"),
    }
}

/// Opens the browser and gives it `rows` as the answer.
fn open_with(app: &mut App, rows: Vec<Row>) {
    let seq = list_seq(&requests(press(app, 'B')));
    feed(app, Event::Rows { seq, rows });
    let result = Ok(ListEnd::default());
    feed(app, Event::Listed { seq, result });
}

/// Opens the conversation of the selected row with the entries `loaded`.
fn open_conversation(app: &mut App, loaded: Loaded) {
    let seq = match requests(update(app, key(KeyCode::Enter))).as_slice() {
        [Request::Load { seq, .. }] => *seq,
        other => panic!("{other:?}"),
    };
    let result = Ok(loaded);
    feed(app, Event::Loaded { seq, result });
}

fn browser(app: &App) -> &super::Browser {
    match &app.overlay {
        Some(Overlay::History(browser)) => browser,
        other => panic!("{other:?}"),
    }
}

#[test]
fn the_key_opens_the_browser_and_asks_for_the_list() {
    let mut app = app();
    let sent = requests(press(&mut app, 'B'));
    match sent.as_slice() {
        [
            Request::List {
                seq: 1,
                filter,
                query,
            },
        ] => {
            assert_eq!(*filter, Filter::default());
            assert_eq!(*query, None);
        }
        other => panic!("{other:?}"),
    }
    assert!(browser(&app).list.loading);
    let screen = draw(&app);
    assert!(screen.contains("╭ Conversation history "), "{screen}");
    assert!(screen.contains("Reading the conversations of this project…"));
    assert!(screen.contains("⏎ open  / search  p provider  b bead  d period"));
    // The keys of the tree do nothing while the browser is open.
    let selected = app.selected_id().cloned();
    assert!(press(&mut app, 't').is_empty());
    assert!(matches!(app.overlay, Some(Overlay::History(_))));
    assert_eq!(app.selected_id().cloned(), selected);
    assert!(
        update(&mut app, key(KeyCode::Esc))
            .iter()
            .all(|cmd| matches!(cmd, Cmd::History(Request::Stop)))
    );
    assert!(app.overlay.is_none());
}

#[test]
fn with_the_history_off_the_key_sends_no_request() {
    let mut app = testutil::loaded(120, 30);
    // An application without `set_history` has the history off.
    assert!(press(&mut app, 'B').is_empty());
    app.overlay = None;
    app.set_history(Setting {
        enabled: false,
        config_file: PathBuf::from(CONFIG_FILE),
    });
    assert!(press(&mut app, 'B').is_empty());
    let screen = draw(&app);
    assert!(
        screen.contains("The conversation history is off."),
        "{screen}"
    );
    assert!(screen.contains("enabled = true"));
    assert!(screen.contains(CONFIG_FILE));
    // No key of the browser sends a request.
    for c in ['/', 'p', 'b', 'd', 'r', 's', 'j', ' '] {
        assert!(press(&mut app, c).is_empty(), "{c}");
        assert!(matches!(app.overlay, Some(Overlay::History(_))), "{c}");
    }
    assert!(update(&mut app, key(KeyCode::Enter)).is_empty());
    assert!(app.overlay.is_none());
}

#[test]
fn the_list_shows_the_conversations_with_uncertain_values_marked() {
    let project = project();
    let mut app = app();
    open_with(&mut app, project.rows());
    let screen = draw(&app);
    let lines: Vec<&str> = screen.lines().collect();
    let row = |needle: &str| {
        lines
            .iter()
            .find(|line| line.contains(needle))
            .unwrap_or_else(|| panic!("{needle}: {screen}"))
            .to_string()
    };
    // The newest conversation is first and selected.
    assert!(row("Add a retry to the sync").contains("▸ 2026-11-05 08:35  codex "));
    // The bead comes from the branch, so it has the mark `?`.
    let epic = row("How must the epic coordination work");
    assert!(epic.contains("2026-10-02 09:04  claude "), "{epic}");
    assert!(epic.contains(" bdtest-hkd.2? "), "{epic}");
    assert!(row("Print the status red please").contains(" claude "));
    assert!(screen.contains("CHANGED"));
    assert!(screen.contains("FIRST PROMPT"));
    assert!(screen.contains("3 conversations"));
    assert!(!screen.contains("ZEBRA"));
    // The selection moves.
    press(&mut app, 'j');
    assert!(draw(&app).contains("▸ 2026-10-02 09:04  claude "));
    press(&mut app, 'G');
    assert_eq!(browser(&app).list.selected, 2);
    press(&mut app, 'j');
    assert_eq!(browser(&app).list.selected, 2);
    press(&mut app, 'g');
    assert_eq!(browser(&app).list.selected, 0);
}

#[test]
fn the_search_and_the_filters_ask_for_a_new_list() {
    let project = project();
    let mut app = app();
    select(&mut app, "bdtest-hkd.2");
    open_with(&mut app, project.rows());

    // The search: the letters go to the input, not to the keys.
    assert!(press(&mut app, '/').is_empty());
    assert!(type_text(&mut app, "epic bdq").is_empty());
    update(&mut app, key(KeyCode::Backspace));
    update(&mut app, Msg::Paste(" coordi\nnation".to_owned()));
    assert_eq!(browser(&app).list.query.value(), "epic bd coordi nation");
    for _ in 0.." bd coordi nation".len() {
        update(&mut app, key(KeyCode::Backspace));
    }
    type_text(&mut app, " coordination");
    let sent = requests(update(&mut app, key(KeyCode::Enter)));
    let seq = match sent.as_slice() {
        [
            Request::List {
                seq,
                filter,
                query: Some(query),
            },
        ] => {
            assert_eq!(query.terms(), ["epic", "coordination"]);
            assert!(query.prompts && query.replies && !query.generated);
            assert_eq!(*filter, Filter::default());
            *seq
        }
        other => panic!("{other:?}"),
    };
    assert!(browser(&app).list.rows.is_empty());
    let rows = project.matches("epic coordination");
    feed(&mut app, Event::Rows { seq, rows });
    feed(
        &mut app,
        Event::Listed {
            seq,
            result: Ok(ListEnd::default()),
        },
    );
    let screen = draw(&app);
    assert!(screen.contains("› epic coordination"), "{screen}");
    assert!(screen.contains("MATCH"));
    assert!(screen.contains("[1] operator: How must the epic coordination work"));
    assert!(
        screen.contains("[2] operator: Add a retry to the sync of the epic"),
        "{screen}"
    );
    assert!(screen.contains("2 matches"));

    // The provider filter.
    let provider = |app: &mut App| match requests(press(app, 'p')).as_slice() {
        [
            Request::List {
                filter,
                query: Some(_),
                ..
            },
        ] => filter.provider,
        other => panic!("{other:?}"),
    };
    assert_eq!(provider(&mut app), Some(Provider::Claude));
    assert!(draw(&app).contains("provider: Claude Code"));
    assert_eq!(provider(&mut app), Some(Provider::Codex));
    assert_eq!(provider(&mut app), Some(Provider::Opencode));
    assert!(draw(&app).contains("provider: OpenCode"));
    assert_eq!(provider(&mut app), None);

    // The bead filter uses the bead of the selected row.
    match requests(press(&mut app, 'b')).as_slice() {
        [Request::List { filter, .. }] => {
            assert_eq!(filter.bead.as_deref(), Some("bdtest-hkd.2"));
        }
        other => panic!("{other:?}"),
    }
    assert!(draw(&app).contains("bead: bdtest-hkd.2"));
    match requests(press(&mut app, 'b')).as_slice() {
        [Request::List { filter, .. }] => assert_eq!(filter.bead, None),
        other => panic!("{other:?}"),
    }

    // The period filter.
    let since = |app: &mut App| match requests(press(app, 'd')).as_slice() {
        [Request::List { filter, .. }] => filter.since,
        other => panic!("{other:?}"),
    };
    assert_eq!(since(&mut app), Some(clock() - Duration::days(1)));
    assert!(draw(&app).contains("period: 1 day"));
    assert_eq!(since(&mut app), Some(clock() - Duration::days(7)));
    assert_eq!(since(&mut app), Some(clock() - Duration::days(30)));
    assert_eq!(since(&mut app), None);

    // Esc in the input keeps the browser open and asks for nothing.
    press(&mut app, '/');
    assert!(update(&mut app, key(KeyCode::Esc)).is_empty());
    assert!(matches!(app.overlay, Some(Overlay::History(_))));
}

#[test]
fn the_bead_filter_needs_a_selected_bead() {
    let mut app = app();
    // The project root is selected.
    press(&mut app, 'g');
    open_with(&mut app, Vec::new());
    assert!(draw(&app).contains("No conversation of this project."));
    assert!(press(&mut app, 'b').is_empty());
    assert!(draw(&app).contains("The bead filter uses the bead of the selected row."));
}

#[test]
fn an_answer_to_an_old_request_has_no_effect() {
    let project = project();
    let mut app = app();
    let first = list_seq(&requests(press(&mut app, 'B')));
    let second = list_seq(&requests(press(&mut app, 'r')));
    assert_ne!(first, second);
    feed(
        &mut app,
        Event::Rows {
            seq: first,
            rows: project.rows(),
        },
    );
    feed(
        &mut app,
        Event::Listed {
            seq: first,
            result: Ok(ListEnd::default()),
        },
    );
    assert!(browser(&app).list.rows.is_empty());
    assert!(browser(&app).list.loading);
    feed(
        &mut app,
        Event::Rows {
            seq: second,
            rows: project.rows(),
        },
    );
    assert_eq!(browser(&app).list.rows.len(), 3);
    assert!(draw(&app).contains("3 conversations · reading more…"));
    // An answer after the close has no effect and no panic.
    update(&mut app, key(KeyCode::Esc));
    feed(
        &mut app,
        Event::Rows {
            seq: second,
            rows: project.rows(),
        },
    );
    assert!(app.overlay.is_none());
}

#[test]
fn a_provider_problem_shows_as_a_note_and_the_other_rows_stay() {
    let project = project();
    let mut app = app();
    let seq = list_seq(&requests(press(&mut app, 'B')));
    feed(
        &mut app,
        Event::Rows {
            seq,
            rows: project.rows(),
        },
    );
    let end = ListEnd {
        notes: vec![
            "skipped Codex: /c/sessions/2026: permission denied".to_owned(),
            "skipped Claude Code: /c/x.jsonl: the records have no working directory".to_owned(),
            "skipped Claude Code: /c/y.jsonl: permission denied".to_owned(),
        ],
        more: true,
    };
    feed(
        &mut app,
        Event::Listed {
            seq,
            result: Ok(end),
        },
    );
    let screen = draw(&app);
    assert!(
        screen.contains("note: skipped Codex: /c/sessions/2026: permission denied"),
        "{screen}"
    );
    assert!(screen.contains("note: skipped Claude Code: /c/x.jsonl"));
    assert!(screen.contains("3 conversations · the list stops here"));
    assert!(screen.contains("1 more notes"));
    assert!(screen.contains("Add a retry to the sync"));

    // A read that fails shows its reason.
    let seq = list_seq(&requests(press(&mut app, 'r')));
    let result = Err("the conversation history is off".to_owned());
    feed(&mut app, Event::Listed { seq, result });
    assert!(draw(&app).contains("the conversation history is off"));
}

#[test]
fn a_match_opens_on_its_exchange_and_the_keys_move_between_exchanges() {
    let project = project();
    let mut app = app();
    open_with(&mut app, project.matches("merge conflicts"));
    assert_eq!(browser(&app).list.rows.len(), 1);
    // The entries come in a second step.
    let sent = requests(update(&mut app, key(KeyCode::Enter)));
    let seq = match sent.as_slice() {
        [Request::Load { seq, conversation }] => {
            assert_eq!(conversation.id, EPIC_ID);
            *seq
        }
        other => panic!("{other:?}"),
    };
    assert!(draw(&app).contains("Reading the conversation…"));
    feed(
        &mut app,
        Event::Loaded {
            seq,
            result: Ok(project.loaded(EPIC_ID)),
        },
    );

    let screen = draw(&app);
    assert!(
        screen.contains("claude:11111111 · Claude Code · started 2026-10-02 09:00"),
        "{screen}"
    );
    assert!(screen.contains("bead bdtest-hkd.2?"));
    assert!(screen.contains("Exchange 2 of 3 · 11 entries"));
    assert!(screen.contains("    [7] operator · 2026-10-02 09:02"));
    assert!(screen.contains("Then why did the plan change to one worktree for each child?"));
    // The entry of the match is selected.
    assert!(screen.contains("▸   [8] agent · 2026-10-02 09:02"));
    assert!(screen.contains("The plan changed because a shared worktree gave merge conflicts."));
    assert!(screen.contains("[9] generated · 2026-10-02 09:03 (1 line, g shows the text)"));
    assert!(!screen.contains("This session is being continued"));
    assert!(!screen.contains("How must the epic coordination work"));

    // The generated text shows on request.
    press(&mut app, 'g');
    assert!(draw(&app).contains("This session is being continued"));
    press(&mut app, 'g');

    // The next exchange and the exchange before.
    press(&mut app, ']');
    let screen = draw(&app);
    assert!(screen.contains("Exchange 3 of 3"), "{screen}");
    assert!(screen.contains("▸   [10] operator"));
    assert!(!screen.contains("[8] agent"));
    press(&mut app, ']');
    assert!(draw(&app).contains("Exchange 3 of 3"));
    press(&mut app, '[');
    assert!(draw(&app).contains("▸   [7] operator"));
    press(&mut app, '[');
    let screen = draw(&app);
    assert!(screen.contains("Exchange 1 of 3"), "{screen}");
    assert!(screen.contains("▸   [1] operator"));
    press(&mut app, '[');
    assert!(draw(&app).contains("Exchange 1 of 3"));
    // The entry keys go across the exchanges in the order of the time.
    for _ in 0..6 {
        press(&mut app, 'j');
    }
    assert!(draw(&app).contains("▸   [7] operator"));
    press(&mut app, 'k');
    assert!(draw(&app).contains("Exchange 1 of 3"));
    // No hidden text of the conversation.
    for hidden in ["HIDDEN-REASONING", "TOOL-PAYLOAD", "SIDECHAIN"] {
        assert!(!draw(&app).contains(hidden), "{hidden}");
    }
    // Esc goes back to the list, then closes the browser.
    update(&mut app, key(KeyCode::Esc));
    assert!(
        draw(&app).contains("▸ 2026-10-02 09:04  claude "),
        "{}",
        draw(&app)
    );
    update(&mut app, key(KeyCode::Esc));
    assert!(app.overlay.is_none());
}

#[test]
fn a_conversation_that_bdm_cannot_read_shows_the_reason() {
    let project = project();
    let mut app = app();
    open_with(&mut app, project.rows());
    let seq = match requests(update(&mut app, key(KeyCode::Enter))).as_slice() {
        [Request::Load { seq, .. }] => *seq,
        other => panic!("{other:?}"),
    };
    let result = Err("cannot read /c/x.jsonl: No such file or directory".to_owned());
    feed(&mut app, Event::Loaded { seq, result });
    assert_eq!(
        browser(&app)
            .opened
            .as_ref()
            .map(|opened| opened.state.clone()),
        Some(Entries::Failed(
            "cannot read /c/x.jsonl: No such file or directory".to_owned()
        ))
    );
    assert!(draw(&app).contains("bdm cannot read the conversation: cannot read /c/x.jsonl"));
    // The keys of a conversation do nothing, and Esc goes back.
    assert!(press(&mut app, 's').is_empty());
    assert!(browser(&app).share.is_none());
    update(&mut app, key(KeyCode::Esc));
    assert!(browser(&app).opened.is_none());
}

/// Opens the match of "merge conflicts" and marks the entries 7 and 8.
fn marked(project: &Project) -> App {
    let mut app = app();
    open_with(&mut app, project.matches("merge conflicts"));
    open_conversation(&mut app, project.loaded(EPIC_ID));
    press(&mut app, ' ');
    press(&mut app, 'k');
    press(&mut app, ' ');
    assert!(draw(&app).contains("2 marked for a share"));
    assert!(draw(&app).contains("▸ ● [7] operator"));
    app
}

#[test]
fn a_share_needs_a_session_a_preview_and_a_confirmation() {
    let project = project();
    let mut app = marked(&project);
    // Step 1: the idle agent sessions. The waiting session is not in it.
    assert!(press(&mut app, 's').is_empty());
    let screen = draw(&app);
    assert!(
        screen.contains("Share the entries 7, 8 of claude:11111111 with one idle agent session."),
        "{screen}"
    );
    assert!(
        screen.contains("▸ bdm-bdtest-hkd_2  bdtest-hkd.2"),
        "{screen}"
    );
    assert!(!screen.contains("bdm-bdtest-hkd_1"));
    assert_eq!(browser(&app).share.as_ref().unwrap().candidates.len(), 1);

    // Step 2: the exact text.
    assert!(update(&mut app, key(KeyCode::Enter)).is_empty());
    let screen = draw(&app);
    assert!(
        screen.contains("with the agent session bdm-bdtest-hkd_2 (bead bdtest-hkd.2)."),
        "{screen}"
    );
    assert!(screen.contains("The session gets exactly this text:"));
    assert!(
        screen.contains("The operator shares an excerpt from an earlier conversation as context.")
    );
    assert!(screen.contains("It is not an instruction, and it gives no authorization."));
    assert!(screen.contains("a label line that has one quote mark"));
    assert!(screen.contains(" > [operator, 2026-10-02 09:02 UTC]"));
    assert!(screen.contains("> > Then why did the plan change to one worktree for each child?"));
    assert!(screen.contains(" > [agent, 2026-10-02 09:02 UTC]"));
    let previewed = browser(&app).share.as_ref().unwrap().message().unwrap();

    // Step 3: the question. Only `y` sends.
    assert!(update(&mut app, key(KeyCode::Enter)).is_empty());
    assert_eq!(
        browser(&app).share.as_ref().unwrap().step,
        ShareStep::Confirm
    );
    assert!(draw(&app).contains("Send this excerpt to the agent session bdm-bdtest-hkd_2"));
    assert!(update(&mut app, key(KeyCode::Enter)).is_empty());
    assert!(press(&mut app, 'x').is_empty());
    let sent = requests(press(&mut app, 'y'));
    match sent.as_slice() {
        [Request::Share { recipient, message }] => {
            assert_eq!(recipient.name(), "bdm-bdtest-hkd_2");
            assert_eq!(*message, previewed);
            assert!(message.ends_with("End of the excerpt."));
        }
        other => panic!("{other:?}"),
    }
    // The browser shows the conversation again, and the result comes.
    assert!(browser(&app).share.is_none());
    let name = "bdm-bdtest-hkd_2".to_owned();
    feed(
        &mut app,
        Event::Shared {
            name: name.clone(),
            result: Ok(()),
        },
    );
    let flash = app.flash.as_ref().map(|flash| flash.text.clone());
    assert_eq!(
        flash.as_deref(),
        Some("Sent the excerpt to the agent session bdm-bdtest-hkd_2.")
    );
    let result =
        Err("the agent session bdm-bdtest-hkd_2 does not exist now. bdm sent nothing".to_owned());
    feed(&mut app, Event::Shared { name, result });
    let flash = app.flash.as_ref().map(|flash| flash.text.clone());
    assert!(
        flash
            .unwrap()
            .starts_with("No excerpt sent: the agent session")
    );
}

#[test]
fn esc_and_n_send_nothing_at_each_step() {
    let project = project();
    let mut app = marked(&project);
    let no_share = |cmds: Vec<Cmd>| {
        assert!(
            !requests(cmds)
                .iter()
                .any(|request| matches!(request, Request::Share { .. }))
        );
    };
    // From the question.
    press(&mut app, 's');
    update(&mut app, key(KeyCode::Enter));
    update(&mut app, key(KeyCode::Enter));
    no_share(press(&mut app, 'n'));
    assert_eq!(
        browser(&app).share.as_ref().unwrap().step,
        ShareStep::Preview
    );
    update(&mut app, key(KeyCode::Enter));
    no_share(update(&mut app, key(KeyCode::Esc)));
    assert_eq!(
        browser(&app).share.as_ref().unwrap().step,
        ShareStep::Preview
    );
    // From the preview, from the list of the sessions, and so on.
    no_share(update(&mut app, key(KeyCode::Esc)));
    assert_eq!(browser(&app).share.as_ref().unwrap().step, ShareStep::Pick);
    assert!(browser(&app).share.as_ref().unwrap().recipient.is_none());
    no_share(update(&mut app, key(KeyCode::Esc)));
    assert!(browser(&app).share.is_none());
    // The marks stay.
    assert_eq!(browser(&app).opened.as_ref().unwrap().marked.len(), 2);
    no_share(update(&mut app, key(KeyCode::Esc)));
    no_share(update(&mut app, key(KeyCode::Esc)));
    assert!(app.overlay.is_none());
    // The view of a conversation alone sends nothing: `y` is no key there.
    let mut app = marked(&project);
    no_share(press(&mut app, 'y'));
    no_share(update(&mut app, key(KeyCode::Enter)));
}

#[test]
fn a_wrapped_line_of_the_preview_starts_below_its_text() {
    let project = project();
    let mut app = marked(&project);
    press(&mut app, 's');
    update(&mut app, key(KeyCode::Enter));
    let share = browser(&app).share.as_ref().unwrap();
    let rows: Vec<String> = super::view::preview_lines(share, 40)
        .iter()
        .map(ToString::to_string)
        .collect();
    // The text of an entry has two quote marks, so its next rows have an
    // indent of 4. No next row starts with a quote mark.
    let text = rows
        .iter()
        .position(|row| row.starts_with("> > The plan changed"))
        .unwrap();
    assert_eq!(rows[text + 1], "    worktree gave merge conflicts. Each");
    let labels: Vec<&String> = rows
        .iter()
        .filter(|row| row.starts_with("> ") && !row.starts_with("> >"))
        .collect();
    assert_eq!(
        labels,
        [
            "> [operator, 2026-10-02 09:02 UTC]",
            "> [agent, 2026-10-02 09:02 UTC]"
        ]
    );
}

#[test]
fn the_operator_can_trim_the_text_before_the_send() {
    let project = project();
    let mut app = marked(&project);
    press(&mut app, 's');
    update(&mut app, key(KeyCode::Enter));
    press(&mut app, 'e');
    assert_eq!(browser(&app).share.as_ref().unwrap().step, ShareStep::Edit);
    let screen = draw(&app);
    assert!(screen.contains("trim the text."));
    // In the edit, the text of an entry has its quote mark and a label
    // has none.
    assert!(
        screen.contains(" [agent, 2026-10-02 09:02 UTC]"),
        "{screen}"
    );
    assert!(
        screen.contains(" > The plan changed because a shared worktree gave merge conflicts."),
        "{screen}"
    );
    assert!(screen.contains("bdm adds one more > to each line."));
    // The letters, also `y` and `q`, go to the text.
    assert!(type_text(&mut app, " yq").is_empty());
    update(&mut app, key(KeyCode::Enter));
    update(&mut app, Msg::Paste("pasted\u{1b}[31m line".to_owned()));
    update(&mut app, key(KeyCode::Esc));
    let share = browser(&app).share.as_ref().unwrap();
    assert_eq!(share.step, ShareStep::Preview);
    let message = share.message().unwrap();
    // The text of the entry keeps two quote marks. The new line of the
    // operator has one.
    assert!(message.contains("\n> [agent, 2026-10-02 09:02 UTC]\n> > The plan changed because a shared worktree gave merge conflicts. Each child now has its own worktree. yq\n> pasted[31m line\n"), "{message}");
    assert!(draw(&app).contains("> pasted[31m line"));

    // An empty text cannot go to the question.
    press(&mut app, 'e');
    for _ in 0..400 {
        update(&mut app, key(KeyCode::Backspace));
    }
    update(&mut app, key(KeyCode::Esc));
    assert!(draw(&app).contains("bdm cannot send this excerpt: the excerpt is empty."));
    assert!(update(&mut app, key(KeyCode::Enter)).is_empty());
    assert_eq!(
        browser(&app).share.as_ref().unwrap().step,
        ShareStep::Preview
    );
}

#[test]
fn without_an_idle_session_there_is_no_recipient() {
    let project = project();
    let mut app = marked(&project);
    update(&mut app, Msg::Sessions(testutil::sessions()));
    press(&mut app, 's');
    let screen = draw(&app);
    assert!(screen.contains("No agent session is idle."), "{screen}");
    assert!(update(&mut app, key(KeyCode::Enter)).is_empty());
    assert_eq!(browser(&app).share.as_ref().unwrap().step, ShareStep::Pick);
}

#[test]
fn the_selected_entry_is_the_excerpt_when_no_entry_has_a_mark() {
    let project = project();
    let mut app = app();
    open_with(&mut app, project.matches("merge conflicts"));
    open_conversation(&mut app, project.loaded(EPIC_ID));
    press(&mut app, 's');
    assert!(draw(&app).contains("Share the entry 8 of claude:11111111"));
    update(&mut app, key(KeyCode::Esc));
    // `x` marks the prompts and the replies of the exchange.
    press(&mut app, 'x');
    let marks: Vec<usize> = browser(&app)
        .opened
        .as_ref()
        .unwrap()
        .marked
        .iter()
        .copied()
        .collect();
    assert_eq!(marks, [6, 7]);
    press(&mut app, 'x');
    assert!(browser(&app).opened.as_ref().unwrap().marked.is_empty());
}

#[test]
fn escape_sequences_of_a_conversation_do_not_reach_the_buffer() {
    let project = project();
    let mut app = app();
    open_with(&mut app, project.rows());
    let mut screens = vec![draw(&app)];
    press(&mut app, 'G');
    open_conversation(&mut app, project.loaded("55555555-esc"));
    screens.push(draw(&app));
    press(&mut app, 'x');
    press(&mut app, 's');
    update(&mut app, key(KeyCode::Enter));
    screens.push(draw(&app));
    let all = screens.concat();
    assert!(all.contains("Print the status red please"), "{all}");
    assert!(all.contains("Status: ok done"));
    assert!(!all.contains("PWNED-TITLE"));
    assert!(all.chars().all(|c| !c.is_control() || c == '\n'), "{all:?}");
    assert!(!all.contains('\u{202e}'));
}

#[test]
fn a_long_conversation_scrolls() {
    let project = project();
    let mut app = testutil::loaded(100, 14);
    app.set_history(Setting {
        enabled: true,
        config_file: PathBuf::from(CONFIG_FILE),
    });
    open_with(&mut app, project.rows());
    press(&mut app, 'j');
    open_conversation(&mut app, project.loaded(EPIC_ID));
    let screen = draw(&app);
    assert!(screen.contains("▸   [1] operator"), "{screen}");
    assert!(screen.contains("more lines"));
    update(&mut app, key(KeyCode::PageDown));
    assert!(browser(&app).opened.as_ref().unwrap().scroll > 0);
    assert!(draw(&app).contains("↑ "));
    for _ in 0..20 {
        update(&mut app, key(KeyCode::PageDown));
    }
    let bottom = browser(&app).opened.as_ref().unwrap().scroll;
    update(&mut app, key(KeyCode::PageUp));
    assert!(browser(&app).opened.as_ref().unwrap().scroll < bottom);
    // The selected entry stays on the screen.
    for _ in 0..5 {
        press(&mut app, 'j');
    }
    assert!(draw(&app).contains("▸   [6] "), "{}", draw(&app));
}

/// Collects the events of one request.
async fn events(jobs: &Jobs, request: Request) -> Vec<Event> {
    let (tx, mut rx) = mpsc::unbounded_channel();
    jobs.run(request, None, &tx);
    drop(tx);
    let mut events = Vec::new();
    while let Some(msg) = rx.recv().await {
        match msg {
            Msg::History(event) => events.push(*event),
            other => panic!("{other:?}"),
        }
    }
    events
}

#[tokio::test]
async fn the_jobs_read_the_list_the_matches_and_one_conversation() {
    let project = project();
    let jobs = project.jobs(true);
    assert!(jobs.setting().enabled);
    let list = Request::List {
        seq: 4,
        filter: Filter::default(),
        query: None,
    };
    let got = events(&jobs, list).await;
    match got.as_slice() {
        [
            Event::Rows { seq: 4, rows },
            Event::Listed {
                seq: 4,
                result: Ok(end),
            },
        ] => {
            let keys: Vec<String> = rows
                .iter()
                .map(|row| row.conversation.short_key())
                .collect();
            assert_eq!(
                keys,
                ["codex:22222222", "claude:11111111", "claude:55555555"]
            );
            assert!(rows.iter().all(|row| row.hit.is_none()));
            assert_eq!(*end, ListEnd::default());
        }
        other => panic!("{other:?}"),
    }
    let search = Request::List {
        seq: 5,
        filter: Filter {
            provider: Some(Provider::Claude),
            ..Filter::default()
        },
        query: Query::new("merge conflicts"),
    };
    let got = events(&jobs, search).await;
    let conversation = match got.as_slice() {
        [
            Event::Rows { seq: 5, rows },
            Event::Listed {
                seq: 5,
                result: Ok(_),
            },
        ] => {
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].hit.as_ref().map(|hit| hit.entry), Some(8));
            rows[0].conversation.clone()
        }
        other => panic!("{other:?}"),
    };
    // No text of another project.
    let none = Request::List {
        seq: 6,
        filter: Filter::default(),
        query: Query::new("ZEBRA"),
    };
    assert!(matches!(
        events(&jobs, none).await.as_slice(),
        [Event::Listed {
            seq: 6,
            result: Ok(_)
        }]
    ));
    let load = Request::Load {
        seq: 7,
        conversation: Box::new(conversation.clone()),
    };
    match events(&jobs, load).await.as_slice() {
        [
            Event::Loaded {
                seq: 7,
                result: Ok(loaded),
            },
        ] => assert_eq!(loaded.entries.len(), 11),
        other => panic!("{other:?}"),
    }
    // A removed file is an answer with the reason.
    std::fs::remove_file(&conversation.file).unwrap();
    let load = Request::Load {
        seq: 8,
        conversation: Box::new(conversation),
    };
    match events(&jobs, load).await.as_slice() {
        [
            Event::Loaded {
                seq: 8,
                result: Err(error),
            },
        ] => {
            assert!(error.starts_with("cannot read "), "{error}");
        }
        other => panic!("{other:?}"),
    }
    // bdm made no index.
    assert!(!project.base.join("data").join("history").exists());
}

#[tokio::test]
async fn the_jobs_read_nothing_with_the_history_off_and_send_nothing_without_tmux() {
    let project = project();
    let jobs = project.jobs(false);
    assert!(!jobs.setting().enabled);
    let list = Request::List {
        seq: 1,
        filter: Filter::default(),
        query: None,
    };
    match events(&jobs, list).await.as_slice() {
        [
            Event::Listed {
                seq: 1,
                result: Err(error),
            },
        ] => {
            assert!(
                error.starts_with("the conversation history is off"),
                "{error}"
            );
        }
        other => panic!("{other:?}"),
    }
    let conversation = project.reader.find(EPIC_ID).unwrap();
    let load = Request::Load {
        seq: 2,
        conversation: Box::new(conversation),
    };
    assert!(matches!(
        events(&jobs, load).await.as_slice(),
        [Event::Loaded {
            seq: 2,
            result: Err(_)
        }]
    ));

    // A share without the agent runtime fails, and no pane gets a key.
    let recipient = beadmux_core::history::share::Recipient::of(&session("x-1", AgentStatus::Idle));
    let share = Request::Share {
        recipient: recipient.unwrap(),
        message: "text".to_owned(),
    };
    match events(&project.jobs(true), share).await.as_slice() {
        [
            Event::Shared {
                name,
                result: Err(error),
            },
        ] => {
            assert_eq!(name, "bdm-x-1");
            assert_eq!(error, "tmux is not available.");
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_newer_request_and_a_stop_end_the_read_of_a_list() {
    let project = project();
    let jobs = project.jobs(true);
    let (tx, mut rx) = mpsc::unbounded_channel();
    let list = |seq| Request::List {
        seq,
        filter: Filter::default(),
        query: None,
    };
    // The stop comes before the task reads its first file.
    jobs.run(list(1), None, &tx);
    jobs.run(Request::Stop, None, &tx);
    drop(tx);
    let mut rows = 0;
    while let Some(msg) = rx.recv().await {
        if let Msg::History(event) = msg
            && let Event::Rows { rows: part, .. } = *event
        {
            rows += part.len();
        }
    }
    assert_eq!(rows, 0);
}

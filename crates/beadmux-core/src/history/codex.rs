//! The reader of Codex conversations.
//!
//! Codex keeps one JSON Lines file ("rollout") for each session:
//! `<codex>/sessions/<year>/<month>/<day>/rollout-<time>-<session id>.jsonl`,
//! and the same files in `<codex>/archived_sessions/`. The files of all
//! projects are in the same directories, so the reader opens each file and
//! reads its first lines to find the working directory.
//!
//! Two forms exist:
//!
//! - The current form. The first line is
//!   `{"timestamp", "type": "session_meta", "payload": {"id", "cwd", "git"}}`.
//!   Each other line has `timestamp`, `type` and `payload`. A prompt or a
//!   reply is a `response_item` with a payload of the type `message`.
//!   An `event_msg` of the type `user_message` repeats the text that the
//!   operator typed.
//! - The old form. The first line is `{"id", "timestamp", "instructions",
//!   "git"}` without a type and without a working directory. Each other
//!   line is an item without a time. The working directory is in the
//!   environment context, a generated user message.
//!
//! The history does not use the `instructions` of the header, a message of
//! the role `developer` or `system`, and the items `reasoning`,
//! `function_call`, `function_call_output` and all others.

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::Deserialize;

use super::json::{Blocks, Step, Str, parse_time};
use super::model::{Author, Problem, Provider, SkippedLines};
use super::provider::{Head, HeadOutcome, RawEntry, TITLE_MAX, open, regular_files, sub_dirs};
use super::scope::ProjectScope;
use super::text::{is_one_element, one_line, safe_text};

/// The number of lines that [`head`] reads at most.
const HEAD_LINES: usize = 60;
/// The depth of the directories below a sessions directory: year, month
/// and day.
const DATE_DEPTH: usize = 3;

/// The first words of a user message that Codex wrote.
const GENERATED_STARTS: &[&str] = &[
    "<environment_context>",
    "<user_instructions>",
    "<turn_aborted>",
    "<user_action>",
    "<user_shell_command>",
    "<subagent_notification>",
    "<INSTRUCTIONS>",
    "# AGENTS.md instructions",
];

#[derive(Debug, Default, Deserialize)]
struct Line {
    #[serde(default)]
    timestamp: Str,
    #[serde(rename = "type", default)]
    kind: Str,
    #[serde(default)]
    payload: Option<Payload>,
    // The old form has the fields of the header and of an item here.
    #[serde(default)]
    id: Str,
    #[serde(default)]
    role: Str,
    #[serde(default)]
    content: Blocks,
    #[serde(default)]
    git: Option<Git>,
}

#[derive(Debug, Default, Deserialize)]
struct Payload {
    #[serde(rename = "type", default)]
    kind: Str,
    #[serde(default)]
    id: Str,
    #[serde(default)]
    timestamp: Str,
    #[serde(default)]
    cwd: Str,
    #[serde(default)]
    role: Str,
    #[serde(default)]
    content: Blocks,
    #[serde(default)]
    message: Str,
    #[serde(default)]
    git: Option<Git>,
}

#[derive(Debug, Default, Deserialize)]
struct Git {
    #[serde(default)]
    branch: Str,
}

/// One line of a rollout, in the terms of the history.
#[derive(Debug, PartialEq, Eq)]
enum Item {
    /// The header of the session.
    Meta {
        id: Option<String>,
        cwd: Option<String>,
        time: Option<DateTime<Utc>>,
        branch: Option<String>,
    },
    /// A message of the role `user` or `assistant`, with safe text.
    Message {
        user: bool,
        text: String,
        time: Option<DateTime<Utc>>,
    },
    /// The text that the operator typed (`event_msg`, `user_message`).
    Typed(String),
    /// The working directory of a turn (`turn_context`).
    Cwd(String),
    /// A line that the history does not use.
    Other,
}

fn item_of(line: Line) -> Item {
    let time = parse_time(line.timestamp.as_deref());
    let branch = |git: Option<Git>| git.and_then(|git| git.branch.0).filter(|b| !b.is_empty());
    match (line.kind.as_deref(), line.payload) {
        (Some("session_meta"), Some(payload)) => Item::Meta {
            time: parse_time(payload.timestamp.as_deref()).or(time),
            id: payload.id.0,
            cwd: payload.cwd.0,
            branch: branch(payload.git),
        },
        (Some("response_item"), Some(payload)) if payload.kind.as_deref() == Some("message") => {
            message(payload.role.as_deref(), &payload.content, time)
        }
        (Some("event_msg"), Some(payload)) if payload.kind.as_deref() == Some("user_message") => {
            payload
                .message
                .as_deref()
                .map_or(Item::Other, |text| Item::Typed(safe_text(text)))
        }
        (Some("turn_context"), Some(payload)) => payload.cwd.0.map_or(Item::Other, Item::Cwd),
        (Some("message"), None) => message(line.role.as_deref(), &line.content, None),
        (None, None) if line.id.0.is_some() && line.role.0.is_none() => Item::Meta {
            id: line.id.0,
            cwd: None,
            time,
            branch: branch(line.git),
        },
        _ => Item::Other,
    }
}

fn message(role: Option<&str>, content: &Blocks, time: Option<DateTime<Utc>>) -> Item {
    let (user, kinds): (bool, &[&str]) = match role {
        Some("user") => (true, &["input_text", "text"]),
        Some("assistant") => (false, &["output_text", "text"]),
        _ => return Item::Other,
    };
    let parts: Vec<String> = content
        .texts(kinds)
        .map(safe_text)
        .filter(|text| !text.is_empty())
        .collect();
    if parts.is_empty() {
        return Item::Other;
    }
    Item::Message {
        user,
        text: parts.join("\n\n"),
        time,
    }
}

/// The rollout files below the sessions directories `dirs`. The function
/// reads only directory names and file names.
pub(crate) fn files(dirs: &[PathBuf]) -> (Vec<PathBuf>, Vec<Problem>) {
    let mut problems = Vec::new();
    let mut files = Vec::new();
    for dir in dirs {
        walk(dir, DATE_DEPTH, &mut files, &mut problems);
    }
    (files, problems)
}

fn walk(dir: &Path, depth: usize, files: &mut Vec<PathBuf>, problems: &mut Vec<Problem>) {
    let wanted = |name: &str| name.starts_with("rollout-") && name.ends_with(".jsonl");
    files.extend(regular_files(Provider::Codex, dir, wanted, problems));
    if depth == 0 {
        return;
    }
    for (_, sub) in sub_dirs(Provider::Codex, dir, problems) {
        walk(&sub, depth - 1, files, problems);
    }
}

/// The session id in the name of a rollout file: the 36 characters before
/// `.jsonl`, when they have the form of a UUID.
pub(crate) fn id_in_name(file: &Path) -> Option<String> {
    let stem = file.file_stem()?.to_str()?;
    let start = stem.len().checked_sub(36)?;
    let id = stem.get(start..)?;
    let dashes = [8, 13, 18, 23];
    let valid = id.bytes().enumerate().all(|(i, b)| {
        if dashes.contains(&i) {
            b == b'-'
        } else {
            b.is_ascii_hexdigit()
        }
    });
    valid.then(|| id.to_owned())
}

/// The working directory in the text of an environment context: the
/// element `<cwd>`, or the line `Current working directory: <path>` of an
/// older version.
fn cwd_in_context(text: &str) -> Option<String> {
    if !text.starts_with("<environment_context>") {
        return None;
    }
    if let Some((_, rest)) = text.split_once("<cwd>")
        && let Some((cwd, _)) = rest.split_once("</cwd>")
    {
        return Some(cwd.trim().to_owned()).filter(|cwd| !cwd.is_empty());
    }
    text.lines()
        .find_map(|line| line.trim().strip_prefix("Current working directory:"))
        .map(|cwd| cwd.trim().to_owned())
        .filter(|cwd| !cwd.is_empty())
}

/// Reads the first lines of `file`. The function keeps the text of a
/// message only after `scope` accepts the working directory.
pub(crate) fn head(file: &Path, scope: &ProjectScope) -> io::Result<HeadOutcome> {
    let mut lines = open(file)?;
    let mut id = None;
    let mut branch = None;
    let mut started_at = None;
    let mut head: Option<Head> = None;
    let mut messages = false;
    for _ in 0..HEAD_LINES {
        let bytes = match lines.next_line()? {
            Step::End => break,
            Step::TooLong => continue,
            Step::Line { bytes, .. } => bytes,
        };
        let Ok(line) = serde_json::from_slice::<Line>(bytes) else {
            continue;
        };
        let mut title = None;
        let cwd = match item_of(line) {
            Item::Meta {
                id: meta_id,
                cwd,
                time,
                branch: meta_branch,
            } => {
                id = id.or(meta_id);
                branch = branch.or(meta_branch);
                started_at = started_at.or(time);
                cwd
            }
            Item::Cwd(cwd) => Some(cwd),
            Item::Message { user, text, .. } => {
                messages = true;
                let cwd = if user { cwd_in_context(&text) } else { None };
                if user && !is_generated(&text) {
                    title = Some(text);
                }
                cwd
            }
            Item::Typed(text) => {
                title = Some(text);
                None
            }
            Item::Other => None,
        };
        if head.is_none()
            && let Some(cwd) = cwd.filter(|cwd| !cwd.is_empty())
        {
            let cwd = PathBuf::from(cwd);
            let Some(place) = scope.place_of(&cwd) else {
                return Ok(HeadOutcome::OtherProject);
            };
            head = Some(Head {
                id: None,
                cwd,
                place,
                branch: None,
                started_at: None,
                title: None,
            });
        }
        if let Some(head) = &mut head
            && let Some(title) = title.filter(|title| !title.is_empty())
        {
            head.title = Some(one_line(&title, TITLE_MAX));
            break;
        }
    }
    Ok(match head {
        Some(head) => HeadOutcome::Conversation(Head {
            id,
            branch,
            started_at,
            ..head
        }),
        None if messages => HeadOutcome::NoDirectory,
        None => HeadOutcome::Empty,
    })
}

/// Reads all entries of `file`.
pub(crate) fn entries(file: &Path) -> io::Result<(Vec<RawEntry>, SkippedLines)> {
    let mut lines = open(file)?;
    let mut entries = Vec::new();
    let mut typed = HashSet::new();
    let mut skipped = SkippedLines::default();
    loop {
        let (bytes, complete) = match lines.next_line()? {
            Step::End => break,
            Step::TooLong => {
                skipped.too_long += 1;
                continue;
            }
            Step::Line { bytes, complete } => (bytes, complete),
        };
        if bytes.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let line = match serde_json::from_slice::<Line>(bytes) {
            Ok(line) => line,
            Err(_) if complete => {
                skipped.malformed += 1;
                continue;
            }
            Err(_) => {
                skipped.partial = true;
                continue;
            }
        };
        match item_of(line) {
            Item::Message { user, text, time } => entries.push(RawEntry {
                author: if user {
                    Author::Operator
                } else {
                    Author::Agent
                },
                time,
                text,
            }),
            Item::Typed(text) => {
                typed.insert(text);
            }
            Item::Meta { .. } | Item::Cwd(_) | Item::Other => {}
        }
    }
    // The `user_message` events tell which user messages the operator
    // typed. Without such an event for a message, its first words decide.
    for entry in &mut entries {
        if entry.author == Author::Operator
            && !typed.contains(&entry.text)
            && is_generated(&entry.text)
        {
            entry.author = Author::Generated;
        }
    }
    Ok((entries, skipped))
}

/// True for a user message that Codex wrote.
fn is_generated(text: &str) -> bool {
    GENERATED_STARTS.iter().any(|start| text.starts_with(start)) || is_one_element(text)
}

#[cfg(test)]
mod tests {
    use super::super::model::Place;
    use super::*;
    use beadmux_testutil::history as fx;

    const ID: &str = "22222222-2222-4222-8222-222222222222";

    struct World {
        _dir: tempfile::TempDir,
        root: PathBuf,
        codex: PathBuf,
        scope: ProjectScope,
    }

    fn world() -> World {
        let dir = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap();
        let root = base.join("src/app");
        std::fs::create_dir_all(&root).unwrap();
        let scope = ProjectScope::new(&root).with_worktrees_root(&root.join(".bdm/worktrees"));
        World {
            codex: base.join("codex"),
            root,
            scope,
            _dir: dir,
        }
    }

    fn texts(entries: &[RawEntry]) -> Vec<(Author, &str)> {
        entries
            .iter()
            .map(|entry| (entry.author, entry.text.as_str()))
            .collect()
    }

    #[test]
    fn the_current_form_gives_the_prompts_and_the_replies() {
        let w = world();
        let text = fx::fill(fx::CODEX_CURRENT, &w.root, ID, "bead/x-1");
        let file = fx::write_codex(&w.codex, "2026-11-05", ID, &text);
        let (entries, skipped) = entries(&file).unwrap();
        assert!(skipped.is_empty(), "{skipped:?}");
        let got = texts(&entries);
        assert_eq!(got.len(), 6, "{got:?}");
        assert_eq!(got[0].0, Author::Generated);
        assert!(got[0].1.starts_with("<environment_context>"));
        assert_eq!(
            got[1],
            (
                Author::Operator,
                "Add a retry to the sync of the epic coordination status."
            )
        );
        assert_eq!(
            got[2],
            (
                Author::Agent,
                "The sync now tries three times, with a wait of one second."
            )
        );
        // The event of the operator text wins over the form of the text.
        assert_eq!(
            got[3],
            (
                Author::Operator,
                "<details>Does the retry log each try?</details>"
            )
        );
        assert_eq!(
            got[4],
            (Author::Agent, "Yes. Each try writes one log line.")
        );
        assert_eq!(got[5].0, Author::Generated);
        assert!(got[5].1.starts_with("<turn_aborted>"));
        assert_eq!(
            entries[1].time.unwrap().to_rfc3339(),
            "2026-11-05T08:30:03+00:00"
        );
        let all: String = got
            .iter()
            .map(|(_, text)| *text)
            .collect::<Vec<_>>()
            .join("\n");
        for hidden in [
            "HIDDEN-REASONING",
            "TOOL-PAYLOAD",
            "PRIVATE-INSTRUCTIONS",
            "DEVELOPER-CONFIG",
        ] {
            assert!(!all.contains(hidden), "{hidden}");
        }

        let HeadOutcome::Conversation(head) = head(&file, &w.scope).unwrap() else {
            panic!("a conversation");
        };
        assert_eq!(head.id.as_deref(), Some(ID));
        assert_eq!(head.cwd, w.root);
        assert_eq!(head.place, Place::Root);
        assert_eq!(head.branch.as_deref(), Some("bead/x-1"));
        assert_eq!(
            head.started_at.unwrap().to_rfc3339(),
            "2026-11-05T08:30:00+00:00"
        );
        assert_eq!(
            head.title.as_deref(),
            Some("Add a retry to the sync of the epic coordination status.")
        );
    }

    #[test]
    fn the_old_form_gives_the_directory_from_the_environment_context() {
        let w = world();
        let tree = w.root.join(".bdm/worktrees/bdm-old-1");
        let text = fx::fill(fx::CODEX_OLD, &tree, ID, "");
        let file = fx::write_codex(&w.codex, "2025-05-07", ID, &text);
        let HeadOutcome::Conversation(head) = head(&file, &w.scope).unwrap() else {
            panic!("a conversation");
        };
        assert_eq!(head.id.as_deref(), Some(ID));
        assert_eq!(head.cwd, tree);
        assert_eq!(head.place, Place::Worktree("bdm-old-1".to_owned()));
        assert_eq!(head.branch.as_deref(), Some("main"));
        assert_eq!(
            head.started_at.unwrap().to_rfc3339(),
            "2025-05-07T17:24:21.123+00:00"
        );
        assert_eq!(
            head.title.as_deref(),
            Some("Why does the status bar show two agents?")
        );
        let (entries, skipped) = entries(&file).unwrap();
        assert!(skipped.is_empty());
        let got = texts(&entries);
        assert_eq!(got.len(), 3);
        assert_eq!(got[0].0, Author::Generated);
        assert_eq!(
            got[1],
            (Author::Operator, "Why does the status bar show two agents?")
        );
        assert_eq!(
            got[2],
            (Author::Agent, "The status bar counts the review agent too.")
        );
        assert!(entries.iter().all(|entry| entry.time.is_none()));
        let all: String = got
            .iter()
            .map(|(_, text)| *text)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!all.contains("HIDDEN-REASONING") && !all.contains("TOOL-PAYLOAD"));
        assert!(!all.contains("PRIVATE-INSTRUCTIONS"));
    }

    #[test]
    fn a_rollout_of_another_project_gives_no_text() {
        let w = world();
        let other = w.root.parent().unwrap().join("app-2");
        let text = fx::fill(fx::CODEX_CURRENT, &other, ID, "main");
        let file = fx::write_codex(&w.codex, "2026-11-05", ID, &text);
        assert_eq!(head(&file, &w.scope).unwrap(), HeadOutcome::OtherProject);
        let text = fx::fill(fx::CODEX_OLD, &other, ID, "main");
        let file = fx::write_codex(&w.codex, "2025-05-07", ID, &text);
        assert_eq!(head(&file, &w.scope).unwrap(), HeadOutcome::OtherProject);
    }

    #[test]
    fn a_rollout_without_a_directory_is_not_a_conversation_of_the_project() {
        let w = world();
        let header = format!(r#"{{"id":"{ID}","timestamp":"2025-05-07T17:24:21.123Z"}}"#);
        let item = r#"{"type":"message","role":"user","content":[{"type":"input_text","text":"NO-CWD text"}]}"#;
        let file = fx::write_codex(&w.codex, "2025-05-07", ID, &format!("{header}\n{item}\n"));
        assert_eq!(head(&file, &w.scope).unwrap(), HeadOutcome::NoDirectory);
        let file = fx::write_codex(&w.codex, "2025-05-08", ID, &format!("{header}\n"));
        assert_eq!(head(&file, &w.scope).unwrap(), HeadOutcome::Empty);
    }

    #[test]
    fn the_files_are_the_rollouts_of_the_date_directories_and_of_the_archive() {
        let w = world();
        let a = fx::write_codex(&w.codex, "2026-11-05", "a", "");
        let b = fx::write_codex(&w.codex, "2025-05-07", "b", "");
        let archive = w.codex.join("archived_sessions");
        std::fs::create_dir_all(&archive).unwrap();
        let c = archive.join("rollout-2025-01-01T10-00-00-c.jsonl");
        std::fs::write(&c, "").unwrap();
        std::fs::write(archive.join("notes.jsonl"), "").unwrap();
        std::fs::write(w.codex.join("sessions/2026/11/05/other.txt"), "").unwrap();
        let deep = w.codex.join("sessions/2026/11/05/a/b");
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(deep.join("rollout-too-deep.jsonl"), "").unwrap();
        let dirs = [w.codex.join("sessions"), archive, w.codex.join("missing")];
        let (mut found, problems) = files(&dirs);
        found.sort();
        let mut expected = vec![a, b, c];
        expected.sort();
        assert_eq!(found, expected);
        assert!(problems.is_empty(), "{problems:?}");
    }

    #[test]
    fn the_name_of_a_rollout_gives_the_session_id() {
        let name = format!("rollout-2025-05-07T17-24-21-{ID}.jsonl");
        assert_eq!(id_in_name(Path::new(&name)).as_deref(), Some(ID));
        assert_eq!(
            id_in_name(Path::new("rollout-2025-05-07T17-24-21-x.jsonl")),
            None
        );
        assert_eq!(id_in_name(Path::new("short.jsonl")), None);
    }

    #[test]
    fn the_environment_context_has_the_directory_in_two_forms() {
        let new = "<environment_context>\n  <cwd>/src/app</cwd>\n</environment_context>";
        assert_eq!(cwd_in_context(new).as_deref(), Some("/src/app"));
        let old = "<environment_context>\nCurrent working directory: /src/a b\nShell: zsh";
        assert_eq!(cwd_in_context(old).as_deref(), Some("/src/a b"));
        assert_eq!(cwd_in_context("<cwd>/src/app</cwd>"), None);
        assert_eq!(cwd_in_context("<environment_context><cwd> </cwd>"), None);
    }

    #[test]
    fn broken_lines_do_not_stop_the_other_entries() {
        let w = world();
        let mut text = fx::codex_lines(
            &w.root,
            ID,
            None,
            "2026-11-05T08:30",
            &[("user", "First question"), ("assistant", "First answer")],
        );
        text.push_str("not JSON\n\"a string\"\n{\"type\":\"response_item\",\"payload\":7}\n");
        text.push_str(r#"{"timestamp":"2026-11-05T08:31:00.000Z","type":"response_item","payload":{"type":"mess"#);
        let file = fx::write_codex(&w.codex, "2026-11-05", ID, &text);
        let (entries, skipped) = entries(&file).unwrap();
        assert_eq!(
            texts(&entries),
            [
                (Author::Operator, "First question"),
                (Author::Agent, "First answer")
            ]
        );
        assert_eq!(
            skipped,
            SkippedLines {
                malformed: 3,
                too_long: 0,
                partial: true
            }
        );
    }
}

//! The reader of OpenCode conversations.
//!
//! OpenCode has two storage formats in its data directory:
//!
//! - The current format: the SQLite database `opencode.db`, or
//!   `opencode-<channel>.db` for a development channel
//!   ([`super::opencode_db`]).
//! - The older format: JSON files in `storage/`. A session is
//!   `session/<project id>/<session id>.json`, a message is
//!   `message/<session id>/<message id>.json` and a part of a message is
//!   `part/<message id>/<part id>.json`.
//!
//! OpenCode copies the JSON files into the database and does not delete
//! them. Thus the reader ignores a session file when a database has the
//! session.
//!
//! The records have the same fields in the two formats. A session has its
//! working directory (`directory`), so the reader checks the project before
//! it reads a message. A session with a parent is the conversation of a
//! subagent, and the history does not use it. The project files have no
//! data that the history needs: the session has the exact directory.
//!
//! Only a part of the type `text` can be an entry. The history does not use
//! the parts `reasoning`, `tool`, `file`, `subtask` and all others.

use std::collections::HashSet;
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde::de::DeserializeOwned;

use super::json::{Flag, LINE_LIMIT, Millis, Str};
use super::model::{Author, Place, Problem, Provider, SkippedLines};
use super::opencode_db as db;
use super::provider::{Head, HeadOutcome, RawEntry, TITLE_MAX, problem, regular_files, sub_dirs};
use super::scope::ProjectScope;
use super::text::{one_line, safe_text};

/// The number of messages that [`head`] reads at most.
const HEAD_MESSAGES: usize = 20;
/// The longest session id that the reader accepts.
const ID_MAX: usize = 200;

/// The first words of a generated text about an attachment. The next parts
/// of the same message have the content of the attachment.
const ATTACHMENT_STARTS: &[&str] = &[
    "Called the ",
    "Reading MCP resource",
    "Read tool failed",
    "Failed to read MCP resource",
];

/// The record of one session of the project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Session {
    /// The database, or the JSON file of the session.
    pub file: PathBuf,
    pub id: String,
    pub cwd: PathBuf,
    pub place: Place,
    pub started_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
}

/// The fields of a session record, from a file or from a database.
#[derive(Debug, Default)]
pub(crate) struct SessionRow {
    pub id: String,
    pub directory: Option<String>,
    pub parent: Option<String>,
    pub created: Millis,
    pub updated: Millis,
}

#[derive(Debug, Default, Deserialize)]
struct SessionFile {
    #[serde(default)]
    directory: Str,
    #[serde(rename = "parentID", default)]
    parent: Str,
    #[serde(default)]
    time: Times,
}

#[derive(Debug, Default, Deserialize)]
struct Times {
    #[serde(default)]
    created: Millis,
    #[serde(default)]
    updated: Millis,
}

/// The data of a message. In the database, the columns have the ids.
#[derive(Debug, Default, Deserialize)]
pub(crate) struct Message {
    #[serde(default)]
    role: Str,
    #[serde(default)]
    time: Times,
    /// True for a reply that is the summary of a compaction. A user message
    /// has an object here.
    #[serde(default)]
    summary: Flag,
}

/// The data of a part of a message.
#[derive(Debug, Default, Deserialize)]
pub(crate) struct Part {
    #[serde(rename = "type", default)]
    kind: Str,
    #[serde(default)]
    text: Str,
    /// A program wrote the text.
    #[serde(default)]
    synthetic: Flag,
    /// OpenCode shows the text, but does not send it to the model.
    #[serde(default)]
    ignored: Flag,
}

/// Collects the entries of one session.
pub(crate) struct Collector {
    /// Stop at the first prompt of the operator.
    until_prompt: bool,
    messages: usize,
    entries: Vec<RawEntry>,
    pub skipped: SkippedLines,
}

impl Collector {
    fn new(until_prompt: bool) -> Self {
        Self {
            until_prompt,
            messages: 0,
            entries: Vec::new(),
            skipped: SkippedLines::default(),
        }
    }

    /// Adds the entry of a message. Returns true when the collector needs
    /// no more messages.
    pub fn add(&mut self, message: &Message, parts: &[Part]) -> bool {
        self.messages += 1;
        let entry = entry_of(message, parts);
        let prompt = entry.as_ref().is_some_and(|e| e.author == Author::Operator);
        self.entries.extend(entry);
        self.until_prompt && (prompt || self.messages >= HEAD_MESSAGES)
    }

    /// Parses the data of a message or of a part.
    pub fn parse<T: DeserializeOwned>(&mut self, bytes: &[u8]) -> Option<T> {
        match serde_json::from_slice(bytes) {
            Ok(value) => Some(value),
            // OpenCode writes the file at this time, or its write stopped.
            Err(err) if err.is_eof() => {
                self.skipped.partial = true;
                None
            }
            Err(_) => {
                self.skipped.malformed += 1;
                None
            }
        }
    }
}

/// The entry of a message: its visible text.
fn entry_of(message: &Message, parts: &[Part]) -> Option<RawEntry> {
    let user = match message.role.as_deref() {
        Some("user") => true,
        Some("assistant") => false,
        _ => return None,
    };
    let join = |generated: bool| -> String {
        parts
            .iter()
            .filter(|part| part.kind.as_deref() == Some("text"))
            .filter(|part| (part.synthetic.0 || part.ignored.0) == generated)
            .filter_map(|part| part.text.as_deref())
            .map(safe_text)
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n")
    };
    let typed = join(false);
    let (author, text) = if typed.is_empty() {
        // The generated text next to an attachment is the content of a
        // file: the result of a tool.
        let attachment = parts.iter().any(|part| {
            part.kind.as_deref() == Some("file")
                || (part.synthetic.0
                    && part.text.as_deref().is_some_and(|text| {
                        ATTACHMENT_STARTS
                            .iter()
                            .any(|start| text.starts_with(start))
                    }))
        });
        if attachment {
            return None;
        }
        (Author::Generated, join(true))
    } else if user {
        (Author::Operator, typed)
    } else if message.summary.0 {
        (Author::Generated, typed)
    } else {
        (Author::Agent, typed)
    };
    (!text.is_empty()).then(|| RawEntry {
        author,
        time: message.time.created.time(),
        text,
    })
}

/// True for a session id that is safe as a file name.
fn is_session_id(id: &str) -> bool {
    id.starts_with("ses")
        && id.len() <= ID_MAX
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

/// The databases in the data directory `dir`.
fn databases(dir: &Path, problems: &mut Vec<Problem>) -> Vec<PathBuf> {
    let wanted = |name: &str| {
        name == "opencode.db" || (name.starts_with("opencode-") && name.ends_with(".db"))
    };
    regular_files(Provider::Opencode, dir, wanted, problems)
}

fn session_dir(dir: &Path) -> PathBuf {
    dir.join("storage").join("session")
}

/// The sessions of the project in the data directory `dir`, without the
/// sessions of subagents. The function reads only the session records.
pub(crate) fn sessions(dir: &Path, scope: &ProjectScope) -> (Vec<Session>, Vec<Problem>) {
    let mut problems = Vec::new();
    let mut found = Vec::new();
    let mut in_database = HashSet::new();
    for file in databases(dir, &mut problems) {
        let (rows, newer) = match db::sessions(&file) {
            Ok(read) => read,
            Err(err) => {
                problems.push(problem(Provider::Opencode, &file, err));
                continue;
            }
        };
        let (mut unknown, mut not_read) = (0, 0);
        for row in rows {
            in_database.insert(row.id.clone());
            let is_newer = newer.contains(&row.id);
            match session_of(row, &file, scope) {
                Checked::Project(_) if is_newer => not_read += 1,
                Checked::Project(session) => found.push(session),
                Checked::Other => {}
                Checked::Unknown => unknown += 1,
            }
        }
        problems.extend(unknown_sessions(unknown, &file));
        if not_read > 0 {
            let reason = newer_format(not_read);
            problems.push(problem(Provider::Opencode, &file, reason));
        }
    }

    let root = session_dir(dir);
    let mut unknown = 0;
    for (_, project) in sub_dirs(Provider::Opencode, &root, &mut problems) {
        let json = |name: &str| name.ends_with(".json");
        for file in regular_files(Provider::Opencode, &project, json, &mut problems) {
            let id = stem(&file);
            if in_database.contains(&id) {
                continue;
            }
            let row = match read_limited(&file) {
                Ok(Some(bytes)) => serde_json::from_slice::<SessionFile>(&bytes).ok(),
                Ok(None) => None,
                Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                Err(_) => None,
            };
            let row = row.map(|session| SessionRow {
                id,
                directory: session.directory.0,
                parent: session.parent.0,
                created: session.time.created,
                updated: session.time.updated,
            });
            match row.map_or(Checked::Unknown, |row| session_of(row, &file, scope)) {
                Checked::Project(session) => found.push(session),
                Checked::Other => {}
                Checked::Unknown => unknown += 1,
            }
        }
    }
    problems.extend(unknown_sessions(unknown, &root));
    (found, problems)
}

/// The result of the check of a session record.
enum Checked {
    /// A session of the project.
    Project(Session),
    /// A session of another project, or the session of a subagent.
    Other,
    /// The record has no usable id or no working directory.
    Unknown,
}

fn session_of(row: SessionRow, file: &Path, scope: &ProjectScope) -> Checked {
    if row.parent.is_some_and(|parent| !parent.is_empty()) {
        return Checked::Other;
    }
    let cwd = match row.directory {
        Some(directory) if !directory.is_empty() && is_session_id(&row.id) => {
            PathBuf::from(directory)
        }
        _ => return Checked::Unknown,
    };
    let Some(place) = scope.place_of(&cwd) else {
        return Checked::Other;
    };
    Checked::Project(Session {
        file: file.to_path_buf(),
        id: row.id,
        cwd,
        place,
        started_at: row.created.time(),
        updated_at: row.updated.time().or(row.created.time()),
    })
}

/// One line for all session records of `path` without a known project.
fn unknown_sessions(count: usize, path: &Path) -> Option<Problem> {
    (count > 0).then(|| {
        let reason = format!(
            "{count} session records have no session id or working directory that bdm can read, \
             so their project is not known"
        );
        problem(Provider::Opencode, path, reason)
    })
}

fn newer_format(count: usize) -> String {
    format!("{count} sessions have their messages only in the newer table session_message")
}

/// The storage formats in the data directory `dir` that `bdm` cannot read,
/// as the end of the sentence "bdm cannot read …". `None`: `bdm` can read
/// each format in the directory.
pub(crate) fn unsupported(dir: &Path) -> Option<String> {
    let mut problems = Vec::new();
    let databases = databases(dir, &mut problems);
    let files = session_dir(dir);
    let has_files = files.is_dir();
    if has_files {
        sub_dirs(Provider::Opencode, &files, &mut problems);
    }
    let mut reasons: Vec<String> = problems
        .iter()
        .map(|p| format!("{} ({})", name(&p.path), p.reason))
        .collect();
    for file in &databases {
        let reason = match db::sessions(file) {
            Ok((_, newer)) if newer.is_empty() => continue,
            Ok((_, newer)) => newer_format(newer.len()),
            Err(err) => err.to_string(),
        };
        reasons.push(format!("the SQLite database {} ({reason})", name(file)));
    }
    if databases.is_empty() && !has_files && has_old_projects(dir) {
        reasons.push("the older storage format in project/".to_owned());
    }
    (!reasons.is_empty()).then(|| reasons.join(", "))
}

/// True for the first storage format of OpenCode: a storage directory for
/// each project.
fn has_old_projects(dir: &Path) -> bool {
    sub_dirs(Provider::Opencode, &dir.join("project"), &mut Vec::new())
        .iter()
        .any(|(_, project)| session_dir(project).is_dir())
}

/// Reads the first messages of `session`.
pub(crate) fn head(session: Session) -> io::Result<HeadOutcome> {
    let (entries, _) = collect(&session.file, &session.id, true)?;
    if entries.is_empty() {
        return Ok(HeadOutcome::Empty);
    }
    let title = entries
        .iter()
        .find(|entry| entry.author == Author::Operator)
        .map(|entry| one_line(&entry.text, TITLE_MAX));
    Ok(HeadOutcome::Conversation(Head {
        id: Some(session.id),
        cwd: session.cwd,
        place: session.place,
        branch: None,
        started_at: session.started_at,
        title,
    }))
}

/// Reads all entries of the session `id`. `file` is its database or its
/// JSON file.
pub(crate) fn entries(file: &Path, id: &str) -> io::Result<(Vec<RawEntry>, SkippedLines)> {
    collect(file, id, false)
}

fn collect(file: &Path, id: &str, until_prompt: bool) -> io::Result<(Vec<RawEntry>, SkippedLines)> {
    if !is_session_id(id) {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    let new = || Collector::new(until_prompt);
    let collector = if file.extension().is_some_and(|ext| ext == "db") {
        db::messages(file, id, new)?
    } else {
        messages_in_files(file, id, new())?
    };
    Ok((collector.entries, collector.skipped))
}

/// Reads the messages of the session file `file`.
fn messages_in_files(file: &Path, id: &str, mut collector: Collector) -> io::Result<Collector> {
    // A session that OpenCode deleted is an error, not an empty session.
    std::fs::metadata(file)?;
    // storage/session/<project id>/<session id>.json
    let Some(storage) = file.ancestors().nth(3) else {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    };
    let mut messages: Vec<(Message, String)> = Vec::new();
    for file in json_files(&storage.join("message").join(id))? {
        if let Some(message) = read_record::<Message>(&file, &mut collector) {
            messages.push((message, stem(&file)));
        }
    }
    // The order of OpenCode: the time, then the id.
    messages
        .sort_by(|(a, a_id), (b, b_id)| (a.time.created.0, a_id).cmp(&(b.time.created.0, b_id)));
    for (message, message_id) in &messages {
        let mut parts = Vec::new();
        for file in json_files(&storage.join("part").join(message_id))? {
            parts.extend(read_record::<Part>(&file, &mut collector));
        }
        if collector.add(message, &parts) {
            break;
        }
    }
    Ok(collector)
}

/// The JSON files of `dir`, by name. A missing directory has no files.
fn json_files(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut problems = Vec::new();
    let json = |name: &str| name.ends_with(".json");
    let files = regular_files(Provider::Opencode, dir, json, &mut problems);
    match problems.into_iter().next() {
        Some(problem) => Err(io::Error::other(problem.reason)),
        None => Ok(files),
    }
}

fn read_record<T: DeserializeOwned>(file: &Path, collector: &mut Collector) -> Option<T> {
    match read_limited(file) {
        Ok(Some(bytes)) => collector.parse(&bytes),
        Ok(None) => {
            collector.skipped.too_long += 1;
            None
        }
        // OpenCode deleted the record during the read.
        Err(err) if err.kind() == io::ErrorKind::NotFound => None,
        Err(_) => {
            collector.skipped.malformed += 1;
            None
        }
    }
}

/// The content of `file`. `None`: the file is larger than [`LINE_LIMIT`].
fn read_limited(file: &Path) -> io::Result<Option<Vec<u8>>> {
    let mut bytes = Vec::new();
    let limit = LINE_LIMIT as u64 + 1;
    File::open(file)?.take(limit).read_to_end(&mut bytes)?;
    Ok((bytes.len() <= LINE_LIMIT).then_some(bytes))
}

fn stem(file: &Path) -> String {
    file.file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::super::catalog::tests::{TURNS, World, record};
    use super::super::catalog::{Filter, HistoryError, Scan};
    use super::super::model::{Conversation, Linked};
    use super::super::search::Query;
    use super::*;
    use beadmux_testutil::history::{self as fx, OpencodeSession};
    use std::ops::ControlFlow;

    const EPIC: &str = "ses_4a7f00112233Epic";

    /// The two storage formats.
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Format {
        Files,
        Database,
    }
    const FORMATS: [Format; 2] = [Format::Files, Format::Database];

    fn dir(w: &World) -> &Path {
        w.sources.opencode.as_deref().unwrap()
    }

    fn write(w: &World, format: Format, sessions: &[OpencodeSession]) {
        match format {
            Format::Files => {
                for session in sessions {
                    fx::write_opencode_files(dir(w), session);
                }
            }
            Format::Database => {
                let db = fx::opencode_db(&dir(w).join("opencode.db"));
                for session in sessions {
                    fx::insert_opencode(&db, session);
                }
            }
        }
    }

    fn list(w: &World) -> (Vec<Conversation>, Scan) {
        w.reader(Vec::new()).list(&Filter::default(), None)
    }

    fn ids(found: &[Conversation]) -> Vec<&str> {
        found.iter().map(|c| c.id.as_str()).collect()
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn the_list_has_only_the_sessions_of_the_project() {
        for format in FORMATS {
            let w = World::new();
            let zebra = [("user", "ZEBRA-OTHER-PROJECT")];
            let other = w.base.join("src/my-app-2");
            let mut child = OpencodeSession::new(&w.root, "ses_child", 900, &zebra);
            child.parent = Some("ses_a".to_owned());
            write(
                &w,
                format,
                &[
                    OpencodeSession::new(&w.root, "ses_a", 100, TURNS),
                    OpencodeSession::new(&w.worktree("bdm-x-1"), "ses_b", 300, TURNS),
                    OpencodeSession::new(&other, "ses_other", 900, &zebra),
                    OpencodeSession::new(&w.root, "ses_empty", 900, &[]),
                    child,
                ],
            );
            w.claude(&w.root, "cccc", 200, TURNS);
            let (found, scan) = list(&w);
            assert_eq!(scan, Scan::default(), "{format:?}");
            assert_eq!(ids(&found), ["ses_b", "cccc", "ses_a"], "{format:?}");
            assert_eq!(found[0].place, Place::Worktree("bdm-x-1".to_owned()));
            assert_eq!(found[0].title.as_deref(), Some("A question"));
            assert_eq!(found[0].updated_at.unwrap().timestamp(), 300);
            assert_eq!(
                found[0].started_at.unwrap().to_rfc3339(),
                "2026-11-20T09:00:00+00:00"
            );
            assert!(!format!("{found:?}").contains("ZEBRA"));
            let reader = w.reader(Vec::new());
            for hidden in ["ses_other", "ses_child"] {
                assert!(matches!(
                    reader.find(hidden),
                    Err(HistoryError::UnknownConversation(_))
                ));
            }
            // The period uses the time of the session record.
            let since = Filter {
                provider: Some(Provider::Opencode),
                since: DateTime::from_timestamp(200, 0),
                ..Filter::default()
            };
            assert_eq!(ids(&reader.list(&since, None).0), ["ses_b"]);
        }
    }

    #[test]
    fn the_entries_have_only_the_visible_text() {
        for format in FORMATS {
            let w = World::new();
            write(&w, format, &[OpencodeSession::epic(&w.root, EPIC, 100)]);
            let reader = w.reader(Vec::new());
            let conversation = reader.find(EPIC).unwrap();
            assert_eq!(conversation.short_key(), "opencode:ses_4a7f00112233");
            let loaded = reader.load(&conversation).unwrap();
            assert!(loaded.skipped.is_empty(), "{:?}", loaded.skipped);
            let texts: Vec<(Author, &str)> = loaded
                .entries
                .iter()
                .map(|e| (e.author, e.text.as_str()))
                .collect();
            assert_eq!(
                texts,
                [
                    (
                        Author::Operator,
                        "How must the epic coordination of the parser work?"
                    ),
                    (
                        Author::Agent,
                        "One agent owns the parser.\n\nThe other agent waits."
                    ),
                    (
                        Author::Generated,
                        "The following tool was executed by the user"
                    ),
                    (Author::Generated, "Summary of the parser work"),
                    (Author::Operator, "Now add a test"),
                    (Author::Agent, "The test is ready."),
                ],
                "{format:?}"
            );
            assert_eq!(
                loaded.entries[1].time.unwrap().to_rfc3339(),
                "2026-11-20T09:00:01+00:00"
            );
        }
    }

    #[test]
    fn the_search_finds_the_visible_text_of_the_project() {
        for format in FORMATS {
            let w = World::new();
            let zebra = [("user", "The parser of the ZEBRA project")];
            write(
                &w,
                format,
                &[
                    OpencodeSession::epic(&w.root, EPIC, 100),
                    OpencodeSession::new(&w.base.join("src/other"), "ses_o", 200, &zebra),
                ],
            );
            let search = |words: &str| {
                let mut found = Vec::new();
                let query = Query::new(words).unwrap();
                let reader = w.reader(Vec::new());
                reader.search(&query, &Filter::default(), &mut |m| {
                    found.push((m.conversation.id.clone(), m.entry.index));
                    ControlFlow::Continue(())
                });
                found
            };
            assert_eq!(search("PARSER coordination"), [(EPIC.to_owned(), 1)]);
            assert_eq!(search("test ready"), [(EPIC.to_owned(), 6)]);
            for hidden in [
                "ZEBRA",
                "TOOL-PAYLOAD",
                "HIDDEN-REASONING",
                "PRIVATE",
                "TITLE-OF",
            ] {
                assert!(search(hidden).is_empty(), "{format:?} {hidden}");
            }
        }
    }

    #[test]
    fn the_session_id_of_a_record_gives_the_bead() {
        for format in FORMATS {
            let w = World::new();
            write(
                &w,
                format,
                &[OpencodeSession::new(&w.root, "ses_a", 100, TURNS)],
            );
            let reader = w.reader(vec![record("bdm-x-1", "x-1", &w.root, Some("ses_a"))]);
            let bead = Filter {
                bead: Some("x-1".to_owned()),
                ..Filter::default()
            };
            let (found, _) = reader.list(&bead, None);
            assert_eq!(found[0].link.session, Some(Linked::recorded("bdm-x-1")));
            assert_eq!(found[0].link.bead, Some(Linked::recorded("x-1")));
            // `bdm` wrote the first prompt of a bead session.
            let loaded = reader.load(&found[0]).unwrap();
            assert_eq!(loaded.entries[0].author, Author::Unverified);
        }
    }

    #[test]
    fn a_session_in_the_two_formats_shows_once_from_the_database() {
        let w = World::new();
        let old = [("user", "The old copy")];
        write(
            &w,
            Format::Files,
            &[
                OpencodeSession::new(&w.root, "ses_a", 900, &old),
                OpencodeSession::new(&w.root, "ses_files", 50, &old),
            ],
        );
        write(
            &w,
            Format::Database,
            &[OpencodeSession::new(&w.root, "ses_a", 100, TURNS)],
        );
        let (found, scan) = list(&w);
        assert_eq!(scan, Scan::default());
        assert_eq!(ids(&found), ["ses_a", "ses_files"]);
        assert_eq!(found[0].title.as_deref(), Some("A question"));
    }

    #[test]
    fn a_read_of_the_database_makes_no_file_and_changes_no_file() {
        // A name with characters that have a meaning in a URI.
        let mut w = World::new();
        w.sources.opencode = Some(w.base.join("data ?#%41&mode=rw/opencode"));
        let sessions = [OpencodeSession::new(&w.root, "ses_a", 100, TURNS)];
        write(&w, Format::Database, &sessions);
        let file = dir(&w).join("opencode.db");
        let state = || {
            let meta = std::fs::metadata(&file).unwrap();
            (names(dir(&w)), meta.modified().unwrap(), meta.len())
        };
        let before = state();
        assert_eq!(before.0, ["opencode.db"]);
        assert_eq!(unsupported(dir(&w)), None);
        let (found, _) = list(&w);
        assert_eq!(ids(&found), ["ses_a"]);
        let loaded = w.reader(Vec::new()).load(&found[0]).unwrap();
        assert_eq!(loaded.entries.len(), 2);
        assert_eq!(state(), before);
    }

    #[test]
    fn the_reader_sees_the_write_ahead_log_of_a_running_opencode() {
        let w = World::new();
        let file = dir(&w).join("opencode.db");
        // The connection stays open, so the data is only in the log.
        let db = fx::opencode_db(&file);
        db.execute_batch("PRAGMA wal_autocheckpoint = 0").unwrap();
        fx::insert_opencode(&db, &OpencodeSession::new(&w.root, "ses_a", 100, TURNS));
        let log = || std::fs::read(dir(&w).join("opencode.db-wal")).unwrap();
        let (names_before, log_before) = (names(dir(&w)), log());
        assert!(!log_before.is_empty());
        let (found, scan) = list(&w);
        assert_eq!(scan, Scan::default());
        assert_eq!(ids(&found), ["ses_a"]);
        assert_eq!((names(dir(&w)), log()), (names_before, log_before));
        // OpenCode can write after the read, and the next read sees it.
        fx::insert_opencode(&db, &OpencodeSession::new(&w.root, "ses_b", 200, TURNS));
        assert_eq!(ids(&list(&w).0), ["ses_b", "ses_a"]);
    }

    #[test]
    fn a_log_that_a_stopped_opencode_left_is_read() {
        let w = World::new();
        let live = w.base.join("live/opencode.db");
        let db = fx::opencode_db(&live);
        db.execute_batch("PRAGMA wal_autocheckpoint = 0").unwrap();
        fx::insert_opencode(&db, &OpencodeSession::new(&w.root, "ses_a", 100, TURNS));
        std::fs::create_dir_all(dir(&w)).unwrap();
        for name in names(&w.base.join("live")) {
            std::fs::copy(w.base.join("live").join(&name), dir(&w).join(&name)).unwrap();
        }
        let before = names(dir(&w));
        let (found, scan) = list(&w);
        assert_eq!(scan, Scan::default());
        assert_eq!(ids(&found), ["ses_a"]);
        assert_eq!(names(dir(&w)), before);
    }

    #[test]
    fn a_format_that_bdm_cannot_read_is_a_problem_and_the_files_still_show() {
        let w = World::new();
        write(
            &w,
            Format::Files,
            &[OpencodeSession::new(&w.root, "ses_files", 50, TURNS)],
        );
        assert_eq!(unsupported(dir(&w)), None);
        let file = dir(&w).join("opencode.db");
        std::fs::write(&file, "this is not a database, but a text of some length").unwrap();
        let other = dir(&w).join("opencode-dev.db");
        let db = fx::opencode_db(&other);
        db.execute_batch("ALTER TABLE part RENAME TO part_v9")
            .unwrap();
        drop(db);
        assert_eq!(
            unsupported(dir(&w)).unwrap(),
            "the SQLite database opencode-dev.db (no such table: part), \
             the SQLite database opencode.db (file is not a database)"
        );
        let (found, scan) = list(&w);
        assert_eq!(ids(&found), ["ses_files"]);
        let problems: Vec<String> = scan.problems.iter().map(ToString::to_string).collect();
        assert_eq!(problems.len(), 2, "{problems:?}");
        assert!(problems[0].ends_with("opencode-dev.db: no such table: part"));
        assert!(problems[1].ends_with("opencode.db: file is not a database"));
    }

    #[test]
    fn messages_only_in_the_newer_table_are_reported() {
        let w = World::new();
        let db = fx::opencode_db(&dir(&w).join("opencode.db"));
        fx::insert_opencode(&db, &OpencodeSession::new(&w.root, "ses_new", 100, &[]));
        let other = w.base.join("src/other");
        fx::insert_opencode(&db, &OpencodeSession::new(&other, "ses_other", 100, &[]));
        fx::insert_opencode(&db, &OpencodeSession::new(&w.root, "ses_a", 100, TURNS));
        for id in ["ses_new", "ses_other", "ses_a"] {
            db.execute(
                "INSERT INTO session_message VALUES (?1 || '-m', ?1, 'user', 1, '{}')",
                [id],
            )
            .unwrap();
        }
        drop(db);
        let (found, scan) = list(&w);
        assert_eq!(ids(&found), ["ses_a"]);
        assert_eq!(scan.problems.len(), 1);
        assert_eq!(
            scan.problems[0].reason,
            "1 sessions have their messages only in the newer table session_message"
        );
        let reason = unsupported(dir(&w)).unwrap();
        assert!(reason.contains("opencode.db (2 sessions have"), "{reason}");
    }

    #[test]
    fn the_first_storage_format_is_reported() {
        let w = World::new();
        assert_eq!(unsupported(dir(&w)), None);
        std::fs::create_dir_all(dir(&w).join("project/my-app/storage/session/info")).unwrap();
        assert_eq!(
            unsupported(dir(&w)).as_deref(),
            Some("the older storage format in project/")
        );
        // OpenCode copied the sessions to the next format.
        write(
            &w,
            Format::Files,
            &[OpencodeSession::new(&w.root, "ses_a", 50, TURNS)],
        );
        assert_eq!(unsupported(dir(&w)), None);
    }

    #[test]
    fn records_that_are_not_readable_do_not_stop_the_others() {
        for format in FORMATS {
            let w = World::new();
            let mut broken = OpencodeSession::new(&w.root, "ses_a", 100, TURNS);
            broken.push(
                "user",
                "",
                &[r#"{"type": nonsense}"#, &fx::opencode_text("Last", "")],
            );
            broken
                .messages
                .push((r#"{"role":"user""#.to_owned(), Vec::new()));
            let large = "x".repeat(LINE_LIMIT);
            broken.push("assistant", "", &[&fx::opencode_text(&large, "")]);
            let mut lost = OpencodeSession::new(&w.root, "ses_lost", 100, TURNS);
            lost.directory = String::new();
            let evil = OpencodeSession::new(&w.root, "not-a-session", 100, TURNS);
            write(&w, format, &[broken, lost, evil]);
            let reader = w.reader(Vec::new());
            let (found, scan) = reader.list(&Filter::default(), None);
            assert_eq!(ids(&found), ["ses_a"]);
            assert_eq!(scan.problems.len(), 1, "{:?}", scan.problems);
            assert!(
                scan.problems[0]
                    .reason
                    .starts_with("2 session records have no")
            );
            let loaded = reader.load(&found[0]).unwrap();
            let expected = SkippedLines {
                malformed: 1,
                too_long: 1,
                partial: true,
            };
            assert_eq!(loaded.skipped, expected, "{format:?}");
            assert_eq!(loaded.entries.len(), 3);
            assert_eq!(loaded.entries[2].text, "Last");
        }
    }

    #[test]
    fn a_deleted_session_is_an_error_of_the_load() {
        for format in FORMATS {
            let w = World::new();
            write(
                &w,
                format,
                &[OpencodeSession::new(&w.root, "ses_a", 100, TURNS)],
            );
            let reader = w.reader(Vec::new());
            let conversation = reader.find("ses_a").unwrap();
            match format {
                Format::Files => std::fs::remove_file(&conversation.file).unwrap(),
                Format::Database => {
                    let db = rusqlite::Connection::open(&conversation.file).unwrap();
                    db.execute("DELETE FROM session", []).unwrap();
                }
            }
            assert!(matches!(
                reader.load(&conversation),
                Err(HistoryError::Io { .. })
            ));
        }
    }

    #[test]
    fn a_session_id_cannot_leave_the_storage_directory() {
        assert!(is_session_id("ses_4a7f00112233AbCd"));
        for bad in ["", "abc", "ses/../x", "ses_..", "ses_a b", "ses_\u{1b}[2J"] {
            assert!(!is_session_id(bad), "{bad}");
            assert!(entries(Path::new("/x/opencode.db"), bad).is_err());
        }
    }
}

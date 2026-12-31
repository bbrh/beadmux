//! The reader of the SQLite database of OpenCode.
//!
//! The reader must not change the directory of OpenCode. SQLite makes the
//! files `-wal` and `-shm` when it opens a database in the WAL mode, also
//! for a read. Thus the reader opens the database in one of two ways:
//!
//! - Without a write-ahead log, the database file is complete. The reader
//!   opens it as `immutable`: SQLite takes no lock and makes no file. When
//!   the file changes during the read, the reader reads again.
//! - With a write-ahead log, for example while OpenCode runs, the newest
//!   data is in the log. The reader opens the database read-only, with a
//!   read-only `-shm` file (`readonly_shm`).

use std::collections::HashSet;
use std::ffi::OsString;
use std::fmt::Write as _;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use rusqlite::{Connection, OpenFlags, Row};

use super::json::{LINE_LIMIT, Millis};
use super::opencode::{Collector, Message, Part, SessionRow};

/// The number of reads of a database that changes during the read.
const TRIES: usize = 3;
/// [`LINE_LIMIT`] as a value of SQLite.
const DATA_LIMIT: i64 = LINE_LIMIT as i64;
/// The longest wait for a lock of OpenCode.
const BUSY_TIMEOUT: Duration = Duration::from_secs(1);

const SESSIONS: &str = "SELECT id, directory, parent_id, time_created, time_updated FROM session";
/// The order of OpenCode: the time, then the id. `?2` is the size limit.
const MESSAGES: &str = "SELECT id, CASE WHEN octet_length(data) <= ?2 THEN data END \
     FROM message WHERE session_id = ?1 ORDER BY time_created, id";
const PARTS: &str = "SELECT CASE WHEN octet_length(data) <= ?2 THEN data END \
     FROM part WHERE message_id = ?1 ORDER BY id";
/// The sessions with prompts and replies only in the table of the next
/// message format.
const NEWER: &str = "SELECT s.id FROM session s \
     WHERE EXISTS (SELECT 1 FROM session_message n \
         WHERE n.session_id = s.id AND n.type IN ('user', 'assistant')) \
     AND NOT EXISTS (SELECT 1 FROM message m WHERE m.session_id = s.id)";

/// The session records of the database, and the ids of the sessions with
/// messages only in the next format. The function reads no message. A
/// database without a table or a column that the reader needs is an error.
pub(crate) fn sessions(file: &Path) -> io::Result<(Vec<SessionRow>, HashSet<String>)> {
    read(file, |db| {
        db.prepare(MESSAGES)?;
        db.prepare(PARTS)?;
        let rows = db
            .prepare(SESSIONS)?
            .query_map([], |row| {
                Ok(SessionRow {
                    id: text(row, 0)?.unwrap_or_default(),
                    directory: text(row, 1)?,
                    parent: text(row, 2)?,
                    created: millis(row, 3)?,
                    updated: millis(row, 4)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        let has_newer: bool = db.query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_schema \
             WHERE type = 'table' AND name = 'session_message')",
            [],
            |row| row.get(0),
        )?;
        let newer = if has_newer {
            db.prepare(NEWER)?
                .query_map([], |row| Ok(text(row, 0)?.unwrap_or_default()))?
                .collect::<rusqlite::Result<_>>()?
        } else {
            HashSet::new()
        };
        Ok((rows, newer))
    })
}

/// Reads the messages of the session `id` into a collector of `new`.
pub(crate) fn messages(
    file: &Path,
    id: &str,
    new: impl Fn() -> Collector,
) -> io::Result<Collector> {
    let found = read(file, |db| {
        let mut collector = new();
        let known: bool = db.query_row(
            "SELECT EXISTS (SELECT 1 FROM session WHERE id = ?1)",
            [id],
            |row| row.get(0),
        )?;
        if !known {
            return Ok(None);
        }
        let mut messages = db.prepare(MESSAGES)?;
        let mut parts = db.prepare(PARTS)?;
        let mut rows = messages.query((id, DATA_LIMIT))?;
        while let Some(row) = rows.next()? {
            let Some(message) = parse::<Message>(row, 1, &mut collector)? else {
                continue;
            };
            let message_id = text(row, 0)?.unwrap_or_default();
            let mut found: Vec<Part> = Vec::new();
            let mut part_rows = parts.query((&message_id, DATA_LIMIT))?;
            while let Some(row) = part_rows.next()? {
                found.extend(parse::<Part>(row, 0, &mut collector)?);
            }
            if collector.add(&message, &found) {
                break;
            }
        }
        Ok(Some(collector))
    })?;
    found.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "the database does not have the session",
        )
    })
}

/// Parses the JSON data of a column. NULL: the data is over the limit.
fn parse<T: serde::de::DeserializeOwned>(
    row: &Row<'_>,
    column: usize,
    collector: &mut Collector,
) -> rusqlite::Result<Option<T>> {
    Ok(match row.get_ref(column)?.as_bytes_or_null() {
        Ok(Some(bytes)) => collector.parse(bytes),
        Ok(None) => {
            collector.skipped.too_long += 1;
            None
        }
        Err(_) => {
            collector.skipped.malformed += 1;
            None
        }
    })
}

/// A text column. A value of another type gives `None`.
fn text(row: &Row<'_>, column: usize) -> rusqlite::Result<Option<String>> {
    Ok(row.get_ref(column)?.as_str().ok().map(str::to_owned))
}

/// A time column. A value of another type gives no time.
fn millis(row: &Row<'_>, column: usize) -> rusqlite::Result<Millis> {
    Ok(Millis(row.get_ref(column)?.as_i64().ok()))
}

/// The state of the files of a database.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stamp {
    len: u64,
    modified: Option<SystemTime>,
    /// A write-ahead log or a rollback journal has data.
    log: bool,
}

impl Stamp {
    fn of(file: &Path) -> io::Result<Stamp> {
        let meta = std::fs::metadata(file)?;
        let has_data = |suffix: &str| {
            let mut path = OsString::from(file);
            path.push(suffix);
            std::fs::metadata(PathBuf::from(path)).is_ok_and(|meta| meta.len() > 0)
        };
        Ok(Stamp {
            len: meta.len(),
            modified: meta.modified().ok(),
            log: has_data("-wal") || has_data("-journal"),
        })
    }
}

/// Runs `job` with one consistent state of the database.
fn read<T>(file: &Path, job: impl Fn(&Connection) -> rusqlite::Result<T>) -> io::Result<T> {
    for _ in 0..TRIES {
        let before = Stamp::of(file)?;
        let result = connect(file, !before.log).and_then(|db| {
            // One transaction: all statements see the same state.
            let transaction = db.unchecked_transaction()?;
            job(&transaction)
        });
        let after = Stamp::of(file)?;
        let same_file = (before.len, before.modified) == (after.len, after.modified);
        match result {
            // SQLite gives a consistent state of a database with a log.
            Ok(value) if before.log || same_file => return Ok(value),
            Err(err) if before == after => return Err(io::Error::other(reason(&err))),
            _ => {}
        }
    }
    Err(io::Error::other(
        "OpenCode changed the database during the read. Try again",
    ))
}

fn connect(file: &Path, immutable: bool) -> rusqlite::Result<Connection> {
    let mut uri = String::from("file:");
    for byte in file.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~".contains(byte) {
            uri.push(char::from(*byte));
        } else {
            let _ = write!(uri, "%{byte:02X}");
        }
    }
    uri.push_str(if immutable {
        "?immutable=1"
    } else {
        "?mode=ro&readonly_shm=1"
    });
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
        | OpenFlags::SQLITE_OPEN_URI
        | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let db = Connection::open_with_flags(uri, flags)?;
    db.busy_timeout(BUSY_TIMEOUT)?;
    Ok(db)
}

/// The message of SQLite, without the text of the statement.
fn reason(err: &rusqlite::Error) -> String {
    match err {
        rusqlite::Error::SqlInputError { msg, .. } => msg.clone(),
        rusqlite::Error::SqliteFailure(_, Some(msg)) => msg.clone(),
        other => other.to_string(),
    }
}

//! File locks that order the starts of all `bdm` processes of one workspace
//! (ARCHITECTURE 8.10, risk 14).
//!
//! A start holds an exclusive lock on `<project data>/starts/<name>.lock`
//! from the selection of its session name until its record exists. Thus two
//! processes never select the same name. A resume, a forget and a worktree
//! removal also hold the name of their session, so only one operation
//! changes a session at a time. The file tells the purpose: `run <bead id>`
//! for a start or a resume, `remove` for a forget or a removal. A process
//! that stops releases its locks, so a file without a lock holds no name.
//! While a start tests its bead and selects its name, it holds
//! `<project data>/starts/select`, so that this test and the name lock are
//! one step for all processes.
//!
//! A worktree start holds `<project data>/worktree.lock` while it selects
//! the branch and runs `git worktree add`, so two starts do not select the
//! same branch. A worktree removal holds it while git removes the worktree
//! and its branch.
//!
//! A send of a follow-up prompt holds `<data>/sessions/<name>/send.lock` for
//! the status check, the paste and `Enter` ([`SendLock`]). The file keeps the
//! time of the last send.
//!
//! The locks are `flock` locks. They are not shared between two open files,
//! also in one process. A child process that another thread starts has a
//! copy of the open files for a short time, also of the files with
//! close-on-exec. Thus a released lock can stay for some hundred
//! microseconds (seen on macOS). A busy try tries again for
//! [`BUSY_RETRY`] before it gives up. When the holder releases the name in
//! this time, the try also gives up, because the session of the holder has
//! the name. All functions block the thread: the runtime calls them with
//! [`crate::fsutil::blocking`].

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{ErrorKind, Read, Seek, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};

use crate::error::{Result, io_err};

/// The extension of the lock file of a session name.
const NAME_LOCK_EXT: &str = "lock";
/// The lock file of the name selection. It has no extension, so it is not
/// a name lock file.
const SELECT_FILE: &str = "select";
/// The start of the content of a name lock file of a start or a resume.
const RUN_PREFIX: &str = "run ";
/// The content of a name lock file of a forget or a removal.
const REMOVE: &str = "remove";
/// How long a busy try tries again. A real holder holds a lock for much
/// longer.
const BUSY_RETRY: Duration = Duration::from_millis(100);
/// The time between two tries of a busy lock.
const BUSY_PAUSE: Duration = Duration::from_millis(5);

/// Why an operation holds a session name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Purpose {
    /// A start or a resume: a session of the bead runs after it. The bead id
    /// is empty for a project session.
    Run(String),
    /// A forget or a worktree removal: the session goes away.
    Remove,
}

/// An exclusive lock on a file. Drop releases the lock.
#[derive(Debug)]
pub(crate) struct FileLock {
    _file: File,
}

/// Waits for an exclusive lock on `path`. Makes the file and its directory.
pub(crate) fn lock(path: &Path) -> Result<FileLock> {
    let file = open_lock_file(path)?;
    loop {
        match file.lock() {
            Ok(()) => return Ok(FileLock { _file: file }),
            Err(err) if err.kind() == ErrorKind::Interrupted => {}
            Err(err) => return Err(io_err("lock", path)(err)),
        }
    }
}

/// Waits at most `longest` for an exclusive lock on `path`. `None`: the lock
/// stays busy. Makes the file and its directory.
pub(crate) fn lock_within(path: &Path, longest: Duration) -> Result<Option<FileLock>> {
    let file = open_lock_file(path)?;
    let locked = try_lock(&file, Mode::Exclusive, longest).map_err(io_err("lock", path))?;
    Ok(locked.then_some(FileLock { _file: file }))
}

/// Waits for the selection lock in the directory of the name lock files.
pub(super) fn lock_selection(dir: &Path) -> Result<FileLock> {
    lock(&dir.join(SELECT_FILE))
}

/// A session name that a start holds. Drop releases the name and keeps the
/// file. [`NameLock::release`] also removes the file.
#[derive(Debug)]
pub(super) struct NameLock {
    name: String,
    path: PathBuf,
    _file: File,
}

impl NameLock {
    /// The session name.
    pub(super) fn name(&self) -> &str {
        &self.name
    }

    /// Removes the file, then releases the lock.
    pub(super) fn release(self) -> Result<()> {
        match fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
            Err(err) => Err(io_err("delete", &self.path)(err)),
        }
    }
}

/// The lock of one send to a session. Drop releases the lock and keeps the
/// file with the time of the last send.
#[derive(Debug)]
pub(super) struct SendLock {
    path: PathBuf,
    file: File,
    last_send: Option<DateTime<Utc>>,
}

impl SendLock {
    /// The time of the last send to the session.
    pub(super) fn last_send(&self) -> Option<DateTime<Utc>> {
        self.last_send
    }

    /// Writes the time of this send for the next holder.
    pub(super) fn record_send(&mut self, at: DateTime<Utc>) -> Result<()> {
        let path = &self.path;
        self.file.set_len(0).map_err(io_err("truncate", path))?;
        self.file.rewind().map_err(io_err("write", path))?;
        self.file
            .write_all(at.to_rfc3339().as_bytes())
            .map_err(io_err("write", path))?;
        self.last_send = Some(at);
        Ok(())
    }
}

/// Takes the send lock `path`. Waits for another holder for at most `limit`,
/// then gives `None`. A content that is not a time counts as no last send.
pub(super) fn lock_send(path: &Path, limit: Duration) -> Result<Option<SendLock>> {
    let mut file = open_lock_file(path)?;
    if !try_lock(&file, Mode::Exclusive, limit).map_err(io_err("lock", path))? {
        return Ok(None);
    }
    let mut content = Vec::new();
    file.read_to_end(&mut content)
        .map_err(io_err("read", path))?;
    let last_send = std::str::from_utf8(&content)
        .ok()
        .and_then(|text| DateTime::parse_from_rfc3339(text).ok())
        .map(|at| at.with_timezone(&Utc));
    Ok(Some(SendLock {
        path: path.to_owned(),
        file,
        last_send,
    }))
}

/// Takes the session name `name` in `dir` for `purpose`. Gives `None` when
/// another operation holds the name.
pub(super) fn try_reserve(dir: &Path, name: &str, purpose: Purpose) -> Result<Option<NameLock>> {
    let path = name_lock_path(dir, name);
    let mut file = open_lock_file(&path)?;
    if !try_lock(&file, Mode::Exclusive, BUSY_RETRY).map_err(io_err("lock", &path))? {
        return Ok(None);
    }
    // A holder that releases the name during the busy try removes the file.
    // Its session uses the name now, so the lock on the old file holds
    // nothing.
    if !is_current(&file, &path).map_err(io_err("read the metadata of", &path))? {
        return Ok(None);
    }
    let content = match purpose {
        Purpose::Run(bead_id) => format!("{RUN_PREFIX}{bead_id}"),
        Purpose::Remove => REMOVE.to_owned(),
    };
    file.set_len(0).map_err(io_err("truncate", &path))?;
    file.write_all(content.as_bytes())
        .map_err(io_err("write", &path))?;
    Ok(Some(NameLock {
        name: name.to_owned(),
        path,
        _file: file,
    }))
}

/// The session names in `dir` that starts and resumes hold now, with their
/// bead ids. A shared lock tests each file, so two tests do not see each
/// other as a holder.
pub(super) fn held(dir: &Path) -> Result<Vec<(String, String)>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(io_err("read", dir)(err)),
    };
    let mut out = Vec::new();
    for path in entries.flatten().map(|entry| entry.path()) {
        if path.extension().and_then(|ext| ext.to_str()) != Some(NAME_LOCK_EXT) {
            continue;
        }
        let Some(name) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        // A file that a release removed in the meantime holds no name.
        let Ok(mut file) = File::open(&path) else {
            continue;
        };
        if try_lock(&file, Mode::Shared, BUSY_RETRY).map_err(io_err("lock", &path))? {
            continue;
        }
        let mut content = String::new();
        file.read_to_string(&mut content)
            .map_err(io_err("read", &path))?;
        if let Some(bead_id) = content.strip_prefix(RUN_PREFIX) {
            out.push((name.to_owned(), bead_id.to_owned()));
        }
    }
    Ok(out)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Shared,
    Exclusive,
}

/// Tries to lock `file` for `longest`. Gives `false` when the lock stays
/// busy.
fn try_lock(file: &File, mode: Mode, longest: Duration) -> std::io::Result<bool> {
    let deadline = Instant::now() + longest;
    loop {
        let result = match mode {
            Mode::Shared => file.try_lock_shared(),
            Mode::Exclusive => file.try_lock(),
        };
        match result {
            Ok(()) => return Ok(true),
            Err(TryLockError::WouldBlock) if Instant::now() >= deadline => return Ok(false),
            Err(TryLockError::WouldBlock) => std::thread::sleep(BUSY_PAUSE),
            Err(TryLockError::Error(err)) => return Err(err),
        }
    }
}

/// Tells whether `path` still names the open `file`.
fn is_current(file: &File, path: &Path) -> std::io::Result<bool> {
    let open = file.metadata()?;
    match fs::metadata(path) {
        Ok(now) => Ok(now.dev() == open.dev() && now.ino() == open.ino()),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err),
    }
}

fn name_lock_path(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{name}.{NAME_LOCK_EXT}"))
}

fn open_lock_file(path: &Path) -> Result<File> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(io_err("create directory", dir))?;
    }
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)
        .map_err(io_err("open", path))
}

#[cfg(test)]
mod tests {
    use beadmux_testutil::until_free;

    use super::*;

    #[test]
    fn a_lock_on_a_removed_file_is_not_current() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bdm-x.lock");
        let file = open_lock_file(&path).unwrap();
        assert!(is_current(&file, &path).unwrap());
        fs::remove_file(&path).unwrap();
        assert!(!is_current(&file, &path).unwrap());
        // A new file with the same path is a different file.
        let new = open_lock_file(&path).unwrap();
        assert!(!is_current(&file, &path).unwrap());
        assert!(is_current(&new, &path).unwrap());
    }

    #[test]
    fn a_release_during_the_busy_try_keeps_the_name_taken() {
        let dir = tempfile::tempdir().unwrap();
        let starts = dir.path().join("starts");
        let first = try_reserve(&starts, "bdm-x", Purpose::Run("x".to_owned()))
            .unwrap()
            .unwrap();
        // The release comes while the second try waits (BUSY_RETRY is 100 ms).
        let releaser = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(40));
            first.release().unwrap();
        });
        let second = try_reserve(&starts, "bdm-x", Purpose::Run("x".to_owned())).unwrap();
        releaser.join().unwrap();
        assert!(second.is_none());
        // A try after the release gets the name.
        assert!(
            try_reserve(&starts, "bdm-x", Purpose::Run("x".to_owned()))
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn a_name_has_one_holder_until_its_release() {
        let dir = tempfile::tempdir().unwrap();
        let starts = dir.path().join("starts");
        assert!(held(&starts).unwrap().is_empty());

        let first = try_reserve(&starts, "bdm-x", Purpose::Run("x".to_owned()))
            .unwrap()
            .unwrap();
        assert_eq!(first.name(), "bdm-x");
        // A second open file does not get the lock, also in one process.
        assert!(
            try_reserve(&starts, "bdm-x", Purpose::Remove)
                .unwrap()
                .is_none()
        );
        let other = try_reserve(&starts, "bdm-y", Purpose::Run("y".to_owned()))
            .unwrap()
            .unwrap();
        // The selection lock is not a name, and a removal starts no session.
        let selection = lock_selection(&starts).unwrap();
        let removal = try_reserve(&starts, "bdm-z", Purpose::Remove)
            .unwrap()
            .unwrap();
        let mut names = held(&starts).unwrap();
        drop(selection);
        drop(removal);
        names.sort();
        assert_eq!(
            names,
            vec![
                ("bdm-x".to_owned(), "x".to_owned()),
                ("bdm-y".to_owned(), "y".to_owned())
            ]
        );

        // Drop releases the name and keeps the file.
        drop(other);
        assert!(starts.join("bdm-y.lock").exists());
        until_free(|| (held(&starts).unwrap().len() == 1).then_some(()));
        let again =
            until_free(|| try_reserve(&starts, "bdm-y", Purpose::Run("y.2".to_owned())).unwrap());
        assert_eq!(
            fs::read_to_string(starts.join("bdm-y.lock")).unwrap(),
            "run y.2"
        );
        drop(again);

        first.release().unwrap();
        assert!(!starts.join("bdm-x.lock").exists());
        assert!(
            try_reserve(&starts, "bdm-x", Purpose::Run("x".to_owned()))
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn a_send_lock_has_one_holder_and_keeps_the_time_of_the_last_send() {
        // Another test can start a child that has a copy of a released lock
        // for a short time, so each expected success has a long limit.
        const LONG: Duration = Duration::from_secs(5);
        const SHORT: Duration = Duration::from_millis(50);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bdm-x/send.lock");
        let mut first = lock_send(&path, LONG).unwrap().unwrap();
        assert_eq!(first.last_send(), None);
        assert!(lock_send(&path, SHORT).unwrap().is_none());

        let at = Utc::now();
        first
            .record_send(at - chrono::TimeDelta::seconds(9))
            .unwrap();
        first.record_send(at).unwrap();
        // The second send waits for the first one.
        let releaser = std::thread::spawn(move || {
            std::thread::sleep(SHORT);
            drop(first);
        });
        let second = lock_send(&path, LONG).unwrap().unwrap();
        releaser.join().unwrap();
        assert_eq!(second.last_send(), Some(at));
        drop(second);

        fs::write(&path, b"no time \xff").unwrap();
        let third = lock_send(&path, LONG).unwrap().unwrap();
        assert_eq!(third.last_send(), None);
    }

    #[test]
    fn a_file_lock_waits_for_its_holder() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("p/worktree.lock");
        let first = lock(&path).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let waiter = {
            let path = path.clone();
            std::thread::spawn(move || {
                let second = lock(&path).unwrap();
                tx.send(()).unwrap();
                drop(second);
            })
        };
        let wait = std::time::Duration::from_millis(100);
        assert!(rx.recv_timeout(wait).is_err(), "the lock has two holders");
        drop(first);
        rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        waiter.join().unwrap();
    }
}

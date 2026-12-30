//! The files of the capacity.
//!
//! `<data>/capacity/<provider>.json` has the last read of one provider. A
//! reader needs no lock, because each write replaces the file. The locks and
//! the state of the recorder are in another directory
//! ([`Paths::capacity_work_dir`]): read access is sufficient to hold a lock,
//! and a sandboxed agent can get read access to the first directory.

use std::fs::{File, OpenOptions, TryLockError};
use std::os::unix::fs::OpenOptionsExt as _;

use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};

use super::{Provider, Reason, WindowKind};
use crate::error::{CoreError, Result, io_err};
use crate::fsutil::{create_private_dir, read_optional, write_private_json};
use crate::paths::Paths;

const FORMAT: u32 = 1;

/// The last read of one provider.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct Record {
    pub checked_at: Option<DateTime<Utc>>,
    /// Why the last read gave no sample.
    pub problem: Option<Reason>,
    /// The last good sample.
    pub sample: Option<Sample>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct Sample {
    /// `None` when no window has a time.
    pub observed_at: Option<DateTime<Utc>>,
    pub ordinary_usage_allowed: Option<bool>,
    pub limits: Vec<CachedLimit>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct CachedLimit {
    pub id: String,
    pub name: String,
    pub reached: bool,
    pub windows: Vec<CachedWindow>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct CachedWindow {
    pub kind: WindowKind,
    /// The time of the observation. For an undated window, the time of the
    /// record: the observation is not later.
    pub observed_at: DateTime<Utc>,
    /// The time of the observation is not known.
    #[serde(default)]
    pub undated: bool,
    pub used_percent: f64,
    pub duration_minutes: Option<u64>,
    pub resets_at: Option<DateTime<Utc>>,
}

impl CachedWindow {
    /// True when the window ended before `now`. Without a reset time, it
    /// ended at the latest one duration after the observation.
    pub fn ended(&self, now: DateTime<Utc>) -> bool {
        let longest = || {
            let minutes = i64::try_from(self.duration_minutes?).ok()?;
            self.observed_at
                .checked_add_signed(TimeDelta::try_minutes(minutes)?)
        };
        self.resets_at
            .or_else(longest)
            .is_some_and(|end| end <= now)
    }
}

#[derive(Serialize, Deserialize)]
struct Stored {
    format: u32,
    #[serde(flatten)]
    record: Record,
}

/// `Ok(None)`: no file.
pub(super) fn load(
    paths: &Paths,
    provider: Provider,
) -> std::result::Result<Option<Record>, Reason> {
    let bytes = read_optional(&paths.capacity_file(provider.id()));
    let Some(bytes) = bytes.map_err(|_| Reason::CacheUnreadable)? else {
        return Ok(None);
    };
    match serde_json::from_slice::<Stored>(&bytes) {
        Ok(stored) if stored.format == FORMAT => Ok(Some(stored.record)),
        _ => Err(Reason::CacheUnreadable),
    }
}

/// The caller holds the lock of the provider.
pub(super) fn store(paths: &Paths, provider: Provider, record: Record) -> Result<()> {
    let stored = Stored {
        format: FORMAT,
        record,
    };
    // Without a sync: a damaged file counts as no record, and the provider gives
    // the values again.
    write_private_json(&paths.capacity_file(provider.id()), &stored, false)
}

/// Fails when this process cannot store limits, for example in the sandbox of
/// an agent. A test file is the check, because the sandbox of macOS decides at
/// the write. In the sandbox of Claude Code on Linux, a program can make files
/// next to this directory, and they are lost after the command. Thus the other
/// directories tell nothing.
pub(super) fn check_writable(paths: &Paths) -> Result<()> {
    let dir = paths.capacity_dir();
    create_private_dir(&dir)?;
    tempfile::NamedTempFile::new_in(&dir)
        .map(drop)
        .map_err(io_err("write in", dir))
}

/// Opens the lock file of the writers of one provider.
pub(super) fn open_lock(paths: &Paths, provider: Provider) -> Result<File> {
    let dir = paths.capacity_work_dir();
    create_private_dir(&dir)?;
    let path = dir.join(format!("{}.lock", provider.id()));
    OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(&path)
        .map_err(io_err("open", path))
}

/// Takes the lock when it is free. It stays until `file` closes.
pub(super) fn try_lock(paths: &Paths, file: &File) -> Result<bool> {
    match file.try_lock() {
        Ok(()) => Ok(true),
        Err(TryLockError::WouldBlock) => Ok(false),
        Err(TryLockError::Error(source)) => Err(CoreError::Io {
            op: "lock",
            path: paths.capacity_work_dir(),
            source,
        }),
    }
}

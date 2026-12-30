//! The file with the counts: `<data>/usage/usage.json`.
//!
//! The file has the form `{ "version": 1, "days": { "2026-12-30": {
//! "agent.start": 2, "tree.sort": 0 } } }`. A day is in the file when `bdm` ran
//! for the operator on this day with the collection on. The day then has each
//! feature that this `bdm` can count, also with a zero. So the file itself tells
//! the difference:
//!
//! - A zero: `bdm` measured the feature, and the operator did not use it.
//! - No entry: `bdm` did not measure it. The collection was off, `bdm` did not
//!   run, or this `bdm` did not have the feature.

use std::collections::BTreeMap;
use std::fs::{self, DirBuilder, Permissions};
use std::io::ErrorKind;
use std::ops::RangeInclusive;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::PathBuf;
use std::time::Duration;

use chrono::NaiveDate;
use serde::{Deserialize, Serialize};

use super::catalog::Feature;
use super::recorder::Pending;
use crate::error::{CoreError, io_err};
use crate::fsutil::{is_temp_name, read_optional, remove_optional, write_private_unsynced};
use crate::paths::Paths;
use crate::runtime::locks::{FileLock, lock_within};

/// The version of the usage file that this program writes.
pub const USAGE_VERSION: u32 = 1;
/// The number of measured days that the file keeps. A new day removes the
/// oldest one. The number does not use the date of today, so a wrong clock
/// cannot remove all days.
pub const KEPT_DAYS: usize = 366;

const DATA_FILE: &str = "usage.json";
/// The counts up to the last save before the present measured day. A save does
/// not wait for the disk, because a slow disk would lose the count of a short
/// command, so a power loss can damage [`DATA_FILE`]. This copy limits the loss
/// to the counts of one day.
const BACKUP_FILE: &str = "usage.json.backup";
/// The last file that `bdm` could not read.
const DAMAGED_FILE: &str = "usage.json.damaged";
const LOCK_FILE: &str = "usage.lock";
/// The longest wait for another process. A holder needs some milliseconds.
const LOCK_WAIT: Duration = Duration::from_millis(250);
/// The longest id of a feature.
const MAX_ID: usize = 64;

/// Why the usage data cannot be read, written or cleared.
#[derive(Debug, thiserror::Error)]
pub enum UsageError {
    /// A file operation failed, or the file is damaged ([`CoreError::Json`]).
    #[error(transparent)]
    File(#[from] CoreError),
    /// A newer `bdm` wrote the file. This program does not change it.
    #[error(
        "{} has the version {found}, and this bdm knows only {USAGE_VERSION}: use a newer bdm",
        path.display()
    )]
    Version {
        /// The file.
        path: PathBuf,
        /// The version in the file.
        found: u32,
    },
    /// Another process held the lock for too long.
    #[error("another process uses {}", path.display())]
    Busy {
        /// The lock file.
        path: PathBuf,
    },
}

type Result<T, E = UsageError> = std::result::Result<T, E>;

/// The id of a feature in the file. A newer `bdm` can have more features, so an
/// unknown id is valid, but a different text is not.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
struct FeatureId(String);

impl TryFrom<String> for FeatureId {
    type Error = &'static str;

    fn try_from(id: String) -> Result<Self, Self::Error> {
        if is_feature_id(&id) {
            Ok(Self(id))
        } else {
            Err("the id of a feature is not valid")
        }
    }
}

impl From<FeatureId> for String {
    fn from(id: FeatureId) -> Self {
        id.0
    }
}

pub(super) fn is_feature_id(id: &str) -> bool {
    let valid = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'.';
    !id.is_empty() && id.len() <= MAX_ID && id.bytes().all(valid)
}

/// The counts of all measured days.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UsageData {
    version: u32,
    days: BTreeMap<NaiveDate, BTreeMap<FeatureId, u64>>,
}

/// The use of one feature in a period.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FeatureUse {
    /// The days on which `bdm` measured the feature. 0: nothing is known, and
    /// `uses` is not a measured zero.
    pub measured_days: usize,
    /// The days with one use or more.
    pub active_days: usize,
    /// All uses.
    pub uses: u64,
    /// The last day with a use.
    pub last_used: Option<NaiveDate>,
}

impl UsageData {
    fn empty() -> Self {
        Self {
            version: USAGE_VERSION,
            days: BTreeMap::new(),
        }
    }

    /// The measured days, the oldest first. Another day is a gap: `bdm` did not
    /// run, or the collection was off.
    pub fn measured_days(&self) -> impl Iterator<Item = NaiveDate> + '_ {
        self.days.keys().copied()
    }

    /// The use of `feature` in `period`. Both ends are in the period.
    pub fn feature_use(&self, feature: Feature, period: &RangeInclusive<NaiveDate>) -> FeatureUse {
        let key = FeatureId(feature.id().to_owned());
        let mut out = FeatureUse::default();
        for (day, counts) in &self.days {
            let Some(&uses) = counts.get(&key).filter(|_| period.contains(day)) else {
                continue;
            };
            out.measured_days += 1;
            if uses > 0 {
                out.active_days += 1;
                out.uses = out.uses.saturating_add(uses);
                out.last_used = Some(*day);
            }
        }
        out
    }

    /// Marks `today` as measured and adds `uses`. Returns `false` when nothing
    /// changed.
    fn add(&mut self, today: NaiveDate, uses: &Pending) -> bool {
        let mut changed = false;
        let mut days: Vec<NaiveDate> = uses.keys().map(|(day, _)| *day).collect();
        days.push(today);
        days.dedup();
        for day in days {
            let counts = self.days.entry(day).or_default();
            for feature in Feature::ALL {
                let key = FeatureId(feature.id().to_owned());
                counts.entry(key).or_insert_with(|| {
                    changed = true;
                    0
                });
            }
        }
        for ((day, feature), count) in uses {
            let key = FeatureId(feature.id().to_owned());
            let total = self.days.entry(*day).or_default().entry(key).or_default();
            *total = total.saturating_add(*count);
            changed = true;
        }
        while self.days.len() > KEPT_DAYS {
            self.days.pop_first();
        }
        changed
    }
}

/// The usage data of the user on this machine, for all projects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageStore {
    dir: PathBuf,
}

impl UsageStore {
    /// The store in the data directory of `paths`. It makes no file.
    pub fn new(paths: &Paths) -> Self {
        Self {
            dir: paths.usage_dir(),
        }
    }

    /// Reads the counts. `None`: there is no data. A damaged file gives
    /// [`CoreError::Json`]. The next save keeps a copy of it and continues with
    /// the backup.
    pub fn load(&self) -> Result<Option<UsageData>> {
        // A save that did not end can leave only the backup.
        match self.read(DATA_FILE)? {
            None => self.read(BACKUP_FILE),
            data => Ok(data),
        }
    }

    fn read(&self, name: &str) -> Result<Option<UsageData>> {
        #[derive(Deserialize)]
        struct Version {
            version: u32,
        }
        let path = self.dir.join(name);
        let Some(bytes) = read_optional(&path)? else {
            return Ok(None);
        };
        let damaged = |source| CoreError::Json {
            path: path.clone(),
            source,
        };
        let Version { version } = serde_json::from_slice(&bytes).map_err(damaged)?;
        if version > USAGE_VERSION {
            let found = version;
            return Err(UsageError::Version { path, found });
        }
        Ok(Some(serde_json::from_slice(&bytes).map_err(damaged)?))
    }

    /// If there is something for [`UsageStore::reset`] to remove.
    pub fn has_data(&self) -> Result<bool> {
        for name in [BACKUP_FILE, DATA_FILE, DAMAGED_FILE] {
            let path = self.dir.join(name);
            if path.try_exists().map_err(io_err("read", &path))? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Removes all counts and all measured days, also the backup, a damaged file
    /// and the file of a newer `bdm`. The measurement starts again at the next save.
    /// Returns `false` when there was no data. It does not change the setting.
    pub fn reset(&self) -> Result<bool> {
        if !self.dir.try_exists().map_err(io_err("read", &self.dir))? {
            return Ok(false);
        }
        let _lock = self.lock()?;
        let had_data = self.has_data()?;
        // The backup goes first: a reset that stops here must not bring it back.
        for name in [BACKUP_FILE, DATA_FILE, DAMAGED_FILE] {
            remove_optional(&self.dir.join(name))?;
        }
        self.remove_temp_files()?;
        Ok(had_data)
    }

    /// Adds `uses` and marks `today` as measured, in one step for all
    /// processes. It writes nothing when the file has it all.
    pub(super) fn save(&self, today: NaiveDate, uses: &Pending) -> Result<()> {
        if uses.is_empty()
            && let Ok(Some(mut data)) = self.load()
            && !data.add(today, uses)
        {
            return Ok(());
        }
        self.make_dir()?;
        let _lock = self.lock()?;
        self.remove_temp_files()?;
        let path = self.dir.join(DATA_FILE);
        let rename_to = |name| {
            let new = self.dir.join(name);
            fs::rename(&path, new).map_err(io_err("rename", &path))
        };
        let mut data = match self.read(DATA_FILE) {
            Ok(Some(data)) => {
                if !data.days.contains_key(&today) {
                    rename_to(BACKUP_FILE)?;
                }
                data
            }
            Ok(None) => self.backup()?,
            Err(UsageError::File(error @ CoreError::Json { .. })) => {
                tracing::warn!(%error, "bdm continues with the backup of the usage counts");
                rename_to(DAMAGED_FILE)?;
                self.backup()?
            }
            Err(error) => return Err(error),
        };
        data.add(today, uses);
        let bytes = serde_json::to_vec(&data).map_err(|source| CoreError::Json {
            path: path.clone(),
            source,
        })?;
        Ok(write_private_unsynced(&path, &bytes)?)
    }

    /// The counts of the backup. Without a backup, or with a damaged one, the
    /// measurement starts again.
    fn backup(&self) -> Result<UsageData> {
        match self.read(BACKUP_FILE) {
            Ok(data) => Ok(data.unwrap_or_else(UsageData::empty)),
            Err(UsageError::File(error @ CoreError::Json { .. })) => {
                tracing::warn!(%error, "bdm starts the usage counts again");
                Ok(UsageData::empty())
            }
            Err(error) => Err(error),
        }
    }

    fn lock(&self) -> Result<FileLock> {
        let path = self.dir.join(LOCK_FILE);
        lock_within(&path, LOCK_WAIT)?.ok_or(UsageError::Busy { path })
    }

    /// Makes the directory. Only the user can open it.
    fn make_dir(&self) -> Result<()> {
        let dir = &self.dir;
        if let Some(parent) = dir.parent() {
            fs::create_dir_all(parent).map_err(io_err("create directory", parent))?;
        }
        match DirBuilder::new().mode(0o700).create(dir) {
            Err(error) if error.kind() != ErrorKind::AlreadyExists => {
                return Err(io_err("create directory", dir)(error).into());
            }
            _ => {}
        }
        let meta = fs::metadata(dir).map_err(io_err("read the metadata of", dir))?;
        if meta.permissions().mode() & 0o777 != 0o700 {
            fs::set_permissions(dir, Permissions::from_mode(0o700))
                .map_err(io_err("change the mode of", dir))?;
        }
        Ok(())
    }

    /// Removes the files of writes that did not end. The caller holds the lock,
    /// so no write runs.
    fn remove_temp_files(&self) -> Result<()> {
        for entry in fs::read_dir(&self.dir).map_err(io_err("read", &self.dir))? {
            let entry = entry.map_err(io_err("read", &self.dir))?;
            if entry.file_name().to_str().is_some_and(is_temp_name) {
                remove_optional(&entry.path())?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;

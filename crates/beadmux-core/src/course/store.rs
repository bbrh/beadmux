//! The library and the snapshots of a project.
//!
//! - `<data>/projects/<hash>/courses/library.json`: the saved courses, the
//!   recent definitions and the navpoint library.
//! - `<data>/projects/<hash>/voyages/<id>/start.json`: the snapshot of one
//!   start. `bdm` writes it one time. The runner keeps the attempts in other
//!   files of the directory.
//!
//! As the queue, a write takes an exclusive lock, reads the file, changes the
//! record and renames a temporary file. Only the operator can write.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::check::{CheckedStart, StartInputs, accept};
use super::model::{Course, NavpointDef};
use super::{CourseError, Result, examples};
use crate::delegate::run::{lock, off_thread, read_versioned, write_record};
use crate::delegate::{DelegateError, StepCaller};
use crate::error::io_err;
use crate::paths::Paths;

/// The version of the library that this program writes. A new field, a new
/// fact or a new response needs a new version.
pub const LIBRARY_VERSION: u32 = 1;
/// The version of a snapshot that this program writes.
pub const SNAPSHOT_VERSION: u32 = 1;
/// The number of recent definitions that the library keeps.
pub const RECENT_MAX: usize = 20;

const LIBRARY_FILE: &str = "library.json";
const LIBRARY_LOCK: &str = "library.lock";
const SNAPSHOT_FILE: &str = "start.json";
const VOYAGE_PREFIX: &str = "voyage-";
const VOYAGE_HEX: usize = 12;

/// The definition of a course that started. It has no link to its voyage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecentCourse {
    /// The definition.
    pub course: Course,
    /// The time of the last start.
    pub started_at: DateTime<Utc>,
}

/// The library of one project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Library {
    /// The version of the record ([`LIBRARY_VERSION`]).
    pub version: u32,
    /// The saved courses. The names are unique.
    pub courses: Vec<Course>,
    /// The definitions of the last starts, the newest first.
    pub recent: Vec<RecentCourse>,
    /// The variants of the operator. The names are unique.
    pub navpoints: Vec<NavpointDef>,
}

impl Default for Library {
    fn default() -> Self {
        Self {
            version: LIBRARY_VERSION,
            courses: Vec::new(),
            recent: Vec::new(),
            navpoints: Vec::new(),
        }
    }
}

/// The course and the values of one start. `bdm` never changes it. It holds no
/// permission.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StartSnapshot {
    /// The version of the record ([`SNAPSHOT_VERSION`]).
    pub version: u32,
    /// The id of the voyage.
    pub id: String,
    /// The time of the start.
    pub started_at: DateTime<Utc>,
    /// The definition.
    pub course: Course,
    /// The values of the start.
    pub inputs: StartInputs,
}

impl StartSnapshot {
    /// A copy of the definition for a new start. The new start must give each
    /// fact of [`Course::starts_with`] again.
    pub fn reuse(&self) -> Course {
        self.course.clone()
    }
}

/// An entry of the library with a unique name.
trait Named: Clone + PartialEq {
    fn name(&self) -> &str;
    /// True for a name that `bdm` uses for its own entries.
    fn is_reserved(name: &str) -> bool;
}

impl Named for Course {
    fn name(&self) -> &str {
        &self.name
    }

    fn is_reserved(name: &str) -> bool {
        examples::all().iter().any(|course| course.name == name)
    }
}

impl Named for NavpointDef {
    fn name(&self) -> &str {
        &self.name
    }

    fn is_reserved(name: &str) -> bool {
        Self::built_in().iter().any(|def| def.name == name)
    }
}

/// The courses of one project.
#[derive(Debug, Clone)]
pub struct CourseStore {
    library: PathBuf,
    voyages: PathBuf,
    pub(super) runs: crate::delegate::RunStore,
}

impl CourseStore {
    /// The store of the project of `workspace`.
    pub fn for_workspace(paths: &Paths, workspace: &Path) -> Self {
        Self {
            library: paths.courses_dir(workspace),
            voyages: paths.voyages_dir(workspace),
            runs: crate::delegate::RunStore::for_workspace(paths, workspace),
        }
    }

    /// The library file.
    pub fn library_file(&self) -> PathBuf {
        self.library.join(LIBRARY_FILE)
    }

    /// The directory of the voyage `id`.
    pub fn voyage_dir(&self, id: &str) -> Result<PathBuf> {
        if is_valid_voyage_id(id) {
            Ok(self.voyages.join(id))
        } else {
            Err(CourseError::InvalidVoyageId(id.to_owned()))
        }
    }

    /// Reads the library. A missing file gives an empty library.
    pub fn load(&self) -> Result<Library> {
        let library = read_versioned(&self.library_file(), LIBRARY_VERSION)?;
        Ok(library.unwrap_or_default())
    }

    /// Saves a course. `seen` is the entry that the operator edited, or `None`
    /// for a new entry. When the entry is not `seen` any more, nothing
    /// changes, so an edit cannot remove the edit of another process.
    pub fn save_course(
        &self,
        caller: &StepCaller,
        course: &Course,
        seen: Option<&Course>,
    ) -> Result<()> {
        check_operator(caller)?;
        accept(
            || format!("the workflow {:?}", course.name),
            course.problems(),
        )?;
        self.update(|library| put(&mut library.courses, course, seen))
    }

    /// Removes the saved course `seen`.
    pub fn remove_course(&self, caller: &StepCaller, seen: &Course) -> Result<()> {
        check_operator(caller)?;
        self.update(|library| take(&mut library.courses, seen))
    }

    /// Saves a variant in the navpoint library, as
    /// [`CourseStore::save_course`]. The courses have copies, so they do not
    /// change.
    pub fn save_navpoint(
        &self,
        caller: &StepCaller,
        def: &NavpointDef,
        seen: Option<&NavpointDef>,
    ) -> Result<()> {
        check_operator(caller)?;
        accept(|| format!("the step {:?}", def.name), def.problems())?;
        self.update(|library| put(&mut library.navpoints, def, seen))
    }

    /// Removes the variant `seen`.
    pub fn remove_navpoint(&self, caller: &StepCaller, seen: &NavpointDef) -> Result<()> {
        check_operator(caller)?;
        self.update(|library| take(&mut library.navpoints, seen))
    }

    /// Writes the snapshot of a start and puts its definition at the top of
    /// the recent ones. It starts nothing.
    pub fn record_start(
        &self,
        caller: &StepCaller,
        start: CheckedStart,
        now: DateTime<Utc>,
    ) -> Result<StartSnapshot> {
        self.record_start_as(caller, start, None, now)
    }

    /// [`CourseStore::record_start`] for the id of a queued run. The caller
    /// checked that no voyage has the id. A start that stopped before its first
    /// state can leave the directory, and this start uses it.
    pub(super) fn record_start_as(
        &self,
        caller: &StepCaller,
        start: CheckedStart,
        id: Option<String>,
        now: DateTime<Utc>,
    ) -> Result<StartSnapshot> {
        check_operator(caller)?;
        self.update(|library| {
            let snapshot = StartSnapshot {
                version: SNAPSHOT_VERSION,
                id: match id {
                    Some(id) => {
                        let dir = self.voyage_dir(&id)?;
                        fs::create_dir_all(&dir)
                            .map_err(io_err("create directory", &dir))
                            .map_err(DelegateError::from)?;
                        id
                    }
                    None => self.make_voyage_dir()?,
                },
                started_at: now,
                course: start.course,
                inputs: start.inputs,
            };
            let file = self.voyage_dir(&snapshot.id)?.join(SNAPSHOT_FILE);
            write_record(&file, &snapshot)?;
            library.recent.retain(|old| old.course != snapshot.course);
            let recent = RecentCourse {
                course: snapshot.reuse(),
                started_at: now,
            };
            library.recent.insert(0, recent);
            library.recent.truncate(RECENT_MAX);
            Ok(snapshot)
        })
    }

    /// Reads the snapshot of the voyage `id`.
    pub fn snapshot(&self, id: &str) -> Result<StartSnapshot> {
        let file = self.voyage_dir(id)?.join(SNAPSHOT_FILE);
        let snapshot: StartSnapshot = read_versioned(&file, SNAPSHOT_VERSION)?
            .ok_or_else(|| CourseError::UnknownVoyage(id.to_owned()))?;
        if snapshot.id != id {
            return Err(CourseError::InvalidRecord(id.into()));
        }
        Ok(snapshot)
    }

    /// Reads all snapshots, the newest first. A directory without a snapshot,
    /// for example of a start that stopped, is not a voyage.
    pub fn snapshots(&self) -> Result<Vec<StartSnapshot>> {
        let mut found = Vec::new();
        for id in self.voyage_ids()? {
            match self.snapshot(&id) {
                Ok(snapshot) => found.push(snapshot),
                Err(CourseError::UnknownVoyage(_)) => {}
                Err(err) => return Err(err),
            }
        }
        found.sort_by(|a, b| (b.started_at, &b.id).cmp(&(a.started_at, &a.id)));
        Ok(found)
    }

    pub(super) fn voyage_ids(&self) -> Result<Vec<String>> {
        let failed = |err| DelegateError::from(io_err("read", &self.voyages)(err));
        let entries = match fs::read_dir(&self.voyages) {
            Ok(entries) => entries,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(failed(err).into()),
        };
        let mut found = Vec::new();
        for entry in entries {
            let name = entry.map_err(failed)?.file_name();
            let Some(id) = name.to_str().filter(|id| is_valid_voyage_id(id)) else {
                continue;
            };
            found.push(id.to_owned());
        }
        Ok(found)
    }

    /// Runs `work` with this store on the blocking threads of tokio.
    pub async fn run<T, F>(&self, work: F) -> Result<T>
    where
        F: FnOnce(&Self) -> Result<T> + Send + 'static,
        T: Send + 'static,
    {
        let store = self.clone();
        off_thread(move || Ok(work(&store))).await?
    }

    /// Changes the library under its lock. An error of `change` writes
    /// nothing.
    fn update<T>(&self, change: impl FnOnce(&mut Library) -> Result<T>) -> Result<T> {
        let _lock = lock(&self.library.join(LIBRARY_LOCK))?;
        let before = self.load()?;
        let mut library = before.clone();
        let value = change(&mut library)?;
        if library != before {
            library.version = LIBRARY_VERSION;
            write_record(&self.library_file(), &library)?;
        }
        Ok(value)
    }

    /// Makes the directory of a new voyage and returns its id.
    fn make_voyage_dir(&self) -> Result<String> {
        let failed = |path: &Path, err| DelegateError::from(io_err("create directory", path)(err));
        fs::create_dir_all(&self.voyages).map_err(|err| failed(&self.voyages, err))?;
        loop {
            let id = new_voyage_id();
            let dir = self.voyages.join(&id);
            match fs::create_dir(&dir) {
                Ok(()) => return Ok(id),
                Err(err) if err.kind() == ErrorKind::AlreadyExists => {}
                Err(err) => return Err(failed(&dir, err).into()),
            }
        }
    }
}

fn check_operator(caller: &StepCaller) -> Result<()> {
    Ok(caller.check_operator("change or start a workflow")?)
}

fn put<T: Named>(entries: &mut Vec<T>, new: &T, seen: Option<&T>) -> Result<()> {
    let at = match seen {
        Some(seen) => Some(position(entries, seen)?),
        None => None,
    };
    let same = entries.iter().position(|entry| entry.name() == new.name());
    if T::is_reserved(new.name()) || same.is_some_and(|same| Some(same) != at) {
        return Err(CourseError::NameTaken(new.name().to_owned()));
    }
    match at {
        Some(at) => entries[at] = new.clone(),
        None => entries.push(new.clone()),
    }
    Ok(())
}

fn take<T: Named>(entries: &mut Vec<T>, seen: &T) -> Result<()> {
    let at = position(entries, seen)?;
    entries.remove(at);
    Ok(())
}

fn position<T: Named>(entries: &[T], seen: &T) -> Result<usize> {
    let mut entries = entries.iter();
    entries
        .position(|entry| entry == seen)
        .ok_or_else(|| CourseError::Changed(seen.name().to_owned()))
}

/// A new id. A queued workflow has it before its start.
pub fn new_voyage_id() -> String {
    let hex = Uuid::new_v4().simple().to_string();
    format!("{VOYAGE_PREFIX}{}", &hex[..VOYAGE_HEX])
}

/// True for the id of a voyage. The id is the name of a directory.
pub fn is_valid_voyage_id(id: &str) -> bool {
    id.strip_prefix(VOYAGE_PREFIX).is_some_and(|hex| {
        let digit = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
        hex.len() == VOYAGE_HEX && hex.bytes().all(digit)
    })
}

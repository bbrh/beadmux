//! The run record of a delegated run and its store.
//!
//! Each run has the directory `<data>/projects/<hash>/runs/<run id>/` with
//! these files:
//!
//! - `run.json`: the run record ([`RunRecord`]).
//! - `brief.md`: the instructions that the coordinator reads.
//! - `proposal.toml`: the proposal of a plan run.
//! - `deliver.json` and `deliver.lock`: the proposal of a deliver run
//!   ([`deliver`](super::deliver)).
//! - `run.lock` and `step.lock`: lock files.
//!
//! The record is in the data directory of `bdm`, not in the project. Thus a
//! checkout cannot change the scope or the limits of a run.
//!
//! Each write of the record takes an exclusive lock on `run.lock`, reads the
//! file, changes the record, writes a temporary file and renames it, as the
//! session store does. A step that has more than one write, for example a
//! dispatch, also holds `step.lock` from its start to its end
//! ([`RunStore::lock_steps`]). Thus two processes never dispatch the same
//! run at the same time. The store functions block the thread. Async code
//! calls the `_async` functions.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{DelegateError, Result};
use crate::error::{CoreError, io_err};
use crate::fsutil::{atomic_write, read_optional};
use crate::paths::Paths;

/// The version of the run record that this program writes.
pub const RUN_VERSION: u32 = 1;
/// The file name of the instructions of the coordinator in a run directory.
pub const BRIEF_FILE: &str = "brief.md";
/// The file name of the proposal of a plan run in a run directory.
pub const PROPOSAL_FILE: &str = "proposal.toml";

const RUN_ID_PREFIX: &str = "run-";
/// The number of hexadecimal characters of a run id.
const RUN_ID_HEX: usize = 8;
const RECORD_FILE: &str = "run.json";
const RECORD_LOCK: &str = "run.lock";
const STEP_LOCK: &str = "step.lock";
const CREATE_LOCK: &str = "create.lock";
/// A new run id that is in use gives a new try. So many tries are enough.
const ID_TRIES: usize = 16;

/// Returns true when `text` is a run id: `run-` and 8 lowercase hexadecimal
/// characters. Each run id from the command line goes through this check
/// before it becomes a part of a path.
pub fn is_valid_run_id(text: &str) -> bool {
    text.strip_prefix(RUN_ID_PREFIX).is_some_and(|hex| {
        hex.len() == RUN_ID_HEX
            && hex
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

fn new_run_id() -> String {
    let hex = Uuid::new_v4().simple().to_string();
    format!("{RUN_ID_PREFIX}{}", &hex[..RUN_ID_HEX])
}

/// What the coordinator of a run does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunMode {
    /// The coordinator proposes beads. The run starts no session.
    Plan,
    /// The coordinator supervises workers on the beads of the scope.
    Implement,
    /// The coordinator makes one reviewed proposal from the verified beads
    /// of an implement run that ended ([`deliver`](super::deliver)).
    Deliver,
}

impl RunMode {
    /// The name in the record, in the output and on the command line.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Plan => "plan",
            Self::Implement => "implement",
            Self::Deliver => "deliver",
        }
    }
}

/// The state of a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunState {
    /// The run can start workers.
    Active,
    /// The operator paused the run: it starts no worker and sends no retry.
    /// The workers that run continue.
    Paused,
    /// The run ended with a handoff to the operator.
    HandedOff,
}

impl RunState {
    /// The name in the record and in the output.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Paused => "paused",
            Self::HandedOff => "handed_off",
        }
    }

    /// Returns true for a run that is not ended: active or paused.
    pub fn is_open(self) -> bool {
        matches!(self, Self::Active | Self::Paused)
    }
}

/// The beads that a run can work on. The operator approves the scope at the
/// start of the run, and it does not change after that.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunScope {
    /// The epic of the run. An implement run can work on its descendants
    /// that are not epics. A plan run proposes children for it.
    #[serde(default)]
    pub epic: Option<String>,
    /// The beads that the operator named. An implement run can work on
    /// them, also without an epic.
    #[serde(default)]
    pub beads: Vec<String>,
}

/// The limits of one run. They apply to this run only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunLimits {
    /// The largest number of beads in the state [`BeadState::Running`] at
    /// one time.
    pub max_workers: u8,
    /// The largest number of starts and retries of one bead.
    pub max_attempts: u8,
}

/// The agent choice of the coordinator or of the workers of a run. `None`
/// in a field: the settings decide, as for a manual start.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunAgent {
    /// The id of the agent definition.
    #[serde(default)]
    pub agent: Option<String>,
    /// The model of the agent.
    #[serde(default)]
    pub model: Option<String>,
    /// The effort level of the agent.
    #[serde(default)]
    pub effort: Option<String>,
}

/// The state of one bead in a run. A bead of the scope without an entry is
/// not started.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BeadState {
    /// The run claimed the bead and started a worker. The bead keeps this
    /// state until a verify, also when the worker is idle or exited.
    Running,
    /// The coordinator checked the result and the tests, and the facts of
    /// `bdm` agree. Only this state counts as success.
    Verified,
    /// A launch or a check failed. A retry is possible below the limit of
    /// attempts.
    Failed,
    /// The bead needs the operator: the attempts are spent, or the
    /// coordinator is not sure.
    Escalated,
    /// The operator took the bead over. The run does not touch it again.
    Manual,
}

impl BeadState {
    /// The name in the record and in the output.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Verified => "verified",
            Self::Failed => "failed",
            Self::Escalated => "escalated",
            Self::Manual => "manual",
        }
    }
}

/// What a run knows about one bead that it touched.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BeadEntry {
    /// The state of the bead in the run.
    pub state: BeadState,
    /// The number of starts and retries until now.
    pub attempts: u8,
    /// The worker session of the last attempt. `None` when no launch
    /// worked.
    #[serde(default)]
    pub session: Option<String>,
    /// The worker sessions of all attempts, the oldest first.
    #[serde(default)]
    pub sessions: Vec<String>,
    /// The worktree of the worker.
    #[serde(default)]
    pub worktree: Option<PathBuf>,
    /// The branch of the worker.
    #[serde(default)]
    pub branch: Option<String>,
    /// The commit of the branch at the verify. A dependent worker starts
    /// from it.
    #[serde(default)]
    pub commit: Option<String>,
    /// The reason of a failure or of an escalation, or the note of a
    /// verify. The text can come from an agent: it is untrusted.
    #[serde(default)]
    pub note: Option<String>,
    /// The time of the last change of the entry.
    pub updated_at: DateTime<Utc>,
}

impl BeadEntry {
    /// An entry in `state` without an attempt and without a session.
    pub fn new(state: BeadState, now: DateTime<Utc>) -> Self {
        Self {
            state,
            attempts: 0,
            session: None,
            sessions: Vec::new(),
            worktree: None,
            branch: None,
            commit: None,
            note: None,
            updated_at: now,
        }
    }
}

/// The run record: what the operator approved, and what the run did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunRecord {
    /// The version of the record ([`RUN_VERSION`]).
    pub version: u32,
    /// The run id, for example `run-1a2b3c4d`.
    pub id: String,
    /// What the coordinator does.
    pub mode: RunMode,
    /// The id of the implement run whose beads a deliver run delivers.
    /// `None` in the other modes. Then the file does not have the field, so
    /// a record of an older `bdm` does not change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_run: Option<String>,
    /// The state of the run.
    pub state: RunState,
    /// The outcome that the operator wants, in the words of the operator.
    pub goal: String,
    /// The beads that the run can work on.
    pub scope: RunScope,
    /// The limits of this run.
    pub limits: RunLimits,
    /// The agent choice of the coordinator.
    #[serde(default)]
    pub coordinator: RunAgent,
    /// The session name of the coordinator. `None` until its start worked.
    #[serde(default)]
    pub coordinator_session: Option<String>,
    /// The agent choice of the workers.
    #[serde(default)]
    pub worker: RunAgent,
    /// The `bd` actor that claims the beads of the run.
    pub claimant: String,
    /// The project root of the run.
    pub project_root: PathBuf,
    /// The time of the start of the run.
    pub created_at: DateTime<Utc>,
    /// The time of the last change of the record.
    pub updated_at: DateTime<Utc>,
    /// The time of the handoff.
    #[serde(default)]
    pub ended_at: Option<DateTime<Utc>>,
    /// A note about the end of the run, for example that the coordinator
    /// did not start.
    #[serde(default)]
    pub note: Option<String>,
    /// The beads that the run touched, by bead id.
    #[serde(default)]
    pub beads: BTreeMap<String, BeadEntry>,
    /// The beads of an applied proposal: the proposal key and the bead id.
    #[serde(default)]
    pub applied: BTreeMap<String, String>,
}

impl RunRecord {
    /// Returns true for a run that is not ended.
    pub fn is_open(&self) -> bool {
        self.state.is_open()
    }

    /// The number of beads in the state [`BeadState::Running`]. Each one
    /// holds a worker slot of [`RunLimits::max_workers`].
    pub fn running(&self) -> usize {
        self.beads
            .values()
            .filter(|entry| entry.state == BeadState::Running)
            .count()
    }

    /// The bead of the worker session `session`: the bead whose entry has
    /// this session in one of its attempts.
    pub fn bead_of_session(&self, session: &str) -> Option<&str> {
        self.beads
            .iter()
            .find(|(_, entry)| entry.sessions.iter().any(|name| name == session))
            .map(|(bead, _)| bead.as_str())
    }
}

/// The inputs of a new run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewRun {
    /// What the coordinator does.
    pub mode: RunMode,
    /// The implement run whose beads a deliver run delivers. `None` in the
    /// other modes.
    pub source_run: Option<String>,
    /// The outcome that the operator wants.
    pub goal: String,
    /// The beads that the run can work on.
    pub scope: RunScope,
    /// The limits of the run.
    pub limits: RunLimits,
    /// The agent choice of the coordinator.
    pub coordinator: RunAgent,
    /// The agent choice of the workers.
    pub worker: RunAgent,
    /// The `bd` actor that claims the beads of the run.
    pub claimant: String,
    /// The project root of the run.
    pub project_root: PathBuf,
}

/// An exclusive lock on the steps of one run. Drop releases the lock.
#[derive(Debug)]
pub struct StepLock {
    _file: File,
}

/// The run records of one workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunStore {
    dir: PathBuf,
}

impl RunStore {
    /// Makes a store for an explicit directory.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// Makes the store of a workspace: `<data>/projects/<hash>/runs`.
    pub fn for_workspace(paths: &Paths, workspace: &Path) -> Self {
        Self::new(paths.runs_dir(workspace))
    }

    /// The directory of all runs of the workspace.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The directory of the run `id`. An `id` that is not a run id gives
    /// [`DelegateError::InvalidRunId`], so a text from the command line
    /// never selects a path outside the store.
    pub fn run_dir(&self, id: &str) -> Result<PathBuf> {
        if is_valid_run_id(id) {
            Ok(self.dir.join(id))
        } else {
            Err(DelegateError::InvalidRunId(id.to_owned()))
        }
    }

    /// The record file of the run `id`.
    pub fn record_file(&self, id: &str) -> Result<PathBuf> {
        Ok(self.run_dir(id)?.join(RECORD_FILE))
    }

    /// The file with the instructions of the coordinator of the run `id`.
    pub fn brief_file(&self, id: &str) -> Result<PathBuf> {
        Ok(self.run_dir(id)?.join(BRIEF_FILE))
    }

    /// The proposal file of the plan run `id`.
    pub fn proposal_file(&self, id: &str) -> Result<PathBuf> {
        Ok(self.run_dir(id)?.join(PROPOSAL_FILE))
    }

    /// Reads the record of the run `id`. A run without a record gives
    /// [`DelegateError::UnknownRun`]. The read does not take the lock: the
    /// rename makes each write atomic.
    pub fn load(&self, id: &str) -> Result<RunRecord> {
        let path = self.record_file(id)?;
        let Some(record) = read_record::<RunRecord>(&path)? else {
            return Err(DelegateError::UnknownRun(id.to_owned()));
        };
        if record.version > RUN_VERSION {
            return Err(DelegateError::UnsupportedVersion {
                path,
                found: record.version,
                supported: RUN_VERSION,
            });
        }
        Ok(record)
    }

    /// Reads the records of all runs, the newest first. A directory without
    /// a record, for example of a start that stopped, is not a run.
    pub fn list(&self) -> Result<Vec<RunRecord>> {
        let entries = match fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(io_err("read", &self.dir)(err).into()),
        };
        let mut runs = Vec::new();
        for entry in entries {
            let entry = entry.map_err(io_err("read", &self.dir))?;
            let name = entry.file_name();
            let Some(id) = name.to_str().filter(|id| is_valid_run_id(id)) else {
                continue;
            };
            match self.load(id) {
                Ok(run) => runs.push(run),
                Err(DelegateError::UnknownRun(_)) => {}
                Err(err) => return Err(err),
            }
        }
        runs.sort_by(|a, b| {
            b.created_at
                .cmp(&a.created_at)
                .then_with(|| b.id.cmp(&a.id))
        });
        Ok(runs)
    }

    /// The run of the workspace that is not ended, when there is one.
    pub fn open_run(&self) -> Result<Option<RunRecord>> {
        Ok(self.list()?.into_iter().find(RunRecord::is_open))
    }

    /// The run for a command: the run `id`, else the run that is not ended.
    /// Without both, the result is [`DelegateError::NoOpenRun`].
    pub fn resolve(&self, id: Option<&str>) -> Result<RunRecord> {
        match id {
            Some(id) => self.load(id),
            None => self.open_run()?.ok_or(DelegateError::NoOpenRun),
        }
    }

    /// Makes a new active run and writes its record. A workspace has at
    /// most one run that is not ended: a second one gives
    /// [`DelegateError::RunOpen`]. A lock makes the test and the write one
    /// step for all processes.
    pub fn create(&self, new: NewRun, now: DateTime<Utc>) -> Result<RunRecord> {
        let _lock = lock(&self.dir.join(CREATE_LOCK))?;
        if let Some(open) = self.open_run()? {
            return Err(DelegateError::RunOpen { id: open.id });
        }
        let mut id = new_run_id();
        for _ in 0..ID_TRIES {
            if !self.dir.join(&id).exists() {
                break;
            }
            id = new_run_id();
        }
        let record = RunRecord {
            version: RUN_VERSION,
            id,
            mode: new.mode,
            source_run: new.source_run,
            state: RunState::Active,
            goal: new.goal,
            scope: new.scope,
            limits: new.limits,
            coordinator: new.coordinator,
            coordinator_session: None,
            worker: new.worker,
            claimant: new.claimant,
            project_root: new.project_root,
            created_at: now,
            updated_at: now,
            ended_at: None,
            note: None,
            beads: BTreeMap::new(),
            applied: BTreeMap::new(),
        };
        self.write(&record)?;
        Ok(record)
    }

    /// Changes the record of the run `id` under an exclusive file lock.
    /// `change` gets the current record. The store writes the record, with
    /// `now` as the time of the change, only when `change` gives `Ok` and
    /// the record changed. Returns the value of `change`.
    pub fn update<T>(
        &self,
        id: &str,
        now: DateTime<Utc>,
        change: impl FnOnce(&mut RunRecord) -> Result<T>,
    ) -> Result<T> {
        let _lock = lock(&self.run_dir(id)?.join(RECORD_LOCK))?;
        let before = self.load(id)?;
        let mut record = before.clone();
        let value = change(&mut record)?;
        if record != before {
            record.updated_at = now;
            self.write(&record)?;
        }
        Ok(value)
    }

    /// Waits for the step lock of the run `id`. A command that reads the
    /// record, acts and writes the record holds this lock from its start to
    /// its end. [`RunStore::update`] uses a different lock, so the holder
    /// can call it.
    pub fn lock_steps(&self, id: &str) -> Result<StepLock> {
        let file = lock(&self.run_dir(id)?.join(STEP_LOCK))?;
        Ok(StepLock { _file: file })
    }

    fn write(&self, record: &RunRecord) -> Result<()> {
        write_record(&self.record_file(&record.id)?, record)
    }

    /// [`RunStore::load`] on a blocking thread.
    pub async fn load_async(&self, id: &str) -> Result<RunRecord> {
        let (store, id) = (self.clone(), id.to_owned());
        off_thread(move || store.load(&id)).await
    }

    /// [`RunStore::list`] on a blocking thread.
    pub async fn list_async(&self) -> Result<Vec<RunRecord>> {
        let store = self.clone();
        off_thread(move || store.list()).await
    }

    /// [`RunStore::open_run`] on a blocking thread.
    pub async fn open_run_async(&self) -> Result<Option<RunRecord>> {
        let store = self.clone();
        off_thread(move || store.open_run()).await
    }

    /// [`RunStore::resolve`] on a blocking thread.
    pub async fn resolve_async(&self, id: Option<&str>) -> Result<RunRecord> {
        let (store, id) = (self.clone(), id.map(str::to_owned));
        off_thread(move || store.resolve(id.as_deref())).await
    }

    /// [`RunStore::create`] on a blocking thread.
    pub async fn create_async(&self, new: NewRun, now: DateTime<Utc>) -> Result<RunRecord> {
        let store = self.clone();
        off_thread(move || store.create(new, now)).await
    }

    /// [`RunStore::update`] on a blocking thread.
    pub async fn update_async<T, F>(&self, id: &str, now: DateTime<Utc>, change: F) -> Result<T>
    where
        F: FnOnce(&mut RunRecord) -> Result<T> + Send + 'static,
        T: Send + 'static,
    {
        let (store, id) = (self.clone(), id.to_owned());
        off_thread(move || store.update(&id, now, change)).await
    }

    /// [`RunStore::lock_steps`] on a blocking thread.
    pub async fn lock_steps_async(&self, id: &str) -> Result<StepLock> {
        let (store, id) = (self.clone(), id.to_owned());
        off_thread(move || store.lock_steps(&id)).await
    }
}

/// Reads the JSON record `path`. A missing file gives `None`.
pub(super) fn read_record<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    let Some(bytes) = read_optional(path)? else {
        return Ok(None);
    };
    let record = serde_json::from_slice(&bytes).map_err(|source| CoreError::Json {
        path: path.to_owned(),
        source,
    })?;
    Ok(Some(record))
}

/// Writes the JSON record `path` with a temporary file and a rename.
pub(super) fn write_record<T: Serialize>(path: &Path, record: &T) -> Result<()> {
    let mut bytes = serde_json::to_vec_pretty(record).map_err(|source| CoreError::Json {
        path: path.to_owned(),
        source,
    })?;
    bytes.push(b'\n');
    atomic_write(path, &bytes)?;
    Ok(())
}

/// Waits for an exclusive lock on the file `path`. Makes the file and its
/// directory. Close of the file releases the lock.
pub(super) fn lock(path: &Path) -> Result<File> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(io_err("create directory", dir))?;
    }
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
        .map_err(io_err("open", path))?;
    loop {
        match file.lock() {
            Ok(()) => return Ok(file),
            Err(err) if err.kind() == ErrorKind::Interrupted => {}
            Err(err) => return Err(io_err("lock", path)(err).into()),
        }
    }
}

/// Runs blocking store work on the blocking threads of tokio.
pub(super) async fn off_thread<T, F>(work: F) -> Result<T>
where
    F: FnOnce() -> Result<T> + Send + 'static,
    T: Send + 'static,
{
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|err| CoreError::Task(err.to_string()))?
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    fn at(minute: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 20, 10, minute, 0).unwrap()
    }

    fn new_run(mode: RunMode) -> NewRun {
        NewRun {
            mode,
            source_run: None,
            goal: "Make the parser faster.".to_owned(),
            scope: RunScope {
                epic: Some("x-1".to_owned()),
                beads: vec!["x-7".to_owned()],
            },
            limits: RunLimits {
                max_workers: 2,
                max_attempts: 3,
            },
            coordinator: RunAgent {
                agent: Some("claude".to_owned()),
                ..RunAgent::default()
            },
            worker: RunAgent {
                agent: Some("codex".to_owned()),
                model: Some("m".to_owned()),
                effort: Some("high".to_owned()),
            },
            claimant: "Operator".to_owned(),
            project_root: PathBuf::from("/repo"),
        }
    }

    fn store() -> (tempfile::TempDir, RunStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = RunStore::new(dir.path().join("runs"));
        (dir, store)
    }

    #[test]
    fn run_ids_have_a_fixed_form() {
        for _ in 0..20 {
            assert!(is_valid_run_id(&new_run_id()));
        }
        for bad in [
            "",
            "run-",
            "run-1234567",
            "run-123456789",
            "run-1234567G",
            "run-1234567A",
            "RUN-12345678",
            "run-../../ab",
            "../run-12345678",
            "run-1234/678",
            " run-12345678",
        ] {
            assert!(!is_valid_run_id(bad), "{bad:?}");
        }
        let (_dir, store) = store();
        for bad in ["..", "run-../../ab", "/etc"] {
            assert!(
                matches!(store.run_dir(bad), Err(DelegateError::InvalidRunId(id)) if id == bad)
            );
            assert!(matches!(
                store.load(bad),
                Err(DelegateError::InvalidRunId(_))
            ));
        }
        let dir = store.run_dir("run-0123abcd").unwrap();
        assert_eq!(dir, store.dir().join("run-0123abcd"));
        let brief = store.brief_file("run-0123abcd").unwrap();
        assert_eq!(brief, dir.join("brief.md"));
        let proposal = store.proposal_file("run-0123abcd").unwrap();
        assert_eq!(proposal, dir.join("proposal.toml"));
    }

    #[test]
    fn a_record_goes_to_the_file_and_comes_back() {
        let (_dir, store) = store();
        assert_eq!(store.list().unwrap(), Vec::new());
        assert_eq!(store.open_run().unwrap(), None);
        let run = store.create(new_run(RunMode::Implement), at(0)).unwrap();
        assert!(is_valid_run_id(&run.id));
        assert_eq!(run.version, RUN_VERSION);
        assert_eq!(run.state, RunState::Active);
        assert_eq!(run.coordinator_session, None);
        assert_eq!((run.created_at, run.updated_at), (at(0), at(0)));
        assert!(run.beads.is_empty() && run.applied.is_empty());

        let mut entry = BeadEntry::new(BeadState::Verified, at(2));
        entry.attempts = 2;
        entry.session = Some("bdm-x-2-2".to_owned());
        entry.sessions = vec!["bdm-x-2".to_owned(), "bdm-x-2-2".to_owned()];
        entry.worktree = Some(PathBuf::from("/repo/.bdm/worktrees/bdm-x-2"));
        entry.branch = Some("bead/x-2".to_owned());
        entry.commit = Some("0123abc".to_owned());
        entry.note = Some("The tests pass.".to_owned());
        let changed = store
            .update(&run.id, at(3), |record| {
                record.coordinator_session = Some("bdm-root-repo".to_owned());
                record.beads.insert("x-2".to_owned(), entry.clone());
                record
                    .applied
                    .insert("parser".to_owned(), "x-1.4".to_owned());
                Ok(record.beads.len())
            })
            .unwrap();
        assert_eq!(changed, 1);

        let loaded = store.load(&run.id).unwrap();
        assert_eq!(loaded.updated_at, at(3));
        assert_eq!(loaded.created_at, at(0));
        assert_eq!(loaded.coordinator_session.as_deref(), Some("bdm-root-repo"));
        assert_eq!(loaded.beads.get("x-2"), Some(&entry));
        assert_eq!(loaded.bead_of_session("bdm-x-2"), Some("x-2"));
        assert_eq!(loaded.bead_of_session("bdm-x-9"), None);
        assert_eq!(loaded.running(), 0);
        assert_eq!(loaded.worker.model.as_deref(), Some("m"));
        assert_eq!(store.list().unwrap(), vec![loaded.clone()]);
        assert_eq!(store.resolve(None).unwrap(), loaded);
        assert_eq!(store.resolve(Some(&run.id)).unwrap(), loaded);

        // The names in the file are a contract for other tools.
        let text = fs::read_to_string(store.record_file(&run.id).unwrap()).unwrap();
        for part in [
            "\"mode\": \"implement\"",
            "\"state\": \"active\"",
            "\"state\": \"verified\"",
            "\"max_workers\": 2",
            "\"max_attempts\": 3",
            "\"claimant\": \"Operator\"",
        ] {
            assert!(text.contains(part), "{part} in {text}");
        }
    }

    /// The bytes that `bdm` wrote for a run before the mode `deliver`.
    fn old_record(id: &str, mode: &str, rest: &str) -> String {
        format!(
            r#"{{
  "version": 1,
  "id": "{id}",
  "mode": "{mode}",
  "state": "handed_off",
  "goal": "Do the epic.",
  "scope": {{
    "epic": "x",
    "beads": []
  }},
  "limits": {{
    "max_workers": 2,
    "max_attempts": 3
  }},
  "coordinator": {{
    "agent": "claude",
    "model": null,
    "effort": null
  }},
  "coordinator_session": "bdm-root-repo",
  "worker": {{
    "agent": null,
    "model": null,
    "effort": null
  }},
  "claimant": "Operator",
  "project_root": "/repo",
  "created_at": "2026-12-20T10:00:00Z",
  "updated_at": "2026-12-20T10:05:00Z",
  "ended_at": "2026-12-20T10:05:00Z",
  "note": null,
{rest}
}}
"#
        )
    }

    #[test]
    fn an_old_record_loads_and_saves_without_a_change() {
        let (_dir, store) = store();
        let plan = r#"  "beads": {},
  "applied": {
    "parser": "x.4"
  }"#;
        let implement = r#"  "beads": {
    "x.1": {
      "state": "verified",
      "attempts": 1,
      "session": "bdm-x_1",
      "sessions": [
        "bdm-x_1"
      ],
      "worktree": "/repo/.bdm/worktrees/bdm-x_1",
      "branch": "bead/x.1",
      "commit": "0123abc",
      "note": "The tests pass.",
      "updated_at": "2026-12-20T10:04:00Z"
    }
  },
  "applied": {}"#;
        for (id, name, rest, mode) in [
            ("run-0000000a", "plan", plan, RunMode::Plan),
            ("run-0000000b", "implement", implement, RunMode::Implement),
        ] {
            let text = old_record(id, name, rest);
            let path = store.record_file(id).unwrap();
            atomic_write(&path, text.as_bytes()).unwrap();
            let run = store.load(id).unwrap();
            assert_eq!((run.mode, &run.source_run), (mode, &None));
            store.write(&run).unwrap();
            assert_eq!(fs::read_to_string(&path).unwrap(), text);
        }
    }

    #[test]
    fn a_deliver_run_keeps_its_source_run() {
        let (_dir, store) = store();
        let source = Some("run-0123abcd".to_owned());
        let new = NewRun {
            source_run: source.clone(),
            ..new_run(RunMode::Deliver)
        };
        let run = store.create(new, at(0)).unwrap();
        let loaded = store.load(&run.id).unwrap();
        assert_eq!((loaded.mode, loaded.source_run), (RunMode::Deliver, source));
    }

    #[test]
    fn a_change_that_fails_or_changes_nothing_writes_nothing() {
        let (_dir, store) = store();
        let run = store.create(new_run(RunMode::Plan), at(0)).unwrap();
        let result: Result<()> = store.update(&run.id, at(5), |record| {
            record.state = RunState::Paused;
            Err(DelegateError::NoOpenRun)
        });
        assert!(matches!(result, Err(DelegateError::NoOpenRun)));
        assert_eq!(store.load(&run.id).unwrap(), run);
        store.update(&run.id, at(6), |_| Ok(())).unwrap();
        assert_eq!(store.load(&run.id).unwrap().updated_at, at(0));
        assert!(matches!(
            store.update("run-00000000", at(7), |_| Ok(())),
            Err(DelegateError::UnknownRun(id)) if id == "run-00000000"
        ));
    }

    #[test]
    fn a_workspace_has_one_run_that_is_not_ended() {
        let (_dir, store) = store();
        let first = store.create(new_run(RunMode::Plan), at(0)).unwrap();
        let second = store.create(new_run(RunMode::Implement), at(1));
        assert!(matches!(second, Err(DelegateError::RunOpen { id }) if id == first.id));
        store
            .update(&first.id, at(2), |record| {
                record.state = RunState::Paused;
                Ok(())
            })
            .unwrap();
        assert!(matches!(
            store.create(new_run(RunMode::Implement), at(3)),
            Err(DelegateError::RunOpen { .. })
        ));
        store
            .update(&first.id, at(4), |record| {
                record.state = RunState::HandedOff;
                record.ended_at = Some(at(4));
                Ok(())
            })
            .unwrap();
        assert_eq!(store.open_run().unwrap(), None);
        assert!(matches!(store.resolve(None), Err(DelegateError::NoOpenRun)));
        let second = store.create(new_run(RunMode::Implement), at(5)).unwrap();
        assert_ne!(second.id, first.id);
        let ids: Vec<String> = store
            .list()
            .unwrap()
            .into_iter()
            .map(|run| run.id)
            .collect();
        assert_eq!(ids, [second.id.clone(), first.id]);
        assert_eq!(store.open_run().unwrap().map(|run| run.id), Some(second.id));
    }

    #[test]
    fn updates_at_the_same_time_do_not_lose_a_change() {
        let (_dir, store) = store();
        let run = store.create(new_run(RunMode::Implement), at(0)).unwrap();
        let threads: Vec<_> = (0..8)
            .map(|n| {
                let (store, id) = (store.clone(), run.id.clone());
                std::thread::spawn(move || {
                    for step in 0..10 {
                        store
                            .update(&id, at(1), |record| {
                                let bead = format!("x-{n}-{step}");
                                let entry = BeadEntry::new(BeadState::Running, at(1));
                                record.beads.insert(bead, entry);
                                Ok(())
                            })
                            .unwrap();
                    }
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
        let loaded = store.load(&run.id).unwrap();
        assert_eq!(loaded.beads.len(), 80);
        assert_eq!(loaded.running(), 80);
    }

    #[test]
    fn the_step_lock_holds_other_steps_but_not_an_update() {
        let (_dir, store) = store();
        let run = store.create(new_run(RunMode::Implement), at(0)).unwrap();
        let held = store.lock_steps(&run.id).unwrap();
        // The holder can write the record.
        store
            .update(&run.id, at(1), |record| {
                record.state = RunState::Paused;
                Ok(())
            })
            .unwrap();
        let (sender, receiver) = std::sync::mpsc::channel();
        let (other, id) = (store.clone(), run.id.clone());
        let waiter = std::thread::spawn(move || {
            let _second = other.lock_steps(&id).unwrap();
            sender.send(()).unwrap();
        });
        let wait = std::time::Duration::from_millis(150);
        assert!(
            receiver.recv_timeout(wait).is_err(),
            "the lock did not hold"
        );
        drop(held);
        receiver
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("the second step gets the lock after the release");
        waiter.join().unwrap();
    }

    #[test]
    fn a_newer_or_broken_record_is_an_error_and_other_files_are_no_runs() {
        let (_dir, store) = store();
        let run = store.create(new_run(RunMode::Plan), at(0)).unwrap();
        // A directory without a record and a file with another name.
        fs::create_dir_all(store.dir().join("run-aaaaaaaa")).unwrap();
        fs::create_dir_all(store.dir().join("notes")).unwrap();
        assert_eq!(store.list().unwrap().len(), 1);

        let path = store.record_file(&run.id).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        let newer = text.replace("\"version\": 1", "\"version\": 2");
        assert_ne!(newer, text);
        fs::write(&path, newer).unwrap();
        match store.load(&run.id) {
            Err(DelegateError::UnsupportedVersion {
                found, supported, ..
            }) => assert_eq!((found, supported), (2, RUN_VERSION)),
            other => panic!("{other:?}"),
        }
        assert!(store.list().is_err());
        fs::write(&path, "{ not json").unwrap();
        assert!(matches!(
            store.load(&run.id),
            Err(DelegateError::Core(CoreError::Json { .. }))
        ));
    }

    #[tokio::test]
    async fn the_async_functions_give_the_same_results() {
        let (_dir, store) = store();
        let run = store
            .create_async(new_run(RunMode::Implement), at(0))
            .await
            .unwrap();
        let _steps = store.lock_steps_async(&run.id).await.unwrap();
        store
            .update_async(&run.id, at(1), |record| {
                record.state = RunState::Paused;
                Ok(())
            })
            .await
            .unwrap();
        let loaded = store.load_async(&run.id).await.unwrap();
        assert_eq!(loaded.state, RunState::Paused);
        assert_eq!(store.list_async().await.unwrap(), vec![loaded.clone()]);
        assert_eq!(store.open_run_async().await.unwrap(), Some(loaded.clone()));
        assert_eq!(store.resolve_async(None).await.unwrap(), loaded);
        assert!(matches!(
            store.resolve_async(Some("nope")).await,
            Err(DelegateError::InvalidRunId(_))
        ));
    }

    #[test]
    fn the_store_of_a_workspace_is_in_the_project_data() {
        let paths = Paths::new("/c", "/d");
        let workspace = Path::new("/repo/.beads");
        let store = RunStore::for_workspace(&paths, workspace);
        assert_eq!(store.dir(), paths.project_dir(workspace).join("runs"));
        assert_eq!(RunMode::Plan.as_str(), "plan");
        assert_eq!(RunMode::Implement.as_str(), "implement");
        assert_eq!(RunMode::Deliver.as_str(), "deliver");
        assert_eq!(RunState::HandedOff.as_str(), "handed_off");
        assert!(RunState::Active.is_open() && RunState::Paused.is_open());
        assert!(!RunState::HandedOff.is_open());
        assert_eq!(BeadState::Escalated.as_str(), "escalated");
    }
}

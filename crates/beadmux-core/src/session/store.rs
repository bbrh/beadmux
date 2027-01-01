//! The session store: `<data>/projects/<hash>/sessions.json`.
//!
//! The file has the form `{ "version": 1, "sessions": [...] }`. The TUI and
//! the CLI can both write it. Each write takes an exclusive file lock on
//! `sessions.json.lock`, reads the file, changes the records, writes a
//! temporary file and renames it.
//!
//! [`SessionStore::load`] and [`SessionStore::update`] block the thread.
//! Async code calls [`SessionStore::load_async`] and
//! [`SessionStore::update_async`], which run them on a blocking thread.

use std::fs::{self, OpenOptions};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{CoreError, Result, io_err};
use crate::fsutil::{atomic_write, blocking, read_optional};
use crate::paths::Paths;
use crate::session::model::AgentSession;

/// The version of the store file that this program writes.
pub const STORE_VERSION: u32 = 1;

/// The session store of one workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionStore {
    path: PathBuf,
}

#[derive(Serialize, Deserialize)]
struct StoreFile {
    version: u32,
    #[serde(default)]
    sessions: Vec<AgentSession>,
}

impl SessionStore {
    /// Makes a store for an explicit file path.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// Makes the store of a workspace: `<data>/projects/<hash>/sessions.json`.
    pub fn for_workspace(paths: &Paths, workspace: &Path) -> Self {
        Self::new(paths.sessions_file(workspace))
    }

    /// The path of the store file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn lock_path(&self) -> PathBuf {
        let mut name = self
            .path
            .file_name()
            .map(|n| n.to_os_string())
            .unwrap_or_default();
        name.push(".lock");
        self.path.with_file_name(name)
    }

    /// Reads all records. A missing or empty file gives an empty list. The
    /// read does not take the lock: the rename makes each write atomic.
    pub fn load(&self) -> Result<Vec<AgentSession>> {
        let Some(bytes) = read_optional(&self.path)? else {
            return Ok(Vec::new());
        };
        if bytes.iter().all(u8::is_ascii_whitespace) {
            return Ok(Vec::new());
        }
        let file: StoreFile = serde_json::from_slice(&bytes).map_err(|source| CoreError::Json {
            path: self.path.clone(),
            source,
        })?;
        if file.version > STORE_VERSION {
            return Err(CoreError::UnsupportedStoreVersion {
                path: self.path.clone(),
                found: file.version,
                supported: STORE_VERSION,
            });
        }
        Ok(file.sessions)
    }

    /// Changes the records under an exclusive file lock. `change` gets the
    /// current records. The store writes the file only when the records
    /// changed. Returns the value of `change`.
    pub fn update<T>(&self, change: impl FnOnce(&mut Vec<AgentSession>) -> T) -> Result<T> {
        let lock_path = self.lock_path();
        if let Some(dir) = lock_path.parent() {
            fs::create_dir_all(dir).map_err(io_err("create directory", dir))?;
        }
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&lock_path)
            .map_err(io_err("open", &lock_path))?;
        let mut lock = fd_lock::RwLock::new(file);
        let _guard = loop {
            match lock.write() {
                Ok(guard) => break guard,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) => return Err(io_err("lock", &lock_path)(e)),
            }
        };
        let before = self.load()?;
        let mut sessions = before.clone();
        let value = change(&mut sessions);
        if sessions != before {
            let file = StoreFile {
                version: STORE_VERSION,
                sessions,
            };
            let mut bytes = serde_json::to_vec_pretty(&file).map_err(|source| CoreError::Json {
                path: self.path.clone(),
                source,
            })?;
            bytes.push(b'\n');
            atomic_write(&self.path, &bytes)?;
        }
        Ok(value)
    }

    /// Reads all records like [`SessionStore::load`], on a blocking thread.
    pub async fn load_async(&self) -> Result<Vec<AgentSession>> {
        let store = self.clone();
        blocking(move || store.load()).await
    }

    /// Changes the records like [`SessionStore::update`], on a blocking
    /// thread. The lock wait and `change` run on that thread.
    pub async fn update_async<T, F>(&self, change: F) -> Result<T>
    where
        F: FnOnce(&mut Vec<AgentSession>) -> T + Send + 'static,
        T: Send + 'static,
    {
        let store = self.clone();
        blocking(move || store.update(change)).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};

    fn session(name: &str) -> AgentSession {
        AgentSession {
            name: name.to_string(),
            bead_id: name.trim_start_matches("bdm-").to_string(),
            agent: "claude".to_string(),
            workdir: PathBuf::from("/repo"),
            agent_session_id: Some("5f0c3c1e-4b7a-4b8e-9d3a-0e6f2f1d9a10".to_owned()),
            created_at: Utc.with_ymd_and_hms(2026, 12, 4, 10, 0, 0).unwrap(),
            resumed_at: None,
            start_prompt: false,
            ended_at: None,
            exit_code: None,
            review: None,
            branch_review: None,
            validation: None,
            reading: None,
            worktree: None,
            wrapper: Some(Vec::new()),
            sandbox: None,
            model: None,
            effort: None,
            custom_name: None,
            owner: None,
            promotion: None,
            paths: None,
            start_commit: None,
            root_start: None,
            root_lock: None,
            run: None,
        }
    }

    #[test]
    fn a_file_of_an_older_bdm_without_the_owner_loads() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new(dir.path().join("sessions.json"));
        let old = r#"{
          "version": 1,
          "sessions": [
            {"name": "bdm-root-app", "bead_id": "", "agent": "claude",
             "workdir": "/repo", "agent_session_id": null,
             "created_at": "2026-12-04T10:00:00Z", "ended_at": null,
             "exit_code": null, "wrapper": [], "sandbox": false},
            {"name": "bdm-x_1", "bead_id": "x.1", "agent": "codex",
             "workdir": "/repo", "agent_session_id": null,
             "created_at": "2026-12-04T10:00:00Z"}
          ]
        }"#;
        fs::write(store.path(), old).unwrap();
        let loaded = store.load().unwrap();
        assert_eq!(loaded.len(), 2);
        assert!(loaded.iter().all(|session| session.owner.is_none()));
        // A change of another field writes no owner field.
        store
            .update(|sessions| sessions[1].custom_name = Some("Login".to_owned()))
            .unwrap();
        let text = fs::read_to_string(store.path()).unwrap();
        assert!(!text.contains("owner"), "{text}");
        assert_eq!(
            store.load().unwrap()[1].custom_name.as_deref(),
            Some("Login")
        );
    }

    #[test]
    fn the_start_state_of_the_project_root_survives_a_reload() {
        use crate::root_changes::{RootHead, RootStart, StartFile};
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new(dir.path().join("sessions.json"));
        let old = r#"{"version": 1, "sessions": [
            {"name": "bdm-root-app", "bead_id": "", "agent": "claude",
             "workdir": "/repo", "agent_session_id": null,
             "created_at": "2026-12-04T10:00:00Z"}
        ]}"#;
        fs::write(store.path(), old).unwrap();
        // A record of an older bdm has no start state.
        assert_eq!(store.load().unwrap()[0].root_start, None);
        store.update(|list| list.push(session("bdm-x"))).unwrap();
        let text = fs::read_to_string(store.path()).unwrap();
        assert!(!text.contains("root_start"), "{text}");

        let file = StartFile::File {
            len: 3,
            modified: 1_796_378_400_123_456_789,
            hash: Some(u64::MAX),
        };
        let files = [
            ("notes.txt".to_owned(), file),
            ("gone.txt".to_owned(), StartFile::Missing),
            ("link".to_owned(), StartFile::Link { hash: 1 }),
            ("sub".to_owned(), StartFile::Other),
        ];
        let starts = [
            RootStart {
                head: RootHead::Branch("main".to_owned()),
                files: Some(files.into_iter().collect()),
            },
            RootStart {
                head: RootHead::Detached("4f2a1b0".to_owned()),
                files: None,
            },
        ];
        for start in starts {
            store
                .update(|list| list[0].root_start = Some(start.clone()))
                .unwrap();
            assert_eq!(store.load().unwrap()[0].root_start, Some(start));
        }
    }

    #[test]
    fn missing_and_empty_files_give_no_records() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new(dir.path().join("p/sessions.json"));
        assert!(store.load().unwrap().is_empty());
        fs::create_dir_all(dir.path().join("p")).unwrap();
        fs::write(store.path(), "  \n").unwrap();
        assert!(store.load().unwrap().is_empty());
    }

    #[test]
    fn update_writes_versioned_file() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new(dir.path().join("p/sessions.json"));
        let count = store
            .update(|sessions| {
                sessions.push(session("bdm-a"));
                sessions.len()
            })
            .unwrap();
        assert_eq!(count, 1);
        let raw: serde_json::Value =
            serde_json::from_slice(&fs::read(store.path()).unwrap()).unwrap();
        assert_eq!(raw["version"], 1);
        assert_eq!(raw["sessions"][0]["name"], "bdm-a");
        let loaded = store.load().unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].name, "bdm-a");
    }

    #[test]
    fn update_without_change_does_not_write() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new(dir.path().join("sessions.json"));
        store.update(|_| ()).unwrap();
        assert!(!store.path().exists());
    }

    #[test]
    fn newer_version_is_an_error_and_bad_json_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new(dir.path().join("sessions.json"));
        fs::write(store.path(), r#"{"version": 2, "sessions": []}"#).unwrap();
        assert!(matches!(
            store.load(),
            Err(CoreError::UnsupportedStoreVersion { found: 2, .. })
        ));
        fs::write(store.path(), "{").unwrap();
        assert!(matches!(store.load(), Err(CoreError::Json { .. })));
        // A failed read stops the update, so the file is not overwritten.
        assert!(store.update(|s| s.push(session("bdm-x"))).is_err());
        assert_eq!(fs::read_to_string(store.path()).unwrap(), "{");
    }

    #[tokio::test]
    async fn async_calls_read_and_change_the_same_file() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new(dir.path().join("p/sessions.json"));
        let count = store
            .update_async(|sessions| {
                sessions.push(session("bdm-a"));
                sessions.len()
            })
            .await
            .unwrap();
        assert_eq!(count, 1);
        assert_eq!(store.load_async().await.unwrap(), store.load().unwrap());
        assert_eq!(store.load_async().await.unwrap()[0].name, "bdm-a");
    }

    #[test]
    fn concurrent_updates_lose_no_record() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("p/sessions.json");
        let threads = 8;
        let per_thread = 20;
        let handles: Vec<_> = (0..threads)
            .map(|t| {
                let store = SessionStore::new(path.clone());
                std::thread::spawn(move || {
                    for i in 0..per_thread {
                        store
                            .update(|sessions| sessions.push(session(&format!("bdm-{t}_{i}"))))
                            .unwrap();
                    }
                })
            })
            .collect();
        for handle in handles {
            handle.join().unwrap();
        }
        let sessions = SessionStore::new(path).load().unwrap();
        assert_eq!(sessions.len(), threads * per_thread);
        let mut names: Vec<_> = sessions.iter().map(|s| s.name.clone()).collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), threads * per_thread);
    }
}

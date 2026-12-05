//! The last events journal record that `bdm` saw in one workspace:
//! `<data>/projects/<hash>/journal.json` (ARCHITECTURE 7.3).
//!
//! At the next start, the journal follow starts after this record, and not
//! at the first record that `bd` keeps. The file has the form
//! `{ "seq": 41, "ts": "2026-12-04T22:18:54Z", "op": "update", "issue_id": "bdm-x" }`.

use std::path::{Path, PathBuf};

use beadmux_beads::JournalRecord;

use crate::error::{CoreError, Result};
use crate::fsutil::{atomic_write, read_optional};
use crate::paths::Paths;

/// The journal mark file of one workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JournalMarkFile {
    path: PathBuf,
}

impl JournalMarkFile {
    /// Makes the mark file for an explicit path.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// Makes the mark file of a workspace:
    /// `<data>/projects/<hash>/journal.json`.
    pub fn for_workspace(paths: &Paths, workspace: &Path) -> Self {
        Self::new(paths.journal_mark_file(workspace))
    }

    /// The path of the mark file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Reads the record. A missing file gives `None`. A file that `bdm`
    /// cannot read or parse also gives `None`, with a log warning.
    pub fn load(&self) -> Option<JournalRecord> {
        match self.try_load() {
            Ok(record) => record,
            Err(err) => {
                tracing::warn!(%err, "bdm ignores the journal mark file");
                None
            }
        }
    }

    fn try_load(&self) -> Result<Option<JournalRecord>> {
        let Some(bytes) = read_optional(&self.path)? else {
            return Ok(None);
        };
        serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|source| CoreError::Json {
                path: self.path.clone(),
                source,
            })
    }

    /// Writes the record atomically. It creates the parent directories.
    pub fn save(&self, record: &JournalRecord) -> Result<()> {
        let mut bytes = serde_json::to_vec_pretty(record).map_err(|source| CoreError::Json {
            path: self.path.clone(),
            source,
        })?;
        bytes.push(b'\n');
        atomic_write(&self.path, &bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use beadmux_beads::BeadId;

    fn record(seq: u64) -> JournalRecord {
        JournalRecord {
            seq,
            ts: "2026-12-04T22:18:54Z".to_owned(),
            op: "update".to_owned(),
            issue_id: BeadId::from("bdm-x"),
        }
    }

    #[test]
    fn save_then_load_gives_the_same_record() {
        let dir = tempfile::tempdir().unwrap();
        let file = JournalMarkFile::new(dir.path().join("projects/abc/journal.json"));
        file.save(&record(41)).unwrap();
        assert_eq!(file.load(), Some(record(41)));
        file.save(&record(42)).unwrap();
        assert_eq!(file.load(), Some(record(42)));
        let text = std::fs::read_to_string(file.path()).unwrap();
        assert_eq!(
            text,
            "{\n  \"seq\": 42,\n  \"ts\": \"2026-12-04T22:18:54Z\",\n  \"op\": \"update\",\n  \"issue_id\": \"bdm-x\"\n}\n"
        );
    }

    #[test]
    fn a_missing_or_bad_file_gives_none() {
        let dir = tempfile::tempdir().unwrap();
        let file = JournalMarkFile::new(dir.path().join("journal.json"));
        assert_eq!(file.load(), None);
        for bad in [
            "",
            "not json",
            "{\"seq\": 4}",
            "{\"seq\": -1, \"op\": \"update\", \"issue_id\": \"bdm-x\"}",
        ] {
            std::fs::write(file.path(), bad).unwrap();
            assert_eq!(file.load(), None, "{bad:?}");
        }
        // A directory in place of the file.
        let file = JournalMarkFile::new(dir.path());
        assert_eq!(file.load(), None);
    }

    #[test]
    fn a_failed_save_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("blocker");
        std::fs::write(&blocker, "").unwrap();
        let file = JournalMarkFile::new(blocker.join("journal.json"));
        assert!(file.save(&record(1)).is_err());
    }

    #[test]
    fn the_file_of_a_workspace_is_in_its_project_dir() {
        let paths = Paths::new("/c", "/d");
        let workspace = Path::new("/repo/.beads");
        let file = JournalMarkFile::for_workspace(&paths, workspace);
        assert_eq!(
            file.path(),
            paths.project_dir(workspace).join("journal.json")
        );
    }
}

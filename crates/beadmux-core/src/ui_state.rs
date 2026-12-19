//! The TUI state that `bdm` keeps for the next start:
//! `<data>/projects/<hash>/ui.json`.
//!
//! The file has the form `{ "tree_width": 45, "tree_width_setting": 40,
//! "sort": "updated", "sort_setting": "default" }`. `tree_width_setting` is
//! the value of `ui.tree_width` at the write, and `sort_setting` is the value
//! of `beads.sort` at the write. When a setting changed after the write, the
//! setting wins.

use std::path::{Path, PathBuf};

use beadmux_beads::TreeSort;
use serde::{Deserialize, Serialize};

use crate::config::TREE_WIDTH_RANGE;
use crate::error::{CoreError, Result};
use crate::fsutil::{atomic_write, read_optional};
use crate::paths::Paths;

/// The content of the state file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiState {
    /// The last width of the tree panel, in percent of the screen width.
    pub tree_width: u16,
    /// The value of `ui.tree_width` when `bdm` wrote the file.
    pub tree_width_setting: u16,
    /// The last sort mode of the bead list. A file of an older `bdm` does
    /// not have it.
    #[serde(default)]
    pub sort: TreeSort,
    /// The value of `beads.sort` when `bdm` wrote the file.
    #[serde(default)]
    pub sort_setting: TreeSort,
}

impl UiState {
    /// The start sort mode of the bead list for the setting `beads.sort`.
    /// The saved sort mode wins only when the setting did not change after
    /// the write.
    pub fn start_sort(state: Option<&UiState>, setting: TreeSort) -> TreeSort {
        state
            .filter(|s| s.sort_setting == setting)
            .map_or(setting, |s| s.sort)
    }

    /// The start width of the tree panel for the setting `ui.tree_width`.
    /// The saved width wins only when the setting did not change after the
    /// write and the saved width is in [`TREE_WIDTH_RANGE`].
    pub fn start_tree_width(state: Option<&UiState>, setting: u16) -> u16 {
        state
            .filter(|s| s.tree_width_setting == setting && TREE_WIDTH_RANGE.contains(&s.tree_width))
            .map_or(setting, |s| s.tree_width)
    }
}

/// The state file of one workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiStateFile {
    path: PathBuf,
}

impl UiStateFile {
    /// Makes the state file for an explicit path.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// Makes the state file of a workspace: `<data>/projects/<hash>/ui.json`.
    pub fn for_workspace(paths: &Paths, workspace: &Path) -> Self {
        Self::new(paths.ui_state_file(workspace))
    }

    /// The path of the state file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Reads the state. A missing file gives `None`. A file that `bdm`
    /// cannot read or parse also gives `None`, with a log warning.
    pub fn load(&self) -> Option<UiState> {
        match self.try_load() {
            Ok(state) => state,
            Err(err) => {
                tracing::warn!(%err, "bdm ignores the TUI state file");
                None
            }
        }
    }

    fn try_load(&self) -> Result<Option<UiState>> {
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

    /// Writes the state atomically. It creates the parent directories.
    pub fn save(&self, state: &UiState) -> Result<()> {
        let mut bytes = serde_json::to_vec_pretty(state).map_err(|source| CoreError::Json {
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

    fn state(tree_width: u16, tree_width_setting: u16) -> UiState {
        UiState {
            tree_width,
            tree_width_setting,
            sort: TreeSort::Default,
            sort_setting: TreeSort::Default,
        }
    }

    fn sorted(sort: TreeSort, sort_setting: TreeSort) -> UiState {
        UiState {
            sort,
            sort_setting,
            ..state(45, 40)
        }
    }

    #[test]
    fn save_then_load_gives_the_same_state() {
        let dir = tempfile::tempdir().unwrap();
        let file = UiStateFile::new(dir.path().join("projects/abc/ui.json"));
        file.save(&state(45, 40)).unwrap();
        assert_eq!(file.load(), Some(state(45, 40)));
        file.save(&state(30, 40)).unwrap();
        assert_eq!(file.load(), Some(state(30, 40)));
        let saved = sorted(TreeSort::Updated, TreeSort::Priority);
        file.save(&saved).unwrap();
        assert_eq!(file.load(), Some(saved));
        let text = std::fs::read_to_string(file.path()).unwrap();
        assert_eq!(
            text,
            "{\n  \"tree_width\": 45,\n  \"tree_width_setting\": 40,\n  \
             \"sort\": \"updated\",\n  \"sort_setting\": \"priority\"\n}\n"
        );
    }

    #[test]
    fn a_file_without_a_sort_mode_gives_the_default_sort_mode() {
        let dir = tempfile::tempdir().unwrap();
        let file = UiStateFile::new(dir.path().join("ui.json"));
        let text = "{\"tree_width\": 45, \"tree_width_setting\": 40}";
        std::fs::write(file.path(), text).unwrap();
        assert_eq!(file.load(), Some(state(45, 40)));
    }

    #[test]
    fn a_missing_or_bad_file_gives_none() {
        let dir = tempfile::tempdir().unwrap();
        let file = UiStateFile::new(dir.path().join("ui.json"));
        assert_eq!(file.load(), None);
        for bad in [
            "",
            "not json",
            "{\"tree_width\": 45}",
            "{\"tree_width\": -1, \"tree_width_setting\": 40}",
            "{\"tree_width\": \"45\", \"tree_width_setting\": 40}",
            "{\"tree_width\": 45, \"tree_width_setting\": 40, \"sort\": \"id\"}",
        ] {
            std::fs::write(file.path(), bad).unwrap();
            assert_eq!(file.load(), None, "{bad:?}");
        }
        // A directory in place of the file.
        let file = UiStateFile::new(dir.path());
        assert_eq!(file.load(), None);
    }

    #[test]
    fn an_unknown_field_does_not_make_the_file_bad() {
        let dir = tempfile::tempdir().unwrap();
        let file = UiStateFile::new(dir.path().join("ui.json"));
        let text = "{\"tree_width\": 45, \"tree_width_setting\": 40, \"other\": true}";
        std::fs::write(file.path(), text).unwrap();
        assert_eq!(file.load(), Some(state(45, 40)));
    }

    #[test]
    fn a_failed_save_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("blocker");
        std::fs::write(&blocker, "").unwrap();
        let file = UiStateFile::new(blocker.join("ui.json"));
        assert!(file.save(&state(45, 40)).is_err());
    }

    #[test]
    fn the_saved_width_wins_only_for_the_same_setting() {
        assert_eq!(UiState::start_tree_width(None, 40), 40);
        assert_eq!(UiState::start_tree_width(Some(&state(55, 40)), 40), 55);
        assert_eq!(
            UiState::start_tree_width(Some(&state(55, 40)), 30),
            30,
            "the setting changed after the write"
        );
        assert_eq!(
            UiState::start_tree_width(Some(&state(95, 40)), 40),
            40,
            "the saved width is out of the range"
        );
    }

    #[test]
    fn the_saved_sort_mode_wins_only_for_the_same_setting() {
        let start = |state: Option<UiState>, setting| UiState::start_sort(state.as_ref(), setting);
        assert_eq!(start(None, TreeSort::Default), TreeSort::Default);
        assert_eq!(start(None, TreeSort::Priority), TreeSort::Priority);
        let saved = sorted(TreeSort::Updated, TreeSort::Default);
        assert_eq!(start(Some(saved), TreeSort::Default), TreeSort::Updated);
        assert_eq!(
            start(Some(saved), TreeSort::Created),
            TreeSort::Created,
            "the setting changed after the write"
        );
        let saved = sorted(TreeSort::Default, TreeSort::Priority);
        assert_eq!(
            start(Some(saved), TreeSort::Priority),
            TreeSort::Default,
            "the saved sort mode is the default one"
        );
        assert_eq!(
            start(Some(state(45, 40)), TreeSort::Priority),
            TreeSort::Priority,
            "a file without a sort mode"
        );
    }

    #[test]
    fn the_file_of_a_workspace_is_in_its_project_dir() {
        let paths = Paths::new("/c", "/d");
        let workspace = Path::new("/repo/.beads");
        let file = UiStateFile::for_workspace(&paths, workspace);
        assert_eq!(file.path(), paths.project_dir(workspace).join("ui.json"));
    }
}

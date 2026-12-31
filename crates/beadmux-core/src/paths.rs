//! Configuration, data and log directories, and the paths derived from them.
//!
//! The defaults come from the `directories` crate. The environment variables
//! [`CONFIG_DIR_ENV`] and [`DATA_DIR_ENV`] override them. Tests and development
//! use these variables.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use directories::ProjectDirs;

use crate::error::{CoreError, Result};

/// The environment variable that overrides the configuration directory.
pub const CONFIG_DIR_ENV: &str = "BDM_CONFIG_DIR";
/// The environment variable that overrides the data directory.
pub const DATA_DIR_ENV: &str = "BDM_DATA_DIR";
/// The name of the project configuration file in the project root.
pub const PROJECT_CONFIG_FILE: &str = ".bdm.toml";
/// The name of the result file in the result directory of a session
/// ([`Paths::session_result_dir`]).
pub const RESULT_FILE_NAME: &str = "result.md";
/// The name of the result of a reader session in its result directory. The
/// agent writes it in its sandbox.
pub const READING_FILE_NAME: &str = "reading.json";
/// The result file of the reviewer of a course (ARCHITECTURE 8.43), in its
/// result directory.
pub const COMPLETENESS_FILE_NAME: &str = "completeness.json";
/// The change that the reviewer of a course examines, in its result
/// directory. `bdm` writes it at the start.
pub const CHANGE_FILE_NAME: &str = "change.diff";
/// The name of the check list in the result directory of a validation
/// session. `bdm` writes it at the start, and the session reads it.
pub const CHECK_REQUEST_FILE_NAME: &str = "checks-request.json";
/// The name of the file with the check results in the result directory of a
/// validation session. `bdm run-checks` writes it in the sandbox.
pub const CHECK_REPORT_FILE_NAME: &str = "checks.json";

/// The configuration directory and the data directory of `bdm`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    config_dir: PathBuf,
    data_dir: PathBuf,
}

impl Paths {
    /// Makes paths from two explicit directories.
    pub fn new(config_dir: impl Into<PathBuf>, data_dir: impl Into<PathBuf>) -> Self {
        Self {
            config_dir: config_dir.into(),
            data_dir: data_dir.into(),
        }
    }

    /// Reads the directories from the process environment, with the platform
    /// defaults as the fallback.
    pub fn from_env() -> Result<Self> {
        Self::from_lookup(|key| std::env::var_os(key))
    }

    /// Reads the directories with `lookup` as the environment. An empty value
    /// counts as not set. A relative value becomes absolute.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<OsString>) -> Result<Self> {
        let config = env_dir(&lookup, CONFIG_DIR_ENV);
        let data = env_dir(&lookup, DATA_DIR_ENV);
        let (config_dir, data_dir) = match (config, data) {
            (Some(config), Some(data)) => (config, data),
            (config, data) => {
                let dirs = ProjectDirs::from("", "", "bdm").ok_or(CoreError::NoHomeDir)?;
                (
                    config.unwrap_or_else(|| dirs.config_dir().to_path_buf()),
                    data.unwrap_or_else(|| dirs.data_dir().to_path_buf()),
                )
            }
        };
        Ok(Self::new(config_dir, data_dir))
    }

    /// The configuration directory.
    pub fn config_dir(&self) -> &Path {
        &self.config_dir
    }

    /// The data directory.
    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    /// `<config>/config.toml`, the global configuration file.
    pub fn config_file(&self) -> PathBuf {
        self.config_dir.join("config.toml")
    }

    /// `<config>/agents`, the directory of user agent definitions.
    pub fn agents_dir(&self) -> PathBuf {
        self.config_dir.join("agents")
    }

    /// `<data>/logs`.
    pub fn logs_dir(&self) -> PathBuf {
        self.data_dir.join("logs")
    }

    /// `<data>/logs/bdm.log`.
    pub fn log_file(&self) -> PathBuf {
        self.logs_dir().join("bdm.log")
    }

    /// `<data>/tmux.conf`, the configuration file of the tmux server of `bdm`.
    pub fn tmux_conf_file(&self) -> PathBuf {
        self.data_dir.join("tmux.conf")
    }

    /// `<data>/edit`, the directory of the temporary files of the editor
    /// (`Ctrl-g` in the TUI).
    pub fn edit_dir(&self) -> PathBuf {
        self.data_dir.join("edit")
    }

    /// `<data>/vercel`, the directory of the private directories of the
    /// Vercel CLI ([`crate::vercel::list`]). The sandbox of an agent session
    /// must not have a write path that contains it, so it is not below
    /// `<data>/sessions`.
    pub fn vercel_dir(&self) -> PathBuf {
        self.data_dir.join("vercel")
    }

    /// `<data>/hooks`, the directory of hook records.
    pub fn hooks_dir(&self) -> PathBuf {
        self.data_dir.join("hooks")
    }

    /// `<data>/hooks/<session>.json`, the hook record of one session.
    pub fn hook_record_file(&self, session: &str) -> PathBuf {
        self.hooks_dir().join(format!("{session}.json"))
    }

    /// `<data>/sessions/<session>`.
    pub fn session_dir(&self, session: &str) -> PathBuf {
        self.data_dir.join("sessions").join(session)
    }

    /// `<data>/sessions/<session>/settings.json`, the agent settings file of one session.
    pub fn session_settings_file(&self, session: &str) -> PathBuf {
        self.session_dir(session).join("settings.json")
    }

    /// `<data>/sessions/<session>/plugin`, the plugin directory of a project
    /// session ([`crate::agent::plugin`]).
    pub fn session_plugin_dir(&self, session: &str) -> PathBuf {
        self.session_dir(session).join("plugin")
    }

    /// `<data>/sessions/<session>/plan.json`, the plan file of `bdm
    /// agent-exec` for a sandboxed session.
    pub fn session_plan_file(&self, session: &str) -> PathBuf {
        self.session_dir(session).join("plan.json")
    }

    /// `<data>/sessions/<session>/send.lock`. A send of a follow-up prompt
    /// holds a lock on it ([`crate::runtime::Runtime::send_prompt`]).
    pub fn session_send_lock_file(&self, session: &str) -> PathBuf {
        self.session_dir(session).join("send.lock")
    }

    /// `<data>/sessions/<session>/dolt`, the Dolt root (`DOLT_ROOT_PATH`) of
    /// a sandboxed session.
    pub fn session_dolt_dir(&self, session: &str) -> PathBuf {
        self.session_dir(session).join("dolt")
    }

    /// `<data>/sessions/<session>/result`, the result directory of a helper
    /// session (ARCHITECTURE 8.20). The sandbox of a helper session can
    /// write it. The other files of the session directory stay out of reach.
    pub fn session_result_dir(&self, session: &str) -> PathBuf {
        self.session_dir(session).join("result")
    }

    /// `<data>/sessions/<session>/result/result.md`, the result file of a
    /// helper session. The agent writes its result there, and `bdm result`
    /// prints it.
    pub fn session_result_file(&self, session: &str) -> PathBuf {
        self.session_result_dir(session).join(RESULT_FILE_NAME)
    }

    /// `<data>/pool`: the slot files for heavy commands of all projects
    /// ([`crate::heavy`]). A sandboxed agent can read it, but not write it.
    pub fn pool_dir(&self) -> PathBuf {
        self.data_dir.join("pool")
    }

    /// `<data>/slots`: the reservations of agent starts of all projects
    /// ([`crate::slots`]). A sandboxed agent cannot read it, because a lock on
    /// a file needs only read access.
    pub fn slots_dir(&self) -> PathBuf {
        self.data_dir.join("slots")
    }

    /// `<data>/usage`: the usage counts of all projects ([`crate::usage`]).
    pub fn usage_dir(&self) -> PathBuf {
        self.data_dir.join("usage")
    }

    /// `<data>/capacity`: the last limits of each provider
    /// ([`crate::capacity`]).
    pub fn capacity_dir(&self) -> PathBuf {
        self.data_dir.join("capacity")
    }

    /// `<data>/capacity/<provider>.json`.
    pub fn capacity_file(&self, provider: &str) -> PathBuf {
        self.capacity_dir().join(format!("{provider}.json"))
    }

    /// `<data>/capacity-work`: the locks and the state of the writers of
    /// [`Paths::capacity_dir`]. A sandboxed agent must not read it, because a
    /// lock on a file needs only read access.
    pub fn capacity_work_dir(&self) -> PathBuf {
        self.data_dir.join("capacity-work")
    }

    /// `<data>/projects/<hash>`. The hash comes from the canonical workspace path.
    pub fn project_dir(&self, workspace: &Path) -> PathBuf {
        self.data_dir
            .join("projects")
            .join(workspace_hash(&canonical_path(workspace)))
    }

    /// `<data>/projects/<hash>/sessions.json`, the session store of one workspace.
    pub fn sessions_file(&self, workspace: &Path) -> PathBuf {
        self.project_dir(workspace).join("sessions.json")
    }

    /// `<data>/projects/<hash>/ui.json`, the TUI state of one workspace.
    pub fn ui_state_file(&self, workspace: &Path) -> PathBuf {
        self.project_dir(workspace).join("ui.json")
    }

    /// `<data>/projects/<hash>/journal.json`, the last events journal record
    /// that `bdm` saw in one workspace.
    pub fn journal_mark_file(&self, workspace: &Path) -> PathBuf {
        self.project_dir(workspace).join("journal.json")
    }

    /// `<data>/projects/<hash>/worktree.lock`. A worktree start holds a lock
    /// on it while it selects the branch and runs `git worktree add`.
    pub fn worktree_lock_file(&self, workspace: &Path) -> PathBuf {
        self.project_dir(workspace).join("worktree.lock")
    }

    /// `<data>/projects/<hash>/promotions.json`, the beads whose work got to a
    /// stage ([`crate::promoter`]).
    pub fn promotions_file(&self, workspace: &Path) -> PathBuf {
        self.project_dir(workspace).join("promotions.json")
    }

    /// `<data>/projects/<hash>/pull/`: the request for a pull of the project
    /// root ([`crate::root_pull`]).
    pub fn root_pull_dir(&self, workspace: &Path) -> PathBuf {
        self.project_dir(workspace).join("pull")
    }

    /// `<data>/projects/<hash>/starts/`: one lock file for each session name
    /// that a start holds.
    pub fn starts_dir(&self, workspace: &Path) -> PathBuf {
        self.project_dir(workspace).join("starts")
    }

    /// `<data>/projects/<hash>/runs/`: one directory for each delegated run
    /// of one workspace (ARCHITECTURE 8.21).
    pub fn runs_dir(&self, workspace: &Path) -> PathBuf {
        self.project_dir(workspace).join("runs")
    }

    /// `<data>/projects/<hash>/courses/`: the course library of one workspace
    /// ([`crate::course`]).
    pub fn courses_dir(&self, workspace: &Path) -> PathBuf {
        self.project_dir(workspace).join("courses")
    }

    /// `<data>/projects/<hash>/voyages/`: one directory for each start of a
    /// course ([`crate::course`]).
    pub fn voyages_dir(&self, workspace: &Path) -> PathBuf {
        self.project_dir(workspace).join("voyages")
    }
}

/// `<project root>/.bdm.toml`.
pub fn project_config_file(project_root: &Path) -> PathBuf {
    project_root.join(PROJECT_CONFIG_FILE)
}

/// Returns the canonical form of `path`. When the path does not exist, it
/// returns the absolute form.
pub fn canonical_path(path: &Path) -> PathBuf {
    std::fs::canonicalize(path)
        .or_else(|_| std::path::absolute(path))
        .unwrap_or_else(|_| path.to_path_buf())
}

/// Returns a stable hash of a workspace path: FNV-1a 64 over the path bytes,
/// as 16 lowercase hex characters. The value does not change between runs or
/// Rust versions. The caller gives the canonical path.
pub fn workspace_hash(path: &Path) -> String {
    format!("{:016x}", fnv1a_64(path.as_os_str().as_encoded_bytes()))
}

pub(crate) fn fnv1a_64(bytes: &[u8]) -> u64 {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    bytes
        .iter()
        .fold(OFFSET, |hash, &b| (hash ^ u64::from(b)).wrapping_mul(PRIME))
}

fn env_dir(lookup: &impl Fn(&str) -> Option<OsString>, key: &str) -> Option<PathBuf> {
    let value = lookup(key).filter(|v| !v.is_empty())?;
    let path = PathBuf::from(value);
    Some(std::path::absolute(&path).unwrap_or(path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn lookup(map: HashMap<&'static str, &'static str>) -> impl Fn(&str) -> Option<OsString> {
        move |key| map.get(key).map(OsString::from)
    }

    #[test]
    fn env_overrides_both_dirs() {
        let paths = Paths::from_lookup(lookup(HashMap::from([
            (CONFIG_DIR_ENV, "/c"),
            (DATA_DIR_ENV, "/d"),
        ])))
        .unwrap();
        assert_eq!(paths.config_dir(), Path::new("/c"));
        assert_eq!(paths.data_dir(), Path::new("/d"));
    }

    #[test]
    fn empty_env_value_uses_the_default() {
        let paths = Paths::from_lookup(lookup(HashMap::from([
            (CONFIG_DIR_ENV, ""),
            (DATA_DIR_ENV, "/d"),
        ])))
        .unwrap();
        assert!(paths.config_dir().ends_with("bdm"));
        assert_eq!(paths.data_dir(), Path::new("/d"));
    }

    #[test]
    fn relative_env_value_becomes_absolute() {
        let paths = Paths::from_lookup(lookup(HashMap::from([
            (CONFIG_DIR_ENV, "rel/c"),
            (DATA_DIR_ENV, "rel/d"),
        ])))
        .unwrap();
        assert!(paths.config_dir().is_absolute());
        assert!(paths.data_dir().ends_with("rel/d"));
    }

    #[test]
    fn derived_paths() {
        let paths = Paths::new("/c", "/d");
        assert_eq!(paths.config_file(), Path::new("/c/config.toml"));
        assert_eq!(paths.agents_dir(), Path::new("/c/agents"));
        assert_eq!(paths.log_file(), Path::new("/d/logs/bdm.log"));
        assert_eq!(paths.tmux_conf_file(), Path::new("/d/tmux.conf"));
        assert_eq!(paths.edit_dir(), Path::new("/d/edit"));
        assert_eq!(paths.vercel_dir(), Path::new("/d/vercel"));
        assert_eq!(paths.pool_dir(), Path::new("/d/pool"));
        assert_eq!(
            paths.hook_record_file("bdm-x_1"),
            Path::new("/d/hooks/bdm-x_1.json")
        );
        assert_eq!(
            paths.session_settings_file("bdm-x_1"),
            Path::new("/d/sessions/bdm-x_1/settings.json")
        );
        assert_eq!(
            paths.session_plugin_dir("bdm-x_1"),
            Path::new("/d/sessions/bdm-x_1/plugin")
        );
        assert_eq!(
            paths.session_result_dir("bdm-x_1"),
            Path::new("/d/sessions/bdm-x_1/result")
        );
        assert_eq!(
            paths.session_result_file("bdm-x_1"),
            Path::new("/d/sessions/bdm-x_1/result/result.md")
        );
        assert_eq!(
            project_config_file(Path::new("/repo")),
            Path::new("/repo/.bdm.toml")
        );
    }

    #[test]
    fn sessions_file_uses_the_hash_of_the_canonical_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join(".beads");
        std::fs::create_dir(&ws).unwrap();
        let paths = Paths::new("/c", "/d");
        let expected = Path::new("/d/projects")
            .join(workspace_hash(&std::fs::canonicalize(&ws).unwrap()))
            .join("sessions.json");
        assert_eq!(paths.sessions_file(&ws), expected);
        // A path with `..` gives the same file.
        let indirect = ws.join("..").join(".beads");
        assert_eq!(paths.sessions_file(&indirect), expected);
    }

    #[test]
    fn workspace_hash_is_fnv1a_64() {
        // Reference vectors of FNV-1a 64.
        assert_eq!(fnv1a_64(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a_64(b"a"), 0xaf63_dc4c_8601_ec8c);
        assert_eq!(fnv1a_64(b"foobar"), 0x8594_4171_f739_67e8);
        let hash = workspace_hash(Path::new("/repo/.beads"));
        assert_eq!(hash.len(), 16);
        assert_eq!(hash, workspace_hash(Path::new("/repo/.beads")));
        assert_ne!(hash, workspace_hash(Path::new("/other/.beads")));
    }
}

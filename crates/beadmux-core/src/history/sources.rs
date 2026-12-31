//! The directories where the providers keep their conversations.
//!
//! | Provider | Directory | Override |
//! | --- | --- | --- |
//! | Claude Code | `~/.claude/projects/<directory name>/<session id>.jsonl` | `CLAUDE_CONFIG_DIR` |
//! | Codex | `~/.codex/sessions/<year>/<month>/<day>/rollout-*.jsonl` and `~/.codex/archived_sessions/` | `CODEX_HOME` |
//! | OpenCode | `~/.local/share/opencode/` | `XDG_DATA_HOME` |
//!
//! OpenCode has two storage formats in its directory: the SQLite database
//! `opencode.db` and JSON files in `storage/`.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use serde::Serialize;

use super::model::Provider;
use super::opencode;

/// The environment variable of the configuration directory of Claude Code.
pub const CLAUDE_DIR_ENV: &str = "CLAUDE_CONFIG_DIR";
/// The environment variable of the home directory of Codex.
pub const CODEX_DIR_ENV: &str = "CODEX_HOME";
/// The environment variable of the data directory that OpenCode uses.
pub const XDG_DATA_ENV: &str = "XDG_DATA_HOME";

/// The directories of the providers. `None`: the history does not read the
/// provider.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Sources {
    /// The configuration directory of Claude Code, for example `~/.claude`.
    pub claude: Option<PathBuf>,
    /// The home directory of Codex, for example `~/.codex`.
    pub codex: Option<PathBuf>,
    /// The data directory of OpenCode, for example
    /// `~/.local/share/opencode`.
    pub opencode: Option<PathBuf>,
}

impl Sources {
    /// The directories from the process environment and the home directory
    /// `home`.
    pub fn from_env(home: Option<&Path>) -> Sources {
        Self::from_lookup(|key| std::env::var_os(key), home)
    }

    /// The directories with `lookup` as the environment. An empty value and
    /// a relative value count as not set. Without a value and without a
    /// home directory, a provider has no directory.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<OsString>, home: Option<&Path>) -> Sources {
        let env = |key: &str| {
            lookup(key)
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
        };
        let in_home = |rel: &str| home.map(|home| home.join(rel));
        Sources {
            claude: env(CLAUDE_DIR_ENV).or_else(|| in_home(".claude")),
            codex: env(CODEX_DIR_ENV).or_else(|| in_home(".codex")),
            opencode: env(XDG_DATA_ENV)
                .or_else(|| in_home(".local/share"))
                .map(|data| data.join("opencode")),
        }
    }

    /// Keeps only the directories of `providers`.
    #[must_use]
    pub fn only(mut self, providers: &[Provider]) -> Sources {
        for provider in Provider::ALL {
            if !providers.contains(&provider) {
                *self.slot(provider) = None;
            }
        }
        self
    }

    /// The directory of `provider`.
    pub fn dir(&self, provider: Provider) -> Option<&Path> {
        match provider {
            Provider::Claude => self.claude.as_deref(),
            Provider::Codex => self.codex.as_deref(),
            Provider::Opencode => self.opencode.as_deref(),
        }
    }

    fn slot(&mut self, provider: Provider) -> &mut Option<PathBuf> {
        match provider {
            Provider::Claude => &mut self.claude,
            Provider::Codex => &mut self.codex,
            Provider::Opencode => &mut self.opencode,
        }
    }

    /// The directory with the conversation files of Claude Code.
    pub(crate) fn claude_projects(&self) -> Option<PathBuf> {
        self.claude.as_ref().map(|dir| dir.join("projects"))
    }

    /// The directories with the rollout files of Codex.
    pub(crate) fn codex_sessions(&self) -> Vec<PathBuf> {
        self.codex
            .iter()
            .flat_map(|dir| [dir.join("sessions"), dir.join("archived_sessions")])
            .collect()
    }

    /// The state of the directory of each provider. For Claude Code and
    /// Codex, the function reads only the type of the directory. For
    /// OpenCode, it also checks the storage format: it opens the database,
    /// but reads no text of a conversation.
    pub fn inventory(&self) -> Vec<SourceReport> {
        Provider::ALL
            .into_iter()
            .map(|provider| self.report(provider))
            .collect()
    }

    fn report(&self, provider: Provider) -> SourceReport {
        let (path, state) = match provider {
            Provider::Claude => match self.claude_projects() {
                Some(dir) => {
                    let state = dir_state(&dir);
                    (Some(dir), state)
                }
                None => (None, SourceState::Off),
            },
            Provider::Codex => match self.codex_sessions().into_iter().next() {
                Some(dir) => {
                    let state = dir_state(&dir);
                    (Some(dir), state)
                }
                None => (None, SourceState::Off),
            },
            Provider::Opencode => match &self.opencode {
                Some(dir) => {
                    let state = match dir_state(dir) {
                        SourceState::Found => opencode::unsupported(dir)
                            .map_or(SourceState::Found, SourceState::NotSupported),
                        other => other,
                    };
                    (Some(dir.clone()), state)
                }
                None => (None, SourceState::Off),
            },
        };
        SourceReport {
            provider,
            path,
            state,
        }
    }
}

/// The state of the directory of one provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "state", content = "reason")]
pub enum SourceState {
    /// The directory exists, and `bdm` reads it.
    Found,
    /// The directory does not exist: the provider has no conversations on
    /// this computer.
    Missing,
    /// `bdm` cannot read the directory.
    NotReadable(String),
    /// The directory exists, but `bdm` cannot read a storage format in it.
    /// The value names the format and the reason.
    NotSupported(String),
    /// The setting `history.providers` does not have the provider, or `bdm`
    /// does not know the home directory.
    Off,
}

impl SourceState {
    /// A short text for the status report.
    pub fn label(&self) -> String {
        match self {
            Self::Found => "found".to_owned(),
            Self::Missing => "no directory".to_owned(),
            Self::NotReadable(reason) => format!("not readable: {reason}"),
            Self::NotSupported(reason) => format!("found, but bdm cannot read {reason}"),
            Self::Off => "off".to_owned(),
        }
    }
}

/// The directory of one provider and its state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SourceReport {
    /// The provider.
    pub provider: Provider,
    /// The directory with the conversations. `None`: the provider is off.
    pub path: Option<PathBuf>,
    /// The state of the directory.
    #[serde(flatten)]
    pub state: SourceState,
}

fn dir_state(dir: &Path) -> SourceState {
    match std::fs::metadata(dir) {
        Ok(meta) if meta.is_dir() => SourceState::Found,
        Ok(_) => SourceState::NotReadable("not a directory".to_owned()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => SourceState::Missing,
        Err(err) => SourceState::NotReadable(err.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn lookup(map: HashMap<&'static str, &'static str>) -> impl Fn(&str) -> Option<OsString> {
        move |key| map.get(key).map(OsString::from)
    }

    #[test]
    fn the_defaults_are_in_the_home_directory() {
        let sources = Sources::from_lookup(lookup(HashMap::new()), Some(Path::new("/home/u")));
        assert_eq!(
            sources.claude.as_deref(),
            Some(Path::new("/home/u/.claude"))
        );
        assert_eq!(sources.codex.as_deref(), Some(Path::new("/home/u/.codex")));
        assert_eq!(
            sources.opencode.as_deref(),
            Some(Path::new("/home/u/.local/share/opencode"))
        );
        assert_eq!(
            sources.claude_projects().as_deref(),
            Some(Path::new("/home/u/.claude/projects"))
        );
        assert_eq!(
            sources.codex_sessions(),
            [
                Path::new("/home/u/.codex/sessions"),
                Path::new("/home/u/.codex/archived_sessions")
            ]
        );
        assert_eq!(
            Sources::from_lookup(lookup(HashMap::new()), None),
            Sources::default()
        );
    }

    #[test]
    fn the_environment_overrides_the_defaults() {
        let env = HashMap::from([
            (CLAUDE_DIR_ENV, "/c"),
            (CODEX_DIR_ENV, "relative/codex"),
            (XDG_DATA_ENV, "/data"),
        ]);
        let sources = Sources::from_lookup(lookup(env), Some(Path::new("/home/u")));
        assert_eq!(sources.claude.as_deref(), Some(Path::new("/c")));
        // A relative value counts as not set.
        assert_eq!(sources.codex.as_deref(), Some(Path::new("/home/u/.codex")));
        assert_eq!(
            sources.opencode.as_deref(),
            Some(Path::new("/data/opencode"))
        );
    }

    #[test]
    fn only_keeps_the_given_providers() {
        let sources = Sources::from_lookup(lookup(HashMap::new()), Some(Path::new("/home/u")))
            .only(&[Provider::Codex]);
        assert_eq!(sources.dir(Provider::Claude), None);
        assert_eq!(
            sources.dir(Provider::Codex),
            Some(Path::new("/home/u/.codex"))
        );
        assert_eq!(sources.dir(Provider::Opencode), None);
    }

    #[test]
    fn the_inventory_gives_the_state_of_each_directory() {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(home.path().join(".claude/projects")).unwrap();
        std::fs::create_dir_all(home.path().join(".local/share/opencode")).unwrap();
        std::fs::create_dir_all(home.path().join(".codex")).unwrap();
        std::fs::write(home.path().join(".codex/sessions"), "a file").unwrap();
        let sources = Sources::from_lookup(lookup(HashMap::new()), Some(home.path()));
        let states: Vec<SourceState> = sources.inventory().into_iter().map(|r| r.state).collect();
        assert_eq!(
            states,
            [
                SourceState::Found,
                SourceState::NotReadable("not a directory".to_owned()),
                SourceState::Found
            ]
        );
        let none = Sources::default().inventory();
        assert!(
            none.iter()
                .all(|r| r.state == SourceState::Off && r.path.is_none())
        );
        let empty = tempfile::tempdir().unwrap();
        let sources = Sources::from_lookup(lookup(HashMap::new()), Some(empty.path()));
        assert!(
            sources
                .inventory()
                .iter()
                .all(|r| r.state == SourceState::Missing)
        );
    }
}

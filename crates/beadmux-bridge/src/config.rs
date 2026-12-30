//! The host configuration: the named targets.
//!
//! ```toml
//! [targets.beadmux]
//! transport = "orb"
//! machine = "bdd"
//! directory = "~/src/beadmux"
//! ```
//!
//! The values are data. The loader does not expand them, does not run them
//! and does not look for the directory on the host.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use directories::ProjectDirs;
use serde::Deserialize;

/// A small configuration for the messages about an empty setup.
const EXAMPLE: &str = r#"[targets.my-project]
transport = "orb"            # or "ssh"
machine = "my-machine"       # an OrbStack machine or an SSH host alias
directory = "~/src/project"  # the project in the machine"#;

/// An error of the host configuration.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("cannot find the home directory of the user; give the configuration with --config")]
    NoHomeDir,
    #[error("no configuration file {}\nCreate it with a table for each project, for example:\n\n{EXAMPLE}", .0.display())]
    Missing(PathBuf),
    #[error("cannot read {}: {source}", path.display())]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("bad configuration in {}: {source}", path.display())]
    Parse {
        path: PathBuf,
        source: Box<toml::de::Error>,
    },
    #[error("no targets in {}\nAdd a table for each project, for example:\n\n{EXAMPLE}", .0.display())]
    NoTargets(PathBuf),
}

/// A value that the configuration does not accept.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ValueError {
    #[error(
        "bad target name {0:?}: it must have text, no space at an end and no control characters"
    )]
    TargetName(String),
    #[error(
        "bad machine name {0:?}: use an OrbStack machine name or an SSH host alias, with only \
         ASCII letters, digits, `.`, `_` and `-`, and no `-` at the start"
    )]
    MachineName(String),
    #[error(
        "bad directory {0:?}: use a path in the guest that starts with `/` or `~/`, \
         without control characters"
    )]
    GuestDirectory(String),
}

/// Makes a string type that accepts only the values that `$valid` accepts.
macro_rules! checked_string {
    ($(#[$doc:meta])* $name:ident, $valid:expr) => {
        $(#[$doc])*
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize)]
        #[serde(try_from = "String")]
        pub struct $name(String);

        impl $name {
            /// The text, as the configuration gives it.
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl TryFrom<String> for $name {
            type Error = ValueError;

            fn try_from(value: String) -> Result<Self, ValueError> {
                let valid: fn(&str) -> bool = $valid;
                if valid(&value) {
                    Ok(Self(value))
                } else {
                    Err(ValueError::$name(value))
                }
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.pad(&self.0)
            }
        }
    };
}

checked_string!(
    /// The name of a target. It is the identity of the target: two targets
    /// can have the same machine.
    TargetName,
    |name| !name.is_empty() && name.trim() == name && !name.contains(char::is_control)
);

checked_string!(
    /// An OrbStack machine name or an SSH host alias. It is never an option
    /// of the connection tool.
    MachineName,
    |name| {
        !name.is_empty()
            && !name.starts_with('-')
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    }
);

checked_string!(
    /// A directory in the guest: an absolute path, or a path that starts with
    /// `~/`. Only the guest expands `~/`.
    GuestDirectory,
    |path| (path.starts_with('/') || path.starts_with("~/")) && !path.contains(char::is_control)
);

/// The tool that connects the host to a machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TransportKind {
    /// The `orb` CLI of OrbStack.
    Orb,
    /// OpenSSH.
    Ssh,
}

impl fmt::Display for TransportKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(match self {
            Self::Orb => "orb",
            Self::Ssh => "ssh",
        })
    }
}

/// A machine, as the configuration names it. The same VM behind two
/// transports or two aliases is two machines.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Machine {
    pub transport: TransportKind,
    pub name: MachineName,
}

impl fmt::Display for Machine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.transport, self.name)
    }
}

/// One project in a VM.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub name: TargetName,
    pub transport: TransportKind,
    pub machine: MachineName,
    pub directory: GuestDirectory,
}

impl Target {
    pub fn on_machine(&self) -> Machine {
        Machine {
            transport: self.transport,
            name: self.machine.clone(),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    #[serde(default)]
    targets: BTreeMap<TargetName, RawTarget>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTarget {
    transport: TransportKind,
    machine: MachineName,
    directory: GuestDirectory,
}

/// The default configuration file: `bdm-bridge/config.toml` in the
/// configuration directory of the user.
pub fn default_path() -> Result<PathBuf, ConfigError> {
    let dirs = ProjectDirs::from("", "", "bdm-bridge").ok_or(ConfigError::NoHomeDir)?;
    Ok(dirs.config_dir().join("config.toml"))
}

/// Reads the targets from `path`, in the order of their names. The result has
/// one target or more.
pub fn load(path: &Path) -> Result<Vec<Target>, ConfigError> {
    let text = std::fs::read_to_string(path).map_err(|source| {
        if source.kind() == std::io::ErrorKind::NotFound {
            ConfigError::Missing(path.to_path_buf())
        } else {
            ConfigError::Read {
                path: path.to_path_buf(),
                source,
            }
        }
    })?;
    let raw: RawConfig = toml::from_str(&text).map_err(|source| ConfigError::Parse {
        path: path.to_path_buf(),
        source: Box::new(source),
    })?;
    if raw.targets.is_empty() {
        return Err(ConfigError::NoTargets(path.to_path_buf()));
    }
    Ok(raw
        .targets
        .into_iter()
        .map(|(name, raw)| Target {
            name,
            transport: raw.transport,
            machine: raw.machine,
            directory: raw.directory,
        })
        .collect())
}

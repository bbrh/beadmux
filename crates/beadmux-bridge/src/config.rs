//! The host configuration: the named targets.
//!
//! ```toml
//! [targets.beadmux]
//! transport = "orb"
//! machine = "bdd"
//! directory = "~/src/beadmux"
//!
//! [accounts.claude.personal]
//! targets = ["beadmux"]
//! ```
//!
//! An account tells that the machines of its targets use one login of a
//! provider. The names of the accounts are only for the screen.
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
    #[error("bad configuration in {}: {source}", path.display())]
    Account { path: PathBuf, source: AccountError },
}

/// A table `[accounts.<provider>.<name>]` that does not agree with the
/// targets.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AccountError {
    #[error("the {provider} account {account} has the target {target}, which is not in [targets]")]
    UnknownTarget {
        provider: Provider,
        account: AccountName,
        target: TargetName,
    },
    #[error(
        "the machine {machine} is in the {provider} accounts {first} and {second}: a machine \
         has one login of a provider"
    )]
    TwoAccounts {
        provider: Provider,
        machine: Machine,
        first: AccountName,
        second: AccountName,
    },
}

/// A value that the configuration does not accept.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ValueError {
    #[error(
        "bad target name {0:?}: it must have text, no space at an end and no control characters"
    )]
    TargetName(String),
    #[error(
        "bad account name {0:?}: it must have text, no space at an end and no control characters"
    )]
    AccountName(String),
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
    /// The name that the operator gives to an account of a provider. It is not
    /// from the login.
    AccountName,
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

/// A provider of agents with usage limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    Claude,
    Codex,
}

impl Provider {
    pub const ALL: [Self; 2] = [Self::Claude, Self::Codex];

    /// The name in the configuration and in the JSON of `bdm`.
    pub fn id(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
        }
    }
}

impl fmt::Display for Provider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(self.id())
    }
}

/// The accounts of a machine. All its targets have the same ones.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Accounts(BTreeMap<Provider, AccountName>);

impl Accounts {
    /// `None`: the configuration does not tell the account.
    pub fn get(&self, provider: Provider) -> Option<&AccountName> {
        self.0.get(&provider)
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
    pub accounts: Accounts,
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
    #[serde(default)]
    accounts: BTreeMap<Provider, BTreeMap<AccountName, RawAccount>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawAccount {
    targets: Vec<TargetName>,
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
    let mut targets: Vec<_> = raw
        .targets
        .into_iter()
        .map(|(name, raw)| Target {
            name,
            transport: raw.transport,
            machine: raw.machine,
            directory: raw.directory,
            accounts: Accounts::default(),
        })
        .collect();
    set_accounts(&mut targets, raw.accounts).map_err(|source| ConfigError::Account {
        path: path.to_path_buf(),
        source,
    })?;
    Ok(targets)
}

/// Gives each account to all targets on the machines of its targets, because a
/// login belongs to a machine.
fn set_accounts(
    targets: &mut [Target],
    accounts: BTreeMap<Provider, BTreeMap<AccountName, RawAccount>>,
) -> Result<(), AccountError> {
    for (provider, accounts) in accounts {
        for (account, raw) in accounts {
            for name in raw.targets {
                let Some(target) = targets.iter().find(|target| target.name == name) else {
                    return Err(AccountError::UnknownTarget {
                        provider,
                        account,
                        target: name,
                    });
                };
                let machine = target.on_machine();
                let is_same = |target: &&mut Target| target.on_machine() == machine;
                for target in targets.iter_mut().filter(is_same) {
                    let first = target.accounts.0.insert(provider, account.clone());
                    if let Some(first) = first.filter(|first| *first != account) {
                        return Err(AccountError::TwoAccounts {
                            provider,
                            machine,
                            first,
                            second: account,
                        });
                    }
                }
            }
        }
    }
    Ok(())
}

//! The Lima VM of the bead agents (ARCHITECTURE 8.15).
//!
//! `bdm vm init` writes a Lima config and a provision script to
//! `<data>/vm/<name>/`, makes an ssh key for the user `agent` of the VM,
//! and runs `limactl create` and `limactl start`. After each start, `bdm`
//! writes an ssh config for the user `agent`.
//!
//! The VM has a bare repository for each project (`git`). The host pushes
//! the base branch to it and fetches the bead branches from it.
//!
//! `bd` in the VM uses the Dolt server of the project on the host (`dolt`).
//! The firewall of the VM lets the ports of `vm.dolt_ports` through.
//!
//! `bdm` runs `limactl`, `ssh-keygen`, `ssh` and `git` with argv elements. A
//! value of the global configuration goes into the Lima YAML, the provision
//! script, the ssh config and the remote command of ssh only in quoted form
//! (`quote`).

mod dolt;
mod git;
mod lima;
mod provision;
mod quote;
mod session;
mod ssh;

use std::path::{Path, PathBuf};

pub use dolt::{
    BEADS_CREDENTIALS_FILE_ENV, HostDolt, VM_DOLT_HOST, VmBd, check_firewall, check_root_login,
};
pub use git::{BeadRef, PROJECTS_DIR, REMOTE, VmProject, VmRemote};
pub use lima::{Instance, Limactl, VmState, lima_yaml};
pub use provision::{BdRelease, provision_script, provisioned_host_ports};
pub use session::{
    TOKEN_ENV, VM_AGENT, VM_CLAUDE, VM_HOME, VM_HOST_ADDRESS, VmLaunch, VmLaunchRequest,
    VmSessionFiles,
};
pub use ssh::{LOGIN_SCRIPT, TOKEN_FILE, ensure_key, login_args, ssh_config, write_ssh_config};

use crate::config::VmConfig;
use crate::error::CoreError;
use crate::paths::Paths;

/// The Linux user of the agents in the VM. It has no password and no sudo.
pub const AGENT_USER: &str = "agent";

/// The program of Lima.
pub const LIMACTL: &str = "limactl";

/// The files of one VM in `<data>/vm/<name>/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmFiles {
    name: String,
    dir: PathBuf,
}

impl VmFiles {
    /// The files of the VM `name`. The caller gives a valid name
    /// ([`crate::config::is_vm_name`]).
    pub fn new(paths: &Paths, name: &str) -> Self {
        Self {
            name: name.to_owned(),
            dir: paths.vm_dir(name),
        }
    }

    /// The name of the Lima instance. The ssh config uses it as the host
    /// alias, so `ssh -F <ssh config> <name>` connects as `agent`.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// `<data>/vm/<name>`.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// `<data>/vm/<name>/lima.yaml`, the Lima config of `limactl create`.
    pub fn lima_yaml(&self) -> PathBuf {
        self.dir.join("lima.yaml")
    }

    /// `<data>/vm/<name>/provision.sh`, a copy of the provision script of
    /// `bdm` for the review. The Lima config contains the script.
    pub fn provision_script(&self) -> PathBuf {
        self.dir.join("provision.sh")
    }

    /// `<data>/vm/<name>/id_ed25519`, the private ssh key for `agent`.
    pub fn ssh_key(&self) -> PathBuf {
        self.dir.join("id_ed25519")
    }

    /// `<data>/vm/<name>/id_ed25519.pub`, the public ssh key for `agent`.
    pub fn ssh_public_key(&self) -> PathBuf {
        self.dir.join("id_ed25519.pub")
    }

    /// `<data>/vm/<name>/ssh_config`, the ssh config for `agent`.
    pub fn ssh_config(&self) -> PathBuf {
        self.dir.join("ssh_config")
    }

    /// Makes the directory with the mode 700.
    pub fn make_dir(&self) -> Result<(), VmError> {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        let dir = &self.dir;
        let io = |op: &'static str| {
            move |source| CoreError::Io {
                op,
                path: dir.clone(),
                source,
            }
        };
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .map_err(io("create directory"))?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .map_err(io("set the mode of"))?;
        Ok(())
    }
}

/// The values of the Lima config and of the provision script.
#[derive(Debug, Clone, Copy)]
pub struct VmSpec<'a> {
    /// `vm.cpus`.
    pub cpus: Option<u32>,
    /// `vm.memory`.
    pub memory: Option<&'a str>,
    /// `vm.disk`.
    pub disk: Option<&'a str>,
    /// The public ssh key of `agent`: one line, `ssh-ed25519 <key> <comment>`.
    pub public_key: &'a str,
    /// The `bd` release of the VM.
    pub bd: &'a BdRelease,
    /// The ports of the host that the firewall of the VM lets through to
    /// `host.lima.internal`: `vm.dolt_ports`.
    pub host_ports: &'a [u16],
    /// The text of the script of `vm.provision`.
    pub extra_provision: Option<&'a str>,
}

impl<'a> VmSpec<'a> {
    /// The spec of `config`. The firewall lets the ports of
    /// `vm.dolt_ports` through to the host.
    pub fn new(
        config: &'a VmConfig,
        public_key: &'a str,
        bd: &'a BdRelease,
        extra_provision: Option<&'a str>,
    ) -> Self {
        Self {
            cpus: config.cpus,
            memory: config.memory.as_deref(),
            disk: config.disk.as_deref(),
            public_key,
            bd,
            host_ports: &config.dolt_ports,
            extra_provision,
        }
    }
}

/// An error of the VM commands.
#[derive(Debug, thiserror::Error)]
pub enum VmError {
    /// `limactl` is not on the `PATH`.
    #[error("limactl is not installed. Install Lima 1.0 or later, for example `brew install lima`")]
    LimactlMissing,
    /// A command failed, or did not finish in its time.
    #[error("{program} {}: {message}", args.join(" "))]
    Command {
        /// The program, for example `limactl`.
        program: String,
        /// The arguments.
        args: Vec<String>,
        /// The error output, or the cause.
        message: String,
    },
    /// The output of `limactl list --json` is not valid.
    #[error("cannot read the output of `limactl list --json`: {0}")]
    ListOutput(String),
    /// `bdm vm init` found an instance with the name.
    #[error(
        "the VM {0} exists. Start it with `bdm vm start`, or delete it with \
         `limactl delete {0}` and run `bdm vm init` again"
    )]
    Exists(String),
    /// No instance has the name.
    #[error("the VM {0} does not exist. Make it with `bdm vm init`")]
    NotCreated(String),
    /// The instance does not run.
    #[error("the VM {name} is {status}, not Running. Start it with `bdm vm start`")]
    NotRunning {
        /// The name of the instance.
        name: String,
        /// The status from Lima, for example `Stopped`.
        status: String,
    },
    /// Lima gives no ssh address and port for the instance.
    #[error("the VM {0} has no ssh port. Start it with `bdm vm start`")]
    NoSshPort(String),
    /// The public key file is not one line with an ed25519 key.
    #[error("{} is not one line with an ssh-ed25519 key", .0.display())]
    PublicKey(PathBuf),
    /// A path cannot go into the ssh config.
    #[error("the path {} cannot go into the ssh config: {reason}", path.display())]
    SshConfigPath {
        /// The path.
        path: PathBuf,
        /// What is wrong.
        reason: String,
    },
    /// A path cannot go into the value of `GIT_SSH_COMMAND`.
    #[error("the path {} cannot go into GIT_SSH_COMMAND: {reason}", path.display())]
    SshCommandPath {
        /// The path.
        path: PathBuf,
        /// What is wrong.
        reason: String,
    },
    /// The base branch cannot go into the refspec of the push.
    #[error("bdm does not push the base branch {0:?} to the VM: it is not a plain branch name")]
    BaseBranch(String),
    /// A git or ssh command of the clone in the VM failed.
    #[error("cannot {action}: {message}")]
    Git {
        /// What `bdm` tried to do.
        action: String,
        /// The error output, without control characters.
        message: String,
    },
    /// The check of the fetched objects (`transfer.fsckObjects`) found a
    /// broken or malformed object, so git did not fetch.
    #[error(
        "the VM repository {url} has a broken or malformed object, so bdm did not fetch \
         the bead branches: {message}"
    )]
    BrokenObject {
        /// The URL of the VM repository.
        url: String,
        /// The error output of git, without control characters.
        message: String,
    },
    /// `bd` in the VM cannot use the Dolt server of the workspace.
    #[error("bd in the VM cannot use the Dolt server of the project: {0}")]
    DoltVm(String),
    /// No connection to the Dolt server of the workspace on the host.
    #[error(
        "the Dolt server of the project does not run at {address} ({error}). Start it with {start}"
    )]
    DoltDown {
        /// The address: `127.0.0.1:<port>` or the path of the socket.
        address: String,
        /// The error of the connection.
        error: String,
        /// The command that starts the server, in backticks.
        start: String,
    },
    /// The firewall of the VM does not let the port of the Dolt server
    /// through.
    #[error("{}", dolt_port_text(name, *port, *configured))]
    DoltPortClosed {
        /// The name of the VM.
        name: String,
        /// The port of the Dolt server on the host.
        port: u16,
        /// True when `vm.dolt_ports` has the port.
        configured: bool,
    },
    /// The Dolt server accepts a login as `root` without a password. A
    /// connection from the VM arrives from the loopback address of the
    /// host, so the VM can also log in as `root`.
    #[error(
        "the Dolt server at 127.0.0.1:{port} accepts a login as root without a password. A \
         connection from the VM arrives from the loopback address of the host, so an agent in \
         the VM can log in as root and use all databases of the server. Set a root password, \
         give it to bd on the host in ~/.config/beads/credentials (section [127.0.0.1:{port}]) \
         or in BEADS_DOLT_PASSWORD, and run `bdm vm dolt` with the password in \
         DOLT_CLI_PASSWORD. README.md (\"bd in the VM\") gives the steps"
    )]
    DoltOpenRoot {
        /// The port of the Dolt server on the host.
        port: u16,
    },
    /// `bdm vm dolt` has no password for the administrator of the Dolt
    /// server.
    #[error(
        "`bdm vm dolt` connects to the Dolt server as DOLT_CLI_USER with the password in \
         DOLT_CLI_PASSWORD (it uses the user root when DOLT_CLI_USER is not set or empty), and \
         DOLT_CLI_PASSWORD is not set or empty. Set it in the environment of `bdm vm dolt`, for \
         example with `read -rs DOLT_CLI_PASSWORD && export DOLT_CLI_PASSWORD`"
    )]
    DoltAdminPassword,
    /// The Dolt server has accounts without a password that are not
    /// locked.
    #[error(
        "the Dolt server at 127.0.0.1:{port} has accounts without a password: {}. A connection \
         from the VM arrives from the loopback address of the host, so an agent in the VM can \
         log in as these accounts. Set a password for each account (ALTER USER '<user>'@'<host>' \
         IDENTIFIED BY '<password>') or lock it (ALTER USER '<user>'@'<host>' ACCOUNT LOCK)",
        accounts.join(", ")
    )]
    DoltPasswordless {
        /// The port of the Dolt server on the host.
        port: u16,
        /// The accounts, as `<user>@<host>`.
        accounts: Vec<String>,
    },
    /// The Dolt server is older than the first version that checks the
    /// `FILE` privilege for the file functions.
    #[error(
        "the Dolt server at 127.0.0.1:{port} runs Dolt {version:?}. Before Dolt 2.7.9, each user \
         with SELECT can read and write files of the host with LOAD_FILE() and SELECT ... INTO \
         OUTFILE, also the Dolt user of the VM. Install Dolt 2.7.9 or later, and start the \
         server again with `bd dolt stop` and `bd dolt start`"
    )]
    DoltOld {
        /// The port of the Dolt server on the host.
        port: u16,
        /// `dolt_version()` of the server, empty when the output had none.
        version: String,
    },
    /// The name of the project database, as a pattern of a GRANT, also
    /// matches other databases of the server.
    #[error(
        "a GRANT can read `_` of a database name as a wildcard for one character, and the name \
         of the project database {database} then also matches these databases of the server: \
         {}. Give the project database a name that matches no other database, or use a Dolt \
         server only for this project",
        others.join(", ")
    )]
    DoltNameWildcard {
        /// The project database.
        database: String,
        /// The other databases that the name matches.
        others: Vec<String>,
    },
    /// The port file of `bd` and `dolt_server_port` of `metadata.json`
    /// give different ports.
    #[error(
        "the port file .beads/dolt-server.port gives the port {file}, and dolt_server_port of \
         .beads/metadata.json gives the port {metadata}. bd uses the port of the port file. Set \
         one port with `bd dolt set port <port>`, or remove the port file of a stopped server"
    )]
    DoltPortMismatch {
        /// The port of the port file.
        file: u16,
        /// The port of `metadata.json`.
        metadata: u16,
    },
    /// The setup of the Dolt user or of the `bd` configuration in the VM
    /// failed.
    #[error("cannot {action}: {message}")]
    Dolt {
        /// What `bdm` tried to do.
        action: String,
        /// The error output, without control characters and without the
        /// password.
        message: String,
    },
    /// The `bd` version of the host has no major, minor and patch number.
    #[error("the bd version {0:?} has no major, minor and patch number")]
    BdVersion(String),
    /// A file operation failed.
    #[error(transparent)]
    Core(#[from] CoreError),
}

/// The text of [`VmError::DoltPortClosed`].
fn dolt_port_text(name: &str, port: u16, configured: bool) -> String {
    let start =
        format!("the firewall of the VM {name} does not let the port {port} of the host through");
    if configured {
        format!(
            "{start}: vm.dolt_ports has the port, but the VM is older. Run `limactl delete {name}` \
             and `bdm vm init` to make the VM again"
        )
    } else {
        format!(
            "{start}: add {port} to vm.dolt_ports in the global configuration file, then run \
             `limactl delete {name}` and `bdm vm init` to make the VM again"
        )
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// The `bd` release of the tests.
    pub(crate) fn release() -> BdRelease {
        BdRelease::linux_arm64("1.3.4").unwrap()
    }

    /// The spec of the snapshot tests.
    pub(crate) fn spec<'a>(bd: &'a BdRelease, host_ports: &'a [u16]) -> VmSpec<'a> {
        VmSpec {
            cpus: Some(4),
            memory: Some("8GiB"),
            disk: Some("100GiB"),
            public_key: "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIFakeKeyForTheSnapshot bdm-vm-bdm",
            bd,
            host_ports,
            extra_provision: None,
        }
    }

    #[test]
    fn the_files_are_in_the_vm_directory_of_the_data_directory() {
        let files = VmFiles::new(&Paths::new("/c", "/d"), "bdm");
        assert_eq!(files.name(), "bdm");
        assert_eq!(files.dir(), Path::new("/d/vm/bdm"));
        assert_eq!(files.lima_yaml(), Path::new("/d/vm/bdm/lima.yaml"));
        assert_eq!(
            files.provision_script(),
            Path::new("/d/vm/bdm/provision.sh")
        );
        assert_eq!(files.ssh_key(), Path::new("/d/vm/bdm/id_ed25519"));
        assert_eq!(
            files.ssh_public_key(),
            Path::new("/d/vm/bdm/id_ed25519.pub")
        );
        assert_eq!(files.ssh_config(), Path::new("/d/vm/bdm/ssh_config"));
    }

    #[test]
    fn make_dir_gives_the_mode_700() {
        let tmp = tempfile::tempdir().unwrap();
        let files = VmFiles::new(&Paths::new("/c", tmp.path()), "x");
        files.make_dir().unwrap();
        files.make_dir().unwrap();
        let mode = std::fs::metadata(files.dir()).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }
}

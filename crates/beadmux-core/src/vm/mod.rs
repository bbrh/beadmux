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
//! `bdm` runs `limactl`, `ssh-keygen`, `ssh` and `git` with argv elements. A
//! value of the global configuration goes into the Lima YAML, the provision
//! script, the ssh config and the remote command of ssh only in quoted form
//! (`quote`).

mod git;
mod lima;
mod provision;
mod quote;
mod ssh;

use std::path::{Path, PathBuf};

pub use git::{BeadRef, PROJECTS_DIR, REMOTE, VmProject, VmRemote};
pub use lima::{Instance, Limactl, VmState, lima_yaml};
pub use provision::{BdRelease, provision_script};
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
    /// The ports of the host that the firewall of the VM lets through, for
    /// example the port of a Dolt server.
    pub host_ports: &'a [u16],
    /// The text of the script of `vm.provision`.
    pub extra_provision: Option<&'a str>,
}

impl<'a> VmSpec<'a> {
    /// The spec of `config`. The firewall lets no host port through.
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
            host_ports: &[],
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
    /// The `bd` version of the host has no major, minor and patch number.
    #[error("the bd version {0:?} has no major, minor and patch number")]
    BdVersion(String),
    /// A file operation failed.
    #[error(transparent)]
    Core(#[from] CoreError),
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

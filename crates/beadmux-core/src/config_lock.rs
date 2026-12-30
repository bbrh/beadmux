//! The check for a stale `config.lock` that the Linux sandbox of Claude Code
//! left in the common git directory (ARCHITECTURE 8.9). git takes the file
//! for its own lock, so each write of the git config fails.
//!
//! The mode and the size do not show that the file is stale: the mount point
//! file of a live sandbox looks the same. The mounts of the processes show
//! the difference. The check only reads.

use std::ffi::OsStr;
use std::io::ErrorKind;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::error::{CoreError, Result, io_err};
use crate::fsutil::blocking;
use crate::paths::canonical_path;
use crate::worktree::{common_dir, toplevel};

/// The mode of a mount point file that bubblewrap makes.
const MOUNT_POINT_MODE: u32 = 0o444;

/// The write permission of the owner.
const OWNER_WRITE: u32 = 0o200;

/// bubblewrap makes the file a short time before the mount. A younger file
/// gives no result.
const MIN_AGE: Duration = Duration::from_secs(60);

/// `ESRCH`: the process ended after the open of its file in `/proc`.
const ESRCH: i32 = 3;

/// A `config.lock` that a sandbox made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigLock {
    pub path: PathBuf,
    pub state: ConfigLockState,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigLockState {
    /// No process that `bdm` can see has a mount on the file.
    Stale,
    /// This process is in a sandbox that has a mount on the file.
    InUse { pid: u32 },
    /// `bdm` cannot read the mounts of a process.
    Unknown { reason: String },
}

/// Looks for the `config.lock` of a sandbox in the common git directory of
/// `project_root`. `None`: no such file, a lock of git, a file that is
/// younger than one minute, no git repository, or a system other than Linux.
pub async fn sandbox_config_lock(project_root: &Path) -> Result<Option<ConfigLock>> {
    if !cfg!(target_os = "linux") {
        return Ok(None);
    }
    match toplevel(project_root).await {
        Ok(_) => {}
        Err(CoreError::NotGitRepository { .. }) => return Ok(None),
        Err(err) => return Err(err),
    }
    let common = common_dir(project_root).await?;
    blocking(move || check(&canonical_path(&common), Path::new("/proc"), MIN_AGE)).await
}

fn check(common: &Path, proc_dir: &Path, min_age: Duration) -> Result<Option<ConfigLock>> {
    let path = common.join("config.lock");
    if !is_mount_point_file(&path, &common.join("config"), min_age)? {
        return Ok(None);
    }
    let state = match mount_user(&path, proc_dir) {
        Ok(Some(pid)) => ConfigLockState::InUse { pid },
        // A live sandbox can remove its file during the search.
        Ok(None) if !path.exists() => return Ok(None),
        Ok(None) => ConfigLockState::Stale,
        Err(err) => ConfigLockState::Unknown {
            reason: err.to_string(),
        },
    };
    Ok(Some(ConfigLock { path, state }))
}

/// Tells if `lock` is a mount point file and not a lock of git. git makes
/// its lock with write permission and then gives it the mode of `config`.
/// Thus a lock without write permission is not from git, except when
/// `config` has none.
fn is_mount_point_file(lock: &Path, config: &Path, min_age: Duration) -> Result<bool> {
    let meta = match lock.symlink_metadata() {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(io_err("read", lock)(err)),
    };
    if !meta.is_file()
        || meta.len() != 0
        || meta.permissions().mode() & 0o7777 != MOUNT_POINT_MODE
        // A time in the future gives an error: the file is not old.
        || !meta
            .modified()
            .is_ok_and(|time| time.elapsed().is_ok_and(|age| age >= min_age))
    {
        return Ok(false);
    }
    let config = config.metadata().map_err(io_err("read", config))?;
    Ok(config.permissions().mode() & OWNER_WRITE != 0)
}

/// The first process with a mount on `path`. Each sandbox has its own mount
/// namespace, so the mounts of this process are not sufficient.
fn mount_user(path: &Path, proc_dir: &Path) -> Result<Option<u32>> {
    let mut found = false;
    for entry in std::fs::read_dir(proc_dir).map_err(io_err("read", proc_dir))? {
        let entry = entry.map_err(io_err("read", proc_dir))?;
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse().ok())
        else {
            continue;
        };
        let file = entry.path().join("mountinfo");
        let mounts = match std::fs::read(&file) {
            Ok(mounts) => mounts,
            // The process ended, or it is a zombie, which has no mounts.
            Err(err)
                if matches!(err.kind(), ErrorKind::NotFound | ErrorKind::InvalidInput)
                    || err.raw_os_error() == Some(ESRCH) =>
            {
                continue;
            }
            Err(err) => return Err(io_err("read", file)(err)),
        };
        found = true;
        if has_mount(&mounts, path) {
            return Ok(Some(pid));
        }
    }
    if found {
        Ok(None)
    } else {
        // Without `/proc`, each file looks stale.
        Err(io_err("read", proc_dir)(std::io::Error::other(
            "it has no process",
        )))
    }
}

/// Tells if the text of a `mountinfo` file has a mount on `path`. During its
/// setup, bubblewrap has the mounts below `/newroot`, so the end of the
/// mount point decides.
fn has_mount(mounts: &[u8], path: &Path) -> bool {
    mounts
        .split(|&byte| byte == b'\n')
        .filter_map(|line| line.split(|&byte| byte == b' ').nth(4))
        .any(|point| unescape(point).ends_with(OsStr::as_bytes(path.as_os_str())))
}

/// Replaces the octal escapes of `mountinfo`, for example `\040` for a space.
fn unescape(text: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    let mut rest = text;
    while let Some((&byte, tail)) = rest.split_first() {
        if let (
            b'\\',
            [
                a @ b'0'..=b'3',
                b @ b'0'..=b'7',
                c @ b'0'..=b'7',
                after @ ..,
            ],
        ) = (byte, tail)
        {
            out.push((a - b'0') * 64 + (b - b'0') * 8 + (c - b'0'));
            rest = after;
        } else {
            out.push(byte);
            rest = tail;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::fs::{self, Permissions};

    use super::*;

    struct Fixture {
        dir: tempfile::TempDir,
    }

    impl Fixture {
        /// A git directory with a mount point file, and a `/proc` with one
        /// process that has no mount on it.
        fn new() -> Self {
            let fx = Self {
                dir: tempfile::tempdir().unwrap(),
            };
            fs::create_dir_all(fx.common()).unwrap();
            fs::write(fx.common().join("config"), "[core]\n").unwrap();
            fx.set_mode("config", 0o644);
            fs::write(fx.lock(), "").unwrap();
            fx.set_mode("config.lock", 0o444);
            fx.process("10", "/");
            fs::create_dir_all(fx.proc_dir().join("sys")).unwrap();
            fx
        }

        fn common(&self) -> PathBuf {
            self.dir.path().join("my project/.git")
        }

        fn lock(&self) -> PathBuf {
            self.common().join("config.lock")
        }

        fn proc_dir(&self) -> PathBuf {
            self.dir.path().join("proc")
        }

        fn set_mode(&self, name: &str, mode: u32) {
            fs::set_permissions(self.common().join(name), Permissions::from_mode(mode)).unwrap();
        }

        fn process(&self, pid: &str, mount: &str) {
            let dir = self.proc_dir().join(pid);
            fs::create_dir_all(&dir).unwrap();
            let mount = mount.replace(' ', "\\040");
            let line = format!("36 35 0:40 /root {mount} ro,nosuid - btrfs /dev/vdb1 rw\n");
            fs::write(dir.join("mountinfo"), line).unwrap();
        }

        fn state(&self) -> Option<ConfigLockState> {
            check(&self.common(), &self.proc_dir(), Duration::ZERO)
                .unwrap()
                .map(|lock| lock.state)
        }
    }

    #[test]
    fn a_mount_point_file_without_a_mount_is_stale() {
        let fx = Fixture::new();
        // A process that ended has no file.
        fs::create_dir_all(fx.proc_dir().join("11")).unwrap();
        assert_eq!(fx.state(), Some(ConfigLockState::Stale));
        assert!(fx.lock().exists());
    }

    #[test]
    fn a_mount_of_a_live_sandbox_means_in_use() {
        let fx = Fixture::new();
        fx.process("12", &fx.lock().display().to_string());
        assert_eq!(fx.state(), Some(ConfigLockState::InUse { pid: 12 }));
        fx.process("12", &format!("/newroot{}", fx.lock().display()));
        assert_eq!(fx.state(), Some(ConfigLockState::InUse { pid: 12 }));
        fx.process("12", &fx.common().join("config").display().to_string());
        assert_eq!(fx.state(), Some(ConfigLockState::Stale));
    }

    #[test]
    fn a_lock_that_git_can_have_made_gives_no_result() {
        let fx = Fixture::new();
        fx.set_mode("config.lock", 0o644);
        assert_eq!(fx.state(), None);
        // git gives its lock the mode of the config.
        fx.set_mode("config.lock", 0o444);
        fx.set_mode("config", 0o444);
        assert_eq!(fx.state(), None);
        fx.set_mode("config", 0o644);
        fs::remove_file(fx.lock()).unwrap();
        assert_eq!(fx.state(), None);
        fs::write(fx.lock(), "[core]\n").unwrap();
        fx.set_mode("config.lock", 0o444);
        assert_eq!(fx.state(), None);
    }

    #[test]
    fn a_young_file_gives_no_result() {
        let fx = Fixture::new();
        assert_eq!(check(&fx.common(), &fx.proc_dir(), MIN_AGE).unwrap(), None);
    }

    #[test]
    fn mounts_that_bdm_cannot_read_are_not_stale() {
        let fx = Fixture::new();
        // A read of a directory fails, also for root.
        fs::create_dir_all(fx.proc_dir().join("13/mountinfo")).unwrap();
        assert!(matches!(fx.state(), Some(ConfigLockState::Unknown { .. })));
        fs::remove_dir_all(fx.proc_dir()).unwrap();
        fs::create_dir_all(fx.proc_dir()).unwrap();
        assert!(matches!(fx.state(), Some(ConfigLockState::Unknown { .. })));
    }
}

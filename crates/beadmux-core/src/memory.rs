//! The free memory of the machine: the one place that reads it. The slot for
//! heavy commands ([`crate::heavy`]) uses it.
//!
//! The value is the smallest of `MemAvailable` and, for each cgroup level
//! (version 2) with a limit, the space below the limit. `/proc/meminfo` alone
//! is wrong in an OrbStack machine: it describes the VM that all machines
//! share. The file pages of a cgroup count as free, because they can leave
//! without swap. The files of a `tmpfs` do not count as free.
//!
//! macOS has no `/proc` and no cgroup, so there the value is not known.

use std::fmt;
use std::path::{Component, Path, PathBuf};

const MIB: u64 = 1 << 20;

/// The free memory, and what limits it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FreeMemory {
    /// The free memory in bytes.
    pub bytes: u64,
    /// The cgroup directory with the smallest space. `None`: `MemAvailable`
    /// is the smallest value.
    pub cgroup: Option<PathBuf>,
}

impl FreeMemory {
    /// The free memory in whole MiB.
    pub fn mib(&self) -> u64 {
        self.bytes / MIB
    }
}

impl fmt::Display for FreeMemory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} MiB ", self.mib())?;
        match &self.cgroup {
            Some(dir) => write!(f, "below the limit of {}", dir.display()),
            None => f.write_str("available in the machine"),
        }
    }
}

/// Reads the free memory now. `None`: this system does not give it.
pub fn free_memory() -> Option<FreeMemory> {
    free_memory_below(Path::new("/"))
}

/// [`free_memory`] with `root` in place of `/`.
fn free_memory_below(root: &Path) -> Option<FreeMemory> {
    let meminfo = std::fs::read_to_string(root.join("proc/meminfo")).ok()?;
    let available = meminfo
        .lines()
        .find_map(|line| line.strip_prefix("MemAvailable:"))
        .and_then(|value| value.split_whitespace().next()?.parse::<u64>().ok())?;
    let whole = FreeMemory {
        bytes: available.saturating_mul(1024),
        cgroup: None,
    };
    let top = root.join("sys/fs/cgroup");
    let own = own_cgroup(root).unwrap_or_default();
    let levels = top.join(own);
    levels
        .ancestors()
        .take_while(|level| level.starts_with(&top))
        .filter_map(|level| {
            Some(FreeMemory {
                bytes: cgroup_space(level)?,
                cgroup: Some(level.to_path_buf()),
            })
        })
        .chain([whole])
        .min_by_key(|free| free.bytes)
}

/// The cgroup of this process, relative to the top of the cgroup file
/// system. A cgroup outside the namespace of the process has `..` in its
/// path. Then only the top level is visible.
fn own_cgroup(root: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(root.join("proc/self/cgroup")).ok()?;
    let path = text.lines().find_map(|line| line.strip_prefix("0::/"))?;
    let path = PathBuf::from(path);
    path.components()
        .all(|part| matches!(part, Component::Normal(_)))
        .then_some(path)
}

/// The space below the memory limit of one cgroup level. `None`: the level
/// has no limit.
fn cgroup_space(level: &Path) -> Option<u64> {
    let read = |name: &str| std::fs::read_to_string(level.join(name)).ok();
    let number = |name: &str| read(name)?.trim().parse::<u64>().ok();
    // `max` is not a number: no limit.
    let limit = number("memory.max")?;
    let used = number("memory.current")?;
    let files: u64 = read("memory.stat")
        .unwrap_or_default()
        .lines()
        .filter_map(|line| line.split_once(' '))
        .filter(|(key, _)| matches!(*key, "active_file" | "inactive_file"))
        .filter_map(|(_, value)| value.trim().parse::<u64>().ok())
        .sum();
    Some(limit.saturating_add(files).saturating_sub(used).min(limit))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file tree in place of `/`.
    struct Root(tempfile::TempDir);

    impl Root {
        fn new(available_mib: u64, cgroup: &str) -> Self {
            let root = Self(tempfile::tempdir().unwrap());
            let meminfo = format!(
                "MemTotal: 16484352 kB\nMemFree: 1 kB\nMemAvailable:   {} kB\n",
                available_mib * 1024
            );
            root.write("proc/meminfo", &meminfo);
            root.write("proc/self/cgroup", &format!("0::{cgroup}\n"));
            root
        }

        fn write(&self, path: &str, text: &str) {
            let path = self.0.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }

        /// A cgroup level with values in MiB. No `limit`: `max`.
        fn level(&self, dir: &str, limit: Option<u64>, used: u64, files: u64, shmem: u64) {
            let dir = format!("sys/fs/cgroup/{dir}");
            let max = limit.map_or("max".to_owned(), |limit| (limit * MIB).to_string());
            self.write(&format!("{dir}/memory.max"), &format!("{max}\n"));
            self.write(
                &format!("{dir}/memory.current"),
                &format!("{}\n", used * MIB),
            );
            let stat = format!(
                "anon 1\nfile {}\nshmem {}\ninactive_file {}\nactive_file {}\n",
                (files + shmem) * MIB,
                shmem * MIB,
                files / 2 * MIB,
                files / 2 * MIB
            );
            self.write(&format!("{dir}/memory.stat"), &stat);
        }

        /// The free MiB, and the cgroup relative to the cgroup file system.
        fn free(&self) -> Option<(u64, Option<String>)> {
            let top = self.0.path().join("sys/fs/cgroup");
            free_memory_below(self.0.path()).map(|free| {
                let cgroup = free
                    .cgroup
                    .as_ref()
                    .map(|dir| dir.strip_prefix(&top).unwrap().display().to_string());
                (free.mib(), cgroup)
            })
        }
    }

    #[test]
    fn the_limit_of_the_machine_wins_over_the_memory_of_the_vm() {
        let root = Root::new(10_752, "/init.scope");
        root.level("", Some(8192), 2000, 1000, 500);
        // The leaf has no limit. The tmpfs files stay in the used memory.
        root.level("init.scope", None, 100, 0, 0);
        assert_eq!(root.free(), Some((7192, Some(String::new()))));
    }

    #[test]
    fn each_level_counts_and_the_smallest_space_wins() {
        let root = Root::new(10_000, "/a/b");
        root.level("", Some(8192), 1000, 0, 0);
        root.level("a", Some(4096), 3000, 0, 0);
        root.level("a/b", Some(2048), 100, 0, 0);
        assert_eq!(root.free(), Some((1096, Some("a".to_owned()))));
        root.level("a", Some(4096), 5000, 0, 0);
        assert_eq!(root.free(), Some((0, Some("a".to_owned()))));
    }

    #[test]
    fn without_a_limit_the_available_memory_counts() {
        let root = Root::new(3000, "/");
        assert_eq!(root.free(), Some((3000, None)));
        root.level("", Some(8192), 100, 0, 0);
        assert_eq!(root.free(), Some((3000, None)));
    }

    #[test]
    fn a_cgroup_outside_the_namespace_uses_the_top_level() {
        let root = Root::new(9000, "/../../other");
        root.level("", Some(8192), 1192, 0, 0);
        assert_eq!(root.free(), Some((7000, Some(String::new()))));
    }

    #[test]
    fn a_system_without_proc_gives_no_value() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(free_memory_below(dir.path()), None);
    }

    #[test]
    fn linux_gives_a_value() {
        assert_eq!(free_memory().is_some(), cfg!(target_os = "linux"));
    }
}

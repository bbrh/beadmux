//! The slot for heavy commands of the whole machine (ARCHITECTURE 8.31), for
//! example builds and tests. `bdm heavy` and `bdm run-checks` take it.
//!
//! A slot is an `flock` lock on a file in `<data>/pool`, which all projects
//! share. The command and its children inherit the open file. The kernel
//! releases the lock when the last of them ends, also after a crash, so no
//! record needs a repair. A sandboxed agent can only read the directory.
//! This is sufficient for the lock, and the agent cannot replace a file.
//!
//! The slot is cooperative: a command that does not use it still runs.
//!
//! Only the global configuration gives the limits. A sandboxed agent cannot
//! read that file, so `bdm` on the host writes the limits next to the slot
//! files ([`prepare`]).

use std::fmt;
use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use rustix::fs::{FlockOperation, flock};
use rustix::io::{Errno, FdFlags, fcntl_setfd};

use crate::config::{Config, ConfigOverrides, HeavyConfig};
use crate::error::{CoreError, Result, io_err};
use crate::flock::Flock;
use crate::fsutil::{read_optional, write_json};
use crate::memory::FreeMemory;
use crate::paths::Paths;

/// The subcommand of `bdm` that runs a heavy command.
pub const HEAVY_COMMAND: &str = "heavy";
/// The exit code of `bdm heavy` when the command did not run (`EX_TEMPFAIL`).
pub const HELD_EXIT_CODE: u8 = 75;
/// The variable that a command in the slot gets. A `bdm heavy` in such a
/// command uses the slot of the outer command.
pub const SLOT_ENV: &str = "BDM_HEAVY_SLOT";
/// The time between two looks at the slot and at the memory.
pub const POLL: Duration = Duration::from_millis(500);

const LIMITS_FILE: &str = "limits.json";
const JOBS_ENV: &str = "CARGO_BUILD_JOBS";
const THREADS_ENV: &str = "RUST_TEST_THREADS";
/// The kernel then prefers the heavy command, and not an agent, as the victim
/// when the memory is empty.
#[cfg(target_os = "linux")]
const OOM_SCORE: i32 = 500;

fn slot_file(dir: &Path, number: u8) -> PathBuf {
    dir.join(format!("heavy-{number}"))
}

/// Makes the slot files and writes the limits for the sandboxed agents. It
/// needs write access to the data directory. It blocks the thread.
pub fn prepare(paths: &Paths, config: &HeavyConfig) -> Result<()> {
    let dir = paths.pool_dir();
    std::fs::create_dir_all(&dir).map_err(io_err("create directory", &dir))?;
    for number in 0..config.slots {
        let file = slot_file(&dir, number);
        // No truncate and no replacement: another process can hold the lock.
        OpenOptions::new()
            .append(true)
            .create(true)
            .open(&file)
            .map_err(io_err("create", &file))?;
    }
    if read_limits(&dir).ok().flatten().as_ref() != Some(config) {
        write_json(&dir.join(LIMITS_FILE), config)?;
    }
    Ok(())
}

/// The limits for a command. A process that can write the slot files reads
/// the global configuration and does [`prepare`]. A sandboxed process cannot,
/// and gets the limits that the host wrote. It blocks the thread.
pub fn limits(paths: &Paths) -> Result<HeavyConfig> {
    let dir = paths.pool_dir();
    let writable = std::fs::create_dir_all(&dir)
        .and_then(|()| {
            OpenOptions::new()
                .append(true)
                .create(true)
                .open(slot_file(&dir, 0))
        })
        .map(drop);
    match writable {
        Ok(()) => {
            // Never the file of the project: it comes from the repository.
            let (config, _) = Config::load(paths, None, &ConfigOverrides::default())?;
            prepare(paths, &config.heavy)?;
            Ok(config.heavy)
        }
        Err(error) => match read_limits(&dir)? {
            Some(limits) => Ok(limits),
            None => Err(io_err("open", slot_file(&dir, 0))(error)),
        },
    }
}

fn read_limits(dir: &Path) -> Result<Option<HeavyConfig>> {
    let path = dir.join(LIMITS_FILE);
    let Some(bytes) = read_optional(&path)? else {
        return Ok(None);
    };
    let limits: HeavyConfig = serde_json::from_slice(&bytes).map_err(|source| CoreError::Json {
        path: path.clone(),
        source,
    })?;
    limits
        .check()
        .map_err(|(key, reason)| CoreError::InvalidConfig {
            path,
            key: key.to_owned(),
            reason,
        })?;
    Ok(Some(limits))
}

/// True when this process already runs in a slot.
pub fn in_slot() -> bool {
    std::env::var_os(SLOT_ENV).is_some_and(|value| !value.is_empty())
}

/// Why a command waits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Held {
    /// Other commands have all slots.
    Busy {
        /// The number of slots.
        slots: u8,
    },
    /// The command has the slot, but the free memory is too small.
    Memory {
        /// The free memory.
        free: FreeMemory,
        /// The need of the command and the reserve, in MiB.
        needed_mib: u64,
    },
}

impl fmt::Display for Held {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Busy { slots: 1 } => f.write_str("another heavy command has the slot"),
            Self::Busy { slots } => write!(f, "other heavy commands have all {slots} slots"),
            Self::Memory { free, needed_mib } => {
                write!(
                    f,
                    "the free memory is {free}, and {needed_mib} MiB are necessary"
                )
            }
        }
    }
}

/// The result of one look at the slot and at the memory.
#[derive(Debug)]
pub enum Step {
    /// The command can run now.
    Ready(Slot),
    /// Look again after `pause`.
    Wait {
        /// The reason, only when it is not the reason of the last look.
        news: Option<Held>,
        /// The time until the next look.
        pause: Duration,
    },
    /// The longest wait is over. The command must not run.
    GiveUp(Held),
}

/// The wait of one command for a slot and for memory.
#[derive(Debug)]
pub struct Waiter<M> {
    dir: PathBuf,
    limits: HeavyConfig,
    memory: M,
    begin: Instant,
    longest: Duration,
    slot: Option<Flock>,
    last: Option<Held>,
}

impl<M: FnMut() -> Option<FreeMemory>> Waiter<M> {
    /// Starts a wait of at most `longest`. `memory` reads the free memory,
    /// for example [`crate::memory::free_memory`]. `None` from it: no memory
    /// check.
    pub fn new(paths: &Paths, limits: HeavyConfig, longest: Duration, memory: M) -> Self {
        Self {
            dir: paths.pool_dir(),
            limits,
            memory,
            begin: Instant::now(),
            longest,
            slot: None,
            last: None,
        }
    }

    /// Looks one time. The memory check comes after the slot, so two commands
    /// never count the same memory. A command with too little memory keeps the
    /// slot during its wait.
    pub fn step(&mut self) -> Result<Step> {
        if self.slot.is_none() {
            self.slot = take(&self.dir, self.limits.slots)?;
        }
        let held = match self.slot.take() {
            None => Held::Busy {
                slots: self.limits.slots,
            },
            Some(lock) => match self.memory_problem() {
                None => {
                    return Ok(Step::Ready(Slot {
                        lock,
                        limits: self.limits.clone(),
                    }));
                }
                Some(held) => {
                    self.slot = Some(lock);
                    held
                }
            },
        };
        let left = self.longest.saturating_sub(self.begin.elapsed());
        if left.is_zero() {
            return Ok(Step::GiveUp(held));
        }
        // The free memory changes at each look. Only a new kind is news.
        let kind = std::mem::discriminant::<Held>;
        let news = (self.last.as_ref().map(kind) != Some(kind(&held))).then(|| held.clone());
        self.last = Some(held);
        Ok(Step::Wait {
            news,
            pause: POLL.min(left),
        })
    }

    fn memory_problem(&mut self) -> Option<Held> {
        if self.limits.need_mib == 0 {
            return None;
        }
        let needed_mib = u64::from(self.limits.need_mib) + u64::from(self.limits.reserve_mib);
        let free = (self.memory)()?;
        (free.mib() < needed_mib).then_some(Held::Memory { free, needed_mib })
    }
}

/// Takes the first free slot.
fn take(dir: &Path, slots: u8) -> Result<Option<Flock>> {
    for number in 0..slots {
        let path = slot_file(dir, number);
        // Read access is sufficient for the lock.
        let file = File::open(&path).map_err(io_err("open", &path))?;
        match flock(&file, FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => return Ok(Some(Flock::new(file))),
            Err(Errno::WOULDBLOCK | Errno::INTR) => {}
            Err(error) => return Err(io_err("lock", &path)(error.into())),
        }
    }
    Ok(None)
}

/// A slot of the machine. The drop releases it. After [`Slot::spawn`], the drop
/// leaves it to the command.
#[derive(Debug)]
pub struct Slot {
    lock: Flock,
    limits: HeavyConfig,
}

impl Slot {
    /// Starts `command` in the slot. The command and its children keep the
    /// slot until the last of them ends. The command gets the number of cargo
    /// jobs and of test threads, unless the environment has them.
    pub fn spawn(&mut self, command: &mut Command) -> io::Result<Child> {
        command.env(SLOT_ENV, "1");
        for (name, value) in [
            (JOBS_ENV, self.limits.cargo_jobs),
            (THREADS_ENV, self.limits.test_threads),
        ] {
            if value > 0 && std::env::var_os(name).is_none() {
                command.env(name, value.to_string());
            }
        }
        #[cfg(target_os = "linux")]
        prefer_as_oom_victim();
        fcntl_setfd(&self.lock, FdFlags::empty())?;
        let child = command.spawn();
        if child.is_ok() {
            self.lock.leave_to_children();
        }
        // A later child, for example a `git` of `bdm`, must not get the slot.
        fcntl_setfd(&self.lock, FdFlags::CLOEXEC)?;
        child
    }
}

/// Raises the OOM score of this process. Its children inherit the score. It
/// needs no privilege, and a failure changes only the choice of the kernel.
#[cfg(target_os = "linux")]
fn prefer_as_oom_victim() {
    const FILE: &str = "/proc/self/oom_score_adj";
    let now = std::fs::read_to_string(FILE)
        .ok()
        .and_then(|text| text.trim().parse::<i32>().ok());
    if now.is_some_and(|now| now < OOM_SCORE)
        && let Err(error) = std::fs::write(FILE, OOM_SCORE.to_string())
    {
        tracing::debug!(%error, "OOM score not changed");
    }
}

#[cfg(test)]
mod tests {
    use beadmux_testutil::until_free;

    use super::*;

    struct World {
        _dir: tempfile::TempDir,
        paths: Paths,
    }

    impl World {
        fn new(limits: &HeavyConfig) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let paths = Paths::new(dir.path().join("config"), dir.path().join("data"));
            prepare(&paths, limits).unwrap();
            Self { _dir: dir, paths }
        }

        /// A waiter with a fake memory reader.
        fn waiter<M: FnMut() -> Option<FreeMemory>>(
            &self,
            limits: &HeavyConfig,
            memory: M,
        ) -> Waiter<M> {
            let longest = Duration::from_secs(limits.max_wait_secs.into());
            Waiter::new(&self.paths, limits.clone(), longest, memory)
        }
    }

    fn mib(value: u64) -> Option<FreeMemory> {
        Some(FreeMemory {
            bytes: value << 20,
            cgroup: Some("/sys/fs/cgroup".into()),
        })
    }

    fn no_reader() -> Option<FreeMemory> {
        panic!("the memory check comes after the slot and needs a value")
    }

    fn slot(step: Step) -> Slot {
        match step {
            Step::Ready(slot) => slot,
            other => panic!("{other:?}"),
        }
    }

    /// The slot of a step after the release of the slot.
    fn ready(step: Step) -> Option<Slot> {
        match step {
            Step::Ready(slot) => Some(slot),
            Step::Wait {
                news: None | Some(Held::Busy { .. }),
                ..
            }
            | Step::GiveUp(Held::Busy { .. }) => None,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_second_command_waits_for_the_first() {
        let limits = HeavyConfig::default();
        let world = World::new(&limits);
        let first = slot(world.waiter(&limits, no_reader).step().unwrap());
        let mut second = world.waiter(&limits, no_reader);
        let busy = Held::Busy { slots: 1 };
        match second.step().unwrap() {
            Step::Wait { news, pause } => {
                assert_eq!(news, Some(busy.clone()));
                assert_eq!(pause, POLL);
            }
            other => panic!("{other:?}"),
        }
        // The same reason is not news.
        assert!(matches!(
            second.step().unwrap(),
            Step::Wait { news: None, .. }
        ));
        drop(first);
        until_free(|| ready(second.step().unwrap()));
    }

    #[test]
    fn more_slots_permit_more_commands() {
        let limits = HeavyConfig {
            slots: 2,
            max_wait_secs: 0,
            ..HeavyConfig::default()
        };
        let world = World::new(&limits);
        let _first = slot(world.waiter(&limits, no_reader).step().unwrap());
        let _second = slot(world.waiter(&limits, no_reader).step().unwrap());
        let third = world.waiter(&limits, no_reader).step().unwrap();
        assert!(matches!(third, Step::GiveUp(Held::Busy { slots: 2 })));
    }

    #[test]
    fn little_memory_holds_the_command_and_keeps_the_slot() {
        let limits = HeavyConfig {
            need_mib: 4608,
            reserve_mib: 1024,
            ..HeavyConfig::default()
        };
        let world = World::new(&limits);
        let free = std::cell::Cell::new(5631);
        let mut waiter = world.waiter(&limits, || mib(free.get()));
        match waiter.step().unwrap() {
            Step::Wait {
                news: Some(held), ..
            } => assert_eq!(
                held.to_string(),
                "the free memory is 5631 MiB below the limit of /sys/fs/cgroup, and 5632 MiB are \
                 necessary"
            ),
            other => panic!("{other:?}"),
        }
        let mut other = world.waiter(&limits, no_reader);
        assert!(matches!(
            other.step().unwrap(),
            Step::Wait {
                news: Some(Held::Busy { .. }),
                ..
            }
        ));
        free.set(5632);
        slot(waiter.step().unwrap());
    }

    #[test]
    fn the_command_does_not_run_after_the_longest_wait() {
        let limits = HeavyConfig {
            need_mib: 1000,
            max_wait_secs: 0,
            ..HeavyConfig::default()
        };
        let world = World::new(&limits);
        let step = world.waiter(&limits, || mib(999)).step().unwrap();
        assert!(
            matches!(step, Step::GiveUp(Held::Memory { .. })),
            "{step:?}"
        );
        // The end of the wait releases the slot.
        until_free(|| ready(world.waiter(&limits, || mib(1000)).step().unwrap()));
        // A system without a value, for example macOS, has only the slot.
        until_free(|| ready(world.waiter(&limits, || None).step().unwrap()));
    }

    #[test]
    fn without_a_need_no_reader_runs() {
        let limits = HeavyConfig::default();
        let world = World::new(&limits);
        slot(world.waiter(&limits, no_reader).step().unwrap());
    }

    #[test]
    fn the_host_reads_the_configuration_and_a_sandbox_the_limits_file() {
        let world = World::new(&HeavyConfig::default());
        let paths = &world.paths;
        std::fs::create_dir_all(paths.config_dir()).unwrap();
        std::fs::write(paths.config_file(), "[heavy]\nslots = 2\nneed_mib = 7\n").unwrap();
        let expected = HeavyConfig {
            slots: 2,
            need_mib: 7,
            ..HeavyConfig::default()
        };
        assert_eq!(limits(paths).unwrap(), expected);
        assert!(slot_file(&paths.pool_dir(), 1).exists());
        // A sandbox hides the configuration and refuses the writes.
        std::fs::remove_file(paths.config_file()).unwrap();
        lock_writes(&paths.pool_dir(), true);
        let sandboxed = limits(paths);
        let step = world.waiter(&expected, || mib(7)).step();
        lock_writes(&paths.pool_dir(), false);
        assert_eq!(sandboxed.unwrap(), expected);
        slot(step.unwrap());
        // The host without the file goes back to the defaults.
        assert_eq!(limits(paths).unwrap(), HeavyConfig::default());
    }

    fn lock_writes(dir: &Path, locked: bool) {
        use std::os::unix::fs::PermissionsExt as _;
        for entry in std::fs::read_dir(dir).unwrap() {
            let mode = if locked { 0o444 } else { 0o644 };
            let path = entry.unwrap().path();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        }
        let mode = if locked { 0o555 } else { 0o755 };
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode)).unwrap();
    }
}

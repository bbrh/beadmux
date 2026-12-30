//! The resources of the machine at one time: memory, swap, CPU and disk
//! (ARCHITECTURE 8.32). `bdm resources` shows them.
//!
//! The probe only reads small files of `/proc` and `/sys/fs/cgroup` and runs
//! no program. It needs no workspace, no tmux and no special rights. Each
//! value names its scope. A value that the system does not give is `None`,
//! and [`Snapshot::unavailable`] has the reason: it is never zero.

use std::os::unix::fs::MetadataExt as _;
use std::path::Path;

use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Serialize, Serializer};

use crate::memory::{
    CgroupMemory, Limit, MemoryReading, SystemMemory, cgroup_top, own_cgroup, read_limit,
    read_number,
};

#[cfg(test)]
mod tests;

/// The version of the JSON form. A new field does not change it. A removed
/// field or a new meaning does.
pub const VERSION: u32 = 1;

const NOT_GIVEN: &str = "this system does not give the value";
const NO_PRESSURE: &str = "the kernel gives no pressure file (PSI)";

/// The resources at one time. The JSON form of `bdm resources`.
#[derive(Debug, Serialize)]
pub struct Snapshot {
    pub version: u32,
    #[serde(serialize_with = "utc_seconds")]
    pub sampled_at: DateTime<Utc>,
    /// The operating system, for example `linux` or `macos`.
    pub os: &'static str,
    /// The kernel also runs processes outside the visible cgroups. Then the
    /// values with [`Scope::System`] include other machines or containers.
    /// `false`: no sign of that.
    pub system_is_shared: bool,
    pub memory: Option<Memory>,
    pub swap: Option<Swap>,
    pub cpu: Cpu,
    pub disk: Option<Disk>,
    pub past: Option<Past>,
    /// Each `None` above, except in [`Memory::levels`], with its reason.
    pub unavailable: Vec<Unavailable>,
}

/// What a value measures.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Scope {
    /// All processes in a cgroup and in the cgroups below it. `/` is the top
    /// of the visible cgroup file system.
    Cgroup { path: String },
    /// All processes of the kernel.
    System,
    /// Only the `bdm` process and what it starts.
    Process,
}

/// The memory now. The values without another scope belong to `scope`, the
/// level with the smallest headroom.
#[derive(Debug, Serialize)]
pub struct Memory {
    pub scope: Scope,
    pub limit_bytes: Option<u64>,
    /// Includes the file cache.
    pub used_bytes: Option<u64>,
    /// The part of `used_bytes` that can leave without swap.
    pub reclaimable_bytes: Option<u64>,
    /// An estimate ([`crate::memory::free_memory`]).
    pub headroom_bytes: u64,
    /// The smallest limit. Its level can have more headroom than `scope`.
    pub effective_limit: Option<EffectiveLimit>,
    pub pressure: Option<Pressure>,
    /// The cgroup of `bdm` first, then its ancestors. A level includes the
    /// levels before it, so nobody can add them.
    pub levels: Vec<Level>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct EffectiveLimit {
    pub bytes: u64,
    pub scope: Scope,
}

/// The memory of one cgroup level. `None`: the kernel does not give the
/// value, or the level has no limit.
#[derive(Debug, Serialize)]
pub struct Level {
    pub cgroup: String,
    pub limit: LimitState,
    pub limit_bytes: Option<u64>,
    /// `memory.high`: above it, the kernel slows the processes down.
    pub high_bytes: Option<u64>,
    pub used_bytes: Option<u64>,
    pub reclaimable_bytes: Option<u64>,
    pub headroom_bytes: Option<u64>,
    pub peak_bytes: Option<u64>,
    pub oom_kills: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LimitState {
    Set,
    Unlimited,
    Unavailable,
}

/// The time in percent that processes waited for the resource (PSI).
#[derive(Debug, PartialEq, Serialize)]
pub struct Pressure {
    pub scope: Scope,
    /// At least one process waited, in the last 10 and 60 seconds.
    pub some_avg10_percent: f64,
    pub some_avg60_percent: f64,
}

/// The swap now, at the level with the smallest free swap.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Swap {
    pub scope: Scope,
    pub limit_bytes: u64,
    pub used_bytes: u64,
    pub free_bytes: u64,
}

#[derive(Debug, Serialize)]
pub struct Cpu {
    pub allowance: Option<CpuAllowance>,
    pub load: Option<Load>,
    pub pressure: Option<Pressure>,
}

/// The number of CPUs that `bdm` can use at most.
#[derive(Debug, PartialEq, Serialize)]
pub struct CpuAllowance {
    pub scope: Scope,
    pub cpus: f64,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct Load {
    pub scope: Scope,
    pub avg_1m: f64,
    pub avg_5m: f64,
    pub avg_15m: f64,
}

/// The file system of the project directory.
#[derive(Debug, Serialize)]
pub struct Disk {
    pub path: String,
    pub total_bytes: u64,
    /// The free space for a user without special rights.
    pub available_bytes: u64,
    /// The disk quota of the machine. `bdm` cannot read it.
    pub quota_bytes: Option<u64>,
}

/// Events before the sample. They say nothing about the pressure now.
#[derive(Debug, Serialize)]
pub struct Past {
    pub scope: Scope,
    /// Changes when the counters start again, for example after a restart of
    /// the machine.
    pub counters_id: Option<String>,
    pub peak_memory_bytes: Option<u64>,
    pub oom_kills: Option<u64>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Unavailable {
    /// The path of the field, for example `memory.pressure`.
    pub metric: &'static str,
    pub reason: String,
}

/// Reads the resources now. `project` is a directory on the file system to
/// measure.
pub fn snapshot(project: &Path) -> Snapshot {
    Probe::new(Path::new("/")).snapshot(project, Utc::now())
}

/// One sample, with `root` in place of `/`.
struct Probe<'a> {
    root: &'a Path,
    unavailable: Vec<Unavailable>,
}

impl<'a> Probe<'a> {
    fn new(root: &'a Path) -> Self {
        Self {
            root,
            unavailable: Vec::new(),
        }
    }

    fn snapshot(mut self, project: &Path, sampled_at: DateTime<Utc>) -> Snapshot {
        let reading = MemoryReading::read(self.root);
        let memory = self.memory(&reading);
        let swap = self.swap(&reading);
        let cpu = self.cpu(&reading);
        let disk = self.disk(project);
        let past = self.past(&reading);
        Snapshot {
            version: VERSION,
            sampled_at,
            os: std::env::consts::OS,
            system_is_shared: self.in_container(),
            memory,
            swap,
            cpu,
            disk,
            past,
            unavailable: self.unavailable,
        }
    }

    /// Records the reason when `value` is `None`.
    fn check<T>(&mut self, metric: &'static str, value: Option<T>, reason: &str) -> Option<T> {
        if value.is_none() {
            self.unavailable.push(Unavailable {
                metric,
                reason: reason.to_owned(),
            });
        }
        value
    }

    fn memory(&mut self, reading: &MemoryReading) -> Option<Memory> {
        let free = self.check("memory", reading.free(), NOT_GIVEN)?;
        let system = reading.system.as_ref();
        let tightest = free
            .cgroup
            .as_ref()
            .and_then(|dir| reading.levels.iter().find(|level| level.dir == *dir));
        let (scope, limit, used, reclaimable) = match tightest {
            Some(level) => (
                self.scope(&level.dir),
                level.limit.and_then(Limit::bytes),
                level.used,
                level.files,
            ),
            None => {
                let total = system.and_then(|system| system.total);
                let unused = system.and_then(|system| system.free);
                (
                    Scope::System,
                    total,
                    total
                        .zip(unused)
                        .map(|(all, free)| all.saturating_sub(free)),
                    unused.map(|unused| free.bytes.saturating_sub(unused)),
                )
            }
        };
        self.check_levels(reading);
        let pressure = self.pressure("memory", &scope);
        Some(Memory {
            limit_bytes: self.check("memory.limit_bytes", limit, NOT_GIVEN),
            used_bytes: self.check("memory.used_bytes", used, NOT_GIVEN),
            reclaimable_bytes: self.check("memory.reclaimable_bytes", reclaimable, NOT_GIVEN),
            headroom_bytes: free.bytes,
            effective_limit: self.check(
                "memory.effective_limit",
                self.effective_limit(reading),
                NOT_GIVEN,
            ),
            pressure: self.check("memory.pressure", pressure, NO_PRESSURE),
            levels: reading
                .levels
                .iter()
                .filter(|level| has_memory(level))
                .map(|level| self.level(level))
                .collect(),
            scope,
        })
    }

    fn effective_limit(&self, reading: &MemoryReading) -> Option<EffectiveLimit> {
        let system = reading.system.as_ref().and_then(|system| system.total);
        reading
            .levels
            .iter()
            .filter_map(|level| {
                Some(EffectiveLimit {
                    bytes: level.limit?.bytes()?,
                    scope: self.scope(&level.dir),
                })
            })
            .chain(system.map(|bytes| EffectiveLimit {
                bytes,
                scope: Scope::System,
            }))
            .min_by_key(|limit| limit.bytes)
    }

    /// Records why a memory limit can be missing in the levels.
    fn check_levels(&mut self, reading: &MemoryReading) {
        let groups = self.read("proc/self/cgroup").unwrap_or_default();
        let version_1 = groups
            .lines()
            .filter_map(|line| line.split(':').nth(1))
            .any(|names| names.split(',').any(|name| name == "memory"));
        let own = own_cgroup(self.root).map(|own| cgroup_top(self.root).join(own));
        let reason = if version_1 {
            "the memory limits are in cgroup version 1, which bdm does not read"
        } else if !reading.levels.iter().any(has_memory) {
            "no cgroup version 2 gives its memory, so a limit of a cgroup is not known"
        } else if !own.is_some_and(|own| own.is_dir()) {
            "the cgroup of bdm is not visible, so its own limit is not known"
        } else if reading
            .levels
            .iter()
            .any(|level| has_memory(level) && (level.limit.is_none() || level.used.is_none()))
        {
            "a cgroup level does not give its limit or its use, so its headroom is not known"
        } else {
            return;
        };
        self.check::<()>("memory.levels", None, reason);
    }

    fn level(&self, level: &CgroupMemory) -> Level {
        Level {
            cgroup: self.cgroup_path(&level.dir),
            limit: match level.limit {
                Some(Limit::Bytes(_)) => LimitState::Set,
                Some(Limit::Unlimited) => LimitState::Unlimited,
                None => LimitState::Unavailable,
            },
            limit_bytes: level.limit.and_then(Limit::bytes),
            high_bytes: read_limit(&level.dir.join("memory.high")).and_then(Limit::bytes),
            used_bytes: level.used,
            reclaimable_bytes: level.files,
            headroom_bytes: level.space(),
            peak_bytes: read_number(&level.dir.join("memory.peak")),
            oom_kills: oom_kills(&level.dir.join("memory.events")),
        }
    }

    fn swap(&mut self, reading: &MemoryReading) -> Option<Swap> {
        let swap = |scope, limit_bytes: u64, used_bytes| Swap {
            scope,
            limit_bytes,
            used_bytes,
            free_bytes: limit_bytes.saturating_sub(used_bytes),
        };
        let system = reading.system.as_ref().and_then(|system| {
            let SystemMemory {
                swap_total: Some(total),
                swap_free: Some(free),
                ..
            } = system
            else {
                return None;
            };
            Some(swap(Scope::System, *total, total.saturating_sub(*free)))
        });
        let smallest = reading
            .levels
            .iter()
            .filter_map(|level| {
                let limit = read_limit(&level.dir.join("memory.swap.max"))?.bytes()?;
                let used = read_number(&level.dir.join("memory.swap.current"))?;
                Some(swap(self.scope(&level.dir), limit, used))
            })
            .chain(system)
            .min_by_key(|swap| swap.free_bytes);
        self.check("swap", smallest, NOT_GIVEN)
    }

    fn cpu(&mut self, reading: &MemoryReading) -> Cpu {
        let own = self
            .read("proc/self/status")
            .as_deref()
            .and_then(cpus_allowed)
            .or_else(|| std::thread::available_parallelism().ok().map(usize::from))
            .and_then(|cpus| u32::try_from(cpus).ok())
            .map(|cpus| CpuAllowance {
                scope: Scope::Process,
                cpus: f64::from(cpus),
            });
        let allowance = own
            .into_iter()
            .chain(reading.levels.iter().filter_map(|level| {
                Some(CpuAllowance {
                    scope: self.scope(&level.dir),
                    cpus: cpu_quota(&level.dir.join("cpu.max"))?,
                })
            }))
            .min_by(|a, b| a.cpus.total_cmp(&b.cpus));
        let load = self.read("proc/loadavg").as_deref().and_then(load);
        let scope = allowance.as_ref().map(|allowance| allowance.scope.clone());
        let pressure = self.pressure("cpu", scope.as_ref().unwrap_or(&Scope::System));
        Cpu {
            allowance: self.check("cpu.allowance", allowance, NOT_GIVEN),
            load: self.check("cpu.load", load, NOT_GIVEN),
            pressure: self.check("cpu.pressure", pressure, NO_PRESSURE),
        }
    }

    fn disk(&mut self, project: &Path) -> Option<Disk> {
        let stat = match rustix::fs::statvfs(project) {
            Ok(stat) => stat,
            Err(error) => {
                let reason = format!("cannot read the file system of the directory: {error}");
                return self.check("disk", None, &reason);
            }
        };
        let quota = self.check(
            "disk.quota_bytes",
            None,
            "bdm cannot read a disk quota of the machine, which can be smaller",
        );
        Some(Disk {
            path: project.to_string_lossy().into_owned(),
            total_bytes: stat.f_blocks.saturating_mul(stat.f_frsize),
            available_bytes: stat.f_bavail.saturating_mul(stat.f_frsize),
            quota_bytes: quota,
        })
    }

    /// The counters of one level, and never a sum: the counters of a cgroup
    /// include the cgroups below it. The top level is the machine when the
    /// kernel is shared. Else the counters of the kernel are more complete.
    fn past(&mut self, reading: &MemoryReading) -> Option<Past> {
        let counted: Vec<_> = reading
            .levels
            .iter()
            .filter_map(|level| Some((level, oom_kills(&level.dir.join("memory.events"))?)))
            .collect();
        let top = cgroup_top(self.root);
        let system = self
            .read("proc/vmstat")
            .as_deref()
            .and_then(|text| key_value(text, "oom_kill"));
        let last = counted.last().copied();
        let past = match (last, system) {
            (Some((level, kills)), system) if level.dir == top || system.is_none() => Past {
                scope: self.scope(&level.dir),
                counters_id: self.counters_id(Some(&level.dir)),
                peak_memory_bytes: read_number(&level.dir.join("memory.peak")),
                oom_kills: Some(kills),
            },
            (_, Some(kills)) => Past {
                scope: Scope::System,
                counters_id: self.counters_id(None),
                peak_memory_bytes: None,
                oom_kills: Some(kills),
            },
            (_, None) => return self.check("past", None, NOT_GIVEN),
        };
        self.check("past.counters_id", past.counters_id.as_ref(), NOT_GIVEN);
        let reason = match past.scope {
            Scope::System => "the kernel records no peak for the whole system",
            _ => NOT_GIVEN,
        };
        self.check("past.peak_memory_bytes", past.peak_memory_bytes, reason);
        Some(past)
    }

    /// The start of the kernel and the id of the cgroup. The kernel gives a
    /// new cgroup a new id, which is the inode of its directory.
    fn counters_id(&self, cgroup: Option<&Path>) -> Option<String> {
        let boot = self.read("proc/sys/kernel/random/boot_id")?;
        let boot = boot.trim();
        match cgroup {
            Some(dir) => Some(format!("{boot}:{}", dir.metadata().ok()?.ino())),
            None => Some(boot.to_owned()),
        }
    }

    /// The pressure of `scope`, else of the whole system.
    fn pressure(&self, resource: &str, scope: &Scope) -> Option<Pressure> {
        let of_cgroup = match scope {
            Scope::Cgroup { path } => {
                let dir = cgroup_top(self.root).join(path.trim_start_matches('/'));
                std::fs::read_to_string(dir.join(format!("{resource}.pressure")))
                    .ok()
                    .and_then(|text| pressure(&text, scope.clone()))
            }
            Scope::System | Scope::Process => None,
        };
        of_cgroup.or_else(|| {
            let text = self.read(&format!("proc/pressure/{resource}"))?;
            pressure(&text, Scope::System)
        })
    }

    /// The top of the visible cgroups is not the root of the kernel: only the
    /// root has no `cgroup.type`.
    fn in_container(&self) -> bool {
        cgroup_top(self.root).join("cgroup.type").exists()
    }

    fn scope(&self, dir: &Path) -> Scope {
        Scope::Cgroup {
            path: self.cgroup_path(dir),
        }
    }

    fn cgroup_path(&self, dir: &Path) -> String {
        let path = dir.strip_prefix(cgroup_top(self.root)).unwrap_or(dir);
        format!("/{}", path.to_string_lossy())
    }

    fn read(&self, file: &str) -> Option<String> {
        std::fs::read_to_string(self.root.join(file)).ok()
    }
}

/// The root of the kernel has no memory files.
fn has_memory(level: &CgroupMemory) -> bool {
    level.limit.is_some() || level.used.is_some()
}

fn oom_kills(events: &Path) -> Option<u64> {
    key_value(&std::fs::read_to_string(events).ok()?, "oom_kill")
}

/// The number in the line `<key> <number>`.
fn key_value(text: &str, key: &str) -> Option<u64> {
    text.lines()
        .filter_map(|line| line.split_once(' '))
        .find(|(name, _)| *name == key)
        .and_then(|(_, value)| value.trim().parse().ok())
}

/// The CPUs of the line `Cpus_allowed_list`, for example `0-3,8`.
fn cpus_allowed(status: &str) -> Option<usize> {
    let list = status
        .lines()
        .find_map(|line| line.strip_prefix("Cpus_allowed_list:"))?;
    list.trim()
        .split(',')
        .map(|range| {
            let (first, last) = range.split_once('-').unwrap_or((range, range));
            let (first, last) = (first.parse::<usize>().ok()?, last.parse::<usize>().ok()?);
            Some(last.checked_sub(first)? + 1)
        })
        .sum()
}

/// The CPUs of a `cpu.max` file: a quota and a period. `None`: no quota.
fn cpu_quota(file: &Path) -> Option<f64> {
    let text = std::fs::read_to_string(file).ok()?;
    let mut words = text.split_whitespace();
    let quota: u32 = words.next()?.parse().ok()?;
    let period: u32 = words.next()?.parse().ok()?;
    (period > 0).then(|| f64::from(quota) / f64::from(period))
}

fn load(text: &str) -> Option<Load> {
    let mut words = text.split_whitespace().map(str::parse);
    let mut next = || words.next()?.ok();
    Some(Load {
        scope: Scope::System,
        avg_1m: next()?,
        avg_5m: next()?,
        avg_15m: next()?,
    })
}

/// Reads the line `some avg10=0.00 avg60=0.00 …`.
fn pressure(text: &str, scope: Scope) -> Option<Pressure> {
    let some = text.lines().find_map(|line| line.strip_prefix("some "))?;
    let value = |key: &str| {
        some.split_whitespace()
            .filter_map(|word| word.split_once('='))
            .find(|(name, _)| *name == key)
            .and_then(|(_, value)| value.parse().ok())
    };
    Some(Pressure {
        scope,
        some_avg10_percent: value("avg10")?,
        some_avg60_percent: value("avg60")?,
    })
}

/// The one form of the sample time in the text and in the JSON.
pub fn time_text(time: &DateTime<Utc>) -> String {
    time.to_rfc3339_opts(SecondsFormat::Secs, true)
}

pub(crate) fn utc_seconds<S: Serializer>(
    time: &DateTime<Utc>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&time_text(time))
}

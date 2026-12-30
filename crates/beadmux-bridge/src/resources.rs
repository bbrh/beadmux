//! The resources of one machine, from the reply of `bdm resources --json`
//! (docs/resources.md), and the OOM kills since the last sample.

use std::time::Duration;

use serde::Deserialize;
use tokio::time::Instant;

use crate::summary::InvalidReply;

/// The version of the JSON form that the bridge knows.
const VERSION: u32 = 1;

const MIB: u64 = 1 << 20;

/// Below this headroom, the queue of `bdm` starts no agent with its default
/// settings: `queue.need_mib` and `queue.reserve_mib`.
const LOW_HEADROOM: u64 = (512 + 1024) * MIB;

/// The time in which a new OOM kill is recent.
pub const RECENT: Duration = Duration::from_secs(30 * 60);

/// What a value measures. A path is text of the guest: compare it, but do not
/// show it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Scope {
    Cgroup {
        path: String,
    },
    System,
    Process,
    #[serde(other)]
    Unknown,
}

/// One sample of a machine. A value that the guest does not know is `None`,
/// and never zero.
#[derive(Debug, Clone, PartialEq)]
pub struct Resources {
    /// The values of [`Scope::System`] include other machines.
    pub system_is_shared: bool,
    pub memory: Option<Memory>,
    pub swap: Option<Swap>,
    pub allowance: Option<Allowance>,
    pub load: Option<Load>,
    pub past: Option<Past>,
    /// The file systems, in the order of the directories of the query.
    pub disks: Vec<Option<Disk>>,
}

/// The memory of the level with the smallest headroom.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Memory {
    pub scope: Scope,
    pub limit_bytes: Option<u64>,
    /// Includes the file cache.
    pub used_bytes: Option<u64>,
    pub headroom_bytes: u64,
    /// The smallest limit, which can be at a different level.
    pub effective_limit: Option<EffectiveLimit>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct EffectiveLimit {
    pub bytes: u64,
    pub scope: Scope,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Swap {
    pub scope: Scope,
    pub limit_bytes: u64,
    pub used_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Allowance {
    pub cpus: f64,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Load {
    pub avg_1m: f64,
}

/// The counters of the past events.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Past {
    pub scope: Scope,
    pub counters_id: Option<String>,
    pub oom_kills: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct Disk {
    pub total_bytes: u64,
    pub available_bytes: u64,
}

/// The JSON form. All other fields stay in the reply.
#[derive(Deserialize)]
struct Snapshot {
    version: u32,
    system_is_shared: bool,
    memory: Option<Memory>,
    swap: Option<Swap>,
    cpu: Cpu,
    disk: Option<Disk>,
    past: Option<Past>,
}

#[derive(Deserialize)]
struct Cpu {
    allowance: Option<Allowance>,
    load: Option<Load>,
}

impl Resources {
    /// Reads the samples in `reply`: one for each of the `directories`
    /// directories of the query. The values of the machine come from the
    /// last sample, and only the disks differ.
    pub fn parse(reply: &[u8], directories: usize) -> Result<Self, InvalidReply> {
        let mut samples = serde_json::Deserializer::from_slice(reply)
            .into_iter::<Snapshot>()
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| InvalidReply::Resources)?;
        if samples.len() != directories || samples.iter().any(|s| s.version != VERSION) {
            return Err(InvalidReply::Resources);
        }
        let disks = samples.iter().map(|sample| sample.disk).collect();
        let last = samples.pop().ok_or(InvalidReply::Resources)?;
        Ok(Self {
            system_is_shared: last.system_is_shared,
            memory: last.memory,
            swap: last.swap,
            allowance: last.cpu.allowance,
            load: last.cpu.load,
            past: last.past,
            disks,
        })
    }
}

impl Memory {
    /// The machine is near its limit: a start of an agent can fill the
    /// memory.
    pub fn is_low(&self) -> bool {
        self.headroom_bytes < LOW_HEADROOM
            || self
                .limit_bytes
                .is_some_and(|limit| self.headroom_bytes < limit / 10)
    }
}

/// OOM kills that occurred between two samples of this bridge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NewKills {
    pub count: u64,
    /// The time of the sample that showed the last of them.
    pub seen: Instant,
}

impl NewKills {
    pub fn is_recent(&self) -> bool {
        self.seen.elapsed() < RECENT
    }
}

/// Compares the OOM counters of the samples of one machine.
#[derive(Debug, Default)]
pub struct OomWatch {
    /// The counters of the last sample that had them.
    base: Option<Past>,
    new: Option<NewKills>,
}

impl OomWatch {
    pub fn new_kills(&self) -> Option<NewKills> {
        self.new
    }

    /// Compares a sample with the one before it. Only counters with the same
    /// scope and the same id have a difference. The first sample, and the
    /// first sample after a restart of the counters, have only old kills.
    pub fn observe(&mut self, past: Option<&Past>, now: Instant) {
        // A sample without a counter keeps the base for the next one.
        let Some((past, kills)) = past.and_then(|past| Some((past, past.oom_kills?))) else {
            return;
        };
        let before = self.base.as_ref().filter(|base| {
            base.scope == past.scope
                && base.counters_id.is_some()
                && base.counters_id == past.counters_id
        });
        let added = before
            .and_then(|base| kills.checked_sub(base.oom_kills?))
            .unwrap_or(0);
        if added > 0 {
            let recent = self.new.filter(NewKills::is_recent);
            self.new = Some(NewKills {
                count: added + recent.map_or(0, |new| new.count),
                seen: now,
            });
        }
        self.base = Some(past.clone());
    }
}

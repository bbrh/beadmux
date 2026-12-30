//! The agent slots of the machine (ARCHITECTURE 8.33): how many agents work
//! now, how many are recommended, and if one more agent can start.
//!
//! All projects share one count. An agent uses a slot from its start until it
//! is finished or parked ([`uses_slot`]). A start that is not complete holds a
//! reservation: an `flock` lock on a file in `<data>/slots`. The kernel
//! releases the lock when the process ends, also after a crash, so no record
//! needs a repair.
//!
//! The number is a guide. Only the queue holds a start because of it. Each
//! other start continues with a warning.

use std::fmt;
use std::fs::{File, OpenOptions, TryLockError};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use beadmux_tmux::PaneInfo;
use chrono::{DateTime, TimeDelta, Utc};

use crate::agent::hook::{HookRecord, HookStatus, read_hook_record};
use crate::config::QueueConfig;
use crate::error::{Result, io_err};
use crate::flock::Flock;
use crate::memory::FreeMemory;
use crate::paths::{Paths, workspace_hash};
use crate::session::model::is_valid_session_name;
use crate::session::store::SessionStore;

/// An agent that ended its turn with work in the background uses its slot for
/// at most this time without output. A server that an agent forgot must not
/// stop the queue for ever.
pub const BACKGROUND_LIMIT: TimeDelta = TimeDelta::hours(1);

/// The lock file that orders the counts and the reservations.
const COUNT_LOCK: &str = "count.lock";

/// True when a live agent uses a slot. `silent` is the time since the last
/// output of its pane, `None` when tmux does not give it.
///
/// The status `idle` is not sufficient: an agent can end a turn and then
/// continue. Two signs decide together:
///
/// - The pane has no output for `quiet`. A working agent of each kind draws
///   its timer each second. An agent that waits at a dialog is parked after
///   this time.
/// - Claude Code tells at the end of a turn if work in the background or a
///   scheduled prompt can wake it ([`HookRecord::background`]). Then the
///   limit is [`BACKGROUND_LIMIT`].
pub fn uses_slot(silent: Option<TimeDelta>, hook: Option<&HookRecord>, quiet: TimeDelta) -> bool {
    let waits = hook.is_some_and(|hook| hook.status == HookStatus::Idle && hook.background);
    let limit = if waits {
        quiet.max(BACKGROUND_LIMIT)
    } else {
        quiet
    };
    silent.is_none_or(|silent| silent < limit)
}

/// An agent session that uses a slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlotUser {
    /// The session name.
    pub session: String,
    /// The workspace of the session.
    pub project: String,
    /// The id of the agent definition, for example `claude`.
    pub agent: String,
}

/// The agent sessions in `panes` that use a slot, of all projects. A project
/// session without an owner uses none: it waits for its helpers and for the
/// operator most of the time, and it would block the agents that it waits for.
pub fn slot_users(
    paths: &Paths,
    panes: &[PaneInfo],
    now: DateTime<Utc>,
    quiet: TimeDelta,
) -> Vec<SlotUser> {
    let mut users: Vec<SlotUser> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for pane in panes {
        let (Some(project), Some(agent)) = (&pane.project, &pane.agent) else {
            continue;
        };
        // The first pane of a session is the pane of the agent.
        if !is_valid_session_name(&pane.session_name)
            || !seen.insert(pane.session_name.as_str())
            || pane.pane_dead
        {
            continue;
        }
        if pane.bead.is_none() && is_plain_project_session(paths, project, &pane.session_name) {
            continue;
        }
        let silent = pane
            .activity
            .and_then(|at| DateTime::from_timestamp(at, 0))
            .map(|at| now - at);
        let hook = read_hook_record(paths, &pane.session_name).ok().flatten();
        if uses_slot(silent, hook.as_ref(), quiet) {
            users.push(SlotUser {
                session: pane.session_name.clone(),
                project: project.clone(),
                agent: agent.clone(),
            });
        }
    }
    users
}

/// True for a project session without an owner. A session without a bead and
/// without a record is an adopted project session.
fn is_plain_project_session(paths: &Paths, project: &str, name: &str) -> bool {
    let records = SessionStore::for_workspace(paths, Path::new(project)).load();
    let records = records.unwrap_or_default();
    records
        .iter()
        .find(|record| record.name == name)
        .is_none_or(|record| record.is_project() && !record.is_helper())
}

/// The use of the machine at one time. The queue, the starts, `bdm slots` and
/// `bdm queue list` all use these values.
#[derive(Debug, Clone, PartialEq)]
pub struct Room {
    /// The agents that use a slot, of all projects.
    pub agents: Vec<SlotUser>,
    /// The workspace that the values are for.
    pub project: String,
    /// The starts that are not complete, of all projects.
    pub starting: usize,
    /// The starts of this project in `starting`.
    pub project_starting: usize,
    /// The beads that a delegated run of this project can start now. The run
    /// goes before the queue.
    pub run_starts: usize,
    /// The recommended number of agents of the machine.
    pub limit: u8,
    /// The lower number of this project, when its file has one.
    pub project_limit: Option<u8>,
    /// The free memory. `None`: this system does not give it.
    pub free: Option<FreeMemory>,
    /// The free memory that one start needs, in MiB. 0: no check.
    pub need_mib: u32,
    /// The free memory that must stay, in MiB.
    pub reserve_mib: u32,
    /// The load average of the last minute. `None`: this system does not
    /// give it.
    pub load: Option<f64>,
}

impl Room {
    /// The used slots of the machine.
    pub fn used(&self) -> usize {
        self.agents.len() + self.starting
    }

    /// The used slots of this project.
    pub fn project_used(&self) -> usize {
        let own = self.agents.iter().filter(|a| a.project == self.project);
        own.count() + self.project_starting
    }

    /// Why the queue starts no agent now. `None`: an agent can start.
    pub fn full(&self) -> Option<Full> {
        let (used, limit) = (self.used(), self.limit);
        if used >= usize::from(limit) {
            return Some(Full::Machine { used, limit });
        }
        let project_used = self.project_used();
        if let Some(limit) = self.project_limit
            && project_used >= usize::from(limit)
        {
            return Some(Full::Project {
                used: project_used,
                limit,
            });
        }
        if let (Some(free), true) = (&self.free, self.need_mib > 0) {
            // A start that is not complete does not use its memory yet.
            let starts = 1 + self.starting as u64;
            let needed_mib = u64::from(self.need_mib) * starts + u64::from(self.reserve_mib);
            if free.mib() < needed_mib {
                return Some(Full::Memory {
                    free_mib: free.mib(),
                    needed_mib,
                });
            }
        }
        let own_limit = self.project_limit.unwrap_or(limit);
        let run = self.run_starts;
        if run > 0
            && (used + run >= usize::from(limit) || project_used + run >= usize::from(own_limit))
        {
            return Some(Full::Run { starts: run });
        }
        None
    }
}

/// Why an agent does not start from the queue now, or the warning of another
/// start.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Full {
    /// The machine has the recommended number of agents.
    Machine {
        /// The used slots.
        used: usize,
        /// The recommended number.
        limit: u8,
    },
    /// The project has its recommended number of agents.
    Project {
        /// The used slots of the project.
        used: usize,
        /// The number of the project file.
        limit: u8,
    },
    /// The free memory is too small.
    Memory {
        /// The free memory in MiB.
        free_mib: u64,
        /// The necessary memory in MiB.
        needed_mib: u64,
    },
    /// The free slots are for a delegated run.
    Run {
        /// The beads that the run can start.
        starts: usize,
    },
    /// `bdm` cannot count the agents.
    Unknown {
        /// The error.
        error: String,
    },
}

impl fmt::Display for Full {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Machine { used, limit } => write!(
                f,
                "{used} agents work on this machine, and the recommended number is {limit}"
            ),
            Self::Project { used, limit } => write!(
                f,
                "{used} agents work in this project, and the recommended number is {limit}"
            ),
            Self::Memory {
                free_mib,
                needed_mib,
            } => write!(
                f,
                "the free memory is {free_mib} MiB, and {needed_mib} MiB are necessary"
            ),
            Self::Run { starts } => write!(
                f,
                "the delegated run goes first and can start {starts} more"
            ),
            Self::Unknown { error } => write!(f, "bdm cannot count the agents: {error}"),
        }
    }
}

/// The slot of one start: hold it from before the claim of the bead until the
/// session runs. The last clone releases the reservation.
#[derive(Debug, Clone)]
pub struct StartSlot(Arc<Reserved>);

#[derive(Debug)]
struct Reserved {
    /// The reservation. `None`: `bdm` could not reserve, and the start
    /// continues without it.
    _lock: Option<Flock>,
    over: Option<Full>,
}

impl StartSlot {
    fn new(lock: Option<Flock>, over: Option<Full>) -> Self {
        Self(Arc::new(Reserved { _lock: lock, over }))
    }

    /// The warning of a start above the recommended number, or with little
    /// memory.
    pub fn warning(&self) -> Option<String> {
        let over = self.0.over.as_ref()?;
        Some(format!("the machine has no free agent slot: {over}"))
    }
}

/// Two slots are equal only when they are one reservation.
impl PartialEq for StartSlot {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for StartSlot {}

/// The reservations of the starts, for one workspace.
#[derive(Debug, Clone)]
pub(crate) struct Slots {
    dir: PathBuf,
    /// The start of the file names of this workspace.
    prefix: String,
}

impl Slots {
    pub(crate) fn new(paths: &Paths, workspace: &Path) -> Self {
        Self {
            dir: paths.slots_dir(),
            prefix: format!("{}-", workspace_hash(workspace)),
        }
    }

    /// Waits for the lock that orders the counts. A count and the reservation
    /// after it need one lock, so two starts never take the last slot. The
    /// function blocks the thread.
    pub(crate) fn lock_count(&self) -> Result<Flock> {
        std::fs::create_dir_all(&self.dir).map_err(io_err("create directory", &self.dir))?;
        let path = self.dir.join(COUNT_LOCK);
        let file = open(&path)?;
        loop {
            match file.lock() {
                Ok(()) => return Ok(Flock::new(file)),
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error) => return Err(io_err("lock", &path)(error)),
            }
        }
    }

    /// The reservations of all projects, and of this workspace. The caller
    /// holds the count lock.
    pub(crate) fn starting(&self) -> Result<(usize, usize)> {
        let (mut all, mut own) = (0, 0);
        let entries = std::fs::read_dir(&self.dir).map_err(io_err("read", &self.dir))?;
        for entry in entries {
            let entry = entry.map_err(io_err("read", &self.dir))?;
            let name = entry.file_name();
            if name == COUNT_LOCK || try_lock(&entry.path())?.is_some() {
                continue;
            }
            all += 1;
            let is_own = name
                .to_str()
                .is_some_and(|name| name.starts_with(&self.prefix));
            own += usize::from(is_own);
        }
        Ok((all, own))
    }

    /// Reserves a slot. The caller holds the count lock.
    pub(crate) fn reserve(&self) -> Result<Flock> {
        let mut number = 0_usize;
        loop {
            let path = self.dir.join(format!("{}{number}", self.prefix));
            if let Some(lock) = try_lock(&path)? {
                return Ok(lock);
            }
            number += 1;
        }
    }
}

fn open(path: &Path) -> Result<File> {
    // No truncate and no replacement: another process can hold the lock.
    OpenOptions::new()
        .append(true)
        .create(true)
        .open(path)
        .map_err(io_err("open", path))
}

/// Takes the lock of `path`. `None`: another start holds it.
fn try_lock(path: &Path) -> Result<Option<Flock>> {
    let file = open(path)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(Flock::new(file))),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(error)) => Err(io_err("lock", path)(error)),
    }
}

/// Decides about one start. `room` and the reservation are under one count
/// lock. With `hold`, a machine without room gives no slot. Else the slot has
/// a warning.
pub(crate) fn decide(
    slots: &Slots,
    room: &Room,
    hold: bool,
) -> Result<std::result::Result<StartSlot, Full>> {
    let full = room.full();
    match full {
        Some(full) if hold => Ok(Err(full)),
        over => Ok(Ok(StartSlot::new(Some(slots.reserve()?), over))),
    }
}

/// The slot of a start that continues when `bdm` cannot count.
pub(crate) fn without_reservation(why: Full) -> StartSlot {
    StartSlot::new(None, Some(why))
}

/// The values of [`Room`] that do not come from tmux. The caller holds the
/// count lock.
pub(crate) fn room(
    slots: &Slots,
    config: &QueueConfig,
    project: String,
    agents: Vec<SlotUser>,
    run_starts: usize,
) -> Result<Room> {
    let (starting, project_starting) = slots.starting()?;
    Ok(Room {
        agents,
        project,
        starting,
        project_starting,
        run_starts,
        limit: config.max_agents,
        project_limit: config.project_max_agents,
        free: crate::memory::free_memory(),
        need_mib: config.need_mib,
        reserve_mib: config.reserve_mib,
        load: load_average(),
    })
}

/// The load average of the last minute. Only Linux has the file.
fn load_average() -> Option<f64> {
    let text = std::fs::read_to_string("/proc/loadavg").ok()?;
    text.split_whitespace().next()?.parse().ok()
}

#[cfg(test)]
mod tests {
    use beadmux_testutil::until_free;

    use super::*;

    const QUIET: TimeDelta = TimeDelta::seconds(180);

    fn hook(status: HookStatus, background: bool) -> HookRecord {
        HookRecord {
            status,
            event: "Stop".to_owned(),
            at: Utc::now(),
            agent_session_id: None,
            background,
        }
    }

    fn user(session: &str, project: &str) -> SlotUser {
        SlotUser {
            session: session.to_owned(),
            project: project.to_owned(),
            agent: "codex".to_owned(),
        }
    }

    fn room_of(agents: Vec<SlotUser>) -> Room {
        Room {
            agents,
            project: "/a".to_owned(),
            starting: 0,
            project_starting: 0,
            run_starts: 0,
            limit: 3,
            project_limit: None,
            free: None,
            need_mib: 512,
            reserve_mib: 1024,
            load: None,
        }
    }

    fn free(mib: u64) -> Option<FreeMemory> {
        Some(FreeMemory {
            bytes: mib << 20,
            cgroup: None,
        })
    }

    #[test]
    fn an_agent_that_is_idle_for_a_moment_uses_its_slot() {
        let idle = hook(HookStatus::Idle, false);
        let secs = |n| Some(TimeDelta::seconds(n));
        for hook in [Some(&idle), None] {
            assert!(uses_slot(secs(0), hook, QUIET));
            // Codex can show its idle screen for 2 minutes before its first turn.
            assert!(uses_slot(secs(125), hook, QUIET));
            assert!(!uses_slot(secs(180), hook, QUIET));
        }
        // tmux does not know the time: never a free slot.
        assert!(uses_slot(None, Some(&idle), QUIET));
    }

    #[test]
    fn work_in_the_background_keeps_the_slot_for_a_limited_time() {
        let waits = hook(HookStatus::Idle, true);
        assert!(uses_slot(Some(TimeDelta::minutes(59)), Some(&waits), QUIET));
        assert!(!uses_slot(Some(BACKGROUND_LIMIT), Some(&waits), QUIET));
    }

    #[test]
    fn an_agent_at_a_dialog_is_parked_after_the_quiet_time() {
        let waiting = hook(HookStatus::Waiting, false);
        assert!(uses_slot(
            Some(TimeDelta::seconds(20)),
            Some(&waiting),
            QUIET
        ));
        assert!(!uses_slot(
            Some(TimeDelta::seconds(200)),
            Some(&waiting),
            QUIET
        ));
    }

    fn pane(session: &str, bead: Option<&str>, activity: i64) -> PaneInfo {
        PaneInfo {
            session_name: session.to_owned(),
            pane_id: "%1".to_owned(),
            bead: bead.map(str::to_owned),
            project: Some("/a".to_owned()),
            agent: Some("codex".to_owned()),
            pane_dead: false,
            dead_status: None,
            dead_signal: None,
            attached: false,
            pane_pid: None,
            width: 80,
            height: 24,
            title: None,
            terminal: None,
            created: None,
            workdir: None,
            command: None,
            custom_name: None,
            activity: Some(activity),
        }
    }

    #[test]
    fn the_count_has_beads_and_helpers_of_all_projects_but_no_project_session() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::new(dir.path().join("config"), dir.path().join("data"));
        let now = Utc::now();
        let at = now.timestamp();
        let record = |name: &str, owner: Option<&str>| -> crate::AgentSession {
            serde_json::from_value(serde_json::json!({
                "name": name, "bead_id": "", "agent": "codex", "agent_session_id": null,
                "workdir": "/a", "created_at": now, "owner": owner,
            }))
            .unwrap()
        };
        SessionStore::for_workspace(&paths, Path::new("/a"))
            .update(|all| {
                all.push(record("bdm-root-a", None));
                all.push(record("bdm-root-a-2", Some("bdm-root-a")));
            })
            .unwrap();
        let dead = PaneInfo {
            pane_dead: true,
            ..pane("bdm-x-2", Some("x-2"), at)
        };
        let other = PaneInfo {
            project: Some("/b".to_owned()),
            ..pane("bdm-y-1", Some("y-1"), at)
        };
        let terminal = PaneInfo {
            agent: None,
            ..pane("bdm-term", None, at)
        };
        let panes = [
            pane("bdm-x-1", Some("x-1"), at),
            // A second pane of the operator in the same session.
            pane("bdm-x-1", Some("x-1"), at),
            dead,
            pane("bdm-x-3", Some("x-3"), at - 200),
            other,
            terminal,
            pane("bdm-root-a", None, at),
            pane("bdm-root-a-2", None, at),
        ];
        let users = slot_users(&paths, &panes, now, QUIET);
        assert_eq!(
            users,
            [
                user("bdm-x-1", "/a"),
                user("bdm-y-1", "/b"),
                user("bdm-root-a-2", "/a")
            ]
        );
    }

    #[test]
    fn the_machine_the_project_the_memory_and_a_run_can_be_full() {
        let two = || vec![user("s-1", "/a"), user("s-2", "/b")];
        assert_eq!(room_of(two()).full(), None);
        let mut room = room_of(two());
        room.starting = 1;
        assert_eq!(room.full(), Some(Full::Machine { used: 3, limit: 3 }));

        let mut room = room_of(two());
        room.project_limit = Some(1);
        assert_eq!(room.full(), Some(Full::Project { used: 1, limit: 1 }));

        let mut room = room_of(Vec::new());
        room.free = free(1536);
        assert_eq!(room.full(), None);
        // The memory of a start that is not complete is not in use yet.
        room.starting = 1;
        let memory = Full::Memory {
            free_mib: 1536,
            needed_mib: 2048,
        };
        assert_eq!(room.full(), Some(memory));
        room.need_mib = 0;
        assert_eq!(room.full(), None);

        let mut room = room_of(vec![user("s-1", "/a")]);
        room.run_starts = 1;
        assert_eq!(room.full(), None);
        room.run_starts = 2;
        assert_eq!(room.full(), Some(Full::Run { starts: 2 }));
    }

    #[test]
    fn two_starts_cannot_take_the_last_slot_and_a_lost_start_keeps_none() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::new(dir.path().join("config"), dir.path().join("data"));
        let a = Slots::new(&paths, Path::new("/a"));
        let b = Slots::new(&paths, Path::new("/b"));
        let config = QueueConfig {
            max_agents: 1,
            need_mib: 0,
            ..QueueConfig::default()
        };
        let start = |slots: &Slots, hold: bool| {
            let _count = slots.lock_count().unwrap();
            let room = room(slots, &config, "/a".to_owned(), Vec::new(), 0).unwrap();
            decide(slots, &room, hold).unwrap()
        };
        let first = start(&a, true).unwrap();
        assert_eq!(first.warning(), None);
        let full = Full::Machine { used: 1, limit: 1 };
        assert_eq!(start(&b, true).unwrap_err(), full);
        assert_eq!(start(&a, true).unwrap_err(), full);
        // Another start continues, with a warning and its own reservation.
        let second = start(&a, false).unwrap();
        let warning = second.warning().unwrap();
        assert!(
            warning.contains("1 agents work on this machine"),
            "{warning}"
        );
        assert_ne!(first, second);
        {
            let _count = a.lock_count().unwrap();
            assert_eq!(a.starting().unwrap(), (2, 2));
            assert_eq!(b.starting().unwrap(), (2, 0));
        }
        // The end of a process closes its files, as this drop does.
        drop((first, second));
        until_free(|| start(&b, true).ok());
    }

    #[test]
    fn many_threads_take_only_the_free_slots() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::new(dir.path().join("config"), dir.path().join("data"));
        let config = QueueConfig {
            max_agents: 2,
            need_mib: 0,
            ..QueueConfig::default()
        };
        let start = || {
            let slots = Slots::new(&paths, Path::new("/a"));
            let _count = slots.lock_count().unwrap();
            let room = room(&slots, &config, "/a".to_owned(), Vec::new(), 0).unwrap();
            decide(&slots, &room, true).unwrap().ok()
        };
        let mut taken: Vec<_> = std::thread::scope(|scope| {
            let threads: Vec<_> = (0..8).map(|_| scope.spawn(start)).collect();
            threads
                .into_iter()
                .filter_map(|thread| thread.join().unwrap())
                .collect()
        });
        assert!(taken.len() <= 2, "{taken:?}");
        // A count locks each free file for a moment, so a thread can see a free
        // slot as busy.
        while taken.len() < 2 {
            taken.push(until_free(start));
        }
        assert_eq!(start(), None);
    }
}

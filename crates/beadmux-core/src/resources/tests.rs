use std::collections::BTreeSet;
use std::path::PathBuf;

use super::*;

const GIB: u64 = 1 << 30;
const MIB: u64 = 1 << 20;
const BOOT: &str = "5f0c0a52-0000-4000-8000-000000000001";

/// A file tree in place of `/`: a kernel with 16 GiB, of which 12 GiB are
/// available, and with 10 CPUs.
struct Machine(tempfile::TempDir);

impl Machine {
    fn new(cgroup: &str) -> Self {
        let machine = Self(tempfile::tempdir().unwrap());
        let kib = |gib: u64| gib * GIB / 1024;
        machine.write(
            "proc/meminfo",
            &format!(
                "MemTotal: {} kB\nMemFree: {} kB\nMemAvailable: {} kB\n\
                 SwapTotal: {} kB\nSwapFree: {} kB\n",
                kib(16),
                kib(9),
                kib(12),
                kib(16),
                kib(14)
            ),
        );
        machine.write("proc/self/cgroup", &format!("0::{cgroup}\n"));
        machine.write(
            "proc/self/status",
            "Name:\tbdm\nCpus_allowed_list:\t0-7,10-11\n",
        );
        machine.write("proc/loadavg", "7.56 11.41 9.99 1/1408 16\n");
        machine.write("proc/vmstat", "nr_free_pages 1\noom_kill 9\n");
        machine.write("proc/sys/kernel/random/boot_id", &format!("{BOOT}\n"));
        machine
    }

    /// The 8 GiB machine of the bead: an unlimited leaf and a limited top.
    fn eight_gib() -> Self {
        let machine = Self::new("/init.scope");
        machine.write("sys/fs/cgroup/cgroup.type", "domain\n");
        machine.level("", Some(8 * GIB), 3 * GIB, GIB, 2);
        machine.write("sys/fs/cgroup/memory.peak", &format!("{}\n", 8 * GIB));
        machine.write("sys/fs/cgroup/memory.swap.max", &format!("{}\n", 4 * GIB));
        machine.write("sys/fs/cgroup/memory.swap.current", &format!("{GIB}\n"));
        machine.write("sys/fs/cgroup/cpu.max", "max 100000\n");
        machine.level("init.scope", None, 100 * MIB, 0, 0);
        machine
    }

    fn root(&self) -> &Path {
        self.0.path()
    }

    fn write(&self, path: &str, text: &str) {
        let path = self.root().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn remove(&self, path: &str) {
        std::fs::remove_file(self.root().join(path)).unwrap();
    }

    fn level(&self, name: &str, limit: Option<u64>, used: u64, files: u64, kills: u64) {
        let write = |file: &str, text: String| {
            self.write(&format!("sys/fs/cgroup/{name}/{file}"), &text);
        };
        let max = limit.map_or("max".to_owned(), |limit| limit.to_string());
        write("memory.max", format!("{max}\n"));
        write("memory.high", "max\n".to_owned());
        write("memory.current", format!("{used}\n"));
        write(
            "memory.stat",
            format!("anon 1\ninactive_file {files}\nactive_file 0\n"),
        );
        write(
            "memory.events",
            format!("low 0\nmax 7\noom 5\noom_kill {kills}\noom_group_kill 0\n"),
        );
    }

    fn sample(&self) -> Snapshot {
        let time = "2026-12-30T10:20:30.5Z".parse().unwrap();
        let snapshot = Probe::new(self.root()).snapshot(self.root(), time);
        assert_each_null_has_a_reason(&snapshot);
        snapshot
    }
}

fn cgroup(path: &str) -> Scope {
    Scope::Cgroup {
        path: path.to_owned(),
    }
}

/// The reasons and the `null` values of the JSON are the same metrics.
fn assert_each_null_has_a_reason(snapshot: &Snapshot) {
    fn nulls(value: &serde_json::Value, path: &str, found: &mut BTreeSet<String>) {
        match value {
            serde_json::Value::Null => {
                found.insert(path.to_owned());
            }
            serde_json::Value::Object(fields) => {
                for (name, value) in fields {
                    let dot = if path.is_empty() { "" } else { "." };
                    nulls(value, &format!("{path}{dot}{name}"), found);
                }
            }
            _ => {}
        }
    }
    let mut found = BTreeSet::new();
    nulls(&serde_json::to_value(snapshot).unwrap(), "", &mut found);
    let reasons: BTreeSet<String> = snapshot
        .unavailable
        .iter()
        .map(|missing| missing.metric.to_owned())
        .filter(|metric| metric != "memory.levels")
        .collect();
    assert_eq!(found, reasons);
}

fn reason<'a>(snapshot: &'a Snapshot, metric: &str) -> Option<&'a str> {
    let mut all = snapshot.unavailable.iter();
    all.find(|missing| missing.metric == metric)
        .map(|missing| missing.reason.as_str())
}

#[test]
fn an_unlimited_leaf_gets_the_limit_of_its_parent() {
    let snapshot = Machine::eight_gib().sample();
    let memory = snapshot.memory.as_ref().unwrap();
    assert_eq!(memory.scope, cgroup("/"));
    assert_eq!(memory.limit_bytes, Some(8 * GIB));
    assert_eq!(memory.used_bytes, Some(3 * GIB));
    assert_eq!(memory.reclaimable_bytes, Some(GIB));
    // Not the 12 GiB of the kernel.
    assert_eq!(memory.headroom_bytes, 6 * GIB);
    let limit = memory.effective_limit.as_ref().unwrap();
    assert_eq!((limit.bytes, &limit.scope), (8 * GIB, &cgroup("/")));
    let levels: Vec<_> = memory
        .levels
        .iter()
        .map(|level| (level.cgroup.as_str(), level.limit, level.headroom_bytes))
        .collect();
    assert_eq!(
        levels,
        [
            ("/init.scope", LimitState::Unlimited, None),
            ("/", LimitState::Set, Some(6 * GIB)),
        ]
    );
    assert!(snapshot.system_is_shared);
    let json = serde_json::to_string(&snapshot).unwrap();
    assert!(!json.contains(&(12 * GIB).to_string()), "{json}");
}

#[test]
fn swap_is_separate_and_the_tightest_level_counts() {
    let machine = Machine::eight_gib();
    let swap = |scope, limit, used| {
        Some(Swap {
            scope,
            limit_bytes: limit * GIB,
            used_bytes: used * GIB,
            free_bytes: (limit - used) * GIB,
        })
    };
    assert_eq!(machine.sample().swap, swap(cgroup("/"), 4, 1));
    machine.write("sys/fs/cgroup/memory.swap.max", "max\n");
    assert_eq!(machine.sample().swap, swap(Scope::System, 16, 2));
}

#[test]
fn the_use_of_other_processes_in_a_parent_reduces_the_headroom() {
    let machine = Machine::new("/a/b");
    machine.level("", Some(8 * GIB), 7 * GIB, GIB / 2, 0);
    machine.level("a", Some(4 * GIB), GIB, 0, 0);
    machine.level("a/b", Some(6 * GIB), GIB / 2, 0, 0);
    let memory = machine.sample().memory.unwrap();
    // The smallest limit and the smallest headroom are at different levels.
    assert_eq!(memory.scope, cgroup("/"));
    assert_eq!(memory.headroom_bytes, 3 * GIB / 2);
    assert_eq!(
        memory.effective_limit,
        Some(EffectiveLimit {
            bytes: 4 * GIB,
            scope: cgroup("/a")
        })
    );

    machine.level("a", Some(4 * GIB), 4 * GIB, 0, 0);
    let memory = machine.sample().memory.unwrap();
    assert_eq!((memory.scope, memory.headroom_bytes), (cgroup("/a"), 0));
}

#[test]
fn a_normal_vm_uses_the_values_of_the_system() {
    let machine = Machine::new("/user.slice/session.scope");
    // The root cgroup of a kernel has no memory files and no type.
    machine.write("sys/fs/cgroup/cgroup.controllers", "cpu memory\n");
    machine.level("user.slice", None, 2 * GIB, 0, 3);
    machine.level("user.slice/session.scope", None, GIB, 0, 1);
    let snapshot = machine.sample();
    assert!(!snapshot.system_is_shared);
    let memory = snapshot.memory.as_ref().unwrap();
    assert_eq!(memory.scope, Scope::System);
    assert_eq!(memory.limit_bytes, Some(16 * GIB));
    assert_eq!(memory.used_bytes, Some(7 * GIB));
    assert_eq!(memory.reclaimable_bytes, Some(3 * GIB));
    assert_eq!(memory.headroom_bytes, 12 * GIB);
    assert_eq!(memory.levels.len(), 2);
    assert_eq!(reason(&snapshot, "memory.levels"), None);
    // `user.slice` does not see a kill in `system.slice`.
    let past = snapshot.past.as_ref().unwrap();
    assert_eq!((&past.scope, past.oom_kills), (&Scope::System, Some(9)));
    assert_eq!(past.counters_id.as_deref(), Some(BOOT));
}

#[test]
fn a_guest_without_usable_cgroups_uses_the_system_and_says_so() {
    let machine = Machine::new("/");
    let snapshot = machine.sample();
    assert_eq!(snapshot.memory.as_ref().unwrap().scope, Scope::System);
    let text = reason(&snapshot, "memory.levels").unwrap();
    assert!(text.contains("no cgroup version 2"), "{text}");

    machine.write("proc/self/cgroup", "9:cpu,memory:/x\n0::/x\n");
    let snapshot = machine.sample();
    let text = reason(&snapshot, "memory.levels").unwrap();
    assert!(text.contains("version 1"), "{text}");

    let machine = Machine::new("/../other");
    machine.level("", Some(8 * GIB), GIB, 0, 0);
    let snapshot = machine.sample();
    assert_eq!(snapshot.memory.as_ref().unwrap().headroom_bytes, 7 * GIB);
    let text = reason(&snapshot, "memory.levels").unwrap();
    assert!(text.contains("not visible"), "{text}");
}

#[test]
fn a_missing_pressure_file_is_unavailable_and_not_zero() {
    let machine = Machine::eight_gib();
    let snapshot = machine.sample();
    assert_eq!(snapshot.memory.as_ref().unwrap().pressure, None);
    assert_eq!(snapshot.cpu.pressure, None);
    assert_eq!(reason(&snapshot, "memory.pressure"), Some(NO_PRESSURE));

    let text = "some avg10=1.50 avg60=0.25 avg300=0.00 total=1\nfull avg10=0.00 avg60=0.00\n";
    let pressure = |scope| {
        Some(Pressure {
            scope,
            some_avg10_percent: 1.5,
            some_avg60_percent: 0.25,
        })
    };
    // The scope says that the value is of the whole kernel.
    machine.write("proc/pressure/memory", text);
    let memory = machine.sample().memory.unwrap();
    assert_eq!(memory.pressure, pressure(Scope::System));
    machine.write("sys/fs/cgroup/memory.pressure", text);
    let memory = machine.sample().memory.unwrap();
    assert_eq!(memory.pressure, pressure(cgroup("/")));
}

#[test]
fn the_past_events_are_of_the_top_level_and_not_a_sum() {
    let machine = Machine::eight_gib();
    machine.level("init.scope", None, 100 * MIB, 0, 2);
    let past = machine.sample().past.unwrap();
    assert_eq!(past.scope, cgroup("/"));
    assert_eq!(past.oom_kills, Some(2));
    assert_eq!(past.peak_memory_bytes, Some(8 * GIB));

    machine.remove("sys/fs/cgroup/memory.peak");
    let snapshot = machine.sample();
    assert_eq!(snapshot.past.as_ref().unwrap().peak_memory_bytes, None);
    assert!(reason(&snapshot, "past.peak_memory_bytes").is_some());
}

#[test]
fn counters_that_start_again_get_a_new_id() {
    let machine = Machine::eight_gib();
    let first = machine.sample().past.unwrap();
    assert_eq!(
        machine.sample().past.unwrap().counters_id,
        first.counters_id
    );

    // The old directory stays, so the new one has another inode.
    let top = machine.root().join("sys/fs/cgroup");
    std::fs::rename(&top, machine.root().join("old")).unwrap();
    machine.level("", Some(8 * GIB), GIB, 0, 0);
    let second = machine.sample().past.unwrap();
    assert_eq!(second.oom_kills, Some(0));
    assert_ne!(second.counters_id, first.counters_id);

    machine.write("proc/sys/kernel/random/boot_id", "other\n");
    let third = machine.sample().past.unwrap();
    assert_ne!(third.counters_id, second.counters_id);
}

#[test]
fn the_cpu_allowance_is_the_smallest_quota_or_the_own_cpus() {
    let machine = Machine::eight_gib();
    let allowance = |scope, cpus| Some(CpuAllowance { scope, cpus });
    let cpu = machine.sample().cpu;
    assert_eq!(cpu.allowance, allowance(Scope::Process, 10.0));
    let load = cpu.load.unwrap();
    assert_eq!((load.scope, load.avg_1m), (Scope::System, 7.56));
    machine.write("sys/fs/cgroup/cpu.max", "250000 100000\n");
    let cpu = machine.sample().cpu;
    assert_eq!(cpu.allowance, allowance(cgroup("/"), 2.5));
}

#[test]
fn a_system_without_proc_marks_the_data_as_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    let snapshot = Probe::new(dir.path()).snapshot(dir.path(), Utc::now());
    assert_each_null_has_a_reason(&snapshot);
    assert!(snapshot.memory.is_none() && snapshot.swap.is_none() && snapshot.past.is_none());
    assert!(snapshot.cpu.load.is_none());
    assert!(snapshot.disk.is_some());
}

#[test]
fn a_missing_directory_has_no_disk_values() {
    let machine = Machine::eight_gib();
    let snapshot = Probe::new(machine.root()).snapshot(&PathBuf::from("/no/such/dir"), Utc::now());
    assert_each_null_has_a_reason(&snapshot);
    assert!(snapshot.disk.is_none() && snapshot.memory.is_some());
}

#[test]
fn the_disk_quota_is_never_the_size_of_the_file_system() {
    let snapshot = Machine::eight_gib().sample();
    let disk = snapshot.disk.as_ref().unwrap();
    assert!(disk.total_bytes > 0 && disk.available_bytes <= disk.total_bytes);
    assert_eq!(disk.quota_bytes, None);
    assert!(reason(&snapshot, "disk.quota_bytes").is_some());
}

#[test]
fn the_json_form_is_stable() {
    let mut snapshot = Machine::eight_gib().sample();
    snapshot.os = "linux";
    snapshot.disk = Some(Disk {
        path: "/project".to_owned(),
        total_bytes: 64 * GIB,
        available_bytes: 32 * GIB,
        quota_bytes: None,
    });
    snapshot.past.as_mut().unwrap().counters_id = Some(format!("{BOOT}:7421"));
    insta::assert_json_snapshot!(snapshot);
}

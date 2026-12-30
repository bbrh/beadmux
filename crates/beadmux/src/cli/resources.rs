//! `bdm resources`: the memory, the swap, the CPU and the disk of the machine
//! now (ARCHITECTURE 8.32). The text and the JSON show the same snapshot.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::Context as _;
use beadmux_core::decisions::clean_line;
use beadmux_core::resources::{
    Level, LimitState, Memory, Pressure, Scope, Snapshot, snapshot, time_text,
};

use super::ls::aligned;

const MISSING: &str = "unavailable";

/// Prints the resources. `dir` is the directory for the disk values, else the
/// current directory.
pub fn run(json: bool, dir: Option<&Path>) -> ExitCode {
    match output(json, dir) {
        Ok(text) => {
            print!("{text}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("bdm resources: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn output(json: bool, dir: Option<&Path>) -> anyhow::Result<String> {
    let dir = std::path::absolute(dir.unwrap_or(&PathBuf::from(".")))
        .context("cannot find the current directory")?;
    let snapshot = snapshot(&dir);
    if json {
        Ok(serde_json::to_string_pretty(&snapshot)? + "\n")
    } else {
        Ok(text(&snapshot))
    }
}

fn text(snapshot: &Snapshot) -> String {
    let scope = |scope: &Scope| scope_text(scope, snapshot.system_is_shared);
    let mut now = vec![row("NOW", "VALUE", "SCOPE")];
    match &snapshot.memory {
        Some(memory) => memory_rows(memory, &scope, &mut now),
        None => now.push(row("memory", MISSING, "-")),
    }
    now.push(match &snapshot.swap {
        Some(swap) => {
            let value = of(swap.used_bytes, swap.limit_bytes);
            row("swap used", &value, &scope(&swap.scope))
        }
        None => row("swap used", MISSING, "-"),
    });
    now.push(match &snapshot.cpu.allowance {
        Some(cpu) => row(
            "CPU allowance",
            &format!("{} CPUs", (cpu.cpus * 100.0).round() / 100.0),
            &scope(&cpu.scope),
        ),
        None => row("CPU allowance", MISSING, "-"),
    });
    now.push(match &snapshot.cpu.load {
        Some(load) => row(
            "load 1, 5, 15 min",
            &format!(
                "{:.2}, {:.2}, {:.2}",
                load.avg_1m, load.avg_5m, load.avg_15m
            ),
            &scope(&load.scope),
        ),
        None => row("load 1, 5, 15 min", MISSING, "-"),
    });
    now.push(pressure_row(
        "CPU pressure",
        snapshot.cpu.pressure.as_ref(),
        &scope,
    ));
    match &snapshot.disk {
        Some(disk) => {
            let place = format!("file system of {}", clean_line(&disk.path));
            let free = of(disk.available_bytes, disk.total_bytes);
            now.push(row("disk free", &free, &place));
            now.push(row("disk quota", &size(disk.quota_bytes), "the machine"));
        }
        None => now.push(row("disk free", MISSING, "-")),
    }

    let mut past = vec![row("PAST", "VALUE", "SCOPE")];
    match &snapshot.past {
        Some(events) => {
            let scope = scope(&events.scope);
            let kills = events.oom_kills.map(|kills| kills.to_string());
            let kills = kills.as_deref().unwrap_or(MISSING);
            past.push(row("memory peak", &size(events.peak_memory_bytes), &scope));
            past.push(row("OOM kills", kills, &scope));
            let id = events.counters_id.as_deref().unwrap_or(MISSING);
            past.push(row("counters id", id, &scope));
        }
        None => past.push(row("OOM kills", MISSING, "-")),
    }

    let time = time_text(&snapshot.sampled_at);
    let mut out = format!("Sampled at {time}\n\n{}\n{}", aligned(&now), aligned(&past));
    if let Some(memory) = snapshot.memory.as_ref().filter(|m| !m.levels.is_empty()) {
        out.push('\n');
        out.push_str(&aligned(&level_rows(&memory.levels)));
        out.push_str("A level includes the levels above it in this table: do not add them.\n");
    }
    if !snapshot.unavailable.is_empty() {
        out.push_str("\nUnavailable:\n");
        for missing in &snapshot.unavailable {
            out.push_str(&format!("- {}: {}\n", missing.metric, missing.reason));
        }
    }
    out
}

fn memory_rows(memory: &Memory, scope: &impl Fn(&Scope) -> String, rows: &mut Vec<Vec<String>>) {
    let place = scope(&memory.scope);
    rows.extend([
        row(
            "memory headroom",
            &format!("about {}", bytes(memory.headroom_bytes)),
            &place,
        ),
        row("memory used", &size(memory.used_bytes), &place),
        row(
            "  reclaimable cache",
            &size(memory.reclaimable_bytes),
            &place,
        ),
        row("memory limit", &size(memory.limit_bytes), &place),
        match &memory.effective_limit {
            Some(limit) => row("smallest limit", &bytes(limit.bytes), &scope(&limit.scope)),
            None => row("smallest limit", MISSING, "-"),
        },
        pressure_row("memory pressure", memory.pressure.as_ref(), scope),
    ]);
}

fn level_rows(levels: &[Level]) -> Vec<Vec<String>> {
    let header = [
        "CGROUP",
        "LIMIT",
        "HIGH",
        "USED",
        "CACHE",
        "HEADROOM",
        "PEAK",
        "OOM KILLS",
    ];
    let mut rows = vec![header.map(str::to_owned).to_vec()];
    let or_dash = |value: Option<u64>| value.map_or("-".to_owned(), bytes);
    rows.extend(levels.iter().map(|level| {
        vec![
            clean_line(&level.cgroup),
            match level.limit {
                LimitState::Set => or_dash(level.limit_bytes),
                LimitState::Unlimited => "no limit".to_owned(),
                LimitState::Unavailable => MISSING.to_owned(),
            },
            or_dash(level.high_bytes),
            size(level.used_bytes),
            size(level.reclaimable_bytes),
            or_dash(level.headroom_bytes),
            size(level.peak_bytes),
            level
                .oom_kills
                .map_or(MISSING.to_owned(), |kills| kills.to_string()),
        ]
    }));
    rows
}

fn pressure_row(
    name: &str,
    pressure: Option<&Pressure>,
    scope: &impl Fn(&Scope) -> String,
) -> Vec<String> {
    match pressure {
        Some(pressure) => row(
            name,
            &format!(
                "{:.2}% in 10 s, {:.2}% in 60 s",
                pressure.some_avg10_percent, pressure.some_avg60_percent
            ),
            &scope(&pressure.scope),
        ),
        None => row(name, MISSING, "-"),
    }
}

fn scope_text(scope: &Scope, system_is_shared: bool) -> String {
    match scope {
        Scope::Cgroup { path } => format!("cgroup {}", clean_line(path)),
        Scope::System if system_is_shared => "system, shared with other machines".to_owned(),
        Scope::System => "system".to_owned(),
        Scope::Process => "this process".to_owned(),
    }
}

fn row(name: &str, value: &str, scope: &str) -> Vec<String> {
    [name, value, scope].map(str::to_owned).to_vec()
}

fn of(part: u64, whole: u64) -> String {
    format!("{} of {}", bytes(part), bytes(whole))
}

fn size(value: Option<u64>) -> String {
    value.map_or(MISSING.to_owned(), bytes)
}

/// Bytes in MiB, or in GiB from 1 GiB, rounded down: a small headroom never
/// looks larger.
fn bytes(value: u64) -> String {
    const MIB: u64 = 1 << 20;
    const GIB: u64 = 1 << 30;
    if value < GIB {
        return format!("{} MiB", value / MIB);
    }
    let tenths = value % GIB * 10 / GIB;
    format!("{}.{tenths} GiB", value / GIB)
}

#[cfg(test)]
mod tests {
    use beadmux_core::resources::{
        Cpu, CpuAllowance, Disk, EffectiveLimit, Load, Past, Swap, Unavailable, VERSION,
    };

    use super::*;

    const GIB: u64 = 1 << 30;

    fn missing(metric: &'static str) -> Unavailable {
        Unavailable {
            metric,
            reason: "no value".to_owned(),
        }
    }

    fn sample() -> Snapshot {
        let top = || Scope::Cgroup {
            path: "/".to_owned(),
        };
        let level = |cgroup: &str, limit: Option<u64>| Level {
            cgroup: cgroup.to_owned(),
            limit: limit.map_or(LimitState::Unlimited, |_| LimitState::Set),
            limit_bytes: limit,
            high_bytes: None,
            used_bytes: Some(3 * GIB),
            reclaimable_bytes: Some(GIB / 2),
            headroom_bytes: limit.map(|limit| limit - 5 * GIB / 2),
            peak_bytes: None,
            oom_kills: Some(2),
        };
        Snapshot {
            version: VERSION,
            sampled_at: "2026-12-30T10:20:30.5Z".parse().unwrap(),
            os: "linux",
            system_is_shared: true,
            memory: Some(Memory {
                scope: top(),
                limit_bytes: Some(8 * GIB),
                used_bytes: Some(3 * GIB),
                reclaimable_bytes: Some(GIB / 2),
                headroom_bytes: 11 * GIB / 2,
                effective_limit: Some(EffectiveLimit {
                    bytes: 8 * GIB,
                    scope: top(),
                }),
                pressure: None,
                levels: vec![level("/init.scope", None), level("/", Some(8 * GIB))],
            }),
            swap: Some(Swap {
                scope: top(),
                limit_bytes: 4 * GIB,
                used_bytes: GIB,
                free_bytes: 3 * GIB,
            }),
            cpu: Cpu {
                allowance: Some(CpuAllowance {
                    scope: Scope::Process,
                    cpus: 10.0,
                }),
                load: Some(Load {
                    scope: Scope::System,
                    avg_1m: 7.56,
                    avg_5m: 11.4,
                    avg_15m: 9.99,
                }),
                pressure: Some(Pressure {
                    scope: Scope::System,
                    some_avg10_percent: 1.5,
                    some_avg60_percent: 0.0,
                }),
            },
            disk: Some(Disk {
                path: "/project\u{1b}[31m".to_owned(),
                total_bytes: 100 * GIB,
                available_bytes: 40 * GIB,
                quota_bytes: None,
            }),
            past: Some(Past {
                scope: top(),
                counters_id: Some("boot:7421".to_owned()),
                peak_memory_bytes: Some(8 * GIB),
                oom_kills: Some(2),
            }),
            unavailable: vec![missing("memory.pressure"), missing("disk.quota_bytes")],
        }
    }

    #[test]
    fn the_text_shows_the_scopes_and_the_missing_values() {
        let text = text(&sample());
        assert!(!text.contains('\u{1b}'), "{text}");
        insta::assert_snapshot!(text);
    }

    #[test]
    fn the_text_without_any_value_has_no_number() {
        let snapshot = Snapshot {
            memory: None,
            swap: None,
            cpu: Cpu {
                allowance: None,
                load: None,
                pressure: None,
            },
            disk: None,
            past: None,
            unavailable: vec![missing("memory")],
            ..sample()
        };
        let text = text(&snapshot);
        for line in text.lines().filter(|line| line.contains(MISSING)) {
            assert!(line.ends_with('-'), "{line}");
        }
        assert_eq!(text.matches(MISSING).count(), 7, "{text}");
    }

    #[test]
    fn a_size_is_rounded_down() {
        assert_eq!(bytes(0), "0 MiB");
        assert_eq!(bytes(GIB - 1), "1023 MiB");
        assert_eq!(bytes(8 * GIB), "8.0 GiB");
        assert_eq!(bytes(8 * GIB - 1), "7.9 GiB");
    }
}

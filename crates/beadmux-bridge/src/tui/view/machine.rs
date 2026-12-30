//! The resources of a machine: one line above its targets, and all values
//! below the list.

use ratatui::style::Style;
use ratatui::text::{Line, Span};

use super::{ACCENT, AMBER, DIM, RED, Text, age, dim, fit, short, truncate};
use crate::overview::{CheckState, MachineRow, Row};
use crate::resources::{Memory, Resources, Scope};

const MIB: u64 = 1 << 20;
const GIB: u64 = 1 << 30;

fn alert() -> Style {
    Style::new().fg(RED).bold()
}

/// The number of recent OOM kills.
fn recent_kills(machine: &MachineRow) -> Option<u64> {
    let new = machine.new_kills().filter(|new| new.is_recent())?;
    Some(new.count)
}

/// The number of machines with recent OOM kills, and with little memory. A
/// failed check does not tell the memory now.
pub(super) fn warnings(machines: &[MachineRow]) -> (usize, usize) {
    let killed = machines.iter().filter(|m| recent_kills(m).is_some());
    let low = machines.iter().filter(|machine| {
        let good = match machine.resources() {
            CheckState::Current(good) | CheckState::Stale(good) => good,
            CheckState::NotChecked | CheckState::Failed { .. } => return false,
        };
        good.value.memory.as_ref().is_some_and(Memory::is_low)
    });
    (killed.count(), low.count())
}

/// The line above the targets of a machine. The most important values are
/// first: a narrow screen drops the last.
pub(super) fn line(machine: &MachineRow, width: usize) -> Line<'static> {
    let state = machine.resources();
    let current = matches!(state, CheckState::Current(_));
    let good = state.last_good();
    let mut parts: Vec<Text> = Vec::new();
    if let CheckState::Failed { error, .. } = state {
        parts.push(vec![Span::styled(short(error), Style::new().fg(RED))]);
    }
    let kills = recent_kills(machine);
    if let Some(count) = kills {
        parts.push(vec![Span::styled(format!("{count} new OOM"), alert())]);
    }
    match good {
        Some(good) => parts.extend(values(&good.value, age(good.at.elapsed()), current)),
        None if parts.is_empty() => {
            parts.push(vec![Span::styled("not checked yet", dim())]);
        }
        None => {}
    }

    let low = good.is_some_and(|good| good.value.memory.as_ref().is_some_and(Memory::is_low));
    let (mark, style) = if kills.is_some() || (low && !matches!(state, CheckState::Failed { .. })) {
        ("! ", alert())
    } else {
        match state {
            CheckState::Failed { .. } => ("✕ ", Style::new().fg(RED)),
            CheckState::NotChecked => ("· ", dim()),
            CheckState::Current(_) | CheckState::Stale(_) => ("  ", dim()),
        }
    };
    let name = truncate(&machine.machine().to_string(), (width / 3).max(8));
    let mut line = vec![
        Span::styled(mark, style),
        Span::styled(name, Style::new().fg(ACCENT)),
    ];
    let mut used: usize = line.iter().map(Span::width).sum();
    for (index, part) in parts.into_iter().enumerate() {
        used += 3 + part.iter().map(Span::width).sum::<usize>();
        // The first value always shows, also when it is cut.
        if index > 0 && used > width {
            break;
        }
        line.push(Span::styled(" · ", dim()));
        line.extend(part);
    }
    fit(line, width)
}

/// The values of one sample. Values that are not current have no colors and
/// a mark.
fn values(sample: &Resources, age: String, current: bool) -> Vec<Text> {
    let mut parts = Vec::new();
    let last = if current { "" } else { "last: " };
    match &sample.memory {
        Some(memory) => {
            let low = memory.is_low();
            let word = if low { "LOW " } else { "" };
            let style = match (current, low) {
                (false, _) => dim(),
                (true, true) => Style::new().fg(AMBER).bold(),
                (true, false) => Style::new(),
            };
            let headroom = bytes(memory.headroom_bytes);
            parts.push(vec![Span::styled(
                format!("{last}{word}{headroom} headroom"),
                style,
            )]);
            if let Some((used, limit)) = memory.used_bytes.zip(memory.limit_bytes) {
                parts.push(plain(format!("RAM {}", of(used, limit))));
            }
        }
        None => parts.push(plain(format!("{last}memory not available"))),
    }
    parts.push(plain(age));
    if let Some(load) = &sample.load {
        let load = load.avg_1m;
        parts.push(plain(match (&sample.allowance, sample.system_is_shared) {
            (_, true) => format!("load {load:.1} (shared)"),
            (Some(allowed), false) => format!("load {load:.1}/{} CPUs", cpus(allowed.cpus)),
            (None, false) => format!("load {load:.1}"),
        }));
    }
    if let Some(swap) = sample.swap.as_ref().filter(|swap| swap.limit_bytes > 0) {
        parts.push(plain(format!(
            "swap {}",
            of(swap.used_bytes, swap.limit_bytes)
        )));
    }
    parts
}

fn plain(text: String) -> Text {
    vec![Span::styled(text, Style::new().fg(DIM))]
}

/// The free space for the row of a target. An old value shows only below the
/// list, where it has its age.
pub(super) fn disk_free(row: &Row, machine: &MachineRow) -> String {
    let disk = match machine.resources() {
        CheckState::Current(good) => row.disk(&good.value),
        _ => None,
    };
    disk.map_or_else(String::new, |disk| bytes(disk.available_bytes))
}

/// All values of the machine of `row`, with their scopes. The most important
/// lines are first.
pub(super) fn details(row: &Row, machine: &MachineRow) -> Vec<(String, Style)> {
    let state = machine.resources();
    let name = machine.machine();
    let checking = if machine.is_checking() {
        " · checking…"
    } else {
        ""
    };
    let mut lines = Vec::new();
    if let CheckState::Failed { error, .. } = state {
        lines.push((
            format!("Resources of {name} not available: {error}"),
            Style::new().fg(RED),
        ));
    }
    if let Some(new) = machine.new_kills() {
        let style = if new.is_recent() { alert() } else { dim() };
        let seen = age(new.seen.elapsed());
        lines.push((format!("OOM kills: {} new, seen {seen}", new.count), style));
    }
    let Some(good) = state.last_good() else {
        lines.push((format!("No sample of {name} yet{checking}"), dim()));
        return lines;
    };
    let sample = &good.value;
    let old = match state {
        CheckState::Current(_) => "",
        _ => "last ",
    };
    lines.push((
        format!(
            "Machine {name}, {old}sample {}{checking}",
            age(good.at.elapsed())
        ),
        dim(),
    ));
    let shared = sample.system_is_shared;
    lines.extend(
        [
            memory_text(sample.memory.as_ref(), shared),
            swap_and_cpu_text(sample),
            disk_text(row, sample),
            past_text(sample),
        ]
        .map(|text| (text, dim())),
    );
    lines
}

fn memory_text(memory: Option<&Memory>, shared: bool) -> String {
    let Some(memory) = memory else {
        return "Memory: not available".to_owned();
    };
    let or_unknown = |value: Option<u64>| value.map_or("unknown".to_owned(), bytes);
    let mut text = format!(
        "Memory: about {} headroom, {} used with cache, limit {} ({})",
        bytes(memory.headroom_bytes),
        or_unknown(memory.used_bytes),
        or_unknown(memory.limit_bytes),
        scope_text(&memory.scope, shared),
    );
    if let Some(limit) = &memory.effective_limit
        && limit.scope != memory.scope
    {
        text.push_str(&format!(
            " · smallest limit {} ({})",
            bytes(limit.bytes),
            scope_text(&limit.scope, shared)
        ));
    }
    text
}

fn swap_and_cpu_text(sample: &Resources) -> String {
    let shared = sample.system_is_shared;
    let swap = match &sample.swap {
        Some(swap) if swap.limit_bytes == 0 => "none".to_owned(),
        Some(swap) => format!(
            "{} used ({})",
            of(swap.used_bytes, swap.limit_bytes),
            scope_text(&swap.scope, shared)
        ),
        None => "not available".to_owned(),
    };
    let load = match &sample.load {
        Some(load) => format!(
            "load {:.1} ({})",
            load.avg_1m,
            scope_text(&Scope::System, shared)
        ),
        None => "load not available".to_owned(),
    };
    let allowance = match &sample.allowance {
        Some(allowed) => format!("{} CPUs allowed", cpus(allowed.cpus)),
        None => "allowance not available".to_owned(),
    };
    let percent = match (&sample.load, &sample.allowance) {
        (Some(load), Some(allowed)) if !shared && allowed.cpus > 0.0 => {
            format!(" = {:.0}%", load.avg_1m / allowed.cpus * 100.0)
        }
        _ => String::new(),
    };
    format!("Swap: {swap} · CPU: {load}, {allowance}{percent}")
}

fn disk_text(row: &Row, sample: &Resources) -> String {
    let directory = &row.target().directory;
    match row.disk(sample) {
        Some(disk) => format!(
            "Disk: {} free on the file system of {directory}",
            of(disk.available_bytes, disk.total_bytes)
        ),
        None => format!("Disk: not available for {directory}"),
    }
}

fn past_text(sample: &Resources) -> String {
    let past = sample.past.as_ref();
    let Some((past, kills)) = past.and_then(|past| Some((past, past.oom_kills?))) else {
        return "OOM kills: not available".to_owned();
    };
    let scope = scope_text(&past.scope, sample.system_is_shared);
    let unknown = if past.counters_id.is_none() {
        " · new kills cannot be found"
    } else {
        ""
    };
    format!("OOM kills since the start of the counters: {kills} ({scope}){unknown}")
}

/// The scope in words of the bridge: a path of the guest does not show.
fn scope_text(scope: &Scope, system_is_shared: bool) -> &'static str {
    match scope {
        Scope::Cgroup { path } if path == "/" => "machine",
        Scope::Cgroup { .. } => "a cgroup in the machine",
        Scope::System if system_is_shared => "kernel, shared with other machines",
        Scope::System => "machine",
        Scope::Process => "bdm",
        Scope::Unknown => "unknown scope",
    }
}

fn cpus(value: f64) -> f64 {
    (value * 10.0).round() / 10.0
}

/// `part/whole`, with one unit when both have the same.
fn of(part: u64, whole: u64) -> String {
    let (part, whole) = (bytes(part), bytes(whole));
    match (part.split_once(' '), whole.split_once(' ')) {
        (Some((number, unit)), Some((_, other))) if unit == other => format!("{number}/{whole}"),
        _ => format!("{part}/{whole}"),
    }
}

/// Bytes in MiB, or in GiB from 1 GiB, rounded down as in `bdm resources`.
fn bytes(value: u64) -> String {
    if value < GIB {
        return format!("{} MiB", value / MIB);
    }
    format!("{}.{} GiB", value / GIB, value % GIB * 10 / GIB)
}

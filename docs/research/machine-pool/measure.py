#!/usr/bin/env python3
"""Runs one command and samples the memory of its process tree.

measure.py <label> <min headroom MiB> -- <command>
Prints one JSON line. It stops its own command when the headroom of the
guest goes below the minimum, thus a measurement causes no OOM kill.
PSS counts a shared page one time in the sum of the tree.
"""
import json, os, signal, subprocess, sys, time
from pathlib import Path
sys.path.insert(0, str(Path(__file__).parent))
from pool import snapshot


def tree(root):
    children = {}
    for entry in Path("/proc").iterdir():
        if entry.name.isdigit():
            try:
                parent = int((entry / "stat").read_text().rsplit(")", 1)[1].split()[1])
            except (OSError, IndexError):
                continue
            children.setdefault(parent, []).append(int(entry.name))
    out, todo = [], [root]
    while todo:
        pid = todo.pop()
        out.append(pid)
        todo += children.get(pid, [])
    return out


def pss(pid):
    try:
        for line in Path(f"/proc/{pid}/smaps_rollup").read_text().splitlines():
            if line.startswith("Pss:"):
                return int(line.split()[1]) * 1024
    except OSError:
        pass
    return 0


def counters():
    """Events of the whole guest: they also show the work of others."""
    root = Path("/sys/fs/cgroup")
    pairs = dict(l.split() for f in ("memory.events", "memory.stat", "cpu.stat")
                 for l in (root / f).read_text().splitlines())
    return {k: int(pairs[k]) for k in ("max", "oom_kill", "pgmajfault", "usage_usec")}


label, floor, command = sys.argv[1], int(sys.argv[2]), sys.argv[4:]
before, events = snapshot(), counters()
load = Path("/proc/loadavg").read_text().split()[0]
begin, trace, low, stopped = time.monotonic(), [], before["headroom_mib"], False
child = subprocess.Popen(command, start_new_session=True,
                         stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
log = Path(os.environ["TMPDIR"], f"measure-{label}.log")
with log.open("wb") as sink:
    os.set_blocking(child.stderr.fileno(), False)
    while child.poll() is None:
        pids = tree(child.pid)
        sizes = [pss(p) for p in pids]
        room = snapshot()["headroom_mib"]
        low = min(low, room)
        trace.append((round(time.monotonic() - begin, 1), sum(sizes) >> 20,
                      max(sizes) >> 20, len(pids)))
        sink.write(child.stderr.read() or b"")
        if room < floor:
            os.killpg(child.pid, signal.SIGKILL)
            stopped = True
        time.sleep(0.25)
    sink.write(child.stderr.read() or b"")
wall = time.monotonic() - begin
usage = os.times()
delta = {k: v - events[k] for k, v in counters().items()}
own = usage.children_user + usage.children_system
print(json.dumps({
    "label": label, "exit": child.returncode, "stopped": stopped,
    "wall_s": round(wall, 1),
    "cpu_s": round(usage.children_user + usage.children_system, 1),
    "mean_cores": round((usage.children_user + usage.children_system) / wall, 2),
    "peak_tree_mib": max((t[1] for t in trace), default=0),
    "peak_process_mib": max((t[2] for t in trace), default=0),
    "peak_processes": max((t[3] for t in trace), default=0),
    "headroom_before_mib": before["headroom_mib"], "headroom_low_mib": low,
    "swap_used_mib": before.get("swap_used_mib"),
    "other_cpu_s": round(delta["usage_usec"] / 1e6 - own, 1),
    "limit_hits": delta["max"], "major_faults": delta["pgmajfault"],
    "oom_kills": delta["oom_kill"], "loadavg_before": load,
    "loadavg_after": Path("/proc/loadavg").read_text().split()[0],
}))
Path(os.environ["TMPDIR"], f"trace-{label}.json").write_text(json.dumps(trace))

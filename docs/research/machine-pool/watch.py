#!/usr/bin/env python3
"""Samples the guest for some seconds and changes nothing: watch.py [seconds]"""
import json, sys, time
from pathlib import Path
from pool import snapshot

seconds = int(sys.argv[1]) if len(sys.argv) > 1 else 50


def usage():
    pairs = dict(l.split() for f in ("cpu.stat", "memory.events", "memory.stat")
                 for l in Path("/sys/fs/cgroup", f).read_text().splitlines())
    return {k: int(pairs[k]) for k in ("usage_usec", "max", "oom_kill", "pgmajfault")}


first, begin, rows = usage(), time.monotonic(), []
while time.monotonic() - begin < seconds:
    s = snapshot()
    rows.append((s["headroom_mib"], s["cgroup_used_mib"], s["swap_used_mib"],
                 float(Path("/proc/loadavg").read_text().split()[0])))
    time.sleep(1)
delta = {k: v - first[k] for k, v in usage().items()}
print(json.dumps({
    "seconds": seconds, "headroom_min_mib": min(r[0] for r in rows),
    "headroom_max_mib": max(r[0] for r in rows), "used_max_mib": max(r[1] for r in rows),
    "swap_max_mib": max(r[2] for r in rows), "load_max": max(r[3] for r in rows),
    "mean_cores": round(delta["usage_usec"] / 1e6 / seconds, 2),
    "limit_hits": delta["max"], "major_faults": delta["pgmajfault"],
    "oom_kills": delta["oom_kill"]}))

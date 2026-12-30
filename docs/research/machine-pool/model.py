#!/usr/bin/env python3
"""A model of overlapping builds, with the trace of one measured build.

model.py <trace.json> <cpu seconds> [<agents>] [<limit MiB>] [<base MiB>]
Each agent repeats: light work, then one build. CPU is divided equally. A
build advances with its share, up to the mean cores of the measured build.
Thus the times are a model and not a measurement. It has no swap and no
slowdown from memory pressure, which makes the case without a pool look
better than it is.
"""
import json, random, sys

trace = json.load(open(sys.argv[1]))
cpu = float(sys.argv[2])
agents = int(sys.argv[3]) if len(sys.argv) > 3 else 4
limit = int(sys.argv[4]) if len(sys.argv) > 4 else 8192
base = int(sys.argv[5]) if len(sys.argv) > 5 else 1500
CORES, STEP, BUILDS, SEEDS = 6, 0.5, 5, 40
span = trace[-1][0]
mean = cpu / span


def memory(part):
    return trace[min(int(part * len(trace)), len(trace) - 1)][1]


def simulate(slots, seed):
    rand = random.Random(seed)
    # state: [phase, value, builds]. Phases: light, queue, build.
    state = [["light", rand.uniform(0, 240), 0] for _ in range(agents)]
    queue, waits, since, now, peak, over = [], [], {}, 0.0, 0, 0.0
    while any(s[2] < BUILDS for s in state):
        for i, s in enumerate(state):
            if s[0] == "light" and s[2] < BUILDS:
                s[1] -= STEP
                if s[1] <= 0:
                    s[0] = "queue"; queue.append(i); since[i] = now
        active = [s for s in state if s[0] == "build"]
        while queue and len(active) < slots:
            i = queue.pop(0)
            waits.append(now - since[i])
            state[i][0], state[i][1] = "build", 0.0
            active.append(state[i])
        if active:
            used = base + sum(memory(s[1]) for s in active)
            peak = max(peak, used)
            over += STEP if used > limit else 0
            speed = min(mean, CORES / len(active)) / cpu
            for s in active:
                s[1] += speed * STEP
                if s[1] >= 1:
                    s[0], s[1], s[2] = "light", rand.uniform(60, 240), s[2] + 1
        now += STEP
    return now, max(waits), sum(waits) / len(waits), peak, over


print(f"{agents} agents, {BUILDS} builds each, {SEEDS} seeds, limit {limit} MiB, base {base} MiB")
print("slots  time_s  mean_wait_s  max_wait_s  peak_MiB  s_above_limit")
for slots in range(1, agents + 1):
    rows = [simulate(slots, seed) for seed in range(SEEDS)]
    avg = lambda k: sum(r[k] for r in rows) / SEEDS
    print(f"{slots:5}  {avg(0):6.0f}  {avg(2):11.0f}  {max(r[1] for r in rows):10.0f}"
          f"  {max(r[3] for r in rows):8}  {avg(4):13.1f}")

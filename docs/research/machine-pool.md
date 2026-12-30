# A machine pool for agent starts and heavy commands

Research for the bead bdd-k2u, 2026-12-30, in the machine `bdd` (OrbStack,
6 cores). It is a recommendation. It changes no behavior of `bdm`. The purpose
is to prevent an overload of the machine. The pool is not a hard limit.

## Result

1. Add one slot for heavy commands for the whole guest: an `flock` lock on a
   file in the data directory of `bdm`. A command such as
   `bdm heavy -- cargo test` takes it. This is the smallest useful policy,
   because builds are the load, and not the agents.
2. After the command gets the slot, compare the free memory with the need of
   the command, each time that it wakes. Wait at most 90 seconds. Then stop
   with exit code 75 and do not run the command.
3. Before a start claims a bead, reserve memory in one step under one lock.
   With too little memory, the queue and a delegated run hold the start and
   give the reason. A manual start gets a warning and can continue.
4. Use no record of slots that needs a repair. The kernel releases a lock when
   its owner ends, also after a crash.

All four parts are cooperative. An agent that runs `cargo` directly bypasses
the slot. Only a memory limit of the OS on the process tree can enforce a
limit, and nobody tested one on this machine (see "Enforcement").

**The operator must check one fact first: the limit of the machine is still
8 GiB.** See the next section.

## The machine

| Value | Measured | Source |
| --- | --- | --- |
| Memory limit of the machine | 8192 MiB | `/sys/fs/cgroup/memory.max` |
| Swap limit of the machine | 4096 MiB | `memory.swap.max` |
| Swap in use | 4086 to 4095 MiB | `memory.swap.current` |
| OOM kills since the boot | 2, no new one in this work | `memory.events` |
| Memory of the OrbStack VM | 16098 MiB | `/proc/meminfo` |
| Swap of the OrbStack VM | 17122 MiB | `/proc/meminfo` |

- The note on the bead gives 16 GB of memory and 17 GB of swap. These are the
  values of `free` and `/proc/meminfo`. They describe the VM that all OrbStack
  machines share. bdd-0j6 recorded the same 15.7 GiB on 2026-12-29, together
  with the limit of 8 GiB. The limit did not change. A policy that reads only
  `MemAvailable` permits too much: it showed 10.5 GiB when 7.1 GiB was
  available below the limit.
- The swap of the machine is full. Thus swap absorbs no more pressure.
- `/tmp` is a `tmpfs`, so its files use memory or swap. It had 4.2 GB of
  files. 3.7 GB of them are one cargo target directory of 2026-12-29,
  `/tmp/claude-501/omk/main-target`. Its size agrees with the full swap, but
  this work did not prove the relation. This work did not delete it.
- No pressure files exist, and a sandboxed command can only read the cgroup
  files.

## Measurements

`measure.py` samples the proportional memory (PSS) of the process tree four
times each second. The "rebuild" compiles the five workspace crates and links
all test programs, with the dependencies ready. The command is
`cargo test --workspace --no-run`. One cargo command of this work ran at a
time.

| Command | Jobs | Time | CPU time | Mean cores | Peak of the tree | Lowest headroom | CPU time of others |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Rebuild | 6 | 44.9 s | 167 s | 3.7 | 4162 MiB | 3398 MiB | 17 s |
| Rebuild, again | 6 | 47.3 s | 158 s | 3.3 | 4275 MiB | 2959 MiB | 12 s |
| Rebuild | 4 | 46.5 s | 156 s | 3.4 | 4260 MiB | 3008 MiB | 11 s |
| Rebuild | 3 | 55.9 s | 151 s | 2.7 | 4008 MiB | 3199 MiB | 15 s |
| Rebuild | 2 | 81.8 s | 148 s | 1.8 | 2619 MiB | 4345 MiB | 48 s |
| Test build, all dependencies too | 6 | 57.0 s | 217 s | 3.8 | 4667 MiB | 2961 MiB | Not recorded |
| `cargo check`, all dependencies too | 6 | 25.8 s | 79 s | 3.1 | 2112 MiB | 5384 MiB | Not recorded |

- Each line is one run. The two runs with 6 jobs show a difference of 5 % in
  time and 3 % in memory.
- One build needs about half of the machine. Two peaks at one time are 8.1 to
  9.1 GiB. This is above or at the limit before the agents are counted.
- 4 jobs are as fast as 6 and use the same memory. Fewer jobs decrease the
  peak much only at 2 jobs: 1.6 GiB less, for about 75 % more time. The
  largest single process needs 1.5 to 1.7 GiB with each number of jobs.
- The unit tests of `beadmux-core` need little: 49 MiB and 4.3 s with 6
  threads, 33 MiB and 8.1 s with 2 threads. Here the compiler is the memory
  problem, and not the tests. Another project can be different.

Real agents built at the same time as some runs. These runs are not a
comparison of the job counts, but they show the problem:

| Situation | Result |
| --- | --- |
| Rebuild with 6 jobs beside another build | Load 21. Headroom 2213 MiB. 0.71 cores for this build in place of 3.72. The sampler stopped it after 95 s without a result. The same build alone took 45 s. |
| Rebuild with 2 jobs beside other builds | Load 20. Headroom 2241 MiB. Stopped after 44 s. |
| 50 s of the builds of others, no build of this work | Load to 39. Headroom from 7097 to 3364 MiB. No OOM kill. |

The lost time in the first line has two possible causes, the CPU and the
memory. This work did not separate them.

### Wait time and throughput (model)

`model.py` uses the memory trace of the measured rebuild with 6 jobs. Each of
4 agents works for 1 to 4 minutes, then builds, 5 times. 40 random orders, and
1.5 GiB for all other processes. **This is a model.** It has no slowdown from
memory pressure, so it is too good for 2 or more slots.

| Slots | Total time | Mean wait | Longest wait | Highest memory | Time above 8 GiB |
| --- | --- | --- | --- | --- | --- |
| 1 | 1191 s | 20 s | 118 s | 5662 MiB | 0 s |
| 2 | 1126 s | 3 s | 54 s | 9620 MiB | 22 s |
| 3 | 1130 s | 0 s | 56 s | 12862 MiB | 61 s |
| 4 (no slot limit) | 1133 s | 0 s | 0 s | 15205 MiB | 68 s |

The other option is 2 slots with 2 jobs each. With the trace of the rebuild
with 2 jobs, the model gives 1320 s, a mean wait of 7 s, a longest wait of 77 s
and a highest memory of 6738 MiB. It fits below 8 GiB, but it is slower than
one slot with 4 to 6 jobs, and has less space for the agents.

One slot costs about 5 % of the time. A build already uses 3.3 to 3.7 of the 6 cores,
so builds at the same time gain little. More than one slot does not help on 6
cores, also with a limit of 16 GiB.

## Comparison of the approaches

| Approach | Peak memory | Wait or throughput | What it cannot do |
| --- | --- | --- | --- |
| Only a maximum number of workers | 15.2 GiB for 4 builds (model) | No wait | `delegate.max_workers` is for one run. It does not see builds, other projects or manual starts. |
| Admission by memory at the start | Same as above | No wait after the start | An agent starts small (100 to 200 MB, from the operator) and builds later. |
| Admission and one heavy slot | 5.7 GiB (model) | Mean 20 s, longest 118 s (model) | A direct command bypasses it. |
| Fewer jobs in one command | 4.2 GiB with 4 or 6 jobs, 2.6 GiB with 2 | 46 s with 4 jobs, 82 s with 2 | Does not stop two builds at one time. |
| Memory limit of the OS on the worker tree | Not tested | Not tested | Needs a delegated cgroup. |

## Tests of the pool

`scenarios.py` runs 12 cases with `pool.py`. The commands only sleep, and a
file gives the headroom, so there is no memory pressure. The two tests with
sandboxes were manual. All cases passed in
each of the last 3 runs.

| Question | Result |
| --- | --- |
| Do projects share the slot? | 8 jobs from 4 directories: 1 at a time. Without the pool: 8 at a time. |
| Do sandboxes share the slot? | Yes. Two Claude Code sandboxes with different PID namespaces: the second waited 22 s and ran after the first. |
| Does the sandbox need write access? | No. `flock` also works on a file that the sandbox can only read, and the other sandbox sees the lock. |
| 8 starts race for the space of 2 | 2 claims. 6 held, without a claim. |
| The owner gets SIGKILL, its command continues | The slot stays in use, because the build still uses memory. It is free 0.03 s after the command ends. |
| The sandbox ends with a job in it | The slot was free for the next sandbox. |
| A start gets SIGKILL | The next start gets its capacity at once. |
| SIGTERM (cancel) | The process group ends, and the slot is free. |
| A daemon leaves the process group | It keeps the slot until it ends. This can strand the slot outside a sandbox. |
| A queued job wakes with little memory | It does not run. It ran 0.04 s after the memory came back. |
| The pressure stays | Exit code 75. The command did not run. |
| Light work during a build | It continues without a wait. |
| An agent started, and its reservation ended | Only the headroom counts it. No double count. |
| A pool command in a pool command | It uses the slot of the outer command. |

A crashed owner does not strand capacity. A PID in a record is not a
replacement for the lock: each sandboxed command has its own PID namespace, so
another process cannot test the PID.

## Recommended design

### The heavy slot

- File: `<data directory>/pool/heavy-0`, for all projects. `bdm` on the host
  makes it. The sandbox gets the directory as a **read** path. Then an agent
  can lock the file, but cannot delete or replace it. An agent can still hold
  the lock for a long time.
- The command and its children inherit the lock. At the end, stop the process
  group.
- Set `CARGO_BUILD_JOBS` and `RUST_TEST_THREADS` when the environment does not
  have them. They are independent: the first does not limit the tests.
- Set `oom_score_adj` to 500 for the command. It needs no privilege. The
  kernel then prefers the build and not the agent as the OOM victim.
- `bdm run-checks` takes the slot for each check. The time limit of a check
  must start after the wait.
- The prompt of the agent names the command and exit code 75. Claude Code stops
  a foreground command after 2 minutes by default (10 minutes at most), and the
  wait counts. So the wait must be short, and a build gets a longer timeout.

### Admission of a start

The free memory is the smallest value of `MemAvailable` and, for each cgroup
level with a limit, `memory.max - memory.current + active_file +
inactive_file`. Do not count `tmpfs` as free. One function under one lock for
the machine reads this value, subtracts the open reservations and adds its own.
The reservation ends when the agent runs. Then only the free memory counts it.

The check must come **before the claim**. `Runtime::start` is too late for
the first four of these paths:

| Start path | Order now | Place of the check |
| --- | --- | --- |
| `bdm start <bead>`, `--next` (`cli/agent.rs`) | Claim, then start | Before `brief::prepare` |
| TUI, one or more beads (`tui/exec.rs`, `start_on_bead`) | Claim, then start. Several beads start at the same time | Before `brief::prepare`, for each bead |
| `bdm delegate dispatch` (`delegate/dispatch.rs`, `start_one`) | Entry with an attempt, then the claim, then launch | Before the entry with the phase `claiming`, with a new `HoldReason`. `fail_start` is wrong for a hold: it counts an attempt |
| Queue (bdd-v7am.2) | Does not exist | Before the claim |
| Review, validation, project and helper session, coordinator (also a new one after a crash) | No claim | At the start of `Runtime::start` |
| Resume, unlock (`Runtime::resume`) | No claim. The agent process starts again | At the start of `Runtime::resume` |
| `bdm delegate retry`, `bdm send` | Prompt to a live agent | None. The heavy slot is sufficient |
| Terminal session | No agent | None. The operator uses it |

### Recovery

`flock` needs no recovery step. A held start keeps no claim, no attempt and no
slot. The queue and the TUI try again later. A held heavy command gives exit
code 75, and the agent tries again. All this works without bdm-bridge and
without a TUI, because each command does its own check.

The order of the waiting commands is not guaranteed. The prototype polls, so a
new command can go first. With 6 blocked waiters, `flock` gave the lock in the
order of arrival in one test. A queue with tickets is not necessary for 3 to 4
agents.

### Values for this machine

| Value | Recommended | Reason |
| --- | --- | --- |
| Heavy slots | 1 | Two peaks are above the limit |
| Cargo jobs in the slot | 4 | As fast as 6, and leaves more CPU for the agents |
| Test threads | 4 | Between the measured 2 and 6. The memory is small with both |
| Need of a heavy command | 4.5 GiB | Peak 4.1 to 4.6 GiB with 3 to 6 jobs |
| Reserve | 1 GiB | A hypothesis. With 2 GiB, a build needs 6.5 GiB free, and 3 to 4 agents make that rare |
| Need of an agent start | 0.5 GiB | A hypothesis, above the 100 to 200 MB of an idle agent |
| Agents | 3, at most 4 | The operator |
| Longest wait in the slot command | 90 s | Below the 2 minutes of Claude Code |

These are values of this machine and this repository. Make them settings of
the global configuration. When the limit becomes 16 GiB, keep one slot: the CPU
is then the limit, and other OrbStack machines use the same 16 GiB.

### Answers for bdd-v7am

- Keep one queue for each project. Share only the lock, the reservations and
  the number of agents for the whole machine. Otherwise two projects each start
  3 agents.
- An idle session uses memory but no CPU. The free memory counts it already.
  The queue decides if it uses a place in the number of agents.

## Enforcement

| Mechanism | Tested | Effect |
| --- | --- | --- |
| Heavy slot, admission | Yes | Cooperative. 8 direct commands ran at the same time |
| Hook that finds `cargo` in a command | No | Can remind the agent. A script or an alias bypasses it |
| `RLIMIT_DATA` | Yes | For one process, not for the tree: 3 children with 60 MiB each ran below a limit of 100 MiB. It fails a large linker and does not limit the sum |
| `oom_score_adj` | Written, no OOM caused | Selects the victim. Does not prevent the OOM |
| cgroup from a sandboxed command | Yes | Not possible: the file system is read-only |
| `systemd-run --user --scope -p MemoryHigh=... -p MemoryMax=...` around the agent | No | It would limit the whole tree. The sandbox cannot reach the user bus, so the operator must try it outside |

For a trial of the last line, no code is necessary: `agent.wrapper` sets a
command before each bead agent (docs/sandbox.md). Project sessions do not use
the wrapper. First check that the user bus works and that the memory
controller is delegated.

## Not tested

- A Codex sandbox. Its rules for `flock` and for the read path are not checked.
- The memory limit of the OS around an agent, and an OOM with
  `oom_score_adj`.
- The test programs of the other crates, and tests with much memory.
- Two cargo builds of this work at the same time. The sum of two peaks is a
  calculation. The operator asked for one cargo command at a time.
- The cause of the two old OOM kills.
- The effect of other OrbStack machines. `MemAvailable` includes their use,
  but two machines do not share the lock. A policy for the whole VM needs a
  part on the Mac.
- macOS as the host of `bdm`: it has no cgroup and no `/proc`.
- Builds other than this Rust workspace.
- If agents use the command reliably. The slot has no value without this.
- The start paths come from the code. No agent started for this work.

## Repeat the measurements

```sh
cd docs/research/machine-pool
python3 pool.py status       # the free memory now
python3 scenarios.py         # 12 cases, about 4 s, only sleeps
python3 watch.py 50          # samples the guest, read-only
python3 model.py trace-ws-j6.json 167 4
cd - && sh docs/research/machine-pool/builds.sh j4:4   # one real build
```

`builds.sh` deletes the build results of the workspace crates in the target
directory of the current worktree. It waits at most 5 minutes for a quiet guest, and it stops
its build when the headroom is below 2300 MiB.

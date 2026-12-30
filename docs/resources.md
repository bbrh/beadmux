# The resources of the machine

`bdm resources` shows one sample of the machine: memory, swap, CPU, disk and
past OOM kills. `bdm resources --json` gives the same sample to a program. The
command only reads. It needs no beads workspace, no tmux and no special rights,
and it works when `bdm-bridge` is closed.

The disk values are of the file system of the current directory. Use
`bdm -C <dir> resources` for another directory.

The exit code is 0 also when values are unavailable. It is 1 when `bdm` cannot
find the current directory.

## The scopes

Each value belongs to one scope:

| Text | JSON | Meaning |
| --- | --- | --- |
| `cgroup <path>` | `{"kind": "cgroup", "path": "/"}` | All processes in this cgroup and in the cgroups below it, also those of other projects. `/` is the top of the visible cgroups. In an OrbStack machine, `/` is the machine. |
| `system` | `{"kind": "system"}` | All processes of the kernel. When `system_is_shared` is true, these include other machines or containers. |
| `this process` | `{"kind": "process"}` | `bdm` and the programs that the same shell starts. |

## The JSON form

- `version` is `1`. A new field does not change it, so ignore a field that you
  do not know. When `bdm` removes a field or changes its meaning, the version
  increases.
- A field with `_bytes` is a number of bytes, `_percent` is 0 to 100, and
  `avg_1m` is an average of 1 minute. The text shows the same bytes in MiB or
  GiB (1 GiB = 1024 MiB), rounded down.
- `null` means that the value is not known. It never means zero or no limit.
  `unavailable` has the path of the field and the reason. The text shows
  `unavailable` and the same reasons. The levels are an exception: see below.

| Field | Meaning |
| --- | --- |
| `sampled_at` | The time of the sample, UTC, for example `2026-12-30T10:20:30Z`. The text shows the same time. |
| `os` | `linux` or `macos`. |
| `system_is_shared` | `true`: values of the scope `system` include other machines or containers. `false`: `bdm` sees no sign of that. |
| `memory.scope` | The level with the smallest headroom. The next four fields belong to it. |
| `memory.limit_bytes` | The limit of this level. For `system`, the memory of the kernel. |
| `memory.used_bytes` | The memory in use, with the file cache. |
| `memory.reclaimable_bytes` | The part of `used_bytes` that the kernel can free without swap. The files of a `tmpfs` are not in it. |
| `memory.headroom_bytes` | An estimate: `limit - used + reclaimable`. |
| `memory.effective_limit` | `bytes` and `scope` of the smallest limit. Another level can have less headroom, because other processes use its memory. |
| `memory.pressure` | See [The pressure](#the-pressure). |
| `memory.levels[]` | The cgroup of `bdm` first, then each ancestor. |
| `swap` | `limit_bytes`, `used_bytes` and `free_bytes` of the level with the smallest free swap, and its `scope`. The headroom of the memory does not include swap. |
| `cpu.allowance` | `cpus`: the most CPUs that `bdm` can use, from a CPU quota or from its permitted CPUs. It can be a fraction. |
| `cpu.load` | The load averages `avg_1m`, `avg_5m` and `avg_15m`. The scope is always `system`, so with a shared kernel do not compare them with `cpu.allowance`. |
| `cpu.pressure` | See [The pressure](#the-pressure). |
| `disk` | `path`, `total_bytes` and `available_bytes` of the file system. |
| `disk.quota_bytes` | For now, always `null`: `bdm` cannot read a disk quota of the machine. |
| `past.scope` | The level of the past events. |
| `past.peak_memory_bytes` | The largest use of the memory, with the file cache. |
| `past.oom_kills` | The number of processes that the kernel stopped because the memory was full. |
| `past.counters_id` | An opaque text. See [The past events](#the-past-events). |
| `unavailable[]` | `metric` and `reason` of each unknown value. The metric `memory.levels` tells that a limit can be missing from the levels. |

Each level has these fields:

| Field | Meaning |
| --- | --- |
| `cgroup` | The path of the level. |
| `limit` | `set`, `unlimited` or `unavailable`. |
| `limit_bytes` | The limit, when `limit` is `set`. |
| `high_bytes` | `memory.high`: above this use, the kernel slows the processes down. `null`: no such limit or not known. The headroom does not include it. |
| `used_bytes`, `reclaimable_bytes`, `headroom_bytes`, `peak_bytes`, `oom_kills` | As above, for this level. `null`: the kernel does not give the value. A level without a limit has no headroom of its own. |

A level includes all levels below it. Do not add the values of two levels.

## The pressure

The pressure is the part of the time in which at least one process waited for
memory or for a CPU: `some_avg10_percent` in the last 10 seconds and
`some_avg60_percent` in the last 60 seconds. When the cgroup has no pressure
file, `bdm` gives the pressure of the scope `system`. A kernel without PSI gives
none, for example in an OrbStack machine. An unavailable pressure does not mean
that there is no pressure: look at the headroom.

## The past events

The events are the history of the scope. They say nothing about the memory now,
and `bdm` does not know which process the kernel stopped. When the scope is a
cgroup, the peak and the OOM kills start at zero with each new cgroup, for
example after a restart of the machine.

To find new OOM kills, compare two samples with the same `past.scope` and the
same `past.counters_id`. When one of them is different, the counters started
again.

## Limits

- The headroom is an estimate. The kernel cannot always free the complete file
  cache at once, and other processes can use the memory after the sample.
- The values of one sample come from several files, so they can differ by a
  short time.
- `bdm` sees only the cgroups in its namespace. It cannot see a smaller limit
  above them. The memory that the kernel has available also limits the headroom.
- `bdm` reads the memory limits of cgroup version 2 only. With version 1, it
  uses the values of the system and gives the metric `memory.levels` as
  unavailable.
- The free disk space can be larger than the space that a disk limit of the
  machine permits.
- On macOS, only the CPU allowance and the disk are available.
- The command shows no process names, no command lines and no environment. The
  output has the path of the directory and the names of the cgroups.

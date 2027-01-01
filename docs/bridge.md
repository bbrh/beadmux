# bdm-bridge

`bdm-bridge` shows the projects in your VMs on one screen, and the number of
agents that wait in each project and the beads that are ready. It also shows the memory, CPU, swap and disk
of each machine. The key `%` shows the usage limits of Claude Code and Codex, one time
for each account. Select a project to open the `bdm` in its VM. When you quit
that `bdm`, you are back at the list of projects.

> The automated tests use substitutes for `orb` and `ssh`. No check with a
> real OrbStack machine or a real SSH host is recorded. See
> [Validation](#validation).

## The host and the guest

The host is the computer with your terminal, for example a Mac. A guest is
a VM with a project.

| Side | Content |
| --- | --- |
| Host | `bdm-bridge`, its configuration file, and `orb` or `ssh`. |
| Guest | The clone, `bdm`, `bd` and its database, git, `gh`, tmux, the hooks, the worktrees, the logins of the project, the builds and all agents, also the project agents. |

The host needs no clone of a project, no `bd`, no `bdm` and no agent CLI.
`bdm-bridge` never runs a project command on the host, also not after a
failed connection. The agents run in the tmux server of the guest, so they
continue to run when you close `bdm`, the connection or `bdm-bridge`.

`bdm-bridge` does not make machines, copy data or make backups. For an
OrbStack machine, [`bdm-machine`](../scripts/machine/README.md) does this
work.

## Install

You need on the host:

- macOS or Linux.
- Rust 1.90 or later and a C linker, to build the program. On macOS, the
  Command Line Tools of Xcode have the linker (`xcode-select --install`).
- For OrbStack targets: OrbStack, with `orb` on the `PATH`. The command
  `orb list --format json` must work. The first version with it is not known
  here.
- For SSH targets: OpenSSH 8.7 or later (`ssh -V`).

```sh
cargo install --git https://github.com/bbrh/beadmux --locked beadmux-bridge
bdm-bridge --version
```

Cargo downloads the source into its own directory. You do not need a clone.
The package `beadmux-bridge` installs only the program `bdm-bridge`. Run the
same command to update it.

You need in each guest:

- `bdm` and its [requirements](../README.md#install). Run `bdm doctor` in the
  project directory of the guest.
- The project directory with its beads workspace.
- `bdm` on the `PATH` of the login shell of the user. `bdm-bridge` also looks
  in `~/.local/bin` and `~/.cargo/bin`.

`bdm-bridge` starts `bdm` from a login shell that is not interactive. Thus
`~/.zprofile`, `~/.zshenv` and `~/.profile` apply, but `~/.zshrc` does not.
Put variables for `bdm` and the agents in one of the first three files.

## Configuration

Write one table for each project in `config.toml`:

| Host | File |
| --- | --- |
| macOS | `~/Library/Application Support/bdm-bridge/config.toml` |
| Linux | `~/.config/bdm-bridge/config.toml`, or `bdm-bridge/config.toml` in `XDG_CONFIG_HOME` |

`BDM_BRIDGE_CONFIG=<file>` selects a different file, and `--config <file>`
wins over the variable. `bdm-bridge` reads the file only at its start.

```toml
[targets.beadmux]
transport = "orb"               # an OrbStack machine
machine = "bdd"                 # its name in `orb list`
directory = "~/src/beadmux"     # the project in the machine

[targets.api]
transport = "ssh"               # OpenSSH
machine = "devbox"              # a Host alias of ~/.ssh/config
directory = "/srv/projects/api"

[targets.docs]                  # a second project on the same VM
transport = "ssh"
machine = "devbox"
directory = "/srv/projects/docs"
```

The three values of a target are necessary, and no other key is permitted. Each target
has its own row, also when two targets have the same machine. The targets of
one machine are together below a line for the machine. The machines are in the
order of their first target name, and the targets of a machine are in the order
of their names.

`directory` starts with `/` or `~/`. The guest expands `~/`, not the host.
Other shell syntax, for example `$HOME`, is literal text.

### The accounts of the providers

Machines can use the same subscription of Claude Code or Codex. Then they also use
the same limits. No guest tells this, so write it in the same file:

```toml
[accounts.claude.personal]      # the provider and your name for the account
targets = ["beadmux", "api"]

[accounts.codex.team]
targets = ["api"]
```

- The provider is `claude` or `codex`. The name is only for the screen. Do not use an
  email address or an id: the bridge does not need one and does not compare the name
  with the login.
- A login belongs to a machine. Thus a target stands for its machine, and all other
  targets of that machine get the same account. One target for each machine is
  sufficient.
- A machine cannot be in two accounts of one provider, and each target must exist.
  `bdm-bridge` stops at its start with a message for these errors.
- The tables are optional. A machine without an account shows alone, because nobody
  knows whether it shares its limits. `bdm-bridge` never makes a group from equal
  values.
- After a change of a login in a guest, correct the file and start `bdm-bridge`
  again.

### A machine of bdm-machine

`bdm-machine` clones each project to `~/src/<repository>` and records the
names in `~/.config/bdm-machine/<machine>.conf`. `bdm-machine list` shows
them. An older version recorded one path that is relative to the home
directory. For the machine `bdd`:

| In `bdd.conf` | In the target |
| --- | --- |
| `projects=beadmux` | `machine = "bdd"` and `directory = "~/src/beadmux"` |
| `project=src/beadmux` (older version) | `machine = "bdd"` and `directory = "~/src/beadmux"` |

`bdm-bridge` does not read the files of `bdm-machine`. Write each target by
hand.

### An SSH alias

`machine` is a host name or an alias. `user@host`, a port and an option are
not permitted. Put them in `~/.ssh/config`:

```
Host devbox
    HostName devbox.example.com
    User me
    Port 2222
    IdentityFile ~/.ssh/devbox
```

## The login of the connection

- **OrbStack**: `orb` uses your OrbStack. There is no login.
- **SSH**: a status check never asks a question. The key must work without
  one: load it into the ssh agent, or use a key without a passphrase. For a
  new host, run `ssh <machine>` one time in a terminal and examine the host
  key. `Enter` and `t` can ask, because they own the terminal.

This test must print `ok` and ask nothing:

```sh
ssh -o BatchMode=yes devbox echo ok
```

For ssh, `bdm-bridge` turns off the forwarding of the ssh agent, of X11, of
ports and of GSSAPI credentials, also when `~/.ssh/config` turns it on. It
also ignores `RemoteCommand` and `LocalCommand`. An existing shared connection
(`ControlPath`) is used, but `bdm-bridge` does not start one.

`orb` and `ssh` get only these variables of the host: `HOME`, `PATH`, `USER`,
`LOGNAME`, `SHELL`, `TMPDIR`, `TERM`, `COLORTERM`, `LANG` and `LC_*`. `ssh`
also gets `SSH_AUTH_SOCK`, for the login only. Thus a token in your shell does
not go to the guest. But a `ProxyCommand` that needs a different variable,
for example `AWS_PROFILE`, fails. Set the variable in the `ProxyCommand`
itself.

## Keys

Start `bdm-bridge` in any directory.

| Key | Action |
| --- | --- |
| `↑` `↓` or `k` `j` | Select a target |
| `Enter` | Open the `bdm` of the target |
| `t` | Open a login shell in the directory of the target |
| `r` | Check all targets now |
| `n` | Select the next target with an agent or a run that needs you |
| `%` | Show [the usage limits](#the-usage-limits). There, `%` or `q` goes back, and `↑` `↓` move the text |
| `q` or `Ctrl-c` | Quit. The agents continue to run |

While `bdm` or the shell is open, all keys go to it. Quit `bdm` with `q`, or
leave the shell with `exit`, to return to the same row. Answer the dialogs of
the agents in the `bdm` of the guest.

If the open fails, the messages of `orb` or `ssh` stay on the screen. Press
`Enter` to return to the overview. This extra `Enter` is always necessary
after a failure, so that you can read the messages.

## States

`bdm-bridge` checks each target 15 seconds after its last check, and after
each return from a guest. A check runs `bdm ls --json`,
`bdm beads --json` and `bdm run summary --json` in the guest, in one connection.
The three commands together have
a limit of 10 seconds and of 1 MiB of output. A slow target does not delay the other targets.

| Column | Content |
| --- | --- |
| `ROOT` | The project sessions: the agents in the project root, without a bead. An idle project session is usual. |
| `WORKERS` | All other agents: the bead agents and the review agents. An idle bead agent has finished its work. |
| `BEADS` | See [the beads](#the-beads). |
| `DISK FREE` | See [the machines](#the-machines). |
| `DIRECTORY` | The directory of the target. |

`ROOT` and `WORKERS` show the number of agents in each state, for example
`◆2 ■8 □3`. A state without agents does not show, and a column without agents
is empty. The states have this order:

| Glyph | State | Meaning |
| --- | --- | --- |
| `◆` | waiting | The agent waits for you. |
| `■` | running | The agent works. |
| `◧` | starting | The agent starts. |
| `□` | idle | The agent is idle. |
| `?` | unknown | `bdm` does not know the state of the agent, or the state is new for this `bdm-bridge`. |

The mark at the left of a target is the first glyph of all its agents. It is also `◆`
when [a run](#the-runs) needs you. A text
can replace the counts:

| Mark | Text | Meaning |
| --- | --- | --- |
| none | `no agents` | The check was good, and no agent is live. |
| `·` | `not checked yet` | The first check has no result. |
| as before | `slow` | No good check for 30 seconds: one check is missed or late. The counts stay, before `slow`. |
| `✕` | `unresponsive` | No good check for 60 seconds: two checks or more are missed. The title shows the number of such targets. |
| `✕` | `stopped` | The OrbStack machine or OrbStack is stopped. |
| `✕` | `command failed` | The connection is good, but the directory or `bdm` is absent, or `bdm` failed. |
| `✕` | `bad reply`, `reply too large` | The output is not the JSON of `bdm ls --json`, or it is larger than 1 MiB. |

The last three rows have a definite reason, so they show at once. The title
counts them as `failed`. A check without a reply in 10 seconds and a check
without a connection do not change the row before 30 seconds, because the next
check can be good. The lines below the list show their reason at once.

`last:` marks counts that are not from a current check. They have no colors, and
they are the sum of `ROOT` and `WORKERS`. After the return from a guest, all
counts have this mark until the next good check, and the 30 and 60 seconds start
again. For a target without a good check, they start with `bdm-bridge`.

The lines below the list give all values of the selected target: the project
sessions, the bead agents and the review agents in words, the time of day of the
last good check, and the full reason of a failure. There is no age and no mark
for a check that runs, so the screen of steady targets does not move. Only this
time of day changes, with each good check.

A narrow screen drops `DIRECTORY` first, then `DISK FREE`, then `BEADS`, then
`ROOT`. The mark
and the title still include the project sessions.

## The beads

`BEADS` shows how much work the project has, for example `○12 ◐17 ⊘7`. The glyphs
and the rules are those of the beads in the tree of `bdm`. There, a row with a live
agent shows the marker of the agent, but the bead still counts here:

| Glyph | Count | Meaning |
| --- | --- | --- |
| `○` | ready | The bead is open, and nothing blocks it. |
| `◐` | in progress | The bead is in progress, and nothing blocks it. |
| `⊘` | blocked | The bead is not closed, and it waits for a different bead or has the status `blocked`. A bead in progress can also be here. |

A count of zero does not show. The lines below the list show all six counts as
words, also `open` (the ready beads and the open beads that are blocked),
`deferred` and `closed`. [The guide](guide.md#the-number-of-beads) has the exact
rules and the differences from `bd stats` and `bd ready`.

| Text | Meaning |
| --- | --- |
| `none open` | The counts are good. No bead is ready, in progress or blocked. |
| `last: ○12 ◐17 ⊘7` | The counts are not from a current check. They have no colors. The times are those of the agents. |
| empty | There are no counts. This never means zero beads. |

The counts never change the row of the agents. When `bdm beads` fails, the agents
show as before, and the lines below the list tell `bead counts not available` with
the reason. For a `bdm` that is too old for the command, the reason is
`update bdm in the guest`. When only the counts reach the time limit, the old counts
stay, and after 60 seconds without new counts they get `last:`.

## The runs

A run is one execution of work: an agent, an entry of the queue, a workflow or a
coordinated run. [The guide](guide.md#runs) explains the groups and the states. For the
selected target, the lines below the list show the number of runs in each group and the
first three runs. Those that need you are first:

```
runs: 2 need you, 1 running, 1 queued · in 24 h: 2 completed, 1 failed
  app-3 needs a decision · Local implementation · 3/4 Verify completeness · attempt 2 · Page or API? · ⏎, then W · voyage-0123456789ab
  app-1 dialog in the session · Implement · the session bdm-app-1 shows a dialog · ⏎, then i · agent-8fb3d09307d62fce
```

A line has the bead, the state, the work, the reason and, when the run needs you, where to
continue and its id. `+1` after the bead tells that the run has one more bead. A project
without a run has no such lines. On a small screen, the runs can use the space of the
machine.

The title shows `3 need you`: the sum of all targets. A run counts one time, also when its
agent waits in a dialog. A waiting agent without a run counts too. A paused run and an idle
agent do not count.

To continue, press `n` to select the target and `Enter` to open its `bdm`. There, press the
key of the line. `i` shows all that waits for you: the questions, the dialogs, the approvals
and the coordinated runs that need you. `W` shows the workflows, in the list of all runs. `Tab`
there changes between one bead and the project. In the shell (`t`), `bdm run status <id>` shows
all of a run. The overview only reads: it cannot continue, change or publish anything, and
the host needs no checkout and no credentials of a service.

| Text | Meaning |
| --- | --- |
| `runs at 14:32:05, perhaps old: …` | The values are not from a current check. They do not count in the title. |
| `runs, only voyages (update bdm in the guest to see all): …` | The `bdm` of the guest has no command `bdm run`. The line has only its runs of workflows, which an older `bdm` calls voyages. Other runs can exist. |
| `runs not available: update bdm in the guest` | The `bdm` of the guest also has no command `bdm course summary`. The agents and the beads are correct. |
| `runs not available: …` | Press `t` and run `bdm run summary` in the guest. |
| `… not readable` | `bdm` in the guest cannot read a record, for example one of a newer `bdm`. `bdm run list` there tells the reason. |

`bdm-bridge` does not ask an older guest again for a command that it does not know. After an
update of `bdm` in the guest, press `r`. The return from a guest does the same.

The bridge replaces each character of a run that is not ASCII with `?`.

## The machines

The line above the targets of a machine shows its resources:

```
! orb bdd · 1 new OOM · LOW 400 MiB headroom · RAM 7.8/8.0 GiB · load 3.2 (shared) · swap 1.4/4.0 GiB
```

A narrow screen drops the last values. The lines below the list show all values
of the machine of the selected target, with their scopes, when they have
sufficient space.

A machine is one pair of `transport` and `machine`. `bdm-bridge` asks each
machine one time, and not one time for each target. The query runs
`bdm resources --json -C <directory>` for each different directory of the
targets in one connection. [resources.md](resources.md) explains the values.

| Value | Meaning and scope |
| --- | --- |
| `headroom` | An estimate of the memory that the machine can still use. It is of the level with the smallest headroom: the machine, a cgroup in it, or the kernel. |
| `LOW` | The headroom is below 1.5 GiB or below 10% of the limit. 1.5 GiB is the free memory that the queue of `bdm` needs by default to start an agent. |
| `RAM` | The memory in use, with the file cache, and the limit of the same level. Thus `RAM` can be near the limit while the headroom is large. The details also show the smallest limit when it is at a different level. |
| `load` | The average of 1 minute and the permitted CPUs. `(shared)`: the load includes other machines on the same kernel, for example of OrbStack. Then do not compare it with the permitted CPUs. |
| `swap` | The swap in use and its limit. It is not a part of the headroom. |
| `DISK FREE` | The free space on the file system of the directory of this target. It is in the row of the target, because two directories can have different file systems. A disk limit of the machine can be smaller. |

`bdm-bridge` shows no sum. OrbStack machines share the memory and the CPUs of
the host, so the sum of their limits is not the capacity of the host.

**OOM kills.** `1 new OOM` tells that the kernel stopped one process, because
the memory was full, between two samples of this `bdm-bridge`. The kills before
the first sample are only in the details, as the count since the start of the
counters. The mark stays for 30 minutes after the last new kill. After that,
only the details show it. While a guest is open there are no samples, but the
first sample after it finds the new kills. When the machine starts again, its
counters start again: the first sample is then a new base, and its kills are not
new. `bdm-bridge` keeps nothing after its end.

**Refresh.** A machine has the same times and limits as a target: a check 15
seconds after the last one, after each return from a guest and with `r`, and at
most 10 seconds for a check. At most 8 machines are checked at the same time.
These checks do not use the places of the targets, so a machine that hangs does
not delay the agents.

**Without a current sample:**

| Mark | Text | Meaning |
| --- | --- | --- |
| `!` | | The memory is low, or there are new OOM kills. The title shows the number of such machines. |
| `·` | `not checked yet` | The first check has no result. |
| `✕` | `stopped` | The machine is stopped. A check does not start it. |
| `✕` | `resources not available` | The `bdm` of the machine is too old for `bdm resources`. |
| | `slow`, `unresponsive`, `command failed`, … | As for a target, with the same times. |
| none | `memory not available` | The guest gives no memory values, for example on macOS. |

`last:` marks the values of an old sample, and they have no colors. `DISK FREE`
is empty without a current sample. The details show the time of day of the last
sample and of the last new OOM kill.

## The usage limits

The key `%` shows how much of the limits of Claude Code and Codex is used, how much
is left, when each window resets, and how many agent sessions work on each machine:

```
Claude Code
  account personal: orb bdd, ssh devbox
    5-hour window: 42.5% used, 57.5% left, resets Dec 31 16:40
    7-day window: STALE, seen Dec 31 11:02, 63% used, 37% left, resets Jan 3 09:12
```

**The source.** `bdm-bridge` runs `bdm capacity --json` one time for each machine, also
with two projects or more. [capacity.md](capacity.md) explains the values. The logins and
the agent programs stay in the guests: the host has no login, starts no agent program,
and gets only percentages, times, names of limits, codes and counts.

| Screen | Read of the stored limits | Question to Codex |
| --- | --- | --- |
| The list | Every 5 minutes, after a return from a guest and with `r` | Never |
| The limits (`%`) | At once, then every minute, and with `r` | One machine of each account, at most every minute |

- **Claude Code.** Nothing asks it. Its sessions in `bdm` store new values while they
  work. Without such a session, the values get `STALE`.
- **Codex.** While the limits show, `bdm` in one machine of each account asks Codex. This
  starts `codex app-server` in the guest for some seconds and uses the login there. It
  sends no prompt. The machines of an account take turns, and one with a login that works
  is first. A machine that is stopped or does not answer gets no question. The stored
  values stay on the screen, and `asking Codex for new values…` shows when they are not
  current. A question has a limit of 50 seconds and delays no other check.
- A machine without an account in the configuration counts as an account. Thus
  `[accounts.codex]` also prevents needless questions.

**One value for one account.** For each window, `bdm-bridge` shows the latest value
with a known time, from one machine of the account. It never makes a sum or an average.
Different accounts of one provider stay apart. A machine that is stopped now can still
have the latest value from an earlier check. `bdm-bridge` compares ages and not
clock times, so a wrong clock in a guest does not change the selection.

| Text | Meaning |
| --- | --- |
| no word before the numbers | The value is at most 15 minutes old. |
| `STALE, seen …` | The value is older. The use can be higher now. |
| `AGE NOT KNOWN` | The value has no time. It shows only when no machine of the account has a value with a time. |
| `RESET …` | The window reset after the latest value. The use since then is not known. |
| `MISSING` | The provider did not give this window. |
| `LIMIT REACHED` | Nothing is left. The title of the list shows the number of such accounts as `at limit`. A statement of the provider that is older than 15 minutes is not in this number. |
| `SAMPLES DIFFER` | Two machines of the account have values that do not agree: the reset times differ by more than 5 minutes, or an older value shows more use. Compare the logins in the guests with `[accounts]`. A provider that resets a limit early is also a cause. The line above still has the latest value. |
| `account not known` | The machine is in no account of the configuration. |
| `no values: …`, `no new values: …` | The reason of one machine, for example `update bdm in the guest`, `the machine is stopped` or `the agent is not logged in`. The other machines and the list of the projects do not change. |

A value also gets `STALE` or `RESET` without a new check. The times are in the time zone
of the host.

**The agent sessions** are the count of `bdm slots` for all projects of the machine.
Project sessions do not count. There is no sum over machines, because the same VM can be
in the configuration two times. The count needs a beads workspace: `bdm-bridge` uses the
first directory of the targets that exists.

## Troubleshooting

| Message | Action |
| --- | --- |
| `no configuration file …` | Make the file at the path in the message. |
| `the overview needs a terminal …` | Start `bdm-bridge` without a pipe or a redirection. |
| `the program orb is not on this host`, or `ssh` | Install OrbStack or OpenSSH, and examine the `PATH`. |
| `the machine is stopped` | Run `orb start <machine>`. `Enter` or `t` can also start it. |
| `OrbStack has no machine …` | Compare `machine` with `orb list`. |
| `the reply of orb list --format json has a new format` | Update OrbStack. If the message stays, this `bdm-bridge` does not know the format. |
| `the host key is not accepted` | Run `ssh <machine>` in a terminal and examine the key. |
| `the login was rejected` | Load the key into the ssh agent. Then use the test in [the login](#the-login-of-the-connection). |
| `ssh cannot find the host …` | Examine the alias in `~/.ssh/config`. |
| `ssh could not connect or lost the connection` | Run `ssh <machine>` in a terminal to see the message of ssh. An OpenSSH older than 8.7 also gives this text. |
| `cannot go to the directory …` | Examine `directory`. It must exist in the guest. |
| `no bdm on the PATH of the machine …` | Install `bdm` in the guest, or add its directory to `~/.zshenv` or `~/.profile` there. |
| `the bdm of the machine has no command bdm resources` | Update `bdm` in the guest. |
| `bead counts not available: update bdm in the guest` | The `bdm` of the guest has no command `bdm beads`. Update it. The agents are correct. |
| `runs not available: …` | See [the runs](#the-runs). |
| `bead counts not available: …` | Press `t` and run `time bdm beads --json` in the guest. |
| `no values: update bdm in the guest` below `%` | The `bdm` of the guest has no command `bdm capacity`. Update it. All other values are correct. |
| `the machine … is in the … accounts … and …` | Two tables of `[accounts]` have targets of this machine. Remove one. |
| `bdm ls --json had exit code …` | Press `t` and run `bdm ls --json` in the guest to see its message. |
| `the reply is not the JSON …` | Update `bdm` in the guest. For SSH, a `~/.zshenv` or `~/.bashrc` that prints text is also a cause. |
| `no reply in the time limit` | Press `t` and run `time bdm ls --json` in the guest. |

## Limits

- `Enter` or `t` on a stopped OrbStack machine can start it. A check does not
  start it. But a machine that stops between `orb list` and `orb run` of one
  check starts again.
- `orb run` has no known option against the forwarding of the ssh agent. By
  [the documentation](https://docs.orbstack.dev/machines/isolated) of OrbStack,
  it is off by default in an isolated machine, with the setting
  `machine.<machine>.forward_ssh_agent`, and on in other machines.
  `bdm-machine` makes isolated machines.
- At most 8 checks run at the same time. If 8 targets hang, the others wait
  until a check is at its time limit. They can then be `slow` without a fault of
  their own.
- The same VM with two transports or two SSH aliases is two machines, with two
  queries. Put both in the same `[accounts]`.
- A question to Codex that started continues in the guest for at most some seconds after
  you open a target or quit.
- The dates of the resets use the clock of the guest.
- An SSH alias that connects to a different computer each time gives samples of
  different machines. New OOM kills are then not found.
- A directory on a file system that hangs, for example a lost network mount,
  stops the sample of its machine.
- Each check of a target runs `bdm ls --json`, which reads the git state of the
  worktrees and can call `gh` in the guest. This occurs each 15 seconds while
  the overview is open.
- Each check of a target also runs `bdm beads --json`, which loads all beads with
  `bd list`, and `bdm run summary --json`, which reads the records of all runs.
  The agents show only after these commands end. If it hangs, the agents
  show after the limit of 10 seconds.
- The 30 and 60 seconds do not include the time in which the host sleeps, for
  example on macOS. After a sleep, old counts can look current until the next
  check.
- The time of the last good check has no date.
- An older `bdm` without the fields `bead_id` and `review` in `bdm ls --json`
  gives no project sessions: all its agents are in `WORKERS`.
- After a network failure during `bdm`, `ssh` ends after approximately 45
  seconds.
- There is no search for targets, no change of the targets on the screen and
  no answer to a dialog from the overview.

## Validation

### Automated tests

`cargo test -p beadmux-bridge` runs these checks. A substitute for `orb` and
for `ssh` runs the command in a temporary directory with a substitute for
`bdm`. No test uses a VM, a network, tmux or a real agent.

- The configuration: good and bad values, two directories on one machine, the
  option and the variable.
- For both transports: the arguments, the variables, the directory with
  special characters, the login shell, a missing directory, a missing `bdm`,
  the exit codes, the limits of time and output, and the end of all child
  processes.
- The resources: one query for several projects on one machine, independent
  machines, a machine near its limit, a stopped, an older and a hanging machine,
  a guest without memory values, old samples and narrow screens. OOM kills are
  new only after an increase, also after a restart of the counters.
- The states: a stopped machine gets no command, a target that hangs does not
  delay the others, and a failure keeps the last counts. `slow` and
  `unresponsive` at 29, 30, 59 and 60 seconds, also after a guest, with a clock
  of the test. Two frames of steady targets are equal.
- The usage limits: two machines with one account, two accounts of one provider, two
  projects on one machine, a different clock, old, undated, reset and conflicting
  values, an older guest, a stopped machine and a failed connection. The other values
  stay after a failure. No key opens a target from the view. The times of the reads,
  and the questions to Codex: only in the view, one machine for each account, no
  machine that is stopped, and no delay of the other checks.
- The runs: the counts, the reasons and the ids of the guest for direct, queued,
  coordinated and workflow runs, one connection with the other commands, a waiting agent
  that counts one time, older guests, values of a later guest, a failure next to good
  agents, and old runs.
- The bead counts: one connection for both commands, an older guest, a bad reply, a
  failure, a time limit and a size limit next to good agents, a project without
  beads, old counts and narrow screens.
- The kinds of the sessions, also without the fields that tell the kind.
- The program in a pseudoterminal, from an unrelated directory: `Enter`, `t`,
  the input, a resize, the return to the same row, a broken connection, a
  failed launch, a signal and the restored terminal.
- Healthy targets next to a refused, a silent and a stopped target. `bdm`,
  `bd`, `git`, `gh`, `tmux`, `claude`, `codex`, `opencode` and `sh` on the
  `PATH` of the host record each run. No run occurs, also after a failure.

These tests do not show that OrbStack behaves as `bdm-bridge` expects. The
calls of `orb` come from its public documentation and from other projects.

### Live checks

**No live check ran yet.** Do them on a Mac. Write `passed` or `failed`, the
date and the versions (`sw_vers`, `orb version`, `ssh -V`) in the column
Result.

Set up:

1. Make the isolated machine `bridgetest` with a test project:

   ```sh
   bdm-machine new bridgetest
   bdm-machine project bridgetest <git url>
   orb -m bridgetest
   ```

   In the machine, log in to `claude`. Go to `~/src/<repository>`, run
   `bd init` if the clone has no beads data, then `bdm doctor`.
2. Select an SSH host `devbox` with `bdm` and a project. The test in
   [the login](#the-login-of-the-connection) must print `ok`.
3. Write this file as `~/bridgetest.toml`, with your values:

   ```toml
   [targets.orb]
   transport = "orb"
   machine = "bridgetest"
   directory = "~/src/<repository>"

   [targets.ssh]
   transport = "ssh"
   machine = "devbox"
   directory = "<directory>"

   [targets.offline]
   transport = "ssh"
   machine = "bridgetest.invalid"
   directory = "/tmp"
   ```

4. Install `bdm-bridge` and start it from `/tmp`:
   `cd /tmp && bdm-bridge --config ~/bridgetest.toml`.

The commands of OrbStack, in a terminal:

| No. | Check | Expected | Result |
| --- | --- | --- | --- |
| 1 | `orb status; echo $?` with OrbStack on. Quit OrbStack, then the same command, then again after 10 seconds. | `Running` and 0, then two times `Stopped` and 1. OrbStack does not start. | not run |
| 2 | `orb list --format json` with `bridgetest` running, then after `orb stop bridgetest`. | An array. Each machine has `name` and `state`. The states are `running` and `stopped`. Write other states here, for example of a paused machine. | not run |
| 3 | `orb run -m bridgetest sh -c 'exit 97'; echo $?` | 97 | not run |
| 4 | `orb run -m bridgetest sh -c 'echo out; echo err >&2' 2>/dev/null </dev/null \| cat` | Only `out`. | not run |
| 5 | `orb run -m bridgetest sh -c 'test -t 0 && test -t 1 && stty size; sleep 60'`, then `Ctrl-c`. | The size of the window. `Ctrl-c` stops the command at once. | not run |
| 6 | `orb run -m bridgetest sh -c 'echo $TERM; echo "agent:$SSH_AUTH_SOCK"'` | `TERM` of the Mac, and no agent. | not run |

The overview:

| No. | Check | Expected | Result |
| --- | --- | --- | --- |
| 7 | Start `bdm-bridge`. | `orb` and `ssh` show their counts. `offline` shows `not checked yet`, `slow` after 30 seconds and `unresponsive` after 60 seconds, and does not delay them. Its details show `cannot connect` at once. | not run |
| 8 | Press `j`, `k`, `↑`, `↓`. Change the size of the window. | The selection moves at once. The frame fits the window. | not run |
| 9 | Run `orb stop bridgetest` in a second terminal. Press `r`, and wait one minute. Run `orb list`. | The row shows `stopped`. The machine stays stopped. | not run |
| 10 | Quit OrbStack. Press `r`, and wait one minute. | The row shows `stopped`. OrbStack does not start. | not run |
| 11 | Start OrbStack, but not the machine. Press `Enter` on `orb`. | The machine starts and `bdm` opens. If not, write the message here. | not run |

Do checks 12 to 17 two times, for `orb` and for `ssh`:

| No. | Check | Expected | `orb` | `ssh` |
| --- | --- | --- | --- | --- |
| 12 | Press `t`. Run `pwd`, `stty size`, `sleep 60` with `Ctrl-c`, then `exit 3`. | The directory of the target, the size of the window, and `Ctrl-c` stops only `sleep`. `exit 3` returns to the same row without an error. | not run | not run |
| 13 | Press `Enter`. In `bdm`, press `P`, then type a prompt that makes the agent ask for a permission. Change the size of the window. | The input, the colors and the new size are correct. | not run | not run |
| 14 | Keep the dialog open. Press `Ctrl-q`, then `q` and `y`. | The overview shows the same row, then `◆1` in `ROOT` and `1 needs you` in the title. No strange text shows, and no key acts by itself. | not run | not run |
| 15 | Press `t` and run `tmux -L bdm list-sessions -F '#{session_name} #{session_created}'`. Leave the shell, press `Enter`, answer the dialog, quit `bdm`, and run the command again. | The two lists are equal. The agent continues after the answer. | not run | not run |
| 16 | Quit `bdm-bridge` with `q`, then start it again and press `Enter`. | The same agent session is there. | not run | not run |
| 17 | Set `directory = "~/absent"`, start `bdm-bridge` again and press `Enter`. | `cannot go to the directory ~/absent`. `Enter` returns to the overview. Set the correct directory again. | not run | not run |

The connection and the terminal:

| No. | Check | Expected | Result |
| --- | --- | --- | --- |
| 18 | Press `Enter` on `offline`. | The message of ssh, then `Press Enter to return to the overview`. The other targets still open. | not run |
| 19 | Open `ssh`, then turn off the network of the Mac for 60 seconds. | `bdm-bridge` shows a message of a lost connection. After `Enter`, the overview works. With the network on, the same agent session opens again. Write the message of ssh here. | not run |
| 20 | Use a host key that is not known, then a key that is not accepted (`ssh-add -D`). | The reasons are `the host key is not accepted` and `the login was rejected`. | not run |
| 21 | Install `fish` in one guest and make it the login shell (`sudo chsh -s "$(command -v fish)" "$USER"`), then do checks 7, 12 and 13 there. | As with the usual shell. | not run |
| 22 | Do checks 8, 14 and 19 in Terminal.app and in one more terminal, for example Ghostty or iTerm2. Quit with `q`. | The title, the cursor, the text selection with the mouse and the text before the start are as before. | not run |
| 23 | Use a target whose directory has a space and a `'`, and a target whose absolute directory also exists on the Mac. | The counts and `pwd` are those of the guest. | not run |
| 24 | Put two targets on `bridgetest`. Run `orb -m bridgetest bdm resources`. | One line `orb bridgetest` with both targets below it, and the values of the command. | not run |
| 25 | Look at the overview for one minute with healthy targets. | Nothing moves. Only the times of day below the list change, each 15 to 25 seconds. | not run |
| 26 | Start a project session (`P`), a bead agent and `bdm review` on `orb`. | `ROOT` has one agent and `WORKERS` has two. The details show the three kinds. | not run |
| 27 | With the overview open, turn off the network of the Mac for 90 seconds, then on. | The rows of `ssh` and its machine show `slow` after 15 to 30 seconds, then `unresponsive` with `last:` and gray counts. The title counts the target. After the next good check, the row is as before. | not run |
| 28 | Open `orb` for more than one minute, then quit `bdm`. | The rows show `last:` for a moment, and no healthy target shows `slow` or `unresponsive`. | not run |
| 29 | On `orb`, press `t` and run `bdm beads`. Compare it with the row. Create a bead with `bd create`, leave the shell and wait for the next check. Then use a guest with an older `bdm`. | `BEADS` has the values of the command, and then one more `○`. For the older guest, `BEADS` is empty, the agents show, and the details tell `update bdm in the guest`. | not run |
| 30 | Log in to `claude` with one subscription in both guests. Add `[accounts.claude.test]` with `targets = ["orb", "ssh"]` to the file, and start `bdm-bridge` again. Work in a Claude Code session on `orb`, then press `%`. | One account `test` with both machines, and each window one time. The values are those of `bdm capacity --cached` on `orb`. | not run |
| 31 | Then work in a session on `ssh`, and wait one minute with the limits open. | The values are now those of `ssh`. The percentages are not added. | not run |
| 32 | Log in to `codex` in one guest. Leave the other guest without a login. Press `%` and wait one minute. | New values of the first guest without a command there, and `the agent is not logged in` or `no agent gave its limits yet` for the other. The Mac has no `~/.claude` and no `~/.codex` from this. | not run |
| 33 | Log in to a different Claude subscription on `ssh`, and work in a session there. | `SAMPLES DIFFER` with both values. After two different accounts in the file and a new start, each machine has its own values. | not run |
| 34 | Run `orb stop bridgetest`, wait one minute and press `%`. Run `orb list`. | `no new values: the machine is stopped`, and the old values get `STALE` after 15 minutes. The machine stays stopped. | not run |

After the checks, run `orb delete bridgetest` and remove `~/bridgetest.toml`.

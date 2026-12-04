# Architecture

This document gives the design of `bdd`. [README.md](README.md) gives the
purpose and the features. Read the README first.

## 1. Glossary

Use these terms with these meanings in the code, the docs and the UI.

**Bead**: One issue in the beads database. It has an id such as
`bdtest-hkd.2`, a title, a status, a priority, a type and dependencies.

**Workspace**: The beads database of one project. `bd where --json` gives its
path, for example `<repo>/.beads`.

**Project root**: The directory that contains the workspace. Agents start in
this directory, or in a worktree.

**Parent**: The bead that a child bead belongs to, through a `parent-child`
dependency. The tree shows only this relation.

**Blocker**: A bead that a second bead depends on, through a `blocks`
dependency. The tree does not show blockers as rows. It marks the blocked bead.

**Agent**: A supported AI coding CLI. Version 1 has one agent: Claude Code.

**Agent definition**: The data that tells `bdd` how to start an agent, how to
install its hooks and how to read its status. It is a TOML file.

**Agent session**: One run of an agent on one bead, inside one tmux session.
It has a record in the session store. A bead can have more than one agent
session.

**Project session**: An agent session without a bead. It runs in the project
root, gets no prompt and never has a worktree. Its bead id is empty (8.12).

**Worktree**: A linked git worktree that `bdd` makes for one agent session,
with its own branch `bead/<id>`. The agent works in it, so its changes do not
mix with the project root or with other agents.

**Agent status**: The observed state of an agent session: `Starting`,
`Running`, `Waiting`, `Idle`, `Exited` or `Unknown`.

**Hook record**: A small JSON file that the `bdd hook` command writes when a
Claude Code hook fires. It holds the last agent status.

**Snapshot**: The full list of beads from one `bd list` call, with the tree
that `bdd` builds from it.

## 2. Design principles

1. **The `bd` CLI is the only interface to beads data.** `bdd` does not open
   the Dolt database. The embedded Dolt mode allows one writer, the schema has
   a version guard, and beads has three backends (embedded, server, HTTP). The
   `bd` CLI hides all of these. Every `bd` command that `bdd` uses has a
   `--json` output.
2. **tmux is the source of truth for agent liveness.** `bdd` can exit at any
   time. The agents continue to run. At start, `bdd` reads the tmux server to
   find the live agent sessions.
3. **One process, no daemon.** The TUI process monitors the agents while it is
   open. When it is closed, the Claude Code hooks continue to write hook
   records, so `bdd` knows the status at the next start.
4. **The core has no UI dependency.** All logic for beads, tmux, agents and
   sessions is in the crate `bdd-core`. The crate `bdd` holds the CLI and the
   TUI. A future daemon or web client can use `bdd-core` without changes.
5. **Agent-specific behavior is data.** Launch flags, hook events and pane
   patterns are in an agent definition file. A second agent needs a new file
   and, at most, a small adapter.
6. **Bead text is untrusted data.** Titles and descriptions can come from
   other machines through `bd dolt pull`. `bdd` never puts bead text into a
   shell command.

## 3. System context

```
                ┌──────────────────────────── bdd (one process) ───────────────────────────┐
  keyboard ───▶ │  TUI loop ◀── Msg channel ◀── BeadsSync · AgentMonitor · PaneStream ·      │
  terminal ◀─── │                               HookWatcher                                │
                └───────┬───────────────────────────────┬──────────────────────────────┬────┘
                        │ bd … --json                   │ tmux -L bdd …                │ read
                        ▼                               ▼                              │
                 ┌─────────────┐              ┌──────────────────────┐                 │
                 │  bd CLI     │              │ tmux server "bdd"    │                 │
                 │  ▼          │              │  session bdd-<bead>  │                 │
                 │  Dolt db    │◀── bd … ─────│   └ claude           │                 │
                 │  (.beads/)  │   (agent)    │      │ hook events   │                 │
                 └─────────────┘              └──────┼───────────────┘                 │
                                                     ▼                                 │
                                              bdd hook <event> ──▶ <data>/hooks/*.json ┘
```

The external programs are `bd`, `tmux` and `claude`. `bdd` calls each one as a
child process. The agent calls `bd` itself, to read and close its bead.

## 4. Process model

`bdd` runs one tokio runtime. The main task owns the terminal and the
application state. Background tasks send messages to the main task through one
`mpsc` channel.

| Task | Job | Trigger |
| --- | --- | --- |
| `BeadsSync` | Runs `bd list` and sends a new snapshot. | File change in the workspace, a timer, or a reload command. |
| `DetailLoader` | Runs `bd show` and `bd comments` for the selected bead. | A change of selection, with a debounce. |
| `AgentMonitor` | Reads the liveness of all agent sessions from tmux, reads the hook records, and runs pane parsing when it is necessary. A second loop in the same task reads the git state of the worktrees (8.9). | A 1 second timer, and a file change in `<data>/hooks/` (a `notify` watcher starts a tick after 20 ms). The worktree checks: a 5 second timer, and a session with a worktree that starts or changes to `Idle` or `Exited`. |
| `PaneStream` | Captures the pane of the agent in the right panel and sends frames. | A 100 ms timer, only while the Agent view is visible. |

Three more processes are part of the system:

- **The tmux server** on the socket `bdd`. It owns the agent processes.
- **The agent** (`claude`) in a tmux pane.
- **`bdd hook`**, a short-lived process that Claude Code starts for each hook
  event. It writes one hook record and exits.

## 5. Source layout

The repository is a Cargo workspace with four crates. The three library
crates have no terminal UI dependency. Together they are the "core" of
principle 4. `bdd-beads` and `bdd-tmux` do not depend on other crates of the
workspace, so they compile and test alone.

```
bdd/
├── Cargo.toml                  # workspace, all dependency versions
├── crates/
│   ├── bdd-beads/              # beads integration
│   │   └── src/
│   │       ├── model.rs        # Bead, Dependency, BeadStatus (serde)
│   │       ├── client.rs       # trait BeadsClient
│   │       ├── cli.rs          # BdCli: runs `bd`, one command at a time
│   │       ├── tree.rs         # BeadTree: build, sort, filter, roll-up
│   │       └── watch.rs        # change detection for the workspace
│   ├── bdd-tmux/               # async wrapper over the tmux CLI
│   ├── bdd-core/               # agents, sessions, config, runtime
│   │   ├── agents/
│   │   │   └── claude.toml     # built-in agent definition, embedded with include_str!
│   │   └── src/
│   │       ├── lib.rs
│   │       ├── agent/
│   │       │   ├── def.rs      # AgentDef, loaded from TOML
│   │       │   ├── launch.rs   # argv, environment, hook settings file
│   │       │   ├── status.rs   # pane rules and status precedence
│   │       │   └── hook.rs     # hook record format, read and write
│   │       ├── session/
│   │       │   ├── model.rs    # AgentSession, AgentStatus
│   │       │   ├── store.rs    # sessions.json, with a file lock
│   │       │   └── reconcile.rs
│   │       ├── runtime/        # start, stop, resume, monitor
│   │       ├── worktree.rs     # git worktree, branch and git state of a session
│   │       ├── tmux_conf.rs    # <data>/tmux.conf for the bdd tmux server
│   │       ├── notify.rs       # desktop notifications
│   │       ├── config.rs
│   │       └── paths.rs        # config, data and log directories
│   └── bdd/                    # the binary
│       └── src/
│           ├── main.rs
│           ├── cli/            # clap: start, ls, attach, stop, hook, doctor
│           └── tui/
│               ├── app.rs      # App state, Msg, Cmd, update()
│               ├── app/        # actions.rs (bead actions and starts), form.rs (bead form: create and edit), tests.rs
│               ├── exec.rs     # runs Cmd values, owns background tasks
│               ├── input.rs    # keys to tmux key names for the live focus
│               ├── details.rs  # the Details view, with markdown.rs
│               ├── help.rs     # the key help
│               ├── keymap.rs
│               ├── theme.rs
│               └── view/       # tree.rs, agent.rs, status.rs, overlay.rs
```

Each crate keeps its test fixtures in `crates/<crate>/tests/fixtures/`: `bd`
JSON output in `bdd-beads`, Claude Code pane captures and hook input in
`bdd-core`.

### Main dependencies

| Crate | Use |
| --- | --- |
| `ratatui` 0.30, `crossterm` 0.29 (`event-stream`) | TUI. aoe uses the same versions. |
| `tokio` | Runtime, child processes, timers, channels. |
| `serde`, `serde_json`, `toml` | `bd` output, records, configuration. |
| `clap` 4 (`derive`) | CLI. |
| `notify` 8 with `notify-debouncer-full` | File change events for the workspace and hook records. |
| `ansi-to-tui` | Converts captured pane text with ANSI codes to ratatui text. |
| `pulldown-cmark` | Markdown in the Details view, with a small ratatui renderer. |
| `nucleo-matcher` | Fuzzy filter of the tree. |
| `tui-input` | One-line input for prompts and the filter. |
| `uuid` | The Claude Code session id. |
| `directories` | Platform paths. |
| `fd-lock` | File lock for the session store. |
| `tracing`, `tracing-appender` | Logs to a file. |
| `thiserror` (core), `anyhow` (binary) | Errors. |
| `insta`, `tempfile` (dev) | Snapshot tests, test directories. |

## 6. Domain model

The types below are the contract between the modules. Field names follow the
`bd` JSON output, which was checked against `bd` 1.0.5 and `bd` 1.3.4.

```rust
pub struct BeadId(pub String);

#[derive(Deserialize)]
pub struct Bead {
    pub id: BeadId,
    pub title: String,
    #[serde(default)] pub description: Option<String>,
    #[serde(default)] pub design: Option<String>,
    #[serde(default)] pub acceptance_criteria: Option<String>,
    #[serde(default)] pub notes: Option<String>,
    pub status: BeadStatus,
    pub priority: u8,                    // 0 is the highest
    pub issue_type: String,              // task, bug, feature, epic, chore, ...
    #[serde(default)] pub assignee: Option<String>,
    #[serde(default)] pub parent: Option<BeadId>,
    #[serde(default)] pub labels: Vec<String>,
    #[serde(default)] pub dependencies: Option<Vec<Dependency>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    #[serde(default)] pub closed_at: Option<DateTime<Utc>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BeadStatus { Open, InProgress, Blocked, Deferred, Closed, #[serde(other)] Other }

#[derive(Deserialize)]
pub struct Dependency {
    pub issue_id: BeadId,
    pub depends_on_id: BeadId,           // can be "external:<project>:<capability>"
    #[serde(rename = "type")] pub kind: DepKind,
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DepKind { Blocks, ParentChild, Related, DiscoveredFrom, Tracks, #[serde(other)] Other }

pub struct NewBead {                     // the input of `bd create`
    pub title: String,
    pub issue_type: String,
    pub priority: u8,                    // 0 to 4
    pub parent: Option<BeadId>,
    pub description: String,             // blank: no description
}

pub struct BeadEdit {                    // the input of `bd update` for an edit; None: no change
    pub title: Option<String>,
    pub issue_type: Option<String>,
    pub priority: Option<u8>,
    pub parent: Option<Option<BeadId>>,  // Some(None): remove the parent
    pub description: Option<String>,     // blank: remove the description
}

pub struct AgentSession {
    pub name: String,                    // tmux session name, for example "bdd-bdtest-hkd_2"
    pub bead_id: BeadId,                 // empty for a project session
    pub agent: String,                   // agent definition id, "claude"
    pub workdir: PathBuf,                // the project root, or a directory in the worktree
    pub agent_session_id: Uuid,          // passed to `claude --session-id`
    pub created_at: DateTime<Utc>,
    pub resumed_at: Option<DateTime<Utc>>,
    pub ended_at: Option<DateTime<Utc>>,
    pub exit_code: Option<i32>,
    pub worktree: Option<Worktree>,      // phase 2
}

pub struct Worktree { pub path: PathBuf, pub branch: String }

pub enum AgentStatus { Starting, Running, Waiting, Idle, Exited { code: Option<i32> }, Unknown }
```

Rules for the model:

- Unknown JSON fields are ignored. Unknown enum values map to `Other`. A new
  `bd` version must not break `bdd`.
- `bd show --json` returns an array with one element. `bd list --json` returns
  an array of beads.
- In `bd show --json`, the `dependencies` field holds embedded beads with a
  `dependency_type` field. In `bd list --json`, it holds edge records with a
  `type` field. `bdd` uses the edge records from `bd list` for the tree and the
  blocked marker. It uses `bd show` only for the Details view.
- `bd` 1.3.4 adds fields that `bdd` ignores: `lease_expires_at` and
  `heartbeat_at` (the claim lease, 7.5), and `revision` and
  `comments_omitted` in `bd show`. The fixtures `list_v1_3.json`,
  `show_v1_3.json` and `version_v1_3.json` hold this output.
- `AgentStatus` is not stored. `bdd` calculates it again from tmux, hook
  records and pane parsing.

## 7. Beads integration

### 7.1 Commands

`bdd` uses only these `bd` commands. The read commands return JSON.

| Command | Use | Phase |
| --- | --- | --- |
| `bd version --json` | Check the version, and select optional features. | 0 |
| `bd where --json` | Find the workspace path and the id prefix. | 0 |
| `bd list --all --limit 0 --json` | Load the snapshot. | 0 |
| `bd show <id> --json` | Load the Details view, and the bead content for the prompt of a new agent (8.4). | 0 |
| `bd comments <id> --json` | Load the comments in the Details view. | 0 |
| `bd ready --limit 0 --json` | Find the next bead for an agent (`S`, `bdd start --next`). | 2 |
| `bd update --claim -- <id>` | Claim a bead from the UI (`c`), and before the start of an agent on the bead (8.4). | 2 |
| `bd update --status <s> -- <id>` | Change the status from the UI (`m`). | 2 |
| `bd close [--reason=<r>] -- <id>`, `bd reopen -- <id>` | Close (`C`) and reopen (`o`) from the UI. | 2 |
| `bd create --title=<t> --type=<type> --priority=<p> [--parent=<id>] [--description=<d>] --json` | Create a bead from the UI (`+`). | 2 |
| `bd update [--title=<t>] [--type=<type>] [--priority=<p>] [--parent=<id>] [--description=<d>] -- <id>` | Edit a bead from the UI (`e`). Only the changed fields. | 2 |
| `bd events tail --follow --since <seq>` | Incremental updates, when the `bd` version has it. | 3 |

`bdd` runs `bd` with argv elements, never through a shell. It sets
`BEADS_DIR` to the workspace path, so that `bd` opens the same workspace when
the current directory changes. The write commands put `--` before the id and
give the close reason as one argv element (`--reason=<r>`), so bead text
cannot become a flag. `bd create` and the `bd update` of an edit give each
flag and its value as one argv element, for example `--title=<t>`, for the
same reason.

### 7.2 One command at a time

The embedded Dolt mode allows one writer. Agents also run `bd`. To keep the
contention low, `BdCli` is an actor with a queue:

- It runs one `bd` process at a time.
- It merges a reload request into a reload that is already in the queue.
- Each command has a timeout of 15 seconds.
- When `bd` fails with a lock error, `BdCli` tries again after 200 ms, 400 ms
  and 800 ms. Then it reports the error. `BdCli` does not retry a timeout.
- When a reload fails, `bdd` keeps the last good snapshot and shows the error
  in the status bar.

`bd` 1.0.5 and `bd` 1.3.4 in the embedded mode print no lock error. A second
process waits for the file lock `.beads/embeddeddolt/<db>/.dolt/noms/LOCK`
with no message and no time limit. With `bd` 1.0.5, a measured wait was 70
seconds. Thirty parallel writes all succeeded, and the slowest took 14
seconds. Thus the 15 second timeout is the lock signal in the embedded mode.
The lock texts that `BdCli` retries come from the server mode.

**Writes** (phase 2): a lock error causes the same retries. When a write
times out, `BdCli` kills the process, but the change can be in place. Then
`BdCli` runs `bd show` and checks the bead: `in_progress` with an assignee for
a claim, the new status for a status change, `closed` for a close, not
`closed` for a reopen, and all the new values for an edit. When the change is
in place, the write succeeds. Else
`BdCli` reports the timeout. The check cannot tell this change from an earlier
change with the same result.

A create has no write check, because `bdd` does not know the id before `bd`
answers. After a timeout, the bead can exist. The next reload shows it.

Teams with many parallel agents can use `bd init --server`. `bdd` does not
need a change for the server mode, but the reload comes from the timer only
(7.3).

**Measured contention** (`bd` 1.3.4, macOS, a workspace of 100 beads). A
writer is a script that runs `bd update` and `bd show` on its own bead in a
loop. A benchmark runs `BdCli` and `WorkspaceWatcher` with the default
settings, as the TUI does: a reload after each watcher signal, and a status
change (a UI write) every 3 seconds. The times are p50 / max, and p95 / max
for the writers.

| Load | Mode | Reload | UI write | Writer update | Timeouts |
| --- | --- | --- | --- | --- | --- |
| No writer | embedded | 0.46 s | 0.40 s | | 0 |
| 5 writers, no pause, 60 s | embedded | 4.2 / 17.9 s | 3.8 / 25.9 s | 7.8 / 18.2 s | 1 reload, 1 UI write |
| 5 writers, 5 s pause, 90 s | embedded | 1.2 / 5.5 s | 1.5 / 4.7 s | 8.1 / 14.3 s | 0 |
| The same, without `bdd` | embedded | | | 1.3 / 3.5 s | 0 |
| 5 writers, no pause, 60 s | server | 0.16 / 0.18 s | 0.23 / 0.34 s | 0.35 / 0.48 s | 0 |

The results:

- No `bd` command failed, and `bd` 1.3.4 printed no lock error. After the
  UI write timeout, `BdCli` ran the write check and reported the timeout.
- A reload follows almost each write: 57 reloads in 90 seconds at the load
  with a pause. Each reload holds the lock. Thus the agent writes wait
  longer: the p95 of an agent update goes from 1.3 s to 8.1 s. With a
  minimum gap of 3 seconds between two reloads (the default is 1 second),
  `bdd` made 29 reloads, and the p95 was 3.0 s. An isolated change still
  shows after the debounce of 250 ms.
- Real agents write much less often than these writers.
- `beads.command_timeout_secs` stays 15. At the load with a pause, the
  slowest `bdd` command took 5.5 seconds. Only the load without a pause
  caused a timeout, and `BdCli` handles a timeout.
- `beads.reload_interval_secs` stays 10 in the embedded mode, because the
  watcher gives the signal. In the server mode, set it to 2 (7.3). A reload
  then costs about 0.15 seconds and waits for no lock.
- Recommend the server mode for more than five busy agents. Its commands
  are three times faster and do not wait for each other. `bd init --server`
  starts a managed `dolt sql-server`, and `bd dolt stop` stops it. In the
  server mode, `bd where --json` has no `prefix`.

### 7.3 Change detection

`BeadsSync` reloads the snapshot when one of these events occurs:

1. A file in the workspace directory changes. The debounce is 250 ms. The
   minimum time between two reloads is 1 second. The signal comes about
   0.5 seconds after a write.
2. The fallback timer expires. The default is 10 seconds. The timer catches
   changes that do not touch local files, for example in the server mode.
   A write in the server mode (`bd` 1.3.4) changes the journal of the
   `dolt sql-server`, but the watcher does not see it. On macOS, FSEvents
   reports only `last-touched`, and the watcher ignores that file. On Linux,
   inotify reports the journal, but the journal has a fixed size of about
   4 MiB, and the write goes into the middle. The length and the first and
   last 64 KiB stay the same, so the fingerprint does not change. Thus the
   timer is the only signal in the server mode. `.beads/metadata.json` gives
   the mode (`"dolt_mode": "server"`).
3. The user presses `R`.

Every `bd` read also rewrites files under `.beads/embeddeddolt/`, with the
same content. `bd show` also writes `.beads/last-touched`. Without a filter,
each reload would cause the next reload. A path filter cannot separate reads
from writes, because a write changes the same files. Thus the watcher keeps a
fingerprint (length and hash) of each file and sends a signal only when a
fingerprint changes. It ignores lock files, temporary files and
`last-touched`. A contract test proves that reads give no signal, that a
write gives a signal, and that the reload after it gives no new signal.

In phase 3, `bdd` uses `bd events tail --follow` when `bd` supports it. A new
journal record causes a reload of one bead instead of all beads. `bd` 1.0.5
does not have this command. `bd` 1.3.4 has it, but the journal records
events only when the setting `events-journal` is on (`bd config set
events-journal true`). Thus the file watch stays as the fallback.

### 7.4 Tree build

`BeadTree::build(snapshot, filter)` does these steps:

1. Put each bead under its `parent`. A bead without a parent is a root. A
   bead whose parent is not in the snapshot is also a root.
2. Calculate the blocked marker. A bead is blocked when it has a `blocks`
   dependency on a bead that is not closed, or when its stored status is
   `blocked`.
3. Apply the filter. When a bead matches, its ancestors are also visible, in a
   dim style. Closed beads are hidden unless the user presses `a`.
4. Sort the roots and the children of each node in three groups:
   - The beads in progress, by the start time of the newest agent run on the
     bead, the newest first. A bead without an agent comes after them, by
     priority.
   - The other beads that are not closed, by priority, then by status (open,
     blocked, deferred).
   - The closed beads, by `updated_at`, the oldest first.

   The id in natural order (`x.2` before `x.10`) decides the rest. An empty
   line separates the groups of the roots. The groups of the children have
   no empty line. `BeadTree::set_start_times` gives the agent start times
   and sorts again, so a new agent run changes the order without a reload.
5. Calculate the agent roll-up for each node: the count of agent sessions in
   the subtree, and the most urgent status. The order of urgency is
   `Waiting`, `Running`, `Starting`, `Idle`, `Exited`.

The tree keeps the expanded state and the selection by bead id, so a reload
does not move the cursor.

### 7.5 Facts about `bd` writes

The contract tests confirm these facts with `bd` 1.0.5 and `bd` 1.3.4. Each
fact that is different in the two versions names the version.

- `bd ready --json` gives the same bead shape as `bd list`, and `[]` when no
  bead is ready. It sorts by priority first. It includes epics, and open beads
  that have an assignee.
- `bd update --claim` sets the status `in_progress` and the assignee. The
  assignee is the `bd` actor: `BEADS_ACTOR`, else the git `user.name`, else
  `USER`. The claim fails on a closed bead (`issue not claimable`) and on a
  bead with a different assignee (`issue already claimed by <actor>`). A
  second claim by the same actor succeeds.
- `bd` 1.3.4 also gives the claim a lease: `lease_expires_at` is 5 minutes
  after the claim, and only `bd heartbeat` extends it. An expired lease
  changes nothing: `bd ready` does not show the bead, and a claim by a
  different actor still fails. Only `bd reclaim` sets such a bead back to
  `open` and removes the assignee. `bdd` and its agents do not run
  `bd heartbeat`. Thus a supervisor that runs `bd reclaim` can take back the
  bead of a live agent. `bdd` never runs `bd reclaim`.
- `bd close` without `--reason` sets the reason `Closed`. A close of a closed
  bead exits with 0. `bd` 1.0.5 sets a new reason and a new close time.
  `bd` 1.3.4 keeps the first reason and the first close time, but its output
  names the new reason.
- `bd` 1.3.4 refuses to close a bead with an open child
  (`cannot close <id>: <n> open child issue(s)`) or with a blocker that is
  not closed (`cannot close blocked issue: <id> is blocked by [<ids>]`). The
  exit code is 1. `BdCli` reports `BeadsError::Failed`, and the UI shows the
  `bd` message. `bd` 1.0.5 closes these beads. `bdd` does not use `--force`.
- `bd reopen` and `bd update --status open` remove the close time and the
  close reason. The assignee stays. `bd reopen` on an open bead changes
  nothing and exits with 0. `bd` 1.3.4 then prints `<id> is already open`
  on stderr.
- `bd update --status closed` closes the bead without a reason. Thus
  `set_status` refuses `closed` (`BeadsError::StatusNotAllowed`), and the UI
  uses `bd close`.
- An unknown id gives exit code 1 and `no issue found matching "<id>"`.
  `bd show` of `bd` 1.3.4 prints `Issue <id> not found` instead. `BdCli`
  maps both texts to `BeadsError::NotFound`. The second text must name the
  id.
- `bd create --json` gives one object, not an array, with the new bead. The
  status is `open`. The id of a child is `<parent>.<n>`. An unknown parent
  gives exit code 1 and `parent issue <id> not found` (`bd` 1.3.4). `BdCli`
  maps it to `BeadsError::NotFound` with the parent id. An unknown type gives
  a JSON error `invalid issue type`. `BdCli` refuses a blank title, a blank
  type and a priority above 4 (`BeadsError::InvalidNewBead`), and no `bd`
  process runs.
- `bd update --title=<t> --type=<type> --priority=<p> --parent=<id>
  --description=<d> -- <id>` changes only the given fields (`bd` 1.3.4). The
  id of the bead does not change, also when the parent changes. `--parent=`
  removes the parent, and `--description=` removes the description. The
  update works on a closed bead, and the status stays. An unknown parent
  gives exit code 1 and `issue <id> not found`. `BdCli` maps it to
  `BeadsError::NotFound` with the parent id. A parent below the bead gives
  `adding dependency would create a cycle`, the bead itself as the parent
  gives `cannot add self-dependency`, and an unknown type gives
  `invalid issue type`. `bd update` without a field prints
  `No updates specified` and exits with 0. `BdCli` refuses an edit without a
  field, a blank title, a blank type and a priority above 4
  (`BeadsError::InvalidEdit`), and no `bd` process runs.
- A manual check found one more fact. `bd init --stealth` of `bd` 1.3.4 in a
  folder below a different beads workspace writes `no-git-ops: true` into the
  `config.yaml` of the outer workspace and removes the comments of that file.
  The new workspace does not get the key. Thus the tests make their
  workspaces in the system temporary folder, never in the repository.

## 8. Agent integration

### 8.1 Agent definition

An agent definition is a TOML file. The built-in file
`crates/bdd-core/agents/claude.toml` is in the binary. A user file with the
same id in `<config>/agents/` replaces it. The doc comment on `AgentDef` in
`crates/bdd-core/src/agent/def.rs` is the full reference. An extract:

```toml
id = "claude"
command = "claude"

[launch]                              # each flag is a list of argv elements
session_id_args = ["--session-id", "{uuid}"]
resume_args = ["--resume", "{uuid}"]
settings_args = ["--settings", "{path}"]
system_prompt_args = ["--append-system-prompt", "{text}"]
permission_mode_args = ["--permission-mode", "{mode}"]
project_permission_mode = "default"   # the permission mode of a project session (8.12)
prompt_args = ["{prompt}"]
send_enter_delay_ms = 150

[[hooks]]                             # one entry per Claude Code hook group
event = "PreToolUse"
status = "running"
waiting_tools = ["AskUserQuestion"]   # `bdd hook` writes "waiting" for these tools

[[hooks]]
event = "Notification"
matcher = "permission_prompt|elicitation_dialog"
status = "waiting"

[pane]
last_lines = 15                       # pane rules read the last 15 lines that are not empty

[[pane_rules]]                        # first match wins, case is ignored
status = "running"
contains_any = ["esc to interrupt", "ctrl+c to interrupt"]
```

Flags are argv lists, not strings, so `bdd` never splits a string. There is
one `PreToolUse` hook for all tools. A second hook for `AskUserQuestion` only
would race with the general hook for the same tool call, so `bdd hook` checks
`tool_name` itself.

The pane patterns come from hand-written fixtures. Confirm them against pane
captures of the current Claude Code version, and keep these captures as test
fixtures.

### 8.2 tmux conventions

- **Socket**: `bdd` uses its own tmux server, `tmux -L bdd`. The agents do not
  mix with the sessions of the user. The socket name is a setting.
- **Session name**: `bdd-` and the bead id. tmux does not allow `.` and `:` in
  session names, so `bdd` changes them to `_`. Example: `bdtest-hkd.2` gives
  `bdd-bdtest-hkd_2`. More agent sessions on the same bead get
  `bdd-bdtest-hkd_2-2`, `-3` and so on: the first name that has no live tmux
  session and no record of a different bead. The name never tells the bead:
  `@bdd_bead` does. A project session gets `bdd-root-<project directory>`,
  then `-2`, `-3` and so on (8.12).
- **User options** on each session hold the real data, so `bdd` can find its
  sessions without the session store:
  - `@bdd_bead`: the bead id. A project session does not have this option.
  - `@bdd_project`: the canonical path of the workspace.
  - `@bdd_agent`: the agent definition id.
  - `@bdd_workdir`, `@bdd_worktree`, `@bdd_branch` (phase 2): the directory of
    the agent, and the worktree and its branch. A session without a record gets
    its worktree back from these options.
- **Server configuration** (phase 2, risk 10): by default, `bdd` starts its
  tmux server with `-f <data>/tmux.conf`, a file that `bdd` writes. The file
  has only these settings: `extended-keys on` and
  `terminal-features 'xterm*:extkeys'` (keys with modifiers, for example
  Shift-Enter, can go to the agent), `escape-time 10` and
  `history-limit 10000`. Thus the tmux configuration of the user cannot change
  the agent panes, and tmux plug-ins do not slow down the first start. With
  `tmux.user_config = true`, tmux reads `~/.tmux.conf`. tmux reads the file
  only when the server starts. A server that runs keeps its settings until
  `tmux -L bdd kill-server`. `bdd doctor` shows the tmux configuration.
- **Session options**: `remain-on-exit on`, so the last output stays visible
  after the agent exits. `window-size manual`, so `bdd` controls the pane size
  when no client is attached. On Linux, tmux can lose the last output of a
  program that exits at once (about 15 % of the runs with tmux 3.2a, 3.3a
  and 3.4). tmux then marks the pane dead at the end of its output before it
  gets the exit status, and in about 5 % of the runs the pane keeps no exit
  status. Thus on Linux, an agent that fails at once can show an empty pane
  and `Exited` without a code. macOS (tmux 3.8) lost no output in 30 runs.
- **One query for all sessions**: `AgentMonitor` runs one command per tick:
  `tmux -L bdd list-panes -a -F '#{session_name}|~|#{pane_id}|~|...|~|#{@bdd_project}'`.
- **Field separator**: the formats put `|~|` (`FIELD_SEPARATOR` in
  `bdd-tmux`) between the fields. tmux 3.2 and 3.3 print a tab as `_`, and
  tmux 3.4 prints other control characters as octal escapes, so a printable
  separator is necessary. The paths come last, so a path with `|~|` does not
  break the parser. tmux 3.2 and 3.3 also print a character that is not
  ASCII as `_` when the locale is not UTF-8. Then a project path with such a
  character does not match `@bdd_project`.

### 8.3 Start an agent

When the user presses `s` on a bead, `bdd` does these steps:

```
TUI          exec            session store      tmux                 claude
 │ Cmd::StartAgent(bead)                                               │
 │──────────▶│ 0. bd show <id>, bd update --claim -- <id> (8.4)        │
 │           │ 1. refuse if a live session for the bead exists         │
 │           │ 2. new uuid, write <data>/sessions/<name>/settings.json │
 │           │ 3. delete the old hook record of <name>                 │
 │           │ 4. render the prompt                                    │
 │           │ 5. new-session -d -s <name> -c <root> -x W -y H         │
 │           │    -e BDD_SESSION=<name> -e BEADS_DIR=<ws> -- claude …  │
 │           │──────────────────────────────────────▶│ start ─────────▶│
 │           │ 6. set-option @bdd_bead, @bdd_project, @bdd_agent,      │
 │           │    remain-on-exit, window-size                          │
 │           │──────────────────────────────────────▶│                 │
 │           │ 7. add record  ─▶│                                      │
 │◀──────────│ Msg::AgentStarted(name)                                 │
```

The argv of the agent, for Claude Code:

```
claude --session-id <uuid>
       --settings <data>/sessions/<name>/settings.json
       --append-system-prompt <system prompt>
       [--permission-mode <mode>]
       <prompt>
```

tmux runs a command with many arguments directly, without `sh -c`. The bead
title in the prompt therefore cannot change the command.

The settings file adds hooks for this session only. It does not change the
Claude Code settings of the user or of the project. Each hook calls the `bdd`
binary with its absolute path from `std::env::current_exe()`, quoted for `sh`.
The command carries the event and the status, so `bdd hook` needs no table:

```json
{
  "hooks": {
    "UserPromptSubmit": [{ "hooks": [{ "type": "command", "timeout": 10,
      "command": "'/abs/path/bdd' hook --event UserPromptSubmit --status running" }] }],
    "PreToolUse": [{ "hooks": [{ "type": "command", "timeout": 10,
      "command": "'/abs/path/bdd' hook --event PreToolUse --status running --waiting-tool AskUserQuestion" }] }],
    "Notification": [{ "matcher": "permission_prompt|elicitation_dialog",
      "hooks": [{ "type": "command", "timeout": 10,
        "command": "'/abs/path/bdd' hook --event Notification --status waiting" }] }]
  }
}
```

The real file has one entry for each `[[hooks]]` entry of the agent
definition.

### 8.4 Prompt

Before `bdd` starts an agent on a bead, it runs `bd show <id> --json` and
`bd update --claim -- <id>`. The first prompt then gives the bead content and
the claim result. Thus the agent does not need `bd show` and `bd update
--claim` before it starts the work. The TUI (`s`, `w`, `S`) and `bdd start`
do these steps in the binary, because `bdd-core` does not run `bd`. They give
a `BeadBrief` to `Runtime::start_agent_with`.

The prompt is a template in the configuration. The default:

```
You work on bead {id}: "{title}".
{claim}

{content}

When the work is complete, run `bd close {id}` with a short reason.
```

The placeholders:

| Placeholder | Value |
| --- | --- |
| `{id}`, `{title}` | The bead id and the title, on one line. |
| `{claim}` | After a claim: `bdd claimed the bead for you. You do not need to claim it.` Else: ``Run `bd update {id} --claim` before you start.`` |
| `{content}` | The description, the design, the acceptance criteria and the notes, each under a `## ` heading, after the line ``The bead content is below. You do not need to run `bd show {id}`.`` An empty field has no section. When the bead has comments, a last line gives their number and `bd comments {id}`. When `bd show` failed: ``Run `bd show {id}` to read the full description and the acceptance criteria.`` |

The sections in `{content}` have a limit of 8 KiB (`CONTENT_LIMIT`), because
one tmux command starts the agent with its whole argv, and tmux refuses a
command of more than about 16 KiB. Above the limit, the text stops at a line
break and a note tells the agent to run `bd show {id}`. The bead text keeps
its line breaks and tabs. Other control characters become spaces.

A failure of `bd` does not stop the start. The prompt then tells the agent to
read or claim the bead itself, and the TUI or `bdd start` shows a warning. For
example, `bd` refuses a claim of a closed bead and of a bead with a different
assignee (7.5). `bdd` claims before the start, so a start that fails later
leaves the bead claimed.

The claim uses the `bd` actor of `bdd`, not `agents.<id>.actor`: the session
name is not known before the start. The agent still closes the bead itself,
so the beads audit trail records the agent session (`bd close` records
`CLAUDE_SESSION_ID`).

The system prompt tells the agent that it runs under `bdd`, and that the
operator can see its output.

### 8.5 The `bdd hook` command

Claude Code starts `bdd hook` for each hook event and gives the event as JSON
on stdin. The command:

1. Reads `BDD_SESSION` from the environment. If it is not set, it exits with
   code 0 and does nothing.
2. Reads `--event`, `--status` and `--waiting-tool` from its arguments, and
   `session_id` and `tool_name` from stdin. Bad JSON on stdin does not stop
   the write, because the status is in the arguments.
3. Uses the status from the arguments. When `tool_name` is one of the
   `--waiting-tool` values, the status is `waiting`.
4. Writes `<data>/hooks/<session>.json` atomically (a temporary file, then a
   rename):

   ```json
   { "status": "waiting", "event": "Notification", "at": "2026-12-04T10:51:00Z",
     "agent_session_id": "5f0c…" }
   ```

5. Exits with code 0 in all cases. A hook must never stop the agent.

The command must finish in less than 50 ms. It does not load the beads
snapshot, the configuration or connect to tmux, and it runs before the
argument parser and without a tokio runtime. A release build takes 11.5 ms
(median of 20 runs).

**Real hook events** (Claude Code 2.1.336, macOS). A real agent session in a
throwaway workspace gave these events, and each one wrote the mapped status:

| Event | When | Status |
| --- | --- | --- |
| `SessionStart` | The agent starts. | `idle` |
| `UserPromptSubmit` | 0.7 s later, for the first prompt. | `running` |
| `PreToolUse` | Before each tool. With `AskUserQuestion`, at the same time as the question. | `running`, `waiting` for `AskUserQuestion` |
| `PostToolUse` | After each tool. | `running` |
| `Notification` (`permission_prompt`, `elicitation_dialog`) | About 6 s after a permission prompt or a question shows. No event when the user answers before. | `waiting` |
| `Stop` | The turn ends. | `idle` |
| `Notification` (`idle_prompt`) | 60 s after `Stop`. | `idle` |
| `SessionEnd` | The agent exits, also after an outside kill of the tmux session. | `exited` |

The run gave no `StopFailure`. The folder trust dialog comes before the
session starts, so it gives no hook event.

### 8.6 Status detection

`AgentMonitor` calculates the status of each agent session with these rules,
in this order:

1. **Exited**: the session is not in the tmux list, or `pane_dead` is `1`.
   The exit code comes from `pane_dead_status`.
2. **Hook status**: a hook record exists for the current run. Three
   corrections apply. Each one uses only a capture that is newer than the
   hook record:
   - If the pane rules match `Waiting`, the status is `Waiting`.
   - If the hook status is `Waiting` and the pane rules match `Running`, the
     status is `Running`. The agent continued after the prompt.
   - If the hook status is `Running` and the pane rules match no `Running`
     pattern for 10 seconds, the status is `Idle`. Claude Code fires no hook
     when the user stops a turn with `Esc`.
3. **Pane status**: no hook record exists. The first pane rule that matches
   gives the status. This level is the fallback when the hooks do not work.
4. **Starting**: no hook record and no pane match during the first 30 seconds.
5. **Unknown**: in all other cases.

Because the `Notification` hook of a permission prompt comes about 6
seconds late (8.5), the first correction gives `Waiting` in time: in the
real run, the TUI showed `Waiting` 0.32 seconds after the prompt showed. In
Claude Code 2.1.336, `esc to interrupt` is in the bottom line of the pane
(`⏸ manual mode on · esc to interrupt`), not in the spinner line. The
`Running` rule still finds it in the last 15 lines.

Pane parsing captures the visible screen without ANSI codes, and checks the
rules against the last 15 lines that are not empty. It runs at each monitor
tick (1 second), only for sessions that need it: sessions without a hook
record, and sessions with the hook status `Running` or `Waiting`.

The `notify` watcher on `<data>/hooks/` starts a tick 20 ms after a hook
record changes. Thus a hook status reaches the TUI in about 50 ms. The
1 second timer alone could not meet the 1 second target of phase 1, because
its worst case is 1 second plus the time of the tick. An outside kill shows
`Exited` at the next tick.

Each `SessionView` also has the time of the last agent activity
(`last_activity`): the newest of the run start, the end of the session and
the hook record of the current run. The tree shows this time (9.8).

`AgentMonitor` sends a message only when a status or a `last_activity`
time changes. Thus each hook event sends a message. A change to
`Waiting` rings the terminal bell. The bell is a setting.

### 8.7 Output in the right panel

`PaneStream` runs only while the Agent view shows a session.

- Every 100 ms it runs `tmux capture-pane -p -e -N -t <name>`. With a scroll
  offset, it adds `-S -<offset>`. The same tmux call runs
  `display-message -p` for the cursor and for `#{alternate_on}`: true when
  the program in the pane uses the alternate screen.
- It converts the text with `ansi-to-tui` and sends `Msg::PaneFrame`.
- It sends a frame only when the text changed since the last frame.
- When the right panel changes size, and no client is attached
  (`session_attached` is `0`), it runs `tmux resize-window -t <name> -x W -y H`.
  Claude Code then draws for the size of the panel. It resizes a pane not
  more often than one time in each capture interval, because a key repeat of
  `<` or `>` changes the size many times.

The scroll keys of the Agent view (9.3) have two modes:

- **History**: the program in the pane draws on the normal screen. tmux
  keeps the lines that leave the screen (`history-limit 10000`). `bdd`
  keeps the scroll offset and captures with `-S -<offset>`.
- **Alternate screen**: the program in the pane uses the alternate screen,
  for example Claude Code with the setting `"tui": "fullscreen"`. tmux
  keeps no history for this screen, and the program keeps its own scroll
  position. Thus the scroll keys go to the agent. `PgUp` and `Ctrl-u` send
  `PPage`, and `PgDn` and `Ctrl-d` send `NPage`. Claude Code scrolls a half
  screen for each key. `Esc` and the live focus send `C-End`: Claude Code
  goes to the latest message. `bdd` sends `C-End` only to a pane that a
  `bdd` scroll key scrolled. The status line shows `scrolled · esc live` for
  this pane. A frame in the alternate screen sets the scroll offset to 0.

This method starts 10 `tmux` processes per second for one visible session. The
cost is low on a local machine. Phase 3 replaces it with tmux control mode
(`tmux -C`), which sends `%output` events on one connection, and a `vt100`
parser.

### 8.8 Live focus, attach, prompt, stop and resume

These actions use the selected agent session of the selected bead (9.5).

- **Live focus** (`Enter`): the keys of the user go to the agent pane, and
  the TUI stays on the screen (9.4). `bdd` uses these tmux calls:
  - Text: `tmux send-keys -t =<name>: -l -- <text>`. No `Enter` follows.
  - Other keys: `tmux send-keys -t =<name>: -- <key>...` with tmux key
    names, for example `Enter`, `BTab` or `C-c`.
  - Paste: `tmux load-buffer -b <buffer> -` reads the text from stdin, then
    `paste-buffer -p -d -b <buffer> -t =<name>:` pastes it and deletes the
    buffer. One tmux call runs both commands. The buffer name is private
    (`bdd-paste-<pid>-<n>`). tmux adds the bracketed paste marks when the
    agent asked for them. stdin is necessary, because a tmux command has a
    size limit of about 16 KiB.
  - Capture: `capture-pane` and `display-message -p '#{cursor_x}
    #{cursor_y} #{cursor_flag}'` in one tmux call. The last output line is
    the cursor.

  The runtime methods `send_keys`, `send_literal` and `paste` accept only a
  live session in the current session list. All values go through the
  argument escape of `bdd-tmux`, so a text that ends with `;` stays
  unchanged.
- **Attach** (`f`): the main task stops the event stream, leaves the
  alternate screen, disables raw mode, and runs
  `tmux -L bdd attach -t =<name>` with the terminal of the user. When the
  user detaches (`Ctrl-b d`), the main task restores the terminal and draws
  again. When `bdd` itself runs inside tmux, the attach makes a nested
  client. The user must press the tmux prefix two times.
- **Prompt** (`p`): a one-line input. `bdd` runs
  `tmux send-keys -t <name> -l -- <text>`, waits `send_enter_delay_ms`, then
  runs `tmux send-keys -t <name> Enter`.
- **Stop** (`x`): after a confirmation, `bdd` runs `tmux kill-session`. The
  record stays in the store with the status `Exited`, so the user can resume.
- **Resume** (`r`): `bdd` starts a new tmux session with the same name and
  `claude --resume <uuid>` instead of `--session-id` and the prompt.

### 8.9 Worktrees

Each new bead agent session gets its own git worktree by default, so two
agents do not change the same files. `StartOptions::worktree` decides:

| Value | Source | Result |
| --- | --- | --- |
| `None` | `s`, `S`, `bdd start <id>` | The setting `agent.worktree` decides. The default is `true`. |
| `Some(true)` | `bdd start --worktree` | A worktree, also with `agent.worktree = false`. |
| `Some(false)` | `w`, `bdd start --no-worktree` | The project root. |

A project session never has a worktree (8.12). For a worktree, `bdd` does
these steps:

1. Find the git top level of the project root
   (`git rev-parse --show-toplevel`). Outside git, the result depends on the
   source of the request. With `Some(true)`, the start fails with
   `CoreError::NotGitRepository`. With `None`, the agent runs in the project
   root, and `Runtime::start_agent_with` returns
   `StartWarning::NotGitRepository` in `Started::warning`. The TUI shows the
   warning in the status bar, and `bdd start` writes it to stderr. Set
   `agent.worktree = false` to stop the warning.
2. Make the worktree directory: the setting `agent.worktree_dir`, by
   default `.bdd/worktrees`. A relative path is relative to the git top
   level. An absolute path can be outside the repository, for example a
   directory next to the project. When `bdd` makes the directory and the
   directory is inside the repository, `bdd` also writes the file
   `.gitignore` with the content `*` in it, so git ignores the worktrees.
   `bdd` adds no file to a directory that exists, because it can be a
   directory of the user. `bdd` does not change `.gitignore`,
   `.git/info/exclude` or any other file of the user.
3. Select the branch: `bead/<id>`, else `bead/<id>-<n>`, the first name that
   no worktree has checked out. An existing branch is used again. A new
   branch starts at `HEAD` of the project root.
4. Run `git worktree add` for `<worktree directory>/<session name>`, with
   argv elements. A worktree that exists in that directory is used again.
5. Start the agent in the worktree. When the project root is below the git
   top level, the agent starts in the same relative directory of the
   worktree.

Steps 2 to 4 hold an exclusive file lock on
`<data>/projects/<hash>/worktree.lock`, so two starts, also in two `bdd`
processes, do not select the same branch. The lock goes before step 5, so
it does not stay while the agent starts.

The agent gets `BEADS_DIR=<workspace>`, as before. `bd` 1.0.5 also finds the
main `.beads` from a linked worktree without `BEADS_DIR`. A write from the
worktree changes the main database, and the worktree stays clean.

Stop and forget keep the worktree and the branch, because they hold the
work of the agent. A resume uses the directory of the record. When that
directory is gone, the resume fails with `CoreError::WorkdirMissing`.

**The removal of a worktree.** `bdd` removes a worktree only on a request of
the user: the key `D` (9.5) or `bdd remove <bead|session>` (alias `rm`).
Both ask for a confirmation first. `bdd remove --yes` does not ask. Without
a terminal, `bdd remove` needs `--yes`. `Runtime::remove_worktree` does
these steps:

1. Refuse a live session with `CoreError::SessionLive`, and a session
   without a worktree with `CoreError::NoWorktree`.
2. Run `git worktree remove -- <path>`, never with `--force`. git refuses a
   worktree with changes that are not committed or with untracked files, a
   locked worktree and the main worktree. Then the error has the message of
   git, and the worktree and the record stay. For a missing directory, git
   removes only the administrative files. A missing directory that git does
   not know is removed already. A directory that is not a worktree of the
   repository gives `CoreError::WorktreeConflict`.
3. Only on request (`b` in the dialog, `--delete-branch`), run
   `git branch -d -- <branch>`, never `-D`. git refuses a branch with
   commits that are not merged. The worktree is gone at this step, so the
   refusal is not an error: the result is `BranchOutcome::NotDeleted` with
   the message of git. `bdd remove` then exits with status 1. `bdd` deletes
   only a branch under `bead/` (`CoreError::ForeignBranch`).
4. Remove the record, the hook record and the session files, as
   `Runtime::forget_session` does.

Steps 2 and 3 hold the worktree lock. The removal holds the name lock of the
session (8.10) from step 1 to the end, so a resume or a start, also in
another process, cannot use the session or its worktree in the meantime.
git runs without the state lock, as for a start.

`git worktree add` runs the git hooks of the repository. A `post-checkout`
hook can make the start slow: the hook of `bd` added about 10 seconds in a
test. The git timeout is 300 seconds. The monitor continues while git works.

**The git state of a worktree.** A worktree keeps the work of its agent after
the agent stops, so `bdd` shows the work that is not merged. For each session
with a worktree, live or exited, `Runtime::refresh_worktrees` reads:

- The changed files: `git --no-optional-locks status --porcelain=v2 -z
  --untracked-files=all` in the worktree. `changed_files` counts the tracked
  files with a change, staged or not staged. `untracked_files` counts the
  files that git does not track and does not ignore.
- The commits that are not merged: `git --no-optional-locks rev-list --count
  --end-of-options <base>..<branch> --`, where `<branch>` is the branch of
  the record.

The base branch is the setting `agent.base_branch`, else the branch that the
main worktree has checked out (the first entry of `git worktree list
--porcelain`). The setting accepts each revision that git knows, for example
`origin/main`. A project file can set it.

`rev-list` counts the commits that are not in the history of the base
branch. A squash merge and a rebase merge make new commits, so the count
stays above 0 after such a merge, for example after a merge on GitHub. `git
cherry` sees a rebase merge, but not a squash merge, so `bdd` does not use
it. Set `agent.base_branch = "origin/main"` and run `git fetch` to see a
fast-forward merge or a merge commit on the remote.

The rules of the check:

- `--no-optional-locks` stops the optional lock of `git status`, so the
  check never takes `index.lock` while the agent runs git.
- The agent can write each file in its worktree, also the `.git` file and
  the `.git` files of submodules. Such a file can point to a repository
  whose configuration runs a command, for example `core.fsmonitor`. Thus
  the check never lets git read these files. Each call gets `--git-dir` with
  the administrative directory of the worktree, and `--work-tree`. `bdd`
  finds the administrative directory in `<common git dir>/worktrees/*/gitdir`
  of the main repository. `git status` gets `--ignore-submodules=dirty`, so
  it starts no `git status` in a submodule. Thus the changes in the work tree
  of a submodule do not count. A new commit of a submodule counts.
- Each git call has a time limit of 10 seconds, not the 300 seconds of
  `git worktree add`.
- The check runs in its own loop, next to the monitor loop in the task of
  `Runtime::spawn_monitor`. It runs every 5 seconds, and at once when a tick
  sees a session with a worktree that is new, or that changed to `Idle` or
  `Exited`. It runs git without the state lock, so a monitor tick never waits
  for git. The results go to a separate map with a plain mutex. A tick copies
  them into its views.
- A missing worktree directory, a directory without its `.git` file, a
  directory that is not a worktree of the repository, a main worktree
  without a branch, and a git error give `WorktreeState::Unknown`.
  The log gets one warning when the state becomes unknown. The TUI
  continues.
- `SessionView::worktree_state` is `None` for a session without a worktree,
  and before the first check.

Claude Code can show a folder trust dialog in a new directory. A pane rule
gives `Waiting` for this dialog, and the user answers it in the live focus.
Claude Code 2.1.336 shows no dialog in `.bdd/worktrees/`, because a linked
worktree belongs to the repository of the project: `~/.claude.json` has an
entry only for the project root, and the agents in the worktrees started
without a dialog. A separate git repository inside a trusted folder gets
the dialog. The real dialog has `No, exit` as the first and selected
option. A decline exits the agent with code 1, and the TUI shows `Exited`.
No check used a worktree directory outside the project (setting
`agent.worktree_dir`). If Claude Code shows the dialog there, the user
answers it once for each new worktree.

Only the global file can set `agent.worktree_dir`, because `git worktree
add` writes a checkout of the repository into it. A change of the setting
does not move the worktrees that exist. Their records keep their paths.

### 8.10 More than one agent session on a bead

`StartOptions::allow_more` allows a new agent session on a bead that has a
live session. Without it, the start fails with `CoreError::SessionLive`, as in
phase 1. A new session can replace an exited session of the same bead that
has the selected name. By default, each session gets its own worktree (8.9),
so two agents on one bead do not change the same files. Two agents that start
with `w`, `--no-worktree` or `agent.worktree = false` work in the project root
and can change the same files.

Two starts, also in two `bdd` processes, never select the same session
name. A start holds an exclusive file lock on
`<data>/projects/<hash>/starts/<name>.lock` from the selection of its name
until its record exists. The file holds `run <bead id>`, so a start without
`allow_more` also sees a start of the same bead in another process, and
fails with `CoreError::SessionLive`. The test of the bead and the name lock
are one step: they hold the lock file `starts/select`. A process that stops
releases its locks, so a file without a lock holds no name.

A resume, a forget and a worktree removal (8.9) also hold the name lock of
their session, so only one operation changes a session at a time. A resume
writes `run <bead id>`. A forget and a removal write `remove`, because no
session runs after them. When another operation holds the name, the
operation fails with `CoreError::SessionBusy`. A child process that another
thread starts has a copy of the open files for a short time, also of the
files with close-on-exec. Thus a released lock can stay for some hundred
microseconds (seen on macOS). A busy lock is thus tried again for 100 ms.

`Runtime::find_session` gives `None` when a bead has more than one live
session. The CLI commands `attach`, `stop`, `resume` and `remove` accept a session name.
With a bead id that has more than one live session, they fail and list the
session names.

### 8.11 Desktop notifications

With `ui.desktop_notify = true`, a change of an agent to `Waiting` also shows
a desktop notification. The title is `bdd · <workspace>`. The body is
`<id> waits for input: <title>`.

- macOS: `osascript -e 'on run argv' -e 'display notification …' -e 'end run'
  -- <title> <body>`. The title and the body are argv items, never script
  text.
- Linux: `notify-send -- <title> <body>`, when `notify-send` is on the `PATH`.
- Else `CoreError::Notify`. The TUI writes the error to the log.

`bdd` does not wait for the process. Tests check only the argv.

### 8.12 Project sessions

A project session is an agent session without a bead, for work that the
operator does with the agent directly. `P` and the start row of the
project section in the TUI (9.7), and `bdd start --project`, start one with
`Runtime::start_project_session`:

1. Without `allow_more` (`--another`, or `y` in the TUI), refuse when a live
   project session exists.
2. Select the name `bdd-root-<project directory>`, else `-2`, `-3` and so
   on. The directory name keeps the names of two projects on one tmux
   server apart.
3. Start the agent in the project root. A project session never has a
   worktree, also with `agent.worktree = true`.

The launch plan of a project session differs from the plan of a bead:

- There is no prompt and no system prompt. The operator types the first
  prompt.
- There is no `BEADS_ACTOR`, because the operator is the actor. `BEADS_DIR`
  and `BDD_SESSION` stay, so `bd` and the hooks work.
- The plan does not use `agents.<id>.args` and `agents.<id>.permission_mode`.
  These settings can turn off the permission checks of the agent, for
  example with `--dangerously-skip-permissions` or `bypassPermissions`.
- The plan gives `launch.project_permission_mode` of the agent definition.
  For Claude Code it is `default`: `--permission-mode default` also overrides
  a `defaultMode` in the Claude Code settings of the user. Without this key,
  the plan gives no permission flag.
- A resume follows the same rules.

The record has an empty bead id, and the tmux session has no `@bdd_bead`
option. A tmux session of the workspace without `@bdd_bead` and without a
record becomes a project session at the reconciliation. `bdd attach`,
`bdd stop` and `bdd resume` find a project session by its session name.
`bdd ls` shows `(project)` in the BEAD column, and `null` as `bead_id` in the
JSON output.

When a session has a worktree, the `bdd ls` table has the columns BRANCH,
CHANGED and UNMERGED. CHANGED counts the changed files and the untracked
files, and UNMERGED counts the commits that are not in the base branch (8.9).
`-` marks a session without a worktree, and `?` an unknown git state. The
JSON output has the fields `changed_files`, `untracked_files`,
`unmerged_commits` and `base`. They are `null` for a session without a
worktree and for an unknown state. `bdd ls` runs the worktree check before
it prints.

## 9. TUI

### 9.1 State and update loop

The TUI uses one state value and a pure update function.

```rust
enum Msg {                               // extract
    Key(KeyEvent),
    Paste(String),
    Resize(u16, u16),
    Tick(DateTime<Utc>),
    BeadsLoaded(Result<Vec<Bead>, BeadsError>),
    DetailLoaded(BeadId, Result<Box<LoadedDetail>, BeadsError>),
    Sessions(Arc<Vec<SessionView>>),
    AgentStarted { view: SessionView, warning: Option<StartWarning> },
    AgentFailed { bead: BeadId, error: String },
    ReadyLoaded(Result<Vec<Bead>, BeadsError>),
    BeadActionDone(BeadAction, Result<(), String>),
    BeadCreated(NewBead, Result<BeadId, String>),
    PaneFrame { name: String, scrollback: u32, text: Text<'static>, cursor: Option<PaneCursor> },
    InputFailed { name: String, error: String },
}

enum Cmd {                               // extract
    ReloadBeads,
    LoadDetail(BeadId),
    StartAgent { bead: BeadId, title: String, options: StartOptions },
    StartProject { size: (u16, u16), allow_more: bool },
    ResumeAgent { name: String, size: (u16, u16) },
    StopAgent(String),
    SendPrompt { name: String, text: String },
    Attach(String),
    SendInput { name: String, input: AgentInput },
    StreamPane(Option<StreamTarget>),
    DropInputQueue(String),
    Bead(BeadAction),                    // Claim, SetStatus, Close, Reopen, Edit
    CreateBead(NewBead),
    LoadReady,
    Notify { title: String, body: String },
    Bell,
}

fn update(app: &mut App, msg: Msg) -> Vec<Cmd>;
fn view(app: &App, frame: &mut Frame);
```

The main loop uses `tokio::select!` over the crossterm event stream, the `Msg`
channel and a frame timer. It calls `update`, gives the `Cmd` values to the
executor, and draws when the state changed. The executor handles `Cmd::Attach`
in the main task, because the attach needs the terminal. All other commands
run in background tasks.

Tests call `update` directly with messages. They do not need a terminal,
`bd` or tmux.

### 9.2 Layout

- The left panel (the tree panel) uses `ui.tree_width` percent of the
  width, 40% by default, with a minimum of 32 columns. The right panel uses
  the rest, with a minimum of 40 columns.
- `<` and `>` make the tree panel narrower or wider, in steps of 5% of the
  width. When a minimum width hides a step, the key goes to the next step
  that changes the width. The value stays from 10% to 90%. `update` and the
  view use the same `layout::compute` with this value, so the agent pane
  gets the size of the drawn panel (8.7).
- `bdd` keeps the last width in `ui.json` (10.1) for the next start. The
  write comes one to two seconds after the last `<` or `>` of a series, or
  at the quit. The file also keeps the value of `ui.tree_width` at the
  write. At the start, the saved width wins only when `ui.tree_width` did
  not change after the write. Thus a change of the setting has an effect at
  the next start. A missing or bad file is not an error: `bdd` uses
  `ui.tree_width`.
- Below 100 columns, the TUI shows one panel at a time. `Tab` changes the
  panel. `<` and `>` do not change this layout.
- The bottom line shows the key hints on the left, and the health of `bd`
  and `tmux` on the right.
- The panels share one border. The style follows the aoe rules: rounded
  borders, one column of padding, and text symbols instead of emoji, because
  emoji do not have a stable width.

### 9.3 Right panel modes

- **Details**: the header has the id, the type, the status, the priority and
  the assignee. The body has the description, design, acceptance criteria and
  notes as markdown, then the dependencies and the comments.
- **Agent**: a status line (`● Running · claude · 4m · bdd-bdtest-hkd_2`),
  then the last pane frame. When the bead has more than one session, the line
  starts with the position, for example `2/2`. When the session has a
  worktree, the branch and the git state of the worktree (8.9) come before
  the session name: `bead/x.1 · 3 changed · 2 not in main · bdd-x_1`.
  `changed` counts the changed files and the untracked files. A clean and
  merged worktree shows no count. An unknown state shows
  `git state unknown`. Exited sessions show the state too.

When the selected bead has an agent session, the right panel shows the mode
that the user selected last. When the bead has no agent session, the panel
shows Details. The tree keeps the focus. `PgUp`, `PgDn`, `Ctrl-u` and `Ctrl-d`
scroll the right panel. In the Agent view, the scroll uses the history of the
pane, or sends the scroll keys to the agent when the agent uses the alternate
screen (8.7). `Esc` goes back to the live end.

### 9.4 Live focus

`Enter` on a bead with a live agent gives the live focus to the agent. The
layout does not change.

- The right panel shows the Agent view. Its border and its header change to
  the accent color, and the header shows `LIVE`. The status bar shows
  `Keys go to <name> · Ctrl-q returns`.
- All keys go to the agent, in order. `Esc`, `Ctrl-c`, `q` and `Tab` also go
  to the agent. Only the exit key stays in `bdd`. The default exit key is
  `Ctrl-q`. The setting `ui.focus_exit_key` changes it, for example to
  `ctrl-g`, `alt-x` or `f12`. The exit key must have Ctrl or Alt, or be a
  function key. `bdd` does not use `Ctrl-]` or `Ctrl-\`, because some macOS
  terminals do not send them.
- A character goes as text. Other keys go as tmux key names: `Enter`, `Tab`,
  `BTab` (Shift-Tab), `BSpace`, `Escape`, the arrows, `Home`, `End`,
  `PPage`, `NPage`, `DC`, `IC` and `F1` to `F12`, with the prefixes `C-`
  (Ctrl), `M-` (Alt) and `S-` (Shift). A bracketed paste goes as one paste.
- The executor keeps one input queue for each session. One task sends the
  inputs of a queue in order. It takes all inputs that wait, and joins
  consecutive text into one `send-keys -l` call and consecutive keys into
  one `send-keys` call. The executor never starts one task for each key,
  because tasks can change the order of the keys.
- While the focus is on, the pane stream captures every
  `ui.focus_capture_interval_ms` (default 33 ms). It also captures at once
  after each round of the input queue. Input moves the Agent view to the
  live end.
- When the agent shows its cursor, the TUI shows the terminal cursor at the
  same position in the right panel.
- The user cannot change the selection while the focus is on. When the agent
  exits, when its session goes away, or when its bead leaves the tree, the
  focus ends with a message.
- On an exited agent, `Enter` shows a message that tells the user to press
  `r`. `Enter` does not resume the agent, because a resume starts a new
  process.
- `f` attaches the terminal to the agent session full screen (8.8).
- The TUI pushes the crossterm keyboard enhancement flag
  `DISAMBIGUATE_ESCAPE_CODES` only while the focus is on or the bead form
  (9.6) is open, and only when the terminal supports it (the kitty
  keyboard protocol). Then the terminal reports Shift-Enter: the agent gets
  `S-Enter`, and the form starts a new line. The TUI pops the flag when the
  focus ends, when the form closes, before an attach, at exit and at a
  panic. tmux 3.8 does not answer the query for the protocol, so inside an
  outer tmux the TUI pushes no flag (risk 12).

### 9.5 Agent sessions of a bead

- Each bead has a list of agent sessions and one selected session. By
  default, the selected session is the most urgent live session, else the
  newest session. `[` and `]` select the previous or next session. A choice by
  `[`, `]`, `Enter`, a start, `n` or `N` stays until that session goes away.
- `Enter`, `f`, `p`, `x`, `r`, `D` and the pane stream use the selected
  session.
- `D` on an exited session with a worktree asks `Remove the worktree of
  <name>? y/b/n`. The dialog shows the path and the last git state of the
  worktree. `y` removes the worktree and the record and keeps the branch.
  `b` also deletes the branch with `git branch -d` (8.9). A git error opens
  a dialog with the message of git. `D` on a live session, or on a session
  without a worktree, shows a message.
- The tree marker shows the most urgent status of the bead and the number of
  sessions when there is more than one, for example `◆×2`.
- The marker `±` follows the agent marker when a worktree of the bead has
  changes that are not committed or commits that are not in the base branch
  (8.9), for example `✕±`. An exited session counts too: its work stays in
  the worktree until the user removes it, for example with `D`.
- `n` and `N` go through each waiting session, also through two waiting
  sessions on one bead.
- `s` on a bead with a live session asks `Start a second agent on <id>? y/n`
  and then starts with `allow_more`. `s` starts with `worktree: None`, so the
  setting `agent.worktree` decides (8.9). `w` starts with
  `worktree: Some(false)`: the agent runs in the project root.
- `S` runs `bd ready` and starts an agent on the first ready bead that is not
  an epic, has no assignee and has no live or starting session. `bd ready`
  includes epics and beads with an assignee (7.5), and the claim before the
  start fails on a bead with a different assignee (8.4). The TUI selects the bead and
  expands its parents.

### 9.6 Bead actions

- `c` claims the bead. `m` opens a menu with the statuses `open`,
  `in progress`, `blocked` and `deferred` (`j` `k` and `Enter`, or `o`, `i`,
  `b`, `d`). `C` asks for a close reason. The reason is optional: an empty
  reason gives `Closed`. `o` reopens a closed bead.
- Each action is a `Cmd::Bead`. The executor runs it through the
  `BeadsClient`. After a success, the TUI reloads the snapshot and shows a
  message. After a failure, it shows the error of `bd`.
- `+` opens the form for a new bead. The fields are the title (required),
  the type (`task`, `bug`, `feature`, `epic` or `chore`), the priority (`P0`
  to `P4`, default `P2`), the parent and a description. `Tab`, `↑` and `↓`
  select a field. `←` and `→` change the type, the priority and the parent.
  `t` `b` `f` `e` `c` set the type, and `0` to `4` set the priority.
- The description can have more than one line. `Ctrl-j`, `Shift-Enter` and
  `Alt-Enter` start a new line, because some terminals send `Alt-Enter` for
  `Shift-Enter`. A terminal without the kitty keyboard protocol sends
  `Enter` for `Shift-Enter`: then only `Ctrl-j` starts a new line. In the
  description, `↑` and `↓` move the cursor one line, and select a field only
  from the first line and the last line. A paste keeps its line breaks. The
  form wraps the description at the spaces and shows at most 8 rows around
  the cursor. The border tells how many rows it hides.
  The parent choices are no parent, the parent of the selected bead and the
  selected bead. The default is the selected bead when it is an epic, else
  the parent of the selected bead. `Enter` sends `Cmd::CreateBead`.
- After `bd create`, the TUI reloads the snapshot and selects the new bead.
  When the filter hides the new bead, the selection stays and a message tells
  the user. After a failure, the TUI shows the error, and the next `+` opens
  the form with the same values.
- `e` opens the same form with the values of the selected bead. The title of
  the form is `Edit <id>`, and the status bar shows `⏎ save the changes`.
  The type choices also have the type of the bead when it is not one of the
  five types. The parent choices are no parent, the current parent, and the
  parents of the current parent up to the root. A bead below the bead cannot
  be the parent, because `bd` refuses a cycle. `e` does nothing on the
  project section.
- `Enter` compares the values with the values at the open of the form. It
  sends `Cmd::Bead(BeadAction::Edit)` with only the changed fields. With no
  change, the form closes with a message and sends nothing. After a success,
  the TUI loads the details of the bead again, and after a new parent also
  the details of the old and the new parent. After a failure, the TUI shows
  the error, and the next `e` on the same bead opens the form with the same
  values.
- The help overlay scrolls when the terminal is too small (`j` `k`, the
  arrows, `PgUp` `PgDn`, `g` `G`).

### 9.7 The project section

- The tree panel always shows the section `⌂ Project root` above the beads.
  The section has a title, one row for each project session (8.12), the
  oldest first, and a rule. A row shows the status glyph, the session name
  and the status. A long session name loses its start, because the end
  (`-2`) tells the sessions apart. The section does not scroll with the
  beads.
- Without a project session, the section has one row:
  `+ Start an agent in the project root`. `Enter` and `s` on this row start
  a project session. While the first project session starts, the row shows
  `Starting an agent…`. While one more starts, the title shows it.
- The section uses at most half of the tree panel. With more project
  sessions than lines, the section shows a window of rows that contains
  the current project session.
- `k` on the first bead selects the last row of the section. `g` selects
  the first row. `j` and `k` move through the rows, and `j` on the last row
  selects the first bead. The tree keeps its own selection while the
  section is selected.
- `P` starts a project session from each row and selects the section.
  When a project session is live, `P`, and `s` on the section, ask
  `Start a second agent on the project root? y/n`.
- `Enter`, `f`, `p`, `x`, `r`, `[` and `]` work on the selected project
  session as on the sessions of a bead. `n` and `N` go through the section
  before the first bead.
- The section has only the Agent view. The bead keys (`h`, `l`, space, `c`,
  `m`, `C`, `o`) do nothing on it. `Tab` shows a message. `w` starts a
  project session as `s` does, because a project session never has a
  worktree.
- The TUI uses the empty bead id (`PROJECT_ID`) for the section in its
  maps. The selected session of `PROJECT_ID` is the selected row. Messages
  name the section `the project root`.

### 9.8 The last change of a bead

- Each bead row shows the time of the last change of the bead at its right
  side, after the agent markers: `bd 5m` or `agent 2h`.
- `bd` shows the age of `updated_at` of the bead. `agent` shows the age of
  the newest `last_activity` of the agent sessions on the bead (8.6). The
  newer time wins. At the same time, `bd` wins.
- The age is in whole minutes, hours or days: `<1m`, `5m`, `2h`, `3d`.
- The labels are right-aligned in one column. The column has the width of
  the widest label.
- When a title would get less than 12 columns, or less than its full width
  when it is shorter, the tree hides the column on all rows. The check uses
  all rows, so the column does not come and go when the tree scrolls.
- A tick draws the screen again only when a label changed.

## 10. Persistence and start-up

### 10.1 Files

| Path | Content | Writer |
| --- | --- | --- |
| `<config>/config.toml` | Global settings. | The user. |
| `<config>/agents/*.toml` | Agent definitions from the user. | The user. |
| `<project root>/.bdd.toml` | Project settings. | The user. |
| `<data>/projects/<hash>/sessions.json` | Agent session records of one workspace. `<hash>` is a hash of the workspace path. | `bdd`, `bdd start`, `bdd stop`, `bdd resume`, `bdd remove`. |
| `<data>/projects/<hash>/worktree.lock` | A lock file. A worktree start holds it while it selects the branch and runs `git worktree add`. A worktree removal holds it while git removes the worktree and the branch (8.9). | `bdd`, `bdd start`, `bdd remove`. |
| `<data>/projects/<hash>/starts/` | Lock files of the session names that starts, resumes, forgets and worktree removals hold (8.10). | `bdd`, `bdd start`, `bdd resume`, `bdd remove`. |
| `<data>/projects/<hash>/ui.json` | The TUI state of one workspace for the next start: the last tree panel width and the value of `ui.tree_width` at the write (9.2). | `bdd`. |
| `<data>/sessions/<name>/settings.json` | The Claude Code hook settings of one session. | `bdd`. |
| `<data>/hooks/<name>.json` | The last hook record of one session. | `bdd hook`. |
| `<data>/logs/bdd.log` | Logs. The TUI never writes logs to the terminal. | `bdd`. |
| `<data>/tmux.conf` | The configuration of the `bdd` tmux server (8.2). | `bdd`. |
| `<git top level>/.bdd/worktrees/<name>` | The worktree of one agent session (8.9). The setting `agent.worktree_dir` selects the directory. `.bdd/worktrees/.gitignore` has `*`. | `bdd`, then the agent. |

`<config>` and `<data>` come from the `directories` crate. On Linux they are
`~/.config/bdd` and `~/.local/share/bdd`. On macOS both are
`~/Library/Application Support/bdd`.

The TUI and the CLI can both write `sessions.json`. Each write takes a file
lock, reads the file, changes it, writes a temporary file and renames it.
The runtime does this work, and all its other file I/O, on the blocking
threads of tokio, so a lock wait never holds an async worker thread.

### 10.2 Start-up sequence

1. Load the configuration.
2. Run `bd where --json` to find the workspace. Stop with a clear message if
   there is no workspace.
3. Check the versions of `bd`, `tmux` and `claude`. Show missing tools in the
   status bar. `bdd` can show beads without tmux or `claude`.
4. Load `sessions.json`.
5. Read the tmux sessions on the socket. Keep only sessions whose
   `@bdd_project` is this workspace.
6. Reconcile the records with the tmux sessions:

   | Record | tmux session | Result |
   | --- | --- | --- |
   | Yes | Yes | Live session. |
   | Yes | No | Status `Exited`. The user can resume or remove it. |
   | No | Yes | Make a record from the user options, the worktree included. |

7. Load the snapshot and build the tree.
8. Start the background tasks and draw the first frame.

## 11. Configuration

Built-in defaults come first. The global file overrides them. The project
file overrides the global file. Command-line flags override all files. An
unknown key gives a warning. A value of the wrong type, or a value out of its
range (for example `ui.tree_width = 95`), stops `bdd` with an error that
names the file. An empty `agent.base_branch`, or one that starts with `-`,
is also an error. An empty `agent.worktree_dir`, one that starts with `~`,
and a relative one with a `.` or `..` part are errors too.

```toml
[beads]
bd_path = "bd"
show_closed = false
reload_interval_secs = 10
command_timeout_secs = 15

[tmux]                         # only the global file can set [tmux]
socket = "bdd"
user_config = false            # true: the bdd tmux server reads ~/.tmux.conf

[agent]
default = "claude"
worktree = true                # each new bead agent session gets its own git worktree (8.9)
worktree_dir = ".bdd/worktrees" # the directory of the worktrees: relative to the git top level, or absolute; only the global file sets it
# base_branch = "main"         # the base of the commit count of a worktree; default: the branch of the main worktree

[agents.claude]
command = "claude"
args = []
permission_mode = "default"
prompt = """
You work on bead {id}: "{title}".
{claim}

{content}

When the work is complete, run `bd close {id}` with a short reason.
"""

[ui]
default_view = "agent"         # agent or details
capture_interval_ms = 100
bell_on_waiting = true
focus_exit_key = "ctrl-q"      # ends the focus on the agent; needs Ctrl or Alt, or F1-F12
focus_capture_interval_ms = 33 # the capture interval while the agent has the focus
desktop_notify = false         # a desktop notification when an agent changes to Waiting
tree_width = 40                # the start width of the tree panel, in percent (10 to 90); a width from < and > wins until this value changes
```

**Security rule**: a project file comes from the repository, and a repository
can come from anybody. `bdd` ignores the keys `bd_path`, `agents.*.command`,
`agents.*.args`, `agents.*.permission_mode` and `agent.worktree_dir` in
`.bdd.toml`, and shows a warning. The first three start programs. The
fourth one can turn off the permission prompts of the agent. The last one
selects where `git worktree add` writes the files of the repository. Thus
only the global file can set them. A project session does not use `agents.*.args` and `agents.*.permission_mode`
at all (8.12).
beads has the same rule for `.beads/.env`. `bdd` also ignores the `[tmux]`
section in `.bdd.toml`, with a warning, because all projects share one tmux
server.

## 12. Errors and logs

- `bdd-core` returns typed errors (`BeadsError`, `TmuxError`, `AgentError`)
  made with `thiserror`. The binary uses `anyhow` at the top level.
- A background task never stops the TUI. It sends an error message, and the
  status bar shows it until the next success.
- A failed agent start shows the error and the last 20 lines of the pane in a
  dialog.
- `tracing` writes to `<data>/logs/bdd.log`. `BDD_LOG=debug` sets the level.
  Each `bd` and `tmux` call is logged with its argv, duration and exit code.

## 13. Tests

| Level | What | How |
| --- | --- | --- |
| Unit | Tree build, sort, filter, roll-up, blocked marker. | JSON fixtures from real `bd list` output. |
| Unit | Status rules and status precedence. | Text fixtures from real Claude Code panes: idle, running, permission prompt, question. |
| Unit | `update()` transitions. | Messages in, state and commands out. |
| Unit | Hook event mapping. | JSON fixtures of Claude Code hook input. |
| Snapshot | Tree row, Details view, status bar. | ratatui `TestBackend` and `insta`. |
| Integration | `BdCli`. | A fake `bd` script on `PATH` that returns fixtures, errors and delays. |
| Integration | tmux wrapper, start, stop, monitor, worktrees. | Real tmux on a private socket (`bdd-test-<pid>-<n>`), with a fake agent script instead of `claude`, and a temporary git repository. |
| Contract | `bd` JSON shape. | Real `bd` in a temporary workspace. It runs only when `BDD_CONTRACT_TESTS=1`. |

The tests never start the real `claude`, and never show a real desktop
notification.

## 14. Phases

Each phase ends with a check that a person can do by hand.

### Phase 0: beads browser

Workspace discovery, `BdCli`, snapshot, tree, Details view, filter, closed
toggle, live reload, `bdd doctor`.

**Exit check**: the tree shows the same beads as `bd list --all`. A change
made with `bd` in a second terminal is visible in 2 seconds or less.

### Phase 1: version 1

tmux wrapper, agent definition, start, stop, resume, attach, prompt, `bdd
hook`, status detection, `PaneStream`, session store, reconciliation, and the
CLI commands `start`, `ls`, `attach` and `stop`.

**Exit check**:

1. Start agents on three beads. Each bead shows an agent marker.
2. Quit `bdd` and open it again. The three agents show with the correct
   status.
3. Cause a permission prompt. The bead shows `Waiting` in 1 second or less.
4. Kill an agent from outside `bdd`. The bead shows `Exited` in 2 seconds or
   less.

**Result with the real Claude Code** (2.1.336, macOS, tmux 3.8): step 1 is
the daily use of `bdd` (15 live agent sessions at the time of the check).
Step 2: after a restart, the bead showed `Exited` with the resume hint. Step
3: `Waiting` showed 0.32 seconds after the permission prompt, and 0.33
seconds after an `AskUserQuestion` question. Step 4: `Exited` showed 0.4
seconds after `tmux kill-session`.

### Phase 2: isolation and flow

- A git worktree and a branch `bead/<id>` for each new bead agent session, by
  default (8.9). `w`, `--no-worktree` and `agent.worktree = false` start the
  agent in the project root.
- Bead actions in the UI: claim, change status, close, reopen, create and
  edit (9.6).
- More than one agent session on one bead (8.10, 9.5).
- Desktop notifications for `Waiting` (8.11).
- "Start an agent on the next ready bead", from `bd ready --json` (9.5).
- Project sessions: an agent in the project root, without a bead (8.12,
  9.7).
- The time of the last change of each bead in the tree (9.8).
- The git state of each worktree: the changed files and the commits that are
  not merged, in the Agent view, the tree and `bdd ls` (8.9, 9.3, 9.5).
- The removal of the worktree of an exited session, after a confirmation
  (8.9, 9.5).
- Also: the `bdd` tmux server configuration (risk 10), a help overlay that
  scrolls, the removal of old input queues, and the forget race (risk 11).

**Exit check**:

1. Press `s` on a bead. The agent runs in `.bdd/worktrees/<name>` on the
   branch `bead/<id>`, and `git status` in the project root is clean. Press
   `w` on a bead. The agent runs in the project root.
2. Press `s` on the same bead and confirm. The tree marker shows `×2`, and
   `[` `]` change the session in the Agent view.
3. Press `c`, `m`, `C` and `o` on a bead. `bd show` gives each new state, and
   the tree shows it in 2 seconds or less. Press `e`, change the title and
   the parent, and press `Enter`. `bd show` gives the new values.
4. Press `S`. An agent starts on the first ready bead that is not an epic and
   has no assignee.

### Phase 3: scale

- tmux control mode and a `vt100` parser for the Agent view.
- More agents (Codex, OpenCode) with new agent definitions.
- A `BeadsClient` for the `bd serve` HTTP backend.
- Incremental updates from `bd events tail --follow`.
- A daemon and a web client on top of `bdd-core`.

## 15. Risks and open questions

1. **Lock contention**: measured with `bd` 1.3.4 (7.2). The embedded Dolt
   mode allows one writer, and `bd` waits for the lock without a message.
   Five writers with no pause caused one reload timeout and one write
   timeout in 60 seconds. A load with a pause caused no timeout, but the
   reloads of `bdd` made the agent writes wait longer. The defaults stay.
   The server mode removes the contention and is the recommendation for
   many busy agents. Phase 2 checks the result of a write after a timeout.
2. **Changes in the `bd` JSON output**: beads changes quickly. `bd` 1.3.4
   added fields, a claim lease and new close rules (7.5), but no change
   broke `bdd`. `bd` 1.3.4 has `bd events`, behind a setting (7.3). Keep the
   model tolerant and keep the contract test.
3. **Changes in the Claude Code screen**: pane patterns break when Claude Code
   changes its UI. The hooks are the main source for this reason, but the
   permission prompt needs the pane rule for a fast `Waiting` (8.6). Keep the
   pane fixtures up to date (`tests/fixtures/panes/README.md`).
4. **Agents in one working tree**: without a worktree, all agents work in the
   project root, and their changes can conflict. Phase 2 adds worktrees
   (8.9). `bd` 1.0.5 and `bd` 1.3.4 find the main workspace from a linked
   worktree, with and without `BEADS_DIR`. The setting `agent.worktree` is
   `true` by default, so each agent from `s` gets its own worktree. Agents
   from `w`, and all agents outside git, work in the project root.
5. **Nested tmux**: when `bdd` runs inside tmux, the attach makes a nested
   client. An alternative is to use the default tmux server of the user and
   `switch-client`. Decide this in phase 1.
6. **Blockers in the tree**: the tree shows only the parent-child hierarchy.
   A separate dependency view (`bd dep tree`) can come later if users need it.
7. **Pane patterns**: confirmed with Claude Code 2.1.336. The fixtures of
   the idle pane, a running turn, a permission prompt, a question and the
   trust dialog are now real captures, and the pane rules match them without
   a change. The fixture of the old trust dialog still comes from the
   strings in the binary.
8. **Linux**: tested in a container (Debian 12, aarch64, tmux 3.3a, `bd`
   1.3.4, git 2.39). The test suite and the contract tests pass. The
   watcher (inotify) gives one signal for a write and no signal for a read.
   In the real TUI, a change made with `bd` showed after 0.55 to 0.70
   seconds. `notify-send` (with dunst) got the app name `bdd`, the title as
   one literal argument and the cleaned body. Without `notify-send`, `bdd`
   reports `notify-send is not on the PATH`. The test found one defect, now
   fixed: tmux 3.2 and 3.3 print a tab in a format as `_`, so `bdd` found no
   session (8.2). Two tests accept a missing exit status on Linux (8.2).
   `capture_with_state_returns_the_text_the_cursor_and_the_screen` failed
   once in six runs of the full suite, and not in ten runs alone.
9. **External dependencies**: `bd show` in 1.0.5 and 1.3.4 does not return
   `external:` dependencies. The Details view must take them from the
   `bd list` edges.
10. **User tmux configuration**: resolved in phase 2. The `bdd` tmux server
    reads `<data>/tmux.conf` (8.2). An attach therefore uses the tmux default
    key bindings, not the key bindings of the user. A server that started
    before phase 2 keeps the user configuration until it stops.
11. **Small known defects**: resolved. The runtime runs all its file I/O
    on the blocking threads of tokio: the session store and its lock wait,
    the hook records, the hook settings, the start locks and the file
    system checks of the worktrees. The `bdd hook` command stays
    synchronous, because it must be fast. Phase 2 fixed the forget race
    between two processes.
12. **Shift-Enter**: a manual check with Claude Code 2.1.336 and tmux 3.8
    confirmed the agent half. `claude` asks tmux for mode 2 of the extended
    keys (`pane_key_mode` is `Ext 2`). With `extended-keys on`, tmux sends
    `S-Enter` as `ESC [27;2;13~`, and the `claude` input gets a new line
    without a submit. With `extended-keys off`, the key is `Enter`. Thus
    `extended-keys always` is not necessary. A second check ran `bdd` inside
    an outer tmux with `extended-keys always` and
    `extended-keys-format csi-u`. That tmux sends `ESC [13;2u` for
    Shift-Enter, the same bytes as a kitty protocol terminal. In the live
    focus, the TUI sent `S-Enter`, the agent got `ESC [27;2;13~`, and `Enter`
    gave `\r`. Without these two settings, the outer tmux sends `Enter`, and
    the agent submits the prompt. tmux does not answer the query for the
    protocol, so the TUI pushes no flag. A terminal without the protocol, for
    example Apple Terminal, takes the same path, and its keys stay as before.
    No check used a real kitty protocol terminal or Apple Terminal. At start,
    the query can wait up to 2 seconds when the terminal does not answer.
13. **Slow worktree starts**: `git worktree add` runs the git hooks of the
    repository (8.9).
14. **Worktree starts from two processes**: resolved. File locks order the
    starts of all `bdd` processes of a workspace: a lock for each session
    name (8.10), and the worktree lock around the branch selection and
    `git worktree add` (8.9). Two parallel starts on one bead from two
    processes give two sessions with two branches.
15. **A second checkout inside the project**: by default, the worktrees are
    in `.bdd/worktrees/` below the git top level. Tools that do not read
    `.gitignore` (for example some file watchers and search tools) see each
    worktree as more source files. Set `agent.worktree_dir` to a directory
    outside the repository to prevent this (8.9).

## 16. References

- aoe glossary: `CONTEXT.md` in agent-of-empires.
- aoe Claude Code hook mapping: `assets/agents/claude.toml`.
- aoe status detection: `src/tmux/status_detection.rs` and
  `src/tmux/detect/manifests/claude.toml`.
- aoe visual rules: `DESIGN.md`, section "TUI".
- beads overview: `README.md` in beads.
- beads dependencies: `docs/cli-reference/dep.md`.
- beads events journal: `docs/cli-reference/events.md`.

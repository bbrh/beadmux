# bdd

`bdd` is a terminal UI for [beads](https://github.com/gastownhall/beads). It
shows the beads of a project as a tree, starts AI coding agents on beads, and
shows the live output of each agent next to the bead that it works on.

`bdd` is written in Rust and is inspired by
[agent-of-empires](https://github.com/agent-of-empires/agent-of-empires)
(aoe). It is not a clone. It takes the aoe model of agents in tmux sessions
with status detection, and builds it around one different idea: the unit of
work is a bead, not a free session. Every agent session belongs to one bead.

> `bdd` is a working name. Change it before the first release.

## The problem

beads gives coding agents a dependency graph of work items. aoe runs many
coding agents in tmux and shows the status of each agent. The two tools do not
know about each other:

- With aoe, the operator must remember which session works on which bead.
- With beads, the operator cannot see which beads have an agent, or what an
  agent does at this moment.

## The solution

`bdd` puts the work graph and the agents on one screen. The left panel shows
the tree of beads. A bead with an agent has a status marker. The right panel
shows the description of the selected bead, or the live terminal output of its
agent.

```
┌ beads · 9 open · 2 agents ──────────────────┬ bdtest-hkd.2 · Session store ──── Agent │ Details ┐
│ ▾ ○ P1 bdtest-hkd    Epic: auth        ●1 ◆1│ ● Running · claude · 4m                            │
│     ◐ P2 bdtest-hkd.2  Session store       ●│                                                    │
│     ○ P2 bdtest-hkd.1  Login form          ◆│ > Implement the session store with redis           │
│     ⊘ P3 bdtest-hkd.3  Logout button        │                                                    │
│ ▸ ○ P2 bdtest-k2m    Epic: billing          │ ● Read(src/session/store.rs)                       │
│   ✓ P4 bdtest-a91    Fix typo in footer     │ ● Update(src/session/store.rs)                     │
│                                             │   ⎿ Updated src/session/store.rs with 42 additions │
│                                             │                                                    │
├─────────────────────────────────────────────┴────────────────────────────────────────────────────┤
│ s start  ⏎ focus  p prompt  x stop  tab view  / search  ? help                     bd ✓  tmux ✓ │
└──────────────────────────────────────────────────────────────────────────────────────────────────┘
```

Bead markers: `○` open, `◐` in progress, `⊘` blocked, `◌` deferred, `✓` closed.
Agent markers: `●` running, `◆` waiting for input, `○` idle, `✕` exited. A
collapsed parent shows the number of agents in its subtree.

## Features in version 1

- A tree of beads from the beads parent-child hierarchy. Each row shows the
  status, the priority, the id and the title. A bead with an open blocker shows
  as blocked.
- An agent marker on each bead that has an agent. A collapsed parent shows a
  count of the agents below it.
- A right panel with two views:
  - **Details**: description, design, acceptance criteria, notes,
    dependencies and comments of the bead.
  - **Agent**: the live terminal output of the agent on the bead.
- Start a Claude Code agent on a bead with one key. The agent runs in its own
  tmux session and gets a prompt that names the bead.
- Agent status (starting, running, waiting, idle, exited) from Claude Code
  hooks. Pane parsing is the fallback.
- Type into an agent in the right panel, without a change of layout. `Enter`
  gives the keyboard to the agent, and `Ctrl-q` gives it back to the tree.
- Attach full screen to the tmux session of an agent, and detach back to
  `bdd`.
- Send a one-line prompt to an agent without a focus or an attach.
- Agents continue to run when `bdd` exits. `bdd` finds them again at the next
  start.
- The tree updates when an agent or a person changes beads.

## Not in version 1

- A web dashboard, a daemon or remote access.
- Containers or sandboxes.
- Plugins.
- Agents other than Claude Code. The design has space for more agents.
- Edits of bead text in `bdd`. Use `bd edit` or `bd update`.
- Native Windows. Use WSL2.

## Requirements

- macOS or Linux.
- tmux 3.2 or later.
- `bd` (beads) 1.0 or later, with a workspace in the project (`bd init`).
- Claude Code (`claude`) on the `PATH`.
- A stable Rust toolchain to build `bdd`.

## Usage (planned)

```bash
bdd                      # Open the TUI for the beads workspace of the current directory
bdd start <bead-id>      # Start a Claude Code agent on a bead, without the TUI
bdd ls                   # List the agent sessions and their status
bdd attach <bead-id>     # Attach to the tmux session of the agent on a bead
bdd stop <bead-id>       # Stop the agent on a bead
bdd doctor               # Check the versions of bd, tmux and claude
```

| Key | Action |
| --- | --- |
| `j` `k` or `↓` `↑` | Move the selection |
| `h` `l` or `←` `→` | Collapse or expand a bead |
| `/` | Filter the tree by id and title |
| `a` | Show or hide closed beads |
| `n` `N` | Go to the next or previous agent that waits for input |
| `Tab` | Change the right panel between Details and Agent |
| `s` | Start an agent on the selected bead |
| `Enter` | Focus the agent of the selected bead: all keys go to the agent in the right panel |
| `Ctrl-q` | End the focus: the keys go to bdd again (setting `ui.focus_exit_key`) |
| `f` | Attach full screen to the agent of the selected bead (detach: `Ctrl-b d`) |
| `p` | Send a prompt to the agent of the selected bead |
| `x` | Stop the agent of the selected bead |
| `r` | Resume the exited agent of the selected bead |
| `?` | Show all key bindings |
| `q` | Quit. The agents continue to run |

## What bdd takes from agent-of-empires, and what it changes

`bdd` takes these ideas from aoe: agents in persistent tmux sessions, status
detection from agent hooks and pane parsing, attach and detach, and a dense
terminal UI. `bdd` does not try to match the aoe feature set.

| aoe | bdd |
| --- | --- |
| A Session is free. Its title is a random civilization name. | An agent session always belongs to one bead. Its title is the bead title. |
| Groups in the sidebar are folders that the user makes. | The tree is the parent-child hierarchy of beads. |
| A project registry holds many projects. | `bdd` opens the beads workspace of the current directory. |
| Status detection uses agent hooks and pane parsing. | The same two levels, for Claude Code only in version 1. |
| A daemon serves the TUI, the CLI and a web dashboard. | One TUI process. tmux keeps the agents alive. |
| Worktrees and sandboxes isolate sessions. | Worktrees come in phase 2. No sandboxes. |

## Roadmap

1. **Phase 0, beads browser**: tree, details panel, search and live reload.
   No agents.
2. **Phase 1, version 1**: Claude Code agents in tmux, live output, status
   detection, attach, prompt, persistence.
3. **Phase 2, isolation and flow**: a git worktree per bead, bead actions
   (claim, close), notifications, start an agent on the next ready bead.
4. **Phase 3, scale**: tmux control mode, more agents, the `bd serve` HTTP
   backend, incremental updates from the beads events journal.

[ARCHITECTURE.md](ARCHITECTURE.md) gives the design and the exit criteria of
each phase.

## Credits

`bdd` takes ideas from agent-of-empires (MIT License) and is built on beads
(MIT License). `bdd` does not contain code from these projects.

## License

To be decided.

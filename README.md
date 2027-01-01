# beadmux

[![CI](https://github.com/bbrh/beadmux/actions/workflows/ci.yml/badge.svg)](https://github.com/bbrh/beadmux/actions/workflows/ci.yml)

**The bead multiplexer.** beadmux shows the beads of your project as a tree,
and runs a coding agent on each bead. You see the live output of each agent
next to the bead that it works on. The agent can be
[Claude Code](https://github.com/anthropics/claude-code),
[Codex](https://github.com/openai/codex) or
[OpenCode](https://github.com/anomalyco/opencode). The command is `bdm`.

![A project agent creates a bead, a bead agent does the work, then a pull request and a merge](docs/demo.gif)

> **Alpha software.** beadmux is new and has few users. Commands, settings
> and file formats can change between commits, without a migration. Read
> [the sandbox rules](docs/sandbox.md) before you start agents on your own
> projects.

## Why beadmux

[beads](https://github.com/gastownhall/beads) gives coding agents a graph of
work items. [agent-of-empires](https://github.com/agent-of-empires/agent-of-empires)
runs many agents in tmux. But the beads and the agents do not know about
each other. You must remember which agent works on which bead, and the list
of beads does not tell you what an agent does now.

In beadmux, each agent works on one bead. You see the work graph and the
agents on one screen.

## How you work

1. **Select a bead.**
2. **Start** the work: `t`, then `Enter`, starts one agent. The same window starts a workflow
   with a review and tests, one check, or a coordinator for an epic, now or in the queue.
3. **Follow the run.** `W` shows each run with its steps, and `i` shows what needs you.
4. **Finish.** You look at the work and merge it. `bdm` never merges a pull request.

Five words are enough:

| Word | Meaning |
| --- | --- |
| Bead | One piece of work, in `bd` |
| Agent | One coding agent session, for example on a bead |
| Workflow | Steps for a bead, for example implement, test, open a pull request |
| Run | Started or queued work: an agent, a workflow or a coordinated group |
| Step | One action of a workflow. It can also run alone |

If you know an older version, see [the old names and keys](docs/guide.md#the-old-names).

The rules for each agent on a bead:

- **One bead, one agent, one branch.** `t`, then `Enter`, starts an agent on
  the selected bead. The agent gets its own git worktree and the branch
  `bead/<id>`, so two agents do not change the same files.
- **The agent gets the bead.** `bdm` claims the bead and gives its text to
  the agent in the first prompt.
- **The agent commits, and `bdm` pushes.** The agent commits on its branch
  and closes the bead. It cannot push. `u` pushes the branch and opens a pull
  request with your own git and `gh` login.
- **The agent runs in a sandbox.** It can write only its worktree and the
  beads workspace, and it cannot read your home directory.
- **The agents run in tmux.** They continue to run when you quit `bdm`. The
  next start of `bdm` finds them again.
- **The project root has its own agents.** `P` starts an agent without a
  bead, for example to plan the work or to write beads. This agent has no
  sandbox, and it asks you before each action that needs a permission.
  In Claude Code, the skill `/bdm:harvest` of `bdm` commits, merges and
  purges the finished work of the other agents.

For one goal with many beads, you can opt in to a coordinated run: a project
agent proposes beads, or it starts the agents on the beads and checks their results, or it makes one reviewed proposal from
the finished beads. `bdm` pushes this proposal and opens a pull request only
when you authorize it at the start. You merge it. See [docs/delegation.md](docs/delegation.md).

## Install

You need:

- macOS or Linux. On Windows, use WSL2.
- [tmux](https://github.com/tmux/tmux) 3.2 or later.
- [`bd`](https://github.com/gastownhall/beads) 1.3.4 or later, and a beads
  workspace in the project (`bd init`).
- The CLI of your agent on the `PATH`, with a login: `claude`, `codex` or
  `opencode`.
- On Linux, [`bwrap`](https://github.com/containers/bubblewrap) and
  [`socat`](http://www.dest-unreach.org/socat/) for the sandbox.
- Rust 1.90 or later and a C compiler, to build `bdm`. The build compiles
  SQLite.
- Optional: the [GitHub CLI](https://github.com/cli/cli) `gh`, for pull
  requests.

Install `bdm`, then check your setup in a project with a beads workspace:

```sh
cargo install --git https://github.com/bbrh/beadmux --locked beadmux
bdm doctor   # checks bd, tmux, the sandbox, the agent CLIs and gh
```

[docs/configuration.md](docs/configuration.md#requirements-in-detail) gives
more about the requirements.

## Quick start

Go to your project and start `bdm`:

```sh
cd my-project
bdm
```

The demo above shows this flow:

1. Make a bead: press `+`. Or press `P` to start an agent in the project root, and ask it to
   create one. `Enter` types to the agent, and `Ctrl-q` goes back to the tree.
2. Select the bead, press `t`, then `Enter`. An agent starts on the bead
   in a new worktree. It does the work, commits it and closes the bead.
3. Follow the run: the right panel shows the agent. `W` shows the runs, and `i` what needs you.
4. Press `u` to push the branch of the bead and open a pull request.
5. Merge the pull request. In the demo, the project agent merges it with
   `gh`.
6. Press `D` on the bead agent, then `b`. `bdm` removes the worktree and the
   merged branch.

For a review and tests before you look at the work, select `Workflow` in the window of `t`. See
[docs/courses.md](docs/courses.md).

To try `bdm` without a project and without cost, run `scripts/demo.sh` in a
clone of this repository. It makes a demo workspace, a scripted agent and a
fake `gh`.

## Keys

These are the keys that you use most. Press `?` in `bdm` to see the next action
and these keys. `Tab` shows all keys, and a search finds each of them. Or read [docs/keys.md](docs/keys.md).

| Key | Action |
| --- | --- |
| `j` `k` | Move the selection |
| `t` | Open the start window of the selected bead. `Enter` starts an agent with the default values. With picked beads, `Enter` starts one agent on each picked bead. The window also starts a workflow, one check or a coordinated run, now or through the queue |
| `P` | Start an agent in the project root |
| `V` | Edit, preview and save the workflows for the selected bead or a Linear issue, or select one step. `r` simulates, `t` starts real work |
| `W` | Show the runs of the bead or the project: the steps, the agents, the reason of a wait, and the controls. `i` shows only what waits for you, and `Q` only the queue |
| `O` | Start a coordinator for the selected epic or the picked beads, or show the coordinated run |
| `Enter` | Type to the selected agent. `Ctrl-q` gives the keys back to `bdm` |
| `f` | Attach full screen to the agent. `Ctrl-b d` comes back |
| `Ctrl-z` | Show only the active panel on the full screen. `Ctrl-z` shows the two panels again |
| `Tab` | Show the bead details or the agent output |
| `+` `e` | Create or edit a bead |
| Space | Pick the selected bead, or remove it from the picked beads. `c` `m` `C` `o` then claim, change, close or reopen all picked beads, `t` starts an agent on each picked bead, `y` copies their ids, and `Esc` removes all beads from the picked beads |
| `u` | Push the branch of the agent and open a pull request |
| `T` | Open a terminal in the project root or in a worktree |
| `x` `r` `D` | Stop, resume or remove the agent |
| `/` | Filter the tree |
| `q` | Quit. The agents continue to run |

## Commands

```sh
bdm                          # open the TUI
bdm start <bead>             # start an agent on a bead, without the TUI
bdm start <bead> --preview   # show the plan and where the work stops, and start nothing
bdm start --next             # start an agent on the next ready bead
bdm workflow list            # list the workflows and the single steps that you can start
bdm workflow show <name>     # show the steps of one workflow
bdm start <bead> --workflow 'Local implementation'  # implement, review and test one bead on this machine
bdm start <bead> --step implement  # run one step alone. --simulate runs fake actions only
bdm start --linear <key> --step import-linear  # import one Linear issue as one bead
bdm review <number>          # start a review agent on an open pull request
bdm review --branch <branch> # start a review agent on a branch without a pull request
bdm ls                       # list the agents, their branches and their git state
bdm attach <bead|session>    # attach to an agent
bdm wait <bead|session>      # wait until an agent is idle, shows a dialog or exited
bdm result <bead|session>    # print the result file of a helper session
bdm send <bead|session> --file <file>  # send a prompt to an idle agent
bdm pr <bead|session>        # push the branch of an agent and open a pull request
bdm set <bead> --promote <stage>  # set where the finished work of a bead stops
bdm paths <bead|session>     # show the changes outside the expected paths of a bead
bdm promote <bead|session>   # take the finished work of an agent one step to "Finish at"
bdm prs [--json]             # list the open pull requests with their beads and agents
bdm decisions                # list the questions of agents that wait for your answer
bdm run list                 # list all work: agents, queue, workflows, coordinated runs
bdm run attention            # list what waits for you
bdm run status <run>         # show one run and its possible actions
bdm run pause <run>          # start nothing new (also: answer, approve, resume, retry, recover, take-over, remove)
bdm queue add <bead>         # start a bead later, when the machine has room. It takes --workflow and --step too
bdm queue list               # list the beads to start next, and why each one waits
bdm slots                    # show if the machine has room for one more agent
bdm heavy -- <command>       # run a build or a test in the one slot that all projects share
bdm capacity [--json]        # show the usage limits of Claude Code and Codex, and the agents that work
bdm recommend --type <type> --complexity <routine|complex>  # recommend one of your profiles for a task
bdm resources [--json]       # show the memory, swap, CPU and disk of the machine and the past OOM kills
bdm beads [--json]           # show the number of beads of each status
bdm usage                    # show which features you use: local counts, off by default
bdm delegate plan --epic <epic>       # opt-in: a project agent proposes beads, and you accept them
bdm delegate implement --epic <epic>  # opt-in: a project agent starts agents on the beads and checks their results
bdm delegate deliver         # opt-in: a project agent makes one reviewed proposal from the finished beads
bdm delegate status          # show the coordinated run of the project
bdm delegate recover         # show what is left of the run after a crash or a reboot, and what you can do
bdm doctor                   # check the setup
```

[docs/guide.md](docs/guide.md#commands) lists all commands and their options. `bdm --help` has the
short form. The older commands `bdm course ...` continue to work.

## The sandbox

A bead agent of Claude Code or Codex starts in a sandbox by default: Seatbelt
on macOS, bubblewrap on Linux.

- The agent can write only its worktree, the beads workspace and the
  `bead/*` branches.
- Its commands cannot read your home directory. They can read the project,
  your git configuration and the Rust tools.
- The agent gets a reduced environment, so the API keys and the tokens of
  your shell do not reach it.
- Claude Code asks you before a command connects to a network domain that
  is not in the setting `agent.sandbox_domains`. The commands of Codex get
  no network.
- The commands cannot connect to a service on your computer, for example a
  local database. On macOS, the setting `agent.sandbox_sockets` opens one
  Unix socket for Claude Code. See
  [Local services](docs/sandbox.md#local-services).
- A `.bdm.toml` or a `.claude/settings.json` in the repository cannot turn
  off or widen the sandbox.

OpenCode has no sandbox in `bdm`, so you must start it with `--no-sandbox`.

The sandbox has limits. For example, a build that you run in a worktree runs
the code of the agent on your computer. Read
[docs/sandbox.md](docs/sandbox.md) for all rules and limits. To run the
agents in your own VM or container, see
[the wrapper command](docs/sandbox.md#the-wrapper-command).

## Run bdm in an isolated machine

The sandbox does not fence a project session. It only starts with
[a lock](docs/sandbox.md#the-lock-of-a-project-session) that keeps the
project files read-only. An agent in the project root
runs as you, and can use each login of your computer. On a Mac with OrbStack,
the command `bdm-machine` puts all of `bdm` for one project into one isolated
machine: the tmux server, `bdm`, `bd` and all agents. See
[scripts/machine/README.md](scripts/machine/README.md).

## Select a project in a VM

`bdm-bridge` is a separate program for the computer with your terminal. It
shows the projects in your OrbStack machines and SSH hosts, and how many
agents wait in each one. It also shows the memory, CPU, swap and disk of each
machine, new OOM kills, and the usage limits of Claude Code and Codex, one time for
each account. `Enter` opens the `bdm` in the VM of the selected
project. The host needs no clone, no `bd` and no agent CLI.

```sh
cargo install --git https://github.com/bbrh/beadmux --locked beadmux-bridge
```

See [docs/bridge.md](docs/bridge.md). The automated tests use substitutes for
`orb` and `ssh`. The checks on a real Mac are open.

## Configuration

The global settings are in `config.toml`, in `~/.config/bdm` on Linux and in
`~/Library/Application Support/bdm` on macOS. A project can have a
`.bdm.toml` in its root, but the sandbox settings work only in the global
file. See [docs/configuration.md](docs/configuration.md).

A new worktree has only the files that git tracks. To copy other files into
each new worktree, list them in `.bdm.toml`. The agent can then read these
files, also in the sandbox:

```toml
[agent]
worktree_copy = [".env"]
```

## What beadmux does not do

- A web dashboard or a daemon. For remote access, connect with SSH and run
  `bdm` or `tmux attach` there.
- VMs or containers. Use [the wrapper command](docs/sandbox.md#the-wrapper-command)
  to run the agents in your own.
- Plugins.
- Edits of the dependencies of a bead. Use `bd dep`.
- Native Windows. Use WSL2.

## Documentation

- [docs/guide.md](docs/guide.md): all features, by task.
- [docs/keys.md](docs/keys.md): all keys, the mouse and the clipboard.
- [docs/courses.md](docs/courses.md): one issue from the start to a pull request with a
  workflow: examples, permissions and recovery.
- [docs/delegation.md](docs/delegation.md): a coordinated run for an epic or many beads.
- [docs/agents.md](docs/agents.md): Claude Code, Codex and OpenCode in `bdm`.
- [docs/capacity.md](docs/capacity.md): the usage limits of Claude Code and Codex.
- [docs/routing.md](docs/routing.md): the recommendation of a profile for a task.
- [docs/decisions.md](docs/decisions.md): the questions of the agents, and when an agent must ask.
- [docs/sandbox.md](docs/sandbox.md): the sandbox and the wrapper command.
- [docs/bridge.md](docs/bridge.md): `bdm-bridge`, the projects in your VMs on
  one screen.
- [docs/history.md](docs/history.md): the conversation history: past prompts
  and replies of the project, off by default.
- [docs/configuration.md](docs/configuration.md): the settings and `bd serve`.
- [docs/migrating-from-bdd.md](docs/migrating-from-bdd.md): the old name `bdd`.
- [ARCHITECTURE.md](ARCHITECTURE.md): the design.

## Credits

beadmux takes ideas from
[agent-of-empires](https://github.com/agent-of-empires/agent-of-empires):
agents in persistent tmux sessions, status from agent hooks and pane parsing,
attach and detach, and a dense terminal UI. beadmux is built on
[beads](https://github.com/gastownhall/beads). Both projects use the MIT
License. beadmux does not contain code from these projects.

## License

beadmux is licensed under the MIT License ([LICENSE-MIT](LICENSE-MIT)) or the
Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE)), at your
option.

Unless you state otherwise, any contribution that you intentionally submit
for inclusion in beadmux, as defined in the Apache-2.0 license, is dual
licensed as above, without any additional terms or conditions.

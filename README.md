# beadmux

[![CI](https://github.com/bbrh/beadmux/actions/workflows/ci.yml/badge.svg)](https://github.com/bbrh/beadmux/actions/workflows/ci.yml)

> **Alpha software.** beadmux is new and has few users. Commands, settings
> and file formats can change between commits, without a migration. Read
> [The sandbox of the bead agents](#the-sandbox-of-the-bead-agents) before
> you start agents on your own projects.

beadmux is a terminal UI for [beads](https://github.com/gastownhall/beads).
Its command is `bdm`. It shows the beads of a project as a tree, starts AI
coding agents on beads, and shows the live output of each agent next to the
bead that it works on.

beadmux is written in Rust and is inspired by
[agent-of-empires](https://github.com/agent-of-empires/agent-of-empires)
(aoe). It is not a clone. It takes the aoe model of agents in tmux sessions
with status detection, and builds it around one different idea: the unit of
work is a bead, not a free session. Every agent session belongs to one bead.
The one exception is a project session: an agent session in the project
root, without a bead, for work that you do with the agent directly. The
agent is Claude Code, Codex or OpenCode.

![beadmux with two agents on the beads of a demo project](docs/screenshot.png)

The screenshot shows the demo project of `scripts/demo.sh` with its fake
agent. `vhs docs/screenshot.tape` makes the screenshot again.

## The problem

beads gives coding agents a dependency graph of work items. aoe runs many
coding agents in tmux and shows the status of each agent. The two tools do not
know about each other:

- With aoe, the operator must remember which session works on which bead.
- With beads, the operator cannot see which beads have an agent, or what an
  agent does at this moment.

## The solution

`bdm` puts the work graph and the agents on one screen. The left panel shows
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
│ s start  ⏎ focus  x stop  c claim  C close  tab view  ? help                        bd ✓  tmux ✓ │
└──────────────────────────────────────────────────────────────────────────────────────────────────┘
```

Bead markers: `○` open, `◐` in progress, `⊘` blocked, `◌` deferred, `✓` closed.
Agent markers: `◌` starting, `●` running, `◆` waiting for input, `○` idle,
`✕` exited. The marker `◌` shows at once when you start an agent. A
collapsed parent shows the number of agents in its subtree. `±` after an
agent marker tells that a worktree of the bead has changes that are not
committed, or commits that are not merged into the base branch. A blinking
`↑` replaces `±` while `bdm` pushes the branch of the bead and opens its
pull request, until the list of pull requests loads again. A green `↑`
replaces `±` when open pull requests have all the work of the worktrees:
no changes that are not committed, and the head commit of each branch is
the head commit of an open pull request in the list. A new change or a new
commit gives `±` again.

## Features in version 1

- A tree of beads from the beads parent-child hierarchy. Each row shows the
  status, the priority, the id and the title. A bead with an open blocker shows
  as blocked.
- The tree shows the beads in three groups, with an empty line between them:
  the beads in progress, the newest agent first; the other open beads, by
  priority; and the closed beads, the oldest change first.
- An agent marker on each bead that has an agent. A collapsed parent shows a
  count of the agents below it.
- A right panel with two views:
  - **Details**: description, design, acceptance criteria, notes,
    dependencies and comments of the bead.
  - **Agent**: the live terminal output of the agent on the bead.
- Start a Claude Code agent on a bead with one key. The agent runs in its own
  tmux session. Before the start, `bdm` claims the bead. The first prompt
  gives the bead content, so the agent does not need to read the bead first.
- Agent status (starting, running, waiting, idle, exited) from Claude Code
  hooks. Pane parsing is the fallback.
- Type into an agent in the right panel, without a change of layout. `Enter`
  or a click on the agent gives the keyboard to the agent. `Ctrl-q` or a
  click on the tree gives it back to the tree.
- Attach full screen to the tmux session of an agent, and detach back to
  `bdm`.
- Agents continue to run when `bdm` exits. `bdm` finds them again at the next
  start.
- The tree updates when an agent or a person changes beads.

## Features in phase 2

- Bead actions in the UI: claim, change the status, close with a reason, and
  reopen.
- Create a bead in the UI (`+`). The form fills the screen above the status
  bar. The title is at the top. The left column has the description, the
  design, the acceptance criteria and the notes. The right column has the
  type, the priority, the parent, the assignee and the labels. A narrow
  terminal shows the right column below the text fields. The parent is the
  selected bead when it is an epic, else the parent of the selected bead.
  `bdm` selects the new bead in the tree.
- Edit a bead in the UI (`e`). The same form shows all these fields of the
  selected bead. The parent choices are no parent, the current parent, and
  the parents of the current parent up to the root. `bdm` sends only the
  changed fields to `bd update`.
- A long text in the editor (`Ctrl-g`). In a text field of the left column
  of the bead form, `Ctrl-g` opens the text in the editor. When the editor
  closes, the text of the file replaces the text of the field, and the form
  stays open. The editor is `$VISUAL`, else `$EDITOR`, else the setting
  `ui.editor`, else `vi`. `bdm` runs it as git does, with
  `sh -c '<editor> "$1"'`, so a value with arguments, for example
  `code --wait`, works. The editor must wait until you close the file. Only
  the global configuration file can set `ui.editor`.
- A project session: a Claude Code session in the project root, without a
  bead (`P`, or `bdm start --project`). It gets no prompt and never has a
  worktree. It does not use the settings `agents.<id>.args` and
  `agents.<id>.permission_mode`, and it starts with the permission mode
  `default`. Thus the agent always asks for permissions. The section
  `⌂ Project root` above the beads shows one row for each project session.
  Without a project session, the section shows the row
  `+ Start an agent in the project root`: `Enter` or `s` on this row starts
  one. The rows of the section:

  ```text
  ⌂ Project root · main · 3 changed
    ○ Worktrees and sandboxing for new agents   Idle     4m
    ◆ claude · started 09:12                    Waiting 12m
  ```

  The title row shows the branch of the project root and the number of
  files with changes that are not committed, the untracked files included.
  A session row shows the status glyph, the label, the status, and the time
  since the last activity of the agent. The label is the pane title that
  the agent sets, for example the task title of Claude Code, without the
  status glyph of the agent. Without a pane title, the label is the agent
  and the start time in local time. In a narrow tree, the rows hide the
  time first. The Agent view shows the pane title after the status, also
  for a bead session. The tmux session name stays in the Agent view.
- A project summary. The title row `⌂ Project root` is a row of its own:
  `g`, `Home`, and `k` on the first row below the title row select it. `j`
  on the title row selects the first session row, or the start row. When the title
  row is selected, the right panel shows the project summary. On a session
  row of the section, `Tab` changes the right panel between the agent and
  the summary. In the narrow layout, `Enter` on the title row opens the
  right panel. The summary is read-only, and `PgUp` `PgDn` scroll it. It has
  these sections:

  ```text
  Path       root ~/demo · beads ~/demo/.beads · backend bd CLI (bd)
  Git        top level, remotes, branch, upstream (ahead and behind),
             files (changed, staged, untracked), last commit, lines (+ −)
  Agents     ● 1 Running · ◆ 1 Waiting · ○ 1 Idle · ✕ 0 Exited, then one
             line for each live session: bead or project root, agent,
             status, age
  Sandboxes  sandbox setting, extra paths and domains, wrapper, then one
             line for each live session: sandbox, no sandbox or unknown,
             and the wrapper of the session
  Worktrees  each worktree in the worktree directory: name, branch,
             live, exited or no session, and the git state
  ```

  `bdm` reads the git data when the summary opens, and again each 5
  seconds while it is open. git runs without optional locks and with a time
  limit. A git error shows as a line in its section, and the other sections
  stay. The remote URLs show without the user name and the password or
  token. The worktree list comes from `git worktree list`, so it also shows
  the worktrees without a session record. The worktrees with work come
  first.
- A git worktree for each new bead agent session, with its own branch
  `bead/<id>`. Thus two agents do not change the same files. The `w` key and
  `bdm start --no-worktree` start an agent in the project root. The setting
  `agent.worktree = false` stops the worktrees. When the project is not in a
  git repository, the agent runs in the project root and `bdm` shows a
  warning. A project session never has a worktree. The worktrees are in
  `.bdm/worktrees/` below the git top level, and git ignores this directory.
  The setting `agent.worktree_dir` selects another directory, for example a
  directory next to the project. A symbolic link in the repository cannot
  move a relative worktree directory outside the repository or into `.git`:
  `bdm` then refuses the start. Stop and resume keep the worktree. The `D`
  key and `bdm remove` remove the worktree and the record of an exited
  agent after a confirmation, with `git worktree remove` without `--force`.
  git keeps a worktree with changes or untracked files, and `bdm` shows the
  message of git. The branch stays, unless you ask `bdm` to delete it with
  `git branch -d` (never `-D`). When git refuses the branch of a squash
  merge, `bdm` deletes the branch only when the head of a merged pull
  request has the branch head (see below). The terminals in the worktree
  stop after the removal. `bdm` never removes a worktree on its own. For an
  exited agent without a worktree, for example a project session, `D` and
  `bdm remove` remove only the record, and the files do not change.
- The git state of each worktree, also after the agent exits. The Agent view
  shows it after the branch, for example
  `bead/x.1 · 3 changed · 2 not in main · bdm-x_1`. `changed` counts the
  changed files and the untracked files. `not in main` counts the commits of
  the branch that are not merged into the base branch. A clean and merged
  worktree shows no count. The tree shows `±` on the bead, and `bdm ls` shows the
  columns CHANGED and UNMERGED. The base branch is the setting
  `agent.base_branch`, else the branch of the main worktree. `bdm` checks the
  worktrees every 5 seconds, and when an agent becomes idle or exits. A
  missing worktree shows `git state unknown`. The changes in the work tree
  of a git submodule do not count. A squash merge or a rebase merge, for
  example on GitHub, makes new commits. So a commit also counts as merged
  when the base branch has a commit with the same change, or when it is in
  the head of one of the last 100 pull requests that were merged into the
  base branch (`gh pr list --state merged`: in the TUI at most one call
  each minute, in `bdm ls` and `bdm pr` one call for each run).
  A commit after the merge counts again. Without `gh`, and with
  `ui.pull_requests = "off"`, the commits of a squash merge stay in the
  count. `git branch -d` refuses the branch after a squash merge. Then the
  removal (`D`, `bdm remove --delete-branch`) deletes the branch with
  `git update-ref -d` when the head of a merged pull request has the branch
  head. Without `gh`, the branch stays. See ARCHITECTURE 8.9.
- More than one agent session on a bead. `[` and `]` select the session.
  A bead with more than one agent session, or with an agent session and a
  terminal, is a group: each agent session has a row below the bead row,
  above the terminal rows and the child beads:

  ```
  ▾ ◐ P2 bdtest-hkd.2  Session store       ◆×2
      ● claude · Implement the session store
      ◆ codex · started 09:12
      $ node
      ○ P2 bdtest-hkd.5  Session expiry
  ```

  The row shows the status glyph, the agent and the pane title of the
  agent, or else the start time. Select the row to see the agent in the
  right panel. `Enter`, `f`, `x`, `r`, `D` and `u` act on the agent of the
  row. The bead row keeps its own selected session. See ARCHITECTURE 9.5.
- Start an agent on the next ready bead (`S`, or `bdm start --next`). `bdm`
  skips epics, beads with an assignee and beads with a live agent.
- A desktop notification when an agent waits for input (setting
  `ui.desktop_notify`, macOS and Linux).
- A separate configuration for the tmux server of `bdm`, so your
  `~/.tmux.conf` cannot change the agent panes (setting `tmux.user_config`).
- The time of the last change of each bead, at the right side of its row.
  `bd 5m` shows a change of the bead record. `ag 2h` shows the last hook
  event of an agent session on the bead. The newer change wins. The age is
  in minutes, hours or days. When the tree panel is too narrow for the
  titles, the tree hides the times.

## Features in phase 3

- The Agent view follows the agent through tmux control mode and a copy of
  its screen. The output of the agent shows at once, and `bdm` runs no
  tmux command for the Agent view while the agent writes nothing. The
  setting `tmux.control_mode = false` goes back to a capture of the pane
  every 100 ms.
- Codex and OpenCode agents, next to Claude Code. `bdm start <id> --agent
  <id>` and the `t` key select the agent of one start. See "Supported
  agents".
- When the `bd` events journal is on, `bdm` loads only the changed beads
  after a change. See "The events journal and the `bd serve` backend".
- An optional backend that sends HTTP requests to `bd serve` instead of
  running the `bd` CLI.
- A commit permission in the prompt of a task. The agent commits its work
  on the session branch `bead/<id>` without a question, then closes the
  bead. Before the first commit, the agent checks the branch. On another
  branch, for example in a session in the project root (`w`), the agent asks
  you before a commit. Before a commit, the agent runs the quality gates of
  the repository, and it adds only the files of the work. The agent does not
  push and does not merge into another branch. The setting
  `agents.<id>.prompt` replaces the prompt, also in `.bdm.toml`. See
  ARCHITECTURE 8.4.
- An epic prompt. A start on an epic (`s` in the TUI, or `bdm start <epic
  id>`) gives the agent the epic prompt instead of the prompt of a task.
  Claude Code then works as a coordinator: it claims each child, starts one
  subagent for each child, and closes the epic after the last child. Each
  subagent makes one commit on the session branch and closes its child. The
  coordinator adds the comment `<child id> <title>: committed <hash>` to the
  epic for each child. It runs subagents at the same time only for children
  that change different files and do not depend on each other. When a child
  is not clear, the coordinator asks you in its session. Codex and OpenCode
  do the children one at a time, each with a claim, a commit and a close.
  The setting `agents.<id>.epic_prompt` replaces the epic prompt, also in
  `.bdm.toml`. See ARCHITECTURE 8.4.
- Terminals in the project root and in the worktrees (`T`), for example
  to run the web server of a worktree. A menu shows the project root and
  each worktree from `git worktree list`, with its branch. `Enter` starts a
  shell in the tmux server of `bdm`. The terminal has a row in the tree:
  below the bead of its worktree, or in the section `⌂ Project root`. The
  row shows the program that runs in it, for example `$ node`. Select the
  row to see the live output in the right panel. `Enter` gives the
  keyboard to the terminal, `f` attaches full screen, and `x` stops it.
  You can start more than one terminal in a directory. A terminal stays
  when you leave it or quit `bdm`, until its shell exits. `D` stops the
  terminals of the worktree that it removes. In the menu, `w` opens the
  directory in a window outside `bdm` instead: a new window in your tmux
  when `bdm` runs inside tmux, else the program of the setting
  `ui.terminal_command`. See ARCHITECTURE 8.14.
- A pull request of a session branch (`u`, or `bdm pr`). The agent does not
  push: `bdm` pushes the branch on the host with your git and `gh` login.
  The sandbox and the prompt of the agent stay the same, so the agent gets
  no access to the git host and no token. `u` opens a menu of base
  branches: first the base branch, then the local branches, then the
  branches of `origin`. `bdm` refuses a branch without commits that are not
  in the base branch. For changes that are not committed, the TUI asks for
  a confirmation and `bdm pr` writes a warning: the pull request does not
  contain them. `bdm` runs `git push -u origin <branch>` in the project
  root. When the branch has an open pull request, the push updates it and
  `bdm` makes no second pull request. Else `gh pr create` opens a pull
  request with the title of the bead. The body has the bead id, the
  description of the bead and the commit subjects. `bdm` shows the URL and
  adds the comment `PR: <url>` to the bead with `bd comments add`. The tree
  shows a blinking `↑` on the bead from `u` until the list of pull requests
  loads again, then a green `↑` while the pull request has all the work of
  the worktree. See ARCHITECTURE 8.15.
- The section `Pull requests` below `⌂ Project root` lists the open pull
  requests of the repository: by default your pull requests (`gh pr list
  --author @me`), and with `M` the pull requests of all authors. Each row
  shows the checks (`✓` passing, `✕` failing, `◌` pending), the number, the
  title, `draft` or the review decision, and the age of the last change.
  A pull request of a session branch (`bead/<id>` or `bead/<id>-<n>`) also
  has a row below its bead. A closed bead with an open pull request stays
  in the tree. Select a row to see the branches, the author, the checks
  and the URL in the right panel. `h` `l` and space on the section hide or
  show its rows. `bdm` loads the list at the start, every 60 seconds, after
  `u` and on `R`. Without `gh`, and in a repository without a GitHub
  remote, there is no list. Set `ui.pull_requests = "off"` to remove the
  list and the calls of `gh`. Without a list, the section does not show,
  but a pull request with review agents still shows its rows (see below).
  See ARCHITECTURE 8.16.
- Review agents on a pull request: `s` on a pull request row starts an
  agent that reviews the pull request, and `t` selects the agent first.
  Each review agent runs in its own new worktree with the head commit of
  the pull request checked out, without a branch. `bdm` fetches
  `refs/pull/<n>/head` from `origin` when the repository does not have the
  commit. The agent writes its findings to a comment on the bead of the
  pull request, or to its terminal when the pull request has no bead. It
  does not change the files, commit, push or write to the pull request.
  The review agents of a pull request have a mark on its row, and the
  agent keys (`⏎`, `x`, `r`, `D`, `[` `]`) work on them. `n` `N` also go
  to a waiting review agent. When the pull request closes, or `M` removes
  it from the list, its rows stay as `#<n> not in the list` until `D`
  removes its last review agent. The setting
  `agents.<id>.review_prompt` replaces the review prompt. See ARCHITECTURE
  8.17.

## Supported agents

| Agent | Id | Checked version | Status from | Resume (`r`, `bdm resume`) |
| --- | --- | --- | --- | --- |
| Claude Code | `claude` | 2.1.336 | Hooks, then pane parsing | The same conversation (`claude --resume <id>`) |
| Codex | `codex` | codex-cli 0.170.0 | Pane parsing | The newest Codex session of the working directory (`codex resume --last`) |
| OpenCode | `opencode` | 1.18.3 | Pane parsing | The same conversation (`opencode --session <id>`) |

- The setting `agent.default` selects the agent of `s`, `w`, `S`, `P` and
  `bdm start`. The default is `claude`. `bdm start --agent <id>` and the `t`
  key in the TUI select the agent of one start.
- Codex gets the system prompt of `bdm` as `developer_instructions`. The
  setting `agents.codex.permission_mode` is the Codex sandbox mode
  (`read-only`, `workspace-write` or `danger-full-access`). A project session
  of Codex gets `workspace-write`. A sandboxed bead session refuses each
  mode, because the sandbox of `bdm` replaces it.
- OpenCode gets the bead prompt with `--prompt`. OpenCode has no flag for a
  system prompt or a permission mode, so `bdm` gives none.
- Claude Code and Codex have a sandbox in `bdm`. OpenCode has no sandbox,
  so a bead start of OpenCode needs `--no-sandbox` or
  `agent.sandbox = false`. See "The sandbox of the bead agents".
- Codex and OpenCode make their own session id after the start, so `bdm`
  cannot give a session id. Two Codex sessions in the same directory, for
  example two project sessions, share `resume --last`: a resume can open the
  conversation of the other session.
- `bdm` finds the OpenCode session id with
  `opencode session list --format json`: the session that OpenCode made in
  the working directory of the agent session during its run. The TUI looks
  for it while the agent runs. A resume looks for it again when the record
  does not have it. `bdm ls --json` shows it as `agent_session_id`. OpenCode
  makes a session only when it gets the first prompt, so a project session
  that got no prompt cannot resume.
- Codex has hooks, but each new hook needs a review in the Codex screen, and
  the review writes to `~/.codex/config.toml`. Thus `bdm` uses no Codex
  hooks. The status of Codex and OpenCode comes from pane parsing only, so a
  status change can take up to one second longer.

## The sandbox of the bead agents

A bead agent of Claude Code or Codex starts in the sandbox of the agent by
default: Seatbelt on macOS, bubblewrap on Linux. The sandbox prevents damage
to the host and keeps the secrets in your home directory from the agent. You
keep the tmux panes, the `bead/<id>` branches and the review on the host.
This section tells the rules for Claude Code. "The sandbox of Codex" tells
the differences for Codex.

- The Bash commands of the agent can write only these paths:
  - The working directory of the session, for example its worktree.
  - The workspace `.beads`, but not its `config.yaml`, `metadata.json` and
    `.env`.
  - Its own Dolt root `<data>/sessions/<name>/dolt` (`DOLT_ROOT_PATH`). The
    embedded Dolt of `bd` writes its global configuration there, and not in
    `~/.dolt`.
  - The git objects, the branches `bead/*` and the administrative directory
    of the worktree. The agent cannot move other branches, for example
    `main`, and cannot change the git configuration or the git hooks.
  - For a session in the project root (`w`, `--no-worktree`): the git
    directory, but not its `config`, `commondir`, `hooks`, `worktrees`,
    `modules` and `info`. This agent commits to the current branch, so it
    can move all branches. It cannot write the worktrees of other sessions,
    the `.claude` directory and `.mcp.json` of the project.
- The Bash commands cannot read the home directory. They can read the
  project, `~/.gitconfig`, `~/.config/git`, `~/.cargo` and `~/.rustup`. A
  program below the home directory, for example in `~/.local/bin` or
  `~/.nvm`, needs the setting `agent.sandbox_read`.
- The file tools of Claude Code (Read, Edit, Write) read and write only in
  the working directory, in each permission mode. `/add-dir` in the session
  does not add a directory for the file tools. The agent can read the other
  paths of the sandbox with Bash commands. A Bash command cannot write the
  Claude Code settings files `.claude/settings.json` and
  `.claude/settings.local.json`, also not in the worktree.
- Claude Code starts with `--setting-sources user --strict-mcp-config`.
  Thus a `.claude/settings.json` in the repository cannot widen the
  sandbox, and a hook of the project cannot run a script that the agent
  changed. The agent does not get these parts of the project:
  - the settings, the permission rules, the hooks and the plugins of
    `.claude/settings.json` and `.claude/settings.local.json`;
  - the MCP servers of `.mcp.json`, and also the MCP servers of your user,
    of the plugins and of claude.ai;
  - the instructions of `CLAUDE.md`, `.claude/CLAUDE.md`, `CLAUDE.local.md`
    and `.claude/rules/`;
  - the skills, the commands and the subagents of `.claude/`.

  The agent still gets your user settings, `~/.claude/CLAUDE.md`, your
  skills and plugins, and the hooks of `bdm`. When the agent needs the
  project instructions, add a line such as "Read CLAUDE.md first." to
  `agents.claude.prompt`. A project session and `--no-sandbox` load all of
  these parts.
- The Bash commands can connect without a question only to the network
  domains of the setting `agent.sandbox_domains`. The default is no domain.
  A connection to another domain shows a question in the pane, and the
  agent waits for you. "Yes, and don't ask again" writes the domain to the
  Claude Code settings of your user, for all projects. Claude Code itself
  reaches its API.
- The agent gets a reduced environment: `PATH`, `HOME`, `USER`, `LOGNAME`,
  `SHELL`, `TERM`, `COLORTERM`, `LANG`, `TMPDIR`, `TZ`, the `LC_*` variables,
  the variables of `bdm`, and the names of the setting `agent.sandbox_env`.
  Thus the API keys and the tokens in the environment of the tmux server do
  not reach the agent. The tmux pane runs `bdm agent-exec`, and this command
  sets the environment and starts the agent.
- A sandboxed start refuses `agents.claude.permission_mode =
  "bypassPermissions"` and the arguments `--dangerously-skip-permissions`
  and `--allow-dangerously-skip-permissions`. These settings turn off the
  permission checks, for example the network question. Claude Code also
  turns off the bypass mode in the session. A sandboxed start also refuses
  `--setting-sources` in `agents.claude.args`, because the sandbox gives
  this argument.
- OpenCode has no sandbox in `bdm`. A bead start of OpenCode fails before
  the claim, with a message. Start it with `--no-sandbox`, or set
  `agent.sandbox = false`.
- A project session never has a sandbox. It always asks for permissions.
- `--no-sandbox` (for example `bdm --no-sandbox` for the TUI, or `bdm start
  <id> --no-sandbox`) and the setting `agent.sandbox = false` turn off the
  sandbox. A project file `.bdm.toml` can turn on the sandbox, but cannot
  turn it off, and cannot set the other `agent.sandbox_*` keys.
- `bdm doctor` shows the sandbox program, and `(no sandbox)` for an agent
  without a sandbox. A note names the files of the project that a
  sandboxed session of Claude Code does not load.

The sandbox settings are in the global file only:

```toml
[agent]
sandbox = true         # false: bead agents start without the sandbox (also --no-sandbox)
sandbox_write = []     # more paths that the agent can write: absolute, or below ~/, for example "~/.cache/sccache"
sandbox_read = []      # more paths below the home directory that the agent can read, for example "~/.nvm"
sandbox_domains = []   # network domains for the Bash commands of Claude Code, for example "crates.io", "github.com"
sandbox_env = []       # more environment variables that the agent gets, for example "ANTHROPIC_API_KEY"
sandbox_sockets = []   # Unix sockets that the Bash commands can connect to, on macOS only, for example "/opt/dolt/dolt.sock"
sandbox_local_ports = false  # true: in the bd server mode with a local port, the Bash commands can connect to all local ports
wrapper = []           # a command before each bead agent, for example ["limactl", "shell", "myvm", "--"] (see "The wrapper command")
```

Limits:

- The sandbox of Claude Code fences only the Bash tool and its child
  processes. The permission rules of Claude Code fence the file tools.
- Claude Code still loads your user settings. They can widen the sandbox,
  and their hooks, status line command and plugins run outside the
  sandbox. When a command there runs a script of the repository, the agent
  can change that script in its worktree, and the next hook runs the
  changed script on the host.
- An MCP server of `--mcp-config` in `agents.claude.args` runs outside the
  sandbox. Give `--mcp-config` an absolute path to a file that the agent
  cannot write. A relative path points into the worktree.
- The worktree contains what the agent wrote. A git command, a build or a
  test that you run there on the host can run code of the agent, for
  example a `build.rs`, or a git configuration that a `.git` file of the
  agent points to, in a directory that the agent made. Review the work
  without such commands, or run them in a sandbox. A session in the project
  root gives the agent the main checkout and its git directory, so use a
  worktree for work that you do not trust. A terminal of `T` runs on the
  host without a sandbox, so this limit also applies to it. A web server
  or a build in a terminal of a worktree runs the code of the agent.
- The agent can read the full project, also the other worktrees in
  `.bdm/worktrees/`. It can write to the `bead/*` branches of other
  sessions.
- In the `bd` server mode, `bd` connects to its Dolt server, and the
  sandbox blocks this connection without a rule. Without a rule, a
  sandboxed start stops with an error, and `bdm doctor` shows a warning.
  `bdm` reads the server from `.beads/metadata.json`. This file comes from
  the repository, so only the global file can open a connection:
  - A Unix socket, on macOS only: add the path of the socket to
    `agent.sandbox_sockets`. Then the Bash commands of Claude Code can
    connect to this one socket. `bd` does not start a server for a socket,
    so start `dolt sql-server --socket <path>` first. Then make the
    workspace with `bd init --server --server-socket <path>`. Put the
    socket in a directory that the agent cannot write, so not in `.beads`
    or in a worktree.
  - A local port, on macOS only: set `agent.sandbox_local_ports = true` in
    the global file. The sandbox of Claude Code cannot open one port, so
    this setting lets the Bash commands connect to all local ports and
    listen on them, in each project in the server mode with a local port.
    `bdm doctor` shows a warning.
  - On Linux, a Dolt server on another machine, or Codex: start with
    `--no-sandbox`.
  - A Dolt server with a password: add `BEADS_DOLT_PASSWORD` to
    `agent.sandbox_env`. The sandbox denies reads of the home directory, so
    `bd` of the agent cannot read `~/.config/beads/credentials`. The agent
    can then read the password, for example the root password of the
    server.

### The sandbox of Codex

A sandboxed Codex session gets a Codex permission profile with the name
`beadmux`. The profile has the same write and read paths as the sandbox of
Claude Code. These are the differences:

- The sandbox fences the commands and the file edits of Codex.
- The commands can also write the temporary directories (`$TMPDIR` and
  `/tmp`). They cannot write the `.codex`, `.agents` and `.aws` directories
  of the working directory.
- The commands have no network. `agent.sandbox_domains` has no effect on
  Codex, and Codex does not ask about a connection. Codex itself reaches its
  API.
- Codex asks no approval questions (`--ask-for-approval never`). A command
  that the sandbox blocks fails, and Codex cannot run it outside the
  sandbox.
- Codex does not load the `.codex/` configuration, hooks and rules of the
  project: `bdm` marks the working directory as untrusted for this session
  only. A trusted project configuration can widen the sandbox and add MCP
  servers. The `AGENTS.md` files still load.
- Because the directory is untrusted, Codex shows a "Folder access" dialog
  at each sandboxed start and resume. Attach to the session and select
  "1. Open restricted". Codex does not run the start prompt before you
  answer. Do not type a prompt into the dialog, because the text can select
  choice 2.
- Codex cannot allow only the metadata of a denied directory, and git
  needs the metadata of each parent directory of the working directory.
  Thus `bdm` does not deny the home directory itself. It denies each entry
  of each parent directory of the working directory below the home
  directory, also hidden files such as `~/.zshrc`, except the next
  directory on the path and the read and write paths. The commands can
  see the names in these parent directories (`ls ~` works), but cannot
  read or write their contents.
- Codex runs without its shared background server (`--no-daemon`). That
  server has the full environment of the shell that started it.
- The agent gets `CODEX_HOME` next to the reduced environment, so Codex
  finds its login. An API key in the environment, for example
  `OPENAI_API_KEY` or `CODEX_API_KEY`, needs the setting
  `agent.sandbox_env`.
- A sandboxed start refuses each `agents.codex.permission_mode`: the Codex
  sandbox modes ignore the permission profile. It also refuses the
  arguments `--dangerously-bypass-approvals-and-sandbox` (`--yolo`),
  `--approve-for-me`, `--sandbox` (`-s`), `--ask-for-approval` (`-a`),
  `--add-dir`, `--cd` (`-C`), `--worktree`, `--remote` and
  `--dangerously-bypass-hook-trust`, and a `-c` argument that sets
  `sandbox_mode`, `sandbox_workspace_write`, `default_permissions`,
  `permissions`, `projects`, `approval_policy` or
  `features.network_proxy`.
- A sandboxed start refuses the network proxy of Codex, an experimental
  feature: `--enable network_proxy`, `--enable=network_proxy` and
  `-c features.network_proxy=true`. It also refuses each
  `-c features={...}`, because the table can contain the feature. Use
  `--enable`, `--disable` or `-c features.<name>=<value>` for the other
  features.
- Do not put `--no-daemon` in `agents.codex.args`. The sandbox adds it, and
  Codex refuses a flag that occurs two times.

Limits of the sandbox of Codex:

- The permission profiles are a beta feature of Codex 0.170. A new version
  of Codex can change them.
- Codex runs MCP servers, hooks and its other tools outside the sandbox.
  The configuration of your user (`~/.codex/config.toml` and
  `$CODEX_HOME/<name>.config.toml` for `--profile`) still loads, and it can
  change the profile `beadmux`.
- `bdm` cannot see `network_proxy = true` in the `[features]` table of
  your Codex configuration or of a profile file. A sandboxed session then
  gets the network proxy. `codex features list` shows the state of the
  feature.
- The commands can read `CODEX_HOME` when it is outside the home directory,
  for example the login in `auth.json`. Keep `CODEX_HOME` below the home
  directory.
- The commands can see the names of the files and directories in each
  parent directory of the working directory below the home directory.
- `bdm` lists these parent directories at each start and resume. A file
  or directory that you make there after the start is not denied until
  the next resume. A parent directory with many entries makes a long
  profile.
- `bdm` always denies these credential paths, also when they do not exist
  at the start: `~/.ssh`, `~/.aws`, `~/.netrc`, `~/.docker`, `~/.kube`,
  `~/.gnupg`, `~/.config/gh`, `~/.npmrc`, `~/.pypirc`,
  `~/.git-credentials`, `~/.config/gcloud` and `~/.azure`. `bdm` does not
  deny a credential path that is a read or write path or that contains the
  working directory.
- The commands can write `$TMPDIR` and `/tmp`, so a project in one of these
  directories has no write protection.

## The wrapper command

`bdm` does not make a VM or a container. You can run each bead agent in an
environment that you own, for example a Lima VM, a Docker container or a
devcontainer. Set a wrapper command in the global configuration file:

```toml
[agent]
wrapper = ["limactl", "shell", "myvm", "--"]
# wrapper = ["docker", "exec", "-it", "agents", "--"]
# The absolute path of bdm inside the wrapper. Default: the path on the host.
wrapper_bdm = "/usr/local/bin/bdm"
```

The tmux pane of a bead agent then runs:

```text
limactl shell myvm -- /usr/local/bin/bdm agent-exec --plan <data dir>/sessions/<name>/plan.json
```

The wrapper environment must give these:

- The working directory of the session (the worktree, or the project root)
  at the same path as on the host. Use a shared folder.
- The workspace (`.beads`), the data directory of `bdm` with the plan file
  and the settings file, and the configuration directory, at the same paths.
  The data directory must be writable: the hooks write the status there.
- `bdm` at the path `agent.wrapper_bdm` (default: the same path as on the
  host). Inside the wrapper, `agent-exec` and the hook commands run `bdm`
  from this absolute path, never by name from the `PATH`. The agent must
  not be able to write this file: the agent runs the hook commands outside
  its sandbox.
- A `bd` that reaches the workspace, for example through a Dolt server.
- The agent CLI and its login.

Rules and limits:

- Only the global file sets `agent.wrapper` and `agent.wrapper_bdm`. `bdm`
  ignores them in `.bdm.toml`, with a warning.
- `agent.wrapper_bdm` must be an absolute path. `bdm` refuses the start
  when the path is in the working directory or in a write path of the
  sandbox.
- `bdm start --no-wrapper <bead>` starts one bead agent without the
  wrapper.
- Project sessions never use the wrapper.
- No bead text goes through the wrapper. The bead text is only in the plan
  file. A wrapped session always runs through `bdm agent-exec`, also with
  `--no-sandbox`, so the agent gets the reduced environment.
- The session record keeps the wrapper of the start. A resume uses that
  wrapper, also when you change the setting. When the record does not know
  the wrapper (a session that `bdm` found in tmux without a record, or a
  record of an older `bdm`), a resume uses the current `agent.wrapper`. A
  resume never removes the wrapper.
- The sandbox of the agent stays on inside the wrapper. On Linux, the
  Claude Code sandbox needs bubblewrap with user namespaces. On Ubuntu
  24.04, bwrap needs an AppArmor profile, else it fails with
  `bwrap: setting up uid map: Permission denied`. You must configure this.
- `bdm` does not check the isolation of the wrapper. The network rules and
  the credentials of the wrapper environment are your job.
- A stop kills the tmux pane. A process in the wrapper environment can
  continue. `limactl shell` ends with its ssh session. `docker exec` can
  leave a process in the container.

## Not in version 1

- A web dashboard or a daemon. For remote access, connect with SSH and run
  `bdm` or `tmux attach` there.
- Containers or virtual machines. `bdm` does not make a VM. A wrapper
  command of the operator will start the agent (bdd-gyn.16).
- Plugins.
- Edits of the design, the acceptance criteria, the notes, the labels and the
  dependencies in `bdm`. Use `bd edit` or `bd update`.
- Native Windows. Use WSL2.

## Requirements

- macOS or Linux. The development and the manual tests are on macOS 26.
  Linux is tested only in CI (`ubuntu-latest`).
- tmux 3.2 or later.
- `bd` (beads) 1.3.4 or later, with a workspace in the project (`bd init`).
  Older versions from 1.0 work without the events journal and the
  `bd serve` backend. The contract tests ran with `bd` 1.0.5 and `bd` 1.3.4.
  For more than five busy agents, use the server mode (`bd init --server`)
  and set `beads.reload_interval_secs = 2`
  ([ARCHITECTURE.md](ARCHITECTURE.md) 7.2).
- The CLI of each agent that you use on the `PATH`: Claude Code (`claude`,
  the default), Codex (`codex`) or OpenCode (`opencode`). Log in to the agent
  before you start it in `bdm`.
- On Linux, `bwrap` (bubblewrap) and `socat` for the sandbox of Claude Code,
  and `bwrap` for the sandbox of Codex. macOS has the sandbox program
  `sandbox-exec`.
- For Shift-Enter in the live focus and in the bead form: a terminal with the
  kitty keyboard protocol (kitty, Ghostty, WezTerm, or iTerm2 with the
  protocol on). In other terminals, Shift-Enter is `Enter`. When `bdm` runs
  inside your own tmux, add `set -s extended-keys always` and
  `set -s extended-keys-format csi-u` to `~/.tmux.conf`. These settings
  change the keys of all programs in that tmux server.
- Optional: the GitHub CLI `gh`, for `bdm pr` and the `u` key. Log in with
  `gh auth login`, and give the repository a remote `origin`. `bdm doctor`
  shows `gh` and its login, and a missing `gh` gives only a warning.
- Rust 1.90 or later to build `bdm`.

## Install

Install the binary `bdm` from the repository:

```sh
cargo install --git https://github.com/bbrh/beadmux --locked beadmux
```

Or install it from a clone:

```sh
git clone https://github.com/bbrh/beadmux
cd beadmux
cargo install --path crates/beadmux --locked
```

Then run `bdm doctor` in a project with a beads workspace. It checks `bd`,
tmux, the sandbox, the CLI of each agent and `gh`.

## Usage

```bash
bdm                             # Open the TUI for the beads workspace of the current directory
bdm start <bead-id>             # Start a Claude Code agent on a bead in a new git worktree, without the TUI
bdm start <bead-id> --no-worktree  # Start the agent in the project root (--worktree: always a worktree)
bdm start <bead-id> --another   # Start one more agent on a bead that has a live agent
bdm start <bead-id> --agent codex  # Start a different agent: claude, codex or opencode (setting agent.default)
bdm start <bead-id> --no-sandbox   # Start the agent without the sandbox (setting agent.sandbox)
bdm start --next                # Start an agent on the next ready bead
bdm start --project             # Start a project session: the project root, no bead
bdm ls                          # List the agent sessions, their branches, the git state of their worktrees and their status
bdm attach <bead-id|session>    # Attach to the tmux session of an agent
bdm stop <bead-id|session>      # Stop an agent
bdm resume <bead-id|session>    # Resume an agent that exited
bdm remove <bead-id|session>    # Remove an exited agent: its record and its worktree (alias rm)
bdm remove <bead-id|session> --delete-branch --yes  # Also delete its branch, without a question
bdm pr <bead-id|session>        # Push the branch of an agent and open a pull request with gh
bdm pr <bead-id|session> --base release  # Open the pull request to another base branch
bdm doctor                      # Check bd, tmux, the sandbox, the CLI of each agent definition and gh
```

When a bead has more than one live agent, give the session name. `bdm ls`
shows the session names. For a project session, always give the session
name, for example `bdm attach bdm-root-myapp`.

Settings are in `config.toml` in the `bdm` config directory
(`~/.config/bdm` on Linux, `~/Library/Application Support/bdm` on macOS).
[ARCHITECTURE.md](ARCHITECTURE.md) section 11 lists all settings. The
phase 2 and phase 3 settings:

```toml
[tmux]
user_config = false     # true: the bdm tmux server reads ~/.tmux.conf
control_mode = true     # false: the Agent view captures the pane every 100 ms, not through tmux control mode

[agent]
worktree = true         # false: new bead agent sessions run in the project root
worktree_dir = ".bdm/worktrees"  # the directory of the worktrees, relative to the git top level, or an absolute path; only the global file sets it
# base_branch = "main"  # the base branch for the commits that are not merged (default: the branch of the main worktree)

[ui]
desktop_notify = false  # true: a desktop notification when an agent waits for input
tree_width = 40         # the start width of the tree panel, in percent of the screen width (10 to 90); a width from < and > or a drag of the separator wins until this value changes
mouse = true            # false: bdm does not read the mouse, and the terminal keeps its own text selection (a plain drag selects text)
terminal_command = []   # the program of `w` in the T menu outside tmux, "{dir}" is the directory; only the global file sets it
# editor = "code --wait"  # the editor of Ctrl-g when VISUAL and EDITOR are not set; only the global file sets it
pull_requests = "mine"  # the section of open pull requests: mine, all (all authors) or off (no list, no call of gh, also not for the merged pull requests of the worktree state; the section shows only for review agents of a pull request that is not in the list)
```

Examples of `ui.terminal_command`:

```toml
[ui]
terminal_command = ["open", "-a", "Terminal", "{dir}"]     # macOS Terminal
# terminal_command = ["wezterm", "start", "--cwd", "{dir}"]
# terminal_command = ["kitty", "--directory", "{dir}"]
```

`bdm` runs the program in the directory, without a shell. The program gets
no stdin and no output. An exit with an error status in the first 2 seconds
shows an error.

| Key | Action |
| --- | --- |
| `j` `k` or `↓` `↑` | Move the selection |
| `g` `G` or `Home` `End` | Go to the title row `⌂ Project root` or to the last bead |
| `J` `K` or `Shift-↓` `Shift-↑` | Move the selection 13 rows down or up |
| `h` `l` or `←` `→` | Collapse or expand a bead. On the section `Pull requests`, hide or show its rows (also space) |
| `H` `L` or `Shift-←` `Shift-→` | Collapse or expand all beads |
| `/` | Filter the tree by id and title |
| `a` | Show or hide closed beads |
| `M` | Show your open pull requests or the open pull requests of all authors in the section `Pull requests` |
| `n` `N` | Go to the next or previous agent that waits for input |
| `Tab` | Change the right panel between Details and Agent. On the title row `⌂ Project root`, the right panel shows only the project summary. On a project session row, Details is the project summary |
| `PgUp` `PgDn`, `Ctrl-u` `Ctrl-d` | Scroll the right panel. When Claude Code uses the alternate screen (Claude Code setting `"tui": "fullscreen"`), the keys go to the agent, and Claude Code scrolls its own output. `Esc` goes back to the live end |
| `<` `>` | Make the tree panel narrower or wider, in steps of 5% of the screen width. Only on a screen of 100 columns or more. `bdm` keeps the last width for the next start of the workspace. A change of the setting `ui.tree_width` replaces the kept width |
| `s` | Start an agent on the selected bead in a new git worktree (setting `agent.worktree`). On a bead with a live agent, `bdm` asks before it starts a second agent. On a pull request row, start a review agent in a new detached worktree (ARCHITECTURE 8.17) |
| `w` | Start an agent on the selected bead in the project root, without a worktree |
| `S` | Start an agent on the first ready bead that is not an epic, has no assignee and has no live agent |
| `P` | Start a project session: an agent in the project root, without a bead. The section `⌂ Project root` above the beads shows it. On a row of this section, the agent keys work as on a bead |
| `t` | Select the agent in a menu, then start it on the selected bead, in the project root, or as a review agent on the selected pull request. `j` `k` select the agent, `Enter` starts it as `s` does, `w` starts it in the project root, `Esc` closes the menu. The menu selects the default agent first. A start shows an error, and does not claim the bead, when the CLI of the agent is missing, or when the sandbox refuses the start |
| `T` | Start a terminal in the project root or in a worktree. `j` `k` select the directory, `Enter` starts the terminal and gives it the keyboard, `w` opens the directory in a window outside `bdm`, `Esc` closes the menu |
| `[` `]` | Select the previous or next agent session of the bead |
| `Enter` | Focus the selected agent or terminal: all keys go to it in the right panel |
| `Ctrl-q` | End the focus: the keys go to bdm again (setting `ui.focus_exit_key`) |
| `f` | Attach full screen to the selected agent or terminal (detach: `Ctrl-b d`) |
| `x` | Stop the selected agent or terminal |
| `r` | Resume the selected agent after it exited |
| `D` | Remove the worktree and the record of the selected agent after it exited. The terminals in the worktree stop. In the dialog, `y` keeps the branch and `b` also deletes it with `git branch -d`, or as the branch of a merged pull request. git keeps a worktree with changes or untracked files, and `bdm` keeps a branch that is not merged. For an agent without a worktree, for example a project session, `y` in the dialog removes only the record |
| `u` | Push the branch of the selected agent and open a pull request. `j` `k` select the base branch, `Enter` pushes and opens the pull request, `Esc` closes the menu. The status bar shows `u pull request` for a branch with commits that are not in the base branch |
| `c` | Claim the bead (`bd update --claim`) |
| `m` | Change the status of the bead: open, in progress, blocked or deferred |
| `C` | Close the bead. The reason is optional: an empty reason gives `Closed`. `bd` 1.3 refuses a bead with open children or an open blocker |
| `o` | Reopen a closed bead |
| `+` | Create a bead. In the form, `Tab` and `↑` `↓` select a field, `←` `→` change the type, the priority or the parent, and `Enter` creates the bead. In a text field of the left column, `Ctrl-j` or `Shift-Enter` starts a new line, and `Ctrl-g` opens the text in the editor. Type the labels with a comma between two labels |
| `e` | Edit the bead in the same form. `Enter` saves the changes |
| `y` | Copy the id of the selected bead to the clipboard |
| `Y` | Copy the path of the directory of the selected agent or terminal to the clipboard. On a row without an agent or a terminal, copy the path of the project root |
| `?` | Show all key bindings in groups. Type a key or a word to search: the rows that do not match become gray. A search of one character finds only that key, so `s` and `S` are different. The keys that do nothing on the selected row are gray also without a search. `↑` `↓` `PgUp` `PgDn` scroll, `Ctrl-u` clears the search, `Esc` or `?` closes the help |
| `q` | Quit after a confirmation (`y` or `Enter`). The agents continue to run |
| `Ctrl-c` | Quit at once, without a confirmation |

### The mouse

`bdm` reads the mouse (setting `ui.mouse`, default `true`):

| Mouse | Action |
| --- | --- |
| Click on a row of the tree | Select the bead, the title row `⌂ Project root`, a project session, the start row, a terminal or a pull request. A click never starts an agent |
| Click on `▸` `▾` | Collapse or expand the bead, or hide or show the rows of the section `Pull requests` |
| Click on the tab `Agent` or `Details` in the right panel title | Change the right panel view, as `Tab` does |
| Click in the Agent view of the right panel | Focus the agent or the terminal, as `Enter` does. The click does not resume an agent that exited |
| Drag in a panel | Select text in the panel. A drag past the top or the bottom edge scrolls the Details view or the agent output. The release copies the text to the clipboard |
| Wheel over the tree | Move the selection one row for each wheel step |
| Wheel over the right panel | Scroll the Details view or the agent output 3 lines for each wheel step. When Claude Code uses the alternate screen, 3 wheel steps in one direction send one `PgUp` or `PgDn` to the agent |
| Wheel while the help is open | Scroll the help |
| Drag the line between the panels | Make the tree panel narrower or wider. Only on a screen of 100 columns or more. `bdm` keeps the width for the next start, as for `<` and `>` |

During the focus on an agent, the wheel over the right panel scrolls, and a
drag selects text. A click in the tree ends the focus and selects the row
under the mouse. `bdm` ignores the other mouse events during the focus.
While a dialog is open, `bdm` ignores the mouse.

A drag selects text in one panel only. The borders, the separator and the
other panel are never in the selection. A drag out of the panel stops at
the edge of the panel. In the Details view and in the agent output, keep
the mouse above or below the panel to scroll it: the selection stays on
its text and grows with the scroll. The scroll is faster after each
second. The agent output scrolls up to the start of its history and down
to the live end. The tree panel does not scroll. The release copies the
text to the system clipboard, and the status bar shows the number of
lines. The copy has all selected lines, also the lines that scrolled out
of the panel. Each row that `bdm` shows gives one line. Thus a long line
that `bdm` wraps gives more than one line.

To copy, also with `y` and `Y`, `bdm` uses `pbcopy` on macOS, and
`wl-copy`, `xclip` or `xsel` on Linux. When no program works, and in an SSH session, `bdm` sends the text
to the terminal with the OSC 52 sequence. Some terminals accept the OSC 52
sequence only after a change of a setting, for example "Applications in
terminal may access clipboard" in iTerm2. In an outer tmux, the OSC 52
sequence needs `set -g set-clipboard on`.

To select text across the panels or in a dialog, use the selection of the
terminal. Hold the modifier key of your terminal while you drag:

| Terminal | Modifier |
| --- | --- |
| iTerm2 | `Option` |
| macOS Terminal | `Cmd-R` (View > Allow Mouse Reporting) turns the mouse reporting off. Drag to select, then press `Cmd-R` again |
| kitty, WezTerm, Alacritty, Ghostty, GNOME Terminal, Konsole, Windows Terminal, xterm, foot | `Shift` |

The setting `ui.mouse = false` stops the mouse in `bdm`. Then the
terminal keeps its own text selection.

Inside an outer tmux, `bdm` gets the mouse events when its pane is the
active pane. With `set -g mouse on` in the outer tmux, the default tmux key
bindings also send the clicks, the drags and the wheel to `bdm`. The
modifier key of the terminal selects text also through tmux.

### The terminal title

`bdm` sets the terminal title to the project name and `bdm`, for example
`myapp · bdm`. Thus two `bdm` windows of two projects have different
titles. The project name is the directory name of the project root, as in
the session names. `bdm` removes the control characters from the name.

At the exit and before an attach, `bdm` gives back your title. This needs a
terminal with a title stack (the XTWINOPS sequences `CSI 22;0t` and
`CSI 23;0t`). Other terminals keep the title `myapp · bdm` after the exit,
until your shell or another program sets the title again.

### The events journal and the `bd serve` backend

`bd` 1.3.4 can write a journal record for each change of a bead. When the
journal is on, `bdm` loads only the changed beads after a change, not all
beads. Turn the journal on in the workspace:

```bash
bd config set events-journal true
```

Without the journal, `bdm` loads all beads after each change, as before.
The setting `beads.journal = false` stops the journal follow of `bdm`.

By default, `bdm` runs the `bd` CLI for each command. The `http` backend
sends HTTP requests to `bd serve` instead. To use it:

1. Use the server mode in a git repository: `bd init --server`.
2. Turn the events journal on (see above).
3. Start `bd serve` in the project on a fixed loopback port, and keep it
   running, for example in a tmux window or under launchd or systemd.
   `bdm` does not start `bd serve`.

   ```bash
   bd serve --addr 127.0.0.1:8411
   ```

4. Add these settings to the global `config.toml`:

   ```toml
   [beads]
   backend = "http"
   http_addr = "127.0.0.1:8411"           # a loopback address; only the global file sets it
   # http_token_file = "/path/to/token"   # only when bd serve runs with --auth-token-file
   ```

At the start, `bdm` checks that `bd serve` serves the workspace of the
current directory. Else `bdm` shows a warning and runs `bd`. Thus the other
projects use the CLI. `bdm` ignores `http_addr` and `http_token_file` in a
`.bdm.toml`, because a repository must not select where `bdm` sends the bead
data. [ARCHITECTURE.md](ARCHITECTURE.md) 7.3 and 7.6 give the details.

## What beadmux takes from agent-of-empires, and what it changes

`bdm` takes these ideas from aoe: agents in persistent tmux sessions, status
detection from agent hooks and pane parsing, attach and detach, and a dense
terminal UI. `bdm` does not try to match the aoe feature set.

| aoe | beadmux |
| --- | --- |
| A Session is free. Its title is a random civilization name. | An agent session belongs to one bead. Its title is the bead title. A project session in the project root is the only session without a bead. |
| Groups in the sidebar are folders that the user makes. | The tree is the parent-child hierarchy of beads. |
| A project registry holds many projects. | `bdm` opens the beads workspace of the current directory. |
| Status detection uses agent hooks and pane parsing. | The same two levels for Claude Code. Codex and OpenCode use pane parsing only. |
| A daemon serves the TUI, the CLI and a web dashboard. | One TUI process. tmux keeps the agents alive. |
| Worktrees and sandboxes isolate sessions. | Each bead agent session has its own git worktree by default, and Claude Code and Codex run in their sandboxes (Seatbelt or bubblewrap). No containers. |

## Roadmap

1. **Phase 0, beads browser**: tree, details panel, search and live reload.
   No agents.
2. **Phase 1, version 1**: Claude Code agents in tmux, live output, status
   detection, attach, persistence.
3. **Phase 2, isolation and flow**: a git worktree per agent session, bead
   actions (claim, status, close, reopen), more agents per bead,
   notifications, start an agent on the next ready bead.
4. **Phase 3, scale**: tmux control mode, more agents, the `bd serve` HTTP
   backend, incremental updates from the beads events journal. A daemon and
   a web client are not planned.

Phases 0 to 3 are implemented. [ARCHITECTURE.md](ARCHITECTURE.md) gives
the design and the exit criteria of each phase.

## Rename from bdd

The working name of beadmux was `bdd`. The binary is now `bdm`, and each
runtime name changed from `bdd` to `bdm`: the config and data directory,
`.bdd.toml`, `.bdd/`, the `BDD_*` variables, the tmux socket, the session
names (`bdd-<id>` is now `bdm-<id>`) and the tmux options. `bdm` does not
read the old names. To move from `bdd` to `bdm`, do these steps:

1. In each project, finish all agent sessions of `bdd` (`bdd ls`). Commit
   or merge the work of each worktree. Then remove each session with
   `bdd remove <session>` (add `--delete-branch` for a merged branch).
2. Stop the tmux server of `bdd`: `tmux -L bdd kill-server`.
3. Move the config and data directory:

   ```sh
   # macOS
   mv ~/Library/Application\ Support/bdd ~/Library/Application\ Support/bdm
   # Linux
   mv ~/.config/bdd ~/.config/bdm
   mv ~/.local/share/bdd ~/.local/share/bdm
   ```

   `bdm` writes `logs/bdm.log`. You can delete the old `logs/bdd.log`.
4. In each project, rename `.bdd.toml` to `.bdm.toml`, if the project has
   one. Then remove the `.bdd` directory (`rm -r .bdd`). After step 1, it
   holds no worktree.
5. Install `bdm` and remove `bdd`:

   ```sh
   cargo install --path crates/beadmux --locked
   cargo uninstall bdd
   ```

To keep a worktree in step 1, do not remove its session. Move the worktree
instead, and give it the new session name (`bdm-` and the rest of the old
name):

```sh
mkdir -p .bdm/worktrees
cp .bdd/.gitignore .bdm/.gitignore
git worktree move .bdd/worktrees/bdd-<x> .bdm/worktrees/bdm-<x>
```

`bdm` uses the worktree again for the next agent on the bead. `bdm ls`
shows the old session `bdd-<x>` as exited. `bdm remove bdd-<x>` removes
only its record, because git does not know its old path.

## Credits

beadmux takes ideas from agent-of-empires (MIT License) and is built on beads
(MIT License). beadmux does not contain code from these projects.

## License

beadmux is licensed under the MIT License ([LICENSE-MIT](LICENSE-MIT)) or the
Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE)), at your
option.

Unless you state otherwise, any contribution that you intentionally submit
for inclusion in beadmux, as defined in the Apache-2.0 license, is dual
licensed as above, without any additional terms or conditions.

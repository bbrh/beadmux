# The sandbox of the bead agents

A bead agent of Claude Code or Codex starts in the sandbox of the agent by
default: Seatbelt on macOS, bubblewrap on Linux. The sandbox prevents damage
to the host and keeps the secrets in your home directory from the agent. You
keep the tmux panes, the `bead/<id>` branches and the review on the host.
This page tells the rules for Claude Code.
[The sandbox of Codex](#the-sandbox-of-codex) tells the differences for
Codex.

- The Bash commands of the agent can write only these paths:
  - The working directory of the session, for example its worktree.
  - The workspace `.beads`, but not its `config.yaml`, `metadata.json`,
    `.env` and `hooks`.
  - Its own Dolt root `<data>/sessions/<name>/dolt` (`DOLT_ROOT_PATH`). The
    embedded Dolt of `bd` writes its global configuration there, and not in
    `~/.dolt`.
  - For a helper session (a session that the agent of a project session
    started, see [the guide](guide.md#the-project-root)): its result
    directory `<data>/sessions/<name>/result`. The agent writes its result
    file `result.md` there with a shell command. The other files of the
    session directory, for example the settings file with the sandbox
    settings, stay out of reach. A session that runs the checks of a
    [deliver run](delegation.md#the-checks) writes its check results there.
    `bdm` starts such a session only with a sandbox.
  - The git objects, the branches `bead/*` and the administrative directory
    of the worktree. A branch that you chose in the start window or with
    `bdm start --branch`, for example `bug/abc-123`, adds the branches in
    its directory: `bug/*`.
    The agent cannot move other branches, for example `main`, and cannot
    change the git configuration or the git hooks.
  - For a session in the project root (`w`, `--no-worktree`): the git
    directory, but not its `config`, `commondir`, `hooks`, `worktrees`,
    `modules` and `info`. This agent commits to the current branch, so it
    can move all branches. It cannot write the worktrees of other sessions,
    the `.claude` directory and `.mcp.json` of the project.
- The Bash commands cannot write a hooks directory of git, because the git
  of the host runs these hooks outside the sandbox:
  - `.beads/hooks`, where `bd hooks install` puts the git hooks of `bd`.
  - The directory of `core.hooksPath`, when it is in the working directory
    or in a write path, for example in `.beads` or in a path of
    `agent.sandbox_write`. See [The git hooks](#the-git-hooks).

  `bd update`, `bd close` and `git commit` still work in the sandbox.
  `bd hooks install` and `bd doctor --fix` can change the hooks, so run
  them on the host.
- The Bash commands cannot read the home directory. They can read the
  project, `~/.gitconfig`, `~/.config/git`, `~/.cargo` and `~/.rustup`. They
  can also read the `bdm` program, `<data>/pool`, the files of the slot of
  [`bdm heavy`](guide.md#heavy-commands), and `<data>/capacity`, the last usage
  limits for [`bdm capacity`](capacity.md). They cannot write these files. The other
  directories of `bdm` stay closed, also `<data>/capacity-work` with the locks and
  the session ids of Claude Code.
  `scripts/heavy-slot-probe.sh` checks the slot in the sandbox.
  When the `bd` program is below the home directory, for example
  `~/.local/bin/bd`, they can also read the program file and the targets of
  its symbolic links. They cannot read the other files of that directory.
  `bdm` finds the program from `beads.bd_path` or the `PATH` at each start,
  and `bdm doctor` shows a note with the allowed paths. Another program
  below the home directory, for example in `~/.local/bin` or `~/.nvm`,
  needs the setting `agent.sandbox_read`.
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
- A project session does not have this sandbox. It has only
  [a lock of the project files](#the-lock-of-a-project-session), and it
  always asks for permissions.
  An agent in the project root runs as you, and can use each login of
  your computer. To keep these logins out of reach, run all of `bdm` for
  the project in an isolated OrbStack machine. See
  [scripts/machine/README.md](../scripts/machine/README.md).
- `--no-sandbox` (for example `bdm --no-sandbox` for the TUI, or `bdm start
  <id> --no-sandbox`) and the setting `agent.sandbox = false` turn off the
  sandbox. A project file `.bdm.toml` can turn on the sandbox, but cannot
  turn it off, and cannot set the other `agent.sandbox_*` keys. The option
  `--no-sandbox` does not apply to the `bdm` commands that the agent of a
  project session runs: they use the setting.
- The agent can read and change the files that the setting
  `agent.worktree_copy` copies into its worktree, for example `.env`. See
  [configuration.md](configuration.md).
- The Bash commands cannot connect to a service on your machine, for
  example a local database. You can open a Unix socket, or all local
  ports. See [Local services](#local-services).
- `bdm doctor` shows the sandbox program, and `(no sandbox)` for an agent
  without a sandbox. The line `sandbox sockets` shows the Unix sockets
  that you opened. A note names the files of the project that a
  sandboxed session of Claude Code does not load.

## Settings

The sandbox settings are in the global file only:

```toml
[agent]
sandbox = true         # false: bead agents start without the sandbox (also --no-sandbox)
sandbox_write = []     # more paths that the agent can write: absolute, or below ~/, for example "~/.cache/sccache"
sandbox_read = []      # more paths below the home directory that the agent can read, for example "~/.nvm"
sandbox_domains = []   # network domains for the Bash commands of Claude Code, for example "crates.io", "github.com"
sandbox_env = []       # more environment variables that the agent gets, for example "ANTHROPIC_API_KEY"
sandbox_sockets = []   # Unix sockets that the Bash commands can connect to, on macOS only, for example "/tmp/.s.PGSQL.5432"
sandbox_local_ports = false  # true: the Bash commands can connect to all local ports and listen on them, on macOS only
wrapper = []           # a command before each bead agent, for example ["limactl", "shell", "myvm", "--"] (see [The wrapper command](#the-wrapper-command))
```

## The git hooks

At each start and resume, `bdm` reads the hooks directory of git with
`git rev-parse --git-path hooks`: in the project root, and in the worktree
of the session. The result is `core.hooksPath`, else `.git/hooks`. `bdm`
reads this path one entry at a time, as the file system does: a symbolic
link resolves before the `..` after it. When the hooks directory is in the
working directory or in a write path, `bdm` denies writes to the first
component of its path below that directory. The deny covers all the files
below that component. Thus the agent cannot make or replace a directory or
a symbolic link on the way to the hooks. The same rule applies to each
symbolic link on the way, to each directory that a `..` leaves, and to the
first entry that does not exist. A write path can go through a symbolic
link, and the sandbox resolves this link. Thus `bdm` compares the paths
with the working directory and with each write path in two forms: as you
wrote it, and as its real path.

Examples for a worktree session:

- `core.hooksPath = .githooks`: the deny list has `.githooks`.
- `core.hooksPath = tools/git/hooks`: the deny list has `tools`. The agent
  cannot write the other files in `tools` either.
- `core.hooksPath = x/../hooks`, and `x` is a symbolic link: the deny list
  has `x` and `hooks`. It also has the real hooks directory, or the first
  component of its path, when that directory is in a write path.
- `agent.sandbox_write = ["~/cache"]`, `~/cache` is a symbolic link to
  `/Volumes/x/cache`, and `core.hooksPath = /Volumes/x/cache/hooks`: the
  deny list has `/Volumes/x/cache/hooks`.

In these cases, `bdm` does not start the agent and shows an error:

- The hooks directory is the working directory or a write path, for
  example with `core.hooksPath = .`.
- A deny for the hooks, or for an entry on the way to the hooks, would
  block a write path. Example: `core.hooksPath = x/hooks` and the write
  path `x/cache` in the worktree.
- An entry on the way to the hooks is the working directory or a write
  path. The sandbox lets the agent empty and remove this entry, and then
  make a symbolic link in its place. This also applies to an entry that is
  a directory at the start. Examples: the write path `/opt/cache` does not
  exist, and `core.hooksPath = /opt/cache/hooks`. Or a relative
  `core.hooksPath` with `..`, for example `../shared/hooks`: the `..`
  leaves the working directory.

Set `core.hooksPath` to a separate directory, for example `.githooks`, or
change `agent.sandbox_write`. For hooks outside the worktree, do not use a
relative `core.hooksPath` with `..`. Set an absolute path to the hooks
directory, outside the write paths of the session. Example:
`core.hooksPath = /srv/shared/hooks`. Then the way to the hooks does not
go through the working directory.

A missing `core.hooksPath` is not an error: the agent cannot write
`.git/hooks`. `bdm` does not make a hooks directory or a deny path that
does not exist.

A relative `core.hooksPath`, for example `.githooks`, points into each
worktree: git runs the hooks of the worktree where you run git. Thus:

- In a worktree session, the agent cannot write `.githooks` in its
  worktree. A git command of the agent that changes these files fails, for
  example a checkout of a branch with other hook files.
- In a session in the project root, the agent cannot write `.githooks` in
  the project root.
- The agent cannot write the other worktrees, so their `.githooks` need no
  rule.

The agent can still commit a changed hook on its branch, for example with
`git update-index`. The git of the host runs this hook only after a git
command of yours writes it into a worktree: for example a merge into the
project root, or `git reset --hard` in the worktree of the session. Thus
review the changes to the hook files in the diff of the branch before such
a command, as for other code of the agent. This also applies to
`.beads/hooks` when git tracks it.

## Local services

By default, the Bash commands of the agent cannot connect to a service on
your machine, for example a Postgres or MySQL database for the tests. The
sandbox blocks each local port and each Unix socket. Two settings in the
global file open a service. Both are off by default. Both apply to Claude
Code on macOS only, and to each sandboxed session of each project.

### A Unix socket

This is the narrow rule: the agent gets one socket, and no other service.
Postgres and MySQL listen on a Unix socket by default. Add the path of the
socket to `agent.sandbox_sockets`:

```toml
[agent]
sandbox_sockets = ["/tmp/.s.PGSQL.5432"]   # Postgres
# sandbox_sockets = ["/tmp/mysql.sock"]    # MySQL
```

| Service | Find the socket | Connect in the agent session |
| --- | --- | --- |
| Postgres | `psql -c 'show unix_socket_directories'` gives the directory. The socket is the file `.s.PGSQL.<port>` in it. | `psql -h /tmp -U agent app_test`, `PGHOST=/tmp`, or the URL `postgresql://agent@/app_test?host=/tmp` |
| MySQL | `mysql -e 'select @@socket'` | `mysql --socket=/tmp/mysql.sock -u agent app_test` |
| Redis | The line `unixsocket <path>` in `redis.conf`. Redis has no socket by default. | `redis-cli -s <path>` |

For Postgres, the client gets the directory of the socket, not the socket
file. The tests of the project must also use the socket. Give the agent
the connection values in the prompt (`agents.claude.prompt`), or in a
variable such as `DATABASE_URL` or `PGHOST`: add the name to
`agent.sandbox_env`, and set the variable in the environment of the tmux
server.

`bdm doctor` shows the line `sandbox sockets` with each socket. `(not
found)` after a path tells you that the service does not run or that the
path is wrong.

Rules:

- Give the agent a separate database user without superuser rights, and a
  separate database for the tests. The agent gets the full rights of the
  user that it connects as.
- Check the authentication of the socket. A Postgres from Homebrew uses
  `trust` for local connections by default: each client on the socket can
  connect as each role, also as the superuser. Set a method with a secret
  for the other roles in `pg_hba.conf`, for example `scram-sha-256`. A
  MySQL `root` user without a password gives the same problem.
- Keep the socket in a directory that the agent cannot write. `/tmp` is
  correct for Claude Code. Do not use `.beads`, a worktree or a path of
  `agent.sandbox_write`.
- A socket below your home directory can need its directory in
  `agent.sandbox_read`.

### A service with only a TCP port

The sandbox of Claude Code cannot open one local port. For a service
without a Unix socket, for example a database in a Docker container with
a published port, run a forwarder on the host. The forwarder listens on a
Unix socket and connects to the port:

```sh
mkdir -p /tmp/agent-sockets
socat UNIX-LISTEN:/tmp/agent-sockets/.s.PGSQL.5432,fork,mode=600 TCP:127.0.0.1:5432
```

```toml
[agent]
sandbox_sockets = ["/tmp/agent-sockets/.s.PGSQL.5432"]
```

The agent then connects with `psql -h /tmp/agent-sockets`. For Postgres,
the name of the socket file must be `.s.PGSQL.<port>`. The client must
support Unix sockets. `bdm` does not start this forwarder.

### All local ports

A client that supports only TCP cannot use a Unix socket. Then set
`agent.sandbox_local_ports = true`. This setting is wide: the Bash
commands of each sandboxed session can connect to all local ports and
listen on them. All local ports include the Docker API on a TCP port, the
Dolt server of `bd`, the debug ports of browsers and editors, and your
development servers. `bdm doctor` shows a warning while the setting is on.

### A running session

`bdm` writes the sandbox settings of a session at its start and at each
resume. After a change of `agent.sandbox_sockets` or
`agent.sandbox_local_ports`, stop the session and resume it. The
conversation of the agent continues.

### Limits of the local services

- Linux: the sandbox of Claude Code gives each command its own network,
  and it can allow only all Unix sockets, not one. `bdm doctor` shows a
  warning for a setting that has no effect. Start with `--no-sandbox`.
- Codex: the commands have no network. Start with `--no-sandbox`.
- A `.bdm.toml` of a repository cannot open a socket or a port. `bdm`
  ignores the two keys there, with a warning.

## Limits

- The sandbox of Claude Code fences only the Bash tool and its child
  processes. The permission rules of Claude Code fence the file tools.
- Claude Code still loads your user settings. They can widen the sandbox,
  and their hooks, status line command and plugins run outside the
  sandbox. When a command there runs a script of the repository, the agent
  can change that script in its worktree, and the next hook runs the
  changed script on the host.
- `bdm status-line` runs outside the sandbox as the hooks do, and then runs
  your status line command (see [agents.md](agents.md#the-usage-limits)). A
  sandboxed agent cannot read or write the usage limits that it records.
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
- On Linux, the sandbox of Claude Code makes empty files in the working
  directory of the session while a Bash command of the agent runs. Each
  file is the mount point for a path that the command cannot write and
  that does not exist. Claude Code removes the files when the command
  ends. git does not track them, so `git status` shows them as untracked
  files. A check with Claude Code 2.1.358 and bubblewrap 0.12.0 found
  these names: `.bashrc`, `.bash_profile`, `.profile`, `.zshrc`,
  `.zprofile`, `.gitconfig`, `.gitmodules`, `.mcp.json`, `.ripgreprc`,
  `.idea` and `.vscode`, and in `.claude/`: `agents`, `commands`, `hooks`,
  `launch.json`, `loop.md`, `output-styles`, `routines`,
  `scheduled_tasks.json`, `settings.local.json`, `skills` and `workflows`.
  The repository of the check had a `.claude/settings.json`. The sandbox
  protects this file in the same way, so the rule below also applies to
  this name.
  - `bdm` does not count these files as changed files: not in the tree,
    not in the Agent view, not in the project summary and not in `bdm ls`.
    The rule applies to an untracked empty file with one of these names in
    the working directory of a sandboxed session of Claude Code. A file
    with content, a file that git tracks and an empty file with another
    name count.
  - An agent that runs `git add -A` or `git add .` while another command
    runs can stage the empty files and commit them. `bdm` then counts
    them, and the diff of the branch shows them. The start prompt tells
    the agent to add only the files of its work.
  - When the agent stops in the middle of a command, for example after a
    kill, the files can stay. `D` and `bdm remove` delete them before they
    remove the worktree. When the worktree has another changed or untracked
    file, `bdm` deletes nothing and shows the message of git. `bdm` does
    not delete the files in the project root. Delete them there by hand.
  - The sandbox also makes an empty file `config.lock` in the git directory
    of the project. When this file stays, each write of the git config
    fails for all sessions and for you: `could not lock config file
    .git/config: File exists`. `bdm doctor` shows a warning when no process
    uses the file, and a note when a live sandbox uses it. `bdm` does not
    delete the file. When `bdm doctor` shows the warning and no agent runs
    a command, delete it: `rm -f .git/config.lock`. Run `bdm doctor`
    outside a sandbox, because in a sandbox it cannot see the other
    processes.
  - A later version of Claude Code can make a file with another name.
    `bdm` counts that file until the list has the name. The list is
    `sandbox.mount_points` in the agent definition
    ([ARCHITECTURE.md](../ARCHITECTURE.md) 8.13).
- The agent can read the full project, also the other worktrees in
  `.bdm/worktrees/`. It can write to the `bead/*` branches of other
  sessions. With a chosen branch, it can also write to the other branches
  in the directory of that branch, for example `bug/*`.
- `bdm` does not compare its data directory with the write paths of the
  sandbox. Keep the data directory out of the write paths and out of the
  working directory of each session. Do not name the data directory or
  one of its parent directories in `agent.sandbox_write`. Do not set
  `BDM_DATA_DIR` to a directory in `$TMPDIR` or in `/tmp`. The data
  directory has the settings file and the plan file of each session, with
  the sandbox settings. It also has the private directory of the Vercel
  CLI (see [The Vercel CLI](guide.md#the-vercel-cli)). An agent that can
  write the data directory can change these sandbox settings. It can also
  change the files that the Vercel CLI reads outside the sandbox.
- The result file of a helper session is untrusted text, and `bdm result`
  reads it outside the sandbox. The agent can put a symbolic link, a FIFO
  or a hard link in its result directory. `bdm result` does not follow a
  symbolic link, and prints only a regular file with one link and at most
  1 MiB. It removes the escape sequences, the control characters other
  than the line break and the tab, and the characters that a terminal does
  not show. A check on macOS in the Bash sandbox of
  Claude Code 2.1.353: the sandbox refuses a hard link in a write path to a
  file outside the write paths, also to a file that the agent can read.
  Nobody checked this for Codex and for Linux, but the link check of
  `bdm result` applies there too.
- The file tools of Claude Code write only in the working directory, so
  they can refuse the result file of a helper session. The first prompt of
  a helper session tells the agent to write the file with a shell command.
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
    listen on them, in each sandboxed session of each project. `bdm
    doctor` shows a warning.
  - On Linux, a Dolt server on another machine, or Codex: start with
    `--no-sandbox`.
  - A Dolt server with a password: add `BEADS_DOLT_PASSWORD` to
    `agent.sandbox_env`. The sandbox denies reads of the home directory, so
    `bd` of the agent cannot read `~/.config/beads/credentials`. The agent
    can then read the password, for example the root password of the
    server.

## The lock of a project session

A project session starts in an outer sandbox: bubblewrap on Linux and Seatbelt
(`sandbox-exec`) on macOS. The whole agent process runs in it. The project
root is read-only, except `.beads`, `.git` and `.bdm`. All else stays as
usual: the network, your home directory, your logins and the tmux server.

- The lock stops mistakes, not an agent that tries to get around it.
- Only you can unlock a session: `U` in the TUI, the field `Files` of the start
  window, `bdm start --project --unlock` or `bdm resume <session> --unlock`.
  The unlock is for one run. `bdm` refuses these commands from an agent
  session, and from each process that cannot write in the project root.
- When the program is missing or does not work, the start stops with an error.
  `bdm doctor` shows the state in the line `project files`. On Linux, install
  `bubblewrap`. On Ubuntu 24.04, bwrap can need an AppArmor profile.
- The own sandbox of Codex cannot start in the outer sandbox. In a locked
  session, `bdm` starts Codex with `danger-full-access`, so only the lock
  applies: Codex has no network limit there. An unlocked Codex session has
  `workspace-write`.
- OpenCode also starts in the lock. Nobody tested this.
- On 2026-12-28, the lock worked on Linux with Claude Code 2.1.358 and with the
  shell of Codex 0.180.0. Nobody checked macOS yet.

Limits:

- An agent can leave the lock, for example with a command to the tmux server.
- `.git` is writable, so a commit or a branch change can work. `±` shows a
  branch change. The agent can also change the git hooks and the git
  configuration, and the approved pull uses them.
- `sudo` and other setuid programs do not work on Linux.
- Claude Code cannot save `.claude/settings.local.json` in the project root.
- A build that writes into the project root fails. Run it in a worktree.
- On macOS, a program that uses Seatbelt itself cannot start in the lock.

## The sandbox of Codex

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
  While the dialog shows, the status is `Waiting`, `bdm wait` gives
  `waiting`, and `bdm send` sends nothing. `bdm` does not answer the dialog.
- Codex cannot allow only the metadata of a denied directory, and git
  needs the metadata of each parent directory of the working directory.
  Thus `bdm` does not deny the home directory itself. It denies each entry
  of each parent directory of the working directory below the home
  directory, also hidden files such as `~/.zshrc`, except the next
  directory on the path and the read and write paths. The commands can
  see the names in these parent directories (`ls ~` works), but cannot
  read or write their contents.
- On Linux, the sandbox of Codex (bubblewrap) hides a denied directory,
  and a read path below a denied directory does not open. On macOS
  (Seatbelt), it opens. Thus on Linux `bdm` denies no directory above a
  read path. In each directory above a read path below the home directory,
  `bdm` denies each entry except the next directory on the path and the
  read and write paths. Examples: `~/.config` above `~/.config/git`, and
  `~/.local` and `~/.local/bin` above `~/.local/bin/bd`. The commands can
  see the names in these directories, but cannot read the other entries.
  `bdm doctor` shows a note with these directories. On macOS, `bdm` denies
  the directories `~/.config` and `~/.local` themselves.
- On Linux, a read path that is a symbolic link gets the same rule for its
  real path. Example: `~/.gitconfig` is a link to `~/dotfiles/gitconfig`.
  Then `bdm` denies each entry of `~/dotfiles` except `gitconfig`.
- A write path below a denied directory stays writable, on macOS and on
  Linux. Thus `bdm` denies a directory that contains only write paths, for
  example `~/.local/share` above the Dolt root of the session. For Linux,
  see the limits below.
- On macOS, `bdm` denies a symbolic link at the path of the link. On
  Linux, bubblewrap cannot mount on a symbolic link, and then no command
  runs (`bwrap: Can't mount on symlink destination <link>`). Thus on Linux
  `bdm` denies the real path of the link and not the link. When a denied
  directory contains the real path, `bdm` adds no entry. Example:
  `~/.local/bin/claude` is a link to a file below `~/.local/share`, and
  `~/.local/share` is denied. The commands can see where a link goes, but
  cannot read the target.
- `bdm` does not deny a link, or its real path, when the link goes to the
  working directory, to a read path or to a write path, or to a directory
  above or below one of them. The agent needs these paths. The rules of
  the real path apply to the target. On Linux, `bdm` also adds no entry
  for a link to a path that does not exist or to a path in `/dev` or
  `/proc`, for example `~/.bash_history` to `/dev/null`.
- On Linux, Codex starts its own program again inside the sandbox. When
  the `codex` program is below the home directory, for example
  `~/.local/bin/codex`, `bdm` lets the commands read the program file and
  the targets of its symbolic links, as for `bd`. `bdm doctor` shows a
  note with these paths. A `codex` of an npm package is a script that
  starts a second program of the package. `bdm` does not know this second
  program, and `bdm doctor` shows a warning for a script. Add the
  directory of the package to `agent.sandbox_read`, for example `~/.nvm`.
  Without a read rule for the program, each command of Codex fails with
  `bwrap: execvp <path>: Permission denied`.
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

### Limits of the sandbox of Codex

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
  parent directory of the working directory below the home directory. On
  Linux, they can also see the names in each directory above a read path
  below the home directory, for example in `~/.config` and `~/.local/bin`.
- `bdm` lists these directories at each start and resume. A file or
  directory that you make there after the start is not denied until the
  next resume. On Linux, this also applies to a new entry of `~/.config`,
  for example the configuration of a tool that you install during the
  session. A directory with many entries makes a long profile. On Linux,
  the profile can have 128 KiB at most, which is sufficient for
  approximately 2000 entries. With a longer profile, Codex does not start
  ("Argument list too long").
- The rules for Linux come from a trial with Codex 0.180.0 and bubblewrap
  0.12.0, and from the source of Codex 0.180.0 (`linux-sandbox/src/bwrap.rs`).
  The trial showed that a read path below a denied directory does not
  open, and that a denied symbolic link stops each command. Nobody checked
  this rule of the source in a real session: a write path below a denied
  directory stays writable.
- On Linux, a symbolic link in one of the listed directories also hides
  its target when the target is outside the home directory. Example: a
  link `~/.local/bin/python` to `/usr/bin/python3`. Then the commands of
  Codex cannot run `/usr/bin/python3`. To prevent this, add the link to
  `agent.sandbox_read`. `bdm doctor` does not name these links.
- On Linux, when the target of a symbolic link does not exist at the start,
  `bdm` does not deny it. A target that appears later, for example on a
  disk that you mount, is not denied until the next resume. This also
  applies to a credential path that is such a link.
- On Linux, a repository with skills in `.agents/skills` (for example the
  `beads` skill of `bd setup codex`) makes the start slow. In a trial, Codex
  submitted the start prompt after 71 seconds and started the turn 60 seconds
  later. In the first of these waits, the input line is empty and `bdm` shows
  `starting`, for at most 5 minutes. In the second wait, a `bdm` that you
  started after the session shows `idle`. The prompt is not lost: do not type
  it again.
  - The cause is in Codex, and not in a time limit. The profile has denied
    paths, so Codex reads the skills of the repository through its sandbox.
    The profile also has write paths, so on Linux Codex starts a new sandbox
    for each read. For the name of the skills, Codex looks for three plugin
    files in each directory from `.agents/skills` up to `/`, one after the
    other. For a worktree at `~/src/<project>/.bdm/worktrees/<name>`, these
    are 30 sandbox starts. One start took 2 to 3 seconds in a machine with
    load. No setting of Codex 0.180.0 stops only this search.
  - Without `.agents/skills` in the working directory, Codex does not do this
    search. Codex reads the skills in `~/.agents/skills` without the sandbox.
    Thus you can move a skill there and remove it from the repository. Then
    add `~/.agents/skills` to `agent.sandbox_read`, because the commands of
    Codex must read the skill file.
  - On macOS, Codex uses one sandbox again for many reads, so this wait must
    not occur there.
  - This explanation comes from the source of Codex 0.180.0. Nobody measured
    a start without `.agents/skills` or a start on macOS yet.
- On Linux, git cannot make the lock `packed-refs.lock` in the git directory
  when the session has a worktree. The sandbox opens a write path only when
  the path exists at the start of the command, and git must make this file
  itself. No safe rule prevents this. The results:
  - `git commit` and `git reset` print `error: Unable to create
    '<project root>/.git/packed-refs.lock': Read-only file system`. The
    command is successful, and the exit status is 0. The system prompt of
    `bdm` tells this to the agent.
  - The delete or the rename of a branch (`git branch -d`, `git branch -m`),
    `git pack-refs` and `git gc` fail. Run them on the host.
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

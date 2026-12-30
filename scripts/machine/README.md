# bdm-machine

`bdm-machine` puts all of `bdm` for one project into one isolated OrbStack
machine: the tmux server, `bdm`, `bd` and all agents. An agent in the machine
cannot read the files, the logins or the keychain of the Mac.

Run `bdm-machine` in a terminal on the Mac. An agent is not necessary. An
agent in the machine cannot run it, because the machine cannot reach the Mac.

`bdm-machine` without arguments prints the short procedure.

## Install

Clone this repository on the Mac. Then run these commands in the root of the clone. They make a start file in a directory of the `PATH`:

```sh
mkdir -p ~/.local/bin
printf '#!/bin/sh\nexec "%s/scripts/machine/bdm-machine" "$@"\n' "$(pwd)" > ~/.local/bin/bdm-machine
chmod 755 ~/.local/bin/bdm-machine
```

`bdm-machine` needs OrbStack, `bd` and `jq` on the Mac.

## Move a project into a machine

Use one machine for each project. A machine name has small letters, digits
and `-`.

### 1. Create the machine

```sh
bdm-machine new <machine>
```

The command does these steps in approximately 5 minutes:

1. Create a Debian 13 machine with `--isolated --isolate-network`, 8 GB of
   memory and a 64 GB disk limit.
2. Install tmux, bubblewrap, socat, git, gh, jq, ripgrep, Rust, `bd`, Codex,
   Claude Code and `bdm`.
3. Copy the git name and the git email of the Mac to the machine.
4. Copy the selected skills and the global `CLAUDE.md` (see "Skills").
5. Install your packages, set the login shell and run your setup script
   (see "Your tools").
6. Check the isolation.

If a step fails, correct the cause and run
`bdm-machine new <machine> --continue`. The command then installs only what
is absent.

Options:

- `--skills "<names>"`: the skills for this machine, for example
  `--skills "bdm-harvest intake epic"`.
- `--packages "<names>"`: the Debian packages for this machine, for example
  `--packages "neovim zsh zoxide"`. See "Your tools".
- `--repos`: select the repositories of the machine and let `bdm-machine`
  do the GitHub login and the clones. See "Select the repositories".
- `BDM_MACHINE_MEMORY=16G`, `BDM_MACHINE_DISK=128G`: other limits.
- `BD_VERSION`, `CODEX_VERSION`, `CLAUDE_VERSION`, `RUST_VERSION`, `BDM_GIT`:
  other versions. The defaults are at the top of `provision.sh`. Keep
  `BD_VERSION` equal to the `bd` version of the Mac.

### 2. Log in, in the machine

```sh
orb -m <machine>
```

Do each login by hand. Do not give a token to an agent.

| Command | Notes |
| --- | --- |
| `claude` | The login prints a URL. Open the URL in the browser of the Mac. |
| `codex login --device-auth` | The machine has no browser. |
| `gh auth login` | Select "Paste an authentication token". |
| `gh auth setup-git` | git then uses the token of `gh`. |

Make the GitHub token for this machine only:

- Type: fine-grained personal access token.
- Repository access: only the one repository of the project.
- Permissions: Contents (read and write) and Pull requests (read and write).
  `/bdm-harvest` needs the two permissions for its merge train.
- Set an expiry date.

Each agent without a sandbox in the machine can read each credential of the
machine. Give the machine only a credential that reaches what this project
needs. Do not give the machine a production password, a cloud login with
wide rights or a token for all repositories.

### Select the repositories

`bdm-machine new <machine> --repos` and `bdm-machine repos <machine>` do the
GitHub login of step 2 and the clones of step 3. They need `gh` with a login
on the Mac. Use `repos` for a machine that exists.

1. Select one owner: your account or one of your organizations. A
   fine-grained token has one owner, so a machine has one owner.
2. Select the repositories of this owner. Type their numbers, or type a text
   to filter the list. `new` asks these two questions before the long steps.
3. The page for a new fine-grained token opens in the browser of the Mac.
   The page has the owner, the expiry (90 days) and the two permissions.
   GitHub cannot fill in the repositories: select "Only select repositories"
   and the repositories that `bdm-machine` shows. Then generate the token.
4. Paste the token into `bdm-machine`. The command sends the token to
   `gh auth login --with-token` in the machine and runs `gh auth setup-git`.
   The token is not kept on the Mac. An empty line skips the login.
5. The command clones each repository to `~/src/<repository>`.

If the machine has a GitHub login, the command keeps it and only clones. To
add a repository later, add it to the token on GitHub, then run
`bdm-machine repos <machine>` and make a new selection.

The command does not move beads data. For each repository with beads data,
run `bdm-machine project` with the project directory (step 3). Do the logins
of `claude` and `codex` by hand (step 2).

### 3. Clone the project and move the beads data

```sh
bdm-machine project <machine> <git url> <project directory on the Mac>
```

The command clones the repository to `~/src/<repository>` in the machine.
With the project directory, the command also moves the beads data:

1. Export the beads and the memories on the Mac.
2. Make the beads database in the clone from the export.
3. Put back each tracked file that `bd init` changed, and hide each new file
   of `bd init` from git (`.git/info/exclude`).
4. Remove the Dolt remote that `bd init` adds, and set `no-git-ops`. Thus `bd`
   cannot push the beads data to the git repository.
5. Compare the number of beads and of memories on the two sides.
6. Record the memory `beads-home-is-the-machine` in the two databases.

After this step, the machine is the home of the beads data. The database on
the Mac is a backup. Do not change beads on the Mac.

Without the project directory, the command only clones the repository.

### 4. Install the tools of the project

The machine has only the tools of `bdm`. Install the tools of the project in
the machine, for example Node.js or a local database. The project session of
`bdm` in the machine can do this work: `sudo` needs no password there.

### 5. Start bdm

```sh
orb -m <machine>
cd ~/src/<repository> && bdm
```

To see the projects of all machines on one screen and to open one from there,
use [`bdm-bridge`](../../docs/bridge.md) on the Mac. It needs one target for
each project:

```toml
[targets.<repository>]
transport = "orb"
machine = "<machine>"
directory = "~/src/<repository>"
```

### 6. Stop the work on the Mac

Stop the sessions of the project in `bdm` on the Mac. Do not start `bdm` for
this project on the Mac again: the clone and the beads database on the Mac
become old.

## Regular commands

| Command | Function |
| --- | --- |
| `bdm-machine repos <machine>` | Select repositories of GitHub, log in and clone them. |
| `bdm-machine sync <machine>` | Copy the skills and the global `CLAUDE.md` again. Apply the settings of "Your tools". |
| `bdm-machine backup <machine>` | Save the beads data of each project of the machine on the Mac. |
| `bdm-machine check <machine>` | Check the isolation. |
| `bdm-machine list` | Show the machines, their settings, their projects and the last backup of each project. |

`sync` and `backup` accept `--all` in place of the machine name.

The beads data is only in the machine. Run `bdm-machine backup --all` at
regular intervals. The command makes one file for each project that
`bdm-machine project` recorded:
`~/.local/share/bdm-machine/backups/<machine>/<repository>/beads-<time>.jsonl`.
If the export of one project fails, the command saves the other projects of
the machine and then stops with an error. To restore a file, make a new beads
database with `bd init` and run `bd import <file>`.

An older version recorded only the last project of a machine and put its
backup files directly in `backups/<machine>/`. These files stay there, and
`list` does not show them. To record the other projects, run
`bdm-machine project <machine> <git url>` for each one. A clone that exists
does not change.

## Skills

The source of the skills is `~/.claude/skills` on the Mac. Change a skill on
the Mac, then run `bdm-machine sync --all`. `sync` replaces the copy in the
machine, so a change that an agent made in the machine is lost.

Settings files, in `~/.config/bdm-machine/`:

- `defaults.conf`: the values for each machine that has no own value.
- `<machine>.conf`: the values for one machine.

```
skills=bdm-harvest intake epic
claude_md=yes
```

- `skills`: a list of directory names in `~/.claude/skills`, or `none`.
  Built-in default: `bdm-harvest`.
- `claude_md`: `yes` copies `~/.claude/CLAUDE.md` of the Mac to the machine.
  Built-in default: `yes`.
- `projects`: the names of the clones in `~/src` that `backup` saves.
  `bdm-machine project` adds a name. To stop the backup of a project, remove
  its name. An older version wrote one value `project`. `bdm-machine` still
  reads it.
- `repo_owner`, `repos`: the GitHub owner and the names of the selected
  repositories. `--repos` and `bdm-machine repos` write them.

- `packages`, `shell`, `setup`: see "Your tools".

`bdm-machine` never copies `~/.claude/settings.json`. This file has
environment variables and hooks for the Mac.

## Your tools

Three settings give a machine the tools for your own work in its terminal.
`new` and `sync` apply them. Put a value for all machines in
`defaults.conf` and a value for one machine in `<machine>.conf`:

```
packages=neovim zsh zoxide fzf fd-find bat git-delta unzip
shell=zsh
setup=~/.config/bdm-machine/setup.sh
```

- `packages`: a list of Debian package names, or `none`. `bdm-machine`
  installs each package that is absent. It does not remove a package. The
  example shows the built-in default.
- `shell`: the login shell, `zsh` or `bash`. Built-in default: `zsh`. If
  the shell is not installed, the login shell does not change. A change
  applies to each new login and to a new tmux server.
- `setup`: a script on the Mac. `bdm-machine` sends it to the machine and
  runs it there with `bash`, as the user, after the packages. `sudo` needs
  no password. The script runs at each `new` and each `sync`, so a second
  run must do no damage. Use it for all that is not a package: your
  dotfiles, a prompt, a newer Neovim. Built-in default: no script.

For zsh, `bdm-machine` also writes two files:

- `~/.zshenv` gets `~/.local/bin` and `~/.cargo/bin` in the `PATH`. Without
  these lines, zsh does not find `bdm`, `cargo` and `claude`.
- `~/.zshrc`, only if the file is absent: the history, the completion,
  `zoxide`, `fzf`, and the names `fd` and `bat` for `fdfind` and `batcat`.
  Change this file as necessary, or replace it in your setup script.

If the machine has no definition of the terminal of the Mac (`$TERM`, for
example `xterm-ghostty`), `bdm-machine` copies the definition. Without it,
the keys and the colours of a program such as `nvim` are wrong.

Rules:

- Debian 13 has Neovim 0.10. If your configuration needs a newer version,
  remove `neovim` from `packages` and install Neovim in your setup script.
- Do not copy `~/.zshrc`, a shell history or other files of the Mac home
  directory into the machine without a check. Such a file can contain a
  token, and each agent without a sandbox in the machine can read it.
- Each agent in the machine can also read the setup script. Put no secret
  in it.
- The tools of the project, for example Node.js, are not in this list.
  Install them in the machine (step 4).

### /intake

`/intake` needs two more items in the machine:

1. The skill `epic`. `/intake` reads a template of this skill. Use
   `skills=bdm-harvest intake epic`.
2. A Linear MCP server. Give the machine read-only access, limited to the
   team:
   - In Linear, go to Settings, then Security & access, then Personal API
     keys. Make a key with only the Read permission, for the one team.
   - In the machine, add the server. `read -rs` keeps the key out of the
     shell history:

     ```sh
     read -rs KEY
     claude mcp add --scope user --transport http linear \
       https://mcp.linear.app/mcp/readonly --header "Authorization: Bearer $KEY"
     unset KEY
     ```

Do not use the browser login of Linear in the machine. That login gives each
agent in the machine all your rights in Linear, with write access.

## Rules and known limits

- `--isolate-network` does not block the LAN. The machine reaches the router
  and possibly other devices of the LAN.
- An agent without a sandbox is root in the machine. Only the border of the
  machine protects the Mac.
- Keep `bd` and the Codex programs in `/usr/local/bin`. Put no program other
  than `claude` in `~/.local/bin`: the Linux sandbox of Codex then fails for
  each command (bead bdd-xtq).
- A sandboxed Codex session starts its work approximately 2.5 minutes late
  (bead bdd-fb4). `bdm` shows `idle` in this time.
- To run a command from the Mac, use a login shell:
  `orb run -m <machine> bash -lc '<command>'`. Other shells do not have
  `~/.cargo/bin` and `~/.local/bin` in the `PATH`.
- To update `bdm` in the machine:
  `cargo install --git https://github.com/bbrh/beadmux --locked beadmux`.
- Claude Code updates itself in the machine.
- To delete a machine: `bdm-machine backup <machine>`, then
  `orb delete <machine>`. All data of the machine is lost, also each commit
  that is not pushed.

## Beads data with a Dolt remote

`bdm-machine project` stops when the beads workspace on the Mac has a Dolt
remote (`bd dolt remote list`). Such a workspace gets its data from the
remote, not from an export. This case is not automated and not tested. Clone
the project without the project directory, then set up `bd` in the clone by
hand.

A workspace that keeps `.beads/issues.jsonl` in git uses the usual procedure.
After the move, `git status` can show this file as changed. This case is not
tested.

## Files

| File | Function |
| --- | --- |
| `bdm-machine` | The command. |
| `cloud-init.yaml` | The system packages of a new machine. |
| `provision.sh` | Runs in the machine: the user tools and `bdm`. |
| `tools.sh` | Runs in the machine: your packages, the login shell and the files of zsh. |
| `beads-import.sh` | Runs in the machine: the beads database from an export. |
| `check-isolation.sh` | Runs on the Mac: the isolation check. |

## Test record

Tested on 2026-12-24 with OrbStack 2.2.5 on a new machine, which was deleted
after the test:

- `new`: 284 seconds, isolation check with no failure. `new --continue`: 6
  seconds.
- `sync`: 3 skills and the global `CLAUDE.md`, with equal checksums. A changed
  copy in the machine was replaced.
- `project`: a clone of a public repository, and the move of 225 beads and 14
  memories. After the move, the clone had no changed file, no new commit and
  no Dolt remote.
- `backup` and `list`.
- A sandboxed Codex session, started with `bdm start --no-prompt`: commands,
  `bd` read and write, and a commit work in the sandbox. The project root, the
  home directory and the network are blocked.

Tested on 2026-12-26 on Linux, with substitutes for `orb`, `git clone` and
the `gh` of the machine: the selection of the owner and the repositories
(with the real `gh`), the token step, the clones, a second run with a
recorded selection, a clone that fails and a text that is not a token.

Tested on 2026-12-26 on Linux, with substitutes for `orb`, `sudo` and
`dpkg-query`: `sync` and `list` with the settings `packages`, `shell` and
`setup`, a bad package name and a bad shell name. The `~/.zshenv` and the
`~/.zshrc` of `tools.sh` were read by zsh 5.9 with `zoxide`.

Tested on 2026-12-29 on Linux, with substitutes for `orb` and for the `bd` of
the machine: `project`, `backup` and `list` with four projects in one machine,
a settings file of the older version, an export that fails and a bad project
name.

Not tested: the install of the packages with apt, the change of the login
shell, the copy of the terminal definition, `fzf` in zsh, and `bdm` with
zsh as the login shell.

Not tested: `new --repos` and `repos` with a real machine and a real token,
the logins, the clone of a private repository, a beads workspace
with a Dolt remote or with a tracked `.beads/issues.jsonl`, the Linear MCP
server with an API key, and `/intake` in a machine.

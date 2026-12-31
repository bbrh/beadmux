//! The sandbox rules of a bead agent session (ARCHITECTURE 8.13): the paths
//! that the agent can write and read, the network domains and the
//! environment variables. [`SandboxRules::for_session`] reads the file
//! system only for the real paths of the Unix sockets. [`program_read_paths`]
//! reads it to find a program, and [`SandboxRules::add_deny_read_entries`]
//! lists directories. The agent definition
//! maps the lists into its own settings or configuration ([`SandboxDef`]).
//!
//! The agent can always write its working directory. The write list adds
//! only what `git commit` in a worktree and `bd` need:
//!
//! - `<common git dir>/objects`, `refs/heads/bead`, `logs/refs/heads/bead`,
//!   `packed-refs.lock` and the administrative directory of the worktree.
//!   A branch that the operator chose, for example `bug/abc-123`, adds the
//!   directory of its ref: `refs/heads/bug` and `logs/refs/heads/bug`. The
//!   agent cannot move other branches, for example `main`.
//! - The workspace (`.beads`) and the gate lock `<workspace>.gate.lock`
//!   that `bd` writes next to it.
//! - The Dolt root of the session. The embedded Dolt of `bd` writes
//!   `config_global.json` below `$DOLT_ROOT_PATH`, else below the home
//!   directory, where `~/.dolt/creds` can have DoltHub keys. Thus the
//!   session gets its own empty Dolt root.
//! - The result directory of a helper session (a session with an owner,
//!   ARCHITECTURE 8.20), where the agent writes its result file. The
//!   settings file and the plan file in the same session directory hold
//!   the sandbox settings, so they stay out of reach.
//!
//! The deny list keeps the files that make the git of the host run a
//! command, or send the bead data elsewhere, out of reach: `commondir`,
//! `gitdir`, `config.worktree` and `modules` of the administrative
//! directory, the `.git` file of the worktree, and `config.yaml`,
//! `metadata.json`, the port file `dolt-server.port`, `.env` and the git
//! hooks of `bd` (`hooks`) of the workspace. A session in the project root
//! can write the common git directory, but not its `config`,
//! `config.worktree`, `commondir`, `hooks`, `worktrees`, `modules` and
//! `info`, and not the worktrees of the other sessions, the `.claude`
//! directory and `.mcp.json`. git reads its configuration from the
//! directory in `commondir`, and the configuration of each submodule from
//! `modules`. For each hooks directory of git ([`GitDirs::hooks`], from
//! `core.hooksPath`) in the working directory or in a write path, the deny
//! list has the first component of its path below that directory. The
//! steps on the way to a hooks directory ([`GitDirs::hook_steps`]) get the
//! same rule. The rule compares the text form and the real form of each
//! write path. A hooks directory or a step that the agent can still change
//! fails the start.
//!
//! The read rules deny the home directory and allow the project, the
//! worktree, the write paths, the git identity (`~/.gitconfig`,
//! `~/.config/git`), the Rust toolchain (`~/.cargo`, `~/.rustup`), and the
//! `bdm` program with the directory of the slot for heavy commands
//! ([`crate::heavy`]) and the directory of the last usage limits
//! ([`crate::capacity`]). The narrower path wins. A `bd` program below the
//! home directory, for example `~/.local/bin/bd`, gets a read rule for its file and for the targets of
//! its symbolic links ([`program_read_paths`]), not for its directory. The
//! program of an agent gets the same rule on a system where its sandbox
//! starts the program again inside the sandbox (Codex on Linux).
//!
//! The Codex profile cannot deny the home directory itself, so it gets a
//! list of entries ([`SandboxRules::add_deny_read_entries`]). On Linux, a
//! read path below a denied directory does not open, so the list there has
//! no directory above a read path. It also has no symbolic link, but the
//! real path of the link.
//!
//! In the `bd` server mode ([`BdServer`]), `bd` connects to its Dolt
//! server. The repository supplies `metadata.json`, so the server of this
//! file does not change the rules. Only the global settings do: a Unix
//! socket must be in `agent.sandbox_sockets`, and a local port opens with
//! `agent.sandbox_local_ports`, because the sandbox of Claude Code can open
//! all local ports or none.
//!
//! The same two settings open another local service of the operator, for
//! example a database for the tests. They apply to each sandboxed session,
//! also outside the `bd` server mode.
//!
//! [`SandboxDef`]: crate::agent::def::SandboxDef

use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};

use crate::agent::def::{
    DENY_READ_ENTRIES_PLACEHOLDER, SandboxDef, WRITE_FILE_ENTRIES_PLACEHOLDER,
};
use crate::config::AgentSection;
use crate::error::{CoreError, Result};
use crate::worktree::{BRANCH_PREFIX, GitDirs, branch_dir, resolve_path, worktrees_root};

/// The paths below the home directory that a sandboxed agent can always
/// read: the git identity for `git commit`, and the Rust toolchain.
pub const HOME_READ_PATHS: [&str; 4] = [".gitconfig", ".config/git", ".cargo", ".rustup"];

/// The variable of the Dolt root of a sandboxed session.
pub const DOLT_ROOT_ENV: &str = "DOLT_ROOT_PATH";

/// The file and network rules of one sandboxed session. The paths are
/// absolute and in the order of their first use.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SandboxRules {
    /// The working directory of the session.
    pub workdir: String,
    /// The paths that the agent can write, next to its working directory.
    pub write: Vec<String>,
    /// The paths in `write` that are lock files. They can be absent at the
    /// start and exist later.
    pub write_locks: Vec<String>,
    /// The names of [`CODEX_PROTECTED_NAMES`] below each path in `write` that
    /// is a file. Empty until [`Self::add_write_file_entries`].
    pub write_file_entries: Vec<String>,
    /// The paths that the agent cannot write, also inside `write`.
    pub deny_write: Vec<String>,
    /// The paths that the agent can read inside `deny_read`.
    pub read: Vec<String>,
    /// The paths that the agent cannot read.
    pub deny_read: Vec<String>,
    /// `deny_read` for a sandbox that cannot allow only the metadata of a
    /// directory (Codex). Empty until [`Self::add_deny_read_entries`].
    pub deny_read_entries: Vec<String>,
    /// The network domains that the agent can reach.
    pub domains: Vec<String>,
    /// The extra environment variables that the agent gets from the
    /// environment of `bdm agent-exec` (setting `agent.sandbox_env`).
    pub env: Vec<String>,
    /// The variables that a sandboxed session gets next to the variables of
    /// the launch plan: [`DOLT_ROOT_ENV`].
    pub vars: Vec<(String, String)>,
    /// The Dolt server of the workspace in the `bd` server mode.
    pub bd_server: Option<BdServer>,
    /// The Unix socket paths that the agent can connect to: the setting
    /// `agent.sandbox_sockets`, each with its real path when it is
    /// different.
    pub unix_sockets: Vec<String>,
    /// True when the agent can connect to all local ports and listen on
    /// them: the setting `agent.sandbox_local_ports`.
    pub local_ports: bool,
}

/// The Dolt server of a workspace in the `bd` server mode, from
/// `<workspace>/metadata.json` of `bd` 1.3.4.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BdServer {
    /// `dolt_server_socket`: the paths of the Unix socket. The second path
    /// is the real path, when it is different, because the sandbox can
    /// compare the real path.
    Socket(Vec<PathBuf>),
    /// `dolt_server_host` (default `127.0.0.1`), and the port of
    /// `dolt-server.port` or of `dolt_server_port`.
    Port {
        /// The host name or the IP address.
        host: String,
        /// The port, `None` when `bd` finds the port itself.
        port: Option<u16>,
    },
}

impl BdServer {
    /// Reads the Dolt server of the workspace. A `dolt_mode` other than
    /// `embedded`, for example `server` or `proxied-server`, or a
    /// `dolt_server_host` on another machine, selects the server mode.
    /// `None`: the embedded mode, or no readable `metadata.json`. As for
    /// `bd`, the port file `<workspace>/dolt-server.port` wins over
    /// `dolt_server_port`.
    pub fn of_workspace(workspace: &Path) -> Option<Self> {
        let bytes = std::fs::read(workspace.join("metadata.json")).ok()?;
        let meta: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
        let field = |name: &str| {
            meta[name]
                .as_str()
                .map(str::trim)
                .filter(|text| !text.is_empty())
        };
        let host = field("dolt_server_host");
        let server_mode =
            field("dolt_mode").is_some_and(|mode| !mode.eq_ignore_ascii_case("embedded"));
        if !server_mode && host.is_none_or(is_loopback) {
            return None;
        }
        if let Some(socket) = field("dolt_server_socket") {
            let path = workspace.join(socket);
            let mut paths = vec![path.clone()];
            if let Some(real) = real_path(&path)
                && real != path
            {
                paths.push(real);
            }
            return Some(Self::Socket(paths));
        }
        let port_file = std::fs::read_to_string(workspace.join(PORT_FILE))
            .ok()
            .and_then(|text| text.trim().parse().ok());
        let port = port_file.or_else(|| match &meta["dolt_server_port"] {
            serde_json::Value::Number(n) => n.as_u64(),
            serde_json::Value::String(text) => text.trim().parse().ok(),
            _ => None,
        });
        Some(Self::Port {
            host: host.unwrap_or("127.0.0.1").to_owned(),
            port: port
                .and_then(|port| u16::try_from(port).ok())
                .filter(|&p| p > 0),
        })
    }

    /// True for a port on this machine.
    pub fn is_local_port(&self) -> bool {
        matches!(self, Self::Port { host, .. } if is_loopback(host))
    }

    /// True when the global settings allow the server: a path of the socket
    /// is in `sockets` ([`socket_paths`]), or the port is local and
    /// `local_ports` (`agent.sandbox_local_ports`) is on.
    pub fn allowed(&self, sockets: &[String], local_ports: bool) -> bool {
        match self {
            Self::Socket(paths) => paths
                .iter()
                .any(|path| sockets.iter().any(|socket| Path::new(socket) == path)),
            Self::Port { .. } => local_ports && self.is_local_port(),
        }
    }
}

/// The port file of `bd` 1.3.4 in the workspace. `bd` reads the port of its
/// Dolt server from this file before `dolt_server_port` of `metadata.json`.
pub const PORT_FILE: &str = "dolt-server.port";

/// The well-known credential paths in the home directory. The Codex deny
/// list always has them, also when they do not exist at the start
/// ([`SandboxRules::add_deny_read_entries`]).
pub const CREDENTIAL_PATHS: [&str; 12] = [
    ".ssh",
    ".aws",
    ".netrc",
    ".docker",
    ".kube",
    ".gnupg",
    ".config/gh",
    ".npmrc",
    ".pypirc",
    ".git-credentials",
    ".config/gcloud",
    ".azure",
];

/// The directories of the kernel. Each command needs them, so the target of
/// a symbolic link in them is not denied
/// ([`SandboxRules::add_deny_read_entries`]).
const SYSTEM_DIRS: [&str; 2] = ["/dev", "/proc"];

/// The names that Codex 0.180 keeps read-only below each write path
/// ([`SandboxRules::add_write_file_entries`]).
pub const CODEX_PROTECTED_NAMES: [&str; 4] = [".git", ".agents", ".codex", ".aws"];

/// The lock of git for `packed-refs` in the common git directory.
const PACKED_REFS_LOCK: &str = "packed-refs.lock";

/// The end of the system prompt of a session that cannot make
/// [`PACKED_REFS_LOCK`] ([`SandboxRules::packed_refs_note`]).
const PACKED_REFS_NOTE: &str = "\
In this sandbox, `git commit` and `git reset` can print \"error: Unable to create '.../packed-refs.lock': Read-only file system\". \
With the exit status 0, the command was successful: do not do it again. \
You cannot delete or rename a branch or run `git pack-refs` or `git gc` here. Ask the operator to do this.";

/// The home directory of the user, for the `~/` paths of the settings.
pub fn home_dir() -> Option<PathBuf> {
    directories::BaseDirs::new().map(|dirs| dirs.home_dir().to_path_buf())
}

/// The paths of `agent.sandbox_sockets`, with `~/` replaced, each followed
/// by its real path when it is different.
pub fn socket_paths(section: &AgentSection, home: Option<&Path>) -> Result<Vec<String>> {
    let mut list = Vec::new();
    for path in &section.sandbox_sockets {
        let path = expand_home(path, home)?;
        add(&mut list, &path)?;
        if let Some(real) = real_path(&path) {
            add(&mut list, &real)?;
        }
    }
    Ok(list)
}

impl std::fmt::Display for BdServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Socket(paths) => match paths.first() {
                Some(path) => write!(f, "the Unix socket {}", path.display()),
                None => f.write_str("a Unix socket"),
            },
            Self::Port {
                host,
                port: Some(port),
            } => write!(f, "the port {host}:{port}"),
            Self::Port { host, port: None } => write!(f, "a port on {host}"),
        }
    }
}

/// The paths below the home directory `home` that a sandboxed agent must
/// read to run a program: the program file and, for a symbolic link, each
/// link target up to the real file. `program` is the setting
/// `beads.bd_path` for `bd`, or the command of an agent whose sandbox
/// starts the agent program again
/// ([`crate::agent::def::SandboxDef::program_read_systems`]). A name
/// without a directory comes from the first directory of `search` (the
/// `PATH`) that has an executable file of this name, as in the shell. The
/// result is empty when the program is not below the home directory, or
/// when the function does not find the program. The rules do not open the
/// directory of the program, for example `~/.local/bin`: the directory can
/// hold the other tools of the user. It blocks the thread.
pub fn program_read_paths(program: &str, search: Option<&OsStr>, home: &Path) -> Vec<PathBuf> {
    let Some(program) = find_program(program, search) else {
        return Vec::new();
    };
    let homes = [home.to_path_buf(), resolve_path(home)];
    let mut list = Vec::new();
    for path in link_chain(&program) {
        if homes.iter().any(|home| path.starts_with(home)) && !list.contains(&path) {
            list.push(path);
        }
    }
    list
}

/// The absolute path of the program `name`: `name` itself when it has a
/// directory, else the first executable file `name` in the directories of
/// `search`.
fn find_program(name: &str, search: Option<&OsStr>) -> Option<PathBuf> {
    let direct = Path::new(name);
    if direct.components().count() > 1 {
        return std::path::absolute(direct)
            .ok()
            .filter(|path| is_program(path));
    }
    std::env::split_paths(search?)
        .filter(|dir| !dir.as_os_str().is_empty())
        .filter_map(|dir| std::path::absolute(dir.join(name)).ok())
        .find(|path| is_program(path))
}

/// True when `path` is a file that the user can run. A symbolic link
/// counts when its target does.
fn is_program(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|meta| {
        #[cfg(unix)]
        let executable = std::os::unix::fs::PermissionsExt::mode(&meta.permissions()) & 0o111 != 0;
        #[cfg(not(unix))]
        let executable = true;
        meta.is_file() && executable
    })
}

/// `program`, then each entry that the system reads to open it: the entry
/// in its real directory, and the same for each target while the entry is a
/// symbolic link. The last path is the real path of the program.
fn link_chain(program: &Path) -> Vec<PathBuf> {
    // The limit of Linux. macOS stops at 32 links.
    const MAX_LINKS: usize = 40;
    let mut list = vec![program.to_path_buf()];
    let mut current = program.to_path_buf();
    for _ in 0..=MAX_LINKS {
        let Some((dir, name)) = current.parent().zip(current.file_name()) else {
            break;
        };
        let Ok(dir) = std::fs::canonicalize(dir) else {
            break;
        };
        let entry = dir.join(name);
        let target = std::fs::read_link(&entry);
        list.push(entry);
        match target {
            Ok(target) => current = dir.join(target),
            Err(_) => break,
        }
    }
    list
}

/// The directories below `home` that are above a path of `read`, in the
/// text form and in the real form of the path. A sandbox that cannot open a
/// read path below a denied directory
/// ([`crate::agent::def::SandboxDef::nested_read_systems`]) does not deny
/// these directories, so its commands can see the names in them
/// ([`SandboxRules::add_deny_read_entries`]). A directory at or below a
/// path of `read` is not in the list: the agent can read it. It blocks the
/// thread.
pub fn open_dirs(read: &[PathBuf], home: &Path) -> Vec<PathBuf> {
    let homes = [home.to_path_buf(), resolve_path(home)];
    let mut forms = Vec::new();
    for path in read {
        push_forms(&mut forms, path);
    }
    let mut dirs = Vec::new();
    for dir in forms.iter().flat_map(|path| path.ancestors().skip(1)) {
        let below_home = homes
            .iter()
            .any(|home| dir != home && dir.starts_with(home));
        let readable = read.iter().any(|path| dir.starts_with(path));
        if below_home && !readable && !dirs.iter().any(|item| item == dir) {
            dirs.push(dir.to_path_buf());
        }
    }
    dirs.sort();
    dirs
}

/// The real path of `path`. The socket can be absent before its server
/// starts, so the real path of its directory is the fallback.
fn real_path(path: &Path) -> Option<PathBuf> {
    std::fs::canonicalize(path).ok().or_else(|| {
        let dir = std::fs::canonicalize(path.parent()?).ok()?;
        Some(dir.join(path.file_name()?))
    })
}

fn is_loopback(host: &str) -> bool {
    let host = host.trim_start_matches('[').trim_end_matches(']');
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// The input of [`SandboxRules::for_session`].
#[derive(Debug, Clone, Copy)]
pub struct SandboxInput<'a> {
    /// The home directory. `None`: no read rules, and `~/` paths are errors.
    pub home: Option<&'a Path>,
    /// The project root (the main checkout).
    pub project_root: &'a Path,
    /// The directory where the agent runs.
    pub workdir: &'a Path,
    /// The workspace (`.beads`).
    pub workspace: &'a Path,
    /// The Dolt root of the session, `<data>/sessions/<name>/dolt`.
    pub dolt_root: &'a Path,
    /// The result directory of a helper session,
    /// `<data>/sessions/<name>/result` (ARCHITECTURE 8.20). `None` for a
    /// session without an owner.
    pub result_dir: Option<&'a Path>,
    /// The directory of the slot for heavy commands, `<data>/pool`
    /// ([`crate::heavy`]). The agent can only read it.
    pub pool_dir: &'a Path,
    /// The directory of the last usage limits, `<data>/capacity`
    /// ([`crate::capacity`]). The agent can only read it. The locks and the
    /// session ids are in another directory, which stays closed.
    pub capacity_dir: &'a Path,
    /// The worktree of the session, if it has one.
    pub worktree: Option<&'a Path>,
    /// The branch of the worktree when the operator chose it at the start,
    /// for example `bug/abc-123` (8.9). The agent can write the directory of
    /// its ref, for example `refs/heads/bug`.
    pub branch: Option<&'a str>,
    /// The git directories. `None` outside git.
    pub git: Option<&'a GitDirs>,
    /// The `[agent]` section: the extra paths, domains and names.
    pub section: &'a AgentSection,
    /// The domains of the agent definition.
    pub agent_domains: &'a [String],
    /// The Dolt server of the workspace in the `bd` server mode.
    pub bd_server: Option<&'a BdServer>,
}

impl SandboxRules {
    /// Makes the rules of one session. A session with a worktree needs the
    /// administrative directory of the worktree in `input.git`.
    pub fn for_session(input: &SandboxInput<'_>) -> Result<Self> {
        let mut rules = Self {
            workdir: text(input.workdir)?,
            ..Self::default()
        };
        let workspace = input.workspace;
        add(&mut rules.write, workspace)?;
        rules.add_write_lock(&suffixed(workspace, ".gate.lock"))?;
        // The port file gives the port of the Dolt server before
        // `metadata.json` (`BdServer::of_workspace`). `bd hooks install`
        // puts the git hooks of `bd` in `hooks`, and git runs them on the
        // host when `core.hooksPath` points there.
        for name in ["config.yaml", "metadata.json", PORT_FILE, ".env", "hooks"] {
            add(&mut rules.deny_write, &workspace.join(name))?;
        }
        add(&mut rules.write, input.dolt_root)?;
        rules
            .vars
            .push((DOLT_ROOT_ENV.to_owned(), text(input.dolt_root)?));
        // Only this directory: the session directory also holds the
        // settings file and the plan file with the sandbox settings.
        if let Some(dir) = input.result_dir {
            add(&mut rules.write, dir)?;
        }
        match (input.git, input.worktree) {
            (Some(git), Some(tree)) => {
                let admin = git
                    .admin
                    .as_deref()
                    .ok_or_else(|| CoreError::WorktreeState {
                        path: input.workdir.to_path_buf(),
                        reason: "git does not know the administrative directory of the worktree"
                            .to_owned(),
                    })?;
                let common = &git.common;
                let bead_refs = BRANCH_PREFIX.trim_end_matches('/');
                add(&mut rules.write, &common.join("objects"))?;
                add(&mut rules.write, &common.join("refs/heads").join(bead_refs))?;
                add(
                    &mut rules.write,
                    &common.join("logs/refs/heads").join(bead_refs),
                )?;
                // git replaces a ref with a rename of `<ref>.lock`, and
                // bubblewrap cannot rename a file over a bind. Thus the rule
                // is for the directory of the branch.
                if let Some(dir) = input.branch.and_then(branch_dir) {
                    add(&mut rules.write, &common.join("refs/heads").join(dir))?;
                    add(&mut rules.write, &common.join("logs/refs/heads").join(dir))?;
                }
                rules.add_write_lock(&common.join(PACKED_REFS_LOCK))?;
                add(&mut rules.write, admin)?;
                for name in ["commondir", "gitdir", "config.worktree", "modules"] {
                    add(&mut rules.deny_write, &admin.join(name))?;
                }
                // The `.git` file tells the git of the host which directory
                // to use in the worktree.
                add(&mut rules.deny_write, &tree.join(".git"))?;
            }
            (Some(git), None) => {
                add(&mut rules.write, &git.common)?;
                let names = [
                    "config",
                    "config.worktree",
                    "commondir",
                    "hooks",
                    "worktrees",
                    "modules",
                    "info",
                ];
                for name in names {
                    add(&mut rules.deny_write, &git.common.join(name))?;
                }
                // The worktrees of the other sessions can be below the
                // project root, which this session can write.
                let trees = worktrees_root(&git.toplevel, &input.section.worktree_dir);
                add(&mut rules.deny_write, &trees)?;
                // The settings, hook scripts and MCP servers that an
                // unsandboxed project session loads.
                for dir in [input.project_root, git.toplevel.as_path()] {
                    for name in [".claude", ".mcp.json"] {
                        add(&mut rules.deny_write, &dir.join(name))?;
                    }
                }
            }
            (None, _) => {}
        }
        for path in &input.section.sandbox_write {
            add(&mut rules.write, &expand_home(path, input.home)?)?;
        }
        if let Some(git) = input.git {
            rules.deny_hooks(git)?;
        }

        if let Some(home) = input.home {
            add(&mut rules.deny_read, home)?;
            add(&mut rules.read, input.project_root)?;
            if let Some(git) = input.git {
                add(&mut rules.read, &git.toplevel)?;
                add(&mut rules.read, &git.common)?;
            }
            if let Some(tree) = input.worktree {
                add(&mut rules.read, tree)?;
            }
            add(&mut rules.read, input.workdir)?;
            for path in rules.write.clone() {
                push_unique(&mut rules.read, path);
            }
            // Read access is sufficient for a lock, and the agent cannot
            // replace the slot files or change the limits.
            add(&mut rules.read, input.pool_dir)?;
            add(&mut rules.read, input.capacity_dir)?;
            for name in HOME_READ_PATHS {
                add(&mut rules.read, &home.join(name))?;
            }
            for path in &input.section.sandbox_read {
                add(&mut rules.read, &expand_home(path, input.home)?)?;
            }
        }

        let domains = input
            .agent_domains
            .iter()
            .chain(&input.section.sandbox_domains);
        for domain in domains {
            push_unique(&mut rules.domains, domain.clone());
        }
        for name in &input.section.sandbox_env {
            push_unique(&mut rules.env, name.clone());
        }
        rules.unix_sockets = socket_paths(input.section, input.home)?;
        rules.local_ports = input.section.sandbox_local_ports;
        rules.bd_server = input.bd_server.cloned();
        Ok(rules)
    }

    /// Limits the rules to a reader session (ARCHITECTURE 8.40). The agent
    /// writes only `result_dir`, next to its throwaway worktree. It reads
    /// neither the project root nor the git directory nor the workspace,
    /// because they can hold other issues and the credentials of a tracker.
    /// Its commands have no network and no socket. The extra paths of the
    /// operator do not apply. Call it before [`Self::add_host_rules`].
    pub fn restrict_to_reading(
        &mut self,
        workspace: &Path,
        git_dir: Option<&Path>,
        result_dir: &Path,
    ) -> Result<()> {
        let workdir = PathBuf::from(&self.workdir);
        self.write.clear();
        self.write_locks.clear();
        add(&mut self.write, result_dir)?;
        self.deny_write
            .retain(|path| Path::new(path).starts_with(&workdir));
        self.read.clear();
        if !self.deny_read.is_empty() {
            add(&mut self.read, &workdir)?;
            add(&mut self.read, result_dir)?;
        }
        add(&mut self.deny_read, workspace)?;
        // Old commits can have the issues of the workspace.
        if let Some(dir) = git_dir {
            add(&mut self.deny_read, dir)?;
        }
        self.env.retain(|name| !name.starts_with("LINEAR_"));
        self.vars.clear();
        self.domains.clear();
        self.unix_sockets.clear();
        self.local_ports = false;
        self.bd_server = None;
        Ok(())
    }

    /// Limits the rules to the checks of a voyage (ARCHITECTURE 8.43). The
    /// commands run code of an agent. They write the throwaway worktree, the
    /// result directory and the extra paths of the operator. They cannot move
    /// a branch or read the workspace, which can hold the credentials of a
    /// tracker. The git directory stays readable for `git status`. Call it
    /// before [`Self::add_host_rules`].
    pub fn restrict_to_checks(
        &mut self,
        workspace: &Path,
        project_roots: &[&Path],
        git_dir: Option<&Path>,
    ) -> Result<()> {
        let gate = suffixed(workspace, ".gate.lock");
        let closed = |path: &Path| {
            path.starts_with(workspace)
                || path == gate
                || git_dir.is_some_and(|dir| path.starts_with(dir))
        };
        self.write.retain(|path| !closed(Path::new(path)));
        self.write_locks.retain(|path| !closed(Path::new(path)));
        // The project root holds the workspace.
        self.read.retain(|path| {
            let path = Path::new(path);
            git_dir == Some(path) || !(closed(path) || project_roots.contains(&path))
        });
        add(&mut self.deny_read, workspace)?;
        self.env.retain(|name| !name.starts_with("LINEAR_"));
        self.bd_server = None;
        Ok(())
    }

    /// Denies writes to the hooks directories of git and to the steps on
    /// the way to them ([`GitDirs::hooks`], [`GitDirs::hook_steps`]), because
    /// the git of the host runs the hooks outside the sandbox. A write root
    /// is the working directory or a write path, in its text form and in its
    /// real form ([`resolve_path`]): the sandbox resolves the symbolic links
    /// of a write path. For each of these paths below a form of a write
    /// root, the deny covers the first component of the path below that
    /// form. Thus the agent cannot make or replace a directory or a symbolic
    /// link on the way. A component that is a write root, or holds one, gets
    /// no deny: a deny would block that write root.
    ///
    /// When the agent can still change the way to the hooks, the result is
    /// [`CoreError::SandboxHooks`]: a hooks directory or a step that is a
    /// write root, or that is below a write root, and that no deny covers.
    /// The sandbox lets the agent empty and remove the entry of a write
    /// root, and then make a symbolic link in its place. Thus a step at a
    /// write root fails also when it is a directory at the start, for
    /// example the worktree before the `..` of
    /// `core.hooksPath = ../shared/hooks`.
    fn deny_hooks(&mut self, git: &GitDirs) -> Result<()> {
        let mut roots: Vec<PathBuf> = Vec::new();
        for root in std::iter::once(&self.workdir).chain(&self.write) {
            let root = PathBuf::from(root);
            let real = resolve_path(&root);
            for form in [root, real] {
                if !roots.contains(&form) {
                    roots.push(form);
                }
            }
        }
        // A deny of a symbolic link can also block the write roots below
        // its target.
        let holds_root = |path: &Path| {
            [path.to_path_buf(), resolve_path(path)]
                .iter()
                .any(|form| roots.iter().any(|root| root.starts_with(form)))
        };
        for path in git.hooks.iter().chain(&git.hook_steps) {
            for root in &roots {
                let below = path.strip_prefix(root).map(|rest| rest.components().next());
                let Ok(Some(Component::Normal(name))) = below else {
                    continue;
                };
                let first = root.join(name);
                if !holds_root(&first) {
                    add(&mut self.deny_write, &first)?;
                }
            }
        }
        let covered = |path: &Path| self.deny_write.iter().any(|deny| path.starts_with(deny));
        let hooks = git.hooks.iter().map(|path| (path, false));
        let steps = git.hook_steps.iter().map(|path| (path, true));
        for (path, step) in hooks.chain(steps) {
            if roots.iter().any(|root| path.starts_with(root)) && !covered(path) {
                return Err(CoreError::SandboxHooks {
                    path: path.clone(),
                    step,
                });
            }
        }
        Ok(())
    }

    /// Makes [`Self::deny_read_entries`] from [`Self::deny_read`]. git
    /// reads the metadata of each ancestor of the working directory, but the
    /// Codex sandbox denies also the metadata of a denied directory. Thus a
    /// denied path that is the working directory or an ancestor of it is
    /// replaced by the entries of each directory on the path down to the
    /// working directory, without the next directory on the path. The walk
    /// stops at a directory that the agent can read or write. An entry that
    /// is a read or write path is not denied, because it has its own rule.
    /// Hidden entries are included. `bdm` lists the directories at each
    /// start and resume. An error of a listing fails the start.
    ///
    /// `nested_read` tells if a read path below a denied directory opens
    /// ([`crate::agent::def::SandboxDef::nested_read_systems`]). With it, an
    /// entry that contains a read path is denied: the narrower path wins.
    /// Without it, the deny wins (bubblewrap hides the denied directory), so
    /// no read path can be below a denied entry. Thus the walk also goes
    /// down to each read path that is not a write path, in its text form
    /// and in its real form ([`resolve_path`]), and denies the entries next
    /// to the way. An entry that contains only write paths is denied in the
    /// two cases: a write path below a denied directory stays writable.
    ///
    /// A directory above a denied path can be a symbolic link, for example
    /// `/var` on macOS. Then the real form of a read path does not start
    /// with the denied path. Thus the walk and the credential paths compare
    /// each entry in two forms ([`entry_forms`]).
    ///
    /// With `nested_read`, a symbolic link is denied at its own path.
    /// Without it, no link is in the list, because bubblewrap cannot mount
    /// on a link and then no command runs. The list has the real path of the
    /// link in its place ([`deny_link_targets`]). A link whose real path is,
    /// contains or is below the working directory, a read path or a write
    /// path adds no entry. The rules of the real path still apply to the
    /// target.
    ///
    /// The list is a snapshot, so an entry made after the start is not
    /// denied. Thus each path of [`CREDENTIAL_PATHS`] in `home` is also
    /// denied, also when it does not exist. A credential path that is a read
    /// or write path, or that contains a path of the walk, is not denied.
    pub fn add_deny_read_entries(&mut self, home: Option<&Path>, nested_read: bool) -> Result<()> {
        let workdir = PathBuf::from(&self.workdir);
        let allowed = |path: &Path| {
            self.read
                .iter()
                .chain(&self.write)
                .any(|item| Path::new(item) == path)
        };
        // The paths that cannot be below a denied entry.
        let mut open = vec![workdir.clone()];
        if !nested_read {
            for path in self.read.iter().filter(|path| !self.write.contains(path)) {
                push_forms(&mut open, Path::new(path));
            }
        }
        let above_open = |path: &Path| open.iter().any(|item| item.starts_with(path));
        // The paths with a rule, for the check of a symbolic link.
        let mut ruled = Vec::new();
        for path in std::iter::once(&self.workdir)
            .chain(&self.read)
            .chain(&self.write)
        {
            push_forms(&mut ruled, Path::new(path));
        }
        let leads_to_rule = |link: &Path| {
            let real = resolve_path(link);
            ruled
                .iter()
                .any(|path| path.starts_with(&real) || real.starts_with(path))
        };
        let mut entries = Vec::new();
        for denied in &self.deny_read {
            let root = PathBuf::from(denied);
            if !above_open(&root) {
                push_unique(&mut entries, denied.clone());
                continue;
            }
            let mut dirs = std::collections::VecDeque::from([root]);
            while let Some(dir) = dirs.pop_front() {
                if allowed(&dir) || open.contains(&dir) {
                    continue;
                }
                let list_error = |source| CoreError::SandboxList {
                    path: dir.clone(),
                    source,
                };
                let mut paths = Vec::new();
                for entry in std::fs::read_dir(&dir).map_err(list_error)? {
                    paths.push(entry.map_err(list_error)?.path());
                }
                paths.sort();
                for path in paths {
                    let forms = entry_forms(&path);
                    if forms
                        .iter()
                        .any(|form| allowed(form) || open.contains(form))
                    {
                        continue;
                    }
                    if forms.iter().any(|form| above_open(form)) && path.is_dir() {
                        dirs.push_back(path);
                    } else if !(path.is_symlink() && leads_to_rule(&path)) {
                        push_unique(&mut entries, text(&path)?);
                    }
                }
            }
        }
        if let Some(home) = home {
            for name in CREDENTIAL_PATHS {
                let path = home.join(name);
                let forms = entry_forms(&path);
                if !forms.iter().any(|form| allowed(form) || above_open(form)) {
                    push_unique(&mut entries, text(&path)?);
                }
            }
        }
        if !nested_read {
            entries = deny_link_targets(entries, leads_to_rule)?;
        }
        self.deny_read_entries = entries;
        Ok(())
    }

    /// Adds the lock file `path` to `write` and to `write_locks`.
    fn add_write_lock(&mut self, path: &Path) -> Result<()> {
        add(&mut self.write, path)?;
        add(&mut self.write_locks, path)
    }

    /// Makes [`Self::write_file_entries`]. On Linux, Codex makes an empty
    /// directory as a read-only mount point for each name of
    /// [`CODEX_PROTECTED_NAMES`] below a write path. Below a file this fails
    /// ("Not a directory"), and then no command runs. Codex does not protect
    /// a name that has its own write rule, and it ignores a write rule for a
    /// path that does not exist. Thus a write rule for each name below the
    /// file keeps the file writable and opens no other path. A lock file is a
    /// file also when it does not exist at the start.
    pub fn add_write_file_entries(&mut self) {
        let mut entries = Vec::new();
        for path in &self.write {
            if self.write_locks.contains(path) || Path::new(path).is_file() {
                for name in CODEX_PROTECTED_NAMES {
                    push_unique(&mut entries, format!("{path}/{name}"));
                }
            }
        }
        self.write_file_entries = entries;
    }

    /// The note for the agent about the lock of `packed-refs`. The Linux
    /// sandbox of Codex, which is the only one with
    /// [`Self::write_file_entries`], ignores a write rule for a path that
    /// does not exist. Thus git in a worktree cannot make the lock, and prints
    /// an error also for a successful commit. `None`: no note.
    pub fn packed_refs_note(&self) -> Option<&'static str> {
        let has_lock = |path: &String| Path::new(path).ends_with(PACKED_REFS_LOCK);
        (!self.write_file_entries.is_empty() && self.write_locks.iter().any(has_lock))
            .then_some(PACKED_REFS_NOTE)
    }

    /// Adds the rules that need the file system of the host, for the
    /// sandbox `sandbox` of the agent on the system `os` (a value of
    /// `std::env::consts::OS`): the read rules of the `bd` program
    /// `bd_path`, the read rules of the agent program `command` on a system
    /// of `program_read_systems`, and the list of the denied entries when
    /// the sandbox uses `{deny_read_entries}`. `search` is the `PATH`. It
    /// blocks the thread.
    pub fn add_host_rules(
        &mut self,
        sandbox: Option<&SandboxDef>,
        bd_path: &str,
        command: &str,
        search: Option<&OsStr>,
        home: Option<&Path>,
        os: &str,
    ) -> Result<()> {
        if let Some(home) = home {
            self.allow_program(&program_read_paths(bd_path, search, home))?;
            if sandbox.is_some_and(|sandbox| sandbox.reads_program(os)) {
                self.allow_program(&program_read_paths(command, search, home))?;
            }
        }
        if let Some(sandbox) = sandbox.filter(|sandbox| sandbox.uses(DENY_READ_ENTRIES_PLACEHOLDER))
        {
            self.add_deny_read_entries(home, sandbox.nested_read(os))?;
        }
        Ok(())
    }

    /// Lets the agent read a program below the home directory: `paths` is
    /// the result of [`program_read_paths`]. Without read rules (no home
    /// directory) the list stays the same. Call it before
    /// [`Self::add_deny_read_entries`].
    pub fn allow_program(&mut self, paths: &[PathBuf]) -> Result<()> {
        if self.deny_read.is_empty() {
            return Ok(());
        }
        for path in paths {
            add(&mut self.read, path)?;
        }
        Ok(())
    }

    /// The list of a placeholder of
    /// [`crate::agent::def::SANDBOX_LIST_PLACEHOLDERS`].
    pub fn list(&self, placeholder: &str) -> Option<&[String]> {
        let list: &[String] = match placeholder {
            "{workdir}" => std::slice::from_ref(&self.workdir),
            "{write_paths}" => &self.write,
            WRITE_FILE_ENTRIES_PLACEHOLDER => &self.write_file_entries,
            "{deny_write_paths}" => &self.deny_write,
            "{read_paths}" => &self.read,
            "{deny_read_paths}" => &self.deny_read,
            DENY_READ_ENTRIES_PLACEHOLDER => &self.deny_read_entries,
            "{domains}" => &self.domains,
            "{unix_sockets}" => &self.unix_sockets,
            _ => return None,
        };
        Some(list)
    }
}

/// Replaces `~/` at the start of `path` with the home directory.
pub fn expand_home(path: &Path, home: Option<&Path>) -> Result<PathBuf> {
    match path.strip_prefix("~") {
        Ok(rest) => home.map(|home| home.join(rest)).ok_or(CoreError::NoHomeDir),
        Err(_) => Ok(path.to_path_buf()),
    }
}

/// `path` with `suffix` after its last component.
fn suffixed(path: &Path, suffix: &str) -> PathBuf {
    let mut text = path.as_os_str().to_owned();
    text.push(suffix);
    PathBuf::from(text)
}

fn text(path: &Path) -> Result<String> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| CoreError::NonUtf8Path(path.to_path_buf()))
}

fn add(list: &mut Vec<String>, path: &Path) -> Result<()> {
    push_unique(list, text(path)?);
    Ok(())
}

fn push_unique(list: &mut Vec<String>, value: String) {
    if !list.contains(&value) {
        list.push(value);
    }
}

/// `entries` without the symbolic links, and with the real path of each link
/// at the end. These links add no real path:
///
/// - A link that `leads_to_rule`: the agent needs the target.
/// - A link to a path at or below another denied path, which hides it.
/// - A link to a missing path: there is nothing to read, and bubblewrap
///   possibly cannot make the mount point.
/// - A link into [`SYSTEM_DIRS`], for example `~/.bash_history` to
///   `/dev/null`.
///
/// It blocks the thread.
fn deny_link_targets(
    entries: Vec<String>,
    leads_to_rule: impl Fn(&Path) -> bool,
) -> Result<Vec<String>> {
    let (links, mut entries): (Vec<String>, Vec<String>) = entries
        .into_iter()
        .partition(|entry| Path::new(entry).is_symlink());
    let mut denied: Vec<PathBuf> = entries
        .iter()
        .map(|entry| resolve_path(Path::new(entry)))
        .collect();
    let mut targets: Vec<PathBuf> = links
        .iter()
        .map(Path::new)
        .filter(|link| link.exists() && !leads_to_rule(link))
        .map(resolve_path)
        .filter(|real| !SYSTEM_DIRS.iter().any(|dir| real.starts_with(dir)))
        .collect();
    // A directory comes before the paths below it.
    targets.sort();
    for real in targets {
        if !denied.iter().any(|path| real.starts_with(path)) {
            add(&mut entries, &real)?;
            denied.push(real);
        }
    }
    Ok(entries)
}

/// `path`, and its name below the real path ([`resolve_path`]) of its
/// directory. The second form is different when a directory above `path`
/// is a symbolic link. A link at `path` itself does not resolve. It blocks
/// the thread.
fn entry_forms(path: &Path) -> [PathBuf; 2] {
    let real = match (path.parent(), path.file_name()) {
        (Some(dir), Some(name)) => resolve_path(dir).join(name),
        _ => path.to_path_buf(),
    };
    [path.to_path_buf(), real]
}

/// Adds `path` and its real path ([`resolve_path`]) to `list`. It blocks
/// the thread.
fn push_forms(list: &mut Vec<PathBuf>, path: &Path) {
    for form in [path.to_path_buf(), resolve_path(path)] {
        if !list.contains(&form) {
            list.push(form);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(admin: Option<&str>) -> GitDirs {
        GitDirs {
            toplevel: PathBuf::from("/home/u/repo"),
            common: PathBuf::from("/home/u/repo/.git"),
            admin: admin.map(PathBuf::from),
            hooks: vec![PathBuf::from("/home/u/repo/.git/hooks")],
            hook_steps: Vec::new(),
        }
    }

    fn strings(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    /// A scratch directory in its real form, with an empty `home` in it.
    fn bd_home() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let home = root.join("home");
        std::fs::create_dir(&home).unwrap();
        (dir, root, home)
    }

    /// Makes the file `path` with the permission bits `mode`.
    fn bd_file(path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    fn bd_search(dirs: &[&Path]) -> std::ffi::OsString {
        std::env::join_paths(dirs).unwrap()
    }

    /// The rules of a session in `/repo` with the home directory `home`.
    fn bd_rules(home: Option<&Path>) -> SandboxRules {
        SandboxRules::for_session(&SandboxInput {
            home,
            project_root: Path::new("/repo"),
            workdir: Path::new("/repo"),
            workspace: Path::new("/repo/.beads"),
            dolt_root: Path::new("/data/sessions/bdm-x_1/dolt"),
            result_dir: None,
            pool_dir: Path::new("/data/pool"),
            capacity_dir: Path::new("/data/capacity"),
            worktree: None,
            branch: None,
            git: None,
            section: &AgentSection::default(),
            agent_domains: &[],
            bd_server: None,
        })
        .unwrap()
    }

    #[test]
    fn a_bd_below_home_gets_a_read_rule_for_its_file_only() {
        let (_dir, root, home) = bd_home();
        let bin = home.join(".local/bin");
        bd_file(&bin.join("bd"), 0o755);
        bd_file(&bin.join("other-tool"), 0o755);
        // The shell does not run a file without the execute permission.
        bd_file(&root.join("first/bd"), 0o644);
        let path = bd_search(&[&root.join("first"), &root.join("absent"), &bin]);

        let paths = program_read_paths("bd", Some(&path), &home);
        assert_eq!(paths, vec![bin.join("bd")]);
        // `beads.bd_path` with a directory does not use the `PATH`.
        let direct = bin.join("bd");
        assert_eq!(
            program_read_paths(direct.to_str().unwrap(), None, &home),
            vec![bin.join("bd")]
        );

        let mut rules = bd_rules(Some(&home));
        let before = rules.read.clone();
        rules.allow_program(&paths).unwrap();
        let added: Vec<&String> = rules.read.iter().skip(before.len()).collect();
        assert_eq!(added, vec![bin.join("bd").to_str().unwrap()]);
        assert_eq!(rules.deny_read, vec![home.to_str().unwrap().to_owned()]);

        // Without read rules, the home directory is not denied.
        let mut rules = bd_rules(None);
        rules.allow_program(&paths).unwrap();
        assert!(rules.read.is_empty());
    }

    #[test]
    fn a_bd_outside_home_gets_no_read_rule() {
        let (_dir, root, home) = bd_home();
        let bin = root.join("usr/bin");
        bd_file(&bin.join("bd"), 0o755);
        // The first program on the `PATH` is the program that runs.
        bd_file(&home.join(".local/bin/bd"), 0o755);
        let path = bd_search(&[&bin, &home.join(".local/bin")]);

        assert_eq!(
            program_read_paths("bd", Some(&path), &home),
            Vec::<PathBuf>::new()
        );
        let direct = bin.join("bd");
        assert!(program_read_paths(direct.to_str().unwrap(), Some(&path), &home).is_empty());
        // A program that does not exist, and no `PATH`.
        assert!(program_read_paths("bd-absent", Some(&path), &home).is_empty());
        assert!(program_read_paths("bd", None, &home).is_empty());

        let mut rules = bd_rules(Some(&home));
        let before = rules.clone();
        rules.allow_program(&[]).unwrap();
        assert_eq!(rules, before);
    }

    #[test]
    fn a_bd_symbolic_link_gets_a_read_rule_for_each_target_below_home() {
        use std::os::unix::fs::symlink;
        let (_dir, root, home) = bd_home();
        let bin = home.join(".local/bin");
        let share = home.join(".local/share/bd");
        bd_file(&share.join("bd-1.3.4"), 0o755);
        bd_file(&share.join("keyring"), 0o600);
        std::fs::create_dir_all(&bin).unwrap();
        // A relative link to a second link, then the file.
        symlink("../share/bd/current", bin.join("bd")).unwrap();
        symlink(share.join("bd-1.3.4"), share.join("current")).unwrap();
        let path = bd_search(&[&bin]);

        let paths = program_read_paths("bd", Some(&path), &home);
        assert_eq!(
            paths,
            vec![
                bin.join("bd"),
                share.join("current"),
                share.join("bd-1.3.4")
            ]
        );
        let mut rules = bd_rules(Some(&home));
        rules.allow_program(&paths).unwrap();
        for closed in [&bin, &share, &share.join("keyring"), &home.join(".local")] {
            assert!(!rules.read.contains(&closed.to_str().unwrap().to_owned()));
        }

        // A target outside the home directory needs no rule.
        bd_file(&root.join("opt/bd"), 0o755);
        std::fs::remove_file(bin.join("bd")).unwrap();
        symlink(root.join("opt/bd"), bin.join("bd")).unwrap();
        assert_eq!(
            program_read_paths("bd", Some(&path), &home),
            vec![bin.join("bd")]
        );

        // The home directory in a form with a symbolic link: the rule has
        // this form and the real form, because the sandbox can compare each.
        symlink(&home, root.join("home-link")).unwrap();
        let linked = root.join("home-link");
        let path = bd_search(&[&linked.join(".local/bin")]);
        assert_eq!(
            program_read_paths("bd", Some(&path), &linked),
            vec![linked.join(".local/bin/bd"), bin.join("bd")]
        );

        // A link loop is not a program.
        symlink("loop-b", bin.join("loop-a")).unwrap();
        symlink("loop-a", bin.join("loop-b")).unwrap();
        let path = bd_search(&[&bin]);
        assert!(program_read_paths("loop-a", Some(&path), &home).is_empty());
    }

    #[test]
    fn a_worktree_session_writes_only_its_branch_and_its_admin_dir() {
        let section = AgentSection {
            sandbox_write: vec![
                PathBuf::from("~/.cargo/registry"),
                PathBuf::from("/opt/cache"),
            ],
            sandbox_read: vec![PathBuf::from("~/.nvm")],
            sandbox_domains: vec!["crates.io".to_owned(), "api.example.com".to_owned()],
            sandbox_env: vec!["ANTHROPIC_API_KEY".to_owned()],
            ..AgentSection::default()
        };
        let git = git(Some("/home/u/repo/.git/worktrees/bdm-x_1"));
        let rules = SandboxRules::for_session(&SandboxInput {
            home: Some(Path::new("/home/u")),
            project_root: Path::new("/home/u/repo"),
            workdir: Path::new("/home/u/repo/.bdm/worktrees/bdm-x_1"),
            workspace: Path::new("/home/u/repo/.beads"),
            dolt_root: Path::new("/data/sessions/bdm-x_1/dolt"),
            result_dir: None,
            pool_dir: Path::new("/data/pool"),
            capacity_dir: Path::new("/data/capacity"),
            worktree: Some(Path::new("/home/u/repo/.bdm/worktrees/bdm-x_1")),
            branch: None,
            git: Some(&git),
            section: &section,
            agent_domains: &["api.example.com".to_owned()],
            bd_server: None,
        })
        .unwrap();
        let admin = "/home/u/repo/.git/worktrees/bdm-x_1";
        let write = [
            "/home/u/repo/.beads",
            "/home/u/repo/.beads.gate.lock",
            "/data/sessions/bdm-x_1/dolt",
            "/home/u/repo/.git/objects",
            "/home/u/repo/.git/refs/heads/bead",
            "/home/u/repo/.git/logs/refs/heads/bead",
            "/home/u/repo/.git/packed-refs.lock",
            admin,
            "/home/u/.cargo/registry",
            "/opt/cache",
        ];
        assert_eq!(rules.write, strings(&write));
        assert_eq!(rules.write_locks, strings(&[write[1], write[6]]));
        assert_eq!(
            rules.deny_write,
            strings(&[
                "/home/u/repo/.beads/config.yaml",
                "/home/u/repo/.beads/metadata.json",
                "/home/u/repo/.beads/dolt-server.port",
                "/home/u/repo/.beads/.env",
                "/home/u/repo/.beads/hooks",
                "/home/u/repo/.git/worktrees/bdm-x_1/commondir",
                "/home/u/repo/.git/worktrees/bdm-x_1/gitdir",
                "/home/u/repo/.git/worktrees/bdm-x_1/config.worktree",
                "/home/u/repo/.git/worktrees/bdm-x_1/modules",
                "/home/u/repo/.bdm/worktrees/bdm-x_1/.git",
            ])
        );
        assert_eq!(rules.deny_read, strings(&["/home/u"]));
        let mut read = strings(&[
            "/home/u/repo",
            "/home/u/repo/.git",
            "/home/u/repo/.bdm/worktrees/bdm-x_1",
        ]);
        read.extend(write.iter().map(|s| (*s).to_owned()));
        // Only a read path: no list of write paths has it.
        read.extend(strings(&[
            "/data/pool",
            "/data/capacity",
            "/home/u/.gitconfig",
            "/home/u/.config/git",
            "/home/u/.cargo",
            "/home/u/.rustup",
            "/home/u/.nvm",
        ]));
        assert_eq!(rules.read, read);
        assert_eq!(rules.domains, strings(&["api.example.com", "crates.io"]));
        assert_eq!(rules.env, strings(&["ANTHROPIC_API_KEY"]));
        assert_eq!(
            rules.vars,
            vec![(
                "DOLT_ROOT_PATH".to_owned(),
                "/data/sessions/bdm-x_1/dolt".to_owned()
            )]
        );
        assert_eq!(rules.list("{domains}"), Some(&rules.domains[..]));
        assert_eq!(
            rules.list("{workdir}"),
            Some(&strings(&["/home/u/repo/.bdm/worktrees/bdm-x_1"])[..])
        );
        assert_eq!(rules.list("{nope}"), None);
        assert_eq!(rules.list("{unix_sockets}"), Some(&[][..]));
        assert_eq!((rules.bd_server, rules.local_ports), (None, false));
    }

    /// The data directory of `bdm` below the home directory, as on Linux and
    /// on macOS.
    #[test]
    fn an_agent_reads_the_usage_limits_and_not_the_directories_next_to_them() {
        let dir = tempfile::tempdir().unwrap();
        let home = std::fs::canonicalize(dir.path()).unwrap().join("home");
        let paths = crate::Paths::new(home.join(".config/bdm"), home.join(".local/share/bdm"));
        let name = "bdm-x_1";
        let closed = [
            paths.capacity_work_dir(),
            paths.slots_dir(),
            paths.data_dir().join("sessions"),
            paths.data_dir().join("projects"),
        ];
        let repo = home.join("repo");
        let open = [paths.capacity_dir(), paths.pool_dir(), repo.clone()];
        for dir in closed.iter().chain(&open) {
            std::fs::create_dir_all(dir).unwrap();
        }
        let path = |path: &Path| path.to_str().unwrap().to_owned();
        for nested_read in [false, true] {
            let mut rules = SandboxRules::for_session(&SandboxInput {
                home: Some(&home),
                project_root: &repo,
                workdir: &repo,
                workspace: &repo.join(".beads"),
                dolt_root: &paths.session_dolt_dir(name),
                result_dir: None,
                pool_dir: &paths.pool_dir(),
                capacity_dir: &paths.capacity_dir(),
                worktree: None,
                branch: None,
                git: None,
                section: &AgentSection::default(),
                agent_domains: &[],
                bd_server: None,
            })
            .unwrap();
            rules.add_deny_read_entries(None, nested_read).unwrap();
            let capacity = paths.capacity_dir();
            assert!(rules.read.contains(&path(&capacity)));
            // Claude Code denies the home directory, so only a read path opens.
            assert_eq!(rules.deny_read, vec![path(&home)]);
            for dir in &closed {
                let opens = |rule: &String| dir.starts_with(rule);
                assert!(!rules.read.iter().any(opens), "{}", dir.display());
                let denied = rules.deny_read_entries.iter().any(opens);
                assert!(denied, "{} {nested_read}", dir.display());
            }
            for rule in rules.write.iter().map(Path::new) {
                assert!(!capacity.starts_with(rule) && !rule.starts_with(&capacity));
            }
            if !nested_read {
                // Codex on Linux hides each directory below a denied one.
                let hides = |rule: &String| capacity.starts_with(rule);
                assert!(!rules.deny_read_entries.iter().any(hides));
            }
        }
    }

    #[test]
    fn a_helper_session_writes_its_result_dir_but_not_its_settings() {
        let paths = crate::Paths::new("/c", "/data");
        let name = "bdm-x_1";
        let section = AgentSection::default();
        let dolt = paths.session_dolt_dir(name);
        let result_dir = paths.session_result_dir(name);
        for (tree, git) in [
            (
                Some(Path::new("/home/u/repo/.bdm/worktrees/bdm-x_1")),
                git(Some("/home/u/repo/.git/worktrees/bdm-x_1")),
            ),
            (None, git(None)),
        ] {
            let rules = |result_dir| {
                SandboxRules::for_session(&SandboxInput {
                    home: Some(Path::new("/home/u")),
                    project_root: Path::new("/home/u/repo"),
                    workdir: tree.unwrap_or(Path::new("/home/u/repo")),
                    workspace: Path::new("/home/u/repo/.beads"),
                    dolt_root: &dolt,
                    result_dir,
                    pool_dir: Path::new("/data/pool"),
                    capacity_dir: Path::new("/data/capacity"),
                    worktree: tree,
                    branch: None,
                    git: Some(&git),
                    section: &section,
                    agent_domains: &[],
                    bd_server: None,
                })
                .unwrap()
            };
            let helper = rules(Some(&result_dir));
            let dir = result_dir.to_str().unwrap().to_owned();
            assert!(helper.write.contains(&dir), "{:?}", helper.write);
            assert!(helper.read.contains(&dir), "{:?}", helper.read);
            // No write path is the session directory or contains it.
            let settings = paths.session_settings_file(name);
            let plan = paths.session_plan_file(name);
            for path in &helper.write {
                let path = Path::new(path);
                assert!(!settings.starts_with(path), "{}", path.display());
                assert!(!plan.starts_with(path), "{}", path.display());
            }
            // A session without an owner has no result directory.
            let other = rules(None);
            assert!(!other.write.contains(&dir), "{:?}", other.write);
            let mut expected = other.write.clone();
            let at = 1 + expected
                .iter()
                .position(|path| Path::new(path) == dolt)
                .unwrap();
            expected.insert(at, dir.clone());
            assert_eq!(helper.write, expected);
        }
    }

    /// The Vercel CLI runs outside the sandbox, in a directory below
    /// `<data>/vercel` ([`crate::vercel::list`]). An agent that can write
    /// there controls the files that the Vercel CLI reads.
    #[test]
    fn no_session_writes_the_directory_of_the_vercel_cli_with_the_default_settings() {
        let paths = crate::Paths::new("/c", "/data");
        let name = "bdm-x_1";
        let section = AgentSection::default();
        let dolt = paths.session_dolt_dir(name);
        let result_dir = paths.session_result_dir(name);
        let vercel = paths.vercel_dir();
        for (tree, git) in [
            (
                Some(Path::new("/home/u/repo/.bdm/worktrees/bdm-x_1")),
                git(Some("/home/u/repo/.git/worktrees/bdm-x_1")),
            ),
            (None, git(None)),
        ] {
            let rules = SandboxRules::for_session(&SandboxInput {
                home: Some(Path::new("/home/u")),
                project_root: Path::new("/home/u/repo"),
                workdir: tree.unwrap_or(Path::new("/home/u/repo")),
                workspace: Path::new("/home/u/repo/.beads"),
                dolt_root: &dolt,
                result_dir: Some(&result_dir),
                pool_dir: Path::new("/data/pool"),
                capacity_dir: Path::new("/data/capacity"),
                worktree: tree,
                branch: None,
                git: Some(&git),
                section: &section,
                agent_domains: &[],
                bd_server: None,
            })
            .unwrap();
            for path in rules.write.iter().chain([&rules.workdir]) {
                let path = Path::new(path);
                assert!(!vercel.starts_with(path), "{}", path.display());
                assert!(!path.starts_with(&vercel), "{}", path.display());
            }
        }
    }

    #[test]
    fn a_chosen_branch_adds_only_the_directory_of_its_ref() {
        let git = git(Some("/r/.git/worktrees/bdm-bug-a"));
        let section = AgentSection::default();
        let rules = |branch| {
            SandboxRules::for_session(&SandboxInput {
                home: None,
                project_root: Path::new("/r"),
                workdir: Path::new("/r/.bdm/worktrees/bdm-bug-a"),
                workspace: Path::new("/r/.beads"),
                dolt_root: Path::new("/d"),
                result_dir: None,
                pool_dir: Path::new("/data/pool"),
                capacity_dir: Path::new("/data/capacity"),
                worktree: Some(Path::new("/r/.bdm/worktrees/bdm-bug-a")),
                branch,
                git: Some(&git),
                section: &section,
                agent_domains: &[],
                bd_server: None,
            })
            .unwrap()
            .write
        };
        let common = "/home/u/repo/.git";
        let base = rules(None);
        let mut chosen = base.clone();
        let at = 1 + base
            .iter()
            .position(|path| path == &format!("{common}/logs/refs/heads/bead"))
            .unwrap();
        chosen.splice(
            at..at,
            strings(&[
                "/home/u/repo/.git/refs/heads/bug",
                "/home/u/repo/.git/logs/refs/heads/bug",
            ]),
        );
        assert_eq!(rules(Some("bug/abc-123")), chosen);
        // The directory of a branch below `bead/` is in the list already.
        assert_eq!(rules(Some("bead/x")), base);
    }

    #[test]
    fn the_server_mode_comes_from_the_metadata_file() {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path();
        let write = |text: &str| std::fs::write(ws.join("metadata.json"), text).unwrap();
        assert_eq!(BdServer::of_workspace(ws), None);
        write("not json");
        assert_eq!(BdServer::of_workspace(ws), None);
        write(r#"{"backend": "dolt", "dolt_mode": "embedded"}"#);
        assert_eq!(BdServer::of_workspace(ws), None);
        write(r#"{"dolt_mode": "embedded", "dolt_server_host": "localhost"}"#);
        assert_eq!(BdServer::of_workspace(ws), None);
        write(r#"{"dolt_mode": "embedded", "dolt_server_socket": "/tmp/dolt.sock"}"#);
        assert_eq!(BdServer::of_workspace(ws), None);
        write(r#"{"dolt_server_socket": "/tmp/dolt.sock"}"#);
        assert_eq!(BdServer::of_workspace(ws), None);

        write(r#"{"dolt_mode": "server"}"#);
        let server = BdServer::of_workspace(ws).unwrap();
        assert!(server.is_local_port());
        assert_eq!(server.to_string(), "a port on 127.0.0.1");
        // `bd init --proxied-server` of bd 1.3.4 writes this mode. bd then
        // connects to a proxy on a local port.
        write(r#"{"backend": "dolt", "dolt_mode": "proxied-server"}"#);
        assert_eq!(
            BdServer::of_workspace(ws),
            Some(BdServer::Port {
                host: "127.0.0.1".to_owned(),
                port: None
            })
        );
        write(r#"{"dolt_mode": "server", "dolt_server_host": "::1", "dolt_server_port": 3308}"#);
        let server = BdServer::of_workspace(ws).unwrap();
        assert!(server.is_local_port());
        assert_eq!(server.to_string(), "the port ::1:3308");
        // The port file of bd wins over `dolt_server_port`.
        std::fs::write(ws.join(PORT_FILE), "3310\n").unwrap();
        assert_eq!(
            BdServer::of_workspace(ws).unwrap().to_string(),
            "the port ::1:3310"
        );
        std::fs::remove_file(ws.join(PORT_FILE)).unwrap();
        // A host on another machine selects a server without a mode.
        write(r#"{"dolt_server_host": "db.example", "dolt_server_port": "3307"}"#);
        let server = BdServer::of_workspace(ws).unwrap();
        assert!(!server.is_local_port());
        assert_eq!(
            server,
            BdServer::Port {
                host: "db.example".to_owned(),
                port: Some(3307)
            }
        );

        // A socket wins over the port, and its real path is also in the
        // list when a symbolic link leads to it.
        let real = ws.join("real.sock");
        std::fs::write(&real, "").unwrap();
        let link = ws.join("link.sock");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        write(&format!(
            r#"{{"dolt_mode": "server", "dolt_server_port": 3307, "dolt_server_socket": "{}"}}"#,
            link.display()
        ));
        let server = BdServer::of_workspace(ws).unwrap();
        let real = std::fs::canonicalize(&real).unwrap();
        assert_eq!(server, BdServer::Socket(vec![link.clone(), real.clone()]));
        assert!(!server.is_local_port());
        assert_eq!(
            server.to_string(),
            format!("the Unix socket {}", link.display())
        );

        // Before the Dolt server starts, the socket is absent. The real path
        // of its directory then gives the real path.
        std::fs::create_dir(ws.join("run")).unwrap();
        std::os::unix::fs::symlink(ws.join("run"), ws.join("run-link")).unwrap();
        write(r#"{"dolt_mode": "server", "dolt_server_socket": "run-link/dolt.sock"}"#);
        let real = std::fs::canonicalize(ws.join("run")).unwrap();
        assert_eq!(
            BdServer::of_workspace(ws),
            Some(BdServer::Socket(vec![
                ws.join("run-link/dolt.sock"),
                real.join("dolt.sock")
            ]))
        );
    }

    #[test]
    fn only_the_global_settings_open_a_socket_or_the_local_ports() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        std::fs::create_dir(home.join("run")).unwrap();
        std::os::unix::fs::symlink(home.join("run"), home.join("run-link")).unwrap();
        let real = std::fs::canonicalize(home.join("run"))
            .unwrap()
            .join("dolt.sock");
        let real = real.to_str().unwrap();
        let configured = "/opt/dolt.sock";
        let socket = BdServer::Socket(vec![PathBuf::from("/srv/dolt.sock")]);
        let port = BdServer::Port {
            host: "127.0.0.1".to_owned(),
            port: Some(3307),
        };
        let remote = BdServer::Port {
            host: "db.example".to_owned(),
            port: None,
        };
        let rules_of = |server: &BdServer, sockets: &[&str], local_ports: bool| {
            let section = AgentSection {
                sandbox_sockets: sockets.iter().map(PathBuf::from).collect(),
                sandbox_local_ports: local_ports,
                ..AgentSection::default()
            };
            SandboxRules::for_session(&SandboxInput {
                home: Some(home),
                project_root: Path::new("/r"),
                workdir: Path::new("/r"),
                workspace: Path::new("/r/.beads"),
                dolt_root: Path::new("/d/sessions/s/dolt"),
                result_dir: None,
                pool_dir: Path::new("/data/pool"),
                capacity_dir: Path::new("/data/capacity"),
                worktree: None,
                branch: None,
                git: None,
                section: &section,
                agent_domains: &[],
                bd_server: Some(server),
            })
            .unwrap()
        };

        // The socket of metadata.json comes from the repository, so it does
        // not go into the list.
        let rules = rules_of(&socket, &[], false);
        assert_eq!(rules.list("{unix_sockets}"), Some(&[][..]));
        assert!(!rules.local_ports);
        assert_eq!(rules.bd_server, Some(socket.clone()));
        assert!(!socket.allowed(&rules.unix_sockets, rules.local_ports));
        // The local ports do not open a socket.
        let rules = rules_of(&socket, &[], true);
        assert!(rules.local_ports);
        assert!(!socket.allowed(&rules.unix_sockets, rules.local_ports));

        // `~/` expands, and the real path follows the path.
        let rules = rules_of(&socket, &[configured, "~/run-link/dolt.sock"], false);
        let link = home.join("run-link/dolt.sock");
        assert_eq!(
            rules.unix_sockets,
            strings(&[configured, link.to_str().unwrap(), real])
        );
        assert!(!socket.allowed(&rules.unix_sockets, false));
        let in_list = BdServer::Socket(vec![PathBuf::from("/srv/x.sock"), PathBuf::from(real)]);
        assert!(in_list.allowed(&rules.unix_sockets, false));

        let rules = rules_of(&port, &[], false);
        assert!(!rules.local_ports && !port.allowed(&rules.unix_sockets, rules.local_ports));
        let rules = rules_of(&port, &[], true);
        assert!(rules.local_ports && port.allowed(&rules.unix_sockets, rules.local_ports));
        // The local ports do not reach another machine.
        assert!(!remote.allowed(&[], true));

        // The two settings also apply without the bd server mode, for
        // another local service of the operator.
        let section = AgentSection {
            sandbox_sockets: vec![PathBuf::from("/tmp/.s.PGSQL.5432")],
            sandbox_local_ports: true,
            ..AgentSection::default()
        };
        let rules = SandboxRules::for_session(&SandboxInput {
            home: Some(home),
            project_root: Path::new("/r"),
            workdir: Path::new("/r"),
            workspace: Path::new("/r/.beads"),
            dolt_root: Path::new("/d/sessions/s/dolt"),
            result_dir: None,
            pool_dir: Path::new("/data/pool"),
            capacity_dir: Path::new("/data/capacity"),
            worktree: None,
            branch: None,
            git: None,
            section: &section,
            agent_domains: &[],
            bd_server: None,
        })
        .unwrap();
        assert!(rules.local_ports && rules.bd_server.is_none());
        assert_eq!(rules.unix_sockets[0], "/tmp/.s.PGSQL.5432");
    }

    #[test]
    fn a_session_in_the_project_root_writes_the_git_dir_but_not_its_config() {
        let section = AgentSection::default();
        let git = git(None);
        let rules = SandboxRules::for_session(&SandboxInput {
            home: None,
            project_root: Path::new("/home/u/repo/sub"),
            workdir: Path::new("/home/u/repo/sub"),
            workspace: Path::new("/home/u/repo/sub/.beads"),
            dolt_root: Path::new("/data/sessions/bdm-x_1/dolt"),
            result_dir: None,
            pool_dir: Path::new("/data/pool"),
            capacity_dir: Path::new("/data/capacity"),
            worktree: None,
            branch: None,
            git: Some(&git),
            section: &section,
            agent_domains: &[],
            bd_server: None,
        })
        .unwrap();
        assert_eq!(
            rules.write,
            strings(&[
                "/home/u/repo/sub/.beads",
                "/home/u/repo/sub/.beads.gate.lock",
                "/data/sessions/bdm-x_1/dolt",
                "/home/u/repo/.git",
            ])
        );
        assert_eq!(
            &rules.deny_write[..5],
            strings(&[
                "/home/u/repo/sub/.beads/config.yaml",
                "/home/u/repo/sub/.beads/metadata.json",
                "/home/u/repo/sub/.beads/dolt-server.port",
                "/home/u/repo/sub/.beads/.env",
                "/home/u/repo/sub/.beads/hooks",
            ])
        );
        // The default hooks directory `<common>/hooks` occurs one time.
        assert_eq!(
            &rules.deny_write[5..],
            strings(&[
                "/home/u/repo/.git/config",
                "/home/u/repo/.git/config.worktree",
                "/home/u/repo/.git/commondir",
                "/home/u/repo/.git/hooks",
                "/home/u/repo/.git/worktrees",
                "/home/u/repo/.git/modules",
                "/home/u/repo/.git/info",
                "/home/u/repo/.bdm/worktrees",
                "/home/u/repo/sub/.claude",
                "/home/u/repo/sub/.mcp.json",
                "/home/u/repo/.claude",
                "/home/u/repo/.mcp.json",
            ])
        );
        // Without a home directory there are no read rules.
        assert!(rules.read.is_empty() && rules.deny_read.is_empty());
        assert!(rules.domains.is_empty() && rules.env.is_empty());
    }

    #[test]
    fn a_hooks_directory_of_git_in_a_write_path_is_denied() {
        let section = AgentSection {
            sandbox_write: vec![PathBuf::from("/opt/cache")],
            ..AgentSection::default()
        };
        let mut git = git(Some("/home/u/repo/.git/worktrees/bdm-x_1"));
        git.hooks = [
            // An absolute `core.hooksPath` to the hooks of `bd`.
            "/home/u/repo/.beads/hooks",
            // A relative `core.hooksPath` in the main worktree and in the
            // worktree of the session.
            "/home/u/repo/.githooks",
            "/home/u/repo/.bdm/worktrees/bdm-x_1/.githooks",
            "/opt/cache/hooks",
            "/srv/hooks",
            "/home/u/repo/.git/hooks",
        ]
        .map(PathBuf::from)
        .to_vec();
        let input = SandboxInput {
            home: None,
            project_root: Path::new("/home/u/repo"),
            workdir: Path::new("/home/u/repo/.bdm/worktrees/bdm-x_1"),
            workspace: Path::new("/home/u/repo/.beads"),
            dolt_root: Path::new("/data/sessions/bdm-x_1/dolt"),
            result_dir: None,
            pool_dir: Path::new("/data/pool"),
            capacity_dir: Path::new("/data/capacity"),
            worktree: Some(Path::new("/home/u/repo/.bdm/worktrees/bdm-x_1")),
            git: Some(&git),
            branch: None,
            section: &section,
            agent_domains: &[],
            bd_server: None,
        };
        let rules = SandboxRules::for_session(&input).unwrap();
        let count = |path: &str| rules.deny_write.iter().filter(|p| *p == path).count();
        // The hooks of the workspace occur one time.
        assert_eq!(count("/home/u/repo/.beads/hooks"), 1);
        assert_eq!(
            rules.deny_write[rules.deny_write.len() - 2..],
            strings(&[
                "/home/u/repo/.bdm/worktrees/bdm-x_1/.githooks",
                "/opt/cache/hooks",
            ])
        );
        // The worktree session cannot write the main worktree, `/srv` and
        // the common git directory.
        for path in [
            "/home/u/repo/.githooks",
            "/srv/hooks",
            "/home/u/repo/.git/hooks",
        ] {
            assert_eq!(count(path), 0, "{path}");
        }

        // A session in the project root writes the main worktree and the
        // common git directory.
        let root_git = GitDirs {
            admin: None,
            hooks: [
                "/home/u/repo/.beads/hooks",
                "/home/u/repo/.githooks",
                "/srv/hooks",
                "/home/u/repo/.git/hooks",
            ]
            .map(PathBuf::from)
            .to_vec(),
            ..git.clone()
        };
        let rules = SandboxRules::for_session(&SandboxInput {
            workdir: Path::new("/home/u/repo"),
            worktree: None,
            git: Some(&root_git),
            ..input
        })
        .unwrap();
        let count = |path: &str| rules.deny_write.iter().filter(|p| *p == path).count();
        assert_eq!(
            rules.deny_write.last().map(String::as_str),
            Some("/home/u/repo/.githooks")
        );
        for path in ["/home/u/repo/.beads/hooks", "/home/u/repo/.git/hooks"] {
            assert_eq!(count(path), 1, "{path}");
        }
        assert_eq!(count("/srv/hooks"), 0);
    }

    /// The rules of a worktree session with the write paths
    /// `sandbox_write`, and with the hooks directories `hooks` and the steps
    /// `steps` of git.
    fn rules_with_hooks(
        hooks: &[&str],
        steps: &[&str],
        sandbox_write: &[&str],
    ) -> Result<SandboxRules> {
        let tree = "/home/u/repo/.bdm/worktrees/bdm-x_1";
        rules_in_tree(tree, hooks, steps, sandbox_write)
    }

    /// [`rules_with_hooks`] for the worktree `tree`.
    fn rules_in_tree(
        tree: &str,
        hooks: &[&str],
        steps: &[&str],
        sandbox_write: &[&str],
    ) -> Result<SandboxRules> {
        let section = AgentSection {
            sandbox_write: sandbox_write.iter().map(PathBuf::from).collect(),
            ..AgentSection::default()
        };
        let git = GitDirs {
            hooks: hooks.iter().map(PathBuf::from).collect(),
            hook_steps: steps.iter().map(PathBuf::from).collect(),
            ..git(Some("/home/u/repo/.git/worktrees/bdm-x_1"))
        };
        SandboxRules::for_session(&SandboxInput {
            home: None,
            project_root: Path::new("/home/u/repo"),
            workdir: Path::new(tree),
            workspace: Path::new("/home/u/repo/.beads"),
            dolt_root: Path::new("/data/sessions/bdm-x_1/dolt"),
            result_dir: None,
            pool_dir: Path::new("/data/pool"),
            capacity_dir: Path::new("/data/capacity"),
            worktree: Some(Path::new(tree)),
            git: Some(&git),
            branch: None,
            section: &section,
            agent_domains: &[],
            bd_server: None,
        })
    }

    /// Asserts that the rules fail with [`CoreError::SandboxHooks`] for
    /// `path`, a hooks directory or a step (`step`).
    fn assert_refused(rules: Result<SandboxRules>, path: &str, step: bool) {
        let err = rules.unwrap_err();
        assert!(
            matches!(
                &err,
                CoreError::SandboxHooks { path: got, step: got_step }
                    if got == Path::new(path) && *got_step == step
            ),
            "{err:?}"
        );
    }

    #[test]
    fn the_first_component_below_a_write_root_covers_the_way_to_the_hooks() {
        let tree = "/home/u/repo/.bdm/worktrees/bdm-x_1";
        let at = |rest: &str| format!("{tree}/{rest}");
        let rules = rules_with_hooks(
            &[
                // `a/b/hooks`, and `a` does not exist.
                &at("a/b/hooks"),
                // `x/../hooks`, and `x` is a symbolic link to
                // `/opt/cache/c/d`: first the text form, then the real path.
                &at("hooks"),
                "/opt/cache/c/hooks",
                // `.githooks` directly below the worktree.
                &at(".githooks"),
            ],
            &[&at("a"), &at("x"), "/opt/cache/c/d"],
            &["/opt/cache"],
        )
        .unwrap();
        let before = rules_with_hooks(&[], &[], &["/opt/cache"]).unwrap();
        let added = &rules.deny_write[before.deny_write.len()..];
        assert_eq!(
            added,
            strings(&[
                &at("a"),
                &at("hooks"),
                "/opt/cache/c",
                &at(".githooks"),
                &at("x")
            ])
        );
    }

    #[test]
    fn a_hooks_directory_that_is_a_write_root_fails() {
        let tree = "/home/u/repo/.bdm/worktrees/bdm-x_1";
        let refused = |hooks: &str, write: &[&str]| {
            assert_refused(rules_with_hooks(&[hooks], &[], write), hooks, false)
        };
        // `core.hooksPath = .` in the worktree of the session.
        refused(tree, &[]);
        refused("/opt/cache", &["/opt/cache"]);
        // A deny of `<tree>/x` would block the write path `<tree>/x/cache`.
        refused(&format!("{tree}/x/hooks"), &[&format!("{tree}/x/cache")]);
    }

    #[test]
    fn a_step_that_the_agent_can_change_fails() {
        let tree = "/home/u/repo/.bdm/worktrees/bdm-x_1";
        let at = |rest: &str| format!("{tree}/{rest}");
        // `<tree>/a` is a symbolic link on the way to the hooks. A deny of
        // `<tree>/a` would block the write path `<tree>/a/cache`.
        assert_refused(
            rules_with_hooks(&["/opt/elsewhere/hooks"], &[&at("a")], &[&at("a/cache")]),
            &at("a"),
            true,
        );
        // The write path `<tree>/cache` does not exist, and the hooks are in
        // it. The agent can make `<tree>/cache` as a symbolic link.
        assert_refused(
            rules_with_hooks(&[&at("cache/hooks")], &[&at("cache")], &[&at("cache")]),
            &at("cache"),
            true,
        );
        // The worktree before the `..` of `../shared/hooks` does not exist.
        let shared = "/home/u/repo/.bdm/worktrees/shared/hooks";
        assert_refused(rules_with_hooks(&[shared], &[tree], &[]), tree, true);

        // The worktree is a directory at the start. The agent can empty and
        // remove it, and then make a symbolic link in its place.
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let tree = base.join("bdm-x_1");
        std::fs::create_dir(&tree).unwrap();
        let shared = base.join("shared/hooks");
        let (tree, shared) = (tree.to_str().unwrap(), shared.to_str().unwrap());
        assert_refused(rules_in_tree(tree, &[shared], &[tree], &[]), tree, true);
    }

    #[test]
    fn a_write_path_through_a_symbolic_link_gets_the_deny_in_its_real_form() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(base.join("real/cache")).unwrap();
        std::os::unix::fs::symlink(base.join("real"), base.join("link")).unwrap();
        let at = |rest: &str| base.join(rest).to_str().unwrap().to_owned();

        // git gives the real path of the hooks, and the write path goes
        // through the link.
        let rules =
            rules_with_hooks(&[&at("real/cache/hooks")], &[], &[&at("link/cache")]).unwrap();
        let before = rules_with_hooks(&[], &[], &[&at("link/cache")]).unwrap();
        assert_eq!(
            rules.deny_write[before.deny_write.len()..],
            [at("real/cache/hooks")]
        );

        // The write path is the link, and the way to the hooks goes through
        // it. The agent can replace the link.
        assert_refused(
            rules_with_hooks(
                &[&at("link/hooks"), &at("real/hooks")],
                &[&at("link")],
                &[&at("link")],
            ),
            &at("link"),
            true,
        );
    }

    #[test]
    fn a_worktree_without_its_admin_dir_and_a_home_path_without_home_fail() {
        let section = AgentSection::default();
        let git = git(None);
        let mut input = SandboxInput {
            home: None,
            project_root: Path::new("/r"),
            workdir: Path::new("/r/.bdm/worktrees/s"),
            workspace: Path::new("/r/.beads"),
            dolt_root: Path::new("/d/sessions/s/dolt"),
            result_dir: None,
            pool_dir: Path::new("/data/pool"),
            capacity_dir: Path::new("/data/capacity"),
            worktree: Some(Path::new("/r/.bdm/worktrees/s")),
            branch: None,
            git: Some(&git),
            section: &section,
            agent_domains: &[],
            bd_server: None,
        };
        assert!(matches!(
            SandboxRules::for_session(&input),
            Err(CoreError::WorktreeState { .. })
        ));
        let section = AgentSection {
            sandbox_write: vec![PathBuf::from("~/x")],
            ..AgentSection::default()
        };
        input.worktree = None;
        input.git = None;
        input.section = &section;
        assert!(matches!(
            SandboxRules::for_session(&input),
            Err(CoreError::NoHomeDir)
        ));
        assert_eq!(
            expand_home(Path::new("/abs"), None).unwrap(),
            Path::new("/abs")
        );
    }

    /// A scratch home directory: `~/Developer/2026/bdd` is the project,
    /// with the worktree `.bdm/worktrees/x`, next to other entries.
    fn scratch_home() -> (tempfile::TempDir, PathBuf, SandboxRules) {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("u");
        let project = home.join("Developer/2026/bdd");
        let tree = project.join(".bdm/worktrees/x");
        for sub in [
            tree.as_path(),
            &home.join(".ssh"),
            &home.join(".cargo"),
            &home.join(".config/git"),
            &home.join("Documents"),
            &home.join("Developer/other"),
            &home.join("Developer/2026/old"),
        ] {
            std::fs::create_dir_all(sub).unwrap();
        }
        for file in [".zshrc", ".netrc", ".gitconfig", "Developer/notes.txt"] {
            std::fs::write(home.join(file), "x").unwrap();
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(home.join(".ssh"), home.join("link")).unwrap();
        let text = |path: &Path| path.to_str().unwrap().to_owned();
        let rules = SandboxRules {
            workdir: text(&tree),
            write: vec![text(&tree)],
            read: vec![
                text(&project),
                text(&tree),
                text(&home.join(".gitconfig")),
                text(&home.join(".config/git")),
                text(&home.join(".cargo")),
            ],
            deny_read: vec![text(&home), "/elsewhere".to_owned()],
            ..SandboxRules::default()
        };
        (dir, home, rules)
    }

    #[test]
    fn the_deny_entries_leave_out_the_ancestors_of_the_working_directory() {
        let (_dir, home, mut rules) = scratch_home();
        rules.add_deny_read_entries(None, true).unwrap();
        let path = |rel: &str| home.join(rel).to_str().unwrap().to_owned();
        let mut expected = vec![
            path(".config"),
            path(".netrc"),
            path(".ssh"),
            path(".zshrc"),
            path("Documents"),
        ];
        if cfg!(unix) {
            expected.push(path("link"));
        }
        expected.extend([
            path("Developer/notes.txt"),
            path("Developer/other"),
            path("Developer/2026/old"),
            "/elsewhere".to_owned(),
        ]);
        // Not the ancestors, not the allowed paths, and nothing inside the
        // project root, which the agent can read.
        assert_eq!(rules.deny_read_entries, expected);
        assert_eq!(rules.list("{deny_read_entries}"), Some(expected.as_slice()));
        // The other lists do not change.
        assert_eq!(rules.deny_read[0], home.to_str().unwrap());
    }

    #[test]
    fn only_a_write_path_that_is_a_file_gets_the_protected_names() {
        let dir = tempfile::tempdir().unwrap();
        let path = |rel: &str| dir.path().join(rel).to_str().unwrap().to_owned();
        std::fs::create_dir(path("dir")).unwrap();
        std::fs::write(path("file"), "").unwrap();
        // The lock file does not exist at the start.
        let mut rules = SandboxRules {
            write: vec![path("dir"), path("lock"), path("file"), path("absent")],
            write_locks: vec![path("lock")],
            ..SandboxRules::default()
        };
        let write = rules.write.clone();
        rules.add_write_file_entries();
        let mut expected = Vec::new();
        for file in ["lock", "file"] {
            for name in [".git", ".agents", ".codex", ".aws"] {
                expected.push(path(&format!("{file}/{name}")));
            }
        }
        assert_eq!(rules.write_file_entries, expected);
        assert_eq!(
            rules.list("{write_file_entries}"),
            Some(expected.as_slice())
        );
        assert_eq!(rules.write, write);
    }

    #[test]
    fn only_a_worktree_session_with_write_file_entries_gets_the_packed_refs_note() {
        let with_lock = |lock: &str| SandboxRules {
            write: vec![lock.to_owned()],
            write_locks: vec![lock.to_owned()],
            ..SandboxRules::default()
        };
        let mut worktree = with_lock("/r/.git/packed-refs.lock");
        assert_eq!(worktree.packed_refs_note(), None);
        worktree.add_write_file_entries();
        assert_eq!(worktree.packed_refs_note(), Some(PACKED_REFS_NOTE));
        let mut root = with_lock("/r/.beads.gate.lock");
        root.add_write_file_entries();
        assert_eq!(root.packed_refs_note(), None);
    }

    #[test]
    fn a_working_directory_outside_the_denied_path_keeps_the_denied_path() {
        let (_dir, home, mut rules) = scratch_home();
        rules.workdir = "/srv/repo".to_owned();
        rules.add_deny_read_entries(None, true).unwrap();
        assert_eq!(rules.deny_read_entries, rules.deny_read);
        assert_eq!(rules.deny_read_entries[0], home.to_str().unwrap());
    }

    #[test]
    fn a_listing_error_fails() {
        let (_dir, home, mut rules) = scratch_home();
        // The first directory on the path does not exist.
        let missing = home.join("missing");
        rules.deny_read = vec![missing.to_str().unwrap().to_owned()];
        rules.workdir = missing.join("x").to_str().unwrap().to_owned();
        let err = rules.add_deny_read_entries(Some(&home), true).unwrap_err();
        assert!(
            matches!(&err, CoreError::SandboxList { path, .. } if *path == missing),
            "{err:?}"
        );
        assert!(rules.deny_read_entries.is_empty());
    }

    #[test]
    fn the_credential_paths_are_denied_also_when_they_do_not_exist() {
        let (_dir, home, mut rules) = scratch_home();
        // An allowed credential path is not denied.
        rules
            .read
            .push(home.join(".aws").to_str().unwrap().to_owned());
        rules.add_deny_read_entries(Some(&home), true).unwrap();
        let path = |rel: &str| home.join(rel).to_str().unwrap().to_owned();
        for name in CREDENTIAL_PATHS {
            let count = rules
                .deny_read_entries
                .iter()
                .filter(|entry| **entry == path(name))
                .count();
            let expected = usize::from(name != ".aws");
            assert_eq!(count, expected, "{name}");
        }
        // `.ssh` and `.netrc` exist and are in the snapshot once only.
        assert!(!home.join(".kube").exists());
        // A credential path that contains the working directory is not denied.
        let mut rules = SandboxRules {
            workdir: path(".config/gh/repo"),
            deny_read: vec![path(".config/gh/repo/denied")],
            ..SandboxRules::default()
        };
        rules.add_deny_read_entries(Some(&home), true).unwrap();
        assert!(!rules.deny_read_entries.contains(&path(".config/gh")));
        assert!(rules.deny_read_entries.contains(&path(".kube")));
    }

    /// [`scratch_home`] with a `bd` program, a second tool, the data of
    /// another application and the Dolt root of the session below `.local`.
    fn scratch_home_with_bd() -> (tempfile::TempDir, PathBuf, SandboxRules) {
        let (dir, home, mut rules) = scratch_home();
        let dolt = home.join(".local/share/bdm/sessions/x/dolt");
        std::fs::create_dir_all(&dolt).unwrap();
        std::fs::create_dir_all(home.join(".config/gh")).unwrap();
        for file in [".local/bin/bd", ".local/bin/other", ".local/share/keyring"] {
            bd_file(&home.join(file), 0o755);
        }
        let text = |path: &Path| path.to_str().unwrap().to_owned();
        rules.write.push(text(&dolt));
        rules.read.push(text(&dolt));
        rules.read.push(text(&home.join(".local/bin/bd")));
        (dir, home, rules)
    }

    #[test]
    fn with_nested_read_a_directory_above_a_read_path_is_denied() {
        let (_dir, home, mut rules) = scratch_home_with_bd();
        rules.add_deny_read_entries(None, true).unwrap();
        let path = |rel: &str| home.join(rel).to_str().unwrap().to_owned();
        for denied in [".config", ".local"] {
            assert!(rules.deny_read_entries.contains(&path(denied)), "{denied}");
        }
        let below = |dir: &str| {
            let dir = home.join(dir);
            rules
                .deny_read_entries
                .iter()
                .any(|entry| Path::new(entry).starts_with(&dir) && Path::new(entry) != dir)
        };
        assert!(!below(".config") && !below(".local"));
    }

    #[test]
    fn without_nested_read_no_read_path_is_below_a_denied_entry() {
        let (_dir, home, mut rules) = scratch_home_with_bd();
        rules.add_deny_read_entries(None, false).unwrap();
        let path = |rel: &str| home.join(rel).to_str().unwrap().to_owned();
        // The entries of the home directory, then the entries of each
        // directory above a read path or above the working directory.
        let mut expected = vec![
            path(".netrc"),
            path(".ssh"),
            path(".zshrc"),
            path("Documents"),
        ];
        // Not `link`: its target `.ssh` is denied.
        expected.extend([
            path(".config/gh"),
            // Only a write path is below `share`, and a write path below a
            // denied directory stays writable.
            path(".local/share"),
            path("Developer/notes.txt"),
            path("Developer/other"),
            path(".local/bin/other"),
            path("Developer/2026/old"),
            "/elsewhere".to_owned(),
        ]);
        assert_eq!(rules.deny_read_entries, expected);
        for read in rules.read.iter().filter(|read| !rules.write.contains(read)) {
            let above = rules
                .deny_read_entries
                .iter()
                .find(|entry| Path::new(read).starts_with(entry));
            assert_eq!(above, None, "{read}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn without_nested_read_the_real_path_of_a_read_path_is_not_below_a_denied_entry() {
        use std::os::unix::fs::symlink;
        let (_dir, home, mut rules) = scratch_home();
        // The git configuration is a link into a directory of dot files.
        let dotfiles = home.join("dotfiles");
        std::fs::create_dir_all(dotfiles.join("git")).unwrap();
        std::fs::write(dotfiles.join("gitconfig"), "x").unwrap();
        std::fs::write(dotfiles.join("zshrc"), "x").unwrap();
        std::fs::remove_file(home.join(".gitconfig")).unwrap();
        symlink("dotfiles/gitconfig", home.join(".gitconfig")).unwrap();
        std::fs::remove_dir(home.join(".config/git")).unwrap();
        symlink(dotfiles.join("git"), home.join(".config/git")).unwrap();
        let path = |rel: &str| home.join(rel).to_str().unwrap().to_owned();

        let mut nested = rules.clone();
        nested.add_deny_read_entries(None, true).unwrap();
        assert!(nested.deny_read_entries.contains(&path("dotfiles")));

        rules.add_deny_read_entries(None, false).unwrap();
        let denied = |rel: &str| rules.deny_read_entries.contains(&path(rel));
        assert!(denied("dotfiles/zshrc"));
        for open in [
            "dotfiles",
            "dotfiles/gitconfig",
            "dotfiles/git",
            ".gitconfig",
            ".config",
            ".config/git",
        ] {
            assert!(!denied(open), "{open}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_symbolic_link_above_the_home_directory_does_not_change_the_denied_entries() {
        use std::os::unix::fs::symlink;
        let (_dir, home, mut rules) = scratch_home();
        let name = |path: &Path| path.to_str().unwrap().to_owned();
        // The real paths of two read paths are in other directories.
        for sub in ["dotfiles", ".aws"] {
            std::fs::create_dir_all(home.join(sub)).unwrap();
        }
        for file in [
            "dotfiles/gitconfig",
            "dotfiles/zshrc",
            ".aws/config",
            ".aws/credentials",
        ] {
            std::fs::write(home.join(file), "x").unwrap();
        }
        std::fs::remove_file(home.join(".gitconfig")).unwrap();
        symlink("dotfiles/gitconfig", home.join(".gitconfig")).unwrap();
        symlink(".aws/config", home.join("awsconfig")).unwrap();
        rules.read.push(name(&home.join("awsconfig")));

        // The home directory with no link above it, and below a link, as
        // the temporary directory of macOS below `/var`.
        let real = std::fs::canonicalize(&home).unwrap();
        let other = tempfile::tempdir().unwrap();
        symlink(real.parent().unwrap(), other.path().join("via")).unwrap();
        let linked = other.path().join("via/u");
        // The entries when the paths of the project are below `project` and
        // the other paths are below `to`, written below `real`.
        let entries = |to: &Path, project: &Path, nested_read: bool| {
            let form = |path: &String| {
                let base = if path.contains("/Developer/") {
                    project
                } else {
                    to
                };
                path.replacen(&name(&home), &name(base), 1)
            };
            let mut rules = SandboxRules {
                workdir: form(&rules.workdir),
                write: rules.write.iter().map(form).collect(),
                read: rules.read.iter().map(form).collect(),
                deny_read: rules.deny_read.iter().map(form).collect(),
                ..SandboxRules::default()
            };
            rules.add_deny_read_entries(Some(to), nested_read).unwrap();
            let back = |entry: &String| entry.replacen(&name(to), &name(&real), 1);
            rules.deny_read_entries.iter().map(back).collect::<Vec<_>>()
        };

        let expected = entries(&real, &real, false);
        let path = |rel: &str| name(&real.join(rel));
        for denied in ["dotfiles/zshrc", ".aws/credentials", ".ssh"] {
            assert!(expected.contains(&path(denied)), "{denied}");
        }
        for open in ["dotfiles", "dotfiles/gitconfig", ".aws", ".aws/config"] {
            assert!(!expected.contains(&path(open)), "{open}");
        }
        assert_eq!(entries(&linked, &linked, false), expected);
        // `bdm` gives the real path of the project, and the home directory
        // as the environment has it.
        assert_eq!(entries(&linked, &real, false), expected);
        assert_eq!(entries(&linked, &linked, true), entries(&real, &real, true));
    }

    #[cfg(unix)]
    #[test]
    fn a_symbolic_link_to_a_path_with_a_rule_is_not_denied() {
        use std::os::unix::fs::symlink;
        for nested_read in [true, false] {
            let (_dir, home, mut rules) = scratch_home();
            // To the project root, to a directory above it, into it, and to
            // a read path.
            symlink(home.join("Developer/2026/bdd"), home.join("project")).unwrap();
            symlink("Developer", home.join("dev")).unwrap();
            symlink("Developer/2026/bdd/.bdm", home.join("trees")).unwrap();
            symlink(".cargo", home.join("rust")).unwrap();
            // To paths without a rule, and to nothing.
            symlink("Documents", home.join("docs")).unwrap();
            symlink("absent", home.join("broken")).unwrap();
            rules.add_deny_read_entries(None, nested_read).unwrap();
            let denied = |rel: &str| {
                let path = home.join(rel).to_str().unwrap().to_owned();
                rules.deny_read_entries.contains(&path)
            };
            for open in ["project", "dev", "trees", "rust"] {
                assert!(!denied(open), "{open} with {nested_read}");
            }
            for closed in ["Documents", ".ssh"] {
                assert!(denied(closed), "{closed} with {nested_read}");
            }
            for link in ["link", "docs", "broken"] {
                assert_eq!(denied(link), nested_read, "{link}");
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn without_nested_read_the_real_path_of_a_symbolic_link_is_denied() {
        use std::os::unix::fs::symlink;
        let (dir, home, mut rules) = scratch_home_with_bd();
        let real = std::fs::canonicalize(dir.path()).unwrap();
        for sub in ["data/photos", "secrets"] {
            std::fs::create_dir_all(real.join(sub)).unwrap();
        }
        // The layout of the native installer of Claude Code.
        let version = home.join(".local/share/claude/versions/2.1.358");
        std::fs::create_dir_all(version.parent().unwrap()).unwrap();
        std::fs::write(&version, "x").unwrap();
        symlink(&version, home.join(".local/bin/claude")).unwrap();
        // Outside the home directory: two links to one directory, one of
        // them through a second link, and a link to a path below it.
        symlink(real.join("data"), home.join("data")).unwrap();
        symlink("data", home.join("again")).unwrap();
        symlink(real.join("data/photos"), home.join("a-photos")).unwrap();
        // A credential path, a missing target and a device.
        symlink(real.join("secrets"), home.join(".aws")).unwrap();
        symlink(real.join("absent"), home.join("broken")).unwrap();
        symlink("/dev/null", home.join(".bash_history")).unwrap();
        // A credential path that leads to a read path.
        symlink(".cargo", home.join(".docker")).unwrap();
        rules.add_deny_read_entries(Some(&home), false).unwrap();

        for entry in &rules.deny_read_entries {
            assert!(!Path::new(entry).is_symlink(), "{entry}");
        }
        let share = home.join(".local/share").to_str().unwrap().to_owned();
        assert!(rules.deny_read_entries.contains(&share));
        // The targets are at the end. `.local/share` hides the target of
        // `claude`.
        let count = rules.deny_read_entries.len();
        let expected = ["data", "secrets"].map(|rel| real.join(rel).to_str().unwrap().to_owned());
        assert_eq!(rules.deny_read_entries[count - 2..], expected);
        let outside = |entry: &&String| {
            !Path::new(entry).starts_with(&home) && entry.as_str() != "/elsewhere"
        };
        assert_eq!(rules.deny_read_entries.iter().filter(outside).count(), 2);
    }

    #[test]
    fn without_nested_read_a_credential_path_above_a_read_path_is_not_denied() {
        let (_dir, home, mut rules) = scratch_home();
        std::fs::create_dir_all(home.join(".aws")).unwrap();
        for file in [".aws/config", ".aws/credentials"] {
            std::fs::write(home.join(file), "x").unwrap();
        }
        let path = |rel: &str| home.join(rel).to_str().unwrap().to_owned();
        rules.read.push(path(".aws/config"));

        let mut nested = rules.clone();
        nested.add_deny_read_entries(Some(&home), true).unwrap();
        assert!(nested.deny_read_entries.contains(&path(".aws")));
        assert!(!nested.deny_read_entries.contains(&path(".aws/credentials")));

        rules.add_deny_read_entries(Some(&home), false).unwrap();
        assert!(!rules.deny_read_entries.contains(&path(".aws")));
        assert!(rules.deny_read_entries.contains(&path(".aws/credentials")));
        assert!(!rules.deny_read_entries.contains(&path(".aws/config")));
        // The other credential paths stay, also below a listed directory.
        assert!(rules.deny_read_entries.contains(&path(".config/gh")));
        assert!(rules.deny_read_entries.contains(&path(".kube")));
    }

    /// The host rules of a session in `~/Developer/2026/bdd` for the
    /// built-in definition of `agent` on the system `os`, with `bd` and
    /// `codex` in `~/.local/bin`.
    fn host_rules(agent: &str, os: &str) -> (tempfile::TempDir, PathBuf, SandboxRules) {
        let (dir, home, mut rules) = scratch_home_with_bd();
        let bin = home.join(".local/bin");
        bd_file(&bin.join("codex"), 0o755);
        let def = crate::AgentDef::builtin(agent).unwrap().unwrap();
        rules.deny_read = vec![home.to_str().unwrap().to_owned()];
        rules.read.retain(|path| !path.ends_with("/bd"));
        let search = bd_search(&[&bin]);
        rules
            .add_host_rules(
                def.sandbox.as_ref(),
                "bd",
                &def.command,
                Some(&search),
                Some(&home),
                os,
            )
            .unwrap();
        (dir, home, rules)
    }

    #[test]
    fn the_codex_rules_on_linux_have_no_read_path_below_a_denied_entry() {
        let (_dir, home, rules) = host_rules("codex", "linux");
        let path = |rel: &str| home.join(rel).to_str().unwrap().to_owned();
        // Codex starts its program again in bubblewrap.
        for program in [".local/bin/bd", ".local/bin/codex"] {
            assert!(rules.read.contains(&path(program)), "{program}");
        }
        for read in rules.read.iter().filter(|read| !rules.write.contains(read)) {
            let above = rules
                .deny_read_entries
                .iter()
                .find(|entry| Path::new(read).starts_with(entry));
            assert_eq!(above, None, "{read}");
        }
        for denied in [
            ".ssh",
            ".zshrc",
            ".config/gh",
            ".local/bin/other",
            ".local/share",
            ".kube",
        ] {
            assert!(rules.deny_read_entries.contains(&path(denied)), "{denied}");
        }
        // The ancestors of the working directory, as on each system.
        for open in [".config", ".local", ".local/bin", "Developer"] {
            assert!(!rules.deny_read_entries.contains(&path(open)), "{open}");
        }
    }

    #[test]
    fn the_codex_rules_on_macos_deny_the_directory_above_a_read_path() {
        let (_dir, home, rules) = host_rules("codex", "macos");
        let path = |rel: &str| home.join(rel).to_str().unwrap().to_owned();
        assert!(rules.read.contains(&path(".local/bin/bd")));
        // Seatbelt does not start the Codex program again.
        assert!(!rules.read.contains(&path(".local/bin/codex")));
        for denied in [".config", ".local", ".ssh"] {
            assert!(rules.deny_read_entries.contains(&path(denied)), "{denied}");
        }
        for below in [".config/git", ".local/bin/other", ".local/share"] {
            assert!(!rules.deny_read_entries.contains(&path(below)), "{below}");
        }
        // A credential path is always in the list.
        assert!(rules.deny_read_entries.contains(&path(".config/gh")));
    }

    #[test]
    fn the_claude_rules_get_the_bd_program_and_no_list_of_entries() {
        for os in ["linux", "macos"] {
            let (_dir, home, rules) = host_rules("claude", os);
            let path = |rel: &str| home.join(rel).to_str().unwrap().to_owned();
            assert!(rules.read.contains(&path(".local/bin/bd")), "{os}");
            assert!(!rules.read.contains(&path(".local/bin/codex")), "{os}");
            assert!(rules.deny_read_entries.is_empty(), "{os}");
            assert_eq!(rules.deny_read, vec![home.to_str().unwrap().to_owned()]);
        }
    }

    #[test]
    fn the_open_directories_are_above_the_read_paths_below_home() {
        let (_dir, root, home) = bd_home();
        let bin = home.join(".local/bin");
        bd_file(&bin.join("bd"), 0o755);
        std::fs::create_dir_all(home.join(".nvm/versions/bin")).unwrap();
        let read = [
            home.join(".gitconfig"),
            home.join(".config/git"),
            bin.join("bd"),
            // A directory below a read path is readable, not only listed.
            home.join(".nvm"),
            home.join(".nvm/versions/bin/codex"),
            root.join("opt/tool"),
        ];
        assert_eq!(
            open_dirs(&read, &home),
            vec![home.join(".config"), home.join(".local"), bin]
        );
        assert!(open_dirs(&[home.join(".cargo")], &home).is_empty());
    }
}

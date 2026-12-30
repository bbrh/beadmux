//! `bdm doctor`: checks the tools and shows the paths of `bdm`. The exit
//! code is 1 when `bd`, tmux, the CLI of the default agent or the workspace
//! is missing. The command shows the CLI of each agent definition, but only
//! the default agent changes the exit code.
//!
//! With the sandbox on, the command also checks the sandbox program:
//! `sandbox-exec` on macOS, `bwrap` and `socat` on Linux. A missing program
//! gives the exit code 1. An agent without a sandbox gets `(no sandbox)`,
//! and a setting that a sandboxed start refuses gives a warning. In a
//! workspace in the `bd` server mode, an agent whose sandbox cannot reach
//! the Dolt server gives a warning. The line `sandbox sockets` shows the
//! Unix sockets of `agent.sandbox_sockets`. `agent.sandbox_local_ports`
//! gives a warning, because it opens all local ports. A setting that has
//! no effect on this system also gives a warning. A sandboxed agent
//! gives a note that names the files of its `sandbox.ignored_files` that
//! exist in the project root, for example `.claude/settings.json`. A `bd`
//! program below the home directory gives a note with the paths that the
//! sandbox allows. The program of an agent gives the same note on a system
//! where its sandbox starts the program again (Codex on Linux), and a
//! warning when the program is a script. On a system where the sandbox of
//! an agent cannot open a read path below a denied directory, a note names
//! the directories whose names the commands can see.
//!
//! The line `project files` tells if a project session can be locked
//! (ARCHITECTURE 8.29): the command runs the outer sandbox one time on a
//! temporary directory. `no limit` gives a warning, not the exit code 1.
//!
//! On Linux, an empty `config.lock` in the git directory that a sandbox of
//! Claude Code left gives a warning. The command never deletes the file.
//!
//! The command also shows `gh` and `gh auth status`. Only `bdm pr`, `bdm
//! prs`, `bdm review <number>` and the `u` key of the TUI need `gh`, so a
//! missing `gh` gives a warning, not the exit code 1.
//!
//! The command does not need a workspace, so it also works when `bd` is
//! missing.

use std::path::{Path, PathBuf};
use std::process::{ExitCode, Stdio};
use std::time::Duration;

use beadmux_beads::{BdCli, BdCliConfig};
use beadmux_core::agent::def::{DENY_READ_ENTRIES_PLACEHOLDER, SandboxDef};
use beadmux_core::agent::launch::{check_bd_server, check_sandbox};
use beadmux_core::agent::sandbox::{
    BdServer, HOME_READ_PATHS, expand_home, home_dir, open_dirs, program_read_paths, socket_paths,
};
use beadmux_core::config_lock::{ConfigLock, ConfigLockState, sandbox_config_lock};
use beadmux_core::{AgentDef, AgentRegistry, Config, CoreError, LockProgram, Paths, tmux_conf};

use crate::context::{LoadOptions, ToolReport, ToolState, bd_config, discover, project_root_of};

/// The system of this build, as in `sandbox.*_systems` of an agent
/// definition.
const OS: &str = std::env::consts::OS;

/// The warning when no project session can be locked.
const NO_ROOT_LOCK: &str = "bdm cannot lock the project files for a project session, so a project \
                            session starts only with --unlock and has no limit";

/// Runs the command.
pub async fn run(options: &LoadOptions) -> anyhow::Result<ExitCode> {
    let paths = Paths::from_env()?;
    let overrides = options.overrides();
    let (global, _) = Config::load(&paths, None, &overrides)?;
    let (bd, workspace) = match discover(&global, &options.dir).await {
        Ok((bd, info)) => {
            let root = project_root_of(&info.path);
            (bd, Ok((info.path, root)))
        }
        Err(err) => {
            // Without a directory, a `bd` start error would look like a
            // missing `bd`.
            let config = BdCliConfig {
                working_dir: None,
                ..bd_config(&global, &options.dir)
            };
            (BdCli::new(config), Err(format!("{err:#}")))
        }
    };
    let root = workspace.as_ref().ok().map(|(_, root)| root.as_path());
    let (config, config_warnings) = Config::load(&paths, root, &overrides)?;
    let (agents, agent_warnings) = AgentRegistry::load(&paths)?;
    let mut warnings: Vec<String> = config_warnings
        .iter()
        .map(ToString::to_string)
        .chain(agent_warnings.iter().map(ToString::to_string))
        .collect();
    let mut unsandboxed = Vec::new();
    let mut notes = Vec::new();
    let mut sockets = Vec::new();
    if config.agent.sandbox {
        let mut sandboxed = Vec::new();
        for def in agents.defs() {
            match check_sandbox(def, &config.agent_config(&def.id)) {
                Ok(_) => sandboxed.push(def),
                Err(CoreError::NoSandbox { .. }) => unsandboxed.push(def.id.clone()),
                Err(err) => warnings.push(err.to_string()),
            }
        }
        if let Some(root) = root {
            notes.extend(
                sandboxed
                    .iter()
                    .filter_map(|def| ignored_files_note(def, root)),
            );
        }
        if unsandboxed.contains(&config.agent.default) {
            warnings.push(format!(
                "the default agent {} has no sandbox, so a bead start needs --no-sandbox \
                 or agent.sandbox = false",
                config.agent.default
            ));
        }
        let home = home_dir();
        if let Some(home) = &home {
            let search = std::env::var_os("PATH");
            let allowed = program_read_paths(&config.beads.bd_path, search.as_deref(), home);
            notes.extend(bd_note(&allowed));
            // The read paths below the home directory of each session.
            let mut read: Vec<PathBuf> =
                HOME_READ_PATHS.iter().map(|name| home.join(name)).collect();
            let extra: Vec<PathBuf> = config
                .agent
                .sandbox_read
                .iter()
                .filter_map(|path| expand_home(path, Some(home)).ok())
                .collect();
            read.extend(extra.iter().cloned());
            read.extend(allowed);
            for def in &sandboxed {
                let command = config.agent_config(&def.id).command;
                let command = command.as_deref().unwrap_or(&def.command);
                let program = program_read_paths(command, search.as_deref(), home);
                let home_notes = home_notes(def, &program, &read, &extra, home, OS);
                warnings.extend(home_notes.warning);
                notes.extend(home_notes.notes);
            }
        }
        sockets = config
            .agent
            .sandbox_sockets
            .iter()
            .map(|socket| socket_text(socket, home.as_deref()))
            .collect();
        warnings.extend(network_warnings(
            &sandboxed,
            !sockets.is_empty(),
            config.agent.sandbox_local_ports,
            OS,
        ));
        if let Ok((workspace, _)) = &workspace
            && let Some(server) = BdServer::of_workspace(workspace)
        {
            let sockets =
                socket_paths(&config.agent, home_dir().as_deref()).unwrap_or_else(|err| {
                    warnings.push(err.to_string());
                    Vec::new()
                });
            let allowed = server.allowed(&sockets, config.agent.sandbox_local_ports);
            warnings.extend(server_warnings(&sandboxed, &server, allowed));
        }
    }
    if let Some(root) = root {
        match sandbox_config_lock(root).await {
            Ok(Some(lock)) => match config_lock_text(&lock) {
                (true, text) => warnings.push(text),
                (false, text) => notes.push(text),
            },
            Ok(None) => {}
            Err(err) => warnings.push(format!(
                "bdm cannot check the lock of the git config: {err}"
            )),
        }
    }
    let ((tools, agent_clis), gh, root_lock) = tokio::join!(
        ToolReport::check_all(&bd, &config, &agents),
        GhState::check(),
        LockProgram::check()
    );
    if root_lock.is_err() {
        warnings.push(NO_ROOT_LOCK.to_owned());
    }
    if !gh.version.is_ok() {
        warnings.push(GH_MISSING.to_owned());
    }
    let report = Report {
        tools,
        gh,
        sandbox: SandboxState::check(config.agent.sandbox),
        root_lock: root_lock.map(|program| program.path().to_path_buf()),
        sockets,
        unsandboxed,
        agents: agent_clis,
        default_agent: config.agent.default.clone(),
        workspace,
        tmux_conf: tmux_conf::config_file(&paths, &config),
        paths,
        socket: config.tmux.socket.clone(),
        control_mode: config.tmux.control_mode,
        warnings,
        notes,
    };
    print!("{}", report.render());
    Ok(if report.is_healthy() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

/// The text about a `config.lock` that a sandbox made, and `true` when it is
/// a warning. A file in use is a note, because the sandbox can remove it.
fn config_lock_text(lock: &ConfigLock) -> (bool, String) {
    let file = path(&lock.path);
    match &lock.state {
        ConfigLockState::Stale => (
            true,
            format!(
                "{file} is an empty file that a sandbox of Claude Code left. git takes it for \
                 its lock, so each write of the git config fails. No process that bdm can see \
                 uses the file. Delete it while no agent runs a command"
            ),
        ),
        ConfigLockState::InUse { pid } => (
            false,
            format!(
                "a live sandbox (process {pid}) uses {file}. Until the file is gone, each write \
                 of the git config fails. Do not delete it now. If it stays, run bdm doctor \
                 again while no agent runs a command"
            ),
        ),
        ConfigLockState::Unknown { reason } => (
            true,
            format!(
                "{file} is an empty file of a sandbox of Claude Code. While it is there, each \
                 write of the git config fails. bdm cannot tell if a live sandbox uses the \
                 file: {reason}. Stop the agents before you delete it"
            ),
        ),
    }
}

/// The warnings about the Dolt server of the `bd` server mode for the
/// sandboxed agents `defs`. `allowed` is [`BdServer::allowed`] for the
/// global settings.
fn server_warnings(defs: &[&AgentDef], server: &BdServer, allowed: bool) -> Vec<String> {
    defs.iter()
        .filter_map(|def| check_bd_server(def, Some(server), allowed).err())
        .map(|err| err.to_string())
        .collect()
}

/// The warnings about `agent.sandbox_sockets` (`sockets`: the list is not
/// empty) and `agent.sandbox_local_ports` for the sandboxed agents `defs`
/// on the system `os`. The local ports always give a warning: they open
/// all local ports, or they have no effect on this system.
fn network_warnings(defs: &[&AgentDef], sockets: bool, local_ports: bool, os: &str) -> Vec<String> {
    let names = |systems: fn(&SandboxDef) -> &[String]| -> Vec<&str> {
        defs.iter()
            .filter(|def| {
                def.sandbox
                    .as_ref()
                    .is_some_and(|sandbox| systems(sandbox).iter().any(|system| system == os))
            })
            .map(|def| def.name.as_str())
            .collect()
    };
    let mut warnings = Vec::new();
    if sockets && names(|sandbox| &sandbox.unix_socket_systems).is_empty() {
        warnings.push(format!(
            "agent.sandbox_sockets has no effect on {os}: no sandbox of an agent can allow \
             one Unix socket"
        ));
    }
    if local_ports {
        let open = names(|sandbox| &sandbox.local_port_systems);
        warnings.push(if open.is_empty() {
            format!(
                "agent.sandbox_local_ports = true has no effect on {os}: no sandbox of an \
                 agent can connect to a local port"
            )
        } else {
            format!(
                "agent.sandbox_local_ports = true: the sandbox of {} lets the commands \
                 connect to all local ports and listen on them",
                open.join(", ")
            )
        });
    }
    warnings
}

/// One socket of `agent.sandbox_sockets` for the line `sandbox sockets`:
/// the path with `~/` replaced, and a mark when no socket is there.
fn socket_text(socket: &Path, home: Option<&Path>) -> String {
    use std::os::unix::fs::FileTypeExt as _;
    let path = expand_home(socket, home).unwrap_or_else(|_| socket.to_path_buf());
    let mark = match std::fs::metadata(&path) {
        Ok(meta) if meta.file_type().is_socket() => "",
        Ok(_) => " (not a socket)",
        Err(_) => " (not found)",
    };
    format!("{}{mark}", path.display())
}

/// The note for a `bd` program below the home directory. `allowed` is the
/// result of [`program_read_paths`]: the only paths of the program that a
/// sandboxed session can read.
fn bd_note(allowed: &[PathBuf]) -> Option<String> {
    if allowed.is_empty() {
        return None;
    }
    let list: Vec<String> = allowed
        .iter()
        .map(|path| path.display().to_string())
        .collect();
    Some(format!(
        "bd is below the home directory. The sandbox of a bead session allows the read of {} \
         only. For other tools below the home directory, use agent.sandbox_read",
        list.join(", ")
    ))
}

/// The notes and the warning of [`home_notes`].
#[derive(Debug, Default, PartialEq, Eq)]
struct HomeNotes {
    notes: Vec<String>,
    warning: Option<String>,
}

/// What the sandbox of `def` does with the home directory on the system
/// `os`, next to the rules of each agent:
///
/// - On a system where the sandbox starts the program of the agent again
///   (`sandbox.program_read_systems`), a note names the read paths of a
///   program below the home directory. `program` is the result of
///   [`program_read_paths`] for the command of the agent. A program that is
///   a script, for example of a Node.js package, starts another program.
///   `bdm` does not know that program, so a warning tells the operator to
///   open its directory. A script below a path of `extra` (the setting
///   `agent.sandbox_read`) gives no warning.
/// - On a system where the sandbox cannot open a read path below a denied
///   directory (`{deny_read_entries}` without `sandbox.nested_read_systems`),
///   a note names the directories that `bdm` does not deny for the read
///   paths `read` and `program` ([`open_dirs`]).
fn home_notes(
    def: &AgentDef,
    program: &[PathBuf],
    read: &[PathBuf],
    extra: &[PathBuf],
    home: &Path,
    os: &str,
) -> HomeNotes {
    let Some(sandbox) = &def.sandbox else {
        return HomeNotes::default();
    };
    let name = &def.name;
    let list = |paths: &[PathBuf]| -> String {
        let texts: Vec<String> = paths.iter().map(|item| path(item)).collect();
        texts.join(", ")
    };
    let mut out = HomeNotes::default();
    let program = if sandbox.reads_program(os) {
        program
    } else {
        &[]
    };
    if let Some(file) = program.last() {
        out.notes.push(format!(
            "the program of {name} is below the home directory. On {os}, the sandbox of {name} \
             starts this program again, so the sandbox of a bead session allows the read of {}",
            list(program)
        ));
        if is_script(file) && !extra.iter().any(|dir| file.starts_with(dir)) {
            out.warning = Some(format!(
                "the program of {name}, {}, is a script. On {os}, the sandbox of {name} must \
                 read the program that this script starts. When that program is below the home \
                 directory, add its directory to agent.sandbox_read, for example ~/.nvm",
                path(file)
            ));
        }
    }
    if sandbox.uses(DENY_READ_ENTRIES_PLACEHOLDER) && !sandbox.nested_read(os) {
        let mut all = read.to_vec();
        all.extend(program.iter().cloned());
        let dirs = open_dirs(&all, home);
        if !dirs.is_empty() {
            out.notes.push(format!(
                "on {os}, the sandbox of {name} cannot open a read path below a denied \
                 directory. Thus the commands of {name} can see the names in these directories, \
                 but cannot read the other entries: {}",
                list(&dirs)
            ));
        }
    }
    out
}

/// True when the file `path` starts with `#!`.
fn is_script(path: &Path) -> bool {
    use std::io::Read as _;
    let mut start = [0u8; 2];
    std::fs::File::open(path)
        .and_then(|mut file| file.read_exact(&mut start))
        .is_ok_and(|()| start == *b"#!")
}

/// The note that names the files of `sandbox.ignored_files` of `def` that
/// exist in the project root `root`, or `None` when no file exists.
fn ignored_files_note(def: &AgentDef, root: &Path) -> Option<String> {
    let files: Vec<&str> = def
        .sandbox
        .iter()
        .flat_map(|sandbox| &sandbox.ignored_files)
        .filter(|file| root.join(file).exists())
        .map(String::as_str)
        .collect();
    (!files.is_empty()).then(|| {
        format!(
            "a sandboxed bead session of {} does not load these files of the project: {}",
            def.name,
            files.join(", ")
        )
    })
}

/// The state of the sandbox program of this system.
#[derive(Debug, Clone, PartialEq, Eq)]
enum SandboxState {
    /// `agent.sandbox = false` or `--no-sandbox`.
    Off,
    /// The program is there. The value names it.
    Ok(&'static str),
    /// A program is missing. The value is the install hint.
    Missing(String),
}

impl SandboxState {
    /// Looks for the sandbox program of the agents: `sandbox-exec` on
    /// macOS, `bwrap` and `socat` on Linux.
    fn check(on: bool) -> Self {
        if !on {
            return Self::Off;
        }
        if cfg!(target_os = "macos") {
            if Path::new("/usr/bin/sandbox-exec").exists() {
                Self::Ok("Seatbelt (sandbox-exec)")
            } else {
                Self::Missing("/usr/bin/sandbox-exec is missing".to_owned())
            }
        } else {
            let missing: Vec<&str> = ["bwrap", "socat"]
                .into_iter()
                .filter(|program| !on_path(program))
                .collect();
            if missing.is_empty() {
                Self::Ok("bubblewrap (bwrap, socat)")
            } else {
                Self::Missing(format!(
                    "{} not on the PATH: install bubblewrap and socat, \
                     for example `sudo apt-get install bubblewrap socat`",
                    missing.join(" and ")
                ))
            }
        }
    }
}

/// The install hint of `gh`.
const GH_INSTALL_HINT: &str = "install the GitHub CLI, for example `brew install gh`";
/// The warning for a `gh` that does not work.
const GH_MISSING: &str = "bdm pr, bdm prs, bdm review <number> and the u key of the TUI need gh. Install gh and run `gh auth login`";
/// The time limit of `gh --version`.
const GH_VERSION_TIMEOUT: Duration = Duration::from_secs(5);
/// The time limit of `gh auth status`: it asks the host.
const GH_AUTH_TIMEOUT: Duration = Duration::from_secs(10);

/// The state of `gh` and of its login.
#[derive(Debug, Clone, PartialEq, Eq)]
struct GhState {
    /// The first line of `gh --version`.
    version: ToolState,
    /// The login line of `gh auth status`, or its error. `None` when `gh`
    /// does not work.
    auth: Option<Result<String, String>>,
}

impl GhState {
    /// Runs `gh --version`, then `gh auth status`.
    async fn check() -> Self {
        let version = match run_gh(&["--version"], GH_VERSION_TIMEOUT).await {
            Err(state) => state,
            Ok((true, stdout, _)) => {
                ToolState::Ok(first_line(&stdout).unwrap_or_else(|| "unknown".to_owned()))
            }
            Ok((false, stdout, stderr)) => ToolState::Error(
                first_line(&stderr)
                    .or_else(|| first_line(&stdout))
                    .unwrap_or_else(|| "`gh --version` failed".to_owned()),
            ),
        };
        if !version.is_ok() {
            return Self {
                version,
                auth: None,
            };
        }
        let auth = match run_gh(&["auth", "status"], GH_AUTH_TIMEOUT).await {
            Err(ToolState::Error(err) | ToolState::Missing(err) | ToolState::Ok(err)) => Err(err),
            Ok((success, stdout, stderr)) => auth_result(success, &stdout, &stderr),
        };
        Self {
            version,
            auth: Some(auth),
        }
    }
}

/// Runs `gh <args>` and returns the success, the stdout and the stderr. A
/// missing `gh` gives `ToolState::Missing`, other start errors and the time
/// limit `ToolState::Error`.
async fn run_gh(args: &[&str], timeout: Duration) -> Result<(bool, String, String), ToolState> {
    let mut command = tokio::process::Command::new("gh");
    command
        .args(args)
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    match tokio::time::timeout(timeout, command.output()).await {
        Err(_) => Err(ToolState::Error(format!(
            "`gh {}` did not finish in {}s",
            args.join(" "),
            timeout.as_secs()
        ))),
        Ok(Err(err)) if err.kind() == std::io::ErrorKind::NotFound => {
            Err(ToolState::Missing(GH_INSTALL_HINT.to_owned()))
        }
        Ok(Err(err)) => Err(ToolState::Error(format!("cannot run `gh`: {err}"))),
        Ok(Ok(output)) => Ok((
            output.status.success(),
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )),
    }
}

/// The result of `gh auth status`: the line `Logged in to ...` without its
/// mark, else the first line of the error. The other lines can show a part
/// of the token, so the report does not show them.
fn auth_result(success: bool, stdout: &str, stderr: &str) -> Result<String, String> {
    let all = || stdout.lines().chain(stderr.lines());
    if success {
        let line = all()
            .map(|line| line.trim().trim_start_matches(['✓', '✔']).trim())
            .find(|line| line.starts_with("Logged in"))
            .unwrap_or("logged in");
        return Ok(line.to_owned());
    }
    Err(first_line(stderr)
        .or_else(|| first_line(stdout))
        .unwrap_or_else(|| "`gh auth status` failed".to_owned()))
}

/// The first line that is not empty, without the spaces at its ends.
fn first_line(text: &str) -> Option<String> {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_owned)
}

/// True when a file `name` is in a directory of the `PATH`.
fn on_path(name: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join(name).is_file()))
}

struct Report {
    tools: ToolReport,
    /// `gh` and its login. Optional: it does not change the exit code.
    gh: GhState,
    /// The sandbox program.
    sandbox: SandboxState,
    /// The program that locks the project files for a project session, or
    /// why it does not work.
    root_lock: Result<PathBuf, String>,
    /// The Unix sockets of `agent.sandbox_sockets`, when the sandbox is on.
    sockets: Vec<String>,
    /// The ids of the agents without a sandbox, when the sandbox is on.
    unsandboxed: Vec<String>,
    /// The id and the CLI state of each agent definition.
    agents: Vec<(String, ToolState)>,
    /// The id of the default agent.
    default_agent: String,
    /// The workspace and the project root, or the discovery error.
    workspace: Result<(PathBuf, PathBuf), String>,
    paths: Paths,
    socket: String,
    /// The configuration file of the tmux server, or `None` for the
    /// configuration of the user.
    tmux_conf: Option<PathBuf>,
    /// The setting `tmux.control_mode`.
    control_mode: bool,
    warnings: Vec<String>,
    /// Facts for the operator that do not change the exit code.
    notes: Vec<String>,
}

impl Report {
    fn is_healthy(&self) -> bool {
        let tools = [&self.tools.bd, &self.tools.tmux, &self.tools.claude];
        tools.iter().all(|tool| tool.is_ok())
            && self.workspace.is_ok()
            && !matches!(self.sandbox, SandboxState::Missing(_))
    }

    fn render(&self) -> String {
        let mut lines: Vec<(String, String)> = vec![
            ("bd".to_owned(), tool(&self.tools.bd)),
            ("tmux".to_owned(), tool(&self.tools.tmux)),
            ("gh".to_owned(), tool(&self.gh.version)),
        ];
        match &self.gh.auth {
            Some(Ok(login)) => lines.push(("gh auth".to_owned(), format!("ok       {login}"))),
            Some(Err(err)) => lines.push(("gh auth".to_owned(), format!("error    {err}"))),
            None => {}
        }
        lines.extend(self.agents.iter().map(|(id, state)| {
            let mut text = tool(state);
            if self.unsandboxed.contains(id) {
                text.push_str("  (no sandbox)");
            }
            (format!("agent {id}"), text)
        }));
        lines.push(("default agent".to_owned(), self.default_agent_text()));
        lines.push(("sandbox".to_owned(), self.sandbox_text()));
        let root_lock = match &self.root_lock {
            Ok(program) => format!("locked   {}", path(program)),
            Err(reason) => format!("no limit {reason}"),
        };
        lines.push(("project files".to_owned(), root_lock));
        if !self.sockets.is_empty() {
            lines.push(("sandbox sockets".to_owned(), self.sockets.join(", ")));
        }
        match &self.workspace {
            Ok((workspace, root)) => {
                lines.push(("workspace".to_owned(), path(workspace)));
                lines.push(("project root".to_owned(), path(root)));
            }
            Err(err) => lines.push(("workspace".to_owned(), format!("missing  {err}"))),
        }
        let config_file = self.paths.config_file();
        let config_state = if config_file.exists() {
            ""
        } else {
            " (not found)"
        };
        lines.extend([
            (
                "config file".to_owned(),
                format!("{}{config_state}", path(&config_file)),
            ),
            ("data dir".to_owned(), path(self.paths.data_dir())),
            ("log file".to_owned(), path(&self.paths.log_file())),
            ("tmux socket".to_owned(), self.socket.clone()),
            ("tmux config".to_owned(), self.tmux_conf_text()),
            ("agent view".to_owned(), self.agent_view_text().to_owned()),
        ]);
        let width = lines
            .iter()
            .map(|(key, _)| key.chars().count())
            .max()
            .unwrap_or(0);
        let mut out = String::new();
        for (key, value) in lines {
            out.push_str(&format!("{key:<width$}  {value}\n"));
        }
        for warning in &self.warnings {
            out.push_str(&format!("warning: {warning}\n"));
        }
        for note in &self.notes {
            out.push_str(&format!("note: {note}\n"));
        }
        out
    }
}

impl Report {
    /// The id of the default agent, or the error when no agent definition
    /// has this id.
    fn default_agent_text(&self) -> String {
        let id = &self.default_agent;
        if self.agents.iter().any(|(agent, _)| agent == id) {
            id.clone()
        } else {
            tool(&self.tools.claude)
        }
    }

    fn sandbox_text(&self) -> String {
        match &self.sandbox {
            SandboxState::Off => "off      agent.sandbox = false or --no-sandbox".to_owned(),
            SandboxState::Ok(program) => format!("ok       {program}"),
            SandboxState::Missing(hint) => format!("missing  {hint}"),
        }
    }

    fn agent_view_text(&self) -> &'static str {
        if self.control_mode {
            "tmux control mode"
        } else {
            "capture-pane at each interval (tmux.control_mode = false)"
        }
    }

    fn tmux_conf_text(&self) -> String {
        let file = self
            .tmux_conf
            .as_deref()
            .map_or_else(|| "~/.tmux.conf (tmux.user_config)".to_owned(), path);
        format!("{file}, read only when the tmux server starts")
    }
}

fn tool(state: &ToolState) -> String {
    match state {
        ToolState::Ok(version) => format!("ok       {version}"),
        ToolState::Missing(hint) => format!("missing  {hint}"),
        ToolState::Error(err) => format!("error    {err}"),
    }
}

fn path(path: &Path) -> String {
    path.display().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A report with three agents. `claude` is the state of the default
    /// agent `claude`. The CLI of `codex` is missing.
    fn report(claude: ToolState, workspace: Result<(PathBuf, PathBuf), String>) -> Report {
        Report {
            agents: vec![
                ("claude".into(), claude.clone()),
                (
                    "codex".into(),
                    ToolState::Missing("brew install codex".into()),
                ),
                ("opencode".into(), ToolState::Ok("1.18.3".into())),
            ],
            tools: ToolReport {
                bd: ToolState::Ok("1.0.5".into()),
                tmux: ToolState::Ok("3.8".into()),
                claude,
            },
            gh: GhState {
                version: ToolState::Ok("gh version 2.83.0 (2025-11-04)".into()),
                auth: Some(Ok("Logged in to github.com account op (keyring)".into())),
            },
            sandbox: SandboxState::Ok("Seatbelt (sandbox-exec)"),
            root_lock: Ok("/usr/bin/sandbox-exec".into()),
            sockets: Vec::new(),
            unsandboxed: vec!["opencode".into()],
            default_agent: "claude".into(),
            workspace,
            paths: Paths::new("/nonexistent/c", "/nonexistent/d"),
            socket: "bdm".into(),
            tmux_conf: Some(PathBuf::from("/nonexistent/d/tmux.conf")),
            control_mode: true,
            warnings: vec!["a warning".into()],
            notes: vec!["a note".into()],
        }
    }

    #[test]
    fn a_healthy_report_lists_tools_agents_and_paths() {
        let report = report(
            ToolState::Ok("2.1.0 (Claude Code)".into()),
            Ok((PathBuf::from("/repo/.beads"), PathBuf::from("/repo"))),
        );
        // A missing CLI of an agent that is not the default is healthy.
        assert!(report.is_healthy());
        let expected = "\
bd              ok       1.0.5
tmux            ok       3.8
gh              ok       gh version 2.83.0 (2025-11-04)
gh auth         ok       Logged in to github.com account op (keyring)
agent claude    ok       2.1.0 (Claude Code)
agent codex     missing  brew install codex
agent opencode  ok       1.18.3  (no sandbox)
default agent   claude
sandbox         ok       Seatbelt (sandbox-exec)
project files   locked   /usr/bin/sandbox-exec
workspace       /repo/.beads
project root    /repo
config file     /nonexistent/c/config.toml (not found)
data dir        /nonexistent/d
log file        /nonexistent/d/logs/bdm.log
tmux socket     bdm
tmux config     /nonexistent/d/tmux.conf, read only when the tmux server starts
agent view      tmux control mode
warning: a warning
note: a note
";
        assert_eq!(report.render(), expected);
        // Only a project session needs the program, so the exit code stays.
        let report = Report {
            root_lock: Err("bwrap (bubblewrap) is not installed".into()),
            ..report
        };
        assert!(report.is_healthy());
        let line = "project files   no limit bwrap (bubblewrap) is not installed\n";
        assert!(report.render().contains(line), "{}", report.render());
    }

    #[test]
    fn a_note_names_the_allowed_paths_of_a_bd_below_home() {
        assert_eq!(bd_note(&[]), None);
        let allowed = [
            PathBuf::from("/home/u/.local/bin/bd"),
            PathBuf::from("/home/u/.local/share/bd/bd-1.3.4"),
        ];
        assert_eq!(
            bd_note(&allowed).as_deref(),
            Some(
                "bd is below the home directory. The sandbox of a bead session allows the read \
                 of /home/u/.local/bin/bd, /home/u/.local/share/bd/bd-1.3.4 only. For other \
                 tools below the home directory, use agent.sandbox_read"
            )
        );
    }

    #[test]
    fn the_home_notes_name_the_program_of_codex_and_the_open_directories_on_linux() {
        let claude = AgentDef::builtin("claude").unwrap().unwrap();
        let codex = AgentDef::builtin("codex").unwrap().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let home = std::fs::canonicalize(dir.path()).unwrap();
        let bin = home.join(".local/bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("codex"), b"\x7fELF").unwrap();
        let read = [home.join(".config/git"), home.join(".cargo")];
        let program = [bin.join("codex")];
        let text = |rel: &str| home.join(rel).display().to_string();

        let linux = home_notes(&codex, &program, &read, &[], &home, "linux");
        assert_eq!(linux.warning, None);
        assert_eq!(
            linux.notes,
            [
                format!(
                    "the program of Codex is below the home directory. On linux, the sandbox of \
                     Codex starts this program again, so the sandbox of a bead session allows \
                     the read of {}",
                    text(".local/bin/codex")
                ),
                format!(
                    "on linux, the sandbox of Codex cannot open a read path below a denied \
                     directory. Thus the commands of Codex can see the names in these \
                     directories, but cannot read the other entries: {}, {}, {}",
                    text(".config"),
                    text(".local"),
                    text(".local/bin")
                ),
            ]
        );
        // A program outside the home directory gives only the second note.
        let outside = home_notes(&codex, &[], &read, &[], &home, "linux");
        assert_eq!(outside.notes.len(), 1);
        assert!(outside.notes[0].ends_with(&text(".config")));
        // No directory is above a read path: no note.
        let top = [home.join(".cargo")];
        assert_eq!(
            home_notes(&codex, &[], &top, &[], &home, "linux"),
            HomeNotes::default()
        );
        // Seatbelt opens a read path below a denied directory, and Codex
        // does not start its program again there. The sandbox of Claude
        // Code denies the home directory itself.
        assert_eq!(
            home_notes(&codex, &program, &read, &[], &home, "macos"),
            HomeNotes::default()
        );
        for os in ["linux", "macos"] {
            assert_eq!(
                home_notes(&claude, &program, &read, &[], &home, os),
                HomeNotes::default()
            );
        }
    }

    #[test]
    fn a_script_as_the_program_of_codex_gives_a_warning_on_linux() {
        let codex = AgentDef::builtin("codex").unwrap().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let home = std::fs::canonicalize(dir.path()).unwrap();
        let node = home.join(".nvm/versions/node/v22");
        let script = node.join("lib/node_modules/@openai/codex/bin/codex.js");
        std::fs::create_dir_all(script.parent().unwrap()).unwrap();
        std::fs::write(&script, "#!/usr/bin/env node\n").unwrap();
        // The link `bin/codex` and its target, as `program_read_paths` gives
        // them.
        let program = [node.join("bin/codex"), script.clone()];

        let notes = home_notes(&codex, &program, &[], &[], &home, "linux");
        assert_eq!(
            notes.warning,
            Some(format!(
                "the program of Codex, {}, is a script. On linux, the sandbox of Codex must \
                 read the program that this script starts. When that program is below the home \
                 directory, add its directory to agent.sandbox_read, for example ~/.nvm",
                script.display()
            ))
        );
        assert_eq!(notes.notes.len(), 2);
        // The operator opened the directory of the script.
        let extra = [home.join(".nvm")];
        let notes = home_notes(&codex, &program, &extra, &extra, &home, "linux");
        assert_eq!(notes.warning, None);
        // The directories below `~/.nvm` are readable, so no note names them.
        assert_eq!(notes.notes.len(), 1);
        assert_eq!(
            home_notes(&codex, &program, &[], &[], &home, "macos"),
            HomeNotes::default()
        );
        assert!(!is_script(&home.join("absent")));
        assert!(!is_script(&home));
    }

    #[test]
    fn a_note_names_the_project_files_that_a_sandboxed_session_ignores() {
        let claude = AgentDef::builtin("claude").unwrap().unwrap();
        let codex = AgentDef::builtin("codex").unwrap().unwrap();
        let root = tempfile::tempdir().unwrap();
        assert_eq!(ignored_files_note(&claude, root.path()), None);
        std::fs::create_dir_all(root.path().join(".claude/skills")).unwrap();
        for file in [".claude/settings.json", ".mcp.json", "CLAUDE.md"] {
            std::fs::write(root.path().join(file), "{}").unwrap();
        }
        assert_eq!(
            ignored_files_note(&claude, root.path()).as_deref(),
            Some(
                "a sandboxed bead session of Claude Code does not load these files of the \
                 project: .claude/settings.json, .mcp.json, CLAUDE.md, .claude/skills"
            )
        );
        assert_eq!(ignored_files_note(&codex, root.path()), None);
    }

    #[test]
    fn gh_is_optional_and_its_login_shows_without_the_token() {
        let mut report = report(
            ToolState::Ok("2.1.0".into()),
            Ok((PathBuf::from("/r/.beads"), PathBuf::from("/r"))),
        );
        report.gh = GhState {
            version: ToolState::Missing(GH_INSTALL_HINT.into()),
            auth: None,
        };
        assert!(report.is_healthy());
        let text = report.render();
        assert!(
            has_line(&text, "gh", &format!("missing  {GH_INSTALL_HINT}")),
            "{text}"
        );
        assert!(!text.contains("gh auth"), "{text}");
        report.gh = GhState {
            version: ToolState::Ok("gh version 2.83.0".into()),
            auth: Some(Err("You are not logged into any GitHub hosts.".into())),
        };
        assert!(report.is_healthy());
        assert!(has_line(
            &report.render(),
            "gh auth",
            "error    You are not logged into any GitHub hosts."
        ));

        let status = "github.com\n  \u{2713} Logged in to github.com account op (keyring)\n  \
                      - Active account: true\n  - Token: gho_****\n";
        assert_eq!(
            auth_result(true, status, ""),
            Ok("Logged in to github.com account op (keyring)".to_owned())
        );
        assert_eq!(auth_result(true, "", ""), Ok("logged in".to_owned()));
        assert_eq!(
            auth_result(
                false,
                "",
                "\nYou are not logged into any GitHub hosts. To log in, run: gh auth login\n"
            ),
            Err(
                "You are not logged into any GitHub hosts. To log in, run: gh auth login"
                    .to_owned()
            )
        );
    }

    #[test]
    fn a_missing_sandbox_program_is_not_healthy() {
        let mut report = report(
            ToolState::Ok("2.1.0".into()),
            Ok((PathBuf::from("/r/.beads"), PathBuf::from("/r"))),
        );
        report.sandbox = SandboxState::Missing("bwrap not on the PATH".into());
        assert!(!report.is_healthy());
        assert!(has_line(
            &report.render(),
            "sandbox",
            "missing  bwrap not on the PATH"
        ));
        report.sandbox = SandboxState::Off;
        assert!(report.is_healthy());
        assert!(has_line(
            &report.render(),
            "sandbox",
            "off      agent.sandbox = false or --no-sandbox"
        ));
        assert_eq!(SandboxState::check(false), SandboxState::Off);
        if cfg!(target_os = "macos") {
            assert!(matches!(SandboxState::check(true), SandboxState::Ok(_)));
        }
    }

    #[test]
    fn only_a_stale_config_lock_tells_the_operator_to_delete_it() {
        let text = |state| {
            config_lock_text(&ConfigLock {
                path: "/p/.git/config.lock".into(),
                state,
            })
        };
        let (warning, stale) = text(ConfigLockState::Stale);
        assert!(warning);
        assert!(
            stale.starts_with("/p/.git/config.lock is an empty file"),
            "{stale}"
        );
        assert!(stale.contains("Delete it while no agent runs"), "{stale}");
        let (warning, used) = text(ConfigLockState::InUse { pid: 7 });
        assert!(!warning);
        assert!(
            used.contains("(process 7) uses /p/.git/config.lock"),
            "{used}"
        );
        assert!(used.contains("Do not delete it now"), "{used}");
        let (warning, unknown) = text(ConfigLockState::Unknown {
            reason: "no access".to_owned(),
        });
        assert!(warning);
        assert!(unknown.contains("cannot tell"), "{unknown}");
        assert!(unknown.contains("no access"), "{unknown}");
    }

    #[test]
    fn the_server_mode_gives_warnings_for_the_sandboxed_agents() {
        let claude = AgentDef::builtin("claude").unwrap().unwrap();
        let codex = AgentDef::builtin("codex").unwrap().unwrap();
        let defs = [&claude, &codex];
        let port = BdServer::Port {
            host: "127.0.0.1".to_owned(),
            port: Some(3307),
        };
        let warnings = server_warnings(&defs, &port, false);
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        assert!(warnings.iter().all(|w| w.starts_with(
            "the workspace uses the bd server mode with the port 127.0.0.1:3307, and the sandbox of "
        )));
        // The opt-in opens the local ports for Claude Code on macOS only.
        let warnings = server_warnings(&defs, &port, true);
        let refused = if cfg!(target_os = "macos") { 1 } else { 2 };
        assert_eq!(warnings.len(), refused, "{warnings:?}");
        assert!(
            warnings[refused - 1].contains("the sandbox of Codex"),
            "{warnings:?}"
        );
        let socket = BdServer::Socket(vec![PathBuf::from("/tmp/dolt.sock")]);
        assert_eq!(server_warnings(&defs, &socket, true).len(), refused);
        let warnings = server_warnings(&defs, &socket, false);
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        let remote = BdServer::Port {
            host: "db.example".to_owned(),
            port: Some(3307),
        };
        assert_eq!(server_warnings(&defs, &remote, true).len(), 2);
    }

    #[test]
    fn the_sockets_and_the_local_ports_give_a_line_and_warnings() {
        let claude = AgentDef::builtin("claude").unwrap().unwrap();
        let codex = AgentDef::builtin("codex").unwrap().unwrap();
        let defs = [&claude, &codex];
        assert!(network_warnings(&defs, false, false, "macos").is_empty());
        assert!(network_warnings(&defs, true, false, "macos").is_empty());
        assert_eq!(
            network_warnings(&defs, true, true, "macos"),
            [
                "agent.sandbox_local_ports = true: the sandbox of Claude Code lets the commands \
              connect to all local ports and listen on them"
            ]
        );
        assert_eq!(
            network_warnings(&defs, true, true, "linux"),
            [
                "agent.sandbox_sockets has no effect on linux: no sandbox of an agent can \
                 allow one Unix socket",
                "agent.sandbox_local_ports = true has no effect on linux: no sandbox of an \
                 agent can connect to a local port",
            ]
        );
        // Codex has no network, so it opens no socket and no port.
        assert_eq!(network_warnings(&[&codex], true, true, "macos").len(), 2);

        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        std::fs::write(home.join("file"), "").unwrap();
        assert_eq!(
            socket_text(Path::new("~/file"), Some(home)),
            format!("{} (not a socket)", home.join("file").display())
        );
        assert_eq!(
            socket_text(Path::new("/nonexistent/x.sock"), None),
            "/nonexistent/x.sock (not found)"
        );

        let mut report = report(
            ToolState::Ok("2.1.0".into()),
            Ok((PathBuf::from("/r/.beads"), PathBuf::from("/r"))),
        );
        assert!(!report.render().contains("sandbox sockets"));
        report.sockets = vec![
            "/tmp/.s.PGSQL.5432".into(),
            "/opt/x.sock (not found)".into(),
        ];
        assert!(has_line(
            &report.render(),
            "sandbox sockets",
            "/tmp/.s.PGSQL.5432, /opt/x.sock (not found)"
        ));
    }

    #[test]
    fn the_agent_view_line_names_the_capture_without_control_mode() {
        let mut report = report(
            ToolState::Ok("2.1.0".into()),
            Ok((PathBuf::from("/r/.beads"), PathBuf::from("/r"))),
        );
        report.control_mode = false;
        assert!(has_line(
            &report.render(),
            "agent view",
            "capture-pane at each interval (tmux.control_mode = false)"
        ));
    }

    #[test]
    fn user_config_shows_the_tmux_config_of_the_user() {
        let mut report = report(
            ToolState::Ok("2.1.0".into()),
            Ok((PathBuf::from("/r/.beads"), PathBuf::from("/r"))),
        );
        report.tmux_conf = None;
        assert!(has_line(
            &report.render(),
            "tmux config",
            "~/.tmux.conf (tmux.user_config), read only when the tmux server starts"
        ));
    }

    #[test]
    fn a_missing_tool_or_workspace_is_not_healthy() {
        let missing = report(
            ToolState::Missing("npm install".into()),
            Ok((PathBuf::from("/r/.beads"), PathBuf::from("/r"))),
        );
        assert!(!missing.is_healthy());
        assert!(has_line(
            &missing.render(),
            "agent claude",
            "missing  npm install"
        ));
        let no_workspace = report(ToolState::Ok("1".into()), Err("no workspace".into()));
        assert!(!no_workspace.is_healthy());
        let text = no_workspace.render();
        assert!(
            has_line(&text, "workspace", "missing  no workspace"),
            "{text}"
        );
        assert!(!text.contains("project root"));
    }

    #[test]
    fn an_unknown_default_agent_is_not_healthy() {
        let mut report = report(
            ToolState::Error("unknown agent \"nope\"".into()),
            Ok((PathBuf::from("/r/.beads"), PathBuf::from("/r"))),
        );
        report.default_agent = "nope".into();
        report.agents[0].1 = ToolState::Ok("2.1.0".into());
        assert!(!report.is_healthy());
        let text = report.render();
        assert!(
            has_line(&text, "default agent", "error    unknown agent \"nope\""),
            "{text}"
        );
        assert!(has_line(&text, "agent claude", "ok       2.1.0"), "{text}");
    }

    fn has_line(text: &str, key: &str, value: &str) -> bool {
        text.lines().any(|line| {
            line.strip_prefix(key)
                .is_some_and(|rest| rest.trim_start() == value)
        })
    }
}

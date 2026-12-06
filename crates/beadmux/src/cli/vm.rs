//! `bdm vm`: the Lima VM of the bead agents (ARCHITECTURE 8.15).
//!
//! `init` writes the Lima config and the provision script to
//! `<data>/vm/<name>/`, makes the ssh key of the user `agent`, and runs
//! `limactl create` and `limactl start`. `start`, `stop` and `status` work
//! on the instance of `vm.name`. `login` runs `claude setup-token` in the VM
//! as `agent`. After each start, `bdm` writes the ssh config of `agent`.
//! `init` and `sync` make the clone of the git project of the directory in
//! the VM and push the base branch. `sync` also fetches the bead branches.
//! `dolt` lets `bd` in the VM use the Dolt server of the project on the
//! host (ARCHITECTURE 8.17). `init` and `start` check this server, and warn
//! when the VM can reach it and it accepts `root` without a password.
//!
//! The commands read `[vm]` only from the global configuration file. They
//! run `limactl`, `ssh-keygen`, `ssh`, `git`, `bd` and `dolt` from the
//! `PATH`, with argv elements.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::Context as _;
use beadmux_beads::{BdCli, BdCliConfig, BeadsClient as _};
use beadmux_core::agent::sandbox::{BdServer, expand_home, home_dir};
use beadmux_core::vm::{
    self, BdRelease, HostDolt, Limactl, VmBd, VmError, VmFiles, VmProject, VmRemote, VmSpec,
    VmState,
};
use beadmux_core::{Config, CoreError, Paths, worktree};
use clap::Subcommand;

use crate::context::{LoadOptions, bd_config, discover};

/// The program that makes the ssh key.
const SSH_KEYGEN: &str = "ssh-keygen";
/// The program of `bdm vm login`.
const SSH: &str = "ssh";

/// A command of `bdm vm`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Subcommand)]
pub enum VmCommand {
    /// Make and start the VM: write the Lima config and the provision
    /// script, make the ssh key of the user agent, run `limactl create` and
    /// `limactl start`, and write the ssh config. In a git project, also make
    /// the clone of the project in the VM and push the base branch.
    Init,
    /// Start the VM and write the ssh config again.
    Start,
    /// Stop the VM.
    Stop,
    /// Show the state of the VM and its files.
    Status,
    /// Run `claude setup-token` in the VM as the user agent. The token stays
    /// in the VM, in a file with the mode 600.
    Login,
    /// Make the clone of the git project in the VM and the git remote
    /// bdm-vm when they do not exist, push the base branch, and fetch the
    /// bead branches to refs/remotes/bdm-vm/bead/*.
    Sync,
    /// Let bd in the VM use the Dolt server of the project on the host: make
    /// a Dolt user for the VM with rights only on the project database, and
    /// write the bd configuration and the password of this user in the VM.
    /// The project must use the bd server mode with a port in
    /// vm.dolt_ports.
    Dolt,
}

/// The project work of a command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProjectStep {
    /// `init`: the clone and the push, when the directory is in a git
    /// repository.
    Init,
    /// `sync`: the clone, the push and the fetch. The directory must be in a
    /// git repository.
    Sync,
}

/// Runs the command.
pub async fn run(options: &LoadOptions, command: VmCommand) -> anyhow::Result<ExitCode> {
    let paths = Paths::from_env()?;
    let (config, warnings) = Config::load(&paths, None, &options.overrides())?;
    for warning in &warnings {
        eprintln!("bdm: warning: {warning}");
    }
    let files = VmFiles::new(&paths, &config.vm.name);
    let limactl = Limactl::default();
    let name = files.name();
    match command {
        VmCommand::Init => {
            init(options, &config, &files, &limactl).await?;
            project(options, &paths, &files, ProjectStep::Init).await?;
            dolt_warnings(options, &config, &files).await;
            println!("Log in to Claude Code in the VM with `bdm vm login`.");
        }
        VmCommand::Start => {
            limactl.require(name).await?;
            start(&files, &limactl).await?;
            dolt_warnings(options, &config, &files).await;
        }
        VmCommand::Stop => {
            limactl.require(name).await?;
            limactl.stop(name).await?;
            println!("The VM {name} is stopped.");
        }
        VmCommand::Status => {
            let state = limactl.state(name).await;
            print!("{}", status_text(&files, &state));
            if matches!(state, VmState::NoLimactl | VmState::Error(_)) {
                return Ok(ExitCode::FAILURE);
            }
        }
        VmCommand::Login => login(&files, &limactl).await?,
        VmCommand::Sync => {
            running(&files, &limactl).await?;
            project(options, &paths, &files, ProjectStep::Sync).await?;
        }
        VmCommand::Dolt => {
            running(&files, &limactl).await?;
            dolt(options, &config, &files).await?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// The Dolt server of the workspace of the directory, when it uses the `bd`
/// server mode. `None` outside a workspace.
async fn host_dolt(options: &LoadOptions, config: &Config) -> Option<(PathBuf, HostDolt)> {
    let (_, info) = discover(config, &options.dir).await.ok()?;
    let host = HostDolt::of_workspace(&info.path)?;
    Some((info.path, host))
}

/// Shows a warning when the workspace of the directory uses the `bd` server
/// mode, and its port file and `metadata.json` give different ports, its
/// Dolt server does not run, or the firewall of the VM does not let its
/// port through. When the server runs and the VM can reach its port
/// (`vm.dolt_ports` or the firewall of the VM has it), a server that
/// accepts `root` without a password gives a warning too. Outside a
/// workspace, it shows nothing.
async fn dolt_warnings(options: &LoadOptions, config: &Config, files: &VmFiles) {
    let Some((_, host)) = host_dolt(options, config).await else {
        return;
    };
    if let Err(err) = host.check_port() {
        eprintln!("bdm: warning: {err}");
    }
    let running = host.check_running().await;
    if let Err(err) = &running {
        eprintln!("bdm: warning: {err}");
    }
    let mut open = false;
    if let BdServer::Port {
        port: Some(port), ..
    } = &host.server
        && host.server.is_local_port()
    {
        let firewall = vm::check_firewall(files, &config.vm.dolt_ports, *port);
        open = firewall.is_ok() || config.vm.dolt_ports.contains(port);
        if let Err(err) = firewall {
            eprintln!("bdm: warning: {err}");
        }
    }
    if open
        && matches!(running, Ok(Some(_)))
        && let Some(port) = host.vm_port()
        && let Err(err) = vm::check_root_login(port).await
    {
        eprintln!("bdm: warning: {err}");
    }
}

/// Makes the Dolt user of the VM for the project of the directory, and
/// writes the `bd` configuration of the project in the VM. The project must
/// be a git project with a workspace in the `bd` server mode, its port file
/// and `metadata.json` must give the same port, the firewall of the VM must
/// let its port through, and the server must run and refuse `root` without
/// a password ([`VmBd::install`]).
async fn dolt(options: &LoadOptions, config: &Config, files: &VmFiles) -> anyhow::Result<()> {
    let dir = std::fs::canonicalize(&options.dir)
        .with_context(|| format!("cannot open the directory {}", options.dir.display()))?;
    let toplevel = match worktree::toplevel(&dir).await {
        Ok(toplevel) => toplevel,
        Err(CoreError::NotGitRepository { .. }) => anyhow::bail!(
            "{} is not in a git repository. Run `bdm vm dolt` in a git project",
            dir.display()
        ),
        Err(err) => return Err(err.into()),
    };
    let (workspace, host) = host_dolt(options, config).await.ok_or_else(|| {
        anyhow::anyhow!(
            "the project {} has no beads workspace in the bd server mode \
             (\"dolt_mode\": \"server\" in .beads/metadata.json). README.md gives the steps \
             to move a project to the server mode",
            toplevel.display()
        )
    })?;
    host.check_port()?;
    let project = VmProject::of(&toplevel).await?;
    let bd = VmBd::new(files.name(), &project, &host)?;
    vm::check_firewall(files, &config.vm.dolt_ports, bd.port())?;
    host.check_running().await?;
    bd.install(files).await?;
    println!(
        "The Dolt user {} of the VM {} can use the database {} of the Dolt server \
         127.0.0.1:{} ({}).",
        bd.user(),
        files.name(),
        bd.database(),
        bd.port(),
        workspace.display()
    );
    println!(
        "bd in the VM reads {} (BEADS_DIR) and the password in {} ({}).",
        project.beads_dir(),
        project.dolt_credentials(),
        vm::BEADS_CREDENTIALS_FILE_ENV
    );
    Ok(())
}

async fn init(
    options: &LoadOptions,
    config: &Config,
    files: &VmFiles,
    limactl: &Limactl,
) -> anyhow::Result<()> {
    let name = files.name();
    if limactl.find(name).await?.is_some() {
        return Err(VmError::Exists(name.to_owned()).into());
    }
    let bd = BdCli::new(BdCliConfig {
        working_dir: None,
        ..bd_config(config, &options.dir)
    });
    let host = bd
        .version()
        .await
        .context("cannot read the version of bd on the host")?;
    let release = BdRelease::linux_arm64(&host.version)?;
    let extra = match &config.vm.provision {
        Some(path) => {
            let path = expand_home(path, home_dir().as_deref())?;
            let text = std::fs::read_to_string(&path)
                .with_context(|| format!("cannot read vm.provision {}", path.display()))?;
            Some(text)
        }
        None => None,
    };
    files.make_dir()?;
    let key = vm::ensure_key(OsStr::new(SSH_KEYGEN), files).await?;
    let spec = VmSpec::new(&config.vm, &key, &release, extra.as_deref());
    let script = vm::provision_script(&spec);
    write(&files.provision_script(), &script)?;
    write(&files.lima_yaml(), &vm::lima_yaml(&spec, &script))?;
    println!(
        "Make the VM {name} with {} (bd {} for linux-arm64).",
        files.lima_yaml().display(),
        release.version
    );
    limactl.create(name, &files.lima_yaml()).await?;
    start(files, limactl).await
}

fn write(path: &Path, text: &str) -> anyhow::Result<()> {
    std::fs::write(path, text).with_context(|| format!("cannot write {}", path.display()))
}

/// Starts the VM and writes the ssh config.
async fn start(files: &VmFiles, limactl: &Limactl) -> anyhow::Result<()> {
    let name = files.name();
    limactl.start(name).await?;
    let instance = limactl.require(name).await?;
    for problem in instance.problems() {
        eprintln!("bdm: warning: {problem}");
    }
    let path = vm::write_ssh_config(files, &instance)?;
    println!(
        "The VM {name} runs. The ssh config of the user {} is {}.",
        vm::AGENT_USER,
        path.display()
    );
    Ok(())
}

/// Needs a running instance, and writes its ssh config again.
async fn running(files: &VmFiles, limactl: &Limactl) -> anyhow::Result<()> {
    let name = files.name();
    let instance = limactl.require(name).await?;
    if !instance.is_running() {
        return Err(VmError::NotRunning {
            name: name.to_owned(),
            status: instance.status,
        }
        .into());
    }
    vm::write_ssh_config(files, &instance)?;
    Ok(())
}

/// Makes the clone of the git project of the directory in the VM and the
/// git remote `bdm-vm`, and pushes the base branch: `agent.base_branch` of
/// the global file and of `.bdm.toml` in the git top level, else the branch
/// of the main worktree. `sync` also fetches the bead branches.
async fn project(
    options: &LoadOptions,
    paths: &Paths,
    files: &VmFiles,
    step: ProjectStep,
) -> anyhow::Result<()> {
    let dir = std::fs::canonicalize(&options.dir)
        .with_context(|| format!("cannot open the directory {}", options.dir.display()))?;
    let toplevel = match worktree::toplevel(&dir).await {
        Ok(toplevel) => toplevel,
        Err(CoreError::NotGitRepository { .. }) => {
            let text = format!(
                "{} is not in a git repository, so the VM has no clone of a project. \
                 Run `bdm vm sync` in a git project",
                dir.display()
            );
            if step == ProjectStep::Sync {
                anyhow::bail!(text);
            }
            println!("{text}.");
            return Ok(());
        }
        Err(err) => return Err(err.into()),
    };
    let again = "the clone of the project in the VM is not complete. \
                 Correct the problem, then run `bdm vm sync` in the project";
    let (config, warnings) = Config::load(paths, Some(&toplevel), &options.overrides())?;
    for warning in warnings.iter().filter(|w| w.path != paths.config_file()) {
        eprintln!("bdm: warning: {warning}");
    }
    let base = worktree::base_branch(&toplevel, config.agent.base_branch.as_deref()).await?;
    let project = VmProject::of(&toplevel).await?;
    let remote = VmRemote::ssh(files, &project)?;
    remote.ensure(&toplevel).await.context(again)?;
    println!(
        "The clone of {} in the VM {} is {}. The git remote is {}.",
        toplevel.display(),
        files.name(),
        project.repo(),
        vm::REMOTE
    );
    remote.push_base(&toplevel, &base).await.context(again)?;
    println!("Pushed the base branch {base} to the VM.");
    if step == ProjectStep::Sync {
        let refs = remote.fetch_beads(&toplevel).await?;
        println!(
            "Fetched the bead branches: {} in refs/remotes/{}/{}.",
            refs.len(),
            vm::REMOTE,
            worktree::BRANCH_PREFIX
        );
        for bead in refs {
            let short = bead.commit.get(..12).unwrap_or(&bead.commit);
            println!("  {}/{}  {short}", vm::REMOTE, printable(&bead.branch));
        }
    }
    Ok(())
}

/// The text with each control character as `?`. An agent in the VM
/// selects the names of the bead branches.
fn printable(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { '?' } else { c })
        .collect()
}

async fn login(files: &VmFiles, limactl: &Limactl) -> anyhow::Result<()> {
    let name = files.name();
    running(files, limactl).await?;
    let status = tokio::process::Command::new(SSH)
        .args(vm::login_args(files))
        .status()
        .await
        .with_context(|| format!("cannot run {SSH}"))?;
    anyhow::ensure!(
        status.success(),
        "the login in the VM {name} failed: ssh {status}"
    );
    Ok(())
}

/// The text of `bdm vm status`.
fn status_text(files: &VmFiles, state: &VmState) -> String {
    let file = |path: &Path| {
        let missing = if path.exists() { "" } else { " (not found)" };
        format!("{}{missing}", path.display())
    };
    let mut out = format!(
        "vm           {}\nstate        {}\nlima config  {}\nssh config   {}\n",
        files.name(),
        state.line(),
        file(&files.lima_yaml()),
        file(&files.ssh_config()),
    );
    if let VmState::Exists(instance) = state {
        for problem in instance.problems() {
            out.push_str(&format!("warning: {problem}\n"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_shows_the_state_and_the_files() {
        let files = VmFiles::new(&Paths::new("/nonexistent/c", "/nonexistent/d"), "bdm");
        assert_eq!(
            status_text(&files, &VmState::NotCreated),
            "vm           bdm\n\
             state        not created. Run bdm vm init\n\
             lima config  /nonexistent/d/vm/bdm/lima.yaml (not found)\n\
             ssh config   /nonexistent/d/vm/bdm/ssh_config (not found)\n"
        );
        let instance = serde_json::from_str(
            r#"{"name":"bdm","status":"Running","sshLocalPort":60022,"config":{"mounts":[{}]}}"#,
        )
        .unwrap();
        let text = status_text(&files, &VmState::Exists(instance));
        assert!(
            text.contains("state        Running · ssh 127.0.0.1:60022\n"),
            "{text}"
        );
        assert!(
            text.contains("warning: the VM bdm has 1 mount(s)"),
            "{text}"
        );
    }
}

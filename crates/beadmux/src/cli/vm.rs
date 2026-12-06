//! `bdm vm`: the Lima VM of the bead agents (ARCHITECTURE 8.15).
//!
//! `init` writes the Lima config and the provision script to
//! `<data>/vm/<name>/`, makes the ssh key of the user `agent`, and runs
//! `limactl create` and `limactl start`. `start`, `stop` and `status` work
//! on the instance of `vm.name`. `login` runs `claude setup-token` in the VM
//! as `agent`. After each start, `bdm` writes the ssh config of `agent`.
//!
//! The commands read only the global configuration file: only that file
//! can set `[vm]`. They run `limactl`, `ssh-keygen` and `ssh` from the
//! `PATH`, with argv elements.

use std::ffi::OsStr;
use std::path::Path;
use std::process::ExitCode;

use anyhow::Context as _;
use beadmux_beads::{BdCli, BdCliConfig, BeadsClient as _};
use beadmux_core::agent::sandbox::{expand_home, home_dir};
use beadmux_core::vm::{self, BdRelease, Limactl, VmError, VmFiles, VmSpec, VmState};
use beadmux_core::{Config, Paths};
use clap::Subcommand;

use crate::context::{LoadOptions, bd_config};

/// The program that makes the ssh key.
const SSH_KEYGEN: &str = "ssh-keygen";
/// The program of `bdm vm login`.
const SSH: &str = "ssh";

/// A command of `bdm vm`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Subcommand)]
pub enum VmCommand {
    /// Make and start the VM: write the Lima config and the provision
    /// script, make the ssh key of the user agent, run `limactl create` and
    /// `limactl start`, and write the ssh config.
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
        VmCommand::Init => init(options, &config, &files, &limactl).await?,
        VmCommand::Start => {
            limactl.require(name).await?;
            start(&files, &limactl).await?;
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
    }
    Ok(ExitCode::SUCCESS)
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
    start(files, limactl).await?;
    println!("Log in to Claude Code in the VM with `bdm vm login`.");
    Ok(())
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

async fn login(files: &VmFiles, limactl: &Limactl) -> anyhow::Result<()> {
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

//! Tests of `bdm vm` and of the VM lines of `bdm doctor` with a fake
//! `limactl`, a fake `ssh-keygen`, a fake `ssh` and a fake `bd`. The tests
//! never run the real `limactl` and never start a VM. They need no tmux.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const BDM: &str = env!("CARGO_BIN_EXE_bdm");

/// Writes each call to `calls.log`, one line for each call, with each
/// argument in `[]`. The file `state` keeps the status of the instance.
const FAKE_LIMACTL: &str = r#"#!/bin/sh
d="$(dirname "$0")"
{ printf 'limactl'; for a in "$@"; do printf ' [%s]' "$a"; done; echo; } >> "$d/calls.log"
case "$1" in
  --version) echo 'limactl version 9.9.9' ;;
  list)
    if [ -f "$d/state" ]; then
      printf '{"name":"test-vm","status":"%s","sshAddress":"127.0.0.1","sshLocalPort":60022,"config":{"mounts":[],"ssh":{"forwardAgent":false}}}\n' "$(cat "$d/state")"
    fi
    ;;
  create) echo Stopped > "$d/state" ;;
  start) echo Running > "$d/state" ;;
  stop) echo Stopped > "$d/state" ;;
  *) echo "fake limactl: unknown command $1" >&2; exit 1 ;;
esac
"#;

/// Writes the key files of `-f`.
const FAKE_SSH_KEYGEN: &str = r#"#!/bin/sh
d="$(dirname "$0")"
{ printf 'ssh-keygen'; for a in "$@"; do printf ' [%s]' "$a"; done; echo; } >> "$d/calls.log"
while [ $# -gt 0 ]; do if [ "$1" = -f ]; then f="$2"; fi; shift; done
echo private > "$f"
echo 'ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIFAKE bdm-vm-test-vm' > "$f.pub"
"#;

const FAKE_SSH: &str = r#"#!/bin/sh
d="$(dirname "$0")"
{ printf 'ssh'; for a in "$@"; do printf ' [%s]' "$a"; done; echo; } >> "$d/calls.log"
"#;

const FAKE_BD: &str = r#"#!/bin/sh
case "$1" in
  version) echo '{"version": "1.3.4", "build": "fake"}' ;;
  *) echo "fake bd: unknown command $1" >&2; exit 1 ;;
esac
"#;

/// An extra provision script with quotes, spaces and `$`.
const EXTRA: &str = "#!/bin/sh\necho \"a b\" 'c' $HOME > /tmp/extra\n";

struct Fixture {
    _dir: tempfile::TempDir,
    base: PathBuf,
    /// The fake programs and their `calls.log`.
    bin: PathBuf,
}

impl Fixture {
    fn new(with_limactl: bool) -> Self {
        let dir = tempfile::tempdir().expect("temporary directory");
        let base = std::fs::canonicalize(dir.path()).expect("canonical path");
        let bin = base.join("bin");
        std::fs::create_dir_all(&bin).expect("bin dir");
        if with_limactl {
            write_script(&bin.join("limactl"), FAKE_LIMACTL);
        }
        write_script(&bin.join("ssh-keygen"), FAKE_SSH_KEYGEN);
        write_script(&bin.join("ssh"), FAKE_SSH);
        write_script(&bin.join("bd"), FAKE_BD);
        let extra = base.join("extra provision.sh");
        std::fs::write(&extra, EXTRA).expect("extra script");
        std::fs::create_dir_all(base.join("config")).expect("config dir");
        let config = format!(
            "[vm]\nname = \"test-vm\"\ncpus = 2\nmemory = \"4 GiB\"\nprovision = {:?}\n",
            extra.display().to_string()
        );
        std::fs::write(base.join("config/config.toml"), config).expect("config file");
        Self {
            _dir: dir,
            base,
            bin,
        }
    }

    fn bdm(&self, args: &[&str]) -> Output {
        Command::new(BDM)
            .arg("--bd")
            .arg(self.bin.join("bd"))
            .arg("-C")
            .arg(&self.base)
            .args(args)
            .env("BDM_CONFIG_DIR", self.base.join("config"))
            .env("BDM_DATA_DIR", self.data())
            .env("PATH", format!("{}:/usr/bin:/bin", self.bin.display()))
            .env_remove("BDM_SESSION")
            .env_remove("TMUX")
            .stdin(Stdio::null())
            .output()
            .expect("run bdm")
    }

    fn bdm_ok(&self, args: &[&str]) -> String {
        let output = self.bdm(args);
        assert!(
            output.status.success(),
            "bdm {args:?}: {}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).expect("utf-8 stdout")
    }

    fn bdm_err(&self, args: &[&str]) -> String {
        let output = self.bdm(args);
        assert!(!output.status.success(), "bdm {args:?} did not fail");
        String::from_utf8(output.stderr).expect("utf-8 stderr")
    }

    fn data(&self) -> PathBuf {
        self.base.join("data dir")
    }

    fn vm_file(&self, name: &str) -> PathBuf {
        self.data().join("vm/test-vm").join(name)
    }

    /// The calls of the fake programs, and an empty log after.
    fn take_calls(&self) -> Vec<String> {
        let path = self.bin.join("calls.log");
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        let _ = std::fs::remove_file(&path);
        let mut calls = Vec::new();
        // An argument of ssh has line breaks, so a call starts at a program name.
        for line in text.lines() {
            if ["limactl", "ssh-keygen", "ssh"]
                .iter()
                .any(|p| line == *p || line.starts_with(&format!("{p} [")))
            {
                calls.push(line.to_owned());
            } else if let Some(last) = calls.last_mut() {
                last.push('\n');
                last.push_str(line);
            }
        }
        calls
    }
}

fn write_script(path: &Path, body: &str) {
    std::fs::write(path, body).expect("write script");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
}

fn mode(path: &Path) -> u32 {
    std::fs::metadata(path)
        .expect("metadata")
        .permissions()
        .mode()
        & 0o777
}

#[test]
fn vm_commands_run_limactl_with_argv_elements() {
    let fx = Fixture::new(true);
    let status = fx.bdm_ok(&["vm", "status"]);
    assert!(
        status.contains("vm           test-vm\nstate        not created. Run bdm vm init\n"),
        "{status}"
    );
    let err = fx.bdm_err(&["vm", "stop"]);
    assert!(err.contains("the VM test-vm does not exist"), "{err}");
    fx.take_calls();

    let out = fx.bdm_ok(&["vm", "init"]);
    assert!(out.contains("bd 1.3.4 for linux-arm64"), "{out}");
    let yaml_path = fx.vm_file("lima.yaml");
    let key = fx.vm_file("id_ed25519");
    assert_eq!(
        fx.take_calls(),
        vec![
            "limactl [list] [--json]".to_owned(),
            format!(
                "ssh-keygen [-q] [-t] [ed25519] [-N] [] [-C] [bdm-vm-test-vm] [-f] [{}]",
                key.display()
            ),
            format!(
                "limactl [create] [--tty=false] [--name=test-vm] [{}]",
                yaml_path.display()
            ),
            "limactl [start] [--tty=false] [--timeout=30m] [test-vm]".to_owned(),
            "limactl [list] [--json]".to_owned(),
        ]
    );
    assert_eq!(mode(&fx.data().join("vm/test-vm")), 0o700);
    let yaml = std::fs::read_to_string(&yaml_path).expect("lima.yaml");
    for line in [
        "vmType: vz",
        "mounts: []",
        "  forwardAgent: false",
        "cpus: 2",
        "memory: \"4 GiB\"",
        "      agent_key='ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIFAKE bdm-vm-test-vm'",
        "      bd_version='1.3.4'",
        "      echo \"a b\" 'c' $HOME > /tmp/extra",
    ] {
        assert!(yaml.lines().any(|l| l == line), "{line}\n{yaml}");
    }
    let script = std::fs::read_to_string(fx.vm_file("provision.sh")).expect("provision.sh");
    assert!(script.starts_with("#!/bin/bash\n"));
    let ssh_config = fx.vm_file("ssh_config");
    let config = std::fs::read_to_string(&ssh_config).expect("ssh_config");
    assert!(config.contains("Host test-vm\n  HostName 127.0.0.1\n  Port 60022\n  User agent\n"));
    assert!(config.contains(&format!("  IdentityFile \"{}\"\n", key.display())));
    assert_eq!(mode(&ssh_config), 0o600);

    let err = fx.bdm_err(&["vm", "init"]);
    assert!(err.contains("the VM test-vm exists"), "{err}");
    let status = fx.bdm_ok(&["vm", "status"]);
    assert!(
        status.contains("state        Running · ssh 127.0.0.1:60022\n"),
        "{status}"
    );
    fx.take_calls();

    let out = fx.bdm_ok(&["vm", "stop"]);
    assert!(out.contains("The VM test-vm is stopped."), "{out}");
    let err = fx.bdm_err(&["vm", "login"]);
    assert!(
        err.contains("the VM test-vm is Stopped, not Running"),
        "{err}"
    );
    fx.bdm_ok(&["vm", "start"]);
    assert_eq!(
        fx.take_calls(),
        vec![
            "limactl [list] [--json]",
            "limactl [stop] [test-vm]",
            "limactl [list] [--json]",
            "limactl [list] [--json]",
            "limactl [start] [--tty=false] [--timeout=30m] [test-vm]",
            "limactl [list] [--json]",
        ]
    );

    fx.bdm_ok(&["vm", "login"]);
    let calls = fx.take_calls();
    assert_eq!(calls.len(), 2, "{calls:?}");
    let ssh = &calls[1];
    let prefix = format!(
        "ssh [-F] [{}] [-t] [--] [test-vm] [set -eu\numask 077\n",
        ssh_config.display()
    );
    assert!(ssh.starts_with(&prefix), "{ssh}");
    assert!(
        ssh.contains("/home/agent/.local/bin/claude setup-token\n"),
        "{ssh}"
    );
}

#[test]
fn doctor_shows_limactl_and_the_vm() {
    let fx = Fixture::new(false);
    let output = fx.bdm(&["doctor"]);
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        text.lines().any(|line| line.starts_with("limactl ")
            && line
                .ends_with("missing  install Lima 1.0 or later, for example `brew install lima`")),
        "{text}"
    );
    assert!(
        text.lines()
            .any(|line| line.starts_with("vm ")
                && line.ends_with("test-vm · limactl is not installed")),
        "{text}"
    );
    assert!(
        text.contains(
            "warning: limactl is not installed, so the VM of the agents (bdm vm) does not work"
        ),
        "{text}"
    );

    write_script(&fx.bin.join("limactl"), FAKE_LIMACTL);
    let text = String::from_utf8(fx.bdm(&["doctor"]).stdout).expect("utf-8");
    assert!(
        text.lines()
            .any(|line| line.starts_with("limactl ")
                && line.ends_with("ok       limactl version 9.9.9")),
        "{text}"
    );
    assert!(
        text.lines().any(|line| line.starts_with("vm ")
            && line.ends_with("test-vm · not created. Run bdm vm init")),
        "{text}"
    );
    assert!(!text.contains("limactl is not installed"), "{text}");
}

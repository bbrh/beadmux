//! Tests of `bdm vm` and of the VM lines of `bdm doctor` with a fake
//! `limactl`, a fake `ssh-keygen`, a fake `ssh`, a fake `bd` and a fake
//! `dolt`. The tests never run the real `limactl` and never start a VM or
//! a Dolt server. They need no tmux.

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

/// Logs the call like `FAKE_SSH`, then runs the remote command (the last
/// argument) on the host with `sh`, with `/home/agent/` as `<bin>/vm-home/`.
/// It runs `git-upload-pack` and `git-receive-pack` as `git upload-pack` and
/// `git receive-pack`.
const FAKE_SSH_RUN: &str = r#"#!/bin/sh
d="$(dirname "$0")"
{ printf 'ssh'; for a in "$@"; do printf ' [%s]' "$a"; done; echo; } >> "$d/calls.log"
for last; do :; done
cmd="$(printf '%s' "$last" | sed -e "s#/home/agent/#$d/vm-home/#g" -e 's/^git-upload-pack /git upload-pack /' -e 's/^git-receive-pack /git receive-pack /')"
exec sh -c "$cmd"
"#;

/// `bd where` finds `.beads` only in the working directory.
const FAKE_BD: &str = r#"#!/bin/sh
case "$1" in
  version) echo '{"version": "1.3.4", "build": "fake"}' ;;
  where)
    if [ -d .beads ]; then printf '{"path": "%s/.beads"}\n' "$(pwd -P)"; exit 0; fi
    echo 'fake bd: no beads workspace' >&2; exit 1 ;;
  *) echo "fake bd: unknown command $1" >&2; exit 1 ;;
esac
"#;

/// Logs the call like `FAKE_SSH`, and `DOLT_CLI_USER` and
/// `DOLT_CLI_PASSWORD` in `dolt-env.log`. Like `dolt` 2.7.9, it fails with
/// a password and no user (no `--user` and no `DOLT_CLI_USER`), and with a
/// user and no password. The login as `root` (`--user root`) fails with an
/// access error, but works when `dolt-open-root` exists. `sql -r csv` keeps
/// its input in `dolt-check.sql` and prints `dolt-check.out`, else the
/// version 2.7.9. Another `sql` keeps its input in `dolt-input.sql`.
const FAKE_DOLT: &str = r#"#!/bin/sh
d="$(dirname "$0")"
{ printf 'dolt'; for a in "$@"; do printf ' [%s]' "$a"; done; echo; } >> "$d/calls.log"
printf 'user=%s password=%s\n' "${DOLT_CLI_USER-}" "${DOLT_CLI_PASSWORD-}" >> "$d/dolt-env.log"
user=
for a in "$@"; do case "$a" in --user|-u) user=yes ;; esac; done
if [ -n "${DOLT_CLI_USER+x}" ]; then user=yes; fi
if [ -n "${DOLT_CLI_PASSWORD+x}" ] && [ -z "$user" ]; then
  echo 'Failed to parse credentials: When a password is provided, a user must also be provided. Use the --user flag to provide a username' >&2
  exit 1
fi
if [ -n "$user" ] && [ -z "${DOLT_CLI_PASSWORD+x}" ]; then
  echo 'Enter password: Failed to parse credentials: inappropriate ioctl for device' >&2
  exit 1
fi
case " $* " in
  *" --user root "*)
    if [ -f "$d/dolt-open-root" ]; then echo 1; exit 0; fi
    echo "Error 1045 (28000): Access denied for user 'root'@'localhost' (using password: NO)" >&2
    exit 1 ;;
  *" -r csv "*)
    cat > "$d/dolt-check.sql"
    echo bdm_check
    if [ -f "$d/dolt-check.out" ]; then cat "$d/dolt-check.out"; else echo 'version 2.7.9'; fi ;;
  *) cat > "$d/dolt-input.sql" ;;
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
        write_script(&bin.join("dolt"), FAKE_DOLT);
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
        self.bdm_in(&self.base, args)
    }

    fn bdm_in(&self, dir: &Path, args: &[&str]) -> Output {
        self.bdm_env(dir, args, &[])
    }

    /// `bdm <args>` in `dir` with the variables `env`. The variables of
    /// the `dolt` CLI of the caller do not reach `bdm`.
    fn bdm_env(&self, dir: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
        Command::new(BDM)
            .arg("--bd")
            .arg(self.bin.join("bd"))
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("BDM_CONFIG_DIR", self.base.join("config"))
            .env("BDM_DATA_DIR", self.data())
            .env("PATH", format!("{}:/usr/bin:/bin", self.bin.display()))
            .env_remove("BDM_SESSION")
            .env_remove("TMUX")
            .env_remove("DOLT_CLI_USER")
            .env_remove("DOLT_CLI_PASSWORD")
            .envs(env.iter().copied())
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
            if ["limactl", "ssh-keygen", "ssh", "dolt"]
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

/// Runs git in `dir` and returns its standard output. The test fails when
/// git fails.
fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.email=test@example.com",
            "-c",
            "user.name=test",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .expect("utf-8")
        .trim()
        .to_owned()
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

#[test]
fn init_and_sync_keep_a_clone_of_the_project_in_the_vm() {
    let fx = Fixture::new(true);
    write_script(&fx.bin.join("ssh"), FAKE_SSH_RUN);
    let project = fx.base.join("my project");
    std::fs::create_dir(&project).expect("project dir");
    git(&project, &["init", "-q", "-b", "main"]);
    std::fs::write(project.join("README.md"), "one\n").expect("write");
    git(&project, &["add", "README.md"]);
    git(&project, &["commit", "-q", "-m", "one"]);

    let out = String::from_utf8(fx.bdm_in(&project, &["vm", "init"]).stdout).expect("utf-8");
    let url = git(&project, &["config", "remote.bdm-vm.url"]);
    let repo = url
        .strip_prefix("ssh://test-vm")
        .expect("the URL has the host alias of the VM");
    let key = repo
        .strip_prefix("/home/agent/projects/")
        .and_then(|rest| rest.strip_suffix("/repo.git"))
        .expect("the repository is in the project directory");
    assert!(key.starts_with("my-project-"), "{key}");
    assert!(
        out.contains(&format!(
            "The clone of {} in the VM test-vm is {repo}. The git remote is bdm-vm.\n\
             Pushed the base branch main to the VM.\n",
            project.display()
        )),
        "{out}"
    );
    assert_eq!(
        git(&project, &["config", "remote.bdm-vm.fetch"]),
        "+refs/heads/bead/*:refs/remotes/bdm-vm/bead/*"
    );
    let ssh_config = fx.vm_file("ssh_config");
    let calls: Vec<String> = fx
        .take_calls()
        .into_iter()
        .filter(|call| call.starts_with("ssh "))
        .collect();
    assert_eq!(calls.len(), 2, "{calls:?}");
    // The setup of the repository runs through the ssh config of bdm.
    assert!(
        calls[0].starts_with(&format!(
            "ssh [-F] [{}] [--] [test-vm] [set -eu\numask 077\nmkdir -p '/home/agent/projects/{key}'\n",
            ssh_config.display()
        )),
        "{}",
        calls[0]
    );
    // git runs GIT_SSH_COMMAND: the path with a space stays one argument.
    assert!(
        calls[1].starts_with(&format!("ssh [-F] [{}] ", ssh_config.display())),
        "{}",
        calls[1]
    );
    assert!(
        calls[1].ends_with(&format!("[test-vm] [git-receive-pack '{repo}']")),
        "{}",
        calls[1]
    );
    let vm_repo = fx.bin.join("vm-home/projects").join(key).join("repo.git");
    let head = git(&project, &["rev-parse", "main"]);
    assert_eq!(git(&vm_repo, &["rev-parse", "refs/heads/main"]), head);

    // An agent commits on its bead branch in the VM.
    let tree = git(&vm_repo, &["rev-parse", "main^{tree}"]);
    let work = git(
        &vm_repo,
        &["commit-tree", "-p", "main", "-m", "work", &tree],
    );
    git(&vm_repo, &["update-ref", "refs/heads/bead/bdd-7", &work]);
    let out = fx.bdm_in(&project, &["vm", "sync"]);
    let text = String::from_utf8(out.stdout).expect("utf-8");
    assert!(
        out.status.success(),
        "{text}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        text.contains(&format!(
            "Fetched the bead branches: 1 in refs/remotes/bdm-vm/bead/.\n  bdm-vm/bead/bdd-7  {}\n",
            &work[..12]
        )),
        "{text}"
    );
    assert_eq!(
        git(&project, &["rev-parse", "refs/remotes/bdm-vm/bead/bdd-7"]),
        work
    );
    assert!(
        fx.take_calls()
            .iter()
            .any(|call| call.ends_with(&format!("[test-vm] [git-upload-pack '{repo}']"))),
        "the fetch runs through the ssh config of bdm"
    );

    // Outside a git repository, init makes no clone, and sync fails.
    let err = fx.bdm_err(&["vm", "sync"]);
    assert!(err.contains("not in a git repository"), "{err}");
}

impl Fixture {
    /// Adds `dolt_ports` to `[vm]` of the global configuration file.
    fn set_dolt_ports(&self, ports: &[u16]) {
        let path = self.base.join("config/config.toml");
        let mut text = std::fs::read_to_string(&path).expect("config file");
        let list: Vec<String> = ports.iter().map(u16::to_string).collect();
        text.push_str(&format!("dolt_ports = [{}]\n", list.join(", ")));
        std::fs::write(path, text).expect("config file");
    }

    /// A git project with a beads workspace in the server mode on
    /// `127.0.0.1:<port>`.
    fn server_project(&self, port: u16) -> PathBuf {
        let project = self.base.join("server project");
        std::fs::create_dir_all(project.join(".beads")).expect("project dir");
        git(&project, &["init", "-q", "-b", "main"]);
        std::fs::write(project.join("README.md"), "one\n").expect("write");
        git(&project, &["add", "README.md"]);
        git(&project, &["commit", "-q", "-m", "one"]);
        let metadata = format!(
            r#"{{"backend": "dolt", "dolt_mode": "server", "dolt_server_port": {port},
                "dolt_database": "srv", "project_id": "0a1b2c3d-0000-4000-8000-000000000001"}}"#
        );
        std::fs::write(project.join(".beads/metadata.json"), metadata).expect("metadata");
        project
    }

    /// The text of `bdm <args>` in `dir`: the exit status, the standard
    /// output and the error output.
    fn bdm_text(&self, dir: &Path, args: &[&str]) -> (bool, String, String) {
        self.bdm_text_env(dir, args, &[])
    }

    /// [`Self::bdm_text`] with the variables `env`.
    fn bdm_text_env(
        &self,
        dir: &Path,
        args: &[&str],
        env: &[(&str, &str)],
    ) -> (bool, String, String) {
        let output = self.bdm_env(dir, args, env);
        (
            output.status.success(),
            String::from_utf8(output.stdout).expect("utf-8 stdout"),
            String::from_utf8(output.stderr).expect("utf-8 stderr"),
        )
    }
}

#[test]
fn doctor_shows_an_error_when_the_dolt_server_does_not_run() {
    let fx = Fixture::new(true);
    // Port 1 has no Dolt server. In a sandbox the connection fails with
    // another error, with the same result.
    let project = fx.server_project(1);
    let (ok, text, _) = fx.bdm_text(&project, &["doctor"]);
    assert!(!ok, "{text}");
    let line = text
        .lines()
        .find(|line| line.starts_with("dolt server "))
        .unwrap_or_else(|| panic!("no dolt server line\n{text}"));
    assert!(
        line.contains("error    the Dolt server of the project does not run at 127.0.0.1:1 ("),
        "{line}"
    );
    assert!(
        line.ends_with("Start it with `bd dolt start` in the project"),
        "{line}"
    );

    // The embedded mode gives no line.
    std::fs::write(
        project.join(".beads/metadata.json"),
        r#"{"backend": "dolt", "dolt_mode": "embedded"}"#,
    )
    .expect("metadata");
    let (_, text, _) = fx.bdm_text(&project, &["doctor"]);
    assert!(!text.contains("dolt server"), "{text}");
}

#[test]
fn dolt_refuses_a_closed_port_and_a_server_that_does_not_run() {
    let fx = Fixture::new(true);
    write_script(&fx.bin.join("ssh"), FAKE_SSH_RUN);
    // No Dolt server listens on this port.
    let project = fx.server_project(39307);
    let (ok, _, err) = fx.bdm_text(&project, &["vm", "dolt"]);
    assert!(!ok);
    assert!(err.contains("the VM test-vm does not exist"), "{err}");

    let (ok, out, err) = fx.bdm_text(&project, &["vm", "init"]);
    assert!(ok, "{out}{err}");
    // The start checks the Dolt server and the firewall.
    assert!(
        err.contains(
            "bdm: warning: the Dolt server of the project does not run at 127.0.0.1:39307 ("
        ),
        "{err}"
    );
    assert!(
        err.contains(
            "bdm: warning: the firewall of the VM test-vm does not let the port 39307 of the host \
             through: add 39307 to vm.dolt_ports"
        ),
        "{err}"
    );
    let (ok, _, err) = fx.bdm_text(&project, &["vm", "dolt"]);
    assert!(!ok);
    assert!(err.contains("add 39307 to vm.dolt_ports"), "{err}");

    // The configuration has the port, but the VM is older.
    fx.set_dolt_ports(&[39307]);
    let (ok, _, err) = fx.bdm_text(&project, &["vm", "dolt"]);
    assert!(!ok);
    assert!(
        err.contains("vm.dolt_ports has the port, but the VM is older"),
        "{err}"
    );

    // A new VM has the port in its firewall. The server does not run.
    std::fs::remove_file(fx.bin.join("state")).expect("delete the fake VM");
    let (ok, out, err) = fx.bdm_text(&project, &["vm", "init"]);
    assert!(ok, "{out}{err}");
    let script = std::fs::read_to_string(fx.vm_file("provision.sh")).expect("provision.sh");
    assert!(
        script
            .lines()
            .any(|line| line.trim() == "ip daddr @host tcp dport { 39307 } accept"),
        "{script}"
    );
    assert!(!err.contains("firewall"), "{err}");
    fx.take_calls();
    let (ok, _, err) = fx.bdm_text(&project, &["vm", "dolt"]);
    assert!(!ok);
    assert!(
        err.contains("Start it with `bd dolt start` in the project"),
        "{err}"
    );
    let calls = fx.take_calls();
    assert!(
        calls
            .iter()
            .all(|call| !call.starts_with("dolt") && !call.starts_with("ssh")),
        "{calls:?}"
    );

    // The port file of bd and metadata.json give different ports.
    std::fs::write(project.join(".beads/dolt-server.port"), "39308\n").expect("port file");
    let (ok, _, err) = fx.bdm_text(&project, &["vm", "dolt"]);
    assert!(!ok);
    assert!(
        err.contains(
            "the port file .beads/dolt-server.port gives the port 39308, and dolt_server_port of \
             .beads/metadata.json gives the port 39307"
        ),
        "{err}"
    );
    let (ok, out, err) = fx.bdm_text(&project, &["vm", "start"]);
    assert!(ok, "{out}{err}");
    assert!(
        err.contains("bdm: warning: the port file .beads/dolt-server.port gives the port 39308"),
        "{err}"
    );
    std::fs::remove_file(project.join(".beads/dolt-server.port")).expect("port file");

    // A socket workspace cannot serve the VM.
    std::fs::write(
        project.join(".beads/metadata.json"),
        r#"{"dolt_mode": "server", "dolt_server_socket": "/tmp/dolt.sock", "dolt_database": "srv"}"#,
    )
    .expect("metadata");
    let (ok, _, err) = fx.bdm_text(&project, &["vm", "dolt"]);
    assert!(!ok);
    assert!(
        err.contains("the VM can connect only to a TCP port"),
        "{err}"
    );

    // The embedded mode.
    std::fs::write(
        project.join(".beads/metadata.json"),
        r#"{"dolt_mode": "embedded"}"#,
    )
    .expect("metadata");
    let (ok, _, err) = fx.bdm_text(&project, &["vm", "dolt"]);
    assert!(!ok);
    assert!(
        err.contains("no beads workspace in the bd server mode"),
        "{err}"
    );
}

/// Needs a local TCP listener in place of the Dolt server, so it does not
/// run in a sandbox that blocks local ports. The fake `dolt` answers the
/// checks of the server.
#[test]
fn dolt_makes_the_user_and_writes_the_bd_configuration_in_the_vm() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a local listener");
    let port = listener.local_addr().expect("address").port();
    let fx = Fixture::new(true);
    write_script(&fx.bin.join("ssh"), FAKE_SSH_RUN);
    fx.set_dolt_ports(&[port]);
    let project = fx.server_project(port);
    let (ok, out, err) = fx.bdm_text(&project, &["vm", "init"]);
    assert!(ok, "{out}{err}");
    assert!(!err.contains("Dolt"), "{err}");
    fx.take_calls();

    // `vm init` checked the login as root once.
    assert_eq!(
        std::fs::read_to_string(fx.bin.join("dolt-env.log")).expect("dolt env"),
        "user=root password=\n"
    );
    std::fs::remove_file(fx.bin.join("dolt-env.log")).expect("dolt env");
    let admin = [("DOLT_CLI_PASSWORD", "admin-secret-1")];
    let (ok, out, err) = fx.bdm_text_env(&project, &["vm", "dolt"], &admin);
    assert!(ok, "{out}{err}");
    let calls = fx.take_calls();
    assert_eq!(calls.len(), 5, "{calls:?}");
    assert_eq!(calls[0], "limactl [list] [--json]");
    let server = format!("dolt [--host] [127.0.0.1] [--port] [{port}] [--no-tls]");
    assert_eq!(
        calls[1],
        format!("{server} [--user] [root] [sql] [-q] [SELECT 1]")
    );
    assert_eq!(calls[2], format!("{server} [sql] [-r] [csv]"));
    assert_eq!(calls[3], format!("{server} [sql]"));
    let ssh_config = fx.vm_file("ssh_config");
    assert!(
        calls[4].starts_with(&format!(
            "ssh [-F] [{}] [--] [test-vm] [set -eu\numask 077\nIFS= read -r password\n",
            ssh_config.display()
        )),
        "{}",
        calls[4]
    );
    // The check of root has an empty password. The other calls get the
    // password of the administrator from the environment of bdm, and the
    // user root, because DOLT_CLI_USER is not set.
    assert_eq!(
        std::fs::read_to_string(fx.bin.join("dolt-env.log")).expect("dolt env"),
        "user=root password=\nuser=root password=admin-secret-1\nuser=root password=admin-secret-1\n"
    );
    let check = std::fs::read_to_string(fx.bin.join("dolt-check.sql")).expect("dolt check");
    assert!(check.contains("FROM mysql.user"), "{check}");
    assert!(check.contains("LIKE 'srv'"), "{check}");

    let sql = std::fs::read_to_string(fx.bin.join("dolt-input.sql")).expect("dolt input");
    let user = sql
        .lines()
        .next()
        .and_then(|line| line.strip_prefix("DROP USER IF EXISTS '"))
        .and_then(|rest| rest.strip_suffix("'@'%';"))
        .unwrap_or_else(|| panic!("{sql}"));
    assert!(user.starts_with("bdm_vm_"), "{user}");
    let password = sql
        .lines()
        .nth(1)
        .and_then(|line| line.strip_prefix(&format!("CREATE USER '{user}'@'%' IDENTIFIED BY '")))
        .and_then(|rest| rest.strip_suffix("';"))
        .unwrap_or_else(|| panic!("{sql}"));
    assert_eq!(password.len(), 64);
    assert_eq!(
        sql.lines().nth(2),
        Some(
            format!("GRANT SELECT, INSERT, UPDATE, DELETE, EXECUTE ON `srv`.* TO '{user}'@'%';")
                .as_str()
        )
    );
    // The passwords are in no argument.
    assert!(
        calls
            .iter()
            .all(|call| !call.contains(password) && !call.contains("admin-secret-1")),
        "{calls:?}"
    );

    let key = git(&project, &["config", "remote.bdm-vm.url"])
        .strip_prefix("ssh://test-vm/home/agent/projects/")
        .and_then(|rest| rest.strip_suffix("/repo.git"))
        .expect("the project key")
        .to_owned();
    let beads = fx.bin.join("vm-home/projects").join(&key).join(".beads");
    assert_eq!(mode(&beads), 0o700);
    let read = |name: &str| {
        let path = beads.join(name);
        assert_eq!(mode(&path), 0o600, "{name}");
        std::fs::read_to_string(path).expect("a file of the bd configuration")
    };
    assert_eq!(
        read("dolt-credentials"),
        format!("[host.lima.internal:{port}]\npassword = {password}\n")
    );
    assert_eq!(read("dolt-server.port"), format!("{port}\n"));
    let meta: serde_json::Value = serde_json::from_str(&read("metadata.json")).expect("json");
    assert_eq!(meta["dolt_mode"], "server");
    assert_eq!(meta["dolt_server_host"], "host.lima.internal");
    assert_eq!(meta["dolt_server_user"], user);
    assert_eq!(meta["dolt_database"], "srv");
    assert_eq!(meta["project_id"], "0a1b2c3d-0000-4000-8000-000000000001");
    assert!(
        out.contains(&format!(
            "bd in the VM reads /home/agent/projects/{key}/.beads (BEADS_DIR) and the password in \
             /home/agent/projects/{key}/.beads/dolt-credentials (BEADS_CREDENTIALS_FILE).\n"
        )),
        "{out}"
    );
    // The host keeps no password.
    for dir in [fx.data(), fx.base.join("config")] {
        for entry in walk(&dir) {
            let text = std::fs::read(&entry).unwrap_or_default();
            let text = String::from_utf8_lossy(&text);
            assert!(
                !text.contains(password) && !text.contains("admin-secret-1"),
                "{}",
                entry.display()
            );
        }
    }

    // bdm keeps a DOLT_CLI_USER of its environment, and uses root for an
    // empty one.
    for (user, logged) in [("dba", "dba"), ("", "root")] {
        std::fs::remove_file(fx.bin.join("dolt-env.log")).expect("dolt env");
        let env = [admin[0], ("DOLT_CLI_USER", user)];
        let (ok, out, err) = fx.bdm_text_env(&project, &["vm", "dolt"], &env);
        assert!(ok, "{out}{err}");
        assert_eq!(
            std::fs::read_to_string(fx.bin.join("dolt-env.log")).expect("dolt env"),
            format!(
                "user=root password=\nuser={logged} password=admin-secret-1\n\
                 user={logged} password=admin-secret-1\n"
            )
        );
    }

    // Without the password of the administrator, bdm stops before the
    // user.
    let (ok, _, err) = fx.bdm_text(&project, &["vm", "dolt"]);
    assert!(!ok);
    assert!(
        err.contains("DOLT_CLI_PASSWORD is not set or empty"),
        "{err}"
    );

    // An old Dolt, an account without a password, and a name that matches
    // another database: bdm makes no user.
    for (out, text) in [
        ("version 2.7.8\n", "runs Dolt \"2.7.8\""),
        ("", "runs Dolt \"\""),
        (
            "version 2.7.9\naccount root@localhost\naccount @localhost\n",
            "accounts without a password: root@localhost, @localhost",
        ),
        (
            "version 2.8.0\ndatabase sXv\n",
            "also matches these databases of the server: sXv",
        ),
    ] {
        std::fs::write(fx.bin.join("dolt-check.out"), out).expect("check output");
        fx.take_calls();
        let (ok, _, err) = fx.bdm_text_env(&project, &["vm", "dolt"], &admin);
        assert!(!ok);
        assert!(err.contains(text), "{err}");
        let calls = fx.take_calls();
        assert!(
            !calls
                .iter()
                .any(|call| call.ends_with("[sql]") || call.starts_with("ssh")),
            "{calls:?}"
        );
    }
    std::fs::remove_file(fx.bin.join("dolt-check.out")).expect("check output");

    // A server that accepts root without a password: bdm refuses it, the
    // start warns, and doctor shows an error.
    std::fs::write(fx.bin.join("dolt-open-root"), "").expect("open root");
    fx.take_calls();
    let (ok, _, err) = fx.bdm_text_env(&project, &["vm", "dolt"], &admin);
    assert!(!ok);
    assert!(
        err.contains(&format!(
            "the Dolt server at 127.0.0.1:{port} accepts a login as root without a password"
        )),
        "{err}"
    );
    let calls = fx.take_calls();
    assert_eq!(calls.len(), 2, "{calls:?}");
    let (ok, out, err) = fx.bdm_text(&project, &["vm", "start"]);
    assert!(ok, "{out}{err}");
    assert!(
        err.contains("bdm: warning: the Dolt server at 127.0.0.1:")
            && err.contains("accepts a login as root without a password"),
        "{err}"
    );
    let (ok, text, _) = fx.bdm_text(&project, &["doctor"]);
    assert!(!ok, "{text}");
    let line = text
        .lines()
        .find(|line| line.starts_with("dolt server "))
        .unwrap_or_else(|| panic!("no dolt server line\n{text}"));
    assert!(
        line.contains("error    the Dolt server at 127.0.0.1:")
            && line.contains("accepts a login as root without a password"),
        "{line}"
    );
    std::fs::remove_file(fx.bin.join("dolt-open-root")).expect("open root");
    let (_, text, _) = fx.bdm_text(&project, &["doctor"]);
    assert!(
        text.contains(&format!(
            "runs at 127.0.0.1:{port}, refuses root without a password"
        )),
        "{text}"
    );
    drop(listener);
}

/// The files below `dir`.
fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            out.extend(walk(&path));
        } else {
            out.push(path);
        }
    }
    out
}

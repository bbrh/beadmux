//! The Lima config of the VM and the `limactl` commands.

use std::ffi::{OsStr, OsString};
use std::fmt::Write as _;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use serde::Deserialize;

use super::quote::{yaml_string, yaml_text};
use super::{LIMACTL, VmError, VmSpec};

/// The Ubuntu LTS image for arm64.
const IMAGE: &str =
    "https://cloud-images.ubuntu.com/releases/24.04/release/ubuntu-24.04-server-cloudimg-arm64.img";

/// The time limit of `limactl --version` and `limactl list`.
const QUERY_TIMEOUT: Duration = Duration::from_secs(15);

/// The time limit that `limactl start` gets. The first start downloads the
/// image and runs the provision script.
const START_TIMEOUT: &str = "--timeout=30m";

/// The Lima config. `script` is the provision script of `bdm`.
pub fn lima_yaml(spec: &VmSpec<'_>, script: &str) -> String {
    let mut out = String::new();
    let mut add = |text: &str| {
        out.push_str(text);
        out.push('\n');
    };
    add("# The Lima VM of the bead agents. bdm vm init wrote this file.");
    add("vmType: vz");
    add("arch: aarch64");
    add("images:");
    add(&format!("  - location: {}", yaml_string(IMAGE)));
    add("    arch: aarch64");
    if let Some(cpus) = spec.cpus {
        add(&format!("cpus: {cpus}"));
    }
    if let Some(memory) = spec.memory {
        add(&format!("memory: {}", yaml_string(memory)));
    }
    if let Some(disk) = spec.disk {
        add(&format!("disk: {}", yaml_string(disk)));
    }
    add("# No directory of the host in the VM.");
    add("mounts: []");
    add("containerd:");
    add("  system: false");
    add("  user: false");
    add("propagateProxyEnv: false");
    add("ssh:");
    add("  loadDotSSHPubKeys: false");
    add("  forwardAgent: false");
    add("  forwardX11: false");
    add("  forwardX11Trusted: false");
    add("# No port of the VM on the host.");
    add("portForwards:");
    for ip in ["127.0.0.1", "0.0.0.0"] {
        add(&format!("  - guestIP: {}", yaml_string(ip)));
        add("    guestPortRange: [1, 65535]");
        add("    proto: any");
        add("    ignore: true");
    }
    add("provision:");
    add("  - mode: system");
    add(&format!("    script: {}", yaml_text(script, 6)));
    if let Some(extra) = spec.extra_provision {
        add("  # The script of vm.provision.");
        add("  - mode: system");
        add(&format!("    script: {}", yaml_text(extra, 6)));
    }
    out
}

/// One instance of `limactl list --json`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Instance {
    /// The name.
    pub name: String,
    /// The status, for example `Running`, `Stopped` or `Broken`.
    #[serde(default)]
    pub status: String,
    /// The address of the ssh port on the host.
    #[serde(default)]
    pub ssh_address: Option<String>,
    /// The ssh port on the host. Lima gives 0 when it is not known.
    #[serde(default)]
    pub ssh_local_port: Option<u16>,
    /// The config of the instance, after the defaults of Lima.
    #[serde(default)]
    config: Option<InstanceConfig>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
struct InstanceConfig {
    #[serde(default)]
    mounts: Option<Vec<serde_json::Value>>,
    #[serde(default)]
    ssh: Option<InstanceSsh>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
struct InstanceSsh {
    #[serde(default)]
    forward_agent: Option<bool>,
}

impl Instance {
    /// True when the status is `Running`.
    pub fn is_running(&self) -> bool {
        self.status == "Running"
    }

    /// The ssh address and port on the host, when Lima knows them.
    pub fn ssh_endpoint(&self) -> Option<(&str, u16)> {
        let port = self.ssh_local_port.filter(|port| *port > 0)?;
        let address = self
            .ssh_address
            .as_deref()
            .filter(|address| !address.is_empty())
            .unwrap_or("127.0.0.1");
        Some((address, port))
    }

    /// The settings of the instance that open the host to the VM. A Lima
    /// config of the user, for example `~/.lima/_config/override.yaml`, can
    /// add them.
    pub fn problems(&self) -> Vec<String> {
        let mut problems = Vec::new();
        let config = self.config.clone().unwrap_or_default();
        let mounts = config.mounts.map_or(0, |mounts| mounts.len());
        if mounts > 0 {
            problems.push(format!(
                "the VM {} has {mounts} mount(s) of host directories. Remove the mounts \
                 from the Lima config files of ~/.lima/_config and run bdm vm init again",
                self.name
            ));
        }
        if config.ssh.and_then(|ssh| ssh.forward_agent) == Some(true) {
            problems.push(format!(
                "the VM {} has ssh.forwardAgent = true. Remove it from the Lima config \
                 files of ~/.lima/_config and run bdm vm init again",
                self.name
            ));
        }
        problems
    }
}

/// The state of the VM for `bdm vm status`, `bdm doctor` and the project
/// summary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VmState {
    /// `limactl` is not on the `PATH`.
    NoLimactl,
    /// No instance has the name.
    NotCreated,
    /// The instance.
    Exists(Instance),
    /// `limactl` failed.
    Error(String),
}

impl VmState {
    /// One line for the state, for example `Running · ssh 127.0.0.1:60022`.
    pub fn line(&self) -> String {
        match self {
            Self::NoLimactl => "limactl is not installed".to_owned(),
            Self::NotCreated => "not created. Run bdm vm init".to_owned(),
            Self::Exists(instance) => {
                let mut line = if instance.status.is_empty() {
                    "Unknown".to_owned()
                } else {
                    instance.status.clone()
                };
                if instance.is_running()
                    && let Some((address, port)) = instance.ssh_endpoint()
                {
                    let _ = write!(line, " · ssh {address}:{port}");
                }
                line
            }
            Self::Error(error) => format!("error: {error}"),
        }
    }
}

/// The `limactl` program. Each command has argv elements.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limactl {
    program: OsString,
}

impl Default for Limactl {
    fn default() -> Self {
        Self::new(LIMACTL)
    }
}

impl Limactl {
    /// `limactl` at `program`, for example a name on the `PATH`.
    pub fn new(program: impl Into<OsString>) -> Self {
        Self {
            program: program.into(),
        }
    }

    /// The first line of `limactl --version`.
    pub async fn version(&self) -> Result<String, VmError> {
        let stdout = self.query(&["--version"]).await?;
        Ok(String::from_utf8_lossy(&stdout)
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or("unknown")
            .to_owned())
    }

    /// All instances of `limactl list --json`.
    pub async fn list(&self) -> Result<Vec<Instance>, VmError> {
        let stdout = self.query(&["list", "--json"]).await?;
        parse_list(&String::from_utf8_lossy(&stdout))
    }

    /// The instance `name`, or `None`.
    pub async fn find(&self, name: &str) -> Result<Option<Instance>, VmError> {
        Ok(self.list().await?.into_iter().find(|i| i.name == name))
    }

    /// The state of the instance `name`.
    pub async fn state(&self, name: &str) -> VmState {
        match self.find(name).await {
            Ok(Some(instance)) => VmState::Exists(instance),
            Ok(None) => VmState::NotCreated,
            Err(VmError::LimactlMissing) => VmState::NoLimactl,
            Err(err) => VmState::Error(err.to_string()),
        }
    }

    /// The instance `name`. No instance is [`VmError::NotCreated`].
    pub async fn require(&self, name: &str) -> Result<Instance, VmError> {
        self.find(name)
            .await?
            .ok_or_else(|| VmError::NotCreated(name.to_owned()))
    }

    /// `limactl create --tty=false --name=<name> <yaml>`. The output goes
    /// to the terminal.
    pub async fn create(&self, name: &str, yaml: &Path) -> Result<(), VmError> {
        let name = format!("--name={name}");
        self.run(&[
            OsStr::new("create"),
            OsStr::new("--tty=false"),
            OsStr::new(&name),
            yaml.as_os_str(),
        ])
        .await
    }

    /// `limactl start --tty=false --timeout=30m <name>`. Lima waits for the
    /// provision scripts. The output goes to the terminal.
    pub async fn start(&self, name: &str) -> Result<(), VmError> {
        self.run(&[
            OsStr::new("start"),
            OsStr::new("--tty=false"),
            OsStr::new(START_TIMEOUT),
            OsStr::new(name),
        ])
        .await
    }

    /// `limactl stop <name>`. The output goes to the terminal.
    pub async fn stop(&self, name: &str) -> Result<(), VmError> {
        self.run(&[OsStr::new("stop"), OsStr::new(name)]).await
    }

    /// Runs a short command and returns its standard output.
    async fn query(&self, args: &[&str]) -> Result<Vec<u8>, VmError> {
        let mut command = tokio::process::Command::new(&self.program);
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let error = |message: String| self.error(args.iter().map(OsStr::new), message);
        let output = match tokio::time::timeout(QUERY_TIMEOUT, command.output()).await {
            Err(_) => {
                let secs = QUERY_TIMEOUT.as_secs();
                return Err(error(format!("did not finish in {secs}s")));
            }
            Ok(Err(err)) if err.kind() == std::io::ErrorKind::NotFound => {
                return Err(VmError::LimactlMissing);
            }
            Ok(Err(err)) => return Err(error(err.to_string())),
            Ok(Ok(output)) => output,
        };
        if output.status.success() {
            Ok(output.stdout)
        } else {
            Err(error(failure(&output.stderr, output.status)))
        }
    }

    /// Runs a command with the terminal as its input and output.
    async fn run(&self, args: &[&OsStr]) -> Result<(), VmError> {
        let mut command = tokio::process::Command::new(&self.program);
        command.args(args).stdin(Stdio::null());
        let error = |message: String| self.error(args.iter().copied(), message);
        match command.status().await {
            Ok(status) if status.success() => Ok(()),
            Ok(status) => Err(error(status.to_string())),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Err(VmError::LimactlMissing),
            Err(err) => Err(error(err.to_string())),
        }
    }

    fn error<'a>(&self, args: impl Iterator<Item = &'a OsStr>, message: String) -> VmError {
        VmError::Command {
            program: self.program.to_string_lossy().into_owned(),
            args: args.map(|a| a.to_string_lossy().into_owned()).collect(),
            message,
        }
    }
}

/// The last line of the error output, else the exit status.
pub(super) fn failure(stderr: &[u8], status: std::process::ExitStatus) -> String {
    String::from_utf8_lossy(stderr)
        .lines()
        .map(str::trim)
        .rfind(|line| !line.is_empty())
        .map_or_else(|| status.to_string(), str::to_owned)
}

/// Lima writes one JSON object for each instance on a line. An array is
/// also accepted.
fn parse_list(text: &str) -> Result<Vec<Instance>, VmError> {
    let bad = |err: serde_json::Error| VmError::ListOutput(err.to_string());
    let trimmed = text.trim();
    if trimmed.starts_with('[') {
        return serde_json::from_str(trimmed).map_err(bad);
    }
    trimmed
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|line| serde_json::from_str(line).map_err(bad))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vm::tests::{release, spec};
    use crate::vm::{VmSpec, provision_script};
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn the_lima_config_matches_the_snapshot() {
        let bd = release();
        let spec = spec(&bd, &[]);
        insta::assert_snapshot!("lima_yaml", lima_yaml(&spec, &provision_script(&spec)));
    }

    #[test]
    fn the_lima_config_has_vz_no_mounts_no_agent_and_no_ports() {
        let bd = release();
        let spec = spec(&bd, &[]);
        let yaml = lima_yaml(&spec, &provision_script(&spec));
        let lines: Vec<&str> = yaml.lines().collect();
        for line in [
            "vmType: vz",
            "mounts: []",
            "  forwardAgent: false",
            "  loadDotSSHPubKeys: false",
        ] {
            assert!(lines.contains(&line), "{line}");
        }
        // Each rule of portForwards covers all guest ports and ignores them.
        let rules = lines
            .iter()
            .filter(|l| l.starts_with("  - guestIP:"))
            .count();
        assert_eq!(rules, 2);
        assert_eq!(
            lines
                .iter()
                .filter(|l| **l == "    guestPortRange: [1, 65535]")
                .count(),
            rules
        );
        assert_eq!(
            lines.iter().filter(|l| **l == "    ignore: true").count(),
            rules
        );
        assert!(!yaml.contains("location: \"~"), "no mount of the home");
    }

    #[test]
    fn values_with_quotes_and_spaces_stay_one_yaml_value() {
        let bd = release();
        let extra = "#!/bin/sh\necho \"a b\" 'c' $HOME\n";
        let spec = VmSpec {
            memory: Some("8 GiB\"\nmounts: [\"~\"]"),
            disk: Some("10 GiB"),
            extra_provision: Some(extra),
            ..spec(&bd, &[])
        };
        let yaml = lima_yaml(&spec, "#!/bin/bash\ntrue\n");
        let memory = yaml
            .lines()
            .find_map(|line| line.strip_prefix("memory: "))
            .unwrap();
        let value: String = serde_json::from_str(memory).unwrap();
        assert_eq!(value, "8 GiB\"\nmounts: [\"~\"]");
        assert!(yaml.lines().any(|line| line == "disk: \"10 GiB\""));
        assert_eq!(yaml.matches("\nmounts:").count(), 1, "{yaml}");
        assert!(
            yaml.contains(
                "  # The script of vm.provision.\n  - mode: system\n    script: |\n      \
                 #!/bin/sh\n      echo \"a b\" 'c' $HOME\n"
            ),
            "{yaml}"
        );
    }

    #[test]
    fn the_list_output_gives_the_instances() {
        let text = r#"
{"name":"bdm","status":"Running","sshAddress":"127.0.0.1","sshLocalPort":60022,"config":{"mounts":[],"ssh":{"forwardAgent":false}}}
{"name":"other","status":"Stopped","sshLocalPort":0,"config":{"mounts":[{"location":"~"}],"ssh":{"forwardAgent":true}}}
"#;
        let list = parse_list(text).unwrap();
        assert_eq!(list.len(), 2);
        assert!(list[0].is_running());
        assert_eq!(list[0].ssh_endpoint(), Some(("127.0.0.1", 60022)));
        assert!(list[0].problems().is_empty());
        assert_eq!(list[1].ssh_endpoint(), None);
        assert_eq!(list[1].problems().len(), 2);
        assert_eq!(
            VmState::Exists(list[0].clone()).line(),
            "Running · ssh 127.0.0.1:60022"
        );
        assert_eq!(VmState::Exists(list[1].clone()).line(), "Stopped");
        assert!(parse_list("").unwrap().is_empty());
        let array = r#"[{"name":"a","status":"Running"}]"#;
        assert_eq!(parse_list(array).unwrap()[0].name, "a");
        assert!(matches!(parse_list("{"), Err(VmError::ListOutput(_))));
    }

    /// A fake `limactl` that writes its arguments to `<dir>/argv` and
    /// answers `list` with `<dir>/list.json`.
    fn fake_limactl(dir: &Path) -> Limactl {
        let script = dir.join("limactl");
        std::fs::write(
            &script,
            "#!/bin/sh\nd=\"$(dirname \"$0\")\"\nfor a in \"$@\"; do printf '%s\\n' \"$a\"; done >> \"$d/argv\"\n\
             case \"$1\" in\n  --version) echo 'limactl version 1.2.3' ;;\n  list) cat \"$d/list.json\" 2>/dev/null || true ;;\n\
             \x20 fail) echo 'first' >&2; echo 'last error' >&2; exit 3 ;;\nesac\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        Limactl::new(script)
    }

    #[tokio::test]
    async fn the_commands_give_argv_elements_to_limactl() {
        let tmp = tempfile::tempdir().unwrap();
        let limactl = fake_limactl(tmp.path());
        assert_eq!(limactl.version().await.unwrap(), "limactl version 1.2.3");
        assert_eq!(limactl.state("bdm").await, VmState::NotCreated);
        assert!(matches!(
            limactl.require("bdm").await,
            Err(VmError::NotCreated(name)) if name == "bdm"
        ));
        std::fs::write(
            tmp.path().join("list.json"),
            "{\"name\":\"bdm\",\"status\":\"Stopped\"}\n",
        )
        .unwrap();
        assert_eq!(limactl.require("bdm").await.unwrap().status, "Stopped");
        let yaml = tmp.path().join("a dir/lima.yaml");
        limactl.create("bdm", &yaml).await.unwrap();
        limactl.start("bdm").await.unwrap();
        limactl.stop("bdm").await.unwrap();
        let argv = std::fs::read_to_string(tmp.path().join("argv")).unwrap();
        let expected = format!(
            "--version\nlist\n--json\nlist\n--json\nlist\n--json\n\
             create\n--tty=false\n--name=bdm\n{}\n\
             start\n--tty=false\n--timeout=30m\nbdm\nstop\nbdm\n",
            yaml.display()
        );
        assert_eq!(argv, expected);
    }

    #[tokio::test]
    async fn a_failed_or_missing_limactl_gives_an_error() {
        let tmp = tempfile::tempdir().unwrap();
        let limactl = fake_limactl(tmp.path());
        let err = limactl.query(&["fail"]).await.unwrap_err();
        assert!(
            err.to_string().ends_with("limactl fail: last error"),
            "{err}"
        );
        let missing = Limactl::new(tmp.path().join("no-limactl"));
        assert_eq!(missing.state("bdm").await, VmState::NoLimactl);
        assert!(matches!(
            missing.start("bdm").await,
            Err(VmError::LimactlMissing)
        ));
        assert_eq!(VmState::NoLimactl.line(), "limactl is not installed");
    }
}

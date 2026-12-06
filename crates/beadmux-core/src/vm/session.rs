//! A bead agent session in the VM (`agent.runner = "vm"`, ARCHITECTURE
//! 8.18).
//!
//! The tmux pane stays on the host and runs
//! `ssh -F <ssh config> -t -- <vm> exec sh '<launch script>'`. `bdm` makes
//! each part of this command from the VM name, the project key and the
//! session name. No part comes from the bead text.
//!
//! The launch script is a file in the VM. `bdm` sends it on the standard
//! input of ssh. Each value in the script, also the prompt, the system
//! prompt and the settings, is a shell word in single quotes. The script
//! writes the settings file, reads the Claude token of `bdm vm login`, and
//! runs the agent with `exec env -i`, so the agent gets only the variables
//! of the script. `bdm` is not installed in the VM.
//!
//! The VM has no `bdm`, so the settings file has no status hooks. The status
//! of a VM session comes from the pane rules of the agent definition.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::dolt::{BEADS_CREDENTIALS_FILE_ENV, VM_DOLT_HOST};
use super::git::{PROJECTS_DIR, VmProject, run};
use super::quote::sh_quote;
use super::ssh::TOKEN_FILE;
use super::{VmError, VmFiles};
use crate::agent::def::AgentDef;
use crate::agent::launch::{LaunchMode, LaunchPlan, LaunchRequest};
use crate::agent::prompt::BeadBrief;
use crate::agent::sandbox::{DOLT_ROOT_ENV, HOME_READ_PATHS, PORT_FILE, SandboxRules};
use crate::config::{AgentConfig, AgentSection};
use crate::error::{CoreError, Result};
use crate::paths::Paths;
use crate::session::model::is_valid_session_name;
use crate::worktree::BRANCH_PREFIX;

/// The home directory of the user `agent` in the VM.
pub const VM_HOME: &str = "/home/agent";

/// The only agent definition that runs in the VM. The provision script
/// installs only Claude Code.
pub const VM_AGENT: &str = "claude";

/// The Claude Code program of the provision script.
pub const VM_CLAUDE: &str = "/home/agent/.local/bin/claude";

/// The `PATH` of the agent in the VM.
const VM_PATH: &str = "/home/agent/.local/bin:/usr/local/bin:/usr/bin:/bin";

/// The address of `host.lima.internal` with the user-mode network of Lima.
/// The sandbox of Claude Code can compare the address, not the name, so the
/// rule for the Dolt server has both.
pub const VM_HOST_ADDRESS: &str = "192.168.5.2";

/// The variable of Claude Code for the token of `claude setup-token`.
pub const TOKEN_ENV: &str = "CLAUDE_CODE_OAUTH_TOKEN";

/// The time limit of one ssh command of a session.
const SSH_TIMEOUT: Duration = Duration::from_secs(120);

/// The files of one session in the VM. All paths come from the project key
/// and the session name, which contain only `a`-`z`, `A`-`Z`, `0`-`9`, `_`
/// and `-`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmSessionFiles {
    project: VmProject,
    name: String,
}

/// The launch of a VM session: the plan for the tmux pane on the host and
/// the launch script for the VM.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmLaunch {
    /// The plan. `pane_argv` is the ssh command, `env` is empty and
    /// `workdir` is the project root on the host. The settings path, the
    /// argv and the environment of the agent are paths of the VM.
    pub plan: LaunchPlan,
    /// The text of the launch script.
    pub script: String,
}

/// The input of [`VmSessionFiles::launch`].
#[derive(Debug, Clone, Copy)]
pub struct VmLaunchRequest<'a> {
    /// The agent definition. Only [`VM_AGENT`] can run in the VM.
    pub def: &'a AgentDef,
    /// The agent configuration.
    pub config: &'a AgentConfig,
    /// The `[agent]` section.
    pub section: &'a AgentSection,
    /// The bead id.
    pub bead_id: &'a str,
    /// The bead data for the prompt. It is untrusted text.
    pub bead: &'a BeadBrief,
    /// The agent session id.
    pub agent_session_id: Option<&'a str>,
    /// Start or resume.
    pub mode: LaunchMode,
    /// The port of the Dolt server on the host (`HostDolt::vm_port`).
    pub dolt_port: u16,
    /// The files of the VM.
    pub files: &'a VmFiles,
    /// The project root on the host: the directory of the pane.
    pub host_root: &'a Path,
}

impl VmSessionFiles {
    /// The files of the session `name` of `project`. An invalid session name
    /// gives [`CoreError::InvalidSessionName`].
    pub fn new(project: &VmProject, name: &str) -> Result<Self> {
        if !is_valid_session_name(name) {
            return Err(CoreError::InvalidSessionName(name.to_owned()));
        }
        Ok(Self {
            project: project.clone(),
            name: name.to_owned(),
        })
    }

    /// The directories of `bdm` for the session in the VM:
    /// `/home/agent/projects/<key>/bdm`. The settings file is
    /// `<dir>/sessions/<name>/settings.json`.
    pub fn paths(&self) -> Paths {
        let dir = format!("{}/bdm", self.project.dir());
        Paths::new(format!("{dir}/config"), dir)
    }

    /// `/home/agent/projects/<key>/bdm/sessions/<name>`.
    pub fn session_dir(&self) -> String {
        format!("{}/bdm/sessions/{}", self.project.dir(), self.name)
    }

    /// The launch script, `<session dir>/launch.sh`.
    pub fn script(&self) -> String {
        format!("{}/launch.sh", self.session_dir())
    }

    /// The settings file, `<session dir>/settings.json`.
    pub fn settings(&self) -> String {
        format!("{}/settings.json", self.session_dir())
    }

    /// The Dolt root of the session, `<session dir>/dolt`.
    pub fn dolt_root(&self) -> String {
        format!("{}/dolt", self.session_dir())
    }

    /// The worktree of the session, `/home/agent/projects/<key>/worktrees/<name>`.
    pub fn worktree(&self) -> String {
        format!("{}/{}", self.project.worktrees(), self.name)
    }

    /// The administrative directory of the worktree in the bare repository.
    pub fn admin(&self) -> String {
        format!("{}/worktrees/{}", self.project.repo(), self.name)
    }

    /// The branch of the worktree: `bead/` and the session name without
    /// `bdm-`. It is never the base branch, because the host pushes the base
    /// branch to the VM, and git refuses a push to a checked-out branch.
    pub fn branch(&self) -> String {
        let name = self.name.strip_prefix("bdm-").unwrap_or(&self.name);
        format!("{BRANCH_PREFIX}{name}")
    }

    /// The sandbox rules of the session (ARCHITECTURE 8.18). All projects in
    /// the VM run as `agent`, so the rules deny reads of the home directory
    /// and of the directory of all projects, and allow reads only of the
    /// directory of this project. The narrower path wins. Thus an agent
    /// cannot read the Dolt password of another project. The network rule
    /// allows only the port of the Dolt server on the host.
    ///
    /// The paths of `agent.sandbox_write`, `agent.sandbox_read`,
    /// `agent.sandbox_sockets` and the names of `agent.sandbox_env` are
    /// paths and variables of the host, so they do not apply in the VM.
    pub fn sandbox_rules(
        &self,
        section: &AgentSection,
        agent_domains: &[String],
        dolt_port: u16,
    ) -> SandboxRules {
        let mut rules = SandboxRules {
            workdir: self.worktree(),
            ..SandboxRules::default()
        };
        let beads = self.project.beads_dir();
        let repo = self.project.repo();
        let admin = self.admin();
        let bead_refs = BRANCH_PREFIX.trim_end_matches('/');
        rules.write = vec![
            beads.clone(),
            format!("{beads}.gate.lock"),
            self.dolt_root(),
            format!("{repo}/objects"),
            format!("{repo}/refs/heads/{bead_refs}"),
            format!("{repo}/logs/refs/heads/{bead_refs}"),
            format!("{repo}/packed-refs.lock"),
            admin.clone(),
        ];
        for name in [
            "config.yaml",
            "metadata.json",
            PORT_FILE,
            ".env",
            "dolt-credentials",
        ] {
            rules.deny_write.push(format!("{beads}/{name}"));
        }
        for name in ["commondir", "gitdir", "config.worktree", "modules"] {
            rules.deny_write.push(format!("{admin}/{name}"));
        }
        rules.deny_write.push(format!("{}/.git", self.worktree()));

        rules.deny_read = vec![VM_HOME.to_owned(), PROJECTS_DIR.to_owned()];
        rules.read = vec![self.project.dir(), self.worktree()];
        for path in rules.write.clone() {
            push_unique(&mut rules.read, path);
        }
        for name in HOME_READ_PATHS {
            push_unique(&mut rules.read, format!("{VM_HOME}/{name}"));
        }

        for domain in agent_domains.iter().chain(&section.sandbox_domains) {
            push_unique(&mut rules.domains, domain.clone());
        }
        push_unique(&mut rules.domains, format!("{VM_DOLT_HOST}:{dolt_port}"));
        push_unique(&mut rules.domains, format!("{VM_HOST_ADDRESS}:{dolt_port}"));
        rules.vars = vec![
            (DOLT_ROOT_ENV.to_owned(), self.dolt_root()),
            (
                BEADS_CREDENTIALS_FILE_ENV.to_owned(),
                self.project.dolt_credentials(),
            ),
        ];
        rules
    }

    /// Builds the plan and the launch script of the session. This function
    /// does no I/O.
    pub fn launch(&self, req: &VmLaunchRequest<'_>) -> Result<VmLaunch> {
        if req.def.id != VM_AGENT {
            return Err(CoreError::VmRunner(format!(
                "only the {VM_AGENT} agent runs in the VM, not {}",
                req.def.id
            )));
        }
        let agent_domains = req
            .def
            .sandbox
            .as_ref()
            .map(|sandbox| sandbox.domains.as_slice())
            .unwrap_or_default();
        let rules = self.sandbox_rules(req.section, agent_domains, req.dolt_port);
        let paths = self.paths();
        let workdir = PathBuf::from(self.worktree());
        let workspace = PathBuf::from(self.project.beads_dir());
        let mut plan = LaunchPlan::build(&LaunchRequest {
            def: req.def,
            config: req.config,
            paths: &paths,
            bead_id: req.bead_id,
            bead: req.bead,
            session_name: &self.name,
            agent_session_id: req.agent_session_id,
            project_root: &workdir,
            workspace: &workspace,
            // The hooks are removed below, so this path goes nowhere.
            bdm_exe: Path::new("bdm"),
            mode: req.mode,
            sandbox: Some(&rules),
        })?;
        if let Some(settings) = plan.settings.as_object_mut() {
            settings.remove("hooks");
        }
        if let Some(program) = plan.argv.first_mut() {
            VM_CLAUDE.clone_into(program);
        }
        let script = self.launch_script(&plan)?;
        plan.pane_argv = self.pane_argv(req.files)?;
        plan.exec = None;
        plan.env = Vec::new();
        plan.workdir = req.host_root.to_path_buf();
        Ok(VmLaunch { plan, script })
    }

    /// The text of the launch script for `plan`.
    fn launch_script(&self, plan: &LaunchPlan) -> Result<String> {
        let settings = serde_json::to_string(&plan.settings).map_err(|source| CoreError::Json {
            path: PathBuf::from(self.settings()),
            source,
        })?;
        let token = sh_quote(TOKEN_FILE);
        let mut out = String::from("set -eu\numask 077\n");
        out.push_str(&format!("token_file={token}\n"));
        out.push_str(
            "if [ ! -s \"$token_file\" ]; then\n  \
             echo 'bdm: the VM has no Claude token. Run bdm vm login on the host.' >&2\n  \
             exit 1\nfi\n",
        );
        out.push_str(&format!("mkdir -p {}\n", sh_quote(&self.dolt_root())));
        out.push_str(&format!(
            "printf '%s\\n' {} > {}\n",
            sh_quote(&settings),
            sh_quote(&self.settings())
        ));
        out.push_str("token=$(cat \"$token_file\")\n");
        out.push_str(&format!("cd {}\n", sh_quote(&self.worktree())));
        let mut words = vec![
            "exec".to_owned(),
            "env".to_owned(),
            "-i".to_owned(),
            sh_quote(&format!("HOME={VM_HOME}")),
            sh_quote("USER=agent"),
            sh_quote("LOGNAME=agent"),
            sh_quote("SHELL=/bin/bash"),
            sh_quote(&format!("PATH={VM_PATH}")),
            sh_quote("LANG=C.UTF-8"),
            "\"TERM=${TERM:-xterm-256color}\"".to_owned(),
            format!("\"{TOKEN_ENV}=$token\""),
        ];
        for (name, value) in &plan.env {
            words.push(sh_quote(&format!("{name}={value}")));
        }
        words.extend(plan.argv.iter().map(|arg| sh_quote(arg)));
        out.push_str(&words.join(" \\\n  "));
        out.push('\n');
        Ok(out)
    }

    /// The argv of the tmux pane:
    /// `ssh -F <ssh config> -t -- <vm> exec sh '<launch script>'`. ssh joins
    /// the remote command into one shell string, so it has only the fixed
    /// words and the quoted script path.
    pub fn pane_argv(&self, files: &VmFiles) -> Result<Vec<String>> {
        let config = files.ssh_config();
        let config = config
            .to_str()
            .ok_or_else(|| CoreError::NonUtf8Path(config.clone()))?;
        Ok(vec![
            "ssh".to_owned(),
            "-F".to_owned(),
            config.to_owned(),
            "-t".to_owned(),
            "--".to_owned(),
            files.name().to_owned(),
            format!("exec sh {}", sh_quote(&self.script())),
        ])
    }

    /// The remote command that makes the worktree of the session on its
    /// branch from `base`, when the worktree does not exist. An existing
    /// branch stays as it is.
    pub fn worktree_command(&self, base: &str) -> String {
        let repo = sh_quote(&self.project.repo());
        let tree = sh_quote(&self.worktree());
        let branch = sh_quote(&self.branch());
        let base = sh_quote(&format!("refs/heads/{base}"));
        let branch_ref = sh_quote(&format!("refs/heads/{}", self.branch()));
        let dir = sh_quote(&self.project.worktrees());
        format!(
            "set -eu\numask 077\n\
             if [ ! -d {tree} ]; then\n  \
             mkdir -p {dir}\n  \
             if git -C {repo} show-ref --verify --quiet {branch_ref}; then\n    \
             git -C {repo} worktree add --quiet {tree} {branch}\n  \
             else\n    \
             git -C {repo} worktree add --quiet -b {branch} {tree} {base}\n  \
             fi\n\
             fi\n"
        )
    }

    /// The remote command that writes the launch script from the standard
    /// input.
    pub fn upload_command(&self) -> String {
        let dir = sh_quote(&self.session_dir());
        let script = self.script();
        let tmp = sh_quote(&format!("{script}.tmp"));
        let script = sh_quote(&script);
        format!("set -eu\numask 077\nmkdir -p {dir}\ncat > {tmp}\nmv -f {tmp} {script}\n")
    }

    /// The remote command that stops the agent processes of the session:
    /// each process with the settings file of the session in its command
    /// line.
    pub fn stop_command(&self) -> String {
        let pattern = self.settings().replace('.', "\\.");
        format!("pkill -HUP -f -- {} || true\n", sh_quote(&pattern))
    }

    /// Makes the worktree and writes the launch script in the VM.
    pub async fn prepare(&self, files: &VmFiles, base: &str, script: &str) -> Result<(), VmError> {
        ssh(
            files,
            &self.worktree_command(base),
            None,
            "make the worktree",
        )
        .await?;
        ssh(
            files,
            &self.upload_command(),
            Some(script.as_bytes()),
            "write the launch script",
        )
        .await
    }

    /// Stops the agent processes of the session in the VM.
    pub async fn stop(&self, files: &VmFiles) -> Result<(), VmError> {
        ssh(files, &self.stop_command(), None, "stop the agent").await
    }
}

/// Runs `ssh -F <ssh config> -- <vm> <command>`.
async fn ssh(
    files: &VmFiles,
    command: &str,
    input: Option<&[u8]>,
    what: &str,
) -> Result<(), VmError> {
    let args: Vec<OsString> = vec![
        "-F".into(),
        files.ssh_config().into_os_string(),
        "--".into(),
        files.name().into(),
        command.into(),
    ];
    run("ssh".as_ref(), &args, &[], input, SSH_TIMEOUT)
        .await
        .map(|_| ())
        .map_err(|message| VmError::Git {
            action: format!("{what} of the session in the VM {}", files.name()),
            message,
        })
}

fn push_unique(list: &mut Vec<String>, value: String) {
    if !list.contains(&value) {
        list.push(value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    const TITLE: &str = "it's \"a\" $(touch /tmp/pwned) `id`\nline two; rm -rf ~";

    fn project(key_dir: &str) -> VmProject {
        VmProject::from_common_dir(Path::new(key_dir))
    }

    fn launch(mode: LaunchMode) -> (VmSessionFiles, VmLaunch) {
        let def = AgentDef::builtin("claude").unwrap().unwrap();
        let config = Config::default();
        let files = VmFiles::new(&Paths::new("/c", "/d"), "bdm");
        let session = VmSessionFiles::new(&project("/src/app/.git"), "bdm-x-1").unwrap();
        let bead = BeadBrief::title_only(TITLE);
        let launch = session
            .launch(&VmLaunchRequest {
                def: &def,
                config: &config.agent_config("claude"),
                section: &config.agent,
                bead_id: "x-1",
                bead: &bead,
                agent_session_id: Some("5f0c3c1e-4b7a-4b8e-9d3a-0e6f2f1d9a10"),
                mode,
                dolt_port: 3307,
                files: &files,
                host_root: Path::new("/src/app"),
            })
            .unwrap();
        (session, launch)
    }

    #[test]
    fn the_pane_argv_has_no_bead_text() {
        let (session, launch) = launch(LaunchMode::Start);
        let argv = &launch.plan.pane_argv;
        assert_eq!(
            argv[..6],
            ["ssh", "-F", "/d/vm/bdm/ssh_config", "-t", "--", "bdm"]
        );
        assert_eq!(argv[6], format!("exec sh '{}'", session.script()));
        for part in ["it's", "$(", "touch", "`id`", "line two", "\n", "x-1\""] {
            assert!(argv.iter().all(|arg| !arg.contains(part)), "{part:?}");
        }
        assert!(launch.plan.env.is_empty());
        assert_eq!(launch.plan.workdir, Path::new("/src/app"));
    }

    #[test]
    fn the_launch_script_quotes_the_bead_text() {
        let (session, launch) = launch(LaunchMode::Start);
        let prompt = launch.plan.prompt.clone().unwrap();
        assert!(prompt.contains("$(touch /tmp/pwned)"));
        assert!(launch.script.contains(&sh_quote(&prompt)));
        assert!(launch.script.contains(&sh_quote(VM_CLAUDE)));
        assert!(
            launch
                .script
                .contains(&format!("cd '{}'", session.worktree()))
        );
        assert!(
            !launch
                .plan
                .settings
                .as_object()
                .unwrap()
                .contains_key("hooks")
        );
        // sh reads the script without a syntax error.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("launch.sh");
        std::fs::write(&path, &launch.script).unwrap();
        let status = std::process::Command::new("sh")
            .arg("-n")
            .arg(&path)
            .status()
            .unwrap();
        assert!(status.success());
    }

    #[test]
    fn a_resume_has_no_prompt() {
        let (_, launch) = launch(LaunchMode::Resume);
        assert!(launch.plan.prompt.is_none());
        assert!(launch.script.contains("'--resume'"));
    }

    /// The narrower path wins, as in the sandbox of Claude Code.
    fn readable(rules: &SandboxRules, path: &str) -> bool {
        let depth = |list: &[String]| {
            list.iter()
                .filter(|p| path == p.as_str() || path.starts_with(&format!("{p}/")))
                .map(String::len)
                .max()
        };
        match (depth(&rules.deny_read), depth(&rules.read)) {
            (Some(deny), Some(allow)) => allow > deny,
            (Some(_), None) => false,
            _ => true,
        }
    }

    #[test]
    fn an_agent_cannot_read_the_files_of_another_project() {
        let a = project("/src/a/.git");
        let b = project("/src/b/.git");
        let session = VmSessionFiles::new(&a, "bdm-x").unwrap();
        let rules = session.sandbox_rules(&AgentSection::default(), &[], 3307);
        assert!(readable(&rules, &a.dolt_credentials()));
        assert!(readable(
            &rules,
            &format!("{}/src/main.rs", session.worktree())
        ));
        assert!(!readable(&rules, &b.dolt_credentials()));
        assert!(!readable(&rules, &b.repo()));
        assert!(!readable(&rules, &b.dir()));
        assert!(!readable(&rules, TOKEN_FILE));
        assert!(!readable(&rules, "/home/agent/.ssh/authorized_keys"));
        assert!(rules.deny_write.contains(&a.dolt_credentials()));
    }

    #[test]
    fn the_network_rule_allows_only_the_dolt_port_of_the_host() {
        let session = VmSessionFiles::new(&project("/src/a/.git"), "bdm-x").unwrap();
        let rules = session.sandbox_rules(&AgentSection::default(), &[], 3307);
        assert_eq!(
            rules.domains,
            ["host.lima.internal:3307", "192.168.5.2:3307"]
        );
        assert!(rules.unix_sockets.is_empty());
        assert!(!rules.local_ports);
    }

    #[test]
    fn the_branch_is_never_the_base_branch() {
        let session = VmSessionFiles::new(&project("/src/a/.git"), "bdm-main").unwrap();
        assert_eq!(session.branch(), "bead/main");
        let command = session.worktree_command("main");
        assert!(command.contains("-b 'bead/main'"));
        assert!(command.contains("'refs/heads/main'"));
        assert!(VmSessionFiles::new(&project("/src/a/.git"), "a b").is_err());
    }

    #[test]
    fn only_claude_runs_in_the_vm() {
        let def = AgentDef::builtin("codex").unwrap().unwrap();
        let config = Config::default();
        let files = VmFiles::new(&Paths::new("/c", "/d"), "bdm");
        let session = VmSessionFiles::new(&project("/src/a/.git"), "bdm-x").unwrap();
        let result = session.launch(&VmLaunchRequest {
            def: &def,
            config: &config.agent_config("codex"),
            section: &config.agent,
            bead_id: "x",
            bead: &BeadBrief::title_only("t"),
            agent_session_id: None,
            mode: LaunchMode::Start,
            dolt_port: 3307,
            files: &files,
            host_root: Path::new("/src/a"),
        });
        assert!(matches!(result, Err(CoreError::VmRunner(_))));
    }
}

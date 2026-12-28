//! The lock of the project root (ARCHITECTURE 8.29). `bdm` starts the whole
//! agent process of a locked project session in an outer sandbox: bubblewrap
//! on Linux, `sandbox-exec` (Seatbelt) on macOS. The host stays as it is,
//! but the project root is read-only, except the workspace, the git
//! directory and the worktrees of `bdm`.
//!
//! The lock stops mistakes. It does not stop an agent that looks for a way
//! around it: the agent has the same user, network and tmux server as the
//! operator.
//!
//! [`RootLock::argv`] is pure. [`RootLock::prepare`] makes the write paths
//! that do not exist, because bubblewrap cannot bind a missing path.

use std::ffi::OsStr;
use std::fs::OpenOptions;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::process::Command;
use uuid::Uuid;

use crate::error::{CoreError, Result, io_err};
use crate::fsutil::blocking;
use crate::paths::canonical_path;
use crate::worktree::{GitDirs, make_worktrees_root, worktrees_root};

/// The bubblewrap program, found on the `PATH`.
const BUBBLEWRAP: &str = "bwrap";
/// The Seatbelt program of macOS.
const SEATBELT: &str = "/usr/bin/sandbox-exec";
/// The time limit of the test of the outer sandbox.
const TEST_TIMEOUT: Duration = Duration::from_secs(10);
/// The start of the name of the file that a write test tries to make.
const TEST_FILE: &str = ".bdm-write-test-";
/// The exit code of [`TEST_SCRIPT`] when the project root is writable.
const ROOT_WRITABLE: i32 = 3;
/// The exit code of [`TEST_SCRIPT`] when a write path is read-only.
const PATH_READ_ONLY: i32 = 4;
/// The test inside the outer sandbox: `$1` is the project root, `$2` the
/// name of a new file, and the rest are the write paths.
const TEST_SCRIPT: &str = "\
if (: > \"$1/$2\") 2>/dev/null; then rm -f \"$1/$2\"; exit 3; fi; \
shift 2; for p; do [ -w \"$p\" ] || exit 4; done";

/// If a project session can change the files in the project root.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LockState {
    /// The agent runs in the outer sandbox.
    Locked,
    /// The operator started or resumed this run without the outer sandbox.
    Unlocked,
}

impl LockState {
    /// The text for the TUI and `bdm ls`. `None` is a project session that
    /// `bdm` did not start with this decision, for example a session of an
    /// older `bdm`: nothing limits it.
    pub fn label(state: Option<Self>) -> &'static str {
        match state {
            Some(Self::Locked) => "locked",
            Some(Self::Unlocked) => "unlocked",
            None => "no limit",
        }
    }
}

/// The program that makes the outer sandbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LockProgram {
    /// `bwrap` of Linux.
    Bubblewrap(PathBuf),
    /// `sandbox-exec` of macOS.
    Seatbelt(PathBuf),
}

impl LockProgram {
    /// Finds the program of this system. The error is a text for the user.
    /// It blocks the thread.
    pub fn find() -> std::result::Result<Self, String> {
        Self::find_on(std::env::consts::OS, std::env::var_os("PATH").as_deref())
    }

    /// Finds the program and runs the outer sandbox one time on a temporary
    /// directory. The error is a text for the user.
    pub async fn check() -> std::result::Result<Self, String> {
        let program = Self::find()?;
        let dir = tempfile::tempdir().map_err(|err| err.to_string())?;
        let lock = RootLock {
            program,
            root: canonical_path(dir.path()),
            writable: Vec::new(),
        };
        match lock.test().await {
            Ok(()) => Ok(lock.program),
            Err(CoreError::RootLock { reason }) => Err(reason),
            Err(err) => Err(err.to_string()),
        }
    }

    fn find_on(os: &str, search: Option<&OsStr>) -> std::result::Result<Self, String> {
        match os {
            "linux" => search
                .into_iter()
                .flat_map(std::env::split_paths)
                .filter(|dir| dir.is_absolute())
                .map(|dir| dir.join(BUBBLEWRAP))
                .find(|path| path.is_file())
                .map(Self::Bubblewrap)
                .ok_or_else(|| "bwrap (bubblewrap) is not installed".to_owned()),
            "macos" if Path::new(SEATBELT).is_file() => Ok(Self::Seatbelt(SEATBELT.into())),
            "macos" => Err(format!("{SEATBELT} is missing")),
            _ => Err(format!("bdm has no outer sandbox for {os}")),
        }
    }

    /// The path of the program.
    pub fn path(&self) -> &Path {
        match self {
            Self::Bubblewrap(path) | Self::Seatbelt(path) => path,
        }
    }
}

/// The input of [`RootLock::prepare`].
#[derive(Debug, Clone)]
pub struct LockInput {
    /// The project root.
    pub root: PathBuf,
    /// The workspace, after a redirect of `bd`.
    pub workspace: PathBuf,
    /// The git directories. `None` outside git.
    pub git: Option<GitDirs>,
    /// The setting `agent.worktree_dir`.
    pub worktree_dir: PathBuf,
    /// The data directory of `bdm`.
    pub data_dir: PathBuf,
}

/// The outer sandbox of one locked session. All paths are canonical.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RootLock {
    /// The program that makes the outer sandbox.
    pub program: LockProgram,
    /// The read-only project root.
    pub root: PathBuf,
    /// The paths below `root` that stay writable.
    pub writable: Vec<PathBuf>,
}

impl RootLock {
    /// Finds the write paths and makes the paths that do not exist: the
    /// gate lock file of `bd` and the worktree directory. A write path
    /// outside the project root needs no rule. A write path that contains
    /// the project root would remove the limit, so it is an error. It blocks
    /// the thread.
    pub fn prepare(program: LockProgram, input: &LockInput) -> Result<Self> {
        let root = canonical_path(&input.root);
        let below = |path: &Path| canonical_path(path).starts_with(&root);
        let mut found = vec![root.join(".beads"), input.workspace.clone()];
        let mut gate = input.workspace.clone().into_os_string();
        gate.push(".gate.lock");
        let gate = PathBuf::from(gate);
        if below(&input.workspace) {
            // `bd` opens this file for each command and never removes it.
            OpenOptions::new()
                .create(true)
                .append(true)
                .open(&gate)
                .map_err(io_err("create", &gate))?;
        }
        found.push(gate);
        if let Some(git) = &input.git {
            found.push(git.common.clone());
            let trees = worktrees_root(&git.toplevel, &input.worktree_dir);
            if trees.starts_with(&root) {
                make_worktrees_root(&trees, &git.toplevel)?;
            }
            found.extend([root.join(".bdm"), trees]);
        }
        if below(&input.data_dir) {
            found.push(input.data_dir.clone());
        }

        let mut writable: Vec<PathBuf> = Vec::new();
        for path in found.into_iter().filter(|path| path.exists()) {
            let path = canonical_path(&path);
            if root.starts_with(&path) {
                return Err(CoreError::RootLock {
                    reason: format!(
                        "the write path {} contains the project root",
                        path.display()
                    ),
                });
            }
            if path.starts_with(&root) && !writable.iter().any(|w| path.starts_with(w)) {
                writable.retain(|w| !w.starts_with(&path));
                writable.push(path);
            }
        }
        Ok(Self {
            program,
            root,
            writable,
        })
    }

    /// The command line of the outer sandbox. The command of the agent
    /// follows it.
    pub fn argv(&self) -> Result<Vec<String>> {
        let root = text(&self.root)?;
        let mut argv = vec![text(self.program.path())?];
        match &self.program {
            LockProgram::Bubblewrap(_) => {
                let mut push = |args: [&str; 3]| argv.extend(args.map(str::to_owned));
                push(["--dev-bind", "/", "/"]);
                push(["--ro-bind", &root, &root]);
                for path in &self.writable {
                    let path = text(path)?;
                    push(["--bind", &path, &path]);
                }
                argv.push("--die-with-parent".to_owned());
            }
            LockProgram::Seatbelt(_) => argv.extend(["-p".to_owned(), self.profile()?]),
        }
        Ok(argv)
    }

    /// The Seatbelt profile. The last rule that matches a path wins.
    fn profile(&self) -> Result<String> {
        let mut profile = format!(
            "(version 1)(allow default)(deny file-write* (subpath {}))",
            sbpl_string(&text(&self.root)?)
        );
        if !self.writable.is_empty() {
            profile.push_str("(allow file-write*");
            for path in &self.writable {
                profile.push_str(&format!(" (subpath {})", sbpl_string(&text(path)?)));
            }
            profile.push(')');
        }
        Ok(profile)
    }

    /// Starts a short command in the outer sandbox and tests that the
    /// project root is read-only and that the write paths are writable.
    pub async fn test(&self) -> Result<()> {
        let refuse = |reason: String| CoreError::RootLock { reason };
        let argv = self.argv()?;
        let program = self.program.path().display();
        let mut command = Command::new(&argv[0]);
        command
            .args(&argv[1..])
            .args(["/bin/sh", "-c", TEST_SCRIPT, "sh"])
            .arg(&self.root)
            .arg(test_file_name())
            .args(&self.writable)
            .stdin(Stdio::null())
            .kill_on_drop(true);
        let output = match tokio::time::timeout(TEST_TIMEOUT, command.output()).await {
            Err(_) => return Err(refuse(format!("{program} gave no result in 10 seconds"))),
            Ok(Err(err)) => return Err(refuse(format!("{program} does not start: {err}"))),
            Ok(Ok(output)) => output,
        };
        match output.status.code() {
            Some(0) => Ok(()),
            Some(ROOT_WRITABLE) => Err(refuse(format!(
                "a test command in {program} could write in {}",
                self.root.display()
            ))),
            Some(PATH_READ_ONLY) => Err(refuse(format!(
                "a test command in {program} could not write in the workspace, the git directory \
                 or the worktree directory"
            ))),
            _ => {
                let stderr = String::from_utf8_lossy(&output.stderr);
                let line = stderr.lines().find(|line| !line.trim().is_empty());
                Err(refuse(format!(
                    "{program} does not work: {}",
                    line.map_or_else(|| output.status.to_string(), |line| line.trim().to_owned())
                )))
            }
        }
    }

    /// The text at the end of the system prompt of a locked session. `bdm`
    /// is the program, quoted for `sh`. A helper session cannot start other
    /// sessions. Each turn of the agent includes the text, so keep it short.
    pub fn note(bdm: &str, helper: bool) -> String {
        let work = if helper {
            "When files must change, say so in your result.".to_owned()
        } else {
            format!(
                "For work that changes files, create or select a bead and run bdm start <bead \
                 id>. For a direct change in the project root, ask the operator to unlock this \
                 session (key U in bdm). To pull the project root, run {bdm} pull-root: \
                 the operator approves it in bdm."
            )
        };
        format!(
            "This session is locked: the files in the project root are read-only for you and \
             your commands, except in .beads, .git and .bdm. A write there fails with \
             \"Read-only file system\" or \"Operation not permitted\". Do not work around it. \
             {work}"
        )
    }
}

/// True when this process can make a file in the project root. A `bdm` that
/// an agent runs in a locked session cannot. Only a real write gives a
/// reliable answer on each system, so the test makes a file and removes it.
pub async fn root_is_writable(root: &Path) -> Result<bool> {
    let path = root.join(test_file_name());
    blocking(
        move || match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(_) => {
                std::fs::remove_file(&path).map_err(io_err("delete", &path))?;
                Ok(true)
            }
            Err(err)
                if matches!(
                    err.kind(),
                    ErrorKind::PermissionDenied | ErrorKind::ReadOnlyFilesystem
                ) =>
            {
                Ok(false)
            }
            Err(err) => Err(io_err("create", &path)(err)),
        },
    )
    .await
}

/// Refuses an operation that only the operator can do: `action` says which
/// one, for example `unlock a project session`. An agent in a locked session
/// cannot write in the project root, also when it removes `BDM_SESSION` from
/// its environment. `caller` is the value of `BDM_SESSION`: an agent session
/// is never the operator.
pub async fn check_operator(root: &Path, caller: Option<&str>, action: &'static str) -> Result<()> {
    let reason = match caller {
        Some(caller) => format!("the agent session {caller} runs this command"),
        None if root_is_writable(root).await? => return Ok(()),
        None => format!("{} is read-only for this bdm process", root.display()),
    };
    Err(CoreError::OperatorOnly { action, reason })
}

fn test_file_name() -> String {
    format!("{TEST_FILE}{}", Uuid::new_v4().simple())
}

fn text(path: &Path) -> Result<String> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| CoreError::NonUtf8Path(path.to_path_buf()))
}

/// A string of the Seatbelt profile language.
fn sbpl_string(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    struct Fixture {
        _dir: tempfile::TempDir,
        base: PathBuf,
        input: LockInput,
    }

    impl Fixture {
        /// A project root with a workspace and a `.git` directory.
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let base = fs::canonicalize(dir.path()).unwrap();
            let root = base.join("root");
            fs::create_dir_all(root.join(".beads")).unwrap();
            fs::create_dir_all(root.join(".git")).unwrap();
            let input = LockInput {
                workspace: root.join(".beads"),
                git: Some(git_dirs(&root, &root.join(".git"))),
                worktree_dir: ".bdm/worktrees".into(),
                data_dir: base.join("data"),
                root,
            };
            Self {
                _dir: dir,
                base,
                input,
            }
        }

        fn prepare(&self) -> Result<RootLock> {
            RootLock::prepare(
                LockProgram::Bubblewrap("/usr/bin/bwrap".into()),
                &self.input,
            )
        }

        /// The write paths, relative to the project root.
        fn writable(&self) -> Vec<String> {
            let lock = self.prepare().unwrap();
            let relative = |path: &PathBuf| {
                let path = path.strip_prefix(&self.input.root).unwrap();
                path.to_str().unwrap().to_owned()
            };
            lock.writable.iter().map(relative).collect()
        }
    }

    fn git_dirs(toplevel: &Path, common: &Path) -> GitDirs {
        GitDirs {
            toplevel: toplevel.to_path_buf(),
            common: common.to_path_buf(),
            admin: None,
            hooks: Vec::new(),
            hook_steps: Vec::new(),
        }
    }

    #[test]
    fn the_write_paths_exist_after_the_preparation() {
        let fx = Fixture::new();
        let expected = [".beads", ".beads.gate.lock", ".git", ".bdm"];
        assert_eq!(fx.writable(), expected);
        let root = &fx.input.root;
        assert!(root.join(".beads.gate.lock").is_file());
        let ignore = fs::read_to_string(root.join(".bdm/worktrees/.gitignore")).unwrap();
        assert_eq!(ignore.trim(), "*");
        // The content of the gate lock stays.
        fs::write(root.join(".beads.gate.lock"), "x").unwrap();
        assert_eq!(fx.writable(), expected);
        assert_eq!(fs::read(root.join(".beads.gate.lock")).unwrap(), b"x");
    }

    #[test]
    fn a_project_outside_git_has_only_the_workspace() {
        let mut fx = Fixture::new();
        fx.input.git = None;
        assert_eq!(fx.writable(), [".beads", ".beads.gate.lock"]);
        assert!(!fx.input.root.join(".bdm").exists());
    }

    #[test]
    fn paths_outside_the_project_root_need_no_rule() {
        let mut fx = Fixture::new();
        // A linked worktree with a redirect of the workspace.
        let main = fx.base.join("main");
        fs::create_dir_all(main.join(".git")).unwrap();
        fs::create_dir_all(main.join(".beads")).unwrap();
        fx.input.workspace = main.join(".beads");
        fx.input.git = Some(git_dirs(&fx.input.root, &main.join(".git")));
        fx.input.worktree_dir = fx.base.join("trees");
        assert_eq!(fx.writable(), [".beads"]);
        assert!(!main.join(".beads.gate.lock").exists());
        assert!(!fx.base.join("trees").exists());
    }

    #[test]
    fn a_custom_worktree_directory_a_link_and_the_data_directory_stay_writable() {
        let mut fx = Fixture::new();
        let root = fx.input.root.clone();
        fs::remove_dir(root.join(".beads")).unwrap();
        fs::create_dir_all(root.join("tools/beads")).unwrap();
        std::os::unix::fs::symlink("tools/beads", root.join(".beads")).unwrap();
        fs::create_dir(root.join("data")).unwrap();
        fx.input.worktree_dir = "work/trees".into();
        fx.input.data_dir = root.join("data");
        assert_eq!(
            fx.writable(),
            [
                "tools/beads",
                ".beads.gate.lock",
                ".git",
                "work/trees",
                "data"
            ]
        );
    }

    #[test]
    fn a_write_path_that_contains_the_project_root_is_an_error() {
        let mut fx = Fixture::new();
        fx.input.workspace = fx.input.root.clone();
        let err = fx.prepare().unwrap_err().to_string();
        assert!(err.contains("contains the project root"), "{err}");
        assert!(err.contains("bdm start --project --unlock"), "{err}");
    }

    #[test]
    fn the_command_lines_of_the_two_systems() {
        let mut lock = RootLock {
            program: LockProgram::Bubblewrap("/usr/bin/bwrap".into()),
            root: "/r".into(),
            writable: vec!["/r/.beads".into(), "/r/.git".into()],
        };
        assert_eq!(
            lock.argv().unwrap().join(" "),
            "/usr/bin/bwrap --dev-bind / / --ro-bind /r /r --bind /r/.beads /r/.beads \
             --bind /r/.git /r/.git --die-with-parent"
        );
        lock.program = LockProgram::Seatbelt(SEATBELT.into());
        assert_eq!(
            lock.argv().unwrap(),
            [
                "/usr/bin/sandbox-exec",
                "-p",
                "(version 1)(allow default)(deny file-write* (subpath \"/r\"))\
                 (allow file-write* (subpath \"/r/.beads\") (subpath \"/r/.git\"))",
            ]
        );
        lock.root = r#"/a "b" \c (d)"#.into();
        lock.writable.clear();
        assert_eq!(
            lock.argv().unwrap()[2],
            r#"(version 1)(allow default)(deny file-write* (subpath "/a \"b\" \\c (d)"))"#
        );
    }

    #[test]
    fn the_program_of_each_system() {
        let dir = tempfile::tempdir().unwrap();
        let search = dir.path().as_os_str();
        let missing = LockProgram::find_on("linux", Some(search)).unwrap_err();
        assert_eq!(missing, "bwrap (bubblewrap) is not installed");
        let bwrap = dir.path().join("bwrap");
        fs::write(&bwrap, "").unwrap();
        let found = LockProgram::find_on("linux", Some(search));
        assert_eq!(found, Ok(LockProgram::Bubblewrap(bwrap)));
        let other = LockProgram::find_on("freebsd", Some(search)).unwrap_err();
        assert_eq!(other, "bdm has no outer sandbox for freebsd");
    }

    fn script(dir: &Path, body: &str) -> LockProgram {
        let path = dir.join("fake-bwrap");
        beadmux_testutil::write_executable(&path, &format!("#!/bin/sh\n{body}\n"));
        LockProgram::Bubblewrap(path)
    }

    #[tokio::test]
    async fn a_program_that_makes_no_limit_or_does_not_work_fails_the_test() {
        let fx = Fixture::new();
        let mut lock = fx.prepare().unwrap();
        let run = r#"while [ "$1" != /bin/sh ]; do shift; done; exec "$@""#;
        for (body, expected) in [
            (run, "could write in"),
            ("exit 4", "could not write in the workspace"),
            (
                "echo 'bwrap: No permissions' >&2; exit 1",
                "does not work: bwrap: No permissions",
            ),
        ] {
            lock.program = script(&fx.base, body);
            let err = lock.test().await.unwrap_err().to_string();
            assert!(err.contains(expected), "{err}");
        }
        lock.program = LockProgram::Bubblewrap(fx.base.join("missing"));
        let err = lock.test().await.unwrap_err().to_string();
        assert!(err.contains("does not start"), "{err}");
        // The write test leaves no file.
        let left = fs::read_dir(&fx.input.root).unwrap();
        let test_file = |name: String| name.starts_with(TEST_FILE);
        assert!(
            !left
                .flatten()
                .any(|e| test_file(e.file_name().into_string().unwrap()))
        );
    }

    #[tokio::test]
    async fn only_a_process_that_can_write_in_the_root_is_the_operator() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        check_operator(root, None, "unlock").await.unwrap();
        let err = check_operator(root, Some("bdm-root-x"), "unlock")
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("the agent session bdm-root-x"),
            "{err}"
        );
        // A mode without the write permission replaces the read-only mount.
        fs::set_permissions(root, fs::Permissions::from_mode(0o555)).unwrap();
        if root_is_writable(root).await.unwrap() {
            eprintln!("SKIPPED: this user can write in each directory (root)");
        } else {
            let err = check_operator(root, None, "unlock").await.unwrap_err();
            assert!(
                err.to_string().contains("is read-only for this bdm"),
                "{err}"
            );
        }
        fs::set_permissions(root, fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// The real sandbox program of this system.
    #[tokio::test]
    async fn the_real_program_blocks_the_root_and_keeps_the_write_paths() {
        let program = match LockProgram::find() {
            Ok(program) => program,
            Err(reason) => return eprintln!("SKIPPED: {reason}"),
        };
        let args: &[&str] = match &program {
            LockProgram::Bubblewrap(_) => &["--dev-bind", "/", "/", "true"],
            LockProgram::Seatbelt(_) => &["-p", "(version 1)(allow default)", "true"],
        };
        let plain = std::process::Command::new(program.path())
            .args(args)
            .output()
            .unwrap();
        if !plain.status.success() {
            let stderr = String::from_utf8_lossy(&plain.stderr);
            return eprintln!("SKIPPED: the sandbox program cannot work here: {stderr}");
        }
        let fx = Fixture::new();
        let lock = RootLock::prepare(program, &fx.input).unwrap();
        lock.test().await.unwrap();
        let argv = lock.argv().unwrap();
        let script = "echo x > f; for d in .beads .git .bdm; do echo x > $d/t || exit 9; done; \
                      echo x > ../outside";
        let output = std::process::Command::new(&argv[0])
            .args(&argv[1..])
            .args(["/bin/sh", "-c", script])
            .current_dir(&fx.input.root)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert!(!fx.input.root.join("f").exists());
        assert!(fx.input.root.join(".git/t").exists());
        assert!(fx.base.join("outside").exists());
    }
}

//! Terminals in the project root and in the worktrees (ARCHITECTURE 8.14).
//!
//! A terminal is a shell session for the user in the tmux server of `bdm`.
//! It has a row in the tree of the TUI, below the bead of its worktree or
//! in the project section, and it stays when the user leaves it or quits
//! `bdm`. `T` in the TUI starts one in a directory: the project root, or a
//! worktree from `git worktree list`. [`WindowMode`] opens a directory in a
//! window outside `bdm` instead: a new window in the tmux of the user, or
//! the program of `ui.terminal_command`.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use beadmux_tmux::OuterTmux;
use chrono::{DateTime, Utc};
use tokio::process::Command;

use crate::Result;
use crate::agent::title::{custom_name, session_title};
use crate::config::UiConfig;
use crate::error::CoreError;
use crate::fsutil::blocking;
use crate::paths::{canonical_path, workspace_hash};
use crate::worktree::{self, Listed};

/// The start of each shell session name. It is not `bdm-`, so a shell
/// session never gets the name of an agent session.
pub const SHELL_SESSION_PREFIX: &str = "bdmsh-";

/// The text in an element of `ui.terminal_command` that becomes the
/// directory of the terminal.
pub const DIR_PLACEHOLDER: &str = "{dir}";

/// The most characters of the directory name in a shell session name.
const SHELL_NAME_MAX: usize = 40;

/// The number of hex characters of the path hash in a shell session name.
const SHELL_HASH_LEN: usize = 8;

/// The wait for an early exit of the terminal command. A program that runs
/// longer is the terminal window itself.
const COMMAND_WAIT: Duration = Duration::from_secs(2);

/// A directory for a terminal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalDir {
    pub path: PathBuf,
    /// The branch of the directory. `None` for a detached `HEAD` and
    /// outside git.
    pub branch: Option<String>,
    /// True for the project root. The other directories are worktrees.
    pub root: bool,
}

impl TerminalDir {
    /// The project root, without its branch.
    pub fn root(project_root: &Path) -> Self {
        Self {
            path: project_root.to_path_buf(),
            branch: None,
            root: true,
        }
    }

    /// The last part of the path. For a worktree of `bdm`, it is the name of
    /// the session that `bdm` made the worktree for.
    pub fn name(&self) -> String {
        dir_name(&self.path)
    }
}

/// A terminal of the workspace: a shell session in the tmux server of
/// `bdm` with the user option `@bdm_terminal`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalView {
    /// The tmux session name, for example `bdmsh-bdm-x_1-3f9a0c12-2`.
    pub name: String,
    /// The directory where the shell started.
    pub dir: PathBuf,
    /// The bead of the agent session whose worktree was `dir` at the
    /// start. `None` for the project root and for other directories.
    pub bead_id: Option<String>,
    /// The start time of the session.
    pub created_at: DateTime<Utc>,
    /// The name of the program in the foreground of the pane, for example
    /// `zsh` or `node`.
    pub command: Option<String>,
    /// The pane title that the program set, without control characters.
    /// `None` when it is empty or the same as `command`.
    pub title: Option<String>,
    /// The name that the operator gave the terminal (`E` in the TUI), from
    /// the user option `@bdm_custom_name`, without control characters.
    pub custom_name: Option<String>,
    /// A tmux client is attached to the session.
    pub attached: bool,
}

impl TerminalView {
    /// The text of the terminal row: the custom name, else the default
    /// label.
    pub fn label(&self) -> &str {
        self.custom_name
            .as_deref()
            .unwrap_or_else(|| self.default_label())
    }

    /// The label without a custom name: the pane title, else the program
    /// name, else `shell`.
    pub fn default_label(&self) -> &str {
        self.title
            .as_deref()
            .or(self.command.as_deref())
            .unwrap_or("shell")
    }

    /// The last part of the directory.
    pub fn dir_name(&self) -> String {
        dir_name(&self.dir)
    }

    /// The view of a shell session from its tmux data. `command` and
    /// `title` are text from the programs in the pane.
    pub(crate) fn from_tmux(data: TmuxTerminal<'_>) -> Self {
        let command = data.command.and_then(|command| session_title(command, &[]));
        let title = data.title.and_then(|title| {
            let names: Vec<&str> = command.iter().map(String::as_str).collect();
            session_title(title, &names)
        });
        Self {
            name: data.name.to_owned(),
            dir: PathBuf::from(data.dir),
            bead_id: data.bead.map(str::to_owned),
            created_at: DateTime::from_timestamp(data.created.unwrap_or(0), 0).unwrap_or_default(),
            command,
            title,
            custom_name: data.custom_name.and_then(custom_name),
            attached: data.attached,
        }
    }
}

/// The tmux data of one shell session, for [`TerminalView::from_tmux`].
pub(crate) struct TmuxTerminal<'a> {
    pub name: &'a str,
    pub dir: &'a str,
    pub bead: Option<&'a str>,
    pub created: Option<i64>,
    pub command: Option<&'a str>,
    pub title: Option<&'a str>,
    pub custom_name: Option<&'a str>,
    pub attached: bool,
}

/// How `bdm` opens a terminal window outside its own tmux server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowMode {
    /// A new window in the tmux of the user, because `bdm` runs inside tmux.
    OuterTmux(OuterTmux),
    /// The program of the setting `ui.terminal_command`, with its arguments.
    Command(Vec<String>),
}

impl WindowMode {
    /// The mode of this process: inside tmux a new tmux window, else the
    /// setting `ui.terminal_command`. `None` when neither is available.
    pub fn detect(ui: &UiConfig) -> Option<Self> {
        Self::select(OuterTmux::from_env(), &ui.terminal_command)
    }

    /// The mode for the tmux of the user `outer`, if any, and the setting
    /// `ui.terminal_command`.
    pub fn select(outer: Option<OuterTmux>, command: &[String]) -> Option<Self> {
        match outer {
            Some(outer) => Some(Self::OuterTmux(outer)),
            None if command.is_empty() => None,
            None => Some(Self::Command(command.to_vec())),
        }
    }

    /// What opens the window, for the TUI.
    pub fn label(&self) -> &'static str {
        match self {
            Self::OuterTmux(_) => "a new tmux window",
            Self::Command(_) => "ui.terminal_command",
        }
    }
}

/// The directories for a terminal: the project root first, then the other
/// worktrees of the repository by name. A worktree that git lists, but that
/// does not exist, is not in the list. Outside a git repository, the list
/// has only the project root.
pub async fn list_dirs(project_root: &Path) -> Result<Vec<TerminalDir>> {
    let root = project_root.to_path_buf();
    let root = blocking(move || Ok(canonical_path(&root))).await?;
    let listed = match worktree::list_for_state(&root).await {
        Ok(listed) => listed,
        Err(CoreError::Git { message, .. }) if message.contains("not a git repository") => {
            return Ok(vec![TerminalDir::root(&root)]);
        }
        Err(err) => return Err(err),
    };
    let mut dirs = dirs_from(&root, listed);
    blocking(move || {
        dirs.retain(|dir| dir.root || dir.path.is_dir());
        Ok(dirs)
    })
    .await
}

/// The directory list of [`list_dirs`] from the entries of
/// `git worktree list`. The worktree that contains the project root gives
/// the branch of the project root, and is not in the list itself.
fn dirs_from(project_root: &Path, listed: Vec<Listed>) -> Vec<TerminalDir> {
    let home = listed
        .iter()
        .filter(|entry| project_root.starts_with(&entry.path))
        .max_by_key(|entry| entry.path.components().count())
        .cloned();
    let mut trees: Vec<TerminalDir> = listed
        .into_iter()
        .filter(|entry| home.as_ref().is_none_or(|home| home.path != entry.path))
        .map(|entry| TerminalDir {
            path: entry.path,
            branch: entry.branch,
            root: false,
        })
        .collect();
    trees.sort_by_cached_key(|tree| (tree.name(), tree.path.clone()));
    let root = TerminalDir {
        branch: home.and_then(|home| home.branch),
        ..TerminalDir::root(project_root)
    };
    std::iter::once(root).chain(trees).collect()
}

/// The names for a new shell session in `dir`, in the order to try:
/// [`SHELL_SESSION_PREFIX`], the directory name and a hash of the path,
/// then the same name with `-2`, `-3` and so on. The hash keeps two
/// directories with the same name apart, also of two projects. Each
/// character that is not an ASCII letter, a digit, `-` or `_` becomes `_`.
pub fn shell_session_names(dir: &Path) -> impl Iterator<Item = String> {
    let base = shell_session_name(dir);
    std::iter::once(base.clone()).chain((2u32..).map(move |n| format!("{base}-{n}")))
}

/// The first name of [`shell_session_names`].
fn shell_session_name(dir: &Path) -> String {
    let name: String = dir
        .file_name()
        .map(|name| name.to_string_lossy())
        .unwrap_or_default()
        .chars()
        .take(SHELL_NAME_MAX)
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let hash = &workspace_hash(dir)[..SHELL_HASH_LEN];
    if name.is_empty() {
        format!("{SHELL_SESSION_PREFIX}{hash}")
    } else {
        format!("{SHELL_SESSION_PREFIX}{name}-{hash}")
    }
}

/// The argv of the setting `ui.terminal_command` for the directory `dir`:
/// each [`DIR_PLACEHOLDER`] in an element becomes `dir`.
pub fn command_argv(command: &[String], dir: &str) -> Vec<String> {
    command
        .iter()
        .map(|arg| arg.replace(DIR_PLACEHOLDER, dir))
        .collect()
}

/// Starts the program of `command` in `dir`, with the argv of
/// [`command_argv`]. The program runs in its own process group, without
/// stdin and output, so it stays when `bdm` exits. An exit with an error in
/// the first [`COMMAND_WAIT`] is an error. A program that runs longer is
/// the terminal window: `bdm` does not wait for it.
pub async fn run_command(command: &[String], dir: &Path) -> Result<()> {
    let text = dir
        .to_str()
        .ok_or_else(|| CoreError::NonUtf8Path(dir.to_path_buf()))?;
    let argv = command_argv(command, text);
    let Some((program, args)) = argv.split_first() else {
        return Err(CoreError::TerminalCommand {
            program: String::new(),
            reason: "is empty".to_owned(),
        });
    };
    let error = |reason: String| CoreError::TerminalCommand {
        program: program.clone(),
        reason,
    };
    let mut child = Command::new(program)
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map_err(|err| error(format!("cannot start: {err}")))?;
    match tokio::time::timeout(COMMAND_WAIT, child.wait()).await {
        Ok(Ok(status)) if status.success() => Ok(()),
        Ok(Ok(status)) => Err(error(match status.code() {
            Some(code) => format!("exited with status {code}"),
            None => "stopped on a signal".to_owned(),
        })),
        Ok(Err(err)) => Err(error(format!("cannot wait for the program: {err}"))),
        // tokio reaps the process after its exit.
        Err(_) => Ok(()),
    }
}

/// The last part of `path`, else the full path.
pub(crate) fn dir_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listed(path: &str, branch: Option<&str>) -> Listed {
        Listed {
            path: PathBuf::from(path),
            branch: branch.map(str::to_owned),
        }
    }

    fn dir(path: &str, branch: Option<&str>, root: bool) -> TerminalDir {
        TerminalDir {
            path: PathBuf::from(path),
            branch: branch.map(str::to_owned),
            root,
        }
    }

    #[test]
    fn the_project_root_comes_first_with_the_branch_of_its_worktree() {
        let entries = vec![
            listed("/r", Some("main")),
            listed("/r/.bdm/worktrees/bdm-x_2", Some("bead/x.2")),
            listed("/r/.bdm/worktrees/bdm-x_1", None),
            listed("/elsewhere/tree", Some("feature")),
        ];
        assert_eq!(
            dirs_from(Path::new("/r"), entries),
            vec![
                dir("/r", Some("main"), true),
                dir("/r/.bdm/worktrees/bdm-x_1", None, false),
                dir("/r/.bdm/worktrees/bdm-x_2", Some("bead/x.2"), false),
                dir("/elsewhere/tree", Some("feature"), false),
            ]
        );
    }

    #[test]
    fn a_project_root_below_the_top_level_keeps_the_branch_of_the_top_level() {
        let entries = vec![listed("/r", Some("main")), listed("/r-tree", Some("b"))];
        assert_eq!(
            dirs_from(Path::new("/r/app"), entries),
            vec![
                dir("/r/app", Some("main"), true),
                dir("/r-tree", Some("b"), false)
            ]
        );
        assert_eq!(
            dirs_from(Path::new("/r/app"), Vec::new()),
            vec![dir("/r/app", None, true)]
        );
    }

    #[test]
    fn mode_prefers_the_tmux_of_the_user_then_the_terminal_command() {
        let command = vec!["open".to_owned(), "{dir}".to_owned()];
        let outer = OuterTmux::new("/tmp/tmux-1/default,1,0".into(), None);
        assert_eq!(
            WindowMode::select(Some(outer.clone()), &command),
            Some(WindowMode::OuterTmux(outer))
        );
        assert_eq!(
            WindowMode::select(None, &command),
            Some(WindowMode::Command(command.clone()))
        );
        assert_eq!(WindowMode::select(None, &[]), None);
    }

    #[test]
    fn shell_session_names_are_valid_stable_and_different_for_each_path() {
        let a = shell_session_name(Path::new("/a/my app.v2"));
        let b = shell_session_name(Path::new("/b/my app.v2"));
        assert!(a.starts_with("bdmsh-my_app_v2-"), "{a}");
        assert_eq!(a.len(), "bdmsh-my_app_v2-".len() + SHELL_HASH_LEN);
        assert_ne!(a, b);
        assert_eq!(a, shell_session_name(Path::new("/a/my app.v2")));
        let root = shell_session_name(Path::new("/"));
        assert_eq!(root.len(), SHELL_SESSION_PREFIX.len() + SHELL_HASH_LEN);
        let long = shell_session_name(&Path::new("/x").join("é".repeat(100)));
        let names: Vec<String> = shell_session_names(Path::new("/a/my app.v2"))
            .take(3)
            .collect();
        assert_eq!(names, [a.clone(), format!("{a}-2"), format!("{a}-3")]);
        for name in [a, root, long].into_iter().chain(names) {
            assert!(crate::is_valid_session_name(&name), "{name}");
            assert!(!name.starts_with("bdm-"), "{name}");
        }
    }

    #[test]
    fn a_terminal_view_cleans_the_program_texts() {
        let data = |command, title| TmuxTerminal {
            name: "bdmsh-x-1",
            dir: "/w/x",
            bead: Some("x.1"),
            created: Some(1_764_842_400),
            command,
            title,
            custom_name: None,
            attached: false,
        };
        let view = TerminalView::from_tmux(data(Some("node"), Some("npm run\tdev")));
        assert_eq!(view.dir, PathBuf::from("/w/x"));
        assert_eq!(view.bead_id.as_deref(), Some("x.1"));
        assert_eq!(view.created_at.timestamp(), 1_764_842_400);
        assert_eq!(view.label(), "npm run dev");
        assert_eq!(view.dir_name(), "x");
        let view = TerminalView::from_tmux(data(Some("zsh"), Some("zsh")));
        assert_eq!((view.title.as_deref(), view.label()), (None, "zsh"));
        let view = TerminalView::from_tmux(data(Some("a\u{1b}b"), None));
        assert_eq!(view.label(), "a b");
        assert_eq!(TerminalView::from_tmux(data(None, None)).label(), "shell");
        let named = |name| {
            TerminalView::from_tmux(TmuxTerminal {
                custom_name: Some(name),
                ..data(Some("node"), None)
            })
        };
        let view = named(" Web\u{1b}server ");
        assert_eq!(view.custom_name.as_deref(), Some("Web server"));
        assert_eq!((view.label(), view.default_label()), ("Web server", "node"));
        let view = named(" \t");
        assert_eq!((view.custom_name.as_deref(), view.label()), (None, "node"));
    }

    #[test]
    fn command_argv_puts_the_directory_in_each_placeholder() {
        let command: Vec<String> = ["wezterm", "start", "--cwd", "{dir}", "--class={dir}x"]
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        assert_eq!(
            command_argv(&command, "/p/a b"),
            ["wezterm", "start", "--cwd", "/p/a b", "--class=/p/a bx"]
        );
    }

    #[tokio::test]
    async fn run_command_reports_an_early_failure_and_runs_in_the_directory() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().canonicalize().unwrap();
        let marker = path.join("ran");
        let command: Vec<String> = [
            "sh",
            "-c",
            "pwd > ran; test \"$1\" = \"$(pwd)\"",
            "sh",
            "{dir}",
        ]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
        run_command(&command, &path).await.unwrap();
        let written = std::fs::read_to_string(&marker).unwrap();
        assert_eq!(written.trim(), path.to_str().unwrap());

        let failing = vec!["sh".to_owned(), "-c".to_owned(), "exit 3".to_owned()];
        let err = run_command(&failing, &path).await.unwrap_err();
        assert_eq!(
            err.to_string(),
            "the terminal command \"sh\" exited with status 3"
        );
        let missing = vec!["/nonexistent/bdm-terminal".to_owned()];
        let err = run_command(&missing, &path).await.unwrap_err();
        assert!(err.to_string().contains("cannot start"), "{err}");
    }

    #[tokio::test]
    async fn run_command_does_not_wait_for_a_program_that_stays() {
        let dir = tempfile::tempdir().unwrap();
        let command = vec!["sleep".to_owned(), "4".to_owned()];
        let started = std::time::Instant::now();
        run_command(&command, dir.path()).await.unwrap();
        assert!(started.elapsed() < COMMAND_WAIT + Duration::from_secs(2));
    }

    /// Runs git in `dir`. The test fails when git fails.
    fn git(dir: &Path, args: &[&str]) {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.email=test@example.com", "-c", "user.name=test"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[tokio::test]
    async fn list_dirs_gives_the_worktrees_that_exist() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let root = base.join("project");
        std::fs::create_dir(&root).unwrap();
        git(&root, &["init", "-q", "-b", "main"]);
        git(&root, &["commit", "-q", "--allow-empty", "-m", "first"]);
        let tree = root.join(".bdm/worktrees/bdm-x_1");
        let other = base.join("other");
        let gone = base.join("gone");
        for (path, branch) in [(&tree, "bead/x.1"), (&other, "side"), (&gone, "gone")] {
            let path = path.to_str().unwrap();
            git(&root, &["worktree", "add", "-q", "-b", branch, path]);
        }
        std::fs::remove_dir_all(&gone).unwrap();
        let dirs = list_dirs(&root).await.unwrap();
        let shown: Vec<(&Path, Option<&str>, bool)> = dirs
            .iter()
            .map(|d| (d.path.as_path(), d.branch.as_deref(), d.root))
            .collect();
        assert_eq!(
            shown,
            vec![
                (root.as_path(), Some("main"), true),
                (tree.as_path(), Some("bead/x.1"), false),
                (other.as_path(), Some("side"), false),
            ]
        );
        assert_eq!(dirs[1].name(), "bdm-x_1");
    }

    #[tokio::test]
    async fn list_dirs_outside_git_gives_only_the_project_root() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        assert_eq!(
            list_dirs(&root).await.unwrap(),
            vec![TerminalDir::root(&root)]
        );
    }
}

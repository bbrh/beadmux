//! The clone of each project in the VM (ARCHITECTURE 8.16).
//!
//! The VM has a bare repository for each project:
//! `/home/agent/projects/<project key>/repo.git`. The host has the git remote
//! `bdm-vm` with the URL of this repository. The host pushes the base branch
//! to the VM and fetches `refs/heads/bead/*` from the VM to
//! `refs/remotes/bdm-vm/bead/*`. The firewall of the VM blocks connections
//! from the VM to the host, so each push and fetch starts on the host.
//!
//! A fetch always checks each object (`transfer.fsckObjects` and
//! `fetch.fsckObjects`). A fetch runs no code of the VM on the host: git on
//! the host reads only the configuration of the host repository.

use std::ffi::{OsStr, OsString};
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use super::quote::sh_quote;
use super::{VmError, VmFiles};
use crate::fsutil::blocking;
use crate::paths::{canonical_path, workspace_hash};
use crate::worktree::{self, BRANCH_PREFIX, GIT_REPO_ENV};

/// The name of the git remote of the VM in the host repository.
pub const REMOTE: &str = "bdm-vm";

/// The directory of the projects in the VM.
pub const PROJECTS_DIR: &str = "/home/agent/projects";

/// The program that connects to the VM.
const SSH: &str = "ssh";

/// The most characters of the name part of a project key.
const SLUG_MAX: usize = 32;

/// The time limit of the repository setup in the VM and of a `git config`.
const SETUP_TIMEOUT: Duration = Duration::from_secs(60);

/// The time limit of a push or a fetch. The first push sends the full
/// history of the project.
const TRANSFER_TIMEOUT: Duration = Duration::from_secs(600);

/// The directories of one project in the VM. The project key is the name of
/// the main worktree directory as a slug, then the hash of the canonical
/// common git directory: for example `beadmux-0123456789abcdef`. It contains
/// only `a`-`z`, `0`-`9`, `_` and `-`, so it is one safe path element.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmProject {
    key: String,
}

impl VmProject {
    /// The project of the git repository of `project_root`. All worktrees
    /// of one repository give the same project, because they share the
    /// remotes. Outside a git repository, the result is
    /// [`crate::CoreError::NotGitRepository`].
    pub async fn of(project_root: &Path) -> Result<Self, VmError> {
        worktree::toplevel(project_root).await?;
        let common = worktree::common_dir(project_root).await?;
        let common = blocking(move || Ok(canonical_path(&common))).await?;
        Ok(Self::from_common_dir(&common))
    }

    /// The project of the canonical common git directory `common`: the
    /// `.git` directory of the main worktree, or a bare repository.
    pub fn from_common_dir(common: &Path) -> Self {
        let name = match common.file_name() {
            Some(name) if name == OsStr::new(".git") => common.parent().and_then(Path::file_name),
            name => name,
        };
        let name = name.map(OsStr::to_string_lossy).unwrap_or_default();
        let name = name.strip_suffix(".git").unwrap_or(&name);
        Self {
            key: format!("{}-{}", slug(name), workspace_hash(common)),
        }
    }

    /// The project key.
    pub fn key(&self) -> &str {
        &self.key
    }

    /// `/home/agent/projects/<key>`.
    pub fn dir(&self) -> String {
        format!("{PROJECTS_DIR}/{}", self.key)
    }

    /// `/home/agent/projects/<key>/repo.git`, the bare repository.
    pub fn repo(&self) -> String {
        format!("{}/repo.git", self.dir())
    }

    /// `/home/agent/projects/<key>/worktrees`, the directory of the
    /// worktrees of the sessions in the VM.
    pub fn worktrees(&self) -> String {
        format!("{}/worktrees", self.dir())
    }
}

/// A slug of a directory name: lowercase ASCII letters, digits and `_`,
/// with one `-` for each run of other characters. At most [`SLUG_MAX`]
/// characters. An empty slug is `project`.
fn slug(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars().map(|c| c.to_ascii_lowercase()) {
        if out.len() >= SLUG_MAX {
            break;
        }
        if c.is_ascii_alphanumeric() || c == '_' {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    match out.trim_end_matches('-') {
        "" => "project".to_owned(),
        slug => slug.to_owned(),
    }
}

/// A remote-tracking branch of a bead branch of the VM after a fetch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BeadRef {
    /// The branch in the VM, for example `bead/bdd-12`. The host has it as
    /// `refs/remotes/bdm-vm/<branch>`. An agent selects the name, so show
    /// it only without control characters.
    pub branch: String,
    /// The commit hash.
    pub commit: String,
}

/// The bare repository of a project in the VM, and how git reaches it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmRemote {
    /// The URL for git.
    url: OsString,
    /// The value of `GIT_SSH_COMMAND`. `None` for a local repository.
    ssh_command: Option<String>,
    /// The command that makes the bare repository.
    init_program: OsString,
    init_args: Vec<OsString>,
}

impl VmRemote {
    /// The repository of `project` in the VM of `files`, through the ssh
    /// config of the user `agent`. The URL is
    /// `ssh://<vm name>/home/agent/projects/<key>/repo.git`, and the host
    /// alias of the ssh config is the VM name.
    pub fn ssh(files: &VmFiles, project: &VmProject) -> Result<Self, VmError> {
        let config = files.ssh_config();
        let ssh_command = git_ssh_command(&config)?;
        let host = files.name();
        Ok(Self {
            url: format!("ssh://{host}{}", project.repo()).into(),
            ssh_command: Some(ssh_command),
            init_program: SSH.into(),
            init_args: vec![
                "-F".into(),
                config.into_os_string(),
                "--".into(),
                host.into(),
                init_script(project).into(),
            ],
        })
    }

    /// A bare repository on the host at the absolute path `path`, in place
    /// of the VM. The tests use it. git runs no ssh for it.
    pub fn local(path: &Path) -> Self {
        Self {
            url: path.as_os_str().to_owned(),
            ssh_command: None,
            init_program: "git".into(),
            init_args: vec![
                "init".into(),
                "--bare".into(),
                "--quiet".into(),
                path.as_os_str().to_owned(),
            ],
        }
    }

    /// The URL of the repository.
    pub fn url(&self) -> &OsStr {
        &self.url
    }

    fn url_text(&self) -> String {
        self.url.to_string_lossy().into_owned()
    }

    /// Makes the bare repository when it does not exist, and sets the
    /// remote `bdm-vm` of the repository of `project_root`: its URL, the
    /// fetch refspec of the bead branches, no tags, and `skipFetchAll`. It
    /// can run again.
    pub async fn ensure(&self, project_root: &Path) -> Result<(), VmError> {
        let action = || format!("make the repository {} in the VM", self.url_text());
        run(
            &self.init_program,
            &self.init_args,
            &[],
            None,
            SETUP_TIMEOUT,
        )
        .await
        .map_err(|message| VmError::Git {
            action: action(),
            message,
        })?;
        let key = |name: &str| format!("remote.{REMOTE}.{name}");
        let settings: [(String, OsString); 4] = [
            (key("url"), self.url.clone()),
            (key("fetch"), bead_refspec().into()),
            (key("tagOpt"), "--no-tags".into()),
            (key("skipFetchAll"), "true".into()),
        ];
        for (name, value) in settings {
            let args = vec!["config".into(), "--replace-all".into(), name.into(), value];
            git(project_root, &args, &[], SETUP_TIMEOUT)
                .await
                .map_err(|message| VmError::Git {
                    action: format!("set the git remote {REMOTE}"),
                    message,
                })?;
        }
        Ok(())
    }

    /// Pushes the base branch of the repository of `project_root` to the
    /// same branch in the VM, with `--force`: only the host writes the base
    /// branch in the VM. The push runs no hook of the host (`--no-verify`)
    /// and sends no tags and no submodules.
    pub async fn push_base(&self, project_root: &Path, base: &str) -> Result<(), VmError> {
        if !plain_branch(base) {
            return Err(VmError::BaseBranch(base.to_owned()));
        }
        let args = vec![
            "push".into(),
            "--force".into(),
            "--no-verify".into(),
            "--no-signed".into(),
            "--no-follow-tags".into(),
            "--recurse-submodules=no".into(),
            self.url.clone(),
            format!("refs/heads/{base}:refs/heads/{base}").into(),
        ];
        git(project_root, &args, &self.env(), TRANSFER_TIMEOUT)
            .await
            .map_err(|message| VmError::Git {
                action: format!("push the base branch {base} to {}", self.url_text()),
                message,
            })?;
        Ok(())
    }

    /// Fetches `refs/heads/bead/*` of the VM to `refs/remotes/bdm-vm/bead/*`
    /// of the repository of `project_root`, and returns all these
    /// remote-tracking branches. git checks each object
    /// (`transfer.fsckObjects` and `fetch.fsckObjects`), so a broken or
    /// malformed object stops the fetch with [`VmError::BrokenObject`]. The
    /// fetch takes no tags, does not prune, and does not go into
    /// submodules.
    pub async fn fetch_beads(&self, project_root: &Path) -> Result<Vec<BeadRef>, VmError> {
        let args = vec![
            "-c".into(),
            "transfer.fsckObjects=true".into(),
            // A `fetch.fsckObjects = false` of the host would win over
            // `transfer.fsckObjects`.
            "-c".into(),
            "fetch.fsckObjects=true".into(),
            "fetch".into(),
            "--no-tags".into(),
            "--no-prune".into(),
            "--no-recurse-submodules".into(),
            self.url.clone(),
            bead_refspec().into(),
        ];
        git(project_root, &args, &self.env(), TRANSFER_TIMEOUT)
            .await
            .map_err(|message| match message.contains("fsck") {
                true => VmError::BrokenObject {
                    url: self.url_text(),
                    message,
                },
                false => VmError::Git {
                    action: format!("fetch the bead branches from {}", self.url_text()),
                    message,
                },
            })?;
        let prefix = format!("refs/remotes/{REMOTE}/");
        let args = vec![
            "for-each-ref".into(),
            "--format=%(objectname) %(refname)".into(),
            format!("{prefix}{BRANCH_PREFIX}").into(),
        ];
        let text = git(project_root, &args, &[], SETUP_TIMEOUT)
            .await
            .map_err(|message| VmError::Git {
                action: format!("list the branches of {REMOTE}"),
                message,
            })?;
        Ok(text
            .lines()
            .filter_map(|line| {
                let (commit, name) = line.split_once(' ')?;
                Some(BeadRef {
                    branch: name.strip_prefix(&prefix)?.to_owned(),
                    commit: commit.to_owned(),
                })
            })
            .collect())
    }

    /// The environment of a push and a fetch: the ssh command of `bdm`.
    fn env(&self) -> Vec<(&'static str, &str)> {
        match &self.ssh_command {
            Some(command) => vec![
                ("GIT_SSH_COMMAND", command.as_str()),
                ("GIT_SSH_VARIANT", "ssh"),
            ],
            None => Vec::new(),
        }
    }
}

/// `+refs/heads/bead/*:refs/remotes/bdm-vm/bead/*`.
fn bead_refspec() -> String {
    format!("+refs/heads/{BRANCH_PREFIX}*:refs/remotes/{REMOTE}/{BRANCH_PREFIX}*")
}

/// The value of `GIT_SSH_COMMAND`: `ssh -F '<ssh config>'`. git gives this
/// value to `sh`, so the path is a shell word in single quotes. A path that
/// is relative, not UTF-8 or with a control character is an error.
fn git_ssh_command(config: &Path) -> Result<String, VmError> {
    let bad = |reason: &str| VmError::SshCommandPath {
        path: config.to_path_buf(),
        reason: reason.to_owned(),
    };
    let text = config
        .to_str()
        .ok_or_else(|| bad("it is not valid UTF-8"))?;
    if !config.is_absolute() {
        return Err(bad("it is not absolute"));
    }
    if text.chars().any(char::is_control) {
        return Err(bad("it has a control character"));
    }
    Ok(format!("{SSH} -F {}", sh_quote(text)))
}

/// The remote command of ssh that makes the bare repository of `project`
/// when it does not exist. The shell of `agent` in the VM runs it. The
/// paths come only from the project key.
fn init_script(project: &VmProject) -> String {
    let dir = sh_quote(&project.dir());
    let repo = sh_quote(&project.repo());
    format!(
        "set -eu\numask 077\nmkdir -p {dir}\n\
         if [ ! -d {repo} ]; then git init --bare --quiet {repo}; fi\n"
    )
}

/// True for a branch name that gives a plain refspec: not empty, no `-` at
/// the start, and none of `:`, `*`, `?`, `[`, `\`, `^`, `~`, a space or a
/// control character. git checks the other rules of a branch name.
fn plain_branch(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && !name.chars().any(|c| {
            c.is_control()
                || c.is_whitespace()
                || matches!(c, ':' | '*' | '?' | '[' | '\\' | '^' | '~')
        })
}

/// Runs `git -C <dir> <args>` and returns its standard output.
async fn git(
    dir: &Path,
    args: &[OsString],
    env: &[(&str, &str)],
    timeout: Duration,
) -> Result<String, String> {
    let mut all: Vec<OsString> = vec!["-C".into(), dir.as_os_str().to_owned()];
    all.extend_from_slice(args);
    run(OsStr::new("git"), &all, env, None, timeout).await
}

/// Runs a command with argv elements and returns its standard output. The
/// command reads `input` on its standard input, else no input. The error is
/// the error output without control characters. git gets the C locale, so
/// its messages are in English.
pub(super) async fn run(
    program: &OsStr,
    args: &[OsString],
    env: &[(&str, &str)],
    input: Option<&[u8]>,
    timeout: Duration,
) -> Result<String, String> {
    use tokio::io::AsyncWriteExt as _;
    let mut command = tokio::process::Command::new(program);
    command
        .args(args)
        .env("LC_ALL", "C")
        .envs(env.iter().copied())
        .stdin(match input {
            Some(_) => Stdio::piped(),
            None => Stdio::null(),
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for key in GIT_REPO_ENV {
        command.env_remove(key);
    }
    let name = program.to_string_lossy();
    let work = async {
        let mut child = command.spawn()?;
        let mut written = Ok(());
        if let (Some(input), Some(mut stdin)) = (input, child.stdin.take()) {
            written = stdin.write_all(input).await;
            // The command sees the end of the input.
            drop(stdin);
        }
        let output = child.wait_with_output().await?;
        Ok::<_, std::io::Error>((output, written))
    };
    let (output, written) = match tokio::time::timeout(timeout, work).await {
        Err(_) => return Err(format!("{name} did not finish in {}s", timeout.as_secs())),
        Ok(Err(err)) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(format!("{name} is not installed"));
        }
        Ok(Err(err)) => return Err(format!("{name}: {err}")),
        Ok(Ok(result)) => result,
    };
    if output.status.success() {
        if let Err(err) = written {
            return Err(format!("{name} did not read its input: {err}"));
        }
        return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
    }
    let message = clean_output(&output.stderr);
    Err(match message.is_empty() {
        true => format!("{name} {}", output.status),
        false => message,
    })
}

/// The lines of an error output, joined with `; `. Control characters
/// become spaces, because the other side of ssh writes a part of the text.
fn clean_output(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes)
        .lines()
        .map(|line| {
            line.chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect::<String>()
                .trim()
                .to_owned()
        })
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("; ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::Paths;
    use std::path::PathBuf;

    #[test]
    fn the_project_key_is_a_slug_and_a_hash() {
        let common = Path::new("/Users/a/My Project!/.git");
        let project = VmProject::from_common_dir(common);
        let hash = workspace_hash(common);
        assert_eq!(project.key(), format!("my-project-{hash}"));
        assert_eq!(project, VmProject::from_common_dir(common), "stable");
        assert_eq!(
            project.dir(),
            format!("/home/agent/projects/my-project-{hash}")
        );
        assert_eq!(project.repo(), format!("{}/repo.git", project.dir()));
        assert_eq!(project.worktrees(), format!("{}/worktrees", project.dir()));
        // The same name in another directory gives another key.
        let other = VmProject::from_common_dir(Path::new("/Users/b/My Project!/.git"));
        assert_ne!(other.key(), project.key());
        let bare = VmProject::from_common_dir(Path::new("/srv/Tools_x.git"));
        assert!(bare.key().starts_with("tools_x-"), "{}", bare.key());
        let odd = VmProject::from_common_dir(Path::new("/srv/'; rm -rf ~ $(x)/.git"));
        assert!(odd.key().starts_with("rm-rf-x-"), "{}", odd.key());
        let none = VmProject::from_common_dir(Path::new("/.git"));
        assert!(none.key().starts_with("project-"), "{}", none.key());
        for project in [&project, &other, &bare, &odd, &none] {
            assert!(
                project
                    .key()
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "_-".contains(c)),
                "{}",
                project.key()
            );
        }
        assert_eq!(slug(&"a".repeat(40)), "a".repeat(SLUG_MAX));
        assert_eq!(slug("..."), "project");
        assert_eq!(slug("a b"), "a-b");
    }

    #[test]
    fn the_ssh_remote_uses_the_ssh_config_of_bdm() {
        let data = "/Users/a b/Library/Application Support/bdm 'x' $y `z`";
        let files = VmFiles::new(&Paths::new("/c", data), "bdm");
        let project = VmProject::from_common_dir(Path::new("/p/demo/.git"));
        let remote = VmRemote::ssh(&files, &project).unwrap();
        let repo = project.repo();
        assert_eq!(remote.url(), OsStr::new(&format!("ssh://bdm{repo}")));
        let config = files.ssh_config();
        assert_eq!(
            remote.init_args,
            [
                OsStr::new("-F"),
                config.as_os_str(),
                OsStr::new("--"),
                OsStr::new("bdm"),
                OsStr::new(&init_script(&project)),
            ]
        );
        assert_eq!(remote.init_program, "ssh");
        let dir = project.dir();
        assert_eq!(
            init_script(&project),
            format!(
                "set -eu\numask 077\nmkdir -p '{dir}'\n\
                 if [ ! -d '{repo}' ]; then git init --bare --quiet '{repo}'; fi\n"
            )
        );
        // git runs `sh -c '<GIT_SSH_COMMAND> "$@"'` with the arguments of ssh.
        let env = remote.env();
        assert_eq!(env[1], ("GIT_SSH_VARIANT", "ssh"));
        let (key, command) = env[0];
        assert_eq!(key, "GIT_SSH_COMMAND");
        let output = std::process::Command::new("sh")
            .arg("-c")
            .arg(format!(
                "ssh() {{ printf '[%s]' \"$@\"; }}; {command} \"$@\""
            ))
            .args(["sh", "bdm", "git-upload-pack 'x'"])
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            format!("[-F][{}][bdm][git-upload-pack 'x']", config.display())
        );
        for bad in ["/d\nx", "relative"] {
            let files = VmFiles::new(&Paths::new("/c", bad), "bdm");
            assert!(
                matches!(
                    VmRemote::ssh(&files, &project),
                    Err(VmError::SshCommandPath { .. })
                ),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn only_a_plain_branch_name_goes_into_the_refspec() {
        for good in ["main", "release/1.2", "feature-x_y"] {
            assert!(plain_branch(good), "{good}");
        }
        for bad in [
            "", "-f", "a:b", "b*", "a b", "a\nb", "a?", "a[b", "a\\b", "a^", "a~1",
        ] {
            assert!(!plain_branch(bad), "{bad:?}");
        }
    }

    #[test]
    fn the_error_output_has_no_control_characters() {
        assert_eq!(
            clean_output(b"remote: \x1b[31mred\x1b[0m\n\nfatal: x\r\n"),
            "remote:  [31mred [0m; fatal: x"
        );
    }

    /// Runs git in `dir` and returns its standard output. The test fails
    /// when git fails.
    fn run_git(dir: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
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
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    /// A host repository with one commit on `main`, and the path of the
    /// "VM" repository next to it.
    fn setup(dir: &Path) -> (PathBuf, VmRemote, PathBuf) {
        let base = dir.canonicalize().unwrap();
        let host = base.join("host");
        std::fs::create_dir(&host).unwrap();
        run_git(&host, &["init", "-q", "-b", "main"]);
        std::fs::write(host.join("README.md"), "one\n").unwrap();
        run_git(&host, &["add", "README.md"]);
        run_git(&host, &["commit", "-q", "-m", "one"]);
        let vm = base.join("vm home/repo.git");
        (host, VmRemote::local(&vm), vm)
    }

    #[tokio::test]
    async fn ensure_makes_the_repository_and_the_remote() {
        let tmp = tempfile::tempdir().unwrap();
        let (host, remote, vm) = setup(tmp.path());
        remote.ensure(&host).await.unwrap();
        remote.ensure(&host).await.unwrap();
        assert_eq!(run_git(&vm, &["rev-parse", "--is-bare-repository"]), "true");
        let get = |key: &str| run_git(&host, &["config", "--get-all", key]);
        assert_eq!(get("remote.bdm-vm.url"), vm.to_str().unwrap());
        assert_eq!(
            get("remote.bdm-vm.fetch"),
            "+refs/heads/bead/*:refs/remotes/bdm-vm/bead/*"
        );
        assert_eq!(get("remote.bdm-vm.tagOpt"), "--no-tags");
        assert_eq!(get("remote.bdm-vm.skipFetchAll"), "true");
        assert_eq!(
            run_git(&host, &["remote"]).lines().collect::<Vec<_>>(),
            ["bdm-vm"]
        );
    }

    #[tokio::test]
    async fn push_makes_the_base_branch_the_same_commit_in_the_vm() {
        let tmp = tempfile::tempdir().unwrap();
        let (host, remote, vm) = setup(tmp.path());
        remote.ensure(&host).await.unwrap();
        remote.push_base(&host, "main").await.unwrap();
        let head = run_git(&host, &["rev-parse", "main"]);
        assert_eq!(run_git(&vm, &["rev-parse", "refs/heads/main"]), head);
        // A rewrite of the base branch on the host replaces it in the VM.
        run_git(&host, &["commit", "-q", "--amend", "-m", "rewritten"]);
        let rewritten = run_git(&host, &["rev-parse", "main"]);
        assert_ne!(rewritten, head);
        remote.push_base(&host, "main").await.unwrap();
        assert_eq!(run_git(&vm, &["rev-parse", "refs/heads/main"]), rewritten);
        // A tag of the host does not go to the VM.
        run_git(&host, &["tag", "-a", "-m", "t", "v1"]);
        remote.push_base(&host, "main").await.unwrap();
        assert_eq!(run_git(&vm, &["tag", "--list"]), "");
        assert!(matches!(
            remote.push_base(&host, "b*").await,
            Err(VmError::BaseBranch(_))
        ));
        let err = remote.push_base(&host, "missing").await.unwrap_err();
        assert!(
            err.to_string()
                .starts_with("cannot push the base branch missing to "),
            "{err}"
        );
    }

    /// Makes a commit on `branch` in the bare repository `vm` from its
    /// `main`, without a working tree. Returns the commit hash.
    fn vm_commit(vm: &Path, branch: &str, message: &str) -> String {
        let tree = run_git(vm, &["rev-parse", "main^{tree}"]);
        let commit = run_git(vm, &["commit-tree", "-p", "main", "-m", message, &tree]);
        run_git(
            vm,
            &["update-ref", &format!("refs/heads/{branch}"), &commit],
        );
        commit
    }

    #[tokio::test]
    async fn fetch_copies_the_bead_branches_to_the_remote_tracking_branches() {
        let tmp = tempfile::tempdir().unwrap();
        let (host, remote, vm) = setup(tmp.path());
        remote.ensure(&host).await.unwrap();
        remote.push_base(&host, "main").await.unwrap();
        let bead = vm_commit(&vm, "bead/bdd-1", "work of the agent");
        let other = vm_commit(&vm, "bead/bdd-2-2", "more work");
        vm_commit(&vm, "not-a-bead", "other");
        run_git(&vm, &["tag", "v9", "main"]);
        let fetched = remote.fetch_beads(&host).await.unwrap();
        assert_eq!(
            fetched,
            [
                BeadRef {
                    branch: "bead/bdd-1".to_owned(),
                    commit: bead.clone(),
                },
                BeadRef {
                    branch: "bead/bdd-2-2".to_owned(),
                    commit: other,
                },
            ]
        );
        assert_eq!(
            run_git(&host, &["rev-parse", "refs/remotes/bdm-vm/bead/bdd-1"]),
            bead
        );
        // No local branch, no tag and no other branch of the VM.
        let refs = run_git(&host, &["for-each-ref", "--format=%(refname)"]);
        assert_eq!(
            refs.lines().collect::<Vec<_>>(),
            [
                "refs/heads/main",
                "refs/remotes/bdm-vm/bead/bdd-1",
                "refs/remotes/bdm-vm/bead/bdd-2-2",
            ]
        );
        // A forced update in the VM gives the new commit.
        let amended = vm_commit(&vm, "bead/bdd-1", "rewritten work");
        let fetched = remote.fetch_beads(&host).await.unwrap();
        assert_eq!(fetched[0].commit, amended);
    }

    #[tokio::test]
    async fn a_broken_object_stops_the_fetch() {
        let tmp = tempfile::tempdir().unwrap();
        let (host, remote, vm) = setup(tmp.path());
        remote.ensure(&host).await.unwrap();
        remote.push_base(&host, "main").await.unwrap();
        // The host config cannot turn the check off.
        run_git(&host, &["config", "fetch.fsckObjects", "false"]);
        run_git(&host, &["config", "transfer.fsckObjects", "false"]);
        let tree = run_git(&vm, &["rev-parse", "main^{tree}"]);
        let text = format!(
            "tree {tree}\nauthor A U Thor <a@example.com 1700000000 +0000\n\
             committer A U Thor <a@example.com> 1700000000 +0000\n\nbad\n"
        );
        let file = tmp.path().join("bad-commit");
        std::fs::write(&file, text).unwrap();
        let bad = run_git(
            &vm,
            &[
                "hash-object",
                "-t",
                "commit",
                "--literally",
                "-w",
                file.to_str().unwrap(),
            ],
        );
        run_git(&vm, &["update-ref", "refs/heads/bead/bad", &bad]);
        let err = remote.fetch_beads(&host).await.unwrap_err();
        let VmError::BrokenObject { url, message } = &err else {
            panic!("{err}");
        };
        assert_eq!(url, vm.to_str().unwrap());
        assert!(message.contains(&bad), "{message}");
        assert!(message.contains("fsck error"), "{message}");
        assert!(
            err.to_string().contains("has a broken or malformed object"),
            "{err}"
        );
        let refs = run_git(&host, &["for-each-ref", "refs/remotes/"]);
        assert_eq!(refs, "", "the fetch changed no ref");
    }

    #[tokio::test]
    async fn a_missing_vm_repository_gives_an_error() {
        let tmp = tempfile::tempdir().unwrap();
        let (host, remote, _) = setup(tmp.path());
        let err = remote.fetch_beads(&host).await.unwrap_err();
        assert!(
            err.to_string()
                .starts_with("cannot fetch the bead branches from "),
            "{err}"
        );
        let outside = tmp.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        assert!(matches!(
            VmProject::of(&outside).await,
            Err(VmError::Core(crate::CoreError::NotGitRepository { .. }))
        ));
    }

    #[tokio::test]
    async fn all_worktrees_of_a_repository_give_one_project() {
        let tmp = tempfile::tempdir().unwrap();
        let (host, _, _) = setup(tmp.path());
        let tree = tmp.path().canonicalize().unwrap().join("tree");
        run_git(
            &host,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "bead/x",
                tree.to_str().unwrap(),
            ],
        );
        let main = VmProject::of(&host).await.unwrap();
        assert_eq!(VmProject::of(&tree).await.unwrap(), main);
        assert_eq!(
            main,
            VmProject::from_common_dir(&host.join(".git").canonicalize().unwrap())
        );
        assert!(main.key().starts_with("host-"), "{}", main.key());
    }
}

//! The sandbox rules of a bead agent session (ARCHITECTURE 8.13): the paths
//! that the agent can write and read, the network domains and the
//! environment variables. [`SandboxRules::for_session`] is pure. The agent
//! definition maps the lists into its own settings or configuration
//! ([`SandboxDef`]).
//!
//! The agent can always write its working directory. The write list adds
//! only what `git commit` in a worktree and `bd` need:
//!
//! - `<common git dir>/objects`, `refs/heads/bead`, `logs/refs/heads/bead`,
//!   `packed-refs.lock` and the administrative directory of the worktree.
//!   The agent cannot move other branches, for example `main`.
//! - The workspace (`.beads`) and the gate lock `<workspace>.gate.lock`
//!   that `bd` writes next to it.
//! - The Dolt root of the session. The embedded Dolt of `bd` writes
//!   `config_global.json` below `$DOLT_ROOT_PATH`, else below the home
//!   directory, where `~/.dolt/creds` can have DoltHub keys. Thus the
//!   session gets its own empty Dolt root.
//!
//! The deny list keeps the files that make the git of the host run a
//! command, or send the bead data elsewhere, out of reach: `commondir`,
//! `gitdir`, `config.worktree` and `modules` of the administrative
//! directory, the `.git` file of the worktree, and `config.yaml`,
//! `metadata.json` and `.env` of the workspace. A session in the project root can write the common git
//! directory, but not its `config`, `config.worktree`, `commondir`, `hooks`,
//! `worktrees`, `modules` and `info`, and not the worktrees of the other
//! sessions, the `.claude` directory and `.mcp.json`. git reads its
//! configuration from the directory in `commondir`, and the configuration
//! of each submodule from `modules`.
//!
//! The read rules deny the home directory and allow the project, the
//! worktree, the write paths, the git identity (`~/.gitconfig`,
//! `~/.config/git`) and the Rust toolchain (`~/.cargo`, `~/.rustup`). The
//! narrower path wins.
//!
//! [`SandboxDef`]: crate::agent::def::SandboxDef

use std::path::{Path, PathBuf};

use crate::config::AgentSection;
use crate::error::{CoreError, Result};
use crate::worktree::{BRANCH_PREFIX, GitDirs, worktrees_root};

/// The paths below the home directory that a sandboxed agent can always
/// read: the git identity for `git commit`, and the Rust toolchain.
pub const HOME_READ_PATHS: [&str; 4] = [".gitconfig", ".config/git", ".cargo", ".rustup"];

/// The variable of the Dolt root of a sandboxed session.
pub const DOLT_ROOT_ENV: &str = "DOLT_ROOT_PATH";

/// The file and network rules of one sandboxed session. The paths are
/// absolute and in the order of their first use.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SandboxRules {
    /// The working directory of the session.
    pub workdir: String,
    /// The paths that the agent can write, next to its working directory.
    pub write: Vec<String>,
    /// The paths that the agent cannot write, also inside `write`.
    pub deny_write: Vec<String>,
    /// The paths that the agent can read inside `deny_read`.
    pub read: Vec<String>,
    /// The paths that the agent cannot read.
    pub deny_read: Vec<String>,
    /// The network domains that the agent can reach.
    pub domains: Vec<String>,
    /// The extra environment variables that the agent gets from the
    /// environment of `bdm agent-exec` (setting `agent.sandbox_env`).
    pub env: Vec<String>,
    /// The variables that a sandboxed session gets next to the variables of
    /// the launch plan: [`DOLT_ROOT_ENV`].
    pub vars: Vec<(String, String)>,
}

/// The input of [`SandboxRules::for_session`].
#[derive(Debug, Clone, Copy)]
pub struct SandboxInput<'a> {
    /// The home directory. `None`: no read rules, and `~/` paths are errors.
    pub home: Option<&'a Path>,
    /// The project root (the main checkout).
    pub project_root: &'a Path,
    /// The directory where the agent runs.
    pub workdir: &'a Path,
    /// The workspace (`.beads`).
    pub workspace: &'a Path,
    /// The Dolt root of the session, `<data>/sessions/<name>/dolt`.
    pub dolt_root: &'a Path,
    /// The worktree of the session, if it has one.
    pub worktree: Option<&'a Path>,
    /// The git directories. `None` outside git.
    pub git: Option<&'a GitDirs>,
    /// The `[agent]` section: the extra paths, domains and names.
    pub section: &'a AgentSection,
    /// The domains of the agent definition.
    pub agent_domains: &'a [String],
}

impl SandboxRules {
    /// Makes the rules of one session. A session with a worktree needs the
    /// administrative directory of the worktree in `input.git`.
    pub fn for_session(input: &SandboxInput<'_>) -> Result<Self> {
        let mut rules = Self {
            workdir: text(input.workdir)?,
            ..Self::default()
        };
        let workspace = input.workspace;
        add(&mut rules.write, workspace)?;
        add(&mut rules.write, &suffixed(workspace, ".gate.lock"))?;
        for name in ["config.yaml", "metadata.json", ".env"] {
            add(&mut rules.deny_write, &workspace.join(name))?;
        }
        add(&mut rules.write, input.dolt_root)?;
        rules
            .vars
            .push((DOLT_ROOT_ENV.to_owned(), text(input.dolt_root)?));
        match (input.git, input.worktree) {
            (Some(git), Some(tree)) => {
                let admin = git
                    .admin
                    .as_deref()
                    .ok_or_else(|| CoreError::WorktreeState {
                        path: input.workdir.to_path_buf(),
                        reason: "git does not know the administrative directory of the worktree"
                            .to_owned(),
                    })?;
                let common = &git.common;
                let bead_refs = BRANCH_PREFIX.trim_end_matches('/');
                add(&mut rules.write, &common.join("objects"))?;
                add(&mut rules.write, &common.join("refs/heads").join(bead_refs))?;
                add(
                    &mut rules.write,
                    &common.join("logs/refs/heads").join(bead_refs),
                )?;
                add(&mut rules.write, &common.join("packed-refs.lock"))?;
                add(&mut rules.write, admin)?;
                for name in ["commondir", "gitdir", "config.worktree", "modules"] {
                    add(&mut rules.deny_write, &admin.join(name))?;
                }
                // The `.git` file tells the git of the host which directory
                // to use in the worktree.
                add(&mut rules.deny_write, &tree.join(".git"))?;
            }
            (Some(git), None) => {
                add(&mut rules.write, &git.common)?;
                let names = [
                    "config",
                    "config.worktree",
                    "commondir",
                    "hooks",
                    "worktrees",
                    "modules",
                    "info",
                ];
                for name in names {
                    add(&mut rules.deny_write, &git.common.join(name))?;
                }
                // The worktrees of the other sessions can be below the
                // project root, which this session can write.
                let trees = worktrees_root(&git.toplevel, &input.section.worktree_dir);
                add(&mut rules.deny_write, &trees)?;
                // The settings, hook scripts and MCP servers that an
                // unsandboxed project session loads.
                for dir in [input.project_root, git.toplevel.as_path()] {
                    for name in [".claude", ".mcp.json"] {
                        add(&mut rules.deny_write, &dir.join(name))?;
                    }
                }
            }
            (None, _) => {}
        }
        for path in &input.section.sandbox_write {
            add(&mut rules.write, &expand_home(path, input.home)?)?;
        }

        if let Some(home) = input.home {
            add(&mut rules.deny_read, home)?;
            add(&mut rules.read, input.project_root)?;
            if let Some(git) = input.git {
                add(&mut rules.read, &git.toplevel)?;
                add(&mut rules.read, &git.common)?;
            }
            if let Some(tree) = input.worktree {
                add(&mut rules.read, tree)?;
            }
            add(&mut rules.read, input.workdir)?;
            for path in rules.write.clone() {
                push_unique(&mut rules.read, path);
            }
            for name in HOME_READ_PATHS {
                add(&mut rules.read, &home.join(name))?;
            }
            for path in &input.section.sandbox_read {
                add(&mut rules.read, &expand_home(path, input.home)?)?;
            }
        }

        let domains = input
            .agent_domains
            .iter()
            .chain(&input.section.sandbox_domains);
        for domain in domains {
            push_unique(&mut rules.domains, domain.clone());
        }
        for name in &input.section.sandbox_env {
            push_unique(&mut rules.env, name.clone());
        }
        Ok(rules)
    }

    /// The list of a placeholder of
    /// [`crate::agent::def::SANDBOX_LIST_PLACEHOLDERS`].
    pub fn list(&self, placeholder: &str) -> Option<&[String]> {
        let list: &[String] = match placeholder {
            "{workdir}" => std::slice::from_ref(&self.workdir),
            "{write_paths}" => &self.write,
            "{deny_write_paths}" => &self.deny_write,
            "{read_paths}" => &self.read,
            "{deny_read_paths}" => &self.deny_read,
            "{domains}" => &self.domains,
            _ => return None,
        };
        Some(list)
    }
}

/// Replaces `~/` at the start of `path` with the home directory.
pub fn expand_home(path: &Path, home: Option<&Path>) -> Result<PathBuf> {
    match path.strip_prefix("~") {
        Ok(rest) => home.map(|home| home.join(rest)).ok_or(CoreError::NoHomeDir),
        Err(_) => Ok(path.to_path_buf()),
    }
}

/// `path` with `suffix` after its last component.
fn suffixed(path: &Path, suffix: &str) -> PathBuf {
    let mut text = path.as_os_str().to_owned();
    text.push(suffix);
    PathBuf::from(text)
}

fn text(path: &Path) -> Result<String> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| CoreError::NonUtf8Path(path.to_path_buf()))
}

fn add(list: &mut Vec<String>, path: &Path) -> Result<()> {
    push_unique(list, text(path)?);
    Ok(())
}

fn push_unique(list: &mut Vec<String>, value: String) {
    if !list.contains(&value) {
        list.push(value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(admin: Option<&str>) -> GitDirs {
        GitDirs {
            toplevel: PathBuf::from("/home/u/repo"),
            common: PathBuf::from("/home/u/repo/.git"),
            admin: admin.map(PathBuf::from),
        }
    }

    fn strings(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn a_worktree_session_writes_only_its_branch_and_its_admin_dir() {
        let section = AgentSection {
            sandbox_write: vec![
                PathBuf::from("~/.cargo/registry"),
                PathBuf::from("/opt/cache"),
            ],
            sandbox_read: vec![PathBuf::from("~/.nvm")],
            sandbox_domains: vec!["crates.io".to_owned(), "api.example.com".to_owned()],
            sandbox_env: vec!["ANTHROPIC_API_KEY".to_owned()],
            ..AgentSection::default()
        };
        let git = git(Some("/home/u/repo/.git/worktrees/bdm-x_1"));
        let rules = SandboxRules::for_session(&SandboxInput {
            home: Some(Path::new("/home/u")),
            project_root: Path::new("/home/u/repo"),
            workdir: Path::new("/home/u/repo/.bdm/worktrees/bdm-x_1"),
            workspace: Path::new("/home/u/repo/.beads"),
            dolt_root: Path::new("/data/sessions/bdm-x_1/dolt"),
            worktree: Some(Path::new("/home/u/repo/.bdm/worktrees/bdm-x_1")),
            git: Some(&git),
            section: &section,
            agent_domains: &["api.example.com".to_owned()],
        })
        .unwrap();
        let admin = "/home/u/repo/.git/worktrees/bdm-x_1";
        let write = [
            "/home/u/repo/.beads",
            "/home/u/repo/.beads.gate.lock",
            "/data/sessions/bdm-x_1/dolt",
            "/home/u/repo/.git/objects",
            "/home/u/repo/.git/refs/heads/bead",
            "/home/u/repo/.git/logs/refs/heads/bead",
            "/home/u/repo/.git/packed-refs.lock",
            admin,
            "/home/u/.cargo/registry",
            "/opt/cache",
        ];
        assert_eq!(rules.write, strings(&write));
        assert_eq!(
            rules.deny_write,
            strings(&[
                "/home/u/repo/.beads/config.yaml",
                "/home/u/repo/.beads/metadata.json",
                "/home/u/repo/.beads/.env",
                "/home/u/repo/.git/worktrees/bdm-x_1/commondir",
                "/home/u/repo/.git/worktrees/bdm-x_1/gitdir",
                "/home/u/repo/.git/worktrees/bdm-x_1/config.worktree",
                "/home/u/repo/.git/worktrees/bdm-x_1/modules",
                "/home/u/repo/.bdm/worktrees/bdm-x_1/.git",
            ])
        );
        assert_eq!(rules.deny_read, strings(&["/home/u"]));
        let mut read = strings(&[
            "/home/u/repo",
            "/home/u/repo/.git",
            "/home/u/repo/.bdm/worktrees/bdm-x_1",
        ]);
        read.extend(write.iter().map(|s| (*s).to_owned()));
        read.extend(strings(&[
            "/home/u/.gitconfig",
            "/home/u/.config/git",
            "/home/u/.cargo",
            "/home/u/.rustup",
            "/home/u/.nvm",
        ]));
        assert_eq!(rules.read, read);
        assert_eq!(rules.domains, strings(&["api.example.com", "crates.io"]));
        assert_eq!(rules.env, strings(&["ANTHROPIC_API_KEY"]));
        assert_eq!(
            rules.vars,
            vec![(
                "DOLT_ROOT_PATH".to_owned(),
                "/data/sessions/bdm-x_1/dolt".to_owned()
            )]
        );
        assert_eq!(rules.list("{domains}"), Some(&rules.domains[..]));
        assert_eq!(
            rules.list("{workdir}"),
            Some(&strings(&["/home/u/repo/.bdm/worktrees/bdm-x_1"])[..])
        );
        assert_eq!(rules.list("{nope}"), None);
    }

    #[test]
    fn a_session_in_the_project_root_writes_the_git_dir_but_not_its_config() {
        let section = AgentSection::default();
        let git = git(None);
        let rules = SandboxRules::for_session(&SandboxInput {
            home: None,
            project_root: Path::new("/home/u/repo/sub"),
            workdir: Path::new("/home/u/repo/sub"),
            workspace: Path::new("/home/u/repo/sub/.beads"),
            dolt_root: Path::new("/data/sessions/bdm-x_1/dolt"),
            worktree: None,
            git: Some(&git),
            section: &section,
            agent_domains: &[],
        })
        .unwrap();
        assert_eq!(
            rules.write,
            strings(&[
                "/home/u/repo/sub/.beads",
                "/home/u/repo/sub/.beads.gate.lock",
                "/data/sessions/bdm-x_1/dolt",
                "/home/u/repo/.git",
            ])
        );
        assert_eq!(
            &rules.deny_write[3..],
            strings(&[
                "/home/u/repo/.git/config",
                "/home/u/repo/.git/config.worktree",
                "/home/u/repo/.git/commondir",
                "/home/u/repo/.git/hooks",
                "/home/u/repo/.git/worktrees",
                "/home/u/repo/.git/modules",
                "/home/u/repo/.git/info",
                "/home/u/repo/.bdm/worktrees",
                "/home/u/repo/sub/.claude",
                "/home/u/repo/sub/.mcp.json",
                "/home/u/repo/.claude",
                "/home/u/repo/.mcp.json",
            ])
        );
        // Without a home directory there are no read rules.
        assert!(rules.read.is_empty() && rules.deny_read.is_empty());
        assert!(rules.domains.is_empty() && rules.env.is_empty());
    }

    #[test]
    fn a_worktree_without_its_admin_dir_and_a_home_path_without_home_fail() {
        let section = AgentSection::default();
        let git = git(None);
        let mut input = SandboxInput {
            home: None,
            project_root: Path::new("/r"),
            workdir: Path::new("/r/.bdm/worktrees/s"),
            workspace: Path::new("/r/.beads"),
            dolt_root: Path::new("/d/sessions/s/dolt"),
            worktree: Some(Path::new("/r/.bdm/worktrees/s")),
            git: Some(&git),
            section: &section,
            agent_domains: &[],
        };
        assert!(matches!(
            SandboxRules::for_session(&input),
            Err(CoreError::WorktreeState { .. })
        ));
        let section = AgentSection {
            sandbox_write: vec![PathBuf::from("~/x")],
            ..AgentSection::default()
        };
        input.worktree = None;
        input.git = None;
        input.section = &section;
        assert!(matches!(
            SandboxRules::for_session(&input),
            Err(CoreError::NoHomeDir)
        ));
        assert_eq!(
            expand_home(Path::new("/abs"), None).unwrap(),
            Path::new("/abs")
        );
    }
}

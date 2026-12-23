//! The one way to a [`Reader`] for the CLI and the TUI. It checks the
//! setting `history.enabled` before each other step, so with the history
//! off `bdm` reads no file of a provider and no session record.

use std::path::{Path, PathBuf};

use super::catalog::Reader;
use super::scope::ProjectScope;
use super::sources::Sources;
use super::text::{one_line, safe_text};
use crate::config::Config;
use crate::error::CoreError;
use crate::paths::Paths;
use crate::session::store::SessionStore;
use crate::worktree;

/// The largest note of [`Access`], in characters.
const NOTE_MAX: usize = 400;

/// The setting `history.enabled` is `false`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the conversation history is off")]
pub struct HistoryOff;

/// A reader of the conversation history of one project.
#[derive(Debug, Clone)]
pub struct Access {
    /// The reader.
    pub reader: Reader,
    /// What `bdm` could not find out, for example the worktrees of the
    /// repository. The reader works without it.
    pub notes: Vec<String>,
}

/// Opens the reader of the project in `project_root` with the workspace
/// `workspace`. `sources` are the directories of the providers, for
/// example [`Sources::from_env`]: the setting `history.providers` selects
/// from them.
///
/// The scope of the project has the project root, the worktrees that git
/// lists, the worktrees of the session records and the worktree directory
/// of `bdm` (`agent.worktree_dir`).
pub async fn open(
    paths: &Paths,
    config: &Config,
    project_root: &Path,
    workspace: &Path,
    sources: Sources,
) -> Result<Access, HistoryOff> {
    if !config.history.enabled {
        return Err(HistoryOff);
    }
    let mut notes = Vec::new();
    let sessions = match SessionStore::for_workspace(paths, workspace)
        .load_async()
        .await
    {
        Ok(sessions) => sessions,
        Err(err) => {
            notes.push(note(&format!(
                "cannot read the session records, so no conversation has a recorded agent session: {err}"
            )));
            Vec::new()
        }
    };
    let mut trees: Vec<PathBuf> = sessions
        .iter()
        .filter_map(|session| session.worktree.as_ref().map(|tree| tree.path.clone()))
        .collect();
    let mut scope = ProjectScope::new(project_root);
    match worktree::list_for_state(project_root).await {
        // The worktree that contains the project root is not a second
        // directory of the project.
        Ok(listed) => trees.extend(
            listed
                .into_iter()
                .map(|entry| entry.path)
                .filter(|path| !scope.root().starts_with(path)),
        ),
        Err(err) if is_not_git(&err) => {}
        Err(err) => notes.push(note(&format!(
            "cannot list the git worktrees, so only the project root and the worktrees of bdm are in the project: {err}"
        ))),
    }
    scope = scope.with_worktrees(trees);
    if let Ok(toplevel) = worktree::toplevel(project_root).await {
        let dir = worktree::worktrees_root(&toplevel, &config.agent.worktree_dir);
        scope = scope.with_worktrees_root(&dir);
    }
    let sources = sources.only(&config.history.providers());
    Ok(Access {
        reader: Reader::new(scope, sources, sessions),
        notes,
    })
}

/// A note as one safe line. The text of an error can have a path or the
/// output of git.
fn note(text: &str) -> String {
    one_line(&safe_text(text), NOTE_MAX)
}

fn is_not_git(err: &CoreError) -> bool {
    match err {
        CoreError::NotGitRepository { .. } => true,
        CoreError::Git { message, .. } => message.contains("not a git repository"),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::super::catalog::Filter;
    use super::super::catalog::tests::{TURNS, World, record};
    use super::super::model::{Linked, Provider};
    use super::*;
    use crate::session::model::Worktree;

    fn config(enabled: bool) -> Config {
        let mut config = Config::default();
        config.history.enabled = enabled;
        config
    }

    #[tokio::test]
    async fn with_the_history_off_there_is_no_reader() {
        let w = World::new();
        w.claude(&w.root, "aaaa", 100, TURNS);
        let paths = Paths::new(w.base.join("config"), w.base.join("data"));
        let workspace = w.root.join(".beads");
        let off = open(
            &paths,
            &config(false),
            &w.root,
            &workspace,
            w.sources.clone(),
        )
        .await;
        assert_eq!(off.unwrap_err(), HistoryOff);
        assert_eq!(HistoryOff.to_string(), "the conversation history is off");
        // The default configuration is off.
        let default = Config::default();
        let result = open(&paths, &default, &w.root, &workspace, w.sources.clone()).await;
        assert!(result.is_err());
        // bdm wrote no file.
        assert!(!w.base.join("data").exists());
    }

    #[tokio::test]
    async fn the_reader_has_the_records_the_worktrees_and_the_selected_providers() {
        let w = World::new();
        let paths = Paths::new(w.base.join("config"), w.base.join("data"));
        let workspace = w.root.join(".beads");
        std::fs::create_dir_all(&workspace).unwrap();
        // A worktree of a record outside the project root.
        let outside = w.base.join("trees/feature");
        let mut with_tree = record("bdm-x-1", "x-1", &outside, Some("aaaa"));
        with_tree.worktree = Some(Worktree {
            path: outside.clone(),
            branch: "bead/x-1".to_owned(),
            chosen: false,
        });
        SessionStore::for_workspace(&paths, &workspace)
            .update(|sessions| sessions.push(with_tree))
            .unwrap();
        w.claude(&outside, "aaaa", 300, TURNS);
        w.claude(&w.root, "bbbb", 200, TURNS);
        w.codex(&w.root, "cccc", 100, TURNS);

        let access = open(
            &paths,
            &config(true),
            &w.root,
            &workspace,
            w.sources.clone(),
        )
        .await
        .unwrap();
        assert!(access.notes.is_empty(), "{:?}", access.notes);
        let (found, scan) = access.reader.list(&Filter::default(), None);
        let keys: Vec<String> = found.iter().map(|c| c.key()).collect();
        assert_eq!(keys, ["claude:aaaa", "claude:bbbb", "codex:cccc"]);
        assert!(scan.problems.is_empty());
        assert_eq!(found[0].link.session, Some(Linked::recorded("bdm-x-1")));
        // The data directory has only the session store.
        assert!(!paths.data_dir().join("history").exists());

        let mut only_codex = config(true);
        only_codex.history.providers = vec![Provider::Codex.id().to_owned()];
        let access = open(&paths, &only_codex, &w.root, &workspace, w.sources.clone())
            .await
            .unwrap();
        let (found, _) = access.reader.list(&Filter::default(), None);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].provider, Provider::Codex);
    }
}

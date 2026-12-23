//! The directories of one project: the project root, its worktrees and the
//! worktree directory of `bdm`. A conversation is in the project only when
//! the working directory in its records is one of these directories, or a
//! directory in them.

use std::path::{Path, PathBuf};

use super::model::Place;

/// The directories of one project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectScope {
    root: PathBuf,
    worktrees: Vec<PathBuf>,
    worktrees_root: Option<PathBuf>,
}

impl ProjectScope {
    /// The scope of the project root `root`, without worktrees.
    pub fn new(root: &Path) -> Self {
        Self {
            root: canonical_path(root),
            worktrees: Vec::new(),
            worktrees_root: None,
        }
    }

    /// Adds worktrees that `bdm` verified: the worktrees that git lists,
    /// and the worktrees of the session records. The project root itself is
    /// not a worktree of the scope.
    #[must_use]
    pub fn with_worktrees(mut self, worktrees: impl IntoIterator<Item = PathBuf>) -> Self {
        for worktree in worktrees {
            let path = canonical_path(&worktree);
            if path != self.root && !self.worktrees.contains(&path) {
                self.worktrees.push(path);
            }
        }
        // The longest path first: a worktree in a worktree wins.
        self.worktrees
            .sort_by_key(|path| std::cmp::Reverse(path.components().count()));
        self
    }

    /// Sets the directory where `bdm` makes the worktrees of the project
    /// (`agent.worktree_dir`). A directory in it counts as a worktree of
    /// the project also after its removal. A directory outside the project
    /// root can hold the worktrees of other projects, so the scope ignores
    /// it.
    #[must_use]
    pub fn with_worktrees_root(mut self, dir: &Path) -> Self {
        let dir = canonical_path(dir);
        self.worktrees_root = (dir != self.root && dir.starts_with(&self.root)).then_some(dir);
        self
    }

    /// The canonical project root.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The verified worktrees, without the project root.
    pub fn worktrees(&self) -> &[PathBuf] {
        &self.worktrees
    }

    /// The worktree directory of `bdm`, when it is in the project root.
    pub fn worktrees_root(&self) -> Option<&Path> {
        self.worktrees_root.as_deref()
    }

    /// The place of the working directory `cwd` in the project. `None`:
    /// the directory is not in the project.
    pub fn place_of(&self, cwd: &Path) -> Option<Place> {
        if !cwd.is_absolute() {
            return None;
        }
        let cwd = canonical_path(cwd);
        if let Some(worktree) = self.worktrees.iter().find(|tree| cwd.starts_with(tree)) {
            return Some(Place::Worktree(dir_name(worktree)));
        }
        if let Some(root) = &self.worktrees_root
            && let Ok(rest) = cwd.strip_prefix(root)
            && let Some(first) = rest.components().next()
        {
            return Some(Place::Worktree(
                first.as_os_str().to_string_lossy().into_owned(),
            ));
        }
        if cwd == self.root {
            Some(Place::Root)
        } else if cwd.starts_with(&self.root) {
            Some(Place::Subdirectory)
        } else {
            None
        }
    }

    /// True when the worktree with the directory name `name` is in the
    /// worktree directory of `bdm`.
    pub(crate) fn is_bdm_worktree(&self, cwd: &Path, name: &str) -> bool {
        let Some(root) = &self.worktrees_root else {
            return false;
        };
        canonical_path(cwd).starts_with(root.join(name))
    }

    /// The directories that can contain a conversation of the project: the
    /// project root and the worktrees outside it.
    pub(crate) fn bases(&self) -> Vec<&Path> {
        let outside = self
            .worktrees
            .iter()
            .filter(|tree| !tree.starts_with(&self.root));
        std::iter::once(&self.root)
            .chain(outside)
            .map(PathBuf::as_path)
            .collect()
    }
}

/// The canonical form of `path`. For a path that does not exist, for
/// example a removed worktree, the function resolves the longest part that
/// exists and adds the rest.
pub(crate) fn canonical_path(path: &Path) -> PathBuf {
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    for ancestor in path.ancestors() {
        if let Ok(real) = std::fs::canonicalize(ancestor) {
            return match path.strip_prefix(ancestor) {
                Ok(rest) if rest.as_os_str().is_empty() => real,
                Ok(rest) => real.join(rest),
                Err(_) => real,
            };
        }
    }
    path
}

fn dir_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scope() -> ProjectScope {
        ProjectScope::new(Path::new("/src/app"))
            .with_worktrees([
                PathBuf::from("/src/app"),
                PathBuf::from("/src/app-feature"),
                PathBuf::from("/src/app/.bdm/worktrees/bdm-x-1"),
            ])
            .with_worktrees_root(Path::new("/src/app/.bdm/worktrees"))
    }

    #[test]
    fn the_root_a_worktree_and_a_subdirectory_are_in_the_project() {
        let scope = scope();
        assert_eq!(scope.place_of(Path::new("/src/app")), Some(Place::Root));
        assert_eq!(
            scope.place_of(Path::new("/src/app/crates/core")),
            Some(Place::Subdirectory)
        );
        assert_eq!(
            scope.place_of(Path::new("/src/app-feature/docs")),
            Some(Place::Worktree("app-feature".to_owned()))
        );
        assert_eq!(
            scope.place_of(Path::new("/src/app/.bdm/worktrees/bdm-x-1")),
            Some(Place::Worktree("bdm-x-1".to_owned()))
        );
        // A removed worktree in the worktree directory of bdm.
        assert_eq!(
            scope.place_of(Path::new("/src/app/.bdm/worktrees/bdm-old_2/src")),
            Some(Place::Worktree("bdm-old_2".to_owned()))
        );
        // The worktree directory itself is a directory of the project root.
        assert_eq!(
            scope.place_of(Path::new("/src/app/.bdm/worktrees")),
            Some(Place::Subdirectory)
        );
        assert_eq!(scope.worktrees().len(), 2);
    }

    #[test]
    fn a_directory_with_a_similar_name_is_not_in_the_project() {
        let scope = scope();
        for other in [
            "/src/app-2",
            "/src/app2",
            "/src/ap",
            "/src",
            "/src/app-feature-2",
            "/other/src/app",
            "src/app",
            "",
        ] {
            assert_eq!(scope.place_of(Path::new(other)), None, "{other}");
        }
    }

    #[test]
    fn a_worktree_directory_outside_the_root_gives_no_removed_worktrees() {
        let scope =
            ProjectScope::new(Path::new("/src/app")).with_worktrees_root(Path::new("/shared/wt"));
        assert_eq!(scope.worktrees_root(), None);
        assert_eq!(scope.place_of(Path::new("/shared/wt/bdm-x-1")), None);
        assert!(!scope.is_bdm_worktree(Path::new("/shared/wt/bdm-x-1"), "bdm-x-1"));
        let scope = self::scope();
        assert!(scope.is_bdm_worktree(Path::new("/src/app/.bdm/worktrees/bdm-x-1/src"), "bdm-x-1"));
        assert!(!scope.is_bdm_worktree(Path::new("/src/app-feature"), "app-feature"));
    }

    #[test]
    fn the_bases_are_the_root_and_the_worktrees_outside_it() {
        let scope = scope();
        assert_eq!(
            scope.bases(),
            [Path::new("/src/app"), Path::new("/src/app-feature")]
        );
    }

    #[test]
    fn a_link_to_the_root_is_the_root() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("app");
        std::fs::create_dir(&root).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&root, &link).unwrap();
        let scope = ProjectScope::new(&link);
        assert_eq!(scope.root(), std::fs::canonicalize(&root).unwrap());
        assert_eq!(scope.place_of(&link), Some(Place::Root));
        assert_eq!(
            scope.place_of(&root.join("gone")),
            Some(Place::Subdirectory)
        );
    }
}

//! The expected paths of a bead (ARCHITECTURE 8.26): the folders that its
//! work changes.
//!
//! A bead names the folders in its custom metadata ([`PATHS_KEY`]). A bead
//! without a value gets the value of its nearest ancestor with one
//! ([`crate::promote::PromoteConfig::resolve`]). The session record keeps the
//! folders of the start ([`SessionPaths`]), so a later change of the metadata
//! does not permit more.
//!
//! The metadata is not trusted: an agent can write it with `bd`. A value that
//! is not valid never permits a path.
//!
//! The worktree check ([`crate::worktree`]) finds the changed paths outside
//! the [`Permitted`] paths. [`crate::runtime::SessionView::path_state`]
//! compares them with the paths that the operator accepted. `bdm` does not
//! stop a write.

use serde::{Deserialize, Serialize};

use crate::decisions::clean_line;

/// The metadata key of the expected folders. The value is a JSON list of
/// texts, for example `["crates/a","docs"]`.
pub const PATHS_KEY: &str = "bdm_paths";

/// The most paths of a list.
const PATHS_MAX: usize = 50;
/// The most bytes of the paths of a list. The prompt of the agent contains
/// them, and tmux limits the size of the start command.
const BYTES_MAX: usize = 1024;

/// Checks one path: relative to the top directory of the repository, without
/// `.`, `..`, an empty part or a character that a terminal does not show.
pub fn check_path(path: &str) -> Result<(), String> {
    let refuse = |reason: &str| Err(format!("the path {path:?} is not valid: {reason}"));
    if path.is_empty() {
        return refuse("it is empty");
    }
    if path.starts_with('/') {
        return refuse("it is not relative to the repository");
    }
    if path.split('/').any(|part| matches!(part, "" | "." | "..")) {
        return refuse("it has an empty part, `.` or `..`");
    }
    // The prompt of the agent has the path between backticks. U+FFFD comes
    // from a file name that is not UTF-8, so it can be more than one file.
    if clean_line(path) != path || path.contains(['`', char::REPLACEMENT_CHARACTER]) {
        return refuse("it has a character that a path here cannot have");
    }
    Ok(())
}

/// Checks each path and the size of the list.
pub(crate) fn check_list(paths: &[String]) -> Result<(), String> {
    paths.iter().try_for_each(|path| check_path(path))?;
    let bytes: usize = paths.iter().map(String::len).sum();
    if paths.len() > PATHS_MAX || bytes > BYTES_MAX {
        return Err(format!(
            "the list of paths is too long: use {PATHS_MAX} paths and {BYTES_MAX} bytes or fewer"
        ));
    }
    Ok(())
}

/// Reads a value of [`PATHS_KEY`]. An empty list is not valid.
pub fn parse(value: &str) -> Result<Vec<String>, String> {
    let paths: Vec<String> = serde_json::from_str(value)
        .map_err(|_| format!("the expected paths {value:?} are not a list of texts"))?;
    if paths.is_empty() {
        return Err("the list of the expected paths is empty".to_owned());
    }
    check_list(&paths)?;
    Ok(paths)
}

/// The value of [`PATHS_KEY`] for the choice `paths` of the operator: sorted,
/// and without a path below another path of the list.
pub fn to_value(paths: &[String]) -> Result<String, String> {
    let mut paths = paths.to_vec();
    paths.sort();
    paths.dedup();
    let all = paths.clone();
    paths.retain(|path| !all.iter().any(|other| other != path && covers(other, path)));
    let value = serde_json::json!(paths).to_string();
    parse(&value)?;
    Ok(value)
}

/// True when `path` is `folder` or is below it. Only whole parts match:
/// `src/a` does not cover `src/ab`.
pub fn covers(folder: &str, path: &str) -> bool {
    path.strip_prefix(folder)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// A path for the operator. An escape such as `\u{202e}` shows each
/// character that a terminal does not show.
pub fn shown(path: &str) -> String {
    if clean_line(path) == path {
        path.to_owned()
    } else {
        format!("{path:?}")
    }
}

/// The paths that a session can change without an acceptance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Permitted<'a> {
    /// The expected folders in the record of the session.
    pub expected: &'a [String],
    /// The setting `promote.always_permitted` of the project root.
    pub always: &'a [String],
}

impl Permitted<'_> {
    /// True when the session can change `path`.
    pub fn covers(&self, path: &str) -> bool {
        let mut all = self.expected.iter().chain(self.always);
        all.any(|folder| covers(folder, path))
    }
}

/// The expected paths of one agent session. The session record keeps them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionPaths {
    /// The expected folders of the bead at the start.
    pub expected: Vec<String>,
    /// The changed paths outside `expected` that the operator accepted
    /// ([`crate::runtime::Runtime::accept_paths`]). Each one is the path of
    /// one file, not a folder.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub accepted: Vec<String>,
}

impl SessionPaths {
    /// The record of a new session: no path is accepted.
    pub fn new(expected: Vec<String>) -> Self {
        Self {
            expected,
            accepted: Vec::new(),
        }
    }

    /// The state for the changed paths `outside` that [`Permitted`] does not
    /// cover.
    pub fn state(&self, outside: &[String]) -> PathState {
        let open: Vec<String> = outside
            .iter()
            .filter(|path| !self.accepted.contains(path))
            .cloned()
            .collect();
        if open.is_empty() {
            PathState::Inside
        } else {
            PathState::Outside(open)
        }
    }
}

/// How the changes of a session agree with its expected paths
/// ([`crate::runtime::SessionView::path_state`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathState {
    /// The record has no expected paths: the bead had none at the start, the
    /// session has no worktree of its own, or `bdm` does not know them, for
    /// example for an adopted session or an old record.
    NotSet,
    /// Each changed path is permitted, or the operator accepted it.
    Inside,
    /// These changed paths are not permitted, and the operator did not
    /// accept them. They hold a promotion.
    Outside(Vec<String>),
    /// `bdm` did not compare the paths yet, or the comparison failed.
    Unknown,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(paths: &[&str]) -> Vec<String> {
        paths.iter().map(|path| (*path).to_owned()).collect()
    }

    #[test]
    fn only_a_list_of_relative_paths_is_valid() {
        let paths = parse(r#"["crates/a", "docs", "with space", "-x", "ü"]"#).unwrap();
        assert_eq!(paths, ["crates/a", "docs", "with space", "-x", "ü"]);
        let bad = [
            "",
            "[]",
            "null",
            "true",
            "docs",
            "\"docs\"",
            "{\"docs\":1}",
            "[1]",
            "[\"\"]",
            "[\"/\"]",
            "[\"/etc\"]",
            "[\".\"]",
            "[\"..\"]",
            "[\"a/../..\"]",
            "[\"a//b\"]",
            "[\"a/\"]",
            "[\"./a\"]",
            "[\"a\\nb\"]",
            "[\"a\\u001bb\"]",
            "[\"a\\u202eb\"]",
            "[\"a`b\"]",
            "[\"a\\ufffd\"]",
            "[\" a\"]",
            "[\"docs\", \"..\"]",
        ];
        for value in bad {
            assert!(parse(value).is_err(), "{value}");
        }
        let many = serde_json::json!(vec!["a"; PATHS_MAX + 1]).to_string();
        assert!(parse(&many).unwrap_err().contains("too long"));
        let long = serde_json::json!(["x".repeat(BYTES_MAX + 1)]).to_string();
        assert!(parse(&long).unwrap_err().contains("too long"));
    }

    #[test]
    fn a_value_has_no_path_below_another_path() {
        let value = to_value(&list(&["src/ab", "src/a/b", "docs", "src/a", "docs"]));
        assert_eq!(value.unwrap(), r#"["docs","src/a","src/ab"]"#);
        assert!(to_value(&[]).is_err());
        assert!(to_value(&list(&["../x"])).is_err());
    }

    #[test]
    fn only_whole_path_parts_match() {
        let (expected, always) = (list(&["src/a"]), list(&["Cargo.lock"]));
        let permitted = Permitted {
            expected: &expected,
            always: &always,
        };
        for path in ["src/a", "src/a/x.rs", "src/a/b/c", "Cargo.lock"] {
            assert!(permitted.covers(path), "{path}");
        }
        for path in ["src/ab", "src/ab/x", "src", "SRC/a/x", "x/Cargo.lock", ""] {
            assert!(!permitted.covers(path), "{path}");
        }
    }

    #[test]
    fn a_new_path_outside_needs_a_new_acceptance() {
        let mut paths = SessionPaths::new(list(&["src"]));
        assert_eq!(paths.state(&[]), PathState::Inside);
        let outside = list(&["docs/a.md", "docs/b.md"]);
        assert_eq!(paths.state(&outside), PathState::Outside(outside.clone()));
        paths.accepted = list(&["docs/a.md"]);
        assert_eq!(
            paths.state(&outside),
            PathState::Outside(list(&["docs/b.md"]))
        );
        assert_eq!(paths.state(&outside[..1]), PathState::Inside);
        // An accepted path is not a folder.
        paths.accepted = list(&["docs"]);
        assert_eq!(paths.state(&outside), PathState::Outside(outside.clone()));
    }

    #[test]
    fn a_shown_path_has_no_hidden_character() {
        assert_eq!(shown("src/a b.rs"), "src/a b.rs");
        assert_eq!(shown("a\u{202e}\u{1b}[2J"), "\"a\\u{202e}\\u{1b}[2J\"");
    }
}

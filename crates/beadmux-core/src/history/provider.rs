//! The values that the reader of each provider gives.

use std::fs::File;
use std::io::{self, BufReader};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};

use super::json::Lines;
use super::model::{Author, Place, Problem, Provider};

/// The longest title of a conversation, in characters.
pub(crate) const TITLE_MAX: usize = 120;

/// The data of the first records of a conversation file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Head {
    /// The session id in the records. `None`: the file name gives the id.
    pub id: Option<String>,
    /// The working directory of the first record that has one.
    pub cwd: PathBuf,
    /// The place of the working directory in the project.
    pub place: Place,
    pub branch: Option<String>,
    pub started_at: Option<DateTime<Utc>>,
    pub title: Option<String>,
}

/// The result of the read of the first records of a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum HeadOutcome {
    /// A conversation of the project.
    Conversation(Head),
    /// The working directory is not in the project. The reader read no
    /// more of the file.
    OtherProject,
    /// The first records have no prompt and no reply.
    Empty,
    /// The first records have prompts or replies, but no working
    /// directory. `bdm` cannot tell the project of the file.
    NoDirectory,
}

/// One prompt or one reply, before the catalog gives it a number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RawEntry {
    pub author: Author,
    pub time: Option<DateTime<Utc>>,
    /// Safe text ([`super::text::safe_text`]).
    pub text: String,
}

/// Opens a provider file for a read of its lines.
pub(crate) fn open(file: &Path) -> io::Result<Lines<BufReader<File>>> {
    Ok(Lines::new(BufReader::new(File::open(file)?)))
}

/// A problem of `provider` at `path`.
pub(crate) fn problem(provider: Provider, path: &Path, reason: impl ToString) -> Problem {
    Problem {
        provider,
        path: path.to_path_buf(),
        reason: reason.to_string(),
    }
}

/// The regular files of `dir` with a name that `wanted` accepts. A missing
/// directory gives no file and no problem. A symbolic link is not a
/// regular file: it can point to a file outside the directory of the
/// provider.
pub(crate) fn regular_files(
    provider: Provider,
    dir: &Path,
    wanted: impl Fn(&str) -> bool,
    problems: &mut Vec<Problem>,
) -> Vec<PathBuf> {
    entries(provider, dir, problems)
        .into_iter()
        .filter(|(name, is_dir)| !is_dir && wanted(name))
        .map(|(name, _)| dir.join(name))
        .collect()
}

/// The directories in `dir`. A missing directory gives no entry and no
/// problem.
pub(crate) fn sub_dirs(
    provider: Provider,
    dir: &Path,
    problems: &mut Vec<Problem>,
) -> Vec<(String, PathBuf)> {
    entries(provider, dir, problems)
        .into_iter()
        .filter(|(_, is_dir)| *is_dir)
        .map(|(name, _)| {
            let path = dir.join(&name);
            (name, path)
        })
        .collect()
}

/// The regular files and the directories of `dir`, by name: the name, and
/// true for a directory.
fn entries(provider: Provider, dir: &Path, problems: &mut Vec<Problem>) -> Vec<(String, bool)> {
    let read = match std::fs::read_dir(dir) {
        Ok(read) => read,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Vec::new(),
        Err(err) => {
            problems.push(problem(provider, dir, err));
            return Vec::new();
        }
    };
    let mut found = Vec::new();
    for entry in read {
        let entry = match entry {
            Ok(entry) => entry,
            Err(err) => {
                problems.push(problem(provider, dir, err));
                continue;
            }
        };
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if !kind.is_dir() && !kind.is_file() {
            continue;
        }
        if let Ok(name) = entry.file_name().into_string() {
            found.push((name, kind.is_dir()));
        }
    }
    found.sort();
    found
}

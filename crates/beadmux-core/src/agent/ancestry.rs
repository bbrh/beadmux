//! The search for an ancestor of this process (ARCHITECTURE 8.21). A command
//! of an agent is a descendant of the program in the pane of its session,
//! also when the agent removes or changes `BDM_SESSION`.
//!
//! This is a guard, not a security barrier: a process can leave its parent,
//! and a sandbox with its own process ids hides the pane.
//!
//! A search that fails is an error, never the answer "no ancestor": the
//! caller of this module takes that answer for the operator.

use std::collections::HashSet;
use std::io::ErrorKind;
use std::process::Command;

use crate::error::{Result, io_err};
use crate::fsutil::blocking;

/// The limit of the levels of a search. A process id that the system uses
/// again during the search can give a loop.
const MAX_LEVELS: usize = 256;

/// The program that lists child processes on macOS. `/bin/ps` is not usable:
/// it is setuid, and Seatbelt does not start a setuid program in a locked
/// session (8.29). The path is absolute, because the caller controls the
/// `PATH`.
const PGREP: &str = "/usr/bin/pgrep";

/// The exit status of `pgrep` when no process matches. A failure gives 2 or
/// 3.
const PGREP_NO_MATCH: i32 = 1;

/// The process of `candidates` that is an ancestor of this process, the
/// nearest one on Linux. `None`: no candidate is an ancestor.
pub(crate) async fn ancestor_in(candidates: Vec<u32>) -> Result<Option<u32>> {
    if candidates.is_empty() {
        return Ok(None);
    }
    blocking(move || {
        let parent = std::os::unix::process::parent_id();
        if cfg!(target_os = "linux") {
            // Without `/proc`, each process looks like one without a parent.
            if parent_in_proc(std::process::id())?.is_none() {
                return Err(failed("read", "/proc", "it does not have this process"));
            }
            return search_up(parent, &candidates, parent_in_proc);
        }
        search_down(std::process::id(), parent, &candidates, children_of)
    })
    .await
}

fn failed(op: &'static str, path: &str, reason: &str) -> crate::CoreError {
    io_err(op, path)(std::io::Error::other(reason.to_owned()))
}

/// The first of `parent` and its ancestors that is in `candidates`.
fn search_up(
    mut pid: u32,
    candidates: &[u32],
    parent: impl Fn(u32) -> Result<Option<u32>>,
) -> Result<Option<u32>> {
    for _ in 0..MAX_LEVELS {
        if candidates.contains(&pid) {
            return Ok(Some(pid));
        }
        match parent(pid)? {
            Some(next) if next > 1 => pid = next,
            _ => return Ok(None),
        }
    }
    Err(failed("search", "the parent processes", "too many levels"))
}

/// The parent of `pid`. `None`: this user cannot see the process, for
/// example a process of another user with the mount option `hidepid`.
fn parent_in_proc(pid: u32) -> Result<Option<u32>> {
    let path = format!("/proc/{pid}/stat");
    let stat = match std::fs::read(&path) {
        Ok(stat) => stat,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(io_err("read", path)(err)),
    };
    parent_in_stat(&String::from_utf8_lossy(&stat))
        .map(Some)
        .ok_or_else(|| failed("read", &path, "it has no parent process"))
}

/// The parent in the text of `/proc/<pid>/stat`. The program name is in
/// parentheses, and it can contain spaces and parentheses.
fn parent_in_stat(stat: &str) -> Option<u32> {
    let (_, fields) = stat.rsplit_once(')')?;
    fields.split_whitespace().nth(1)?.parse().ok()
}

/// The process of `candidates` that has the descendant `pid`, a child of
/// `parent`. `children` gives the children of a list of processes: `pgrep`
/// selects processes by their parent, and it does not print the parent. Thus
/// the search goes down from the candidates.
fn search_down(
    pid: u32,
    parent: u32,
    candidates: &[u32],
    children: impl Fn(&[u32]) -> Result<Vec<u32>>,
) -> Result<Option<u32>> {
    // A list without this process would make each caller the operator.
    if !children(&[parent])?.contains(&pid) {
        return Err(failed("search", PGREP, "it does not list this process"));
    }
    if !descends(pid, candidates, &children)? {
        return Ok(None);
    }
    let mut rest = candidates;
    while rest.len() > 1 {
        let (left, right) = rest.split_at(rest.len() / 2);
        rest = if descends(pid, left, &children)? {
            left
        } else {
            right
        };
    }
    Ok(rest.first().copied())
}

/// Tells if `pid` is a descendant of a process of `roots`.
fn descends(
    pid: u32,
    roots: &[u32],
    children: &impl Fn(&[u32]) -> Result<Vec<u32>>,
) -> Result<bool> {
    let mut seen: HashSet<u32> = roots.iter().copied().collect();
    let mut level = roots.to_vec();
    for _ in 0..MAX_LEVELS {
        level = children(&level)?;
        if level.contains(&pid) {
            return Ok(true);
        }
        level.retain(|child| seen.insert(*child));
        if level.is_empty() {
            return Ok(false);
        }
    }
    Err(failed("search", "the child processes", "too many levels"))
}

/// The children of the processes `parents`, from `pgrep`.
fn children_of(parents: &[u32]) -> Result<Vec<u32>> {
    let list: Vec<String> = parents.iter().map(u32::to_string).collect();
    // Without `-a`, `pgrep` leaves out its own ancestors, thus this process.
    let output = Command::new(PGREP)
        .args(["-a", "-P", &list.join(",")])
        .output()
        .map_err(io_err("run", PGREP))?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_pgrep(output.status.code(), &stdout).ok_or_else(|| {
        failed(
            "run",
            PGREP,
            &format!("{}: {}", output.status, stderr.trim()),
        )
    })
}

/// The process ids in the output of `pgrep`. `None`: `pgrep` failed.
fn parse_pgrep(code: Option<i32>, stdout: &str) -> Option<Vec<u32>> {
    match code? {
        0 => stdout
            .split_whitespace()
            .map(|pid| pid.parse().ok())
            .collect(),
        PGREP_NO_MATCH => Some(Vec::new()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Processes and their parents. 40 is this process, in the pane 20.
    const TREE: [(u32, u32); 8] = [
        (10, 1),
        (20, 1),
        (30, 20),
        (40, 30),
        (31, 10),
        (50, 1),
        (7, 8),
        (8, 7),
    ];

    fn parent(pid: u32) -> Result<Option<u32>> {
        let row = TREE.iter().find(|(child, _)| *child == pid);
        Ok(row.map(|(_, parent)| *parent))
    }

    fn children(parents: &[u32]) -> Result<Vec<u32>> {
        let rows = TREE.iter().filter(|(_, parent)| parents.contains(parent));
        Ok(rows.map(|(child, _)| *child).collect())
    }

    #[test]
    fn both_searches_find_the_pane_of_this_process() {
        let cases: [(&[u32], Option<u32>); 5] = [
            (&[20], Some(20)),
            (&[50, 10, 20], Some(20)),
            (&[20, 10, 50, 99], Some(20)),
            (&[10, 50], None),
            (&[99], None),
        ];
        for (panes, expected) in cases {
            assert_eq!(search_up(30, panes, parent).unwrap(), expected);
            let down = search_down(40, 30, panes, children).unwrap();
            assert_eq!(down, expected, "{panes:?}");
        }
        // The program in the pane is this process or its parent.
        assert_eq!(search_up(30, &[30], parent).unwrap(), Some(30));
        assert_eq!(search_down(40, 30, &[30], children).unwrap(), Some(30));
    }

    #[test]
    fn a_search_that_fails_is_not_the_answer_no_ancestor() {
        let broken = || failed("run", "x", "broken");
        assert!(search_up(30, &[99], |_| Err(broken())).is_err());
        assert!(search_down(40, 30, &[99], |_| Err(broken())).is_err());
        // An empty list, for example in a sandbox that hides processes.
        assert!(search_down(40, 30, &[99], |_| Ok(Vec::new())).is_err());
        // A failure after the first level.
        let late = |parents: &[u32]| match parents {
            [30] => Ok(vec![40]),
            _ => Err(broken()),
        };
        assert!(search_down(40, 30, &[99], late).is_err());
        // A loop ends.
        assert!(search_up(7, &[99], parent).is_err());
        assert_eq!(search_down(40, 30, &[7], children).unwrap(), None);
    }

    #[test]
    fn only_a_missing_match_of_pgrep_is_an_empty_list() {
        assert_eq!(parse_pgrep(Some(0), "12\n34\n"), Some(vec![12, 34]));
        assert_eq!(parse_pgrep(Some(1), ""), Some(Vec::new()));
        assert_eq!(parse_pgrep(Some(3), ""), None);
        assert_eq!(parse_pgrep(None, ""), None);
        assert_eq!(parse_pgrep(Some(0), "12 zsh\n"), None);
    }

    #[test]
    fn a_program_name_does_not_change_the_parent_in_stat() {
        assert_eq!(parent_in_stat("42 (zsh) S 17 42 42 0"), Some(17));
        assert_eq!(parent_in_stat("42 (a) R 9 (b) S 17 42"), Some(17));
        assert_eq!(parent_in_stat("42 (zsh"), None);
    }

    /// The real process list of the system.
    #[tokio::test]
    async fn the_parent_is_an_ancestor_and_a_child_is_not() {
        let mut child = Command::new("sleep").arg("60").spawn().unwrap();
        let parent = std::os::unix::process::parent_id();
        let found = ancestor_in(vec![child.id(), parent]).await;
        let not_found = ancestor_in(vec![child.id()]).await;
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(found.unwrap(), Some(parent));
        assert_eq!(not_found.unwrap(), None);
    }
}

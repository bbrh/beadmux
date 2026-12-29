//! The ancestors of this process (ARCHITECTURE 8.21). A command of an agent
//! is a descendant of the program in the pane of its session, also when the
//! agent removes or changes `BDM_SESSION`.
//!
//! This is a guard, not a security barrier: a process can leave its parent,
//! and a sandbox with its own process ids hides the pane.

use std::collections::HashMap;
use std::process::Command;

use crate::error::{Result, io_err};
use crate::fsutil::blocking;

/// The limit of a walk. A process id that the system uses again during the
/// walk can give a loop.
const MAX_ANCESTORS: usize = 256;

/// An absolute path: the caller controls the `PATH`.
const PS: &str = "/bin/ps";

/// The process ids of the ancestors of this process, the parent first. The
/// list ends at a process that this user cannot read.
pub(crate) async fn ancestors_of_this_process() -> Result<Vec<u32>> {
    blocking(|| {
        let parent = std::os::unix::process::parent_id();
        if cfg!(target_os = "linux") {
            return Ok(walk(parent, |pid| {
                let stat = std::fs::read(format!("/proc/{pid}/stat")).ok()?;
                parent_in_stat(&String::from_utf8_lossy(&stat))
            }));
        }
        let output = Command::new(PS)
            .args(["-A", "-o", "pid=,ppid="])
            .output()
            .and_then(|output| match output.status.success() {
                true => Ok(output),
                false => Err(std::io::Error::other(output.status.to_string())),
            })
            .map_err(io_err("run", PS))?;
        let parents = parse_ps(&String::from_utf8_lossy(&output.stdout));
        Ok(walk(parent, |pid| parents.get(&pid).copied()))
    })
    .await
}

/// `first` and its ancestors. Process 1 and process 0 are not in the list.
fn walk(first: u32, parent: impl Fn(u32) -> Option<u32>) -> Vec<u32> {
    std::iter::successors(Some(first), |pid| parent(*pid))
        .take_while(|pid| *pid > 1)
        .take(MAX_ANCESTORS)
        .collect()
}

/// The parent in the text of `/proc/<pid>/stat`. The program name is in
/// parentheses, and it can contain spaces and parentheses.
fn parent_in_stat(stat: &str) -> Option<u32> {
    let (_, fields) = stat.rsplit_once(')')?;
    fields.split_whitespace().nth(1)?.parse().ok()
}

/// The parent of each process in the output of `ps -A -o pid=,ppid=`.
fn parse_ps(text: &str) -> HashMap<u32, u32> {
    text.lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let pid = fields.next()?.parse().ok()?;
            Some((pid, fields.next()?.parse().ok()?))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_walk_ends_at_process_1_at_an_unknown_process_and_in_a_loop() {
        let parents = parse_ps("  40    30\n   30     1\n 50 45\nbad line\n 7 8\n 8 7\n");
        let ancestors = |first| walk(first, |pid| parents.get(&pid).copied());
        assert_eq!(ancestors(40), [40, 30]);
        assert_eq!(ancestors(50), [50, 45]);
        assert!(ancestors(1).is_empty());
        assert!(ancestors(0).is_empty());
        assert_eq!(ancestors(7).len(), MAX_ANCESTORS);
    }

    #[test]
    fn a_program_name_does_not_change_the_parent_in_stat() {
        assert_eq!(parent_in_stat("42 (zsh) S 17 42 42 0"), Some(17));
        assert_eq!(parent_in_stat("42 (a) R 9 (b) S 17 42"), Some(17));
        assert_eq!(parent_in_stat("42 (zsh"), None);
    }

    #[tokio::test]
    async fn the_first_ancestor_is_the_parent() {
        let ancestors = ancestors_of_this_process().await.unwrap();
        let parent = std::os::unix::process::parent_id();
        if parent > 1 {
            assert_eq!(ancestors.first(), Some(&parent));
        }
    }
}

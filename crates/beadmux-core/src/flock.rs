//! The guard of an `flock` lock.

use std::fs::File;
use std::os::fd::{AsFd, BorrowedFd};

/// A file with an `flock` lock. Drop releases the lock.
///
/// Drop unlocks the file explicitly. A child process that this process starts
/// now has a copy of the descriptor until its `exec`, so the close alone
/// releases the lock too late.
#[derive(Debug)]
pub struct Flock {
    file: File,
    unlock: bool,
}

impl Flock {
    /// The guard of `file`, which the caller locked.
    pub(crate) fn new(file: File) -> Self {
        Self { file, unlock: true }
    }

    /// Leaves the lock to the children that inherited the open file. Drop then
    /// only closes the file, because an unlock also applies to their copies.
    pub(crate) fn leave_to_children(&mut self) {
        self.unlock = false;
    }
}

impl AsFd for Flock {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.file.as_fd()
    }
}

impl Drop for Flock {
    fn drop(&mut self) {
        if self.unlock
            && let Err(error) = self.file.unlock()
        {
            tracing::warn!(%error, "cannot unlock a file");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::process::Command;
    use std::time::Duration;

    use crate::capacity::{Provider, cache};
    use crate::config::HeavyConfig;
    use crate::heavy::{self, Step, Waiter};
    use crate::paths::Paths;
    use crate::queue::QueueStore;
    use crate::root_pull::RootPullFiles;
    use crate::slots::Slots;

    const ROUNDS: usize = 5000;

    /// Counts the locks that are busy after their release, while another thread
    /// starts children all the time. Each lock is tried one time, without
    /// `until_free`.
    #[test]
    fn a_new_child_keeps_no_released_lock() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::new(dir.path().join("config"), dir.path().join("data"));
        let root = Path::new("/a");
        let slots = Slots::new(&paths, root);
        let queue = QueueStore::new(dir.path().join("queue"));
        let pull = RootPullFiles::new(&paths, root, root);
        let limits = HeavyConfig {
            max_wait_secs: 0,
            ..HeavyConfig::default()
        };
        heavy::prepare(&paths, &limits).unwrap();

        // The locks that were busy: slot, count, starter, heavy, pull and capacity.
        let rounds = || {
            let mut busy = [0; 6];
            for _ in 0..ROUNDS {
                let count = slots.lock_count().unwrap();
                drop(slots.reserve().unwrap());
                busy[0] += usize::from(slots.starting().unwrap() != (0, 0));
                // Only the count before had the locks.
                busy[1] += usize::from(slots.starting().unwrap() != (0, 0));
                drop(count);

                drop(queue.try_starter().unwrap());
                busy[2] += usize::from(queue.try_starter().unwrap().is_none());

                let step = || {
                    Waiter::new(&paths, limits.clone(), Duration::ZERO, || None)
                        .step()
                        .unwrap()
                };
                drop(step());
                busy[3] += usize::from(!matches!(step(), Step::Ready(_)));

                drop(pull.announce_tui().unwrap());
                busy[4] += usize::from(pull.is_tui_open().unwrap());

                let capacity = || cache::try_lock(&paths, Provider::Codex).unwrap();
                drop(capacity().unwrap());
                busy[5] += usize::from(capacity().is_none());
            }
            busy
        };
        let busy = std::thread::scope(|scope| {
            let rounds = scope.spawn(rounds);
            while !rounds.is_finished() {
                Command::new("true").status().unwrap();
            }
            rounds.join().unwrap()
        });
        assert_eq!(busy, [0; 6], "slot, count, starter, heavy, pull, capacity");
    }
}

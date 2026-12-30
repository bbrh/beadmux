//! The wait for a released `flock` lock, for tests that take the lock again.
//!
//! The close of a file releases its lock only when no other process has a
//! copy of the open file. A child that another thread starts has a copy of
//! each open file until its `exec`, also of the files with close-on-exec.
//! The tests of one binary are threads of one process. Thus a lock can stay
//! busy for a short time after its drop when another test starts a child.

use std::panic::Location;
use std::time::{Duration, Instant};

/// The longest wait. A child is between `fork` and `exec` for much less than
/// one second, also on a busy machine.
const LIMIT: Duration = Duration::from_secs(10);
/// The time between two attempts.
const PAUSE: Duration = Duration::from_millis(5);

/// Calls `attempt` until it gives a value. `attempt` takes a lock that the
/// test released before, and gives `None` when the lock is busy.
///
/// Use it only after a release. A test that a held lock is busy needs one
/// attempt.
///
/// # Panics
///
/// Panics when the lock is not free after 10 seconds: something holds it.
#[track_caller]
pub fn until_free<T>(attempt: impl FnMut() -> Option<T>) -> T {
    until_free_within(LIMIT, attempt)
}

#[track_caller]
fn until_free_within<T>(limit: Duration, mut attempt: impl FnMut() -> Option<T>) -> T {
    let begin = Instant::now();
    loop {
        if let Some(value) = attempt() {
            return value;
        }
        assert!(begin.elapsed() < limit, "the lock is not free");
        std::thread::sleep(PAUSE);
    }
}

/// [`until_free`] for an async `attempt`.
///
/// # Panics
///
/// Panics when the lock is not free after 10 seconds: something holds it.
#[track_caller]
pub fn until_free_async<T, F: AsyncFnMut() -> Option<T>>(
    mut attempt: F,
) -> impl Future<Output = T> {
    let caller = Location::caller();
    async move {
        let begin = Instant::now();
        loop {
            if let Some(value) = attempt().await {
                return value;
            }
            assert!(begin.elapsed() < LIMIT, "the lock is not free, at {caller}");
            tokio::time::sleep(PAUSE).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs::File;
    use std::path::Path;

    use super::*;

    fn take(path: &Path) -> Option<File> {
        let file = File::open(path).unwrap();
        file.try_lock().is_ok().then_some(file)
    }

    #[test]
    fn a_lock_that_gets_free_later_is_sufficient() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let held = take(file.path()).unwrap();
        let holder = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            drop(held);
        });
        until_free(|| take(file.path()));
        holder.join().unwrap();
    }

    #[tokio::test]
    async fn an_async_attempt_waits_too() {
        let mut left = 3;
        let value = until_free_async(async || {
            left -= 1;
            (left == 0).then_some("free")
        });
        assert_eq!(value.await, "free");
    }

    #[test]
    #[should_panic(expected = "the lock is not free")]
    fn a_lock_that_stays_fails() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let _held = take(file.path()).unwrap();
        until_free_within(Duration::from_millis(50), || take(file.path()));
    }
}

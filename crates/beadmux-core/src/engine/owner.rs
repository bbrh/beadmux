//! The lock of the one process that drives a run. The lock file exists from
//! the creation of the run, and the system releases the lock of a process
//! that ended.

use std::fs::{File, TryLockError};
use std::path::Path;

use crate::error::{Result, io_err};
use crate::flock::Flock;

/// Becomes the owner. `None`: another process is the owner, or looks.
pub(crate) fn try_own(path: &Path) -> Result<Option<Flock>> {
    guard(path, File::options().write(true).open(path), File::try_lock)
}

/// Makes sure that no process is the owner, and keeps a new owner away until
/// the guard goes. `None`: a process is the owner. It makes no file.
pub(crate) fn try_look(path: &Path) -> Result<Option<Flock>> {
    guard(path, File::open(path), File::try_lock_shared)
}

fn guard(
    path: &Path,
    file: std::io::Result<File>,
    lock: impl FnOnce(&File) -> std::result::Result<(), TryLockError>,
) -> Result<Option<Flock>> {
    let file = file.map_err(io_err("open", path))?;
    match lock(&file) {
        Ok(()) => Ok(Some(Flock::new(file))),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(err)) => Err(io_err("lock", path)(err)),
    }
}

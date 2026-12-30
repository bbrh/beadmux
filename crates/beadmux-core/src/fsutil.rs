//! Small file helpers: atomic write, optional read, and blocking work off
//! the async threads.

use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use uuid::Uuid;

use crate::error::{CoreError, Result, io_err};

/// The prefix and suffix of temporary files. Watchers ignore these files.
pub(crate) const TEMP_PREFIX: char = '.';
pub(crate) const TEMP_SUFFIX: &str = ".tmp";

/// Writes `bytes` to `path` atomically: it writes a temporary file in the same
/// directory, then renames it. It creates the parent directories.
pub(crate) fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    replace(path, bytes, 0o666, true)
}

/// As [`atomic_write`], but only the user can read the file, and the write does
/// not wait for the disk. After a power loss, the file can be empty or damaged,
/// so the caller needs another copy.
pub(crate) fn write_private_unsynced(path: &Path, bytes: &[u8]) -> Result<()> {
    replace(path, bytes, 0o600, false)
}

/// `mode` is the mode before the umask. `sync`: the data is on the disk before
/// the rename.
fn replace(path: &Path, bytes: &[u8], mode: u32, sync: bool) -> Result<()> {
    let dir = match path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir,
        _ => Path::new("."),
    };
    fs::create_dir_all(dir).map_err(io_err("create directory", dir))?;
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp = dir.join(format!(
        "{TEMP_PREFIX}{name}.{}{TEMP_SUFFIX}",
        Uuid::new_v4().simple()
    ));
    let result = write_new(&tmp, bytes, mode, sync).and_then(|()| {
        fs::rename(&tmp, path).map_err(|source| CoreError::Io {
            op: "rename",
            path: path.to_path_buf(),
            source,
        })
    });
    if result.is_err() {
        // The temporary file is useless after a failure.
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// Writes `value` as JSON to `path` with [`atomic_write`].
pub(crate) fn write_json<T: serde::Serialize>(path: &Path, value: &T) -> Result<()> {
    let mut bytes = serde_json::to_vec_pretty(value).map_err(|source| CoreError::Json {
        path: path.to_owned(),
        source,
    })?;
    bytes.push(b'\n');
    atomic_write(path, &bytes)
}

fn write_new(path: &Path, bytes: &[u8], mode: u32, sync: bool) -> Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(path)
        .map_err(io_err("create", path))?;
    file.write_all(bytes).map_err(io_err("write", path))?;
    if sync {
        file.sync_all().map_err(io_err("sync", path))?;
    }
    Ok(())
}

/// Reads a file. A missing file gives `None`.
pub(crate) fn read_optional(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io_err("read", path)(e)),
    }
}

/// Reads a UTF-8 text file. A missing file gives `None`.
pub(crate) fn read_optional_string(path: &Path) -> Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io_err("read", path)(e)),
    }
}

/// Deletes a file. A missing file is not an error.
pub(crate) fn remove_optional(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(io_err("delete", path)(e)),
    }
}

/// Runs blocking file work, for example a file lock wait, on the blocking
/// threads of tokio, so that it does not hold an async worker thread.
pub(crate) async fn blocking<T, F>(work: F) -> Result<T>
where
    F: FnOnce() -> Result<T> + Send + 'static,
    T: Send + 'static,
{
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|err| CoreError::Task(err.to_string()))?
}

/// Returns true when `name` is the name of a temporary file from [`atomic_write`].
pub(crate) fn is_temp_name(name: &str) -> bool {
    name.starts_with(TEMP_PREFIX) || name.ends_with(TEMP_SUFFIX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atomic_write_creates_dirs_and_leaves_no_temp_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a/b/file.json");
        atomic_write(&path, b"one").unwrap();
        atomic_write(&path, b"two").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"two");
        let names: Vec<String> = fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["file.json".to_string()]);
    }

    #[test]
    fn read_and_remove_optional_accept_missing_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("missing");
        assert!(read_optional(&path).unwrap().is_none());
        assert!(read_optional_string(&path).unwrap().is_none());
        remove_optional(&path).unwrap();
    }

    #[test]
    fn temp_names() {
        assert!(is_temp_name(".x.json.abc.tmp"));
        assert!(is_temp_name("x.tmp"));
        assert!(!is_temp_name("bdm-x.json"));
    }
}

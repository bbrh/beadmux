//! Change detection for the workspace directory.
//!
//! Each `bd` command opens the database, also a read. A read with `bd` 1.0.5
//! and `bd` 1.3.4 rewrites `noms/manifest`, `noms/journal.idx` and the journal file under
//! `.beads/embeddeddolt/`, with the same content. `bd show` also writes the
//! shown id to `.beads/last-touched`. A path filter cannot tell these writes
//! from a real change, so the watcher keeps a fingerprint (length and hash)
//! of each file. A file event causes a reload only when a fingerprint changes.
//! Without this check, each reload would cause the next reload.
//!
//! A read rewrites `journal.idx` in place, so the watcher can see it half
//! written. The watcher ignores `journal.idx`: it is an index of the journal,
//! and a write also changes `manifest` (replaced with a rename) and the
//! journal file.

use std::collections::HashMap;
use std::fs::File;
use std::hash::{DefaultHasher, Hasher};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::Duration;

use notify::RecursiveMode;
use notify_debouncer_full::{DebounceEventResult, Debouncer, RecommendedCache, new_debouncer};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep_until};

/// Files up to this size get a hash of all bytes. Larger files get a hash of
/// their first and last `EDGE_BYTES`.
const FULL_HASH_LIMIT: u64 = 1024 * 1024;
const EDGE_BYTES: u64 = 64 * 1024;

/// The settings of a [`WorkspaceWatcher`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchConfig {
    /// The debounce time of file events. A signal comes after this time
    /// without a change.
    pub debounce: Duration,
    /// The minimum time between two file signals. It is also the maximum
    /// wait after the first change, when changes do not stop.
    pub min_gap: Duration,
    /// The time without a signal after which a fallback signal comes.
    /// `None` disables the fallback timer.
    pub fallback: Option<Duration>,
}

impl Default for WatchConfig {
    fn default() -> Self {
        Self {
            debounce: Duration::from_millis(250),
            min_gap: Duration::from_secs(3),
            fallback: Some(Duration::from_secs(10)),
        }
    }
}

/// The cause of a reload signal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReloadReason {
    /// The content of a file in the workspace changed.
    FilesChanged,
    /// The fallback timer expired.
    Fallback,
}

/// An error of the workspace watcher.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WatchError {
    /// The workspace directory cannot be read.
    #[error("cannot read the workspace directory {path}: {message}")]
    Directory {
        /// The directory.
        path: PathBuf,
        /// The system error.
        message: String,
    },
    /// The file watcher cannot start.
    #[error("cannot watch {path}: {message}")]
    Watch {
        /// The directory.
        path: PathBuf,
        /// The watcher error.
        message: String,
    },
}

/// Sends [`ReloadReason`] values when the workspace changes.
///
/// A file signal comes when no change came for [`WatchConfig::debounce`].
/// File signals come at most once per [`WatchConfig::min_gap`]. A change that
/// comes during the gap is sent at the end of the gap. The watcher stops when
/// it is dropped. It must be made inside a tokio runtime.
#[derive(Debug)]
pub struct WorkspaceWatcher {
    debouncer: Option<Debouncer<notify::RecommendedWatcher, RecommendedCache>>,
    task: JoinHandle<()>,
}

impl WorkspaceWatcher {
    /// Starts to watch `dir` (the `path` of `bd where`) recursively.
    ///
    /// This function reads all files of `dir` once, to record their
    /// fingerprints. Changes that come before it returns can be missed. The
    /// fallback timer catches them.
    pub fn start(
        dir: impl AsRef<Path>,
        config: WatchConfig,
    ) -> Result<(Self, mpsc::Receiver<ReloadReason>), WatchError> {
        let dir = dir.as_ref();
        let root = dir.canonicalize().map_err(|e| WatchError::Directory {
            path: dir.to_path_buf(),
            message: e.to_string(),
        })?;
        let mut fingerprints = Fingerprints::scan(&root);

        let (changes_tx, changes_rx) = mpsc::unbounded_channel();
        let handler = move |result: DebounceEventResult| {
            let changed = match result {
                Ok(events) => {
                    if events.iter().any(|e| e.need_rescan()) {
                        fingerprints.rescan()
                    } else {
                        let mut changed = false;
                        for path in events.iter().flat_map(|e| e.paths.iter()) {
                            changed |= fingerprints.update(path);
                        }
                        changed
                    }
                }
                Err(errors) => {
                    tracing::warn!(?errors, "workspace watcher error");
                    fingerprints.rescan()
                }
            };
            if changed {
                let _ = changes_tx.send(());
            }
        };
        let watch_error = |e: notify::Error| WatchError::Watch {
            path: root.clone(),
            message: e.to_string(),
        };
        let mut debouncer = new_debouncer(config.debounce, None, handler).map_err(watch_error)?;
        debouncer
            .watch(&root, RecursiveMode::Recursive)
            .map_err(watch_error)?;

        let (tx, rx) = mpsc::channel(4);
        let task = tokio::spawn(run_signals(config, Some(changes_rx), tx));
        Ok((
            Self {
                debouncer: Some(debouncer),
                task,
            },
            rx,
        ))
    }

    /// Starts only the fallback timer, for a workspace without local files,
    /// for example in the server mode.
    pub fn fallback_only(config: WatchConfig) -> (Self, mpsc::Receiver<ReloadReason>) {
        let (tx, rx) = mpsc::channel(4);
        let task = tokio::spawn(run_signals(config, None, tx));
        (
            Self {
                debouncer: None,
                task,
            },
            rx,
        )
    }

    /// Returns true when the watcher watches files, and false for
    /// [`WorkspaceWatcher::fallback_only`].
    pub fn watches_files(&self) -> bool {
        self.debouncer.is_some()
    }
}

impl Drop for WorkspaceWatcher {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Sends a signal when no change came for `debounce`, at most `min_gap` after
/// the first change, and never within `min_gap` of the last file signal.
///
/// The debouncer of `notify` works per path. One `bd` write changes the
/// journal before `manifest`, so its changes can come in two batches. The
/// wait for a quiet time merges them into one signal.
async fn run_signals(
    config: WatchConfig,
    mut changes: Option<mpsc::UnboundedReceiver<()>>,
    out: mpsc::Sender<ReloadReason>,
) {
    let mut last_file_signal: Option<Instant> = None;
    // The times of the first and the last change since the last signal.
    let mut pending: Option<(Instant, Instant)> = None;
    let mut fallback_at = config.fallback.map(|d| Instant::now() + d);
    loop {
        let signal_at = pending.map(|(first, last)| {
            let quiet = (last + config.debounce).min(first + config.min_gap);
            last_file_signal.map_or(quiet, |t| quiet.max(t + config.min_gap))
        });
        let reason = tokio::select! {
            change = recv_change(&mut changes) => {
                match change {
                    Some(()) => {
                        let now = Instant::now();
                        pending = Some(pending.map_or((now, now), |(first, _)| (first, now)));
                    }
                    None => changes = None,
                }
                continue;
            }
            () = sleep_until(signal_at.unwrap_or_else(Instant::now)), if signal_at.is_some() => {
                ReloadReason::FilesChanged
            }
            () = sleep_until(fallback_at.unwrap_or_else(Instant::now)), if fallback_at.is_some() => {
                ReloadReason::Fallback
            }
        };
        pending = None;
        let now = Instant::now();
        // A timer tick must not delay an isolated write.
        if reason == ReloadReason::FilesChanged {
            last_file_signal = Some(now);
        }
        fallback_at = config.fallback.map(|d| now + d);
        tracing::debug!(?reason, "workspace reload signal");
        // A full channel already holds a signal, so this one can go.
        if let Err(mpsc::error::TrySendError::Closed(_)) = out.try_send(reason) {
            return;
        }
    }
}

async fn recv_change(changes: &mut Option<mpsc::UnboundedReceiver<()>>) -> Option<()> {
    match changes {
        Some(rx) => rx.recv().await,
        None => std::future::pending().await,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Fingerprint {
    len: u64,
    hash: u64,
}

/// The fingerprints of the files in the workspace.
#[derive(Debug)]
struct Fingerprints {
    root: PathBuf,
    files: HashMap<PathBuf, Fingerprint>,
}

impl Fingerprints {
    fn scan(root: &Path) -> Self {
        let mut files = HashMap::new();
        scan_dir(root, &mut files);
        Self {
            root: root.to_path_buf(),
            files,
        }
    }

    /// Reads all files again. Returns true when a fingerprint changed.
    fn rescan(&mut self) -> bool {
        let fresh = Self::scan(&self.root);
        let changed = fresh.files != self.files;
        self.files = fresh.files;
        changed
    }

    /// Reads one path again. Returns true when its fingerprint changed.
    fn update(&mut self, path: &Path) -> bool {
        if is_ignored(path) {
            return false;
        }
        if path.is_dir() {
            return false;
        }
        match fingerprint(path) {
            Some(new) => self.files.insert(path.to_path_buf(), new) != Some(new),
            None => {
                // A removed directory removes the files below it.
                let before = self.files.len();
                self.files.retain(|p, _| !p.starts_with(path));
                self.files.len() != before
            }
        }
    }
}

fn scan_dir(dir: &Path, files: &mut HashMap<PathBuf, Fingerprint>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if is_ignored(&path) {
            continue;
        }
        match entry.file_type() {
            Ok(t) if t.is_dir() => scan_dir(&path, files),
            Ok(t) if t.is_file() => {
                if let Some(f) = fingerprint(&path) {
                    files.insert(path, f);
                }
            }
            _ => {}
        }
    }
}

/// Returns true for files that change without a change of beads data:
/// runtime state, locks, logs and temporary files.
fn is_ignored(path: &Path) -> bool {
    if path
        .components()
        .any(|c| c.as_os_str() == "temptf" || c.as_os_str() == ".git")
    {
        return true;
    }
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    matches!(
        name,
        "last-touched"
            | "journal.idx"
            | "LOCK"
            | ".exclusive-lock"
            | ".DS_Store"
            | "dolt-server.activity"
    ) || name.starts_with("nbs_manifest_")
        || name.starts_with("bd.sock")
        || name.starts_with("daemon.")
        || [".lock", ".log", ".pid", ".port", ".tmp"]
            .iter()
            .any(|ext| name.ends_with(ext))
}

fn fingerprint(path: &Path) -> Option<Fingerprint> {
    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok().filter(|m| m.is_file())?.len();
    let mut hasher = DefaultHasher::new();
    if len <= FULL_HASH_LIMIT {
        let mut bytes = Vec::with_capacity(usize::try_from(len).unwrap_or(0));
        file.read_to_end(&mut bytes).ok()?;
        hasher.write(&bytes);
    } else {
        let mut buf = vec![0; usize::try_from(EDGE_BYTES).unwrap_or(0)];
        file.read_exact(&mut buf).ok()?;
        hasher.write(&buf);
        file.seek(SeekFrom::Start(len - EDGE_BYTES)).ok()?;
        file.read_exact(&mut buf).ok()?;
        hasher.write(&buf);
    }
    Some(Fingerprint {
        len,
        hash: hasher.finish(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignored_paths() {
        for p in [
            "/w/.beads/last-touched",
            "/w/.beads/embeddeddolt/db/.dolt/noms/LOCK",
            "/w/.beads/embeddeddolt/db/.dolt/noms/journal.idx",
            "/w/.beads/embeddeddolt/db/.dolt/noms/nbs_manifest_123",
            "/w/.beads/embeddeddolt/db/.dolt/temptf/dolt_embedded_metrics",
            "/w/.beads/dolt-server.log",
            "/w/.beads/embeddeddolt/.lock",
        ] {
            assert!(is_ignored(Path::new(p)), "{p}");
        }
        for p in [
            "/w/.beads/embeddeddolt/db/.dolt/noms/manifest",
            "/w/.beads/embeddeddolt/db/.dolt/noms/vvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvv",
            "/w/.beads/issues.jsonl",
        ] {
            assert!(!is_ignored(Path::new(p)), "{p}");
        }
    }

    #[test]
    fn fingerprints_detect_content_changes_only() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let manifest = root.join("manifest");
        std::fs::write(&manifest, "root-a").unwrap();
        let big = root.join("journal");
        std::fs::write(&big, vec![7u8; 2 * 1024 * 1024]).unwrap();
        let mut fp = Fingerprints::scan(&root);
        assert_eq!(fp.files.len(), 2);

        // Same content, new inode: like a `bd` read.
        let tmp = root.join("nbs_manifest_1");
        std::fs::write(&tmp, "root-a").unwrap();
        std::fs::rename(&tmp, &manifest).unwrap();
        assert!(!fp.update(&tmp));
        assert!(!fp.update(&manifest));

        std::fs::write(&manifest, "root-b").unwrap();
        assert!(fp.update(&manifest));
        assert!(!fp.update(&manifest));

        let mut bytes = vec![7u8; 2 * 1024 * 1024];
        bytes.extend_from_slice(b"appended");
        std::fs::write(&big, bytes).unwrap();
        assert!(fp.update(&big));

        std::fs::write(root.join("last-touched"), "x-1").unwrap();
        assert!(!fp.update(&root.join("last-touched")));

        let gone = root.join("never-seen");
        assert!(!fp.update(&gone), "an unknown missing file is no change");
        std::fs::remove_file(&manifest).unwrap();
        assert!(fp.update(&manifest));
        assert!(!fp.rescan());
        std::fs::write(&manifest, "root-c").unwrap();
        assert!(fp.rescan());
    }

    /// Paused time jumps to the next timer. Tasks that are ready at the same
    /// time can run in any order, so a signal can come one timer step later.
    const TOLERANCE: Duration = Duration::from_millis(100);

    fn assert_at(start: Instant, expected: Duration) {
        let elapsed = start.elapsed();
        assert!(
            elapsed >= expected && elapsed <= expected + TOLERANCE,
            "signal after {elapsed:?}, expected {expected:?}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn default_gap_limits_file_signals_but_a_timer_tick_does_not_delay_a_write() {
        let config = WatchConfig::default();
        let (changes_tx, changes_rx) = mpsc::unbounded_channel();
        let (tx, mut rx) = mpsc::channel(4);
        let task = tokio::spawn(run_signals(config, Some(changes_rx), tx));
        let start = Instant::now();

        changes_tx.send(()).unwrap();
        assert_eq!(rx.recv().await, Some(ReloadReason::FilesChanged));
        assert_at(start, Duration::from_millis(250));

        // Three changes in the gap give one signal at the end of the gap.
        for _ in 0..3 {
            changes_tx.send(()).unwrap();
        }
        assert_eq!(rx.recv().await, Some(ReloadReason::FilesChanged));
        assert_at(start, Duration::from_millis(3250));

        assert_eq!(rx.recv().await, Some(ReloadReason::Fallback));
        assert_at(start, Duration::from_millis(13250));

        changes_tx.send(()).unwrap();
        assert_eq!(rx.recv().await, Some(ReloadReason::FilesChanged));
        assert_at(start, Duration::from_millis(13500));

        // The fallback timer still works after the file events stop.
        drop(changes_tx);
        assert_eq!(rx.recv().await, Some(ReloadReason::Fallback));
        assert_at(start, Duration::from_millis(23500));
        task.abort();
    }

    fn quiet_config() -> WatchConfig {
        WatchConfig {
            debounce: Duration::from_millis(100),
            min_gap: Duration::from_secs(1),
            fallback: None,
        }
    }

    #[tokio::test(start_paused = true)]
    async fn changes_close_together_give_one_signal() {
        let (changes_tx, changes_rx) = mpsc::unbounded_channel();
        let (tx, mut rx) = mpsc::channel(4);
        let task = tokio::spawn(run_signals(quiet_config(), Some(changes_rx), tx));
        let start = Instant::now();

        changes_tx.send(()).unwrap();
        tokio::time::sleep(Duration::from_millis(60)).await;
        changes_tx.send(()).unwrap();
        assert_eq!(rx.recv().await, Some(ReloadReason::FilesChanged));
        assert_at(start, Duration::from_millis(160));
        let more = tokio::time::timeout(Duration::from_secs(5), rx.recv()).await;
        assert!(more.is_err(), "one signal only");
        task.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn changes_without_end_still_give_signals() {
        let (changes_tx, changes_rx) = mpsc::unbounded_channel();
        let (tx, mut rx) = mpsc::channel(4);
        let task = tokio::spawn(run_signals(quiet_config(), Some(changes_rx), tx));
        let writer = tokio::spawn(async move {
            while changes_tx.send(()).is_ok() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        });
        let start = Instant::now();
        assert_eq!(rx.recv().await, Some(ReloadReason::FilesChanged));
        assert_at(start, Duration::from_secs(1));
        assert_eq!(rx.recv().await, Some(ReloadReason::FilesChanged));
        assert_at(start, Duration::from_secs(2));
        task.abort();
        writer.abort();
    }
}

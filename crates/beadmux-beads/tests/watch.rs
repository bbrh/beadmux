//! Integration tests of `WorkspaceWatcher` with a temporary directory.

#![cfg(test)]

use std::path::Path;
use std::time::Duration;

use beadmux_beads::{ReloadReason, WatchConfig, WorkspaceWatcher};
use tokio::sync::mpsc::Receiver;
use tokio::time::timeout;

/// The wait for an expected signal. It is large, because the tests of all
/// crates can run at the same time. A signal ends the wait early.
const SIGNAL_WAIT: Duration = Duration::from_secs(30);

fn config() -> WatchConfig {
    WatchConfig {
        debounce: Duration::from_millis(50),
        min_gap: Duration::from_millis(100),
        fallback: None,
    }
}

/// Makes a directory like `.beads/embeddeddolt/<db>/.dolt/noms`.
fn workspace(root: &Path) -> std::path::PathBuf {
    let noms = root.join("embeddeddolt/db/.dolt/noms");
    std::fs::create_dir_all(&noms).unwrap();
    std::fs::write(noms.join("manifest"), "root-a").unwrap();
    std::fs::write(noms.join("journal"), "journal-a").unwrap();
    std::fs::write(noms.join("journal.idx"), "index-a").unwrap();
    std::fs::write(root.join("last-touched"), "x-1").unwrap();
    noms
}

/// Does what a `bd` read does: the same content in new files, a half-written
/// `journal.idx`, a lock file and a new `last-touched`. `manifest` is the
/// current content of the manifest.
fn simulate_read(root: &Path, noms: &Path, manifest: &str) {
    let tmp = noms.join("nbs_manifest_42");
    std::fs::write(&tmp, manifest).unwrap();
    std::fs::rename(&tmp, noms.join("manifest")).unwrap();
    std::fs::write(noms.join("journal"), "journal-a").unwrap();
    std::fs::write(noms.join("journal.idx"), "ind").unwrap();
    std::fs::write(noms.join("LOCK"), "").unwrap();
    std::fs::write(root.join("last-touched"), "x-2").unwrap();
}

async fn next(rx: &mut Receiver<ReloadReason>, wait: Duration) -> Option<ReloadReason> {
    timeout(wait, rx.recv()).await.ok().flatten()
}

#[tokio::test]
async fn content_change_gives_a_signal_and_reads_do_not() {
    let dir = tempfile::tempdir().unwrap();
    let noms = workspace(dir.path());
    let (_watcher, mut rx) = WorkspaceWatcher::start(dir.path(), config()).unwrap();
    // Let early events of the setup pass.
    while next(&mut rx, Duration::from_millis(500)).await.is_some() {}

    simulate_read(dir.path(), &noms, "root-a");
    assert_eq!(next(&mut rx, Duration::from_millis(1500)).await, None);

    std::fs::write(noms.join("manifest"), "root-b").unwrap();
    assert_eq!(
        next(&mut rx, SIGNAL_WAIT).await,
        Some(ReloadReason::FilesChanged)
    );

    // The read replaces the manifest with a rename, so the watcher always
    // reads the full current content. An in-place write truncates the file
    // first, and the watcher could read an empty manifest and give a signal.
    simulate_read(dir.path(), &noms, "root-b");
    assert_eq!(next(&mut rx, Duration::from_millis(1500)).await, None);

    std::fs::write(noms.join("new-table-file"), "chunks").unwrap();
    assert_eq!(
        next(&mut rx, SIGNAL_WAIT).await,
        Some(ReloadReason::FilesChanged)
    );
}

#[tokio::test]
async fn fallback_timer_gives_signals() {
    let dir = tempfile::tempdir().unwrap();
    let config = WatchConfig {
        fallback: Some(Duration::from_millis(200)),
        ..config()
    };
    let (watcher, mut rx) = WorkspaceWatcher::start(dir.path(), config.clone()).unwrap();
    assert!(watcher.watches_files());
    assert_eq!(
        next(&mut rx, SIGNAL_WAIT).await,
        Some(ReloadReason::Fallback)
    );

    let (timer, mut rx) = WorkspaceWatcher::fallback_only(config);
    assert!(!timer.watches_files());
    assert_eq!(
        next(&mut rx, SIGNAL_WAIT).await,
        Some(ReloadReason::Fallback)
    );
    drop(timer);
    let closed = timeout(SIGNAL_WAIT, async { while rx.recv().await.is_some() {} }).await;
    assert!(closed.is_ok(), "the channel closes when the watcher drops");
}

#[tokio::test]
async fn missing_directory_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let err = WorkspaceWatcher::start(dir.path().join("missing"), config()).unwrap_err();
    assert!(
        matches!(err, beadmux_beads::WatchError::Directory { .. }),
        "{err:?}"
    );
}

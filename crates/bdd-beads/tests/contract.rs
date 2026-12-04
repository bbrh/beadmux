//! Contract tests against the real `bd`. They run only when
//! `BDD_CONTRACT_TESTS=1`. Each test makes a temporary workspace.

#![cfg(test)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use bdd_beads::{
    BdCli, BdCliConfig, BeadId, BeadStatus, BeadTree, BeadsClient, BeadsError, DepKind, Marks,
    ReloadReason, TreeFilter, WatchConfig, WorkspaceWatcher,
};
use tempfile::TempDir;

fn enabled() -> bool {
    let on = std::env::var("BDD_CONTRACT_TESTS").as_deref() == Ok("1");
    if !on {
        eprintln!("skipped: set BDD_CONTRACT_TESTS=1 to run the contract tests");
    }
    on
}

struct Workspace {
    dir: TempDir,
}

impl Workspace {
    fn new() -> Self {
        let ws = Self {
            dir: tempfile::tempdir().unwrap(),
        };
        ws.bd(&["init", "--quiet", "--stealth", "--skip-agents"]);
        ws
    }

    fn beads_dir(&self) -> PathBuf {
        self.dir.path().join(".beads")
    }

    fn bd(&self, args: &[&str]) -> String {
        let out = Command::new("bd")
            .args(args)
            .env("BEADS_DIR", self.beads_dir())
            .current_dir(self.dir.path())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "bd {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    fn create(&self, args: &[&str]) -> BeadId {
        let mut all = vec!["create"];
        all.extend_from_slice(args);
        all.push("--json");
        let value: serde_json::Value = serde_json::from_str(&self.bd(&all)).unwrap();
        BeadId::from(value["id"].as_str().unwrap())
    }

    fn config(&self) -> BdCliConfig {
        BdCliConfig {
            beads_dir: Some(self.beads_dir()),
            working_dir: Some(self.dir.path().to_path_buf()),
            ..BdCliConfig::default()
        }
    }
}

fn canonical(path: &Path) -> PathBuf {
    path.canonicalize().unwrap()
}

#[tokio::test]
async fn real_bd_output_matches_the_model() {
    if !enabled() {
        return;
    }
    let ws = Workspace::new();
    let epic = ws.create(&["Epic", "-t", "epic", "-p", "1"]);
    let child = ws.create(&["Child", "--parent", epic.as_str()]);
    let blocker = ws.create(&["Blocker", "-p", "0"]);
    let done = ws.create(&["Done"]);
    ws.bd(&["dep", "add", child.as_str(), blocker.as_str()]);
    ws.bd(&["comments", "add", child.as_str(), "A *comment*"]);
    ws.bd(&["update", blocker.as_str(), "--claim"]);
    ws.bd(&["close", done.as_str()]);

    let (client, info) = BdCli::discover(ws.config()).await.unwrap();
    assert_eq!(canonical(&info.path), canonical(&ws.beads_dir()));
    assert!(info.prefix.is_some());
    let version = client.version().await.unwrap();
    assert!(
        version.semver().is_some_and(|v| v >= (1, 0, 0)),
        "{version:?}"
    );

    let beads = client.list_all().await.unwrap();
    assert_eq!(beads.len(), 4);
    let find = |id: &BeadId| beads.iter().find(|b| &b.id == id).unwrap();
    assert_eq!(find(&child).parent.as_ref(), Some(&epic));
    assert!(
        find(&child).deps().iter().any(|d| d.kind == DepKind::Blocks
            && d.depends_on_id == blocker
            && d.issue_id == child)
    );
    assert_eq!(find(&blocker).status, BeadStatus::InProgress);
    assert_eq!(find(&done).status, BeadStatus::Closed);
    assert!(find(&done).closed_at.is_some());
    assert_eq!(find(&epic).issue_type, "epic");

    let detail = client.show(&child).await.unwrap();
    assert!(
        detail
            .dependencies
            .iter()
            .any(|d| d.id == blocker && d.kind == DepKind::Blocks)
    );
    assert!(
        detail
            .dependencies
            .iter()
            .any(|d| d.id == epic && d.kind == DepKind::ParentChild)
    );
    let comments = client.comments(&child).await.unwrap();
    assert_eq!(comments.len(), 1);
    assert_eq!(comments[0].text, "A *comment*");
    assert_eq!(comments[0].issue_id, child);

    let missing = BeadId::from("zz-missing");
    assert_eq!(
        client.show(&missing).await,
        Err(BeadsError::NotFound(missing.clone()))
    );
    assert_eq!(
        client.comments(&missing).await,
        Err(BeadsError::NotFound(missing))
    );

    let tree: BeadTree = BeadTree::build(beads, &TreeFilter::default(), &Marks::new());
    assert_eq!(tree.parent(&child), Some(&epic));
    assert!(tree.is_blocked(&child));
    assert!(!tree.is_visible(&done));
}

#[tokio::test]
async fn real_bd_without_workspace_reports_no_workspace() {
    if !enabled() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let client = BdCli::new(BdCliConfig {
        beads_dir: Some(dir.path().join(".beads")),
        working_dir: Some(dir.path().to_path_buf()),
        ..BdCliConfig::default()
    });
    let err = client.where_info().await.unwrap_err();
    assert!(matches!(err, BeadsError::NoWorkspace { .. }), "{err:?}");
}

#[tokio::test]
async fn real_bd_reads_do_not_trigger_the_watcher() {
    if !enabled() {
        return;
    }
    let ws = Workspace::new();
    let id = ws.create(&["Watched"]);
    let client = BdCli::new(ws.config());
    client.list_all().await.unwrap();

    let config = WatchConfig {
        fallback: None,
        ..WatchConfig::default()
    };
    let (_watcher, mut rx) = WorkspaceWatcher::start(ws.beads_dir(), config).unwrap();
    for _ in 0..3 {
        client.list_all().await.unwrap();
        client.show(&id).await.unwrap();
        client.comments(&id).await.unwrap();
    }
    let signal = tokio::time::timeout(Duration::from_millis(1500), rx.recv()).await;
    assert!(signal.is_err(), "a read caused a reload signal: {signal:?}");

    ws.bd(&["update", id.as_str(), "--title", "Changed"]);
    let signal = tokio::time::timeout(Duration::from_secs(30), rx.recv()).await;
    assert_eq!(signal, Ok(Some(ReloadReason::FilesChanged)));

    // A reload after a signal must not cause the next signal. The events of
    // one slow write can come in more than one batch, so a few signals are
    // possible. A reload loop gives a signal after each reload.
    let mut extra_signals = 0;
    loop {
        let beads = client.list_all().await.unwrap();
        assert_eq!(beads[0].title, "Changed");
        client.show(&id).await.unwrap();
        let signal = tokio::time::timeout(Duration::from_millis(2500), rx.recv()).await;
        if signal.is_err() {
            break;
        }
        extra_signals += 1;
        assert!(extra_signals <= 2, "each reload causes a reload signal");
    }
}

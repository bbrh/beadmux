//! Contract tests against the real `bd`. They run only when
//! `BDD_CONTRACT_TESTS=1`. Each test makes a temporary workspace.

#![cfg(test)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use bdd_beads::{
    BdCli, BdCliConfig, BeadEdit, BeadId, BeadStatus, BeadTree, BeadsClient, BeadsError, DepKind,
    Marks, NewBead, ReloadReason, TreeFilter, WatchConfig, WorkspaceWatcher,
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
            // One `bd` run can take more than 15 seconds on a busy machine.
            timeout: Duration::from_secs(120),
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

#[tokio::test]
async fn real_bd_writes_change_the_beads() {
    if !enabled() {
        return;
    }
    let ws = Workspace::new();
    let alpha = ws.create(&["Alpha", "-p", "1"]);
    let beta = ws.create(&["Beta", "-p", "2"]);
    let gamma = ws.create(&["Gamma", "-p", "0"]);
    ws.bd(&["dep", "add", beta.as_str(), gamma.as_str()]);
    let client = BdCli::new(ws.config());

    let ready: Vec<BeadId> = client
        .ready()
        .await
        .unwrap()
        .into_iter()
        .map(|b| b.id)
        .collect();
    assert_eq!(ready, [gamma.clone(), alpha.clone()], "beta has a blocker");

    client.claim(&alpha).await.unwrap();
    client.claim(&alpha).await.unwrap();
    client
        .set_status(&beta, BeadStatus::Deferred)
        .await
        .unwrap();
    assert_eq!(
        client.set_status(&beta, BeadStatus::Closed).await,
        Err(BeadsError::StatusNotAllowed(BeadStatus::Closed))
    );
    client.close(&gamma, "  -Done, see #4 ").await.unwrap();

    let beads = client.list_all().await.unwrap();
    let find = |id: &BeadId| beads.iter().find(|b| &b.id == id).unwrap();
    assert_eq!(find(&alpha).status, BeadStatus::InProgress);
    assert!(find(&alpha).assignee.is_some());
    assert_eq!(find(&beta).status, BeadStatus::Deferred);
    assert_eq!(find(&gamma).status, BeadStatus::Closed);
    assert_eq!(find(&gamma).close_reason.as_deref(), Some("-Done, see #4"));

    client.reopen(&gamma).await.unwrap();
    client.reopen(&gamma).await.unwrap();
    let detail = client.show(&gamma).await.unwrap();
    assert_eq!(detail.status, BeadStatus::Open);
    assert_eq!((detail.closed_at, detail.close_reason), (None, None));

    client.close(&alpha, " ").await.unwrap();
    let detail = client.show(&alpha).await.unwrap();
    assert_eq!(detail.status, BeadStatus::Closed);
    assert_eq!(detail.close_reason.as_deref(), Some("Closed"));
    let err = client.claim(&alpha).await.unwrap_err();
    assert!(
        matches!(&err, BeadsError::Failed { message, .. } if message.contains("not claimable")),
        "{err:?}"
    );
}

#[tokio::test]
async fn real_bd_close_refuses_open_children_and_live_blockers() {
    if !enabled() {
        return;
    }
    let ws = Workspace::new();
    let client = BdCli::new(ws.config());
    let version = client.version().await.unwrap().semver();
    if version.is_none_or(|v| v < (1, 3, 0)) {
        eprintln!("skipped: bd {version:?} closes these beads");
        return;
    }
    let epic = ws.create(&["Epic", "-t", "epic"]);
    let child = ws.create(&["Child", "--parent", epic.as_str()]);
    let blocked = ws.create(&["Blocked"]);
    let blocker = ws.create(&["Blocker"]);
    ws.bd(&["dep", "add", blocked.as_str(), blocker.as_str()]);

    let err = client.close(&epic, "x").await.unwrap_err();
    assert!(
        matches!(&err, BeadsError::Failed { message, .. } if message.contains("open child")),
        "{err:?}"
    );
    let err = client.close(&blocked, "x").await.unwrap_err();
    assert!(
        matches!(&err, BeadsError::Failed { message, .. } if message.contains("blocked by")),
        "{err:?}"
    );

    // A second close keeps the first reason, and its exit code is 0.
    client.close(&child, "first").await.unwrap();
    client.close(&child, "second").await.unwrap();
    let detail = client.show(&child).await.unwrap();
    assert_eq!(detail.close_reason.as_deref(), Some("first"));
    client.close(&epic, "x").await.unwrap();
}

#[tokio::test]
async fn real_bd_writes_of_an_unknown_bead_are_not_found() {
    if !enabled() {
        return;
    }
    let ws = Workspace::new();
    let client = BdCli::new(ws.config());
    let missing = BeadId::from("zz-missing");
    let not_found = Err(BeadsError::NotFound(missing.clone()));
    assert_eq!(client.claim(&missing).await, not_found);
    assert_eq!(
        client.set_status(&missing, BeadStatus::Blocked).await,
        not_found
    );
    assert_eq!(client.close(&missing, "x").await, not_found);
    assert_eq!(client.reopen(&missing).await, not_found);
}

#[tokio::test]
async fn real_bd_create_makes_root_beads_and_children() {
    if !enabled() {
        return;
    }
    let ws = Workspace::new();
    let client = BdCli::new(ws.config());
    let epic = NewBead {
        issue_type: "epic".to_owned(),
        priority: 1,
        ..NewBead::task("Epic")
    };
    let epic = client.create(&epic).await.unwrap();
    let child = NewBead {
        title: "-x --y".to_owned(),
        issue_type: "bug".to_owned(),
        priority: 0,
        parent: Some(epic.clone()),
        description: "-d *text*".to_owned(),
    };
    let child = client.create(&child).await.unwrap();

    let beads = client.list_all().await.unwrap();
    assert_eq!(beads.len(), 2);
    let find = |id: &BeadId| beads.iter().find(|b| &b.id == id).unwrap();
    let made = find(&epic);
    assert_eq!((made.issue_type.as_str(), made.priority), ("epic", 1));
    assert_eq!(
        (made.status, made.parent.as_ref()),
        (BeadStatus::Open, None)
    );
    let made = find(&child);
    assert_eq!(made.title, "-x --y");
    assert_eq!((made.issue_type.as_str(), made.priority), ("bug", 0));
    assert_eq!(made.parent.as_ref(), Some(&epic));
    let detail = client.show(&child).await.unwrap();
    assert_eq!(detail.description.as_deref(), Some("-d *text*"));

    let missing = BeadId::from("zz-missing");
    let orphan = NewBead {
        parent: Some(missing.clone()),
        ..NewBead::task("Orphan")
    };
    assert_eq!(
        client.create(&orphan).await,
        Err(BeadsError::NotFound(missing))
    );
    let odd = NewBead {
        issue_type: "nope".to_owned(),
        ..NewBead::task("Odd")
    };
    let err = client.create(&odd).await.unwrap_err();
    assert!(matches!(err, BeadsError::Failed { .. }), "{err:?}");
    assert_eq!(client.list_all().await.unwrap().len(), 2);
}

#[tokio::test]
async fn real_bd_edit_changes_the_fields_and_the_parent() {
    if !enabled() {
        return;
    }
    let ws = Workspace::new();
    let client = BdCli::new(ws.config());
    let epic = ws.create(&["--title=Epic", "--type=epic"]);
    let other = ws.create(&["--title=Other", "--type=epic"]);
    let parent = format!("--parent={epic}");
    let child = ws.create(&["--title=Child", &parent, "--description=Old"]);
    let grandchild = ws.create(&["--title=Grandchild", &format!("--parent={child}")]);

    let all = BeadEdit {
        title: Some("-x --y".to_owned()),
        issue_type: Some("bug".to_owned()),
        priority: Some(0),
        parent: Some(Some(other.clone())),
        description: Some("-d *text*\nline two".to_owned()),
    };
    client.edit(&child, &all).await.unwrap();
    let detail = client.show(&child).await.unwrap();
    assert_eq!(detail.id, child, "the id does not change");
    assert_eq!(detail.title, "-x --y");
    assert_eq!((detail.issue_type.as_str(), detail.priority), ("bug", 0));
    assert_eq!(detail.parent.as_ref(), Some(&other));
    assert_eq!(detail.description.as_deref(), Some("-d *text*\nline two"));

    let remove = BeadEdit {
        parent: Some(None),
        description: Some(String::new()),
        ..BeadEdit::default()
    };
    client.edit(&child, &remove).await.unwrap();
    let detail = client.show(&child).await.unwrap();
    assert_eq!((detail.parent, detail.description), (None, None));
    assert_eq!(detail.title, "-x --y", "a field without a change stays");
    let listed = client.list_all().await.unwrap();
    let made = listed.iter().find(|b| b.id == child).unwrap();
    assert_eq!(made.parent_id(), None);

    let missing = BeadId::from("zz-missing");
    let orphan = BeadEdit {
        parent: Some(Some(missing.clone())),
        ..BeadEdit::default()
    };
    assert_eq!(
        client.edit(&child, &orphan).await,
        Err(BeadsError::NotFound(missing.clone()))
    );
    let title = BeadEdit {
        title: Some("T".to_owned()),
        ..BeadEdit::default()
    };
    assert_eq!(
        client.edit(&missing, &title).await,
        Err(BeadsError::NotFound(missing))
    );
    let cycle = BeadEdit {
        parent: Some(Some(grandchild)),
        ..BeadEdit::default()
    };
    let err = client.edit(&child, &cycle).await.unwrap_err();
    assert!(matches!(err, BeadsError::Failed { .. }), "{err:?}");
    let odd = BeadEdit {
        issue_type: Some("nope".to_owned()),
        ..BeadEdit::default()
    };
    let err = client.edit(&child, &odd).await.unwrap_err();
    assert!(matches!(err, BeadsError::Failed { .. }), "{err:?}");
}

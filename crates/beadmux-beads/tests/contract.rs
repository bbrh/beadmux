//! Contract tests against the real `bd`. They run only when
//! `BDM_CONTRACT_TESTS=1`. Each test makes a temporary workspace.

#![cfg(test)]

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use beadmux_beads::{
    BdCli, BdCliConfig, BeadCounts, BeadEdit, BeadId, BeadStatus, BeadTree, BeadsClient,
    BeadsError, DepKind, HttpClient, HttpConfig, Journal, JournalEvent, JournalRecord, JournalStop,
    Marks, NewBead, ReloadReason, TreeFilter, TreeSort, WatchConfig, WorkspaceWatcher,
};
use serde_json::Value;
use tempfile::TempDir;

fn enabled() -> bool {
    let on = std::env::var("BDM_CONTRACT_TESTS").as_deref() == Ok("1");
    if !on {
        eprintln!("skipped: set BDM_CONTRACT_TESTS=1 to run the contract tests");
    }
    on
}

struct Workspace {
    dir: TempDir,
    /// True for a workspace in the server mode. A drop stops its Dolt server.
    server: bool,
}

impl Workspace {
    fn new() -> Self {
        let ws = Self {
            dir: tempfile::tempdir().unwrap(),
            server: false,
        };
        ws.bd(&["init", "--quiet", "--stealth", "--skip-agents"]);
        ws
    }

    /// A workspace in the server mode, in a git repository: `bd serve` needs
    /// both. `bd` starts a Dolt server for it.
    fn with_server() -> Self {
        let ws = Self {
            dir: tempfile::tempdir().unwrap(),
            server: true,
        };
        let git = Command::new("git")
            .args(["init", "--quiet"])
            .current_dir(ws.dir.path())
            .status()
            .unwrap();
        assert!(git.success());
        ws.bd(&["init", "--quiet", "--server", "--stealth", "--skip-agents"]);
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

impl Drop for Workspace {
    fn drop(&mut self) {
        if self.server {
            let _ = Command::new("bd")
                .args(["dolt", "stop"])
                .env("BEADS_DIR", self.beads_dir())
                .current_dir(self.dir.path())
                .output();
        }
    }
}

/// A `bd serve` process. A drop stops it.
struct Serve {
    child: Child,
    addr: SocketAddr,
}

impl Serve {
    fn start(ws: &Workspace) -> Self {
        let log = ws.dir.path().join("serve.log");
        let out = std::fs::File::create(&log).unwrap();
        let child = Command::new("bd")
            .args(["serve", "--addr", "127.0.0.1:0"])
            .env("BEADS_DIR", ws.beads_dir())
            .current_dir(ws.dir.path())
            .stdin(Stdio::null())
            .stdout(out.try_clone().unwrap())
            .stderr(out)
            .spawn()
            .unwrap();
        let mut serve = Self {
            child,
            addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        };
        let deadline = Instant::now() + Duration::from_secs(120);
        loop {
            let text = std::fs::read_to_string(&log).unwrap_or_default();
            if let Some(addr) = text
                .split("listening on http://")
                .nth(1)
                .and_then(|rest| rest.split_whitespace().next())
                .and_then(|addr| addr.parse().ok())
            {
                serve.addr = addr;
                return serve;
            }
            assert!(
                serve.child.try_wait().unwrap().is_none(),
                "bd serve stopped: {text}"
            );
            assert!(Instant::now() < deadline, "bd serve did not start: {text}");
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

impl Drop for Serve {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn canonical(path: &Path) -> PathBuf {
    path.canonicalize().unwrap()
}

/// Waits for the next journal record. Fails on another message.
async fn next_record(journal: &mut Journal) -> JournalRecord {
    match tokio::time::timeout(Duration::from_secs(60), journal.recv()).await {
        Ok(Some(JournalEvent::Record(record))) => record,
        other => panic!("expected a journal record, not {other:?}"),
    }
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

    let tree: BeadTree = BeadTree::build(
        beads,
        &TreeFilter::default(),
        TreeSort::Default,
        &Marks::new(),
    );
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

/// One `bd` process changes each bead of a write of more than one bead. A
/// bead that `bd` refuses does not stop the change of the other beads, and
/// the error names the bead.
#[tokio::test]
async fn real_bd_writes_of_more_than_one_bead_change_each_bead() {
    if !enabled() {
        return;
    }
    let ws = Workspace::new();
    let client = BdCli::new(ws.config());
    let version = client.version().await.unwrap().semver();
    if version.is_none_or(|v| v < (1, 3, 0)) {
        eprintln!("skipped: the results are those of bd 1.3.4, not of bd {version:?}");
        return;
    }
    let alpha = ws.create(&["Alpha"]);
    let beta = ws.create(&["Beta"]);
    let epic = ws.create(&["Epic", "-t", "epic"]);
    let child = ws.create(&["Child", "--parent", epic.as_str()]);
    let missing = BeadId::from("zz-missing");
    let both = [alpha.clone(), beta.clone()];
    let with_missing = [alpha.clone(), missing.clone(), beta.clone()];
    let statuses = |ids: &[BeadId]| {
        let client = &client;
        let ids = ids.to_vec();
        async move {
            let mut statuses = Vec::new();
            for id in &ids {
                statuses.push(client.show(id).await.unwrap().status);
            }
            statuses
        }
    };
    // The check reads stderr: the short message can lose the end of the text.
    let failed = |result: Result<(), BeadsError>, text: &str| {
        let err = result.unwrap_err();
        assert!(
            matches!(&err, BeadsError::Failed { stderr, .. } if stderr.contains(text)),
            "expected {text:?}: {err:?}"
        );
    };

    client.claim_all(&both).await.unwrap();
    let detail = client.show(&beta).await.unwrap();
    assert_eq!(detail.status, BeadStatus::InProgress);
    assert!(detail.assignee.is_some());

    // An unknown id fails, and the other beads change.
    failed(
        client
            .set_status_all(&with_missing, BeadStatus::Blocked)
            .await,
        "1 of 3 issues failed to update",
    );
    assert_eq!(statuses(&both).await, [BeadStatus::Blocked; 2]);

    // `bd close` stops before the first change when it does not know an id.
    failed(client.close_all(&with_missing, "x").await, "zz-missing");
    assert_eq!(statuses(&both).await, [BeadStatus::Blocked; 2]);

    // A bead that `bd` refuses to close does not stop the other beads.
    let with_epic = [alpha.clone(), epic.clone(), beta.clone()];
    failed(client.close_all(&with_epic, "Done").await, "open child");
    assert_eq!(statuses(&both).await, [BeadStatus::Closed; 2]);
    assert_eq!(
        statuses(std::slice::from_ref(&epic)).await,
        [BeadStatus::Open]
    );
    let detail = client.show(&beta).await.unwrap();
    assert_eq!(detail.close_reason.as_deref(), Some("Done"));

    // A claim of a closed bead fails, and the open bead changes.
    failed(
        client.claim_all(&[alpha.clone(), child.clone()]).await,
        "not claimable",
    );
    assert_eq!(
        statuses(std::slice::from_ref(&child)).await,
        [BeadStatus::InProgress]
    );

    failed(client.reopen_all(&with_missing).await, "zz-missing");
    assert_eq!(statuses(&both).await, [BeadStatus::Open; 2]);
    // A reopen of a bead that is not closed is not a failure.
    client.reopen_all(&both).await.unwrap();
    client.close_all(&both, "").await.unwrap();
    assert_eq!(statuses(&both).await, [BeadStatus::Closed; 2]);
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
    assert_eq!(client.add_comment(&missing, "x").await, not_found);
}

/// The conditions of `bd update` make the claim of a free bead atomic. A
/// bead that is not free gives `false`, and `bd` changes nothing.
#[tokio::test]
async fn real_bd_claim_unassigned_takes_only_a_free_bead() {
    if !enabled() {
        return;
    }
    let ws = Workspace::new();
    let client = BdCli::new(ws.config());
    let version = client.version().await.unwrap().semver();
    if version.is_none_or(|v| v < (1, 3, 0)) {
        eprintln!("skipped: the results are those of bd 1.3.4, not of bd {version:?}");
        return;
    }
    let free = ws.create(&["Free"]);
    let assigned = ws.create(&["Assigned", "--assignee", "bob"]);
    let held = ws.create(&["Held"]);
    let closed = ws.create(&["Closed"]);
    let dash = ws.create(&["Dash"]);
    ws.bd(&["--actor", "other", "update", "--claim", "--", held.as_str()]);
    ws.bd(&["close", "--", closed.as_str()]);
    let state = |id: &BeadId| {
        let client = &client;
        let id = id.clone();
        async move {
            let detail = client.show(&id).await.unwrap();
            (detail.status, detail.assignee)
        }
    };
    let some = |name: &str| Some(name.to_owned());

    assert_eq!(client.claim_unassigned(&free, " alice ").await, Ok(true));
    assert_eq!(state(&free).await, (BeadStatus::InProgress, some("alice")));
    // A second call gives `false`, also for the same assignee.
    assert_eq!(client.claim_unassigned(&free, "alice").await, Ok(false));
    assert_eq!(client.claim_unassigned(&free, "carol").await, Ok(false));
    assert_eq!(state(&free).await, (BeadStatus::InProgress, some("alice")));

    // A bead that another actor holds.
    assert_eq!(client.claim_unassigned(&held, "alice").await, Ok(false));
    assert_eq!(state(&held).await, (BeadStatus::InProgress, some("other")));
    // An open bead with an assignee, and a closed bead.
    assert_eq!(client.claim_unassigned(&assigned, "alice").await, Ok(false));
    assert_eq!(state(&assigned).await, (BeadStatus::Open, some("bob")));
    assert_eq!(client.claim_unassigned(&closed, "alice").await, Ok(false));
    assert_eq!(state(&closed).await, (BeadStatus::Closed, None));

    // An assignee that starts with a dash stays a value.
    assert_eq!(client.claim_unassigned(&dash, "-u alice").await, Ok(true));
    assert_eq!(
        state(&dash).await,
        (BeadStatus::InProgress, some("-u alice"))
    );

    // A release removes only the claim of the given assignee.
    assert_eq!(client.release_claim(&free, "carol").await, Ok(false));
    assert_eq!(client.release_claim(&held, "alice").await, Ok(false));
    assert_eq!(client.release_claim(&assigned, "bob").await, Ok(false));
    assert_eq!(client.release_claim(&closed, "alice").await, Ok(false));
    assert_eq!(state(&held).await, (BeadStatus::InProgress, some("other")));
    assert_eq!(state(&free).await, (BeadStatus::InProgress, some("alice")));
    assert_eq!(client.release_claim(&dash, "-u alice").await, Ok(true));
    let (status, assignee) = state(&dash).await;
    assert_eq!(status, BeadStatus::Open);
    assert!(assignee.is_none_or(|assignee| assignee.is_empty()));
    assert_eq!(client.claim_unassigned(&dash, "alice").await, Ok(true));

    // Only a bead with the given status and the given assignee changes.
    let ended = ws.create(&["Ended", "--assignee", "bob"]);
    ws.bd(&["--actor", "bob", "close", "--", ended.as_str()]);
    let reopen = |id: &BeadId, assignee: Option<&'static str>| {
        let (client, id) = (&client, id.clone());
        async move {
            client
                .set_in_progress(&id, BeadStatus::Closed, assignee)
                .await
        }
    };
    assert_eq!(reopen(&ended, Some("alice")).await, Ok(false));
    assert_eq!(reopen(&ended, None).await, Ok(false));
    assert_eq!(state(&ended).await, (BeadStatus::Closed, some("bob")));
    assert_eq!(reopen(&ended, Some("bob")).await, Ok(true));
    assert_eq!(state(&ended).await, (BeadStatus::InProgress, some("bob")));
    assert_eq!(reopen(&ended, Some("bob")).await, Ok(false));
    assert_eq!(reopen(&assigned, Some("bob")).await, Ok(false));
    let started = client.set_in_progress(&assigned, BeadStatus::Open, Some("bob"));
    assert_eq!(started.await, Ok(true));
    assert_eq!(
        state(&assigned).await,
        (BeadStatus::InProgress, some("bob"))
    );
    assert_eq!(reopen(&closed, None).await, Ok(true));
    let (status, assignee) = state(&closed).await;
    assert_eq!(status, BeadStatus::InProgress);
    assert!(assignee.is_none_or(|assignee| assignee.is_empty()));

    let missing = BeadId::from("zz-missing");
    assert_eq!(
        client.claim_unassigned(&missing, "alice").await,
        Err(BeadsError::NotFound(missing))
    );
}

/// `bd dep add` 1.3.4 accepts a blocker that it does not know, so `BdCli`
/// reads the blocker first.
#[tokio::test]
async fn real_bd_add_dependency_adds_one_blocks_edge() {
    if !enabled() {
        return;
    }
    let ws = Workspace::new();
    let client = BdCli::new(ws.config());
    let version = client.version().await.unwrap().semver();
    if version.is_none_or(|v| v < (1, 3, 0)) {
        eprintln!("skipped: the results are those of bd 1.3.4, not of bd {version:?}");
        return;
    }
    let bead = ws.create(&["Dependent", "-p", "1"]);
    let blocker = ws.create(&["Blocker", "-p", "2"]);
    let ready = || {
        let client = &client;
        async move {
            let ready = client.ready().await.unwrap();
            ready.into_iter().map(|b| b.id).collect::<Vec<_>>()
        }
    };
    assert_eq!(ready().await, [bead.clone(), blocker.clone()]);

    client.add_dependency(&bead, &blocker).await.unwrap();
    client.add_dependency(&bead, &blocker).await.unwrap();
    let beads = client.list_all().await.unwrap();
    let listed = beads.iter().find(|b| b.id == bead).unwrap();
    assert_eq!(listed.deps().len(), 1, "two calls add one edge");
    let edge = &listed.deps()[0];
    assert_eq!(
        (&edge.issue_id, &edge.depends_on_id, edge.kind),
        (&bead, &blocker, DepKind::Blocks)
    );
    let detail = client.show(&bead).await.unwrap();
    assert_eq!(detail.dependencies.len(), 1);
    assert_eq!(
        (&detail.dependencies[0].id, detail.dependencies[0].kind),
        (&blocker, DepKind::Blocks)
    );
    assert_eq!(
        ready().await,
        std::slice::from_ref(&blocker),
        "the bead has a blocker"
    );

    let missing = BeadId::from("zz-missing");
    let not_found = Err(BeadsError::NotFound(missing.clone()));
    assert_eq!(client.add_dependency(&bead, &missing).await, not_found);
    assert_eq!(client.add_dependency(&missing, &blocker).await, not_found);
    let detail = client.show(&bead).await.unwrap();
    assert_eq!(detail.dependencies.len(), 1, "no edge to an unknown bead");

    // The check reads stderr: the short message can lose the end of the text.
    let failed = |result: Result<(), BeadsError>, text: &str| {
        let err = result.unwrap_err();
        assert!(
            matches!(&err, BeadsError::Failed { stderr, .. } if stderr.contains(text)),
            "expected {text:?}: {err:?}"
        );
    };
    failed(client.add_dependency(&bead, &bead).await, "self-dependency");
    failed(client.add_dependency(&blocker, &bead).await, "cycle");

    client.close(&blocker, "").await.unwrap();
    assert_eq!(
        ready().await,
        std::slice::from_ref(&bead),
        "the blocker is closed"
    );
}

#[tokio::test]
async fn real_bd_add_comment_keeps_a_text_that_starts_with_a_dash() {
    if !enabled() {
        return;
    }
    let ws = Workspace::new();
    let id = ws.create(&["Commented"]);
    let client = BdCli::new(ws.config());
    client
        .add_comment(&id, "-PR: https://example.test/pull/1")
        .await
        .unwrap();
    let comments = client.comments(&id).await.unwrap();
    assert_eq!(comments.len(), 1);
    assert_eq!(comments[0].text, "-PR: https://example.test/pull/1");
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
        labels: vec!["epic-label".to_owned()],
        ..NewBead::task("Epic")
    };
    let epic = client.create(&epic).await.unwrap();
    let child = NewBead {
        title: "-x --y".to_owned(),
        issue_type: "bug".to_owned(),
        priority: 0,
        parent: Some(epic.clone()),
        description: "-d *text*".to_owned(),
        design: "-g design".to_owned(),
        acceptance_criteria: "-a done".to_owned(),
        notes: "-n note".to_owned(),
        assignee: "-u alice".to_owned(),
        labels: vec!["b,c".to_owned(), "a\"q".to_owned()],
        metadata: [("text".to_owned(), "1.10".to_owned())].into(),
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
    assert_eq!(made.metadata["text"], "1.10");
    assert_eq!((made.issue_type.as_str(), made.priority), ("bug", 0));
    assert_eq!(made.parent.as_ref(), Some(&epic));
    let detail = client.show(&child).await.unwrap();
    assert_eq!(detail.description.as_deref(), Some("-d *text*"));
    assert_eq!(
        (
            detail.design.as_deref(),
            detail.acceptance_criteria.as_deref(),
            detail.notes.as_deref(),
            detail.assignee.as_deref(),
        ),
        (
            Some("-g design"),
            Some("-a done"),
            Some("-n note"),
            Some("-u alice")
        )
    );
    // `bd` adds the labels of the parent.
    assert_eq!(detail.labels, ["a\"q", "b,c", "epic-label"]);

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
        status: Some(BeadStatus::Blocked),
        priority: Some(0),
        parent: Some(Some(other.clone())),
        description: Some("-d *text*\nline two".to_owned()),
        design: Some("-g design".to_owned()),
        acceptance_criteria: Some("-a done".to_owned()),
        notes: Some("-n note".to_owned()),
        assignee: Some("-u alice".to_owned()),
        labels: Some(vec!["b,c".to_owned(), "a\"q".to_owned()]),
        metadata: [
            ("bdm_promote".to_owned(), Some("main".to_owned())),
            ("branch".to_owned(), Some("feature/a=b".to_owned())),
        ]
        .into(),
    };
    ws.bd(&["update", child.as_str(), "--set-metadata=other=kept"]);
    client.edit(&child, &all).await.unwrap();
    let detail = client.show(&child).await.unwrap();
    let values: Vec<&str> = detail.metadata.values().map(String::as_str).collect();
    assert_eq!(values, ["main", "feature/a=b", "kept"]);
    assert_eq!(detail.id, child, "the id does not change");
    assert_eq!(detail.title, "-x --y");
    assert_eq!((detail.issue_type.as_str(), detail.priority), ("bug", 0));
    assert_eq!(detail.status, BeadStatus::Blocked);
    assert_eq!(detail.parent.as_ref(), Some(&other));
    assert_eq!(detail.description.as_deref(), Some("-d *text*\nline two"));
    assert_eq!(
        (
            detail.design.as_deref(),
            detail.acceptance_criteria.as_deref(),
            detail.notes.as_deref(),
            detail.assignee.as_deref(),
        ),
        (
            Some("-g design"),
            Some("-a done"),
            Some("-n note"),
            Some("-u alice")
        )
    );
    assert_eq!(detail.labels, ["a\"q", "b,c"]);

    let remove = BeadEdit {
        parent: Some(None),
        description: Some(String::new()),
        design: Some(String::new()),
        acceptance_criteria: Some(String::new()),
        notes: Some(String::new()),
        assignee: Some(String::new()),
        labels: Some(Vec::new()),
        metadata: [
            ("bdm_promote".to_owned(), None),
            ("not_set".to_owned(), None),
        ]
        .into(),
        ..BeadEdit::default()
    };
    client.edit(&child, &remove).await.unwrap();
    let detail = client.show(&child).await.unwrap();
    let keys: Vec<&str> = detail.metadata.keys().map(String::as_str).collect();
    assert_eq!(keys, ["branch", "other"], "bd keeps the other keys");
    assert_eq!((detail.parent, detail.description), (None, None));
    assert_eq!(
        (
            detail.design,
            detail.acceptance_criteria,
            detail.notes,
            detail.assignee,
        ),
        (None, None, None, None)
    );
    assert!(detail.labels.is_empty());
    assert_eq!(detail.title, "-x --y", "a field without a change stays");
    let listed = client.list_all().await.unwrap();
    let made = listed.iter().find(|b| b.id == child).unwrap();
    assert_eq!(made.parent_id(), None);

    // The status `open` reopens a closed bead, also an epic.
    client.close(&epic, "done").await.unwrap();
    let reopen = BeadEdit {
        title: Some("Epic 2".to_owned()),
        status: Some(BeadStatus::Open),
        ..BeadEdit::default()
    };
    client.edit(&epic, &reopen).await.unwrap();
    let detail = client.show(&epic).await.unwrap();
    assert_eq!(
        (detail.title.as_str(), detail.status),
        ("Epic 2", BeadStatus::Open)
    );
    assert_eq!((detail.closed_at, detail.close_reason), (None, None));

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

#[tokio::test]
async fn real_bd_journal_names_each_changed_bead() {
    if !enabled() {
        return;
    }
    let ws = Workspace::new();
    ws.bd(&["config", "set", "events-journal", "true"]);
    let epic = ws.create(&["Epic", "-t", "epic"]);
    let child = ws.create(&["Child", "--parent", epic.as_str()]);
    let blocker = ws.create(&["Blocker"]);
    let gone = ws.create(&["Gone"]);
    ws.bd(&["dep", "add", child.as_str(), blocker.as_str()]);
    ws.bd(&["comments", "add", child.as_str(), "A comment"]);
    ws.bd(&["update", blocker.as_str(), "--title", "Blocker 2"]);
    ws.bd(&["close", blocker.as_str()]);
    ws.bd(&["delete", gone.as_str(), "--force"]);

    // The JSON of `bd events tail` (ARCHITECTURE 7.3).
    let text = ws.bd(&["events", "tail", "--since", "0", "--json"]);
    let lines: Vec<Value> = text
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let mut seen = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        assert_eq!(line["seq"].as_u64(), Some(i as u64 + 1), "{line}");
        assert!(line["ts"].is_string(), "{line}");
        let op = line["op"].as_str().unwrap();
        let id = BeadId::from(line["issue_id"].as_str().unwrap());
        match op {
            "delete" => assert!(line["issue"].is_null(), "{line}"),
            "dep_add" | "dep_remove" => assert!(line["dep"]["target"].is_string(), "{line}"),
            "comment" => assert!(line["comment"].is_object(), "{line}"),
            _ => assert_eq!(line["issue"]["id"].as_str(), Some(id.as_str()), "{line}"),
        }
        seen.push((op.to_owned(), id));
    }
    let expected = [
        ("create", &epic),
        ("create", &child),
        ("create", &blocker),
        ("create", &gone),
        ("dep_add", &child),
        ("comment", &child),
        ("update", &blocker),
        ("close", &blocker),
        ("delete", &gone),
    ];
    let mut rest = seen.iter();
    for (op, id) in expected {
        assert!(
            rest.any(|(o, i)| o == op && i == id),
            "no {op} of {id} in order: {seen:?}"
        );
    }

    // The follow gives the kept records, then each new record.
    let client = BdCli::new(ws.config());
    let mut journal = client.follow_journal(None);
    let last = lines.len() as u64;
    let mut record = next_record(&mut journal).await;
    while record.seq < last {
        record = next_record(&mut journal).await;
    }
    assert_eq!(record.seq, last);

    // The follow does not change the files of the workspace, so the watcher
    // stays quiet.
    let config = WatchConfig {
        fallback: None,
        ..WatchConfig::default()
    };
    let (_watcher, mut signals) = WorkspaceWatcher::start(ws.beads_dir(), config).unwrap();
    let signal = tokio::time::timeout(Duration::from_secs(3), signals.recv()).await;
    assert!(
        signal.is_err(),
        "the follow caused a reload signal: {signal:?}"
    );

    let write = Instant::now();
    ws.bd(&["update", child.as_str(), "--title", "Changed"]);
    let written = write.elapsed();
    let record = next_record(&mut journal).await;
    let recorded = write.elapsed();
    assert_eq!((record.op.as_str(), &record.issue_id), ("update", &child));
    assert_eq!(record.seq, last + 1);
    let signal = tokio::time::timeout(Duration::from_secs(30), signals.recv()).await;
    let signalled = write.elapsed();
    assert_eq!(signal, Ok(Some(ReloadReason::FilesChanged)));
    eprintln!(
        "bd update: {written:?}; journal record after {recorded:?}; watcher signal after {signalled:?}"
    );

    let some = client.list_some(&[child.clone(), gone]).await.unwrap();
    assert_eq!(some.len(), 1, "a deleted bead is not in the list");
    assert_eq!((&some[0].id, some[0].title.as_str()), (&child, "Changed"));
    assert_eq!(some[0].parent.as_ref(), Some(&epic));
    assert!(some[0].deps().iter().any(|d| d.depends_on_id == blocker));
}

/// The follow starts after a given record only when the journal has that
/// record. A record of another journal gives all kept records.
#[tokio::test]
async fn real_bd_follow_starts_after_a_record_of_this_journal() {
    if !enabled() {
        return;
    }
    let ws = Workspace::new();
    ws.bd(&["config", "set", "events-journal", "true"]);
    for title in ["One", "Two", "Three"] {
        ws.create(&[title]);
    }
    let client = BdCli::new(ws.config());
    let mut journal = client.follow_journal(None);
    let mut records = Vec::new();
    for _ in 0..3 {
        records.push(next_record(&mut journal).await);
    }
    drop(journal);
    assert_eq!(records.iter().map(|r| r.seq).collect::<Vec<_>>(), [1, 2, 3]);
    assert!(!records[1].ts.is_empty(), "{:?}", records[1]);

    let mut journal = client.follow_journal(Some(records[1].clone()));
    assert_eq!(next_record(&mut journal).await, records[2]);
    drop(journal);

    let other_clone = JournalRecord {
        ts: "2000-01-01T00:00:00Z".to_owned(),
        ..records[1].clone()
    };
    let above_the_head = JournalRecord {
        seq: 100,
        ..records[2].clone()
    };
    for after in [other_clone, above_the_head] {
        let mut journal = client.follow_journal(Some(after.clone()));
        assert_eq!(next_record(&mut journal).await, records[0], "{after:?}");
    }
}

#[tokio::test]
async fn real_bd_journal_off_stops_the_follow() {
    if !enabled() {
        return;
    }
    let ws = Workspace::new();
    ws.bd(&["config", "set", "events-journal", "false"]);
    let mut journal = BdCli::new(ws.config()).follow_journal(None);
    let event = tokio::time::timeout(Duration::from_secs(120), journal.recv()).await;
    assert_eq!(
        event,
        Ok(Some(JournalEvent::Stopped(JournalStop::Disabled)))
    );
}

#[tokio::test]
async fn real_bd_serve_matches_the_http_client() {
    if !enabled() {
        return;
    }
    let ws = Workspace::with_server();
    ws.bd(&["config", "set", "events-journal", "true"]);
    let epic = ws.create(&["Epic", "-t", "epic", "-p", "1"]);
    let child = ws.create(&["Child", "--parent", epic.as_str()]);
    let blocker = ws.create(&["Blocker", "-p", "0"]);
    ws.bd(&["dep", "add", child.as_str(), blocker.as_str()]);
    ws.bd(&["comments", "add", child.as_str(), "A *comment*"]);
    ws.bd(&["update", child.as_str(), "--set-metadata=bdm_promote=main"]);
    let serve = Serve::start(&ws);
    let client = HttpClient::new(HttpConfig {
        addr: serve.addr,
        token: None,
        actor: "contract".to_owned(),
        timeout: Duration::from_secs(120),
    });
    let cli = BdCli::new(ws.config());

    client.check(&ws.beads_dir()).await.unwrap();
    let other = tempfile::tempdir().unwrap();
    let err = client.check(other.path()).await.unwrap_err();
    assert!(matches!(err, BeadsError::Server { .. }), "{err:?}");
    let version = client.version().await.unwrap();
    assert!(
        version.semver().is_some_and(|v| v >= (1, 3, 0)),
        "{version:?}"
    );

    // The API gives the beads of the CLI.
    let by_id = |mut beads: Vec<beadmux_beads::Bead>| {
        beads.sort_by(|a, b| a.id.cmp(&b.id));
        beads
    };
    let listed = by_id(client.list_all().await.unwrap());
    assert_eq!(listed, by_id(cli.list_all().await.unwrap()));
    let find = |id: &BeadId| listed.iter().find(|b| &b.id == id).unwrap();
    assert_eq!(find(&child).parent.as_ref(), Some(&epic));
    assert_eq!(find(&child).metadata["bdm_promote"], "main");
    assert!(
        find(&child)
            .deps()
            .iter()
            .any(|d| d.kind == DepKind::Blocks && d.depends_on_id == blocker)
    );
    let some = client
        .list_some(&[child.clone(), BeadId::from("zz-missing")])
        .await
        .unwrap();
    assert_eq!(some.len(), 1);
    let ready: Vec<BeadId> = client
        .ready()
        .await
        .unwrap()
        .into_iter()
        .map(|b| b.id)
        .collect();
    assert_eq!(
        ready,
        [blocker.clone(), epic.clone()],
        "child has a blocker"
    );
    let detail = client.show(&child).await.unwrap();
    assert_eq!(detail, cli.show(&child).await.unwrap());
    assert!(
        detail
            .dependencies
            .iter()
            .any(|d| d.id == blocker && d.kind == DepKind::Blocks)
    );
    let comments = client.comments(&child).await.unwrap();
    assert_eq!(comments, cli.comments(&child).await.unwrap());
    assert_eq!(comments[0].text, "A *comment*");

    // The first read of the journal gives the head. Later writes give records.
    let mut journal = client.follow_journal(None);
    tokio::time::sleep(Duration::from_secs(2)).await;
    let write = Instant::now();
    client.claim(&blocker).await.unwrap();
    let record = next_record(&mut journal).await;
    eprintln!("bd serve: journal record after {:?}", write.elapsed());
    assert_eq!(record.issue_id, blocker);
    client.claim(&blocker).await.unwrap();
    let detail = client.show(&blocker).await.unwrap();
    assert_eq!(detail.status, BeadStatus::InProgress);
    assert_eq!(detail.assignee.as_deref(), Some("contract"));

    client
        .set_status(&child, BeadStatus::Deferred)
        .await
        .unwrap();
    assert_eq!(
        client.show(&child).await.unwrap().status,
        BeadStatus::Deferred
    );
    let err = client.close(&epic, "x").await.unwrap_err();
    assert!(
        matches!(&err, BeadsError::Http { status: 409, .. }),
        "an open child: {err:?}"
    );
    client.close(&blocker, "  -Done, see #4 ").await.unwrap();
    let detail = client.show(&blocker).await.unwrap();
    assert_eq!(detail.status, BeadStatus::Closed);
    assert_eq!(detail.close_reason.as_deref(), Some("-Done, see #4"));
    let err = client.claim(&blocker).await.unwrap_err();
    assert!(
        matches!(&err, BeadsError::Http { status: 409, .. }),
        "{err:?}"
    );
    client.reopen(&blocker).await.unwrap();
    client.reopen(&blocker).await.unwrap();
    assert_eq!(
        client.show(&blocker).await.unwrap().status,
        BeadStatus::Open
    );

    let new = NewBead {
        title: "-x --y".to_owned(),
        issue_type: "bug".to_owned(),
        priority: 0,
        parent: Some(epic.clone()),
        description: "-d *text*".to_owned(),
        design: "-g design".to_owned(),
        acceptance_criteria: "-a done".to_owned(),
        notes: "-n note".to_owned(),
        assignee: "alice".to_owned(),
        labels: vec!["b,c".to_owned(), "a".to_owned()],
        ..NewBead::default()
    };
    let made = client.create(&new).await.unwrap();
    let detail = cli.show(&made).await.unwrap();
    assert_eq!((detail.title.as_str(), detail.priority), ("-x --y", 0));
    assert_eq!(detail.parent.as_ref(), Some(&epic));
    assert_eq!(detail.description.as_deref(), Some("-d *text*"));
    let texts = |d: &beadmux_beads::BeadDetail| {
        (
            d.design.clone(),
            d.acceptance_criteria.clone(),
            d.notes.clone(),
            d.assignee.clone(),
        )
    };
    let some = |s: &str| Some(s.to_owned());
    assert_eq!(
        texts(&detail),
        (
            some("-g design"),
            some("-a done"),
            some("-n note"),
            some("alice")
        )
    );
    assert!(
        detail
            .labels
            .starts_with(&["a".to_owned(), "b,c".to_owned()]),
        "{:?}",
        detail.labels
    );
    let edit = BeadEdit {
        title: Some("Renamed".to_owned()),
        parent: Some(None),
        description: Some(String::new()),
        design: Some("New design".to_owned()),
        labels: Some(vec!["x".to_owned()]),
        ..BeadEdit::default()
    };
    client.edit(&made, &edit).await.unwrap();
    let detail = cli.show(&made).await.unwrap();
    assert_eq!(detail.title, "Renamed");
    assert_eq!((detail.parent, detail.description), (None, None));
    assert_eq!(detail.design.as_deref(), Some("New design"));
    assert_eq!(detail.labels, ["x"]);
    let remove = BeadEdit {
        design: Some(String::new()),
        acceptance_criteria: Some(String::new()),
        notes: Some(String::new()),
        assignee: Some(String::new()),
        labels: Some(Vec::new()),
        ..BeadEdit::default()
    };
    client.edit(&made, &remove).await.unwrap();
    let detail = cli.show(&made).await.unwrap();
    assert_eq!(texts(&detail), (None, None, None, None));
    assert!(detail.labels.is_empty());

    // `bd serve` answers a PATCH with the parent of another prefix with 200
    // and removes the parent. The client checks the parent first.
    let foreign = BeadId::from("zz-missing");
    let edit = BeadEdit {
        parent: Some(Some(epic.clone())),
        ..BeadEdit::default()
    };
    client.edit(&made, &edit).await.unwrap();
    let orphan = BeadEdit {
        parent: Some(Some(foreign.clone())),
        ..BeadEdit::default()
    };
    assert_eq!(
        client.edit(&made, &orphan).await,
        Err(BeadsError::NotFound(foreign))
    );
    assert_eq!(cli.show(&made).await.unwrap().parent.as_ref(), Some(&epic));

    let prefix = epic.as_str().rsplit_once('-').unwrap().0;
    let missing = BeadId::from(format!("{prefix}-missing").as_str());
    let not_found = Err(BeadsError::NotFound(missing.clone()));
    assert_eq!(client.show(&missing).await.map(drop), not_found);
    assert_eq!(client.claim(&missing).await, not_found);
    assert_eq!(client.close(&missing, "x").await, not_found);
    assert_eq!(client.reopen(&missing).await, not_found);
    let orphan = NewBead {
        parent: Some(missing.clone()),
        ..NewBead::task("Orphan")
    };
    assert_eq!(client.create(&orphan).await.map(drop), not_found);
    let orphan = BeadEdit {
        parent: Some(Some(missing.clone())),
        ..BeadEdit::default()
    };
    assert_eq!(client.edit(&made, &orphan).await, not_found);
    let title = BeadEdit {
        title: Some("T".to_owned()),
        ..BeadEdit::default()
    };
    assert_eq!(client.edit(&missing, &title).await, not_found);
    drop(journal);
    drop(serve);
}

/// `bdm beads` counts as the tree does. `bd stats` subtracts all blocked
/// beads, also those in progress, from the open beads.
#[tokio::test]
async fn the_bead_counts_are_those_of_the_tree() {
    if !enabled() {
        return;
    }
    let ws = Workspace::new();
    let client = BdCli::new(ws.config());
    let counts = async || BeadCounts::of(client.list_all().await.unwrap());
    assert_eq!(counts().await, BeadCounts::default());

    let blocker = ws.create(&["Blocker"]);
    let _ = ws.create(&["Open"]);
    let started = ws.create(&["Started"]);
    let waits = ws.create(&["Waits"]);
    let closed = ws.create(&["Closed"]);
    for bead in [&started, &waits] {
        ws.bd(&["dep", "add", bead.as_str(), blocker.as_str()]);
    }
    ws.bd(&["update", started.as_str(), "--status", "in_progress"]);
    ws.bd(&["close", closed.as_str()]);
    let expected = BeadCounts {
        ready: 2,
        in_progress: 0,
        blocked: 2,
        open: 3,
        deferred: 0,
        closed: 1,
    };
    assert_eq!(counts().await, expected);
    let ready: Value = serde_json::from_str(&ws.bd(&["ready", "--json"])).unwrap();
    assert_eq!(ready.as_array().unwrap().len(), expected.ready);
    let stats: Value = serde_json::from_str(&ws.bd(&["stats", "--json"])).unwrap();
    assert_eq!(stats["summary"]["ready_issues"], 1);
}

/// The facts of `bd linear pull` that the import of a course needs, with a
/// fake Linear server.
#[tokio::test]
async fn linear_pull_imports_one_issue_and_never_makes_a_second_bead() {
    if !enabled() {
        return;
    }
    let ws = Workspace::new();
    let client = BdCli::new(ws.config());
    // No server of Linear can get a request before the endpoint is set.
    ws.bd(&[
        "config",
        "set",
        "linear.api_endpoint",
        &beadmux_testutil::fake_linear(),
    ]);
    let team = beadmux_testutil::FAKE_LINEAR_TEAM;
    ws.bd(&["config", "set", "linear.team_id", team]);
    if std::env::var_os("LINEAR_API_KEY").is_none() {
        let missing = client.pull_linear("ENG-123").await.unwrap_err();
        assert!(missing.to_string().contains("authentication"), "{missing}");
    }
    ws.bd(&["config", "set", "linear.api_key", "lin_api_test"]);

    // Another number and a key with lowercase letters import nothing.
    for key in ["ENG-124", "eng-123"] {
        let report = client.pull_linear(key).await.unwrap();
        assert!(report.warnings[0].contains("not found"), "{report:?}");
        assert_eq!(client.external_beads("ENG").await.unwrap(), []);
    }
    // Two pulls at the same time, and one more.
    let (first, second) = tokio::join!(client.pull_linear("ENG-123"), async {
        client.pull_linear("ENG-123").await
    });
    assert!(first.is_ok() || second.is_ok(), "{first:?} {second:?}");
    client.pull_linear("ENG-123").await.unwrap();
    let found = client.external_beads("eng-123").await.unwrap();
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(
        found[0].external_ref,
        "https://linear.app/acme/issue/ENG-123"
    );
    assert_eq!(found[0].title, "Export the report");
    assert_eq!(found[0].status, BeadStatus::Open);

    // The search has the closed beads too.
    client.close(&found[0].id, "done").await.unwrap();
    let closed = client.external_beads("ENG-123").await.unwrap();
    assert_eq!(closed[0].status, BeadStatus::Closed);
}

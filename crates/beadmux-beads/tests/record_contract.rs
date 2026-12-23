//! Contract tests of the record commands against the real `bd`. They run
//! only when `BDM_CONTRACT_TESTS=1`. Each test makes a temporary workspace.

#![cfg(test)]

use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use beadmux_beads::{
    BdCli, BdCliConfig, BeadId, BeadStatus, BeadsClient, BeadsError, DepKind, Guard, Guarded,
    NewRecord, RecordUpdate,
};
use serde_json::{Value, json};
use tempfile::TempDir;

const LABEL: &str = "bdm-decision";
const KEY: &str = "bdm_decision";

fn enabled() -> bool {
    let on = std::env::var("BDM_CONTRACT_TESTS").as_deref() == Ok("1");
    if !on {
        eprintln!("skipped: set BDM_CONTRACT_TESTS=1 to run the contract tests");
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

    fn task(&self, title: &str) -> BeadId {
        let out = self.bd(&["create", "--title", title, "--type", "task", "--json"]);
        let value: Value = serde_json::from_str(&out).unwrap();
        BeadId::from(value["id"].as_str().unwrap())
    }

    fn client(&self) -> BdCli {
        BdCli::new(BdCliConfig {
            beads_dir: Some(self.beads_dir()),
            working_dir: Some(self.dir.path().to_path_buf()),
            // One `bd` run can take more than 15 seconds on a busy machine.
            timeout: Duration::from_secs(120),
            ..BdCliConfig::default()
        })
    }
}

fn record(blocks: &[&BeadId]) -> NewRecord {
    NewRecord {
        title: "Use A or B?".to_owned(),
        issue_type: "decision".to_owned(),
        priority: 2,
        description: "-A text with a dash at the start.".to_owned(),
        labels: vec![LABEL.to_owned(), "human".to_owned()],
        blocks: blocks.iter().map(|id| (*id).clone()).collect(),
        metadata_key: KEY.to_owned(),
        metadata: json!({"v": 1, "text": "a=b, c"}),
    }
}

fn update(guard: Guard) -> RecordUpdate {
    RecordUpdate {
        guard,
        status: None,
        assignee: None,
        metadata: None,
        append_notes: None,
    }
}

async fn ready_ids(client: &BdCli) -> Vec<BeadId> {
    let mut ids: Vec<BeadId> = client
        .ready()
        .await
        .unwrap()
        .into_iter()
        .map(|b| b.id)
        .collect();
    ids.sort();
    ids
}

#[tokio::test]
async fn real_bd_record_blocks_its_targets_and_keeps_its_metadata() {
    if !enabled() {
        return;
    }
    let ws = Workspace::new();
    let client = ws.client();
    let first = ws.task("First");
    let second = ws.task("Second");
    let free = ws.task("Free");

    let id = client
        .create_record(&record(&[&first, &second]))
        .await
        .unwrap();

    // The blocked beads are not ready. The record and the free bead are.
    let mut expected = vec![free.clone(), id.clone()];
    expected.sort();
    assert_eq!(ready_ids(&client).await, expected);

    let labeled = client.list_labeled(LABEL).await.unwrap();
    assert_eq!(labeled.len(), 1);
    let meta = &labeled[0];
    assert_eq!(meta.bead.id, id);
    assert_eq!(meta.bead.title, "Use A or B?");
    assert_eq!(meta.bead.issue_type, "decision");
    assert_eq!(meta.bead.status, BeadStatus::Open);
    assert_eq!(meta.bead.labels, [LABEL, "human"]);
    assert_eq!(
        meta.bead.description.as_deref(),
        Some("-A text with a dash at the start.")
    );
    assert_eq!(meta.bead.parent_id(), None);
    assert_eq!(
        meta.metadata,
        Some(json!({KEY: {"v": 1, "text": "a=b, c"}}))
    );

    // The dependency edge is on the blocked bead.
    let beads = client
        .list_some(std::slice::from_ref(&first))
        .await
        .unwrap();
    let edge = &beads[0].deps()[0];
    assert_eq!(edge.kind, DepKind::Blocks);
    assert_eq!(edge.issue_id, first);
    assert_eq!(edge.depends_on_id, id);

    assert_eq!(client.list_meta(&[]).await.unwrap(), []);
    let by_id = client
        .list_meta(&[id.clone(), BeadId::from("nope-1")])
        .await
        .unwrap();
    assert_eq!(by_id, labeled);
    assert_eq!(client.list_labeled("no-such-label").await.unwrap(), []);
    // A bead without metadata has `None`.
    let plain = client.list_meta(std::slice::from_ref(&free)).await.unwrap();
    assert_eq!(plain[0].metadata, None);
}

#[tokio::test]
async fn real_bd_guarded_update_writes_one_time() {
    if !enabled() {
        return;
    }
    let ws = Workspace::new();
    let client = ws.client();
    let target = ws.task("Target");
    let id = client.create_record(&record(&[&target])).await.unwrap();
    ws.bd(&["update", "--set-metadata", "other=kept", "--", id.as_str()]);

    // Defer: the guard holds one time.
    let defer = RecordUpdate {
        status: Some(BeadStatus::Deferred),
        metadata: Some((KEY.to_owned(), json!({"v": 1, "deferred": "a=b, c"}))),
        ..update(Guard::Status(BeadStatus::Open))
    };
    assert_eq!(
        client.update_guarded(&id, &defer).await.unwrap(),
        Guarded::Done
    );
    let lost = RecordUpdate {
        status: Some(BeadStatus::Closed),
        metadata: Some((KEY.to_owned(), json!({"v": 1, "lost": true}))),
        ..update(Guard::Status(BeadStatus::Open))
    };
    assert_eq!(
        client.update_guarded(&id, &lost).await.unwrap(),
        Guarded::Lost
    );
    let meta = client.list_meta(std::slice::from_ref(&id)).await.unwrap();
    assert_eq!(meta[0].bead.status, BeadStatus::Deferred);
    // `bd` stores the value of `--set-metadata` as a JSON string and keeps
    // the other keys.
    let metadata = meta[0].metadata.as_ref().unwrap();
    assert_eq!(metadata["other"], json!("kept"));
    let text = metadata[KEY].as_str().expect("a JSON string");
    let value: Value = serde_json::from_str(text).unwrap();
    assert_eq!(value, json!({"v": 1, "deferred": "a=b, c"}));
    // A deferred record is not ready and still blocks its target.
    assert_eq!(ready_ids(&client).await, []);

    // Answer: one update closes the record, removes the assignee and adds
    // the notes. The target becomes ready.
    ws.bd(&["update", "--assignee", "someone", "--", id.as_str()]);
    let answer = RecordUpdate {
        status: Some(BeadStatus::Closed),
        assignee: Some(String::new()),
        metadata: Some((KEY.to_owned(), json!({"v": 1, "answer": "A"}))),
        append_notes: Some("-Answer: A".to_owned()),
        ..update(Guard::Status(BeadStatus::Deferred))
    };
    assert_eq!(
        client.update_guarded(&id, &answer).await.unwrap(),
        Guarded::Done
    );
    assert_eq!(
        client.update_guarded(&id, &answer).await.unwrap(),
        Guarded::Lost
    );
    let meta = client.list_meta(std::slice::from_ref(&id)).await.unwrap();
    assert_eq!(meta[0].bead.status, BeadStatus::Closed);
    assert!(meta[0].bead.closed_at.is_some());
    assert_eq!(meta[0].bead.assignee.as_deref().unwrap_or_default(), "");
    assert_eq!(meta[0].bead.notes.as_deref(), Some("-Answer: A"));
    assert_eq!(ready_ids(&client).await, std::slice::from_ref(&target));
    // The target did not change.
    let beads = client
        .list_some(std::slice::from_ref(&target))
        .await
        .unwrap();
    assert_eq!(beads[0].status, BeadStatus::Open);

    // The delivery claim: the guard on the empty assignee holds one time,
    // also on a closed bead.
    let claim = RecordUpdate {
        assignee: Some("bdm-x".to_owned()),
        ..update(Guard::Unassigned)
    };
    assert_eq!(
        client.update_guarded(&id, &claim).await.unwrap(),
        Guarded::Done
    );
    let second = RecordUpdate {
        assignee: Some("bdm-y".to_owned()),
        ..update(Guard::Unassigned)
    };
    assert_eq!(
        client.update_guarded(&id, &second).await.unwrap(),
        Guarded::Lost
    );
    let meta = client.list_meta(std::slice::from_ref(&id)).await.unwrap();
    assert_eq!(meta[0].bead.assignee.as_deref(), Some("bdm-x"));
    assert_eq!(meta[0].bead.status, BeadStatus::Closed);
}

#[tokio::test]
async fn real_bd_record_commands_report_an_unknown_bead() {
    if !enabled() {
        return;
    }
    let ws = Workspace::new();
    let client = ws.client();
    let unknown = BeadId::from("nope-1");

    let error = client
        .create_record(&record(&[&unknown]))
        .await
        .unwrap_err();
    assert_eq!(error, BeadsError::NotFound(unknown.clone()));
    assert_eq!(client.list_labeled(LABEL).await.unwrap(), []);

    let change = RecordUpdate {
        status: Some(BeadStatus::Deferred),
        ..update(Guard::Status(BeadStatus::Open))
    };
    let error = client.update_guarded(&unknown, &change).await.unwrap_err();
    assert_eq!(error, BeadsError::NotFound(unknown));
}

//! Contract tests of the decisions module against the real `bd`. They run
//! only when `BDM_CONTRACT_TESTS=1`. Each test makes a temporary workspace.

#![cfg(test)]

use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use beadmux_beads::{BdCli, BdCliConfig, BeadId, BeadStatus, BeadsClient};
use beadmux_core::decisions::{
    Choice, DecisionError, DecisionOption, Decisions, DeliveryState, Flag, HUMAN_LABEL, Kind,
    LABEL, Question, Receiver, Reply, Resolution, StaleReason, State,
};
use tempfile::TempDir;

const SESSION: &str = "bdm-t-1";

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
        let value: serde_json::Value = serde_json::from_str(&out).unwrap();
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

fn question(target: &BeadId) -> Question {
    let option = |id: &str, label: &str| DecisionOption {
        id: id.to_owned(),
        label: label.to_owned(),
        consequence: Some(format!("The result of {id}, with a = and a , in it")),
    };
    Question {
        kind: Kind::TradeOff,
        title: "Use the cache or the database?".to_owned(),
        context: "-The cache is fast.\nThe database is correct.".to_owned(),
        target: Some(target.clone()),
        blocks: vec![target.clone()],
        options: vec![
            option("cache", "Use the cache"),
            option("db", "Use the database"),
        ],
        recommended: "db".to_owned(),
        rationale: "A wrong value costs more than a slow value.".to_owned(),
        proceed: "The tests of the reader.".to_owned(),
        evidence: vec!["src/read.rs:40".to_owned()],
        key: None,
        run: None,
        session: Some(SESSION.to_owned()),
        scope_token: None,
        supersedes: None,
    }
}

fn choose(option: &str) -> Reply {
    Reply {
        choice: Choice::Option(option.to_owned()),
        reason: Some("-Correct data first.".to_owned()),
    }
}

fn from_session(session: &str) -> Receiver {
    Receiver {
        session: Some(session.to_owned()),
        ..Receiver::default()
    }
}

async fn ready_ids(client: &BdCli) -> Vec<BeadId> {
    client
        .ready()
        .await
        .unwrap()
        .into_iter()
        .map(|b| b.id)
        .collect()
}

#[tokio::test]
async fn real_bd_keeps_one_question_one_answer_and_one_delivery() {
    if !enabled() {
        return;
    }
    let ws = Workspace::new();
    let client = ws.client();
    let target = ws.task("Read the value");
    let free = ws.task("Write the docs");
    let decisions = Decisions::new(client.clone(), "Operator");

    // One question for repeated asks. The target waits, the other work
    // continues.
    let asked = decisions.ask(&question(&target)).await.unwrap();
    assert!(asked.created);
    assert_eq!(asked.warnings, Vec::<String>::new());
    let id = asked.record.id.clone();
    let again = decisions.ask(&question(&target)).await.unwrap();
    assert!(!again.created);
    assert_eq!(again.record.id, id);
    assert_eq!(decisions.list().await.unwrap().len(), 1);
    let ready = ready_ids(&client).await;
    assert!(!ready.contains(&target));
    assert!(ready.contains(&free));
    // `bd human list` shows the record.
    let human = ws.bd(&["human", "list", "--json"]);
    assert!(human.contains(id.as_str()), "{human}");
    let bead = &client.list_some(std::slice::from_ref(&id)).await.unwrap()[0];
    assert_eq!(bead.issue_type, "decision");
    assert_eq!(bead.labels, [LABEL, HUMAN_LABEL]);
    assert!(
        bead.description
            .as_deref()
            .unwrap()
            .starts_with("-The cache is fast.")
    );

    // A deferral keeps the record open and the target blocked.
    let deferred = decisions
        .defer(&id, Some("After the review."))
        .await
        .unwrap();
    assert_eq!(deferred.state(), State::Deferred);
    assert_eq!(deferred.data.options.len(), 2);
    assert!(!ready_ids(&client).await.contains(&target));
    assert_eq!(
        decisions
            .deliver(&id, &from_session(SESSION))
            .await
            .unwrap_err(),
        DecisionError::NotAnswered {
            id: id.clone(),
            state: State::Deferred,
        }
    );

    // The answer closes only the record. The target is open and ready, and
    // it has one comment.
    let answered = decisions.answer(&id, &choose("cache")).await.unwrap();
    assert_eq!(answered.warnings, Vec::<String>::new());
    assert_eq!(answered.record.state(), State::Answered);
    assert_eq!(answered.record.delivery(), DeliveryState::Pending);
    let target_bead = &client
        .list_some(std::slice::from_ref(&target))
        .await
        .unwrap()[0];
    assert_eq!(target_bead.status, BeadStatus::Open);
    assert!(ready_ids(&client).await.contains(&target));
    let comments = client.comments(&target).await.unwrap();
    assert_eq!(comments.len(), 1);
    assert_eq!(
        comments[0].text,
        format!(
            "Decision {id} (Use the cache or the database?): option cache: Use the cache\n\
             Reason: -Correct data first."
        )
    );

    // A second answer changes nothing.
    let error = decisions.answer(&id, &choose("db")).await.unwrap_err();
    assert_eq!(
        error,
        DecisionError::AlreadyAnswered {
            id: id.clone(),
            by: "Operator".to_owned(),
        }
    );

    // A restart: a new service reads the answer and the reason from bd.
    let restarted = Decisions::new(ws.client(), "Second process");
    let record = restarted.get(&id).await.unwrap();
    let answer = record.answer().unwrap();
    assert_eq!(answer.resolution, Resolution::Option);
    assert_eq!(answer.option.as_deref(), Some("cache"));
    assert_eq!(answer.reason.as_deref(), Some("-Correct data first."));
    assert_eq!(answer.by, "Operator");
    assert_eq!(
        record.data.deferred.as_ref().unwrap().reason.as_deref(),
        Some("After the review.")
    );

    // The answer goes to the session that asked, one time.
    let error = restarted
        .deliver(&id, &from_session("bdm-t-2"))
        .await
        .unwrap_err();
    assert!(
        matches!(error, DecisionError::WrongReceiver { .. }),
        "{error:?}"
    );
    let delivered = restarted
        .deliver(&id, &from_session(SESSION))
        .await
        .unwrap();
    assert_eq!(delivered.delivery(), DeliveryState::Delivered);
    assert_eq!(delivered.assignee.as_deref(), Some(SESSION));
    assert_eq!(
        decisions
            .deliver(&id, &from_session(SESSION))
            .await
            .unwrap_err(),
        DecisionError::AlreadyDelivered {
            id: id.clone(),
            to: SESSION.to_owned(),
        }
    );
    assert_eq!(
        comments.len(),
        client.comments(&target).await.unwrap().len()
    );

    // No operation changes a bead that is not a decision record.
    assert_eq!(
        decisions.answer(&free, &choose("db")).await.unwrap_err(),
        DecisionError::NotARecord(free.clone())
    );
    let free_bead = &client.list_some(std::slice::from_ref(&free)).await.unwrap()[0];
    assert_eq!(free_bead.status, BeadStatus::Open);
}

#[tokio::test]
async fn real_bd_stale_target_and_external_answer() {
    if !enabled() {
        return;
    }
    let ws = Workspace::new();
    let client = ws.client();
    let target = ws.task("Read the value");
    let decisions = Decisions::new(client.clone(), "Operator");

    // The target closes after the answer: the answer is stale.
    let id = decisions.ask(&question(&target)).await.unwrap().record.id;
    ws.bd(&[
        "update",
        "--title",
        "Read the value and the time",
        "--",
        target.as_str(),
    ]);
    assert_eq!(
        decisions.inspect(&id).await.unwrap().flags,
        [Flag::TargetChanged]
    );
    decisions.answer(&id, &choose("db")).await.unwrap();
    assert_eq!(decisions.inspect(&id).await.unwrap().flags, []);
    ws.bd(&["close", "--reason", "Done by hand", "--", target.as_str()]);
    assert_eq!(
        decisions.inspect(&id).await.unwrap().flags,
        [Flag::TargetClosed]
    );
    let stale = DecisionError::Stale {
        id: id.clone(),
        reason: StaleReason::TargetClosed,
    };
    for _ in 0..2 {
        assert_eq!(
            decisions
                .deliver(&id, &from_session(SESSION))
                .await
                .unwrap_err(),
            stale
        );
    }
    let record = decisions.get(&id).await.unwrap();
    assert_eq!(record.delivery(), DeliveryState::Stale);
    assert_eq!(record.answer().unwrap().option.as_deref(), Some("db"));

    // `bd human respond` closes a record without bdm: an external answer.
    let second_target = ws.task("Write the value");
    let second = decisions
        .ask(&question(&second_target))
        .await
        .unwrap()
        .record
        .id;
    ws.bd(&[
        "human",
        "respond",
        second.as_str(),
        "-r",
        "Use the database.",
    ]);
    let inspection = decisions.inspect(&second).await.unwrap();
    assert_eq!(inspection.record.state(), State::Answered);
    let answer = inspection.record.answer().unwrap();
    assert_eq!(answer.resolution, Resolution::External);
    assert_eq!(
        inspection.response.as_deref(),
        Some("Response: Use the database.")
    );
    assert!(ready_ids(&client).await.contains(&second_target));
    assert!(matches!(
        decisions.answer(&second, &choose("db")).await.unwrap_err(),
        DecisionError::AlreadyAnswered { .. }
    ));
    // The asker takes the external answer one time.
    let delivered = decisions
        .deliver(&second, &from_session(SESSION))
        .await
        .unwrap();
    assert_eq!(delivered.delivery(), DeliveryState::Delivered);

    // A withdrawn question frees its target.
    let third_target = ws.task("Delete the value");
    let third = decisions
        .ask(&question(&third_target))
        .await
        .unwrap()
        .record
        .id;
    assert!(!ready_ids(&client).await.contains(&third_target));
    let withdrawn = decisions
        .withdraw(&third, Some("A new plan."))
        .await
        .unwrap();
    assert_eq!(withdrawn.state(), State::Closed);
    assert!(ready_ids(&client).await.contains(&third_target));
}

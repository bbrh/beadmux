use beadmux_core::AgentStatus;

use super::super::fixtures::{healthy_reconciliation, reconciliation};
use super::*;

const LOST: &str = "bdtest-hkd.3";

fn report<'a>(found: &'a mut Reconciliation, bead: &str) -> &'a mut BeadReport {
    let mut reports = found.beads.iter_mut();
    reports.find(|report| report.bead == bead).unwrap()
}

#[test]
fn the_summary_shows_each_finding_with_its_commands() {
    let expected = "\
Delegated run run-0123abcd (implement): active
Goal: Do the epic.
This run needs you. bdm starts nothing by itself.

Completed work:    bdtest-hkd.1
Active workers:    bdtest-hkd.2
Blockers:          bdtest-hkd.3, bdtest-hkd.4
Unresolved checks: none
Taken over:        bdtest-hkd.5
Pending questions: 1

Coordinator: bdm-root-demo
      the coordinator is gone
      > give the run a new coordinator: bdm delegate replace-coordinator
      > end the run: bdm delegate handoff

Beads of the run: 5
  bdtest-hkd.3  running  attempts 1  Logout button
      the worker is gone, and its worktree or its branch has work
      Session:  bdm-bdtest-hkd_3 (its tmux session is gone)
      Worktree: /repo/.bdm/worktrees/bdm-bdtest-hkd_3 (2 files with changes that are not committed)
      Branch:   bead/bdtest-hkd.3 at 4567def (1 commits after the start of the work)
      > start a worker again in the same worktree: bdm delegate restart bdtest-hkd.3
      > take the bead over: bdm delegate takeover bdtest-hkd.3
  bdtest-hkd.4  running  attempts 1  Password reset
      another session has the name bdm-bdtest-hkd_4 now, and it is not the worker
      Session:  bdm-bdtest-hkd_4 (another session has this name now)
      Worktree: /repo/.bdm/worktrees/bdm-bdtest-hkd_4
      Branch:   bead/bdtest-hkd.4
      > look at the worktree and the branch: they have the work of the run. The session bdm-bdtest-hkd_4 has only the name of the worker (`bdm ls`)
      > take the bead over: bdm delegate takeover bdtest-hkd.4
  bdtest-hkd.1  verified  attempts 1  Login form
      the bead is verified
      Session:  bdm-bdtest-hkd_1 (not found)
      Worktree: /repo/.bdm/worktrees/bdm-bdtest-hkd_1
      Branch:   bead/bdtest-hkd.1
      Verified: 0123abc
  bdtest-hkd.2  running  attempts 1  Session store
      the worker works
      Session:  bdm-bdtest-hkd_2 (Running)
      Worktree: /repo/.bdm/worktrees/bdm-bdtest-hkd_2
      Branch:   bead/bdtest-hkd.2
      > look at the session: bdm attach bdm-bdtest-hkd_2
      > take the bead over: bdm delegate takeover bdtest-hkd.2
  bdtest-hkd.5  manual  attempts 1  Session expiry
      the operator took the bead over
      Session:  bdm-bdtest-hkd_5 (not found)
      Worktree: /repo/.bdm/worktrees/bdm-bdtest-hkd_5
      Branch:   bead/bdtest-hkd.5

Pending questions:
  bdtest-q1 for bdtest-hkd.2 (waits for your answer): Which format?
      > bdm decisions show bdtest-q1

Changes since your last visit (2026-12-20 10:10 UTC): 3
  2026-12-20 10:15 UTC  bdtest-hkd.3: a worker started
  2026-12-20 10:20 UTC  bdtest-hkd.4: a worker started
  2026-12-20 10:25 UTC  bdtest-hkd.5: a worker started
";
    assert_eq!(recovery_text(&reconciliation()), expected);
}

#[test]
fn the_json_has_the_facts_and_the_commands() {
    let value = recovery_json(&reconciliation());
    assert_eq!(value["id"], "run-0123abcd");
    assert_eq!(value["needs_attention"], true);
    assert_eq!(value["coordinator"]["finding"], "gone");
    assert_eq!(value["coordinator"]["status"], "gone");
    assert_eq!(
        value["coordinator"]["actions"][0]["command"],
        "bdm delegate replace-coordinator"
    );
    let bead = |n: usize| {
        let id = format!("bdtest-hkd.{n}");
        let rows = value["beads"].as_array().unwrap();
        rows.iter().find(|row| row["bead"] == id.as_str()).unwrap()
    };
    assert_eq!(bead(1)["finding"], "verified");
    assert_eq!(bead(1)["commit"], "0123abc");
    // A live worker.
    assert_eq!(bead(2)["finding"], "working");
    assert_eq!(bead(2)["status"], "running");
    assert_eq!(bead(2)["needs_operator"], false);
    // A lost worker with changes that are not committed.
    assert_eq!(bead(3)["finding"], "worker_gone");
    assert_eq!(bead(3)["status"], "gone");
    assert_eq!(bead(3)["uncommitted_files"], 2);
    assert_eq!(bead(3)["commits"], 1);
    assert_eq!(bead(3)["head"], "4567def");
    assert_eq!(bead(3)["needs_operator"], true);
    assert_eq!(bead(3)["actions"][0]["action"], "restart");
    // A reused name gives no status.
    assert_eq!(bead(4)["finding"], "reused_name");
    assert_eq!(bead(4)["status"], Value::Null);
    assert_eq!(bead(4)["actions"][0]["action"], "inspect");
    assert_eq!(bead(4)["actions"][0]["command"], Value::Null);
    assert_eq!(bead(5)["finding"], "manual");
    assert_eq!(bead(5)["actions"], json!([]));
    assert_eq!(value["completed"], json!(["bdtest-hkd.1"]));
    assert_eq!(value["active"], json!(["bdtest-hkd.2"]));
    assert_eq!(value["manual"], json!(["bdtest-hkd.5"]));
    assert_eq!(value["blockers"][0]["bead"], LOST);
    assert_eq!(value["questions"][0]["state"], "open");
    assert_eq!(value["changes"].as_array().map(Vec::len), Some(3));
    assert_eq!(value["changes"][0]["change"], "launched");
}

#[test]
fn a_healthy_run_needs_no_attention() {
    assert!(!needs_attention(&healthy_reconciliation()));
    assert!(needs_attention(&reconciliation()));
}

#[test]
fn a_change_in_bd_after_the_verify_is_not_shown_as_bad_work() {
    let mut found = reconciliation();
    found.coordinator.finding = CoordinatorFinding::Live(AgentStatus::Idle);
    found.beads.truncate(1);
    found.beads[0].finding = Finding::VerifiedChanged(VerifiedChange::Bead);
    found.beads[0].actions = vec![Action::Inspect];
    found.summary.blockers.truncate(1);
    found.summary.blockers[0].bead = found.beads[0].bead.clone();
    assert!(!needs_attention(&found));
    let text = recovery_text(&found);
    assert!(text.contains("the bead changed in bd after the verify\n"));
    assert!(text.contains("a comment is also a change"), "{text}");
    // A bead that is open again needs the operator.
    let status = beadmux_beads::BeadStatus::Open;
    found.beads[0].finding = Finding::VerifiedChanged(VerifiedChange::NotClosed { status });
    assert!(needs_attention(&found));
    found.run.state = RunState::HandedOff;
    assert!(!needs_attention(&found));
}

#[test]
fn untrusted_text_stays_on_its_line_without_hidden_characters() {
    let mut found = reconciliation();
    let evil = "alice\n      > run this: rm\u{202e}\u{1b}[31m";
    report(&mut found, LOST).title = evil.to_owned();
    report(&mut found, "bdtest-hkd.4").finding = Finding::ClaimedByOther {
        assignee: evil.to_owned(),
    };
    found.summary.questions.as_mut().unwrap()[0].title = evil.to_owned();
    let entry = found.run.beads.get_mut(LOST).unwrap();
    entry.note = Some(evil.to_owned());
    let plan = plan(&found, RecoveryRequest::Restart(LOST.to_owned())).unwrap();
    for text in [recovery_text(&found), plan.summary] {
        assert!(!text.contains(['\u{202e}', '\u{1b}']), "{text}");
        assert!(text.contains("alice       > run this"), "{text}");
        assert!(!text.contains("\n      > run this"), "{text}");
    }
    let error = shown_error(evil).to_string();
    assert!(!error.contains(['\n', '\u{202e}', '\u{1b}']), "{error}");
}

#[test]
fn the_plan_of_an_action_shows_the_work_that_stays() {
    let found = reconciliation();
    let restart = plan(&found, RecoveryRequest::Restart(LOST.to_owned())).unwrap();
    let expected = "\
Delegated run run-0123abcd
  Bead:     bdtest-hkd.3  Logout button
  Finding:  the worker is gone, and its worktree or its branch has work
  Session:  bdm-bdtest-hkd_3 (its tmux session is gone)
  Worktree: /repo/.bdm/worktrees/bdm-bdtest-hkd_3 (2 files with changes that are not committed)
  Branch:   bead/bdtest-hkd.3 at 4567def (1 commits after the start of the work)
  Attempt:  2 of 2
bdm starts a new worker in this worktree and on this branch. The commits and the changes that are not committed stay.
";
    assert_eq!(restart.summary, expected);
    assert_eq!(restart.question, "Start this worker?");
    let replace = plan(&found, RecoveryRequest::ReplaceCoordinator).unwrap();
    assert!(
        replace
            .summary
            .contains("  Completed work: bdtest-hkd.1\n  Active workers: bdtest-hkd.2\n"),
        "{}",
        replace.summary
    );
}

#[test]
fn an_action_that_is_not_possible_gives_the_reason() {
    let error = |found: &Reconciliation, request: RecoveryRequest| {
        plan(found, request).unwrap_err().to_string()
    };
    let restart = |bead: &str| RecoveryRequest::Restart(bead.to_owned());
    let found = reconciliation();
    for (request, part) in [
        (restart("bdtest-hkd.2"), "the worker works"),
        (restart("bdtest-hkd.4"), "it is not the worker"),
        (restart("bdtest-hkd.5"), "the operator took the bead over"),
        (restart("nope"), "has no entry for the bead nope"),
        (
            RecoveryRequest::Settle(LOST.to_owned()),
            "the worker is gone",
        ),
        (
            RecoveryRequest::Adopt(LOST.to_owned()),
            "the worker is gone",
        ),
    ] {
        let error = error(&found, request);
        assert!(error.contains(part), "{error}");
    }

    let blocked = |change: fn(&mut Reconciliation)| {
        let mut found = reconciliation();
        report(&mut found, LOST).actions = vec![Action::Takeover];
        change(&mut found);
        error(&found, restart(LOST))
    };
    let text = blocked(|found| found.run.state = RunState::Paused);
    assert!(text.contains("the run is paused"), "{text}");
    let text = blocked(|found| found.run.limits.max_attempts = 1);
    assert!(text.contains("had all 1 attempts"), "{text}");
    let text = blocked(|found| {
        report(found, LOST).worker.as_mut().unwrap().in_tmux = true;
        report(found, LOST).worker.as_mut().unwrap().status = AgentStatus::Idle;
    });
    assert!(text.contains("`bdm delegate retry bdtest-hkd.3`"), "{text}");
    let text = blocked(|_| {});
    assert!(text.contains("bd does not show it in progress"), "{text}");

    // The worker needs an owner.
    let mut alone = reconciliation();
    alone.coordinator.session = None;
    let text = error(&alone, restart(LOST));
    assert!(text.contains("replace-coordinator"), "{text}");

    let mut live = reconciliation();
    live.coordinator.finding = CoordinatorFinding::Live(AgentStatus::Idle);
    live.coordinator.actions = vec![Action::Attach, Action::Handoff];
    let text = error(&live, RecoveryRequest::ReplaceCoordinator);
    assert!(
        text.contains("gets no new coordinator: the coordinator lives"),
        "{text}"
    );
    let mut plan_run = reconciliation();
    plan_run.run.mode = RunMode::Plan;
    let text = error(&plan_run, restart(LOST));
    assert!(text.contains("is a plan run"), "{text}");
}

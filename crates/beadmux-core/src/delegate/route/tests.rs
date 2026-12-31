use beadmux_beads::fake::dependency;
use beadmux_beads::{BeadId, BeadStatus, BeadsClient, DepKind};
use chrono::TimeDelta;

use super::*;
use crate::capacity::ProviderCapacity;
use crate::delegate::caller::StepCaller;
use crate::delegate::dispatch::{Checks, DispatchReport, pause, resume};
use crate::delegate::fixture::{
    BEAD, CLAIMANT, COORDINATOR, Point, Stop, WORKER, World, git, session,
};
use crate::delegate::reconcile::{Finding, InterruptedWorker};
use crate::delegate::run::{AttemptKind, AttemptPhase, BeadEntry, BeadState, ROUTED_RUN_VERSION};
use crate::delegate::{DelegateError, Result, brief, report as run_report};
use crate::routing::samples::{claude, codex, names, profile, report, routing};
use crate::session::model::AgentStatus;

const SECOND: &str = "x-2";
const DEPENDENT: &str = "x-3";

/// The settings of the operator. The type `codex` has only one profile.
fn settings() -> RoutingConfig {
    let mut settings = routing();
    let only = names(&["quick"]);
    settings.preferred.insert("codex".to_owned(), only);
    settings
}

/// A routed run with a live coordinator and the free beads `x-1` and `x-2`.
async fn routed(max_workers: u8, max_attempts: u8) -> World {
    let world = World::fresh(max_workers, max_attempts).await;
    let approval = settings().approve(&BTreeMap::new()).unwrap();
    world.update(|run| {
        run.version = ROUTED_RUN_VERSION;
        run.routing = Some(approval.policy);
    });
    limits(&world, claude(20.0, 20.0), codex(20.0));
    world
}

fn limits(world: &World, claude: ProviderCapacity, codex: ProviderCapacity) {
    world.host.routing.lock().unwrap().report = Some(report(claude, codex));
}

fn tasks(tasks: &[(&str, &str, &str)]) -> Tasks {
    let given = tasks.iter().map(|(bead, kind, complexity)| {
        let classification = Classification {
            kind: (*kind).to_owned(),
            complexity: (*complexity).to_owned(),
        };
        ((*bead).to_owned(), classification)
    });
    given.collect()
}

async fn try_dispatch(world: &World, given: &[(&str, &str, &str)]) -> Result<DispatchReport> {
    let now = world.host.machine.now();
    let steps = world.operator();
    steps.dispatch(&world.id, &[], &tasks(given), now).await
}

async fn dispatch(world: &World, given: &[(&str, &str, &str)]) -> DispatchReport {
    try_dispatch(world, given).await.unwrap()
}

/// The started beads with the name and the agent of the profile.
fn started(report: &DispatchReport) -> Vec<(&str, &str, &str)> {
    let started = report.started.iter();
    started
        .map(|start| {
            let route = start.route.as_ref().unwrap();
            let agent = route.choice.agent.as_str();
            (start.bead.as_str(), route.profile.as_str(), agent)
        })
        .collect()
}

fn held<'a>(report: &'a DispatchReport, bead: &str) -> &'a HoldReason {
    let held = report.held.iter().find(|held| held.bead == bead);
    &held.unwrap_or_else(|| panic!("{bead} is not held")).reason
}

async fn assert_untouched(world: &World, bead: &str) {
    let detail = world.beads.show(&BeadId::new(bead)).await.unwrap();
    assert_eq!((detail.status, detail.assignee), (BeadStatus::Open, None));
    assert!(!world.record().beads.contains_key(bead));
}

fn choices(world: &World) -> Vec<(String, Option<Profile>)> {
    world.host.choices.lock().unwrap().clone()
}

fn reads(world: &World) -> usize {
    world.host.routing.lock().unwrap().reads.len()
}

#[tokio::test]
async fn two_beads_get_the_profiles_of_their_tasks_from_one_read() {
    let world = routed(2, 2).await;
    let given = [(BEAD, "fix", "complex"), (SECOND, "docs", "routine")];
    let done = dispatch(&world, &given).await;
    let expected = [(BEAD, "deep", "claude"), (SECOND, "quick", "codex")];
    assert_eq!(started(&done), expected);
    assert_eq!(reads(&world), 1);

    let large = profile("claude", "large");
    let mini = profile("codex", "mini");
    let expected = [
        (BEAD.to_owned(), Some(large.clone())),
        (SECOND.to_owned(), Some(mini)),
    ];
    assert_eq!(choices(&world), expected);

    let entry = world.entry();
    let route = entry.route().unwrap();
    assert_eq!((&route.choice, route.code), (&large, RouteCode::Preferred));
    assert_eq!(route.task.to_string(), "fix (complex)");
    assert!(!route.reason.is_empty());
    let text = std::fs::read_to_string(world.store.record_file(&world.id).unwrap()).unwrap();
    let value: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(value["version"], 3);
    let route = &value["beads"][BEAD]["history"][0]["route"];
    assert_eq!(route["agent"], "claude");
    assert_eq!(route["model"], "large");
    assert_eq!(route["effort"], "high");
    assert_eq!(route["code"], "preferred");
    let task = serde_json::json!({"type": "fix", "complexity": "complex"});
    assert_eq!(route["task"], task);
    let mut fields: Vec<&String> = route.as_object().unwrap().keys().collect();
    fields.sort();
    let expected = [
        "agent", "at", "code", "effort", "model", "profile", "reason", "task",
    ];
    assert_eq!(fields, expected);

    let text = run_report(&world.operator().status(&world.id).await.unwrap());
    assert!(text.contains("Workers: an approved profile for each bead"));
    assert!(text.contains("attempt 1: profile deep (agent claude, model large"));
    assert!(!text.contains("the default agent\nClaimant"), "{text}");
}

#[tokio::test]
async fn the_next_profile_of_the_list_replaces_one_without_capacity() {
    let world = routed(1, 2).await;
    limits(&world, claude(20.0, 20.0), codex(95.0));
    let done = dispatch(&world, &[(BEAD, "docs", "routine")]).await;
    assert_eq!(started(&done), [(BEAD, "other", "claude")]);
    let entry = world.entry();
    let route = entry.route().unwrap();
    assert_eq!(route.code, RouteCode::Fallback);
    assert!(route.reason.contains("not quick: "), "{}", route.reason);
}

#[tokio::test]
async fn a_capacity_hold_uses_nothing_and_ends_after_the_reset() {
    let world = routed(1, 2).await;
    limits(&world, claude(20.0, 20.0), codex(95.0));
    let given = [(BEAD, "codex", "routine"), (SECOND, "fix", "complex")];
    let done = dispatch(&world, &given).await;
    // The one slot goes to the other bead.
    assert_eq!(started(&done), [(SECOND, "deep", "claude")]);
    let reason = held(&done, BEAD);
    assert_eq!(reason.name(), "capacity");
    assert!(!reason.needs_operator());
    let text = reason.to_string();
    assert!(text.contains("no approved profile qualifies now for codex (routine)"));
    assert!(text.contains("the next known reset is at "), "{text}");
    assert!(text.contains("not quick: "), "{text}");
    let HoldReason::Capacity(answer) = reason else {
        panic!("{reason:?}");
    };
    assert!(matches!(
        &answer.outcome,
        Outcome::Hold { next_reset: Some(reset), .. } if reset.profile == "quick"
    ));
    assert_untouched(&world, BEAD).await;

    world.update(|run| run.limits.max_workers = 2);
    limits(&world, claude(20.0, 20.0), codex(1.0));
    let done = dispatch(&world, &[(BEAD, "codex", "routine")]).await;
    assert_eq!(started(&done), [(BEAD, "quick", "codex")]);
    assert_eq!(world.entry().attempts, 1);
}

#[tokio::test]
async fn a_worker_of_the_same_dispatch_counts_for_the_next_bead() {
    // 17 percent are left. The reserve is 15, and a worker needs 2 more.
    let world = routed(2, 2).await;
    limits(&world, claude(83.0, 20.0), codex(20.0));
    let given = [(BEAD, "fix", "complex"), (SECOND, "fix", "complex")];
    let done = dispatch(&world, &given).await;
    let expected = [(BEAD, "deep", "claude"), (SECOND, "quick", "codex")];
    assert_eq!(started(&done), expected);
}

#[tokio::test]
async fn a_bead_without_a_known_classification_does_not_start() {
    let world = routed(2, 2).await;
    let done = dispatch(&world, &[(BEAD, "deep", "routine")]).await;
    assert!(done.started.is_empty());
    let text = held(&done, BEAD).to_string();
    assert_eq!(held(&done, BEAD).name(), "unknown_task");
    assert!(text.contains("The types are codex, docs, fix"), "{text}");
    assert_eq!(held(&done, SECOND).name(), "not_classified");
    let done = dispatch(&world, &[(BEAD, "fix", "hard")]).await;
    assert_eq!(held(&done, BEAD).name(), "unknown_task");
    for bead in [BEAD, SECOND] {
        assert_untouched(&world, bead).await;
    }
    assert_eq!(reads(&world), 0);
}

#[tokio::test]
async fn a_classification_without_a_use_starts_nothing() {
    let world = routed(2, 2).await;
    let given = [(BEAD, "fix", "routine"), ("x-9", "fix", "routine")];
    let refused = try_dispatch(&world, &given).await.unwrap_err();
    assert!(matches!(refused, DelegateError::TaskWithoutBead { bead } if bead == "x-9"));
    assert_untouched(&world, BEAD).await;

    let fixed = World::fresh(2, 2).await;
    let refused = try_dispatch(&fixed, &given[..1]).await.unwrap_err();
    assert!(matches!(refused, DelegateError::NotRouted { .. }));
    assert_untouched(&fixed, BEAD).await;
}

#[tokio::test]
async fn without_the_usage_limits_nothing_starts() {
    let world = routed(2, 2).await;
    world.host.routing.lock().unwrap().report = None;
    let refused = try_dispatch(&world, &[(BEAD, "fix", "routine")]).await;
    assert!(matches!(refused, Err(DelegateError::RouteFacts(_))));
    assert_untouched(&world, BEAD).await;
}

#[tokio::test]
async fn a_paused_run_selects_no_profile() {
    let world = routed(1, 2).await;
    let given = [(BEAD, "fix", "complex")];
    let now = world.host.machine.now();
    pause(&world.store, &world.id, now).await.unwrap();
    try_dispatch(&world, &given).await.unwrap_err();
    assert_eq!(reads(&world), 0);
    assert_untouched(&world, BEAD).await;
    resume(&world.store, &world.id, now).await.unwrap();
    assert_eq!(dispatch(&world, &given).await.started.len(), 1);
}

#[tokio::test]
async fn a_later_configuration_only_removes_choices() {
    // The project now permits one approved profile and one that is not.
    let world = routed(1, 2).await;
    world.host.routing.lock().unwrap().allowed = Some(names(&["quick", "open"]));
    let done = dispatch(&world, &[(BEAD, "fix", "complex")]).await;
    assert_eq!(started(&done), [(BEAD, "quick", "codex")]);

    // The global file has no definition of the agent any more.
    let world = routed(1, 2).await;
    world.host.routing.lock().unwrap().removed = names(&["claude"]);
    let done = dispatch(&world, &[(BEAD, "fix", "complex")]).await;
    assert_eq!(started(&done), [(BEAD, "quick", "codex")]);

    // Nothing is left. A wait does not help.
    let world = routed(1, 2).await;
    world.host.routing.lock().unwrap().allowed = Some(names(&["open"]));
    let done = dispatch(&world, &[(BEAD, "fix", "complex")]).await;
    assert!(held(&done, BEAD).needs_operator());
    assert_untouched(&world, BEAD).await;
}

#[tokio::test]
async fn the_coordinator_gets_only_the_approved_profiles() {
    let world = routed(1, 2).await;
    let coordinator = world.record().coordinator_identity().unwrap();
    assert_eq!(coordinator.name, COORDINATOR);
    let caller: StepCaller = session(&coordinator);
    let steps = world.steps(&caller);
    let now = world.host.machine.now();
    // The names of a profile and of an agent are not a classification.
    for kind in ["open", "opencode", "deep"] {
        let given = tasks(&[(BEAD, kind, "routine")]);
        let done = steps.dispatch(&world.id, &[], &given, now).await.unwrap();
        assert_eq!(held(&done, BEAD).name(), "unknown_task");
    }
    let policy = world.record().routing;
    let given = tasks(&[(BEAD, "fix", "routine")]);
    let done = steps.dispatch(&world.id, &[], &given, now).await.unwrap();
    assert_eq!(started(&done), [(BEAD, "quick", "codex")]);
    assert_eq!(world.record().routing, policy);
}

#[tokio::test]
async fn a_retry_goes_to_the_same_session_with_the_same_choice() {
    let world = routed(1, 2).await;
    dispatch(&world, &[(BEAD, "fix", "complex")]).await;
    let first = world.entry().route().cloned();
    limits(&world, claude(99.0, 99.0), codex(1.0));
    let change = |s: &mut crate::delegate::reconcile::SeenSession| s.status = AgentStatus::Idle;
    world.host.change(WORKER, change);
    let now = world.host.machine.now();
    let steps = world.operator();
    steps.retry(&world.id, BEAD, "More.", now).await.unwrap();
    let entry = world.entry();
    assert_eq!(entry.history[1].kind, AttemptKind::Retry);
    assert_eq!((entry.attempts, entry.history[1].route.clone()), (2, first));
    assert_eq!((choices(&world).len(), reads(&world)), (1, 1));
}

#[tokio::test]
async fn a_restart_has_the_recorded_choice_or_does_not_start() {
    let world = routed(1, 3).await;
    dispatch(&world, &[(BEAD, "fix", "complex")]).await;
    let first = world.entry().route().cloned();
    world.host.reboot();
    limits(&world, claude(99.0, 99.0), codex(1.0));
    world.host.routing.lock().unwrap().allowed = Some(Vec::new());
    let done = world.restart().await.unwrap();
    assert_eq!(done.route, first);
    let large = Some(profile("claude", "large"));
    assert_eq!(choices(&world)[1], (BEAD.to_owned(), large));
    assert_eq!(world.entry().route().cloned(), first);
    assert_eq!(reads(&world), 1);

    world.host.reboot();
    world.update_entry(|entry| {
        for attempt in &mut entry.history {
            attempt.route = None;
        }
    });
    let refused = world.restart().await.unwrap_err().to_string();
    assert!(refused.contains("does not have the profile"), "{refused}");
    assert_eq!(choices(&world).len(), 2);
}

#[tokio::test]
async fn an_interrupted_launch_keeps_its_choice() {
    let given = tasks(&[(BEAD, "fix", "complex")]);
    let now = chrono::Utc::now();

    // The choice is in the record before the claim.
    let world = routed(1, 3).await;
    let steps = world.operator();
    let step = steps.dispatch(&world.id, &[], &given, now);
    world.crash_at(Stop::Before(Point::Claim), step).await;
    let attempt = world.entry().history[0].clone();
    assert_eq!(attempt.phase, AttemptPhase::Claiming);
    assert_eq!(attempt.route.unwrap().profile, "deep");
    // After the operator settled it, the next dispatch selects again.
    world.host.machine.skip(TimeDelta::minutes(5));
    assert_eq!(world.settle().await.unwrap().state, BeadState::Failed);
    limits(&world, claude(99.0, 99.0), codex(1.0));
    let done = dispatch(&world, &[(BEAD, "fix", "complex")]).await;
    assert_eq!(started(&done), [(BEAD, "quick", "codex")]);

    // The session started. The operator adopts it.
    for adopted in [None, Some(profile("claude", "small"))] {
        let world = routed(1, 3).await;
        let steps = world.operator();
        world
            .crash(steps.dispatch(&world.id, &[], &given, now))
            .await;
        let finding = world.finding().await;
        let is_certain = matches!(
            finding,
            Finding::Interrupted {
                worker: InterruptedWorker::Certain(_),
                ..
            }
        );
        assert!(is_certain, "{finding:?}");
        world.host.routing.lock().unwrap().adopted = adopted.clone();
        world.adopt().await.unwrap();
        let entry = world.entry();
        let expected = adopted.unwrap_or_else(|| profile("claude", "large"));
        assert_eq!(entry.route().unwrap().choice, expected);
    }
}

#[tokio::test]
async fn a_new_coordinator_gets_the_same_policy() {
    let world = routed(1, 2).await;
    dispatch(&world, &[(BEAD, "fix", "complex")]).await;
    let policy = world.record().routing;
    world.host.exit(COORDINATOR);
    let run = world.replace().await.unwrap();
    assert_eq!(run.routing, policy);
    let text = brief(&run);
    assert!(text.contains("--task <bead>=<type>:<complexity>"));
    assert!(text.contains("- fix, complex: deep, then quick"), "{text}");
}

/// A run record with the fields of the version, as an older `bdm` wrote it.
fn old_record(world: &World, version: u32) -> String {
    let newer = r#""coordinator_start": null, "coordinator_intent": null, "replaced": [],"#;
    let newer = if version == 2 { newer } else { "" };
    format!(
        r#"{{
  "version": {version}, "id": "{}", "mode": "implement", "state": "active", "goal": "Do it.",
  "scope": {{"epic": null, "beads": ["x-1", "x-2"]}},
  "limits": {{"max_workers": 2, "max_attempts": 2}},
  "coordinator": {{"agent": null, "model": null, "effort": null}},
  "coordinator_session": null, {newer}
  "worker": {{"agent": "codex", "model": "m", "effort": "high"}},
  "claimant": "{}", "project_root": "/repo",
  "created_at": "2026-12-20T10:00:00Z", "updated_at": "2026-12-20T10:00:00Z",
  "ended_at": null, "note": null, "beads": {{}}, "applied": {{}}
}}"#,
        world.id,
        crate::delegate::fixture::CLAIMANT
    )
}

#[tokio::test]
async fn an_old_run_goes_on_with_its_fixed_worker() {
    for version in [1, 2] {
        let world = World::fresh(2, 2).await;
        let path = world.store.record_file(&world.id).unwrap();
        std::fs::write(&path, old_record(&world, version)).unwrap();
        let now = world.host.machine.now();
        pause(&world.store, &world.id, now).await.unwrap();
        resume(&world.store, &world.id, now).await.unwrap();
        let done = dispatch(&world, &[]).await;
        assert_eq!(done.started.len(), 2);
        assert!(done.started.iter().all(|start| start.route.is_none()));
        let fixed = [(BEAD.to_owned(), None), (SECOND.to_owned(), None)];
        assert_eq!((choices(&world), reads(&world)), (fixed.to_vec(), 0));
        let run = world.record();
        assert_eq!(run.worker.agent.as_deref(), Some("codex"));
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("\"version\": 2,"));
        assert!(!text.contains("\"rout"), "{text}");
    }
}

#[tokio::test]
async fn a_routed_bead_of_another_person_gets_no_failed_check_and_no_prompt() {
    let world = routed(1, 2).await;
    dispatch(&world, &[(BEAD, "fix", "complex")]).await;
    world.idle();
    let steps = world.operator();
    let now = world.host.machine.now();

    world.assign("").await;
    let before = world.record();
    let refused = steps.retry(&world.id, BEAD, "More.", now).await;
    let refused = refused.unwrap_err().to_string();
    assert!(refused.contains("no assignee"), "{refused}");

    world.assign(CLAIMANT).await;
    let id = BeadId::new(BEAD);
    world.beads.close(&id, "done").await.unwrap();
    let step = steps.verify(&world.id, BEAD, Checks::Failed, None, now);
    let stop = Stop::Before(Point::SetStatus);
    let taken = world.assign("alice");
    let refused = world.host.machine.during(stop, step, taken).await;
    assert!(
        matches!(refused, Err(DelegateError::Refused { .. })),
        "{refused:?}"
    );
    assert_eq!(world.bead().await.status, BeadStatus::Closed);
    assert!(world.host.prompts().is_empty());
    assert_eq!(world.record(), before);
}

#[tokio::test]
async fn a_settle_after_a_refused_adopt_lets_the_next_dispatch_select_again() {
    let world = routed(1, 3).await;
    let given = tasks(&[(BEAD, "fix", "complex")]);
    let steps = world.operator();
    let now = world.host.machine.now();
    world
        .crash(steps.dispatch(&world.id, &[], &given, now))
        .await;
    *world.host.adoption.lock().unwrap() = Err("other commits".to_owned());
    assert!(world.adopt().await.is_err());
    world.host.exit(WORKER);
    let settled = world.settle().await.unwrap();
    assert_eq!((settled.state, settled.released), (BeadState::Failed, true));
    // The settled session is not the worker, so its choice does not count.
    assert_eq!(world.entry().route(), None);

    world.host.remove(WORKER);
    limits(&world, claude(99.0, 99.0), codex(1.0));
    let report = dispatch(&world, &[(BEAD, "fix", "complex")]).await;
    assert_eq!(started(&report), [(BEAD, "quick", "codex")]);
}

#[tokio::test]
async fn a_settled_restart_keeps_the_recorded_choice_for_the_next_restart() {
    let world = routed(1, 3).await;
    dispatch(&world, &[(BEAD, "fix", "complex")]).await;
    let first = world.entry().route().cloned();
    assert!(first.is_some());
    world.host.reboot();
    let seen = world.finding().await;
    let steps = world.operator();
    world.crash(steps.restart(&world.id, BEAD, &seen)).await;
    *world.host.adoption.lock().unwrap() = Err("no worktree".to_owned());
    assert!(world.adopt().await.is_err());
    world.host.exit(WORKER);
    let settled = world.settle().await.unwrap();
    assert_eq!(
        (settled.state, settled.released),
        (BeadState::Failed, false)
    );
    assert_eq!(world.entry().route().cloned(), first);

    limits(&world, claude(99.0, 99.0), codex(1.0));
    let done = world.restart().await.unwrap();
    assert_eq!(done.route, first);
    let large = Some(profile("claude", "large"));
    assert_eq!(choices(&world).last().unwrap().1, large);
}

#[tokio::test]
async fn separate_blockers_hold_before_the_profile_is_selected() {
    let world = routed(2, 2).await;
    let repo = &world.host.repo;
    let mut beads = world.beads.list_all().await.unwrap();
    let on_second = dependency(DEPENDENT, SECOND, DepKind::Blocks);
    beads[2].dependencies.as_mut().unwrap().push(on_second);
    world.beads.set_beads(beads);
    for bead in [BEAD, SECOND] {
        let branch = format!("bead/{bead}");
        git(repo, &["checkout", "-q", "-b", &branch, "main"]);
        std::fs::write(repo.join(bead), "work").unwrap();
        git(repo, &["add", bead]);
        git(repo, &["commit", "-q", "-m", bead]);
        let mut entry = BeadEntry::new(BeadState::Verified, world.host.machine.now());
        entry.commit = Some(git(repo, &["rev-parse", "HEAD"]));
        entry.branch = Some(branch);
        world.update(|run| {
            run.beads.insert(bead.to_owned(), entry);
        });
        world.beads.close(&BeadId::new(bead), "done").await.unwrap();
    }
    git(repo, &["checkout", "-q", "main"]);

    // With and without a task, the hold is the same, and nobody reads the
    // usage limits.
    let task = [(DEPENDENT, "fix", "complex")];
    for given in [&[][..], &task[..]] {
        let report = dispatch(&world, given).await;
        assert!(report.started.is_empty());
        assert!(matches!(held(&report, DEPENDENT), HoldReason::Separate(_)));
        assert_untouched(&world, DEPENDENT).await;
        assert_eq!(reads(&world), 0);
    }
    for bead in [BEAD, SECOND] {
        let branch = format!("bead/{bead}");
        git(repo, &["merge", "-q", "--no-ff", "-m", "merge", &branch]);
    }
    let report = dispatch(&world, &task).await;
    assert_eq!(started(&report), [(DEPENDENT, "deep", "claude")]);
}

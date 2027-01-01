//! The preview and the start of a coordinated run, with the real runtime and a
//! fake tmux.

use beadmux_core::delegate::{
    BeadEntry, BeadState, RunMode, RunState, RunStore, SessionIdentity, handoff,
};
use beadmux_core::finish::At;
use beadmux_core::runs::Source;
use beadmux_core::start::{Ask, CoordinatedRequest};
use chrono::Utc;

use super::*;

/// The epic `e` with a ready, a blocked, an excluded and a manually owned bead.
async fn world() -> World {
    let world = World::new().await;
    let mut epic = bead("e", "The epic");
    epic.issue_type = "epic".to_owned();
    let child = |id: &str| {
        let mut bead = bead(id, &format!("Title {id}"));
        bead.parent = Some("e".into());
        bead
    };
    let mut blocked = child("e.2");
    let on = beadmux_beads::fake::dependency("e.2", "e.1", beadmux_beads::DepKind::Blocks);
    blocked.dependencies = Some(vec![on]);
    let mut manual = child("e.4");
    manual.status = BeadStatus::InProgress;
    manual.assignee = Some("alice".to_owned());
    let others = [bead("x-1", "One"), bead("x-2", "Two")];
    let beads = [epic, child("e.1"), blocked, child("e.3"), manual];
    world
        .beads
        .set_beads(beads.into_iter().chain(others).collect());
    world
}

fn implement() -> CoordinatedRequest {
    CoordinatedRequest {
        epic: Some("e".to_owned()),
        excluded: vec!["e.3".to_owned()],
        ..CoordinatedRequest::new(RunMode::Implement)
    }
}

fn of(request: CoordinatedRequest) -> Request {
    Request::Coordinated(Box::new(request))
}

fn store(world: &World) -> RunStore {
    RunStore::for_workspace(world.runtime.paths(), &world.runtime.options().workspace)
}

async fn accepted(world: &World, request: CoordinatedRequest) -> anyhow::Result<String> {
    let starter = world.starter();
    let preview = starter.preview(of(request)).await?;
    let yes = preview.accept();
    Ok(starter.start(preview, Some(&yes)).await?.run())
}

fn refused(result: anyhow::Result<String>) -> String {
    format!("{:#}", result.unwrap_err())
}

#[tokio::test]
async fn a_coordinated_run_starts_only_with_the_yes_to_its_preview() {
    let world = world().await;
    let starter = world.starter();
    let preview = starter.preview(of(implement())).await.unwrap();
    let Some(Ask::Coordinate(plan)) = preview.asks() else {
        panic!("no question");
    };
    assert!(
        plan.summary.contains("the epic e without e.3"),
        "{}",
        plan.summary
    );
    assert!(plan.summary.contains("3 in the scope"), "{}", plan.summary);
    assert_eq!(preview.finish().at, At::Branches);
    // The preview writes no record, claims no bead and starts no session.
    assert!(store(&world).list().unwrap().is_empty());
    assert!(world.sessions().is_empty());

    let no_yes = starter.start(preview.clone(), None).await;
    assert!(no_yes.unwrap_err().to_string().contains("needs the yes"));
    let mut wider = implement();
    wider.excluded.clear();
    let other = starter.preview(of(wider)).await.unwrap().accept();
    let changed = starter.start(preview.clone(), Some(&other)).await;
    assert!(changed.unwrap_err().to_string().contains("not the one"));
    let yes = preview.accept();
    let id = "run-00000000".to_owned();
    let queued = starter.start_queued(preview.clone(), Some(&yes), id).await;
    assert!(
        queued
            .unwrap_err()
            .to_string()
            .contains("cannot wait in the queue")
    );
    assert!(store(&world).list().unwrap().is_empty());
    assert!(world.sessions().is_empty());

    // One run with one agent. The run starts no worker itself.
    let id = starter.start(preview, Some(&yes)).await.unwrap().run();
    assert_eq!(world.sessions().len(), 1);
    assert_eq!(world.status("e.1").await, BeadStatus::Open);
    let runs = world.runs().await;
    assert_eq!(runs.len(), 1);
    assert_eq!(
        (runs[0].id.as_str(), runs[0].source),
        (id.as_str(), Source::Delegated)
    );
    let work: Vec<_> = runs[0]
        .work
        .iter()
        .map(|w| (w.bead.as_str(), w.label()))
        .collect();
    let none = "not started";
    assert_eq!(work, [("e.1", none), ("e.2", none), ("e.4", none)]);

    // A second coordinator is not possible, also with an old preview.
    assert!(refused(accepted(&world, implement()).await).contains("is not ended"));
    assert_eq!(world.sessions().len(), 1);
}

#[tokio::test]
async fn separate_starts_on_the_same_selection_give_separate_runs() {
    let world = world().await;
    for bead in ["x-1", "x-2"] {
        let started = world.start(agent(bead, StartOptions::default())).await;
        started.unwrap();
    }
    assert!(store(&world).list().unwrap().is_empty());
    let runs = world.runs().await;
    assert_eq!(runs.len(), 2);
    assert!(runs.iter().all(|run| run.source == Source::Session));
    assert!(
        runs.iter()
            .all(|run| run.work.is_empty() && run.combined.is_none())
    );
}

#[tokio::test]
async fn the_settings_and_the_caller_must_permit_a_coordinated_run() {
    let mut world = world().await;
    let name = "bdm-x-1".to_owned();
    for caller in [
        StepCaller::Session(SessionIdentity::unknown(&name)),
        StepCaller::Unknown(name.clone()),
    ] {
        let starter = Starter::new(&world.runtime, &world.config, &world.beads, caller);
        let error = starter.preview(of(implement())).await.unwrap_err();
        assert!(error.to_string().contains("only the operator"), "{error}");
        // The preview of the operator helps no agent.
        let preview = world.starter().preview(of(implement())).await.unwrap();
        let yes = preview.accept();
        let error = starter.start(preview, Some(&yes)).await.unwrap_err();
        assert!(error.to_string().contains("only the operator"), "{error}");
    }
    // The operator turned the runs off after the preview.
    let preview = world.starter().preview(of(implement())).await.unwrap();
    let yes = preview.accept();
    world.config.delegate.enabled = false;
    let error = world
        .starter()
        .start(preview, Some(&yes))
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("delegate.enabled = false"),
        "{error}"
    );
    let error = refused(accepted(&world, implement()).await);
    assert!(error.contains("delegate.enabled = false"), "{error}");
    assert!(store(&world).list().unwrap().is_empty());
    assert!(world.sessions().is_empty());
}

#[tokio::test]
async fn an_old_open_run_gets_no_second_coordinator() {
    let world = world().await;
    let text = include_str!("../../../../beadmux-core/tests/fixtures/run_v1.json");
    let probe = accepted(&world, implement()).await.unwrap();
    let runs = store(&world).run_dir(&probe).unwrap();
    let runs = runs.parent().unwrap().to_owned();
    std::fs::remove_dir_all(runs.join(&probe)).unwrap();
    let record = runs.join("run-0123abcd/run.json");
    std::fs::create_dir_all(record.parent().unwrap()).unwrap();
    std::fs::write(&record, text).unwrap();

    for mode in [RunMode::Implement, RunMode::Plan] {
        let request = CoordinatedRequest {
            excluded: Vec::new(),
            mode,
            ..implement()
        };
        let error = refused(accepted(&world, request).await);
        assert!(error.contains("run-0123abcd is not ended"), "{error}");
    }
    assert_eq!(world.sessions().len(), 1, "only the probe");
    let runs = world.runs().await;
    assert!(runs.iter().any(|run| run.id == "run-0123abcd"));
    assert_eq!(std::fs::read_to_string(&record).unwrap(), text);
}

#[tokio::test]
async fn each_preset_ends_without_the_others() {
    let world = world().await;
    let plan = CoordinatedRequest {
        epic: Some("e".to_owned()),
        ..CoordinatedRequest::new(RunMode::Plan)
    };
    let first = accepted(&world, plan).await.unwrap();
    let records = store(&world);
    let end = async |id: &str| {
        let note = Some("done".to_owned());
        handoff(&records, &StepCaller::Operator, id, note, Utc::now()).await
    };
    end(&first).await.unwrap();
    let second = accepted(&world, implement()).await.unwrap();
    assert_ne!(first, second);
    // No verified bead: a part of the work does not become a proposal.
    let deliver = CoordinatedRequest::new(RunMode::Deliver);
    assert!(refused(accepted(&world, deliver.clone()).await).contains("is not ended"));
    end(&second).await.unwrap();
    assert!(refused(accepted(&world, deliver.clone()).await).contains("no verified bead"));

    // The state alone is no evidence: the record has no passed check.
    let head = "1".repeat(40);
    let update = store(&world).update(&second, Utc::now(), |run| {
        let now = Utc::now();
        let mut entry = BeadEntry::new(BeadState::Verified, now);
        entry.claim(1, None, None, now);
        entry.verified(head, None);
        entry.branch = Some("bead/e.1".to_owned());
        run.beads.insert("e.1".to_owned(), entry);
        Ok(())
    });
    update.unwrap();
    let error = refused(accepted(&world, deliver).await);
    assert!(error.contains("no passed check"), "{error}");
    let states = store(&world)
        .list()
        .unwrap()
        .into_iter()
        .map(|run| run.state);
    assert!(states.eq([RunState::HandedOff, RunState::HandedOff]));
}

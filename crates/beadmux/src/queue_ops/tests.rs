//! The operator start of a queued workflow that publishes. No test reaches a
//! remote service: only the driver publishes, and the fake `tmux` starts none.

use std::path::PathBuf;

use beadmux_beads::fake::{FakeBeadsClient, bead};
use beadmux_core::Config;
use beadmux_core::course::{Fact, examples};
use beadmux_core::start::{Issue, Mode, Steps};

use super::*;
use crate::course_worker::tests::{config, git, runtime};

struct World {
    _dir: tempfile::TempDir,
    base: PathBuf,
    config: Config,
    runtime: Runtime,
    beads: FakeBeadsClient,
}

impl World {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap();
        let mut config = config(&base);
        config.delegate.checks = crate::tui::testutil::machine().config.delegate.checks;
        let runtime = runtime(&base, &config).await;
        let url = "git@github.com:acme/app.git";
        git(&base.join("project"), &["remote", "add", "origin", url]);
        Self {
            _dir: dir,
            base,
            config,
            runtime,
            beads: FakeBeadsClient::with_beads(vec![bead("x-1", "One"), bead("x-2", "Two")]),
        }
    }

    fn ops(&self, caller: Option<&str>) -> QueueOps<'_> {
        let options = self.runtime.options();
        let env = Delegation {
            config: &self.config,
            paths: self.runtime.paths(),
            workspace: &options.workspace,
            project_root: &options.project_root,
            beads: &self.beads,
            runtime: Some(&self.runtime),
            caller: caller.map(str::to_owned),
        };
        QueueOps::new(env, &self.runtime)
    }

    fn store(&self) -> QueueStore {
        self.ops(None).store
    }

    fn entry(&self, id: &str) -> QueueEntry {
        self.store().load().unwrap().entry(id).unwrap().clone()
    }

    /// Adds the publishing workflow on `id` as the operator. Gives its run.
    async fn add(&self, id: &str) -> String {
        let ops = self.ops(None);
        let new = ops.check_add(id, None).await.unwrap();
        let plan = ops.preview(request(id)).await.unwrap();
        ops.add_workflow(new, &plan, Some(wish())).await.unwrap();
        self.entry(id).run()
    }

    fn has_voyage(&self, run: &str) -> bool {
        let options = self.runtime.options();
        CourseStore::for_workspace(self.runtime.paths(), &options.workspace).has_voyage(run)
    }

    /// Changes the workflow of the first entry in the file, as a project
    /// session can.
    fn edit(&self, change: impl FnOnce(&mut serde_json::Value)) {
        let file = self.store().record_file();
        let text = std::fs::read_to_string(&file).unwrap();
        let mut value = serde_json::from_str(&text).unwrap();
        change(&mut value);
        std::fs::write(file, value.to_string()).unwrap();
    }
}

fn wish() -> Grant {
    Grant {
        remote: "origin".to_owned(),
        any_path: true,
        ..Grant::default()
    }
}

fn request(id: &str) -> WorkflowRequest {
    WorkflowRequest {
        issue: Issue::Bead(id.to_owned()),
        steps: Steps::Given(Box::new(examples::ci_before_pr())),
        inputs: [(Fact::Target, "main".to_owned())].into(),
        mode: Mode::Real(Some(wish())),
    }
}

#[tokio::test]
async fn the_operator_starts_a_workflow_that_publishes_with_its_queue_id() {
    let world = World::new().await;
    let run = world.add("x-1").await;
    let ops = world.ops(None);
    let (entry, preview) = ops.check_start(&run).await.unwrap();
    // A look starts nothing.
    assert!(!world.has_voyage(&run));
    assert_eq!(world.entry("x-1").start, None);
    let consent = preview.accept();
    let started = ops.start(entry, preview, &consent).await.unwrap();
    assert_eq!(started.run(), run);
    assert!(world.has_voyage(&run));
    assert!(world.store().load().unwrap().entries.is_empty());
    assert!(ops.check_start(&run).await.is_err());
}

#[tokio::test]
async fn an_agent_and_an_entry_without_approval_start_nothing() {
    let world = World::new().await;
    let run = world.add("x-1").await;
    let refused = world.ops(Some("bdm-nope")).check_start(&run).await;
    assert!(refused.is_err());
    world.edit(|record| record["entries"][0]["approved_at"] = serde_json::Value::Null);
    let refused = world.ops(None).check_start(&run).await;
    let refused = refused.err().unwrap().to_string();
    assert!(refused.contains("approval of the operator"), "{refused}");
    assert!(!world.has_voyage(&run));
}

#[tokio::test]
async fn an_edit_after_the_preview_stops_the_start() {
    let world = World::new().await;
    let run = world.add("x-1").await;
    let ops = world.ops(None);
    let (entry, preview) = ops.check_start(&run).await.unwrap();
    let consent = preview.accept();
    world.edit(|record| record["entries"][0]["workflow"]["inputs"]["target"] = "other".into());
    assert!(ops.start(entry, preview, &consent).await.is_err());
    assert!(!world.has_voyage(&run));
    // The next look checks the changed plan with the present rules.
    let refused = ops.check_start(&run).await.err().unwrap();
    assert!(format!("{refused:#}").contains("other"), "{refused:#}");
}

#[tokio::test]
async fn the_answer_to_one_plan_does_not_start_another_one() {
    let world = World::new().await;
    let (one, two) = (world.add("x-1").await, world.add("x-2").await);
    let ops = world.ops(None);
    let (_, preview) = ops.check_start(&one).await.unwrap();
    let consent = preview.accept();
    let (entry, preview) = ops.check_start(&two).await.unwrap();
    assert!(ops.start(entry, preview, &consent).await.is_err());
    assert!(!world.has_voyage(&one) && !world.has_voyage(&two));
    // The entry stays and shows the reason.
    let start = world.entry("x-2").start.unwrap();
    assert!(!start.running && start.error.is_some());
}

#[tokio::test]
async fn a_rule_that_changed_since_the_add_holds_the_entry() {
    let world = World::new().await;
    let run = world.add("x-1").await;
    git(&world.base.join("project"), &["remote", "remove", "origin"]);
    let refused = world.ops(None).check_start(&run).await.err().unwrap();
    assert!(
        format!("{refused:#}").contains("no such remote"),
        "{refused:#}"
    );
    assert!(!world.has_voyage(&run));
}

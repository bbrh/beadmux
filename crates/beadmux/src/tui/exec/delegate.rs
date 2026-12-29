//! The commands of the Delegate window (ARCHITECTURE 8.21). Each command
//! uses the operations of [`crate::delegate`], as `bdm delegate` does, so
//! the TUI and the CLI have the same checks.

use beadmux_core::delegate::RunStatus;

use super::Executor;
use crate::delegate::{DelegateEnv, Delegation};
use crate::tui::app::{DelegateCmd, DelegateMsg, Msg};

impl Executor {
    /// Runs one command of the Delegate window in the background.
    pub(super) fn run_delegate(&self, cmd: DelegateCmd) {
        let env = self.delegate.clone();
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let msg = step(&env, cmd)
                .await
                .unwrap_or_else(|error| DelegateMsg::Failed(format!("{error:#}")));
            let _ = tx.send(Msg::Delegate(msg));
        });
    }
}

/// Runs the command `cmd` and gives its result.
async fn step(env: &DelegateEnv, cmd: DelegateCmd) -> anyhow::Result<DelegateMsg> {
    let delegation = env.delegation();
    let text = match cmd {
        DelegateCmd::Open => {
            return Ok(DelegateMsg::Opened {
                run: delegation.status(None).await?.map(Box::new),
                claimant: env.claimant().await,
            });
        }
        DelegateCmd::Preview => {
            let (text, plan) = delegation.proposal_to_accept().await?;
            let summary = plan.summary();
            return Ok(DelegateMsg::Preview { text, summary });
        }
        DelegateCmd::Start { request, size } => {
            let plan = delegation.plan_start(&request).await?;
            let run = delegation.start(plan, size).await?;
            format!(
                "Started the delegated run {} with the coordinator session {}.",
                run.id,
                run.coordinator_session.as_deref().unwrap_or_default()
            )
        }
        DelegateCmd::Pause => {
            let run = delegation.pause().await?;
            format!(
                "The delegated run {} is paused. The workers that run continue.",
                run.id
            )
        }
        DelegateCmd::Resume => {
            let run = delegation.resume().await?;
            format!("The delegated run {} is active again.", run.id)
        }
        DelegateCmd::Handoff => {
            let run = delegation.handoff().await?;
            format!(
                "The delegated run {} is ended. bdm stopped no session.",
                run.id
            )
        }
        DelegateCmd::Takeover(bead) => {
            delegation.takeover(&bead).await?;
            format!("The bead {bead} is now yours. The run does not touch it again.")
        }
        DelegateCmd::Apply(text) => {
            let report = delegation.accept(&text).await?;
            format!(
                "The accept made {} beads and {} dependencies. It started no session.",
                report.created.len(),
                report.dependencies.len()
            )
        }
    };
    Ok(DelegateMsg::Done {
        text,
        run: run_after(&delegation).await,
    })
}

/// The run after a command that did its work. A status that `bdm` cannot
/// read does not hide the result of the command.
async fn run_after(delegation: &Delegation<'_>) -> Option<Box<RunStatus>> {
    match delegation.status(None).await {
        Ok(run) => run.map(Box::new),
        Err(error) => {
            tracing::warn!(%error, "cannot read the delegated run after a command");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use beadmux_beads::fake::{FakeBeadsClient, bead};
    use beadmux_core::delegate::{
        BeadState, NewRun, RunAgent, RunLimits, RunMode, RunScope, RunState, RunStore,
    };
    use beadmux_core::{Config, Paths};
    use chrono::Utc;

    use super::*;

    /// A project without tmux. `bd` has the epic `t-e` with two children.
    struct Fixture {
        _dir: tempfile::TempDir,
        env: DelegateEnv,
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        std::fs::create_dir_all(project.join(".beads")).unwrap();
        let mut epic = bead("t-e", "The epic");
        epic.issue_type = "epic".to_owned();
        let child = |id: &str| {
            let mut bead = bead(id, &format!("Title {id}"));
            bead.parent = Some("t-e".into());
            bead
        };
        let beads = FakeBeadsClient::with_beads(vec![epic, child("t-e.1"), child("t-e.2")]);
        let env = DelegateEnv {
            config: Arc::new(Config::default()),
            paths: Paths::new(dir.path().join("config"), dir.path().join("data")),
            workspace: project.join(".beads"),
            project_root: project,
            beads: Arc::new(beads),
            runtime: None,
            caller: None,
        };
        Fixture { _dir: dir, env }
    }

    /// Writes the record of a run of `mode` on the epic `t-e`.
    fn run_record(env: &DelegateEnv, mode: RunMode) -> String {
        let store = RunStore::for_workspace(&env.paths, &env.workspace);
        let new = NewRun {
            mode,
            source_run: None,
            goal: "Make the list command.".to_owned(),
            scope: RunScope {
                epic: Some("t-e".to_owned()),
                beads: Vec::new(),
            },
            limits: RunLimits {
                max_workers: 2,
                max_attempts: 2,
            },
            coordinator: RunAgent::default(),
            worker: RunAgent::default(),
            claimant: "Operator".to_owned(),
            project_root: env.project_root.clone(),
        };
        store.create(new, Utc::now()).unwrap().id
    }

    /// The text and the run of a command that did its work.
    async fn done(env: &DelegateEnv, cmd: DelegateCmd) -> (String, RunStatus) {
        match step(env, cmd.clone()).await {
            Ok(DelegateMsg::Done {
                text,
                run: Some(run),
            }) => (text, *run),
            other => panic!("{cmd:?}: {other:?}"),
        }
    }

    async fn error(env: &DelegateEnv, cmd: DelegateCmd) -> String {
        match step(env, cmd.clone()).await {
            Err(error) => format!("{error:#}"),
            Ok(msg) => panic!("{cmd:?}: {msg:?}"),
        }
    }

    #[tokio::test]
    async fn the_commands_of_an_implement_run_use_the_operations_of_the_cli() {
        let fx = fixture();
        let env = &fx.env;
        // Without a run.
        let Ok(DelegateMsg::Opened { run, claimant }) = step(env, DelegateCmd::Open).await else {
            panic!("no answer to Open");
        };
        assert_eq!(run, None);
        assert!(!claimant.is_empty());
        let text = error(env, DelegateCmd::Pause).await;
        assert!(
            text.contains("no delegated run that is not ended"),
            "{text}"
        );

        let id = run_record(env, RunMode::Implement);
        let Ok(DelegateMsg::Opened { run: Some(run), .. }) = step(env, DelegateCmd::Open).await
        else {
            panic!("no run");
        };
        assert_eq!(run.run.id, id);
        assert_eq!(run.run.state, RunState::Active);
        let starts: Vec<&str> = run
            .selection
            .starts
            .iter()
            .map(|s| s.bead.as_str())
            .collect();
        assert_eq!(starts, ["t-e.1", "t-e.2"]);

        let (text, run) = done(env, DelegateCmd::Pause).await;
        assert_eq!(run.run.state, RunState::Paused);
        assert!(text.contains(&format!("run {id} is paused")), "{text}");
        let (_, run) = done(env, DelegateCmd::Resume).await;
        assert_eq!(run.run.state, RunState::Active);

        let (text, run) = done(env, DelegateCmd::Takeover("t-e.1".to_owned())).await;
        assert!(text.starts_with("The bead t-e.1 is now yours."), "{text}");
        assert_eq!(run.run.beads["t-e.1"].state, BeadState::Manual);
        let text = error(env, DelegateCmd::Takeover("t-9".to_owned())).await;
        assert!(text.contains("not in the scope"), "{text}");

        // An implement run has no proposal.
        let text = error(env, DelegateCmd::Preview).await;
        assert!(text.contains("Only a plan run has a proposal"), "{text}");
        let text = error(env, DelegateCmd::Apply(String::new())).await;
        assert!(text.contains("Only a plan run has a proposal"), "{text}");

        let (text, run) = done(env, DelegateCmd::Handoff).await;
        assert!(text.contains("bdm stopped no session"), "{text}");
        assert_eq!(run.run.state, RunState::HandedOff);
        let text = error(env, DelegateCmd::Handoff).await;
        assert!(
            text.contains("no delegated run that is not ended"),
            "{text}"
        );
    }

    #[tokio::test]
    async fn an_agent_session_cannot_use_the_operator_commands() {
        let mut fx = fixture();
        run_record(&fx.env, RunMode::Implement);
        fx.env.caller = Some("bdm-t-e_1".to_owned());
        let env = &fx.env;
        for cmd in [
            DelegateCmd::Pause,
            DelegateCmd::Takeover("t-e.1".to_owned()),
            DelegateCmd::Preview,
        ] {
            let text = error(env, cmd).await;
            assert!(text.starts_with("only the operator can"), "{text}");
        }
        // A session that is not the coordinator of the run cannot end it.
        let text = error(env, DelegateCmd::Handoff).await;
        assert!(text.contains("or the operator can end the run"), "{text}");
        // The run did not change.
        let Ok(DelegateMsg::Opened { run: Some(run), .. }) = step(env, DelegateCmd::Open).await
        else {
            panic!("no run");
        };
        assert_eq!(run.run.state, RunState::Active);
        assert!(run.run.beads.is_empty());
    }

    #[tokio::test]
    async fn a_start_without_tmux_makes_no_run() {
        let fx = fixture();
        let env = &fx.env;
        let request = crate::delegate::StartRequest {
            epic: Some("t-e".to_owned()),
            ..crate::delegate::StartRequest::new(RunMode::Plan)
        };
        let start = DelegateCmd::Start {
            request: Box::new(request),
            size: (80, 24),
        };
        let text = error(env, start).await;
        assert!(
            text.contains("the agent runtime is not available"),
            "{text}"
        );
        let Ok(DelegateMsg::Opened { run, .. }) = step(env, DelegateCmd::Open).await else {
            panic!("no answer to Open");
        };
        assert_eq!(run, None);
    }
}

//! The commands of the Delegate window (ARCHITECTURE 8.21). Each command
//! uses the operations of [`crate::delegate`], as `bdm delegate` does, so
//! the TUI and the CLI have the same checks.

use beadmux_core::delegate::{RunMode, RunStatus};

use super::Executor;
use crate::delegate::{DelegateEnv, Delegation, DeliverOptions, StartPlan, takeover_text};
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
                deliver: deliver_options(&delegation).await,
            });
        }
        DelegateCmd::Plan(request) => {
            let plan = delegation.plan_start(&request).await?;
            return Ok(DelegateMsg::Planned(Box::new(plan)));
        }
        DelegateCmd::Preview => {
            let (text, plan) = delegation.proposal_to_accept().await?;
            let summary = plan.summary();
            return Ok(DelegateMsg::Preview { text, summary });
        }
        DelegateCmd::Start { request, size } => {
            let plan = delegation.plan_start(&request).await?;
            start(&delegation, plan, size).await?
        }
        DelegateCmd::StartPlan { plan, size } => start(&delegation, *plan, size).await?,
        DelegateCmd::Pause => {
            let run = delegation.pause().await?;
            let who = match run.mode {
                RunMode::Plan | RunMode::Implement => "workers",
                RunMode::Deliver => "sessions",
            };
            format!(
                "The delegated run {} is paused. The {who} that run continue.",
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
            let run = delegation.takeover(&bead).await?;
            takeover_text(run.mode, &bead)
        }
        DelegateCmd::Reject(id) => {
            delegation.run_to_reject().await?;
            // This gives an error when the run that the operator saw is
            // ended.
            let run = delegation.reject(&id, None).await?;
            format!(
                "The proposal is rejected, and the run {} is ended. bdm removed nothing.",
                run.id
            )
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
        deliver: deliver_options(&delegation).await,
    })
}

/// Starts the run of `plan` and gives the message.
async fn start(
    delegation: &Delegation<'_>,
    plan: StartPlan,
    size: (u16, u16),
) -> anyhow::Result<String> {
    let run = delegation.start(plan, size).await?;
    Ok(format!(
        "Started the delegated run {} with the coordinator session {}.",
        run.id,
        run.coordinator_session.as_deref().unwrap_or_default()
    ))
}

/// The choices for a deliver run. An error does not hide the other modes of
/// the start form.
async fn deliver_options(delegation: &Delegation<'_>) -> Option<DeliverOptions> {
    match delegation.deliver_options().await {
        Ok(options) => options,
        Err(error) => {
            tracing::warn!(%error, "cannot read the choices for a deliver run");
            None
        }
    }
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
    use std::path::Path;
    use std::sync::Arc;

    use beadmux_beads::fake::{FakeBeadsClient, bead};
    use beadmux_core::delegate::deliver::PublishRemote;
    use beadmux_core::delegate::{
        BeadEntry, BeadState, NewRun, RunAgent, RunLimits, RunMode, RunRecord, RunScope, RunState,
        RunStore,
    };
    use beadmux_core::{Config, Paths};
    use chrono::Utc;

    use super::*;
    use crate::delegate::DeliverSource;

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
                ..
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
        let Ok(DelegateMsg::Opened { run, claimant, .. }) = step(env, DelegateCmd::Open).await
        else {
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

    fn git(dir: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.email=test@example.com", "-c", "user.name=test"])
            .args([
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=/dev/null",
            ])
            .args(args)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .output()
            .unwrap();
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "git {args:?}: {error}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    async fn options(env: &DelegateEnv) -> Option<DeliverOptions> {
        match step(env, DelegateCmd::Open).await {
            Ok(DelegateMsg::Opened { deliver, .. }) => deliver,
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn an_ended_implement_run_with_a_verified_bead_gives_the_choices_of_a_deliver_run() {
        let fx = fixture();
        let env = &fx.env;
        let root = &env.project_root;
        git(root, &["init", "-q", "-b", "trunk"]);
        git(root, &["commit", "-q", "--allow-empty", "-m", "one"]);
        git(root, &["branch", "bead/t-e.1"]);
        let url = "git@github.test:acme/app.git";
        git(root, &["remote", "add", "origin", url]);
        let commit = git(root, &["rev-parse", "HEAD"]);
        assert_eq!(options(env).await, None);

        let id = run_record(env, RunMode::Implement);
        let store = RunStore::for_workspace(&env.paths, &env.workspace);
        let verify = |run: &mut RunRecord| {
            let mut entry = BeadEntry::new(BeadState::Verified, Utc::now());
            entry.branch = Some("bead/t-e.1".to_owned());
            entry.commit = Some(commit.clone());
            run.beads.insert("t-e.1".to_owned(), entry);
        };
        store
            .update(&id, Utc::now(), |run| {
                verify(run);
                Ok(())
            })
            .unwrap();
        // The run is not ended.
        assert_eq!(options(env).await, None);
        let msg = step(env, DelegateCmd::Handoff).await.unwrap();
        let DelegateMsg::Done { deliver, .. } = msg else {
            panic!("{msg:?}");
        };
        let expected = DeliverOptions {
            sources: vec![DeliverSource {
                run: id,
                beads: vec!["t-e.1".to_owned()],
            }],
            base: Some("trunk".to_owned()),
            remotes: vec![PublishRemote {
                name: "origin".to_owned(),
                url: Ok(url.to_owned()),
            }],
        };
        assert_eq!(deliver.as_ref(), Some(&expected));
        assert_eq!(options(env).await, Some(expected));
    }

    /// Stops the private tmux server at the end of a test, also after a
    /// failure.
    struct Server(String);

    impl Drop for Server {
        fn drop(&mut self) {
            let _ = std::process::Command::new("tmux")
                .args(["-L", &self.0, "kill-server"])
                .env_remove("TMUX")
                .output();
        }
    }

    #[tokio::test]
    async fn a_deliver_run_of_the_window_starts_its_coordinator_in_tmux() {
        let mut fx = fixture();
        let base = std::fs::canonicalize(fx._dir.path()).unwrap();
        let root = base.join("project");
        let workspace = root.join(".beads");
        git(&root, &["init", "-q", "-b", "trunk"]);
        git(&root, &["commit", "-q", "--allow-empty", "-m", "one"]);
        git(&root, &["branch", "bead/t-e.1"]);
        let commit = git(&root, &["rev-parse", "HEAD"]);
        let agent = base.join("agent.sh");
        let script = "#!/bin/sh\n[ \"$1\" = --version ] && echo 9.9.9 && exit 0\nexec sleep 600\n";
        beadmux_testutil::write_executable(&agent, script);
        let mut config = Config::default();
        config
            .agents
            .entry("claude".to_owned())
            .or_default()
            .command = Some(agent.display().to_string());
        // The status reads the decision records of the run with `bd`.
        let bd = base.join("bd.sh");
        beadmux_testutil::write_executable(&bd, "#!/bin/sh\necho '[]'\n");
        config.beads.bd_path = bd.display().to_string();
        let server = Server(format!("bdm-test-{}-window", std::process::id()));
        let options = beadmux_core::runtime::RuntimeOptions {
            tmux_socket: server.0.clone(),
            bdm_exe: "/usr/local/bin/bdm".into(),
            project_root: root.clone(),
            workspace: workspace.clone(),
            monitor_interval: std::time::Duration::from_secs(1),
            gh: base.join("no-gh"),
            lock_program: Some(beadmux_core::LockProgram::Bubblewrap(
                beadmux_testutil::fake_bwrap(&base),
            )),
        };
        let tmux =
            beadmux_tmux::Tmux::new(server.0.clone()).with_config_file(Path::new("/dev/null"));
        let agents = beadmux_core::AgentRegistry::builtin().unwrap();
        let paths = fx.env.paths.clone();
        let opened = beadmux_core::runtime::Runtime::open_with_tmux(
            paths,
            config.clone(),
            agents,
            options,
            tmux.clone(),
        );
        let runtime = opened.await.unwrap();
        fx.env.config = Arc::new(config);
        fx.env.project_root = root;
        fx.env.workspace = workspace;
        fx.env.runtime = Some(runtime.clone());
        let env = &fx.env;

        let source = run_record(env, RunMode::Implement);
        let store = RunStore::for_workspace(&env.paths, &env.workspace);
        let ended = store.update(&source, Utc::now(), |run| {
            let mut entry = BeadEntry::new(BeadState::Verified, Utc::now());
            entry.branch = Some("bead/t-e.1".to_owned());
            entry.commit = Some(commit);
            run.beads.insert("t-e.1".to_owned(), entry);
            run.state = RunState::HandedOff;
            Ok(())
        });
        ended.unwrap();

        // The window shows the plan first. That starts nothing.
        let request = crate::delegate::StartRequest {
            source: Some(source.clone()),
            ..crate::delegate::StartRequest::new(RunMode::Deliver)
        };
        let planned = step(env, DelegateCmd::Plan(Box::new(request))).await;
        let Ok(DelegateMsg::Planned(plan)) = planned else {
            panic!("{planned:?}");
        };
        assert!(!plan.publishes());
        assert!(runtime.sessions().borrow().is_empty());

        let start = DelegateCmd::StartPlan {
            plan,
            size: (80, 24),
        };
        let (text, run) = done(env, start).await;
        assert_eq!(run.run.mode, RunMode::Deliver);
        assert_eq!(run.run.source_run, Some(source));
        assert_eq!(run.run.state, RunState::Active);
        let session = run.run.coordinator_session.clone().unwrap();
        assert!(text.contains(&session), "{text}");
        assert!(tmux.has_session(&session).await.unwrap());
        // The deliver run has its proposal record.
        assert!(matches!(&run.deliver, Some(Ok(_))), "{:?}", run.deliver);

        // The end of the run stops no session.
        done(env, DelegateCmd::Handoff).await;
        assert!(tmux.has_session(&session).await.unwrap());
    }

    #[tokio::test]
    async fn a_rejection_ends_only_the_deliver_run_that_the_operator_saw() {
        let mut fx = fixture();
        let implement = run_record(&fx.env, RunMode::Implement);
        let text = error(&fx.env, DelegateCmd::Reject(implement)).await;
        assert!(text.contains("deliver"), "{text}");
        done(&fx.env, DelegateCmd::Handoff).await;

        let id = run_record(&fx.env, RunMode::Deliver);
        let old = DelegateCmd::Reject("run-0000000a".to_owned());
        error(&fx.env, old).await;
        fx.env.caller = Some("bdm-t-e_1".to_owned());
        let text = error(&fx.env, DelegateCmd::Reject(id.clone())).await;
        assert!(text.starts_with("only the operator can"), "{text}");
        fx.env.caller = None;
        let (text, run) = done(&fx.env, DelegateCmd::Reject(id.clone())).await;
        assert!(text.contains("bdm removed nothing"), "{text}");
        assert_eq!((run.run.id, run.run.state), (id, RunState::HandedOff));
        let note = run.run.note.unwrap_or_default();
        assert!(note.contains("rejected the proposal"), "{note}");
    }
}

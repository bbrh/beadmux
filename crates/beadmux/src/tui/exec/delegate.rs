//! The commands of the Delegate window (ARCHITECTURE 8.21). Each command
//! uses the operations of [`crate::delegate`], as `bdm delegate` does, so
//! the TUI and the CLI have the same checks.

use beadmux_core::delegate::{Reconciliation, RunMode, counted};

use super::Executor;
use crate::delegate::recovery::{needs_attention, shown_error};
use crate::delegate::{DelegateEnv, Delegation, DeliverOptions, takeover_text};
use crate::tui::app::{DelegateCmd, DelegateMsg, Msg, RunData};

impl Executor {
    /// Runs one command of the Delegate window in the background. The answer
    /// has the number `request`.
    pub(super) fn run_delegate(&self, request: u64, cmd: DelegateCmd) {
        let env = self.delegate.clone();
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let failed = failure(&cmd);
            let msg = step(&env, cmd)
                .await
                // The error can have a value from `bd` or from an agent.
                .unwrap_or_else(|e| failed(shown_error(format!("{e:#}")).to_string()));
            let _ = tx.send(Msg::Delegate(request, msg));
        });
    }

    /// Records that the operator saw the summary `seen`.
    pub(super) fn record_visit(&self, seen: Box<Reconciliation>) {
        let env = self.delegate.clone();
        tokio::spawn(async move {
            if let Err(error) = env.delegation().record_visit(&seen).await {
                tracing::warn!(%error, "cannot record the visit of a delegated run");
            }
        });
    }

    /// Looks for a run that needs the operator.
    pub(super) fn check_run(&self) {
        let env = self.delegate.clone();
        let tx = self.tx.clone();
        tokio::spawn(async move {
            if let Some(run) = run_that_needs_the_operator(&env).await {
                let _ = tx.send(Msg::RunNeedsAttention(run));
            }
        });
    }
}

/// The message for an error of `cmd`.
fn failure(cmd: &DelegateCmd) -> fn(String) -> DelegateMsg {
    match cmd {
        DelegateCmd::Open | DelegateCmd::Preview(_) | DelegateCmd::PlanRecovery(_) => {
            DelegateMsg::ReadFailed
        }
        DelegateCmd::Recover { .. } => DelegateMsg::RecoverFailed,
        _ => DelegateMsg::Failed,
    }
}

/// The id of the open run when it needs the operator. The function changes
/// nothing.
async fn run_that_needs_the_operator(env: &DelegateEnv) -> Option<String> {
    match env.delegation().recovery(None).await {
        Ok(found) => found.filter(needs_attention).map(|found| found.run.id),
        Err(error) => {
            tracing::warn!(%error, "cannot check the delegated run after the start");
            None
        }
    }
}

/// The run that the window shows. The recovery summary is only for a run
/// that is not ended and is not a deliver run.
async fn load(delegation: &Delegation<'_>) -> anyhow::Result<Option<Box<RunData>>> {
    let (status, found) = tokio::try_join!(delegation.status(None), delegation.open_recovery())?;
    Ok(status.map(|status| {
        let found = found.filter(|found| found.run.id == status.run.id);
        Box::new(RunData { status, found })
    }))
}

/// Runs the command `cmd` and gives its result.
async fn step(env: &DelegateEnv, cmd: DelegateCmd) -> anyhow::Result<DelegateMsg> {
    let delegation = env.delegation();
    let text = match cmd {
        DelegateCmd::Open => {
            return Ok(DelegateMsg::Opened {
                run: load(&delegation).await?,
                claimant: env.claimant().await,
                deliver: deliver_options(&delegation).await,
            });
        }
        DelegateCmd::PlanRecovery(request) => {
            let plan = delegation.plan_recovery(request).await?;
            return Ok(DelegateMsg::RecoveryPlanned(Box::new(plan)));
        }
        DelegateCmd::Recover { plan, size } => {
            let text = delegation.recover(&plan, size).await?;
            // The status bar has one line.
            text.lines().collect::<Vec<_>>().join(" ")
        }
        DelegateCmd::Preview(id) => {
            let (_, text, plan) = delegation.proposal_of(Some(&id)).await?;
            let summary = plan.summary();
            return Ok(DelegateMsg::Preview { text, summary });
        }
        DelegateCmd::Pause(id) => {
            let run = delegation.pause_run(Some(&id)).await?;
            let who = match run.mode {
                RunMode::Plan | RunMode::Implement => "workers",
                RunMode::Deliver => "sessions",
            };
            format!(
                "The delegated run {} is paused. The {who} that run continue.",
                run.id
            )
        }
        DelegateCmd::Resume(id) => {
            let run = delegation.resume_run(Some(&id)).await?;
            format!("The delegated run {} is active again.", run.id)
        }
        DelegateCmd::Handoff(id) => {
            let run = delegation.handoff_run(Some(&id)).await?;
            format!(
                "The delegated run {} is ended. bdm stopped no session.",
                run.id
            )
        }
        DelegateCmd::Takeover { run, bead } => {
            let run = delegation.takeover_of(Some(&run), &bead).await?;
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
        DelegateCmd::Apply { run, text } => {
            let report = delegation.accept_for(Some(&run), &text).await?;
            format!(
                "The accept made {} and {}. It started no session.",
                counted(report.created.len(), "bead", "beads"),
                counted(report.dependencies.len(), "dependency", "dependencies")
            )
        }
    };
    Ok(DelegateMsg::Done {
        text,
        run: run_after(&delegation).await,
    })
}

/// The choices for a deliver run. An error does not hide the other modes of
/// the start window.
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
async fn run_after(delegation: &Delegation<'_>) -> Option<Box<RunData>> {
    match load(delegation).await {
        Ok(run) => run,
        Err(error) => {
            tracing::warn!(%error, "cannot read the delegated run after a command");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::time::Duration;

    use beadmux_beads::fake::{FakeBeadsClient, FakeOp, bead};
    use beadmux_core::delegate::deliver::PublishRemote;
    use beadmux_core::delegate::{
        Attempt, AttemptKind, AttemptPhase, BeadEntry, BeadState, NewRun, RunAgent, RunLimits,
        RunMode, RunRecord, RunScope, RunState, RunStatus, RunStore,
    };
    use beadmux_core::runtime::{Runtime, RuntimeOptions};
    use beadmux_core::{AgentRegistry, Config, Paths};
    use beadmux_tmux::Tmux;
    use chrono::Utc;

    use beadmux_core::start::{CoordinatedRequest, Preview, Request as Work};

    use super::*;
    use crate::delegate::DeliverSource;
    use crate::delegate::recovery::RecoveryRequest;
    use crate::tui::start::{Event, Order, Request, Timing};

    /// A project without tmux. `bd` has the epic `t-e` with two children.
    struct Fixture {
        _dir: tempfile::TempDir,
        env: DelegateEnv,
        beads: Arc<FakeBeadsClient>,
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
        let beads = vec![epic, child("t-e.1"), child("t-e.2")];
        let beads = Arc::new(FakeBeadsClient::with_beads(beads));
        let env = DelegateEnv {
            config: Arc::new(Config::default()),
            paths: Paths::new(dir.path().join("config"), dir.path().join("data")),
            workspace: project.join(".beads"),
            project_root: project,
            beads: Arc::clone(&beads) as Arc<dyn beadmux_beads::BeadsClient>,
            runtime: None,
            caller: None,
        };
        Fixture {
            _dir: dir,
            env,
            beads,
        }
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
                excluded: Vec::new(),
            },
            limits: RunLimits {
                max_workers: 2,
                max_attempts: 2,
            },
            coordinator: RunAgent::default(),
            worker: RunAgent::default(),
            claimant: "Operator".to_owned(),
            project_root: env.project_root.clone(),
            routing: None,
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
            }) => (text, run.status),
            other => panic!("{cmd:?}: {other:?}"),
        }
    }

    async fn error(env: &DelegateEnv, cmd: DelegateCmd) -> String {
        match step(env, cmd.clone()).await {
            Err(error) => format!("{error:#}"),
            Ok(msg) => panic!("{cmd:?}: {msg:?}"),
        }
    }

    fn takeover(run: &str, bead: String) -> DelegateCmd {
        DelegateCmd::Takeover {
            run: run.to_owned(),
            bead,
        }
    }

    /// The plan of the start window for `request`.
    async fn plan(
        env: &DelegateEnv,
        request: CoordinatedRequest,
    ) -> Result<(Box<Order>, Box<Preview>), String> {
        let order = Box::new(Order {
            work: Work::Coordinated(Box::new(request)),
            timing: Timing::Now,
        });
        let request = Request::Preview {
            id: 1,
            order: order.clone(),
        };
        match super::super::start::run(env, request).await {
            Event::Previewed { id: 1, result } => result.map(|plan| (order, plan)),
            other => panic!("{other:?}"),
        }
    }

    /// The start of the plan `seen` with the yes of the operator.
    async fn start(
        env: &DelegateEnv,
        order: Box<Order>,
        seen: Box<Preview>,
    ) -> Result<String, String> {
        let request = Request::Start {
            id: 2,
            order,
            consent: Box::new(seen.accept()),
            seen,
        };
        match super::super::start::run(env, request).await {
            Event::Started { id: 2, result } => result,
            other => panic!("{other:?}"),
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
        assert!(run.is_none());
        assert!(!claimant.is_empty());
        let id = run_record(env, RunMode::Implement);
        let Ok(DelegateMsg::Opened { run: Some(run), .. }) = step(env, DelegateCmd::Open).await
        else {
            panic!("no run");
        };
        assert!(run.found.is_some());
        let run = run.status;
        assert_eq!(run.run.id, id);
        assert_eq!(run.run.state, RunState::Active);
        let starts: Vec<&str> = run
            .selection
            .starts
            .iter()
            .map(|s| s.bead.as_str())
            .collect();
        assert_eq!(starts, ["t-e.1", "t-e.2"]);

        let (text, run) = done(env, DelegateCmd::Pause(id.clone())).await;
        assert_eq!(run.run.state, RunState::Paused);
        assert!(text.contains(&format!("run {id} is paused")), "{text}");
        let (_, run) = done(env, DelegateCmd::Resume(id.clone())).await;
        assert_eq!(run.run.state, RunState::Active);

        let (text, run) = done(env, takeover(&id, "t-e.1".to_owned())).await;
        assert!(text.starts_with("The bead t-e.1 is now yours."), "{text}");
        assert_eq!(run.run.beads["t-e.1"].state, BeadState::Manual);
        let text = error(env, takeover(&id, "t-9".to_owned())).await;
        assert!(text.contains("not in the scope"), "{text}");

        // An implement run has no proposal.
        let text = error(env, DelegateCmd::Preview(id.clone())).await;
        assert!(text.contains("Only a plan run has a proposal"), "{text}");
        let text = error(
            env,
            DelegateCmd::Apply {
                run: id.clone(),
                text: String::new(),
            },
        )
        .await;
        assert!(text.contains("Only a plan run has a proposal"), "{text}");

        let (text, run) = done(env, DelegateCmd::Handoff(id.clone())).await;
        assert!(text.contains("bdm stopped no session"), "{text}");
        assert_eq!(run.run.state, RunState::HandedOff);
        // The next key names the ended run and does not change it.
        let (_, again) = done(env, DelegateCmd::Handoff(id.clone())).await;
        assert_eq!(again.run.ended_at, run.run.ended_at);
    }

    /// Another run takes the place of the run on the screen.
    #[tokio::test]
    async fn an_action_never_reaches_a_newer_run() {
        let fx = fixture();
        let env = &fx.env;
        let id = run_record(env, RunMode::Plan);
        done(env, DelegateCmd::Handoff(id.clone())).await;
        let newer = run_record(env, RunMode::Plan);
        let store = RunStore::for_workspace(&env.paths, &env.workspace);
        let proposal = "[[bead]]\nkey = \"parser\"\ntitle = \"Parse\"\n";
        std::fs::write(store.proposal_file(&newer).unwrap(), proposal).unwrap();
        let before = store.load(&newer).unwrap();
        let apply = DelegateCmd::Apply {
            run: id.clone(),
            text: proposal.to_owned(),
        };
        for cmd in [
            DelegateCmd::Pause(id.clone()),
            DelegateCmd::Resume(id.clone()),
            takeover(&id, "t-e.1".to_owned()),
            DelegateCmd::Preview(id.clone()),
            apply,
        ] {
            let text = error(env, cmd).await;
            assert!(text.contains(&id), "{text}");
        }
        // The run on the screen is ended already, so this changes no run.
        let (text, _) = done(env, DelegateCmd::Handoff(id.clone())).await;
        assert!(text.contains(&id), "{text}");
        assert_eq!(store.load(&newer).unwrap(), before);
        assert_eq!(store.load(&id).unwrap().state, RunState::HandedOff);
        assert_eq!(fx.beads.calls(FakeOp::Create), 0);
    }

    #[tokio::test]
    async fn an_agent_session_cannot_use_the_operator_commands() {
        let mut fx = fixture();
        let id = run_record(&fx.env, RunMode::Implement);
        fx.env.caller = Some("bdm-t-e_1".to_owned());
        let env = &fx.env;
        for cmd in [
            DelegateCmd::Pause(id.clone()),
            takeover(&id, "t-e.1".to_owned()),
            DelegateCmd::Preview(id.clone()),
        ] {
            let text = error(env, cmd).await;
            assert!(text.starts_with("only the operator can"), "{text}");
        }
        // A session that is not the coordinator of the run cannot end it.
        let text = error(env, DelegateCmd::Handoff(id.clone())).await;
        assert!(text.contains("or the operator can end the run"), "{text}");
        // The run did not change.
        let Ok(DelegateMsg::Opened { run: Some(run), .. }) = step(env, DelegateCmd::Open).await
        else {
            panic!("no run");
        };
        let run = run.status;
        assert_eq!(run.run.state, RunState::Active);
        assert!(run.run.beads.is_empty());
    }

    #[tokio::test]
    async fn a_start_without_tmux_makes_no_run() {
        let fx = fixture();
        let env = &fx.env;
        let request = CoordinatedRequest {
            epic: Some("t-e".to_owned()),
            ..CoordinatedRequest::new(RunMode::Plan)
        };
        let text = plan(env, request).await.unwrap_err();
        assert!(
            text.contains("the agent runtime is not available"),
            "{text}"
        );
        let Ok(DelegateMsg::Opened { run, .. }) = step(env, DelegateCmd::Open).await else {
            panic!("no answer to Open");
        };
        assert!(run.is_none());
    }

    fn store(env: &DelegateEnv) -> RunStore {
        RunStore::for_workspace(&env.paths, &env.workspace)
    }

    #[tokio::test]
    async fn the_check_after_the_start_finds_only_a_run_that_needs_the_operator() {
        let fx = fixture();
        let env = &fx.env;
        // Without a run, the check reads only the run records.
        assert_eq!(run_that_needs_the_operator(env).await, None);
        for op in [
            FakeOp::ListAll,
            FakeOp::ListSome,
            FakeOp::Ready,
            FakeOp::Show,
        ] {
            assert_eq!(fx.beads.calls(op), 0, "{op:?}");
        }
        // This run has no coordinator session.
        let id = run_record(env, RunMode::Implement);
        let before = store(env).load(&id).unwrap();
        assert_eq!(run_that_needs_the_operator(env).await, Some(id.clone()));
        assert_eq!(
            store(env).load(&id).unwrap(),
            before,
            "the check only reads"
        );
        // An ended run gives no notice.
        done(env, DelegateCmd::Handoff(id.clone())).await;
        assert_eq!(run_that_needs_the_operator(env).await, None);
    }

    #[tokio::test]
    async fn a_deliver_run_gets_no_notice_no_summary_and_no_recovery_action() {
        let fx = fixture();
        let env = &fx.env;
        let id = run_record(env, RunMode::Deliver);
        let before = store(env).load(&id).unwrap();
        assert_eq!(run_that_needs_the_operator(env).await, None);
        let Ok(DelegateMsg::Opened { run: Some(run), .. }) = step(env, DelegateCmd::Open).await
        else {
            panic!("no run");
        };
        assert_eq!(run.status.run.id, id);
        assert!(run.status.deliver.is_some());
        assert!(run.found.is_none());
        let bead = || "t-e.1".to_owned();
        for request in [
            RecoveryRequest::ReplaceCoordinator,
            RecoveryRequest::Restart(bead()),
            RecoveryRequest::Adopt(bead()),
            RecoveryRequest::Settle(bead()),
        ] {
            let text = error(env, DelegateCmd::PlanRecovery(request)).await;
            assert!(text.contains("cannot recover a deliver run"), "{text}");
        }
        assert_eq!(store(env).load(&id).unwrap(), before);
    }

    /// The `tmux` of a machine after a reboot: no server runs. It writes its
    /// arguments to a file.
    async fn runtime_after_a_reboot(env: &DelegateEnv) -> (Runtime, PathBuf) {
        let base = env.project_root.parent().unwrap();
        let log = base.join("tmux.log");
        let script = format!(
            "#!/bin/sh\necho \"$@\" >> '{}'\n\
             if [ \"$1\" = -V ]; then echo 'tmux 3.4'; exit 0; fi\n\
             echo 'no server running on /tmp/none' >&2\nexit 1\n",
            log.display()
        );
        let program = base.join("tmux");
        beadmux_testutil::write_executable(&program, &script);
        let socket = format!("bdm-test-{}-exec-delegate", std::process::id());
        let options = RuntimeOptions {
            tmux_socket: socket.clone(),
            bd: None,
            bdm_exe: PathBuf::from("/usr/local/bin/bdm"),
            project_root: env.project_root.clone(),
            workspace: env.workspace.clone(),
            monitor_interval: Duration::from_secs(1),
            gh: base.join("no-gh"),
            lock_program: None,
        };
        let runtime = Runtime::open_with_tmux(
            env.paths.clone(),
            (*env.config).clone(),
            AgentRegistry::builtin().unwrap(),
            options,
            Tmux::new(socket).with_binary(program),
        );
        (runtime.await.unwrap(), log)
    }

    #[tokio::test]
    async fn the_recovery_uses_the_operations_of_the_cli() {
        let mut fx = fixture();
        let (runtime, log) = runtime_after_a_reboot(&fx.env).await;
        let calls = || std::fs::read_to_string(&log).unwrap_or_default();
        fx.env.runtime = Some(runtime);
        let env = &fx.env;
        // Without a run, the check makes no tmux call.
        let before = calls();
        assert_eq!(run_that_needs_the_operator(env).await, None);
        assert_eq!(calls(), before);

        let id = run_record(env, RunMode::Implement);
        let restart = DelegateCmd::PlanRecovery(RecoveryRequest::Restart("t-e.1".to_owned()));
        let text = error(env, restart).await;
        assert!(text.contains("has no entry for the bead t-e.1"), "{text}");

        // A claim that stopped before its end.
        let at = Utc::now();
        let set = |phase| {
            let mut entry = BeadEntry::new(BeadState::Running, at);
            entry.history = vec![Attempt::new(1, AttemptKind::Start, phase, at)];
            let change = |run: &mut RunRecord| {
                run.beads.insert("t-e.1".to_owned(), entry);
                Ok(())
            };
            store(env).update(&id, at, change).unwrap();
        };
        set(AttemptPhase::Claiming);
        let settle = DelegateCmd::PlanRecovery(RecoveryRequest::Settle("t-e.1".to_owned()));
        let plan = match step(env, settle).await {
            Ok(DelegateMsg::RecoveryPlanned(plan)) => plan,
            other => panic!("{other:?}"),
        };
        let size = (80, 24);
        let recover = DelegateCmd::Recover { plan, size };
        // The state changes during the question: nothing happens.
        set(AttemptPhase::Claimed);
        let before = store(env).load(&id).unwrap();
        error(env, recover.clone()).await;
        assert_eq!(store(env).load(&id).unwrap(), before);
        let msg = failure(&recover)(String::new());
        assert!(matches!(msg, DelegateMsg::RecoverFailed(_)));
        // The state of the plan is there again.
        set(AttemptPhase::Claiming);
        let (text, _) = done(env, recover).await;
        assert!(text.starts_with("The bead t-e.1 has the state"), "{text}");
        assert!(!text.contains('\n'), "{text}");
        assert!(!calls().contains("new-session"), "{}", calls());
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
        done(env, DelegateCmd::Handoff(id.clone())).await;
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
            bd: None,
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
        let request = CoordinatedRequest {
            source: Some(source.clone()),
            ..CoordinatedRequest::new(RunMode::Deliver)
        };
        let (order, seen) = plan(env, request).await.unwrap();
        let Preview::Coordinated(shown) = seen.as_ref() else {
            panic!("{seen:?}");
        };
        assert!(!shown.publishes());
        assert!(runtime.sessions().borrow().is_empty());

        // A plan that is not the same now starts nothing.
        let mut old = shown.clone();
        old.new.goal = "Another goal.".to_owned();
        let stale = Box::new(Preview::Coordinated(old));
        let text = start(env, order.clone(), stale).await.unwrap_err();
        assert!(text.contains("the plan is not the one"), "{text}");
        assert!(runtime.sessions().borrow().is_empty());

        let text = start(env, order, seen).await.unwrap();
        let Ok(DelegateMsg::Opened { run: Some(run), .. }) = step(env, DelegateCmd::Open).await
        else {
            panic!("no run");
        };
        let run = run.status;
        assert_eq!(run.run.mode, RunMode::Deliver);
        assert_eq!(run.run.source_run, Some(source));
        assert_eq!(run.run.state, RunState::Active);
        let session = run.run.coordinator_session.clone().unwrap();
        assert!(text.contains(&session), "{text}");
        assert!(tmux.has_session(&session).await.unwrap());
        // The deliver run has its proposal record.
        assert!(matches!(&run.deliver, Some(Ok(_))), "{:?}", run.deliver);

        // The end of the run stops no session.
        done(env, DelegateCmd::Handoff(run.run.id)).await;
        assert!(tmux.has_session(&session).await.unwrap());
    }

    #[tokio::test]
    async fn a_rejection_ends_only_the_deliver_run_that_the_operator_saw() {
        let mut fx = fixture();
        let implement = run_record(&fx.env, RunMode::Implement);
        let text = error(&fx.env, DelegateCmd::Reject(implement.clone())).await;
        assert!(text.contains("deliver"), "{text}");
        done(&fx.env, DelegateCmd::Handoff(implement)).await;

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

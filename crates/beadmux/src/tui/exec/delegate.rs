//! The reads and the repairs of a delegated run (ARCHITECTURE 8.21). Each command
//! uses the operations of [`crate::delegate`], as `bdm delegate` does, so
//! the TUI and the CLI have the same checks.

use anyhow::ensure;
use beadmux_core::delegate::Reconciliation;

use super::Executor;
use crate::delegate::recovery::shown_error;
use crate::delegate::{DelegateEnv, Delegation, DeliverOptions};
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
}

/// The message for an error of `cmd`.
fn failure(cmd: &DelegateCmd) -> fn(String) -> DelegateMsg {
    match cmd {
        DelegateCmd::Open(_) | DelegateCmd::PlanRecovery { .. } => DelegateMsg::ReadFailed,
        DelegateCmd::Recover { .. } => DelegateMsg::RecoverFailed,
    }
}

/// The run `id`, else the one that is not ended or the newest one. The recovery
/// summary is only for a run that is not ended and is not a deliver run.
async fn load(
    delegation: &Delegation<'_>,
    id: Option<&str>,
) -> anyhow::Result<Option<Box<RunData>>> {
    let (status, found) = tokio::try_join!(delegation.status(id), delegation.open_recovery())?;
    Ok(status.map(|status| {
        let found = found.filter(|found| found.run.id == status.run.id);
        Box::new(RunData { status, found })
    }))
}

/// Runs the command `cmd` and gives its result.
async fn step(env: &DelegateEnv, cmd: DelegateCmd) -> anyhow::Result<DelegateMsg> {
    let delegation = env.delegation();
    match cmd {
        DelegateCmd::Open(id) => Ok(DelegateMsg::Opened {
            run: load(&delegation, id.as_deref()).await?,
            claimant: env.claimant().await,
            deliver: deliver_options(&delegation).await,
        }),
        DelegateCmd::PlanRecovery { run, request } => {
            let plan = delegation.plan_recovery(request).await?;
            // The plan is for the run that is not ended now.
            ensure!(plan.run() == run, "the delegated run {run} is ended");
            Ok(DelegateMsg::RecoveryPlanned(Box::new(plan)))
        }
        DelegateCmd::Recover { plan, size } => {
            let text = delegation.recover(&plan, size).await?;
            Ok(DelegateMsg::Done {
                // The status bar has one line.
                text: text.lines().collect::<Vec<_>>().join(" "),
                run: run_after(&delegation, plan.run()).await,
            })
        }
    }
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
async fn run_after(delegation: &Delegation<'_>, id: &str) -> Option<Box<RunData>> {
    match load(delegation, Some(id)).await {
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
    use beadmux_core::usage::Feature;
    use beadmux_core::{AgentRegistry, Config, Paths};
    use beadmux_tmux::Tmux;
    use chrono::Utc;

    use beadmux_core::start::{CoordinatedRequest, Preview, Request as Work};

    use super::super::runs::{change_team, permit, plan as plan_of};
    use super::*;
    use crate::delegate::DeliverSource;
    use crate::delegate::recovery::RecoveryRequest;
    use crate::tui::runs::{Plan as Accepted, PlanWork, TeamChange};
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

    /// The command `change` of the runs on the run `id`: its message and the
    /// record of the run after it.
    async fn change(
        env: &DelegateEnv,
        id: &str,
        change: TeamChange,
    ) -> Result<(String, RunRecord), String> {
        let done = change_team(&env.delegation(), id, change).await;
        let (text, used) = done.map_err(|error| format!("{error:#}"))?;
        assert!(used.is_some());
        Ok((text, store(env).load(id).unwrap()))
    }

    /// Why the run `id` gives no plan of its proposal.
    async fn no_proposal(env: &DelegateEnv, id: &str) -> String {
        let error = plan_of(env, id, PlanWork::Proposal).await.unwrap_err();
        format!("{error:#}")
    }

    /// Why bdm does not accept the proposal of the run `id`.
    async fn no_accept(env: &DelegateEnv, id: &str, proposal: &str) -> String {
        let seen = Accepted::Proposal {
            proposal: proposal.to_owned(),
            text: String::new(),
        };
        format!("{:#}", permit(env, id, seen, None).await.unwrap_err())
    }

    fn take(bead: &str) -> TeamChange {
        TeamChange::TakeBead(bead.to_owned())
    }

    /// The report of the run that is not ended, or of the newest run.
    async fn newest(env: &DelegateEnv) -> Option<Box<RunData>> {
        match step(env, DelegateCmd::Open(None)).await {
            Ok(DelegateMsg::Opened { run, claimant, .. }) => {
                assert!(!claimant.is_empty());
                run
            }
            other => panic!("no answer to Open: {other:?}"),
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
            Event::Started { id: 2, result, .. } => result,
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn the_commands_of_an_implement_run_use_the_operations_of_the_cli() {
        let fx = fixture();
        let env = &fx.env;
        assert!(newest(env).await.is_none());
        let id = run_record(env, RunMode::Implement);
        let run = newest(env).await.unwrap();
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

        let (text, run) = change(env, &id, TeamChange::Pause).await.unwrap();
        assert_eq!(run.state, RunState::Paused);
        assert!(text.contains(&format!("{id} is paused")), "{text}");
        let (_, run) = change(env, &id, TeamChange::Resume).await.unwrap();
        assert_eq!(run.state, RunState::Active);

        let (text, run) = change(env, &id, take("t-e.1")).await.unwrap();
        assert!(text.starts_with("The bead t-e.1 is now yours."), "{text}");
        assert_eq!(run.beads["t-e.1"].state, BeadState::Manual);
        let text = change(env, &id, take("t-9")).await.unwrap_err();
        assert!(text.contains("not in the scope"), "{text}");

        // An implement run has no proposal.
        for text in [no_proposal(env, &id).await, no_accept(env, &id, "").await] {
            assert!(text.contains("Only a plan run has a proposal"), "{text}");
        }

        let (text, run) = change(env, &id, TeamChange::HandOff).await.unwrap();
        assert!(text.contains("bdm stopped no session"), "{text}");
        assert_eq!(run.state, RunState::HandedOff);
        // The next key names the ended run and does not change it.
        let (_, again) = change(env, &id, TeamChange::HandOff).await.unwrap();
        assert_eq!(again.ended_at, run.ended_at);
    }

    /// Another run takes the place of the run on the screen.
    #[tokio::test]
    async fn an_action_never_reaches_a_newer_run() {
        let fx = fixture();
        let env = &fx.env;
        let id = run_record(env, RunMode::Plan);
        change(env, &id, TeamChange::HandOff).await.unwrap();
        let newer = run_record(env, RunMode::Plan);
        let store = store(env);
        let proposal = "[[bead]]\nkey = \"parser\"\ntitle = \"Parse\"\n";
        std::fs::write(store.proposal_file(&newer).unwrap(), proposal).unwrap();
        let before = store.load(&newer).unwrap();
        for work in [TeamChange::Pause, TeamChange::Resume, take("t-e.1")] {
            let text = change(env, &id, work).await.unwrap_err();
            assert!(text.contains(&id), "{text}");
        }
        for text in [
            no_proposal(env, &id).await,
            no_accept(env, &id, proposal).await,
        ] {
            assert!(text.contains(&id), "{text}");
        }
        // A repair is for the run that is not ended.
        let (run, request) = (id.clone(), RecoveryRequest::ReplaceCoordinator);
        error(env, DelegateCmd::PlanRecovery { run, request }).await;
        // The run on the screen is ended already, so this changes no run.
        let (text, _) = change(env, &id, TeamChange::HandOff).await.unwrap();
        assert!(text.contains(&id), "{text}");
        assert_eq!(store.load(&newer).unwrap(), before);
        assert_eq!(store.load(&id).unwrap().state, RunState::HandedOff);
        assert_eq!(fx.beads.calls(FakeOp::Create), 0);
    }

    /// The accept writes the text that the operator read, and not the present
    /// text of the proposal.
    #[tokio::test]
    async fn the_accept_writes_only_the_proposal_that_the_operator_read() {
        let fx = fixture();
        let env = &fx.env;
        let id = run_record(env, RunMode::Plan);
        let file = store(env).proposal_file(&id).unwrap();
        let text = |title: &str| {
            format!(
                "[[bead]]\nkey = \"parser\"\ntitle = \"{title}\"\n\
                 description = \"The text.\"\nacceptance = \"It works.\"\n"
            )
        };
        std::fs::write(&file, text("Parse")).unwrap();
        let seen = plan_of(env, &id, PlanWork::Proposal).await.unwrap();
        assert!(seen.text().contains("Parse"), "{}", seen.text());
        assert_eq!(fx.beads.calls(FakeOp::Create), 0);
        // The coordinator writes another proposal during the question.
        std::fs::write(&file, text("Another")).unwrap();
        let (done, used) = permit(env, &id, seen, None).await.unwrap();
        assert!(done.contains("The accept made 1 bead"), "{done}");
        assert_eq!(used, Some(Feature::DelegateApply));
        assert_eq!(fx.beads.calls(FakeOp::Create), 1);
        let beads = env.beads.list_all().await.unwrap();
        let titles: Vec<&str> = beads.iter().map(|bead| bead.title.as_str()).collect();
        assert!(titles.contains(&"Parse") && !titles.contains(&"Another"));
    }

    #[tokio::test]
    async fn an_agent_session_cannot_use_the_operator_commands() {
        let mut fx = fixture();
        let id = run_record(&fx.env, RunMode::Implement);
        fx.env.caller = Some("bdm-t-e_1".to_owned());
        let env = &fx.env;
        for text in [
            change(env, &id, TeamChange::Pause).await.unwrap_err(),
            change(env, &id, take("t-e.1")).await.unwrap_err(),
            no_proposal(env, &id).await,
        ] {
            assert!(text.starts_with("only the operator can"), "{text}");
        }
        // A session that is not the coordinator of the run cannot end it.
        let text = change(env, &id, TeamChange::HandOff).await.unwrap_err();
        assert!(text.contains("or the operator can end the run"), "{text}");
        // The run did not change.
        let run = store(env).load(&id).unwrap();
        assert_eq!(run.state, RunState::Active);
        assert!(run.beads.is_empty());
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
        assert!(newest(env).await.is_none());
    }

    fn store(env: &DelegateEnv) -> RunStore {
        RunStore::for_workspace(&env.paths, &env.workspace)
    }

    #[tokio::test]
    async fn a_deliver_run_gets_no_summary_and_no_recovery_action() {
        let fx = fixture();
        let env = &fx.env;
        let id = run_record(env, RunMode::Deliver);
        let before = store(env).load(&id).unwrap();
        let run = newest(env).await.unwrap();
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
            let run = id.clone();
            let text = error(env, DelegateCmd::PlanRecovery { run, request }).await;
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
        let id = run_record(env, RunMode::Implement);
        let repair = |request| DelegateCmd::PlanRecovery {
            run: id.clone(),
            request,
        };
        let restart = repair(RecoveryRequest::Restart("t-e.1".to_owned()));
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
        let settle = repair(RecoveryRequest::Settle("t-e.1".to_owned()));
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
        match step(env, DelegateCmd::Open(None)).await {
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
        change(env, &id, TeamChange::HandOff).await.unwrap();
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
        let run = newest(env).await.unwrap().status;
        assert_eq!(run.run.mode, RunMode::Deliver);
        assert_eq!(run.run.source_run, Some(source));
        assert_eq!(run.run.state, RunState::Active);
        let session = run.run.coordinator_session.clone().unwrap();
        assert!(text.contains(&session), "{text}");
        assert!(tmux.has_session(&session).await.unwrap());
        // The deliver run has its proposal record.
        assert!(matches!(&run.deliver, Some(Ok(_))), "{:?}", run.deliver);

        // The end of the run stops no session.
        let ended = change(env, &run.run.id, TeamChange::HandOff).await;
        ended.unwrap();
        assert!(tmux.has_session(&session).await.unwrap());
    }

    #[tokio::test]
    async fn a_rejection_ends_only_the_deliver_run_that_the_operator_saw() {
        let mut fx = fixture();
        let implement = run_record(&fx.env, RunMode::Implement);
        let reject = || TeamChange::Reject;
        let text = change(&fx.env, &implement, reject()).await.unwrap_err();
        assert!(text.contains("deliver"), "{text}");
        let ended = change(&fx.env, &implement, TeamChange::HandOff).await;
        ended.unwrap();

        let id = run_record(&fx.env, RunMode::Deliver);
        let old = change(&fx.env, "run-0000000a", reject()).await;
        old.unwrap_err();
        fx.env.caller = Some("bdm-t-e_1".to_owned());
        let text = change(&fx.env, &id, reject()).await.unwrap_err();
        assert!(text.starts_with("only the operator can"), "{text}");
        fx.env.caller = None;
        let (text, run) = change(&fx.env, &id, reject()).await.unwrap();
        assert!(text.contains("bdm removed nothing"), "{text}");
        assert_eq!((run.id, run.state), (id, RunState::HandedOff));
        let note = run.note.unwrap_or_default();
        assert!(note.contains("rejected the proposal"), "{note}");
    }
}

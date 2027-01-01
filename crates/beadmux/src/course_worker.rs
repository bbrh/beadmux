//! The machine behind the navpoint Implement (ARCHITECTURE 8.41). A worker of a
//! voyage starts as a delegated worker does, but the voyage and not a
//! coordinator has it.

use std::path::Path;

use beadmux_beads::{BeadDetail, BeadId, BeadsClient};
use beadmux_core::config::ConfigOverrides;
use beadmux_core::course::catalog::Adapter;
use beadmux_core::course::publish::{HostRules, Rules};
use beadmux_core::course::worker::{Launch, Line, Machine, Placed};
use beadmux_core::course::{Action, AgentChoice, CheckedStart, Navpoint};
use beadmux_core::delegate::{
    AdoptRequest, BlockerCheck, DependentBead, GitFacts, GitQuery, Launched, RestartError,
    RunAgent, SeenSession, SessionIdentity, StartPoint, StartPointError, WorkerHost as _,
    read_git_facts,
};
use beadmux_core::runtime::{EarlierWork, Runtime, StartOptions};
use beadmux_core::session::model::AgentStatus;
use beadmux_core::slots::StartSlot;
use beadmux_core::start::coordinated::check_worker_actor;
use beadmux_core::worktree::default_branch;
use beadmux_core::{BeadBrief, Config, Paths, Worktree};

use crate::delegate::{
    Delegation, RuntimeHost, StartHead, seen_sessions, status_after_start, worker_brief,
    worker_options,
};
use crate::promotion::read_for_session;

/// The size of a pane that nobody shows yet.
const SIZE: (u16, u16) = (120, 40);

pub struct VoyageHost<'a> {
    pub runtime: &'a Runtime,
    pub config: &'a Config,
    pub beads: &'a dyn BeadsClient,
}

/// The rules that can hold a publication. Each question reads the files and the
/// sessions again.
pub struct ProjectRules<'a> {
    pub runtime: &'a Runtime,
    pub overrides: ConfigOverrides,
    pub beads: &'a dyn BeadsClient,
}

impl HostRules for ProjectRules<'_> {
    async fn rules(&self, bead: &BeadId) -> Result<Rules, String> {
        let root = &self.runtime.options().project_root;
        let loaded = Config::load(self.runtime.paths(), Some(root), &self.overrides);
        let (config, _) = loaded.map_err(|error| error.to_string())?;
        let values = read_for_session(&config.promote, self.beads, bead).await?;
        let refreshed = self.runtime.refresh().await;
        refreshed.map_err(|error| format!("cannot read the agent sessions: {error}"))?;
        let stopped = |status| matches!(status, AgentStatus::Idle | AgentStatus::Exited { .. });
        let sessions = seen_sessions(self.runtime).await.into_iter();
        let working = sessions
            .filter(|seen| seen.bead == bead.as_str() && !seen.is_review && !stopped(seen.status))
            .map(|seen| seen.identity.name)
            .collect();
        Ok(Rules {
            promote: config.promote,
            values,
            working,
        })
    }
}

/// Why a worker cannot start with the settings of the operator. The sandbox
/// keeps a worker away from the remote services.
pub fn check_worker(config: &Config, agent: &AgentChoice) -> Result<(), String> {
    if !config.agent.sandbox {
        return Err(
            "a run of a workflow starts only workers in the sandbox. Set agent.sandbox = true"
                .to_owned(),
        );
    }
    check_worker_actor(config, &run_agent(agent))
}

/// [`check_worker`] for each navpoint of a start that has a worker. The
/// sessions that check a commit need the sandbox too.
pub fn check_start(config: &Config, start: &CheckedStart) -> Result<(), String> {
    let navpoints = start.course().navpoints.iter();
    let is_check =
        |navpoint: &Navpoint| navpoint.def.action().map(Action::adapter) == Some(Adapter::Verifier);
    if !config.agent.sandbox && navpoints.clone().any(is_check) {
        return Err(
            "a run of a workflow checks a commit only in the sandbox. Set agent.sandbox = true"
                .to_owned(),
        );
    }
    let has_worker =
        |navpoint: &&Navpoint| navpoint.def.action().map(Action::adapter) == Some(Adapter::Worker);
    navpoints.filter(has_worker).try_for_each(|navpoint| {
        let agent = navpoint.def.settings.agent.clone().unwrap_or_default();
        check_worker(config, &agent)
    })
}

fn run_agent(agent: &AgentChoice) -> RunAgent {
    RunAgent {
        agent: agent.agent.clone(),
        model: agent.model.clone(),
        effort: agent.effort.clone(),
    }
}

impl<'a> VoyageHost<'a> {
    fn root(&self) -> &'a Path {
        &self.runtime.options().project_root
    }

    /// A host reads the sessions one time, so each step gets a new one.
    fn host(&self) -> RuntimeHost<'a> {
        let paths: &'a Paths = self.runtime.paths();
        let delegation = Delegation {
            config: self.config,
            paths,
            workspace: &self.runtime.options().workspace,
            project_root: self.root(),
            beads: self.beads,
            runtime: Some(self.runtime),
            caller: None,
        };
        delegation.host(SIZE)
    }

    /// The options, the base branch and the expected paths of a new worker. No
    /// operator confirms a stage here, so the record gets the stage `none`.
    async fn options(
        &self,
        host: &RuntimeHost<'_>,
        launch: Launch<'_>,
        slot: Option<StartSlot>,
    ) -> Result<(StartOptions, Option<String>, Option<Vec<String>>), String> {
        check_worker(self.config, launch.agent)?;
        let values = host.start_values(&launch.bead.id).await?;
        let base = values.promotion.as_ref().map(|p| p.base.clone());
        let paths = values.paths.as_ref().map(|paths| paths.expected.clone());
        let options = StartOptions {
            slot,
            voyage: Some(launch.voyage.to_owned()),
            ..worker_options(&run_agent(launch.agent), SIZE, None, values)
        };
        Ok((options, base, paths))
    }
}

/// How a new worker ended when it exited at once. A fast worker can complete its
/// work and exit with the code 0 before the first check, so the voyage judges
/// its work. Each other exit is an error.
async fn early_end(runtime: &Runtime, name: &str) -> Result<Option<String>, String> {
    let status = status_after_start(runtime, name).await;
    let Some(status) = status.filter(|status| !status.is_live()) else {
        return Ok(None);
    };
    let text = format!("the agent in {name} exited at once: {status}");
    match status {
        AgentStatus::Exited { code: Some(0) } => Ok(Some(text)),
        _ => Err(text),
    }
}

fn brief(bead: &BeadDetail, note: Option<&str>, earlier_work: bool) -> BeadBrief {
    BeadBrief {
        note: note.map(str::to_owned),
        ..worker_brief(bead, earlier_work)
    }
}

impl Machine for VoyageHost<'_> {
    async fn sessions(&self) -> Option<Vec<SeenSession>> {
        if let Err(error) = self.runtime.refresh().await {
            tracing::warn!(%error, "cannot refresh the sessions of a voyage");
            return None;
        }
        Some(seen_sessions(self.runtime).await)
    }

    async fn check_blockers(&self, bead: &DependentBead) -> BlockerCheck {
        self.host().check_blockers(bead).await
    }

    async fn start_point(&self, bead: &str) -> Result<StartPoint, StartPointError> {
        self.host().start_point(bead, &[]).await
    }

    async fn launch(
        &self,
        launch: Launch<'_>,
        point: &StartPoint,
        slot: Option<StartSlot>,
    ) -> Result<Placed, String> {
        let host = self.host();
        let (options, base, expected_paths) = self.options(&host, launch, slot).await?;
        let brief = brief(launch.bead, launch.note, false);
        let id = &launch.bead.id;
        let begun = host.begin_worker(id, &brief, point, options, StartHead::CanAdvance);
        let launched = begun.await?;
        let expected = default_branch(id.as_str());
        if launched.branch.as_ref() != Some(&expected) {
            let name = &launched.session.name;
            if let Err(error) = self.runtime.stop_agent(name).await {
                tracing::warn!(session = name, %error, "cannot stop a worker on a wrong branch");
            }
            return Err(format!(
                "the session {name} did not get the branch {expected}. Another worktree has it \
                 checked out"
            ));
        }
        let ended = early_end(self.runtime, &launched.session.name).await?;
        Ok(Placed {
            launched,
            base,
            expected_paths,
            ended,
        })
    }

    async fn replace(
        &self,
        launch: Launch<'_>,
        line: Line<'_>,
        slot: Option<StartSlot>,
    ) -> Result<Launched, RestartError> {
        let host = self.host();
        let options = self.options(&host, launch, slot).await;
        let (options, ..) = options.map_err(|reason| RestartError {
            reason,
            session: None,
        })?;
        let earlier = EarlierWork {
            session: line.session.name.clone(),
            worktree: Worktree {
                path: line.worktree.clone(),
                branch: line.branch.to_owned(),
                chosen: false,
            },
            head: line.head.to_owned(),
            start_commit: line.start_commit.to_owned(),
        };
        let brief = brief(launch.bead, launch.note, true);
        let id = &launch.bead.id;
        let launched = host.begin_again(id, &brief, earlier, options).await?;
        match early_end(self.runtime, &launched.session.name).await {
            Ok(_) => Ok(launched),
            Err(reason) => Err(RestartError {
                reason,
                session: Some(launched.session),
            }),
        }
    }

    async fn adopt(
        &self,
        bead: &str,
        session: &SessionIdentity,
        point: Option<&StartPoint>,
    ) -> Result<Placed, String> {
        let host = self.host();
        let request = AdoptRequest {
            bead,
            session,
            start_point: point,
        };
        let launched = host.check_adoption(request).await?;
        let values = host.start_values(&BeadId::new(bead)).await?;
        Ok(Placed {
            launched,
            base: values.promotion.map(|promotion| promotion.base),
            expected_paths: values.paths.map(|paths| paths.expected),
            ended: None,
        })
    }

    async fn git_facts(&self, query: GitQuery) -> GitFacts {
        let mut facts = read_git_facts(self.root(), &[query]).await;
        facts.pop().unwrap_or_else(GitFacts::unreadable)
    }

    async fn send(&self, session: &str, text: &str) -> Result<(), String> {
        let sent = self.runtime.send_prompt(session, text).await;
        sent.map_err(|error| error.to_string())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::path::PathBuf;
    use std::process::Command;
    use std::time::Duration;

    use beadmux_beads::BeadStatus;
    use beadmux_beads::fake::{FakeBeadsClient, bead};
    use beadmux_core::course::runner::{Progress, Runner, State};
    use beadmux_core::course::worker::{Worker, WorkerRecord};
    use beadmux_core::course::{Course, CourseStore, Environment, Fact, NavpointDef};
    use beadmux_core::delegate::StepCaller;
    use beadmux_core::promote::{Stage, Via};
    use beadmux_core::promoter::BeadFacts;
    use beadmux_core::runtime::RuntimeOptions;
    use beadmux_core::{AgentRegistry, BeadBrief};

    use super::*;

    pub(crate) fn git(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.email=test@example.com", "-c", "user.name=test"])
            .args(args)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .output()
            .unwrap();
        assert!(output.status.success(), "git failed");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    fn commit(dir: &Path, file: &str) -> String {
        std::fs::write(dir.join(file), file).unwrap();
        git(dir, &["add", file]);
        git(dir, &["commit", "-q", "-m", file]);
        git(dir, &["rev-parse", "HEAD"])
    }

    /// The real runtime with a fake tmux: no agent runs.
    pub(crate) async fn runtime(base: &Path, config: &Config) -> Runtime {
        let project = base.join("project");
        std::fs::create_dir_all(project.join(".beads")).unwrap();
        git(&project, &["init", "-q", "-b", "main"]);
        commit(&project, "first.txt");
        let socket = "bdm-test-voyage".to_owned();
        let tmux = beadmux_testutil::fake_tmux(base);
        let tmux = beadmux_tmux::Tmux::new(socket.clone()).with_binary(tmux);
        let options = RuntimeOptions {
            tmux_socket: socket,
            bd: None,
            bdm_exe: PathBuf::from("/usr/local/bin/bdm"),
            workspace: project.join(".beads"),
            project_root: project,
            monitor_interval: Duration::from_secs(60),
            gh: base.join("no-gh"),
            lock_program: Some(beadmux_core::LockProgram::Bubblewrap(
                beadmux_testutil::fake_bwrap(base),
            )),
        };
        let paths = Paths::new(base.join("config"), base.join("data"));
        let agents = AgentRegistry::builtin().unwrap();
        Runtime::open_with_tmux(paths, config.clone(), agents, options, tmux)
            .await
            .unwrap()
    }

    pub(crate) fn config(base: &Path) -> Config {
        let agent = base.join("agent");
        beadmux_testutil::write_executable(&agent, "#!/bin/sh\nexit 0\n");
        let mut config = Config::default();
        let claude = config.agents.entry("claude".to_owned()).or_default();
        claude.command = Some(agent.display().to_string());
        config.queue.max_agents = 4;
        config.queue.need_mib = 0;
        config.promote.stages = vec![Stage {
            name: "main".to_owned(),
            branch: "main".to_owned(),
            via: Via::Pr,
        }];
        config
    }

    fn start(runtime: &Runtime, config: &Config) -> CheckedStart {
        let env = Environment {
            agents: runtime.agents(),
            config,
            project_root: &runtime.options().project_root,
        };
        let course = Course::standalone(NavpointDef::plain("implement"));
        let inputs = [(Fact::Bead, "x-1".to_owned())].into();
        course.start(inputs, &env).unwrap()
    }

    #[tokio::test]
    async fn a_voyage_owns_its_worker_and_no_exit_promotes_its_work() {
        let dir = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap();
        let config = config(&base);
        let runtime = runtime(&base, &config).await;
        let mut one = bead("x-1", "One");
        one.metadata = [("bdm_promote".to_owned(), "main".to_owned())].into();
        let beads = FakeBeadsClient::with_beads(vec![one, bead("x-2", "Two")]);
        let store = CourseStore::for_workspace(runtime.paths(), &runtime.options().workspace);
        let runner = Runner::new(&runtime);
        let checked = start(&runtime, &config);
        let voyage = runner.begin_real(&StepCaller::Operator, "Alice".into(), checked);
        let id = voyage.await.unwrap().start.id;

        let direct = async |bead: &str| {
            let agent = RunAgent::default();
            let options = worker_options(&agent, SIZE, None, Default::default());
            let brief = BeadBrief::title_only("Direct");
            runtime.start_agent_with(bead, &brief, options).await
        };
        let refused = direct("x-1").await.unwrap_err().to_string();
        assert!(refused.contains(&id));

        let host = VoyageHost {
            runtime: &runtime,
            config: &config,
            beads: &beads,
        };
        let mut worker = Worker::new(store.clone(), &beads, host);
        let drive = runner.drive(&StepCaller::Operator, &id, &mut worker);
        let work = async {
            while store.status(&id).unwrap().progress.state != State::Waiting {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            let session = runtime.find_session("bdm-x-1");
            let session = session.expect("a worker session").session;
            assert_eq!(session.sandbox, Some(true));
            assert_eq!(session.owner, None);
            let promotion = session.promotion.unwrap();
            assert!(promotion.is_none());
            assert_eq!(promotion.base, "main");
            let tree = session.worktree.unwrap();
            assert_eq!(tree.branch, "bead/x-1");
            // Another bead starts as before.
            let other = direct("x-2").await.unwrap().view.session;
            assert_eq!(other.name, "bdm-x-2");

            let head = commit(&tree.path, "one.txt");
            beads.close(&BeadId::new("x-1"), "done").await.unwrap();
            let facts = BeadFacts {
                closed: true,
                title: "One".into(),
                description: String::new(),
            };
            let promoted = runtime.promote("bdm-x-1", &beads, facts, None, None).await;
            let refused = promoted.unwrap_err().to_string();
            assert!(refused.contains(&id));
            std::fs::write(base.join("bdm-x-1.dead"), "").unwrap();
            head
        };
        let (done, head) = tokio::join!(drive, work);
        let done = done.unwrap().progress;
        assert_eq!(done.state, State::Completed);
        assert!(done.facts[&Fact::Commit] == head);
        let main = git(&runtime.options().project_root, &["rev-parse", "main"]);
        let record = store.worker(&id).unwrap().unwrap();
        assert!(record.start_commit == Some(main));
        assert_eq!(record.base.as_deref(), Some("main"));
        let closed = beads.show(&BeadId::new("x-1")).await.unwrap();
        assert_eq!(closed.status, BeadStatus::Closed);
        // The end of the voyage gives the bead back.
        runtime.check_voyage("x-1", None).await.unwrap();
        assert!(runtime.check_voyage("x-1", Some(&id)).await.is_err());
    }

    /// What the agent does before the start of its session returns.
    struct Fast {
        /// A script in the worktree.
        work: &'static str,
        code: i32,
        closes: bool,
    }

    const COMMIT: &str = "echo 1 > result.csv; git add result.csv; commit -m result";

    impl Fast {
        const VALID: Self = Self {
            work: COMMIT,
            code: 0,
            closes: true,
        };

        /// Puts a script before the fake tmux of [`runtime`]. The start of a
        /// session waits until the test closed the bead.
        fn install(&self, base: &Path) {
            std::fs::rename(base.join("tmux"), base.join("tmux-inner")).unwrap();
            let script = r#"#!/bin/sh
dir='@DIR@'
commit() { git -c user.email=t@example.com -c user.name=t commit -q "$@"; }
case "$*" in
*new-session*)
  "$dir/tmux-inner" "$@" || exit 1
  (cd "$dir/project/.bdm/worktrees/bdm-x-1" && { @WORK@; }) >&2 || exit 1
  touch "$dir/worked"
  while [ ! -f "$dir/closed" ]; do sleep 0.02; done
  touch "$dir/bdm-x-1.dead"
  ;;
*) "$dir/tmux-inner" "$@" | sed 's/|~|1|~||~||~|/|~|1|~|@CODE@|~||~|/' ;;
esac
"#;
            let script = script
                .replace("@DIR@", &base.display().to_string())
                .replace("@WORK@", self.work)
                .replace("@CODE@", &self.code.to_string());
            beadmux_testutil::write_executable(base.join("tmux"), &script);
        }

        /// The end of the turn: the close of the bead.
        async fn finish(&self, base: &Path, beads: &FakeBeadsClient) {
            while !base.join("worked").exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            if self.closes {
                beads.close(&BeadId::new("x-1"), "done").await.unwrap();
            }
            std::fs::write(base.join("closed"), "").unwrap();
        }
    }

    /// The end of a voyage whose worker is `fast`.
    struct Ended {
        progress: Progress,
        record: WorkerRecord,
        bead: (BeadStatus, Option<String>),
        starts: usize,
        head: String,
        main: String,
    }

    async fn voyage_with(fast: Fast) -> Ended {
        let dir = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap();
        let config = config(&base);
        let runtime = runtime(&base, &config).await;
        fast.install(&base);
        let beads = FakeBeadsClient::with_beads(vec![bead("x-1", "One")]);
        let store = CourseStore::for_workspace(runtime.paths(), &runtime.options().workspace);
        let runner = Runner::new(&runtime);
        let checked = start(&runtime, &config);
        let voyage = runner.begin_real(&StepCaller::Operator, "Alice".into(), checked);
        let id = voyage.await.unwrap().start.id;
        let host = VoyageHost {
            runtime: &runtime,
            config: &config,
            beads: &beads,
        };
        let mut worker = Worker::new(store.clone(), &beads, host);
        let drive = runner.drive(&StepCaller::Operator, &id, &mut worker);
        let (done, ()) = tokio::join!(drive, fast.finish(&base, &beads));
        let bead = beads.show(&BeadId::new("x-1")).await.unwrap();
        let project = &runtime.options().project_root;
        Ended {
            progress: done.unwrap().progress,
            record: store.worker(&id).unwrap().unwrap(),
            bead: (bead.status, bead.assignee),
            starts: std::fs::read_to_string(base.join("starts"))
                .unwrap()
                .lines()
                .count(),
            head: git(project, &["rev-parse", "bead/x-1"]),
            main: git(project, &["rev-parse", "main"]),
        }
    }

    #[tokio::test]
    async fn a_commit_a_close_and_an_exit_before_the_first_check_are_a_result() {
        let ended = voyage_with(Fast::VALID).await;
        let reason = &ended.progress.reason;
        assert_eq!(ended.progress.state, State::Completed, "{reason:?}");
        assert_eq!(ended.progress.facts[&Fact::Commit], ended.head);
        assert_ne!(ended.head, ended.main);
        // The start commit is the one before the agent, not its first commit.
        assert_eq!(ended.record.start_commit, Some(ended.main));
        assert_eq!(ended.record.tasks.len(), 1);
        assert_eq!(ended.starts, 1);
        assert_eq!(ended.bead, (BeadStatus::Closed, Some("Alice".into())));
    }

    #[tokio::test]
    async fn a_fast_exit_without_a_valid_result_gives_no_commit() {
        let closed = (BeadStatus::Closed, Some("Alice".to_owned()));
        let free = (BeadStatus::Open, None);
        let cases = [
            (COMMIT, 1, true, &closed, "Exited (1)"),
            (COMMIT, 0, false, &free, "Exited (0)"),
            ("true", 0, true, &closed, "no new commit"),
            (
                "echo 1 > a; git add a; commit -m a; echo 2 > b",
                0,
                true,
                &closed,
                "1 files",
            ),
            (
                "git checkout -q -b other; echo 1 > a; git add a; commit -m a",
                0,
                true,
                &closed,
                "does not have the branch",
            ),
            (
                "commit --amend -m moved",
                0,
                true,
                &closed,
                "does not have the commit",
            ),
        ];
        let runs = cases.map(async |(work, code, closes, bead, text)| {
            let ended = voyage_with(Fast { work, code, closes }).await;
            let progress = ended.progress;
            let question = progress.question.map(|question| question.text);
            let why = question.or(progress.reason).unwrap();
            assert!(why.contains(text), "{work}: {why}");
            assert_ne!(progress.state, State::Completed, "{work}");
            assert!(!progress.facts.contains_key(&Fact::Commit), "{work}");
            assert_eq!(ended.starts, 1, "{work}");
            assert_eq!(&ended.bead, bead, "{work}");
        });
        futures::future::join_all(runs).await;
    }

    #[tokio::test]
    async fn a_delegated_worker_still_needs_an_unmoved_head_and_a_live_agent() {
        for (work, text) in [(COMMIT, "not at a commit of"), ("true", "exited at once")] {
            let dir = tempfile::tempdir().unwrap();
            let base = std::fs::canonicalize(dir.path()).unwrap();
            let config = config(&base);
            let runtime = runtime(&base, &config).await;
            let fast = Fast {
                work,
                ..Fast::VALID
            };
            fast.install(&base);
            let beads = FakeBeadsClient::with_beads(vec![bead("x-1", "One")]);
            let host = VoyageHost {
                runtime: &runtime,
                config: &config,
                beads: &beads,
            };
            let host = host.host();
            let id = BeadId::new("x-1");
            let brief = BeadBrief::title_only("One");
            let options = worker_options(&RunAgent::default(), SIZE, None, Default::default());
            let start = host.start_worker(&id, &brief, &StartPoint::Base, options);
            let (started, ()) = tokio::join!(start, fast.finish(&base, &beads));
            let error = started.unwrap_err();
            assert!(error.contains(text), "{error}");
        }
    }

    #[tokio::test]
    async fn a_worker_needs_the_sandbox_and_the_actor_of_the_claim() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = config(dir.path());
        let agent = AgentChoice::default();
        assert_eq!(check_worker(&config, &agent), Ok(()));
        config.agents.entry("claude".into()).or_default().actor = Some("robot".into());
        assert!(check_worker(&config, &agent).unwrap_err().contains("actor"));
        config.agent.sandbox = false;
        let refused = check_worker(&config, &agent).unwrap_err();
        assert!(refused.contains("sandbox"));
    }
}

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
use beadmux_core::worktree::default_branch;
use beadmux_core::{BeadBrief, Config, Paths, Worktree};

use crate::delegate::{
    Delegation, RuntimeHost, check_worker_actor, seen_sessions, worker_brief, worker_options,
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
            "a voyage starts only workers in the sandbox. Set agent.sandbox = true".to_owned(),
        );
    }
    check_worker_actor(config, &run_agent(agent))
}

/// [`check_worker`] for each navpoint of a start that has a worker. The
/// sessions that check a commit need the sandbox too.
pub fn check_start(config: &Config, start: &CheckedStart) -> Result<(), String> {
    let navpoints = start.course().navpoints.iter();
    let is_check = |navpoint: &Navpoint| {
        navpoint.def.action().and_then(Action::adapter) == Some(Adapter::Verifier)
    };
    if !config.agent.sandbox && navpoints.clone().any(is_check) {
        return Err(
            "a voyage checks a commit only in the sandbox. Set agent.sandbox = true".to_owned(),
        );
    }
    let has_worker = |navpoint: &&Navpoint| {
        navpoint.def.action().and_then(Action::adapter) == Some(Adapter::Worker)
    };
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
        let launched = host.start_worker(id, &brief, point, options).await?;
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
        Ok(Placed {
            launched,
            base,
            expected_paths,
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
        host.continue_worker(id, &brief, earlier, options).await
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
mod tests {
    use std::path::PathBuf;
    use std::process::Command;
    use std::time::Duration;

    use beadmux_beads::BeadStatus;
    use beadmux_beads::fake::{FakeBeadsClient, bead};
    use beadmux_core::course::runner::{Runner, State};
    use beadmux_core::course::worker::Worker;
    use beadmux_core::course::{Course, CourseStore, Environment, Fact, NavpointDef};
    use beadmux_core::delegate::StepCaller;
    use beadmux_core::promote::{Stage, Via};
    use beadmux_core::promoter::BeadFacts;
    use beadmux_core::runtime::RuntimeOptions;
    use beadmux_core::{AgentRegistry, BeadBrief};

    use super::*;

    fn git(dir: &Path, args: &[&str]) -> String {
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
    async fn runtime(base: &Path, config: &Config) -> Runtime {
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
            lock_program: None,
        };
        let paths = Paths::new(base.join("config"), base.join("data"));
        let agents = AgentRegistry::builtin().unwrap();
        Runtime::open_with_tmux(paths, config.clone(), agents, options, tmux)
            .await
            .unwrap()
    }

    fn config(base: &Path) -> Config {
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

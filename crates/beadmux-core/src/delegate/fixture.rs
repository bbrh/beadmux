//! The machine, `bd` and the repository of the tests of the recovery.
//!
//! The git repository, the worktrees and the run store are real. The agent
//! sessions exist only in [`Host`]. A test can stop a step before and after
//! each external action ([`Machine::crash`]), as a crash does.

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use beadmux_beads::fake::{FakeBeadsClient, bead, dependency};
use beadmux_beads::{
    Bead, BeadDetail, BeadEdit, BeadId, BeadStatus, BeadsClient, BeadsError, Comment, DepKind,
    NewBead, VersionInfo, WhereInfo,
};
use chrono::{DateTime, SubsecRound, TimeDelta, Utc};
use tokio::sync::Notify;

use super::Result;
use super::blockers::check_blockers;
use super::caller::StepCaller;
use super::dispatch::{
    AdoptRequest, RestartError, RestartRequest, Started, Steps, WorkerHost, WorkerRequest,
};
use super::git_facts::{GitFacts, GitQuery, read_git_facts};
use super::outcome::{ResultState, SessionFacts};
use super::reconcile::{CoordinatorFinding, Finding, SeenSession};
use super::recover::Settled;
use super::route::{Route, RouteFacts};
use super::run::{
    Attempt, AttemptKind, AttemptPhase, BeadEntry, BeadState, Launched, NewRun, RunAgent,
    RunLimits, RunMode, RunRecord, RunScope, RunStore, SessionIdentity,
};
use super::select::{BlockerCheck, DependentBead, Prerequisite};
use super::start_point::{
    HostMerges, StartPoint, StartPointError, check_adopted_start, check_old_branch,
    check_worker_start, prepare_start_point,
};
use crate::capacity::Report;
use crate::routing::{Profile, ProfileCheck, Task, Unsupported};
use crate::session::model::{AgentStatus, Worktree};
use crate::worktree::{self, StateCheck};

type HostResult<T> = std::result::Result<T, String>;
type BeadsResult<T> = std::result::Result<T, BeadsError>;

pub const CLAIMANT: &str = "Operator";
pub const BEAD: &str = "x-1";
pub const WORKER: &str = "bdm-x-1";
pub const COORDINATOR: &str = "bdm-root-repo";
const WORKTREES: &str = ".bdm/worktrees";

pub fn git(dir: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.email=test@example.com", "-c", "user.name=test"])
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .output()
        .unwrap();
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "git {args:?}: {error}");
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

/// An external action of a step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Point {
    /// The conditional claim in `bd`.
    Claim,
    /// The release of a claim in `bd`.
    Release,
    /// The change of a status in `bd`.
    SetStatus,
    /// The preparation of the start point.
    Prepare,
    /// The worktree of a launch.
    Worktree,
    /// The start of a session: a worker or a coordinator.
    Session,
    /// The prompt for a worker.
    Prompt,
    /// The read of the facts of a worker: the receipt of its result.
    Facts,
}

/// Where a step stops.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    Before(Point),
    After(Point),
}

/// The clock and the stop point that the host and `bd` share.
pub struct Machine {
    last: Mutex<DateTime<Utc>>,
    stop: Mutex<Option<Stop>>,
    stopped: Notify,
    resumed: Notify,
}

impl Machine {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            last: Mutex::new(Utc::now()),
            stop: Mutex::default(),
            stopped: Notify::new(),
            resumed: Notify::new(),
        })
    }

    /// The time now. Each value is later than the value before it.
    pub fn now(&self) -> DateTime<Utc> {
        let mut last = self.last.lock().unwrap();
        *last = Utc::now().max(*last + TimeDelta::microseconds(1));
        *last
    }

    /// Moves the clock forward. No test waits for a time.
    pub fn skip(&self, delta: TimeDelta) {
        *self.last.lock().unwrap() += delta;
    }

    async fn pass(&self, here: Stop) {
        let is_here = {
            let mut stop = self.stop.lock().unwrap();
            let is_here = *stop == Some(here);
            if is_here {
                *stop = None;
            }
            is_here
        };
        if is_here {
            self.stopped.notify_one();
            // After a crash, nobody resumes the step.
            self.resumed.notified().await;
        }
    }

    /// Runs `step` until it comes to `stop`, and then drops it. All that the
    /// step had in memory is lost, and its lock is free.
    pub async fn crash<T: std::fmt::Debug>(&self, stop: Stop, step: impl Future<Output = T>) {
        *self.stop.lock().unwrap() = Some(stop);
        tokio::select! {
            done = step => panic!("the step did not come to {stop:?}: {done:?}"),
            () = self.stopped.notified() => {}
        }
    }

    /// Runs `step` until it comes to `stop`, does `other` there, and then
    /// runs `step` to its end.
    pub async fn during<T: std::fmt::Debug>(
        &self,
        stop: Stop,
        step: impl Future<Output = T>,
        other: impl Future<Output = ()>,
    ) -> T {
        *self.stop.lock().unwrap() = Some(stop);
        let mut step = std::pin::pin!(step);
        tokio::select! {
            done = &mut step => panic!("the step did not come to {stop:?}: {done:?}"),
            () = self.stopped.notified() => {}
        }
        other.await;
        self.resumed.notify_one();
        step.await
    }
}

/// `bd` with stop points. As `bd` does, each write gives the bead a new
/// `updated_at` in full seconds, which can be rounded up.
pub struct Bd {
    fake: Arc<FakeBeadsClient>,
    machine: Arc<Machine>,
}

impl Bd {
    pub fn new(fake: Arc<FakeBeadsClient>, machine: Arc<Machine>) -> Self {
        Self { fake, machine }
    }

    async fn stamp(&self, ids: &[BeadId]) -> BeadsResult<()> {
        let at = (self.machine.now() + TimeDelta::milliseconds(999)).trunc_subsecs(0);
        let mut beads = self.fake.list_all().await?;
        for bead in beads.iter_mut().filter(|bead| ids.contains(&bead.id)) {
            bead.updated_at = at;
            bead.closed_at = bead.closed_at.map(|_| at);
        }
        self.fake.set_beads(beads);
        Ok(())
    }
}

impl Deref for Bd {
    type Target = FakeBeadsClient;

    fn deref(&self) -> &FakeBeadsClient {
        &self.fake
    }
}

#[async_trait::async_trait]
impl BeadsClient for Bd {
    async fn claim_unassigned(&self, id: &BeadId, assignee: &str) -> BeadsResult<bool> {
        self.machine.pass(Stop::Before(Point::Claim)).await;
        let claimed = self.fake.claim_unassigned(id, assignee).await?;
        if claimed {
            self.stamp(std::slice::from_ref(id)).await?;
        }
        self.machine.pass(Stop::After(Point::Claim)).await;
        Ok(claimed)
    }

    async fn release_claim(&self, id: &BeadId, assignee: &str) -> BeadsResult<bool> {
        self.machine.pass(Stop::Before(Point::Release)).await;
        let released = self.fake.release_claim(id, assignee).await?;
        if released {
            self.stamp(std::slice::from_ref(id)).await?;
        }
        self.machine.pass(Stop::After(Point::Release)).await;
        Ok(released)
    }

    async fn set_status_all(&self, ids: &[BeadId], status: BeadStatus) -> BeadsResult<()> {
        self.machine.pass(Stop::Before(Point::SetStatus)).await;
        self.fake.set_status_all(ids, status).await?;
        self.stamp(ids).await?;
        self.machine.pass(Stop::After(Point::SetStatus)).await;
        Ok(())
    }

    async fn set_in_progress(
        &self,
        id: &BeadId,
        from: BeadStatus,
        assignee: Option<&str>,
    ) -> BeadsResult<bool> {
        self.machine.pass(Stop::Before(Point::SetStatus)).await;
        let changed = self.fake.set_in_progress(id, from, assignee).await?;
        if changed {
            self.stamp(std::slice::from_ref(id)).await?;
        }
        self.machine.pass(Stop::After(Point::SetStatus)).await;
        Ok(changed)
    }

    async fn close_all(&self, ids: &[BeadId], reason: &str) -> BeadsResult<()> {
        self.fake.close_all(ids, reason).await?;
        self.stamp(ids).await
    }

    async fn reopen_all(&self, ids: &[BeadId]) -> BeadsResult<()> {
        self.fake.reopen_all(ids).await?;
        self.stamp(ids).await
    }

    async fn edit(&self, id: &BeadId, edit: &BeadEdit) -> BeadsResult<()> {
        self.fake.edit(id, edit).await?;
        self.stamp(std::slice::from_ref(id)).await
    }

    async fn claim_all(&self, ids: &[BeadId]) -> BeadsResult<()> {
        self.fake.claim_all(ids).await?;
        self.stamp(ids).await
    }

    async fn list_all(&self) -> BeadsResult<Vec<Bead>> {
        self.fake.list_all().await
    }

    async fn ready(&self) -> BeadsResult<Vec<Bead>> {
        self.fake.ready().await
    }

    async fn where_info(&self) -> BeadsResult<WhereInfo> {
        self.fake.where_info().await
    }

    async fn version(&self) -> BeadsResult<VersionInfo> {
        self.fake.version().await
    }

    async fn list_some(&self, ids: &[BeadId]) -> BeadsResult<Vec<Bead>> {
        self.fake.list_some(ids).await
    }

    async fn show(&self, id: &BeadId) -> BeadsResult<BeadDetail> {
        self.fake.show(id).await
    }

    async fn comments(&self, id: &BeadId) -> BeadsResult<Vec<Comment>> {
        self.fake.comments(id).await
    }

    async fn create(&self, bead: &NewBead) -> BeadsResult<BeadId> {
        self.fake.create(bead).await
    }
}

/// The machine: a real repository, and sessions that exist only here. As the
/// real host, it starts no second worker on a bead and no second
/// coordinator: such a start fails the test.
pub struct Host {
    pub repo: PathBuf,
    pub machine: Arc<Machine>,
    pub sessions: Mutex<Vec<SeenSession>>,
    /// The names of the sessions that this host started.
    starts: Mutex<Vec<String>>,
    /// The start commit in the record of each session.
    start_commits: Mutex<HashMap<String, String>>,
    /// The time of the result file of each session.
    results: Mutex<HashMap<String, DateTime<Utc>>>,
    /// The sessions that got a prompt.
    prompts: Mutex<Vec<String>>,
    pub fail_start: Mutex<Option<String>>,
    pub exits_at_once: Mutex<bool>,
    /// An error makes each check of an adoption fail.
    pub adoption: Mutex<HostResult<()>>,
    /// The merged pull requests on the git host: the head and the merge
    /// commit. An error makes each question fail.
    pub merged: Mutex<HostResult<Vec<(String, String)>>>,
    pub routing: Mutex<Routing>,
    /// The choice of each start: the bead and the profile of a routed run.
    pub choices: Mutex<Vec<(String, Option<Profile>)>>,
}

/// What a fake host knows for the choice of a profile.
#[derive(Default)]
pub struct Routing {
    /// `None`: the host cannot read the usage limits.
    pub report: Option<Report>,
    /// The present `routing.allowed_profiles` of the project.
    pub allowed: Option<Vec<String>>,
    /// The agents without a definition.
    pub removed: Vec<String>,
    /// The tasks of each read.
    pub reads: Vec<Vec<Task>>,
    /// The choice in the session record of an adopted worker.
    pub adopted: Option<Profile>,
}

impl Host {
    fn new(repo: PathBuf, machine: Arc<Machine>) -> Self {
        Self {
            repo,
            machine,
            sessions: Mutex::default(),
            starts: Mutex::default(),
            start_commits: Mutex::default(),
            results: Mutex::default(),
            prompts: Mutex::default(),
            fail_start: Mutex::default(),
            exits_at_once: Mutex::default(),
            adoption: Mutex::new(Ok(())),
            merged: Mutex::new(Ok(Vec::new())),
            routing: Mutex::default(),
            choices: Mutex::default(),
        }
    }

    fn chose(&self, bead: &str, route: Option<&Route>) {
        let choice = route.map(|route| route.choice.clone());
        self.choices.lock().unwrap().push((bead.to_owned(), choice));
    }

    /// Adds a live session. A worker has the first coordinator as its owner,
    /// and its worktree started at the base.
    pub fn add(&self, name: &str, bead: &str, tree: Option<Worktree>) -> SessionIdentity {
        let owner = (!bead.is_empty()).then(|| COORDINATOR.to_owned());
        self.add_owned(name, bead, tree, owner, "main")
    }

    fn add_owned(
        &self,
        name: &str,
        bead: &str,
        tree: Option<Worktree>,
        owner: Option<String>,
        start_at: &str,
    ) -> SessionIdentity {
        let identity = SessionIdentity {
            name: name.to_owned(),
            started_at: Some(self.now()),
            resume_id: None,
        };
        // The start of a session removes the old result file of its name.
        self.results.lock().unwrap().remove(name);
        let start = match &tree {
            Some(tree) => git(&tree.path, &["merge-base", "HEAD", start_at]),
            None => git(&self.repo, &["rev-parse", start_at]),
        };
        let mut commits = self.start_commits.lock().unwrap();
        commits.insert(name.to_owned(), start);
        let mut sessions = self.sessions.lock().unwrap();
        sessions.retain(|session| session.identity.name != name);
        sessions.push(SeenSession {
            identity: identity.clone(),
            bead: bead.to_owned(),
            owner,
            status: AgentStatus::Running,
            in_tmux: true,
            ended_at: None,
            worktree: tree,
            is_review: false,
        });
        identity
    }

    /// Starts a session as a real host does, with the faults of a test.
    async fn start(
        &self,
        name: &str,
        bead: &str,
        tree: Option<Worktree>,
        owner: Option<String>,
    ) -> HostResult<SessionIdentity> {
        if let Some(reason) = self.fail_start.lock().unwrap().take() {
            return Err(reason);
        }
        self.machine.pass(Stop::Before(Point::Session)).await;
        let live = self.live_on(bead);
        assert!(live.is_empty(), "{name} starts, and {live:?} lives");
        let identity = self.add_owned(name, bead, tree, owner, "HEAD");
        self.starts.lock().unwrap().push(name.to_owned());
        self.machine.pass(Stop::After(Point::Session)).await;
        Ok(identity)
    }

    /// The live sessions on `bead`. The empty id gives the project sessions.
    pub fn live_on(&self, bead: &str) -> Vec<String> {
        let sessions = self.sessions.lock().unwrap();
        let live = sessions.iter().filter(|s| s.is_live() && s.bead == bead);
        live.map(|s| s.identity.name.clone()).collect()
    }

    pub fn change(&self, name: &str, change: impl FnOnce(&mut SeenSession)) {
        let mut sessions = self.sessions.lock().unwrap();
        let found = sessions.iter_mut().find(|s| s.identity.name == name);
        change(found.unwrap());
    }

    pub fn starts(&self) -> Vec<String> {
        self.starts.lock().unwrap().clone()
    }

    pub fn prompts(&self) -> Vec<String> {
        self.prompts.lock().unwrap().clone()
    }

    /// The agent `name` writes its result file and ends its turn.
    pub fn report(&self, name: &str) {
        let at = self.now();
        self.results.lock().unwrap().insert(name.to_owned(), at);
        self.change(name, |session| session.status = AgentStatus::Idle);
    }

    /// The session `name` exits, and its record stays.
    pub fn exit(&self, name: &str) {
        self.change(name, |session| {
            session.in_tmux = false;
            session.status = AgentStatus::Exited { code: None };
        });
    }

    /// The operator removes the session `name` with its record.
    pub fn remove(&self, name: &str) {
        let mut sessions = self.sessions.lock().unwrap();
        sessions.retain(|session| session.identity.name != name);
        self.results.lock().unwrap().remove(name);
    }

    /// A reboot ends all sessions. Their records and their files stay.
    pub fn reboot(&self) {
        let sessions = self.sessions.lock().unwrap().clone();
        for session in sessions {
            self.exit(&session.identity.name);
        }
        self.machine.skip(TimeDelta::hours(1));
    }
}

impl HostMerges for Host {
    async fn merge_commits(&self, _: &str, head: &str) -> HostResult<Vec<String>> {
        let merged = self.merged.lock().unwrap().clone()?;
        let of_head = merged.into_iter().filter(|(found, _)| found == head);
        Ok(of_head.map(|(_, merge)| merge).collect())
    }
}

impl WorkerHost for Host {
    fn now(&self) -> DateTime<Utc> {
        self.machine.now()
    }

    async fn live_sessions(&self) -> BTreeMap<String, String> {
        let sessions = self.sessions.lock().unwrap();
        let live = sessions
            .iter()
            .filter(|s| s.is_live() && !s.bead.is_empty());
        live.map(|s| (s.bead.clone(), s.identity.name.clone()))
            .collect()
    }

    async fn route_facts(&self, _: &RunRecord, tasks: &[Task]) -> HostResult<RouteFacts> {
        let mut routing = self.routing.lock().unwrap();
        routing.reads.push(tasks.to_vec());
        let removed = routing.removed.clone();
        Ok(RouteFacts {
            report: routing.report.clone().ok_or("no usage limits")?,
            allowed: routing.allowed.clone(),
            check: Box::new(move |profile| {
                if removed.contains(&profile.agent) {
                    ProfileCheck::Unsupported(Unsupported::UnknownAgent)
                } else {
                    ProfileCheck::Supported
                }
            }),
        })
    }

    async fn start_point(
        &self,
        bead: &str,
        after: &[Prerequisite],
    ) -> std::result::Result<StartPoint, StartPointError> {
        self.machine.pass(Stop::Before(Point::Prepare)).await;
        prepare_start_point(&self.repo, bead, after, None, Path::new(WORKTREES)).await
    }

    async fn check_blockers(&self, bead: &DependentBead) -> BlockerCheck {
        check_blockers(&self.repo, bead, None, self).await
    }

    async fn check_old_branch(&self, bead: &str, after: &[Prerequisite]) -> Option<String> {
        check_old_branch(&self.repo, bead, after, None, Path::new(WORKTREES)).await
    }

    async fn launch(&self, request: WorkerRequest<'_>) -> HostResult<Launched> {
        let bead = request.bead.id.as_str();
        // The claim comes before the launch.
        assert_eq!(request.bead.status, BeadStatus::InProgress);
        assert_eq!(request.bead.assignee.as_deref(), Some(CLAIMANT));
        self.machine.pass(Stop::Before(Point::Worktree)).await;
        self.chose(bead, request.route);
        let name = format!("bdm-{bead}");
        let made = worktree::prepare(&self.repo, Path::new(WORKTREES), &name, bead, None, None);
        let tree = made.await.map_err(|error| error.to_string())?.worktree;
        self.machine.pass(Stop::After(Point::Worktree)).await;
        let owner = request.run.coordinator_session.clone();
        let session = self.start(&name, bead, Some(tree.clone()), owner).await?;
        let checked = check_worker_start(&self.repo, &tree.path, request.start_point, None).await;
        let base = checked.map_err(|error| error.to_string())?;
        Ok(Launched {
            session,
            worktree: Some(tree.path),
            branch: Some(tree.branch),
            base_commit: Some(base),
            choice: None,
        })
    }

    async fn restart(
        &self,
        request: RestartRequest<'_>,
    ) -> std::result::Result<Launched, RestartError> {
        let failed = |reason| RestartError {
            reason,
            session: None,
        };
        let tree = Worktree {
            path: request.worktree.to_path_buf(),
            branch: request.branch.to_owned(),
            chosen: false,
        };
        let reused = worktree::reuse(&self.repo, &tree, request.head).await;
        reused.map_err(|error| failed(error.to_string()))?;
        let owner = request.run.coordinator_session.clone();
        let bead = request.bead.id.as_str();
        self.chose(bead, request.route);
        let started = self.start(&request.gone.name, bead, Some(tree), owner);
        let session = started.await.map_err(failed)?;
        if *self.exits_at_once.lock().unwrap() {
            self.change(&session.name, |s| s.in_tmux = false);
            return Err(RestartError {
                reason: "the agent exited at once".to_owned(),
                session: Some(session),
            });
        }
        Ok(Launched {
            session,
            worktree: Some(request.worktree.to_path_buf()),
            branch: Some(request.branch.to_owned()),
            base_commit: None,
            choice: None,
        })
    }

    async fn check_adoption(&self, request: AdoptRequest<'_>) -> HostResult<Launched> {
        self.adoption.lock().unwrap().clone()?;
        let name = &request.session.name;
        let tree = {
            let sessions = self.sessions.lock().unwrap();
            let found = sessions
                .iter()
                .find(|s| s.identity.is_same(request.session));
            found.and_then(|s| s.worktree.clone()).unwrap()
        };
        let start = self.start_commits.lock().unwrap()[name].clone();
        if let Some(point) = request.start_point {
            check_adopted_start(&self.repo, &tree.path, &start, point, None)
                .await
                .map_err(|error| error.to_string())?;
        }
        Ok(Launched {
            session: request.session.clone(),
            worktree: Some(tree.path),
            branch: Some(tree.branch),
            base_commit: Some(start),
            choice: self.routing.lock().unwrap().adopted.clone(),
        })
    }

    async fn start_coordinator(&self, run: &RunRecord) -> HostResult<SessionIdentity> {
        let name = match run.coordinator_session {
            None => COORDINATOR.to_owned(),
            Some(_) => format!("{COORDINATOR}-{}", run.replaced.len() + 2),
        };
        self.start(&name, "", None, None).await
    }

    async fn exited_at_once(&self, name: &str) -> Option<String> {
        let exits = *self.exits_at_once.lock().unwrap();
        exits.then(|| {
            self.change(name, |s| s.in_tmux = false);
            "exited (1)".to_owned()
        })
    }

    async fn facts(&self, session: &str) -> SessionFacts {
        let found = {
            let sessions = self.sessions.lock().unwrap();
            sessions
                .iter()
                .find(|s| s.identity.name == session)
                .cloned()
        };
        let Some(found) = found else {
            return SessionFacts::unknown();
        };
        let result_at = self.results.lock().unwrap().get(session).copied();
        let worktree = match &found.worktree {
            Some(tree) => {
                let check = StateCheck::load(&self.repo, Some("main")).await.unwrap();
                check.run(tree, &[], None).await.ok()
            }
            None => None,
        };
        self.machine.pass(Stop::After(Point::Facts)).await;
        SessionFacts {
            identity: Some(found.identity),
            status: Some(found.status),
            result: match result_at {
                Some(_) => ResultState::Present,
                None => ResultState::Missing,
            },
            result_at,
            worktree,
        }
    }

    async fn sessions(&self) -> Option<Vec<SeenSession>> {
        Some(self.sessions.lock().unwrap().clone())
    }

    async fn git_facts(&self, queries: &[GitQuery]) -> Vec<GitFacts> {
        read_git_facts(&self.repo, queries).await
    }

    async fn send(&self, session: &str, _text: &str) -> HostResult<()> {
        self.machine.pass(Stop::Before(Point::Prompt)).await;
        self.prompts.lock().unwrap().push(session.to_owned());
        self.change(session, |s| s.status = AgentStatus::Running);
        self.machine.pass(Stop::After(Point::Prompt)).await;
        Ok(())
    }
}

pub struct World {
    _dir: tempfile::TempDir,
    pub store: RunStore,
    pub beads: Bd,
    pub host: Host,
    pub id: String,
    /// The worktree of the worker on `x-1`.
    pub tree: Worktree,
}

impl World {
    /// An active run on the open `beads`, without a coordinator.
    fn with_beads(beads: Vec<Bead>, limits: RunLimits, at: DateTime<Utc>) -> World {
        let dir = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap();
        let repo = base.join("repo");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), "one\n").unwrap();
        git(&repo, &["add", "a.txt"]);
        git(&repo, &["commit", "-q", "-m", "init"]);
        let store = RunStore::new(base.join("runs"));
        let new = NewRun {
            mode: RunMode::Implement,
            source_run: None,
            goal: "Do it.".to_owned(),
            scope: RunScope {
                epic: None,
                beads: beads.iter().map(|bead| bead.id.0.clone()).collect(),
                excluded: Vec::new(),
            },
            limits,
            coordinator: RunAgent::default(),
            worker: RunAgent::default(),
            claimant: CLAIMANT.to_owned(),
            project_root: repo.clone(),
            routing: None,
        };
        let id = store.create(new, at).unwrap().id;
        let machine = Machine::new();
        let fake = Arc::new(FakeBeadsClient::with_beads(beads));
        World {
            _dir: dir,
            store,
            beads: Bd::new(fake, Arc::clone(&machine)),
            id,
            tree: Worktree {
                path: repo.join(WORKTREES).join(WORKER),
                branch: "bead/x-1".to_owned(),
                chosen: false,
            },
            host: Host::new(repo, machine),
        }
    }

    /// A run that started a moment before, with a live coordinator. The
    /// beads `x-1` and `x-2` are free, and `x-3` depends on `x-1`.
    pub async fn fresh(max_workers: u8, max_attempts: u8) -> World {
        let limits = RunLimits {
            max_workers,
            max_attempts,
        };
        let long_ago = Utc::now() - TimeDelta::hours(2);
        let mut beads = vec![bead(BEAD, "One"), bead("x-2", "Two"), bead("x-3", "Three")];
        beads[2].dependencies = Some(vec![dependency("x-3", BEAD, DepKind::Blocks)]);
        for bead in &mut beads {
            bead.updated_at = long_ago;
        }
        let world = World::with_beads(beads, limits, Utc::now());
        let steps = world.operator();
        steps.start_coordinator(&world.id).await.unwrap();
        world
    }

    /// A run after a reboot: its coordinator and its worker on `x-1` are
    /// gone. The worktree of the worker has a commit, an edit and a new
    /// file.
    pub fn new() -> World {
        let limits = RunLimits {
            max_workers: 1,
            max_attempts: 2,
        };
        let long_ago = Utc::now() - TimeDelta::hours(2);
        let beads = vec![claimed(CLAIMANT), bead("x-2", "Two")];
        let world = World::with_beads(beads, limits, long_ago);
        let (repo, tree) = (&world.host.repo, &world.tree);
        let start = git(repo, &["rev-parse", "HEAD"]);
        let path = tree.path.to_str().unwrap();
        git(
            repo,
            &["worktree", "add", "-q", "-b", "bead/x-1", path, "main"],
        );
        std::fs::write(tree.path.join("b.txt"), "commit\n").unwrap();
        git(&tree.path, &["add", "b.txt"]);
        git(&tree.path, &["commit", "-q", "-m", "work"]);
        std::fs::write(tree.path.join("a.txt"), "edit\n").unwrap();
        std::fs::write(tree.path.join("new.txt"), "new\n").unwrap();

        let identity = |name: &str| SessionIdentity {
            name: name.to_owned(),
            started_at: Some(long_ago + TimeDelta::minutes(1)),
            resume_id: None,
        };
        let mut entry = BeadEntry::new(BeadState::Running, long_ago);
        entry.attempts = 1;
        entry.session = Some(WORKER.to_owned());
        entry.sessions = vec![WORKER.to_owned()];
        entry.worktree = Some(tree.path.clone());
        entry.branch = Some(tree.branch.clone());
        entry.history = vec![Attempt {
            session: Some(identity(WORKER)),
            worktree: Some(tree.path.clone()),
            branch: Some(tree.branch.clone()),
            base_commit: Some(start),
            ..Attempt::new(1, AttemptKind::Start, AttemptPhase::Launched, long_ago)
        }];
        world
            .store
            .update(&world.id, long_ago, |run| {
                run.set_coordinator(identity(COORDINATOR));
                run.beads.insert(BEAD.to_owned(), entry);
                Ok(())
            })
            .unwrap();
        for name in [COORDINATOR, WORKER] {
            let of_worker = name == WORKER;
            let bead = if of_worker { BEAD } else { "" };
            world
                .host
                .add(name, bead, of_worker.then(|| world.tree.clone()));
            world
                .host
                .change(name, |session| session.identity = identity(name));
            world.host.exit(name);
        }
        world
    }

    pub fn steps<'a>(&'a self, caller: &'a StepCaller) -> Steps<'a, Host> {
        Steps {
            store: &self.store,
            beads: &self.beads,
            host: &self.host,
            caller,
        }
    }

    pub fn operator(&self) -> Steps<'_, Host> {
        self.steps(&StepCaller::Operator)
    }

    pub fn record(&self) -> RunRecord {
        self.store.load(&self.id).unwrap()
    }

    pub fn entry(&self) -> BeadEntry {
        self.entry_of(BEAD)
    }

    pub fn entry_of(&self, bead: &str) -> BeadEntry {
        self.record().beads[bead].clone()
    }

    pub fn update(&self, change: impl FnOnce(&mut RunRecord)) {
        let changed = self.store.update(&self.id, Utc::now(), |run| {
            change(run);
            Ok(())
        });
        changed.unwrap();
    }

    pub fn update_entry(&self, change: impl FnOnce(&mut BeadEntry)) {
        self.update(|run| change(run.beads.get_mut(BEAD).unwrap()));
    }

    /// The last attempt is a start that stopped in `phase`.
    pub fn interrupt(&self, phase: AttemptPhase) {
        self.update_entry(|entry| {
            entry.session = None;
            entry.sessions.clear();
            entry.history = vec![Attempt::new(1, AttemptKind::Start, phase, Utc::now())];
        });
    }

    pub async fn finding(&self) -> Finding {
        self.finding_of(BEAD).await
    }

    pub async fn finding_of(&self, bead: &str) -> Finding {
        let found = self.operator().reconcile(&self.id).await.unwrap();
        let mut reports = found.beads.into_iter();
        reports.find(|report| report.bead == bead).unwrap().finding
    }

    pub async fn coordinator_finding(&self) -> CoordinatorFinding {
        let found = self.operator().reconcile(&self.id).await.unwrap();
        found.coordinator.finding
    }

    pub async fn restart(&self) -> Result<Started> {
        let seen = self.finding().await;
        self.operator().restart(&self.id, BEAD, &seen).await
    }

    pub async fn adopt(&self) -> Result<Launched> {
        let seen = self.finding().await;
        self.operator().adopt(&self.id, BEAD, &seen).await
    }

    pub async fn settle(&self) -> Result<Settled> {
        let seen = self.finding().await;
        self.operator().settle(&self.id, BEAD, &seen).await
    }

    pub async fn replace(&self) -> Result<RunRecord> {
        let seen = self.coordinator_finding().await;
        self.operator().replace_coordinator(&self.id, &seen).await
    }

    pub async fn bead(&self) -> BeadDetail {
        self.bead_of(BEAD).await
    }

    pub async fn bead_of(&self, bead: &str) -> BeadDetail {
        self.beads.show(&BeadId::new(bead)).await.unwrap()
    }

    /// The worker on `x-1` lives and is idle.
    pub fn idle(&self) {
        self.host.change(WORKER, |session| {
            session.in_tmux = true;
            session.status = AgentStatus::Idle;
        });
    }

    /// Changes the assignee of `x-1` in `bd`. The empty text removes it.
    pub async fn assign(&self, assignee: &str) {
        let edit = BeadEdit {
            assignee: Some(assignee.to_owned()),
            ..BeadEdit::default()
        };
        self.beads.edit(&BeadId::new(BEAD), &edit).await.unwrap();
    }

    /// The state of the worktree: its commits, its changes and the
    /// content of its files.
    pub fn work(&self) -> Vec<String> {
        let tree = &self.tree.path;
        let read = |name: &str| std::fs::read_to_string(tree.join(name)).unwrap();
        vec![
            git(tree, &["log", "--format=%H %D"]),
            git(tree, &["status", "--porcelain"]),
            git(tree, &["worktree", "list"]),
            read("a.txt") + &read("b.txt") + &read("new.txt"),
        ]
    }

    /// Runs `step` until the host started a session, as a crash.
    pub async fn crash<T: std::fmt::Debug>(&self, step: impl Future<Output = T>) {
        self.crash_at(Stop::After(Point::Session), step).await;
    }

    pub async fn crash_at<T: std::fmt::Debug>(&self, stop: Stop, step: impl Future<Output = T>) {
        self.host.machine.crash(stop, step).await;
    }
}

/// The bead `x-1` in progress for `assignee`, without a later change.
pub fn claimed(assignee: &str) -> Bead {
    let mut bead = bead(BEAD, "One");
    bead.status = BeadStatus::InProgress;
    bead.assignee = Some(assignee.to_owned());
    bead.updated_at = Utc::now() - TimeDelta::hours(1);
    bead
}

pub fn session(identity: &SessionIdentity) -> StepCaller {
    StepCaller::Session(identity.clone())
}

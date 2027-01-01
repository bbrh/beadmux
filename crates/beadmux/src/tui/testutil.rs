//! Test data: a small bead graph, hand-made sessions and a fixed clock.

use beadmux_core::root_pull::{RootPullOffer, RootPullState};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use beadmux_beads::fake::{FakeBeadsClient, bead, dependency};
use beadmux_beads::{Bead, BeadId, BeadStatus, BeadsClient, DepKind, TreeSort};
use beadmux_core::config::{
    AgentSection, CheckConfig, DelegateConfig, PanelView, PrScope, UiConfig,
};
use beadmux_core::course::status::Fleet;
use beadmux_core::delegate::deliver::ProposalStore;
use beadmux_core::delegate::{RunMode, RunRecord, RunStatus, RunStore};
use beadmux_core::pr_list::{Checks, OpenPullRequest, ReviewDecision};
use beadmux_core::promote::PromoteConfig;
use beadmux_core::queue::{QueueRecord, QueueStore};
use beadmux_core::routing::{Profile, RoutingConfig};
use beadmux_core::runtime::SessionView;
use beadmux_core::terminal::{TerminalDir, TerminalView};
use beadmux_core::{
    AgentRegistry, AgentSession, AgentStatus, Config, ModelEntry, Paths, UiState, Worktree,
    session_name_for_bead,
};
use chrono::{DateTime, Offset, TimeZone, Utc};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::app::{AgentChoice, App, AppInit, Cmd, LoadedDetail, Msg, ProjectInfo, update};
use super::course::Machine;
use super::editor::Editor;
use super::queue;
use super::runs::{self, Found};
use crate::context::{ToolReport, ToolState};

pub fn clock() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 4, 10, 4, 0)
        .single()
        .unwrap_or_default()
}

fn child(id: &str, title: &str, parent: &str) -> Bead {
    let mut b = bead(id, title);
    b.parent = Some(BeadId::from(parent));
    b
}

/// The time `minutes` before [`clock`].
/// The request of an agent for a pull of the project root.
pub fn root_pull(state: Result<RootPullState, String>) -> RootPullOffer {
    RootPullOffer {
        request: serde_json::from_value(serde_json::json!({
            "id": "00000000-0000-0000-0000-000000000007",
            "session": "bdm-root-demo",
            "until": clock(),
        }))
        .expect("a request"),
        state,
    }
}

/// A state of the project root that git can pull.
pub fn pull_state() -> Result<RootPullState, String> {
    Ok(RootPullState {
        branch: "main".to_owned(),
        head: "1234567890abcdef".to_owned(),
        upstream: "origin/main".to_owned(),
    })
}

fn ago(minutes: i64) -> DateTime<Utc> {
    clock() - chrono::TimeDelta::minutes(minutes)
}

/// The graph of the mockup in docs/guide.md, with two more beads. The `updated_at`
/// times give each age unit in the tree.
pub fn beads() -> Vec<Bead> {
    let mut epic = bead("bdtest-hkd", "Epic: auth");
    epic.priority = 1;
    epic.issue_type = "epic".to_owned();
    let mut store = child("bdtest-hkd.2", "Session store", "bdtest-hkd");
    store.status = BeadStatus::InProgress;
    store.assignee = Some("alice".to_owned());
    store.labels = vec!["backend".to_owned()];
    store.description = Some(
        "Store the sessions in **redis**.\n\n- one key per session\n- a TTL of `24h`".to_owned(),
    );
    store.acceptance_criteria = Some("1. Tests pass\n2. No data loss".to_owned());
    let login = child("bdtest-hkd.1", "Login form", "bdtest-hkd");
    let mut logout = child("bdtest-hkd.3", "Logout button", "bdtest-hkd");
    logout.priority = 3;
    logout.dependencies = Some(vec![dependency(
        "bdtest-hkd.3",
        "bdtest-hkd.1",
        DepKind::Blocks,
    )]);
    let mut billing = bead("bdtest-k2m", "Epic: billing");
    billing.issue_type = "epic".to_owned();
    let invoice = child(
        "bdtest-k2m.1",
        "Invoice export with a long title that does not fit",
        "bdtest-k2m",
    );
    let mut typo = bead("bdtest-a91", "Fix typo in footer");
    typo.priority = 4;
    typo.status = BeadStatus::Closed;
    let mut dark = bead("bdtest-q7d", "Dark mode");
    dark.priority = 3;
    dark.status = BeadStatus::Deferred;
    let mut beads = vec![epic, store, login, logout, billing, invoice, typo, dark];
    // The agent on bdtest-hkd.2 started 4 minutes ago: the bead record is newer.
    // The agent on bdtest-hkd.1 is newer than its bead record.
    for (bead, minutes) in
        beads
            .iter_mut()
            .zip([2 * 1440, 0, 180, 300, 12 * 1440, 45, 1440, 30 * 1440])
    {
        bead.updated_at = ago(minutes);
    }
    beads
}

/// The snapshot of [`beads`] with the beads `closed` closed.
pub fn beads_closed(closed: &[&str]) -> Vec<Bead> {
    let mut list = beads();
    for bead in &mut list {
        if closed.contains(&bead.id.as_str()) {
            bead.status = BeadStatus::Closed;
        }
    }
    list
}

/// The three groups of the tree: `x-a` and `x-b` in progress, `x-c` to
/// `x-f` open, and `x-g` closed.
pub fn grouped_beads() -> Vec<Bead> {
    let mut beads: Vec<Bead> = ["x-a", "x-b", "x-c", "x-d", "x-e", "x-f", "x-g"]
        .into_iter()
        .map(|id| bead(id, id))
        .collect();
    beads[0].status = BeadStatus::InProgress;
    beads[1].status = BeadStatus::InProgress;
    beads[6].status = BeadStatus::Closed;
    beads
}

/// The beads of [`grouped_beads`] with different priorities, creation
/// times and change times, so that each sort mode gives a different order.
pub fn sort_beads() -> Vec<Bead> {
    let mut beads = grouped_beads();
    // The priority, then the minutes since the creation and the last change.
    let values = [
        (2, 70, 10),
        (1, 60, 20),
        (3, 50, 5),
        (0, 40, 30),
        (2, 30, 25),
        (1, 20, 15),
        (2, 10, 1),
    ];
    for (bead, (priority, created, updated)) in beads.iter_mut().zip(values) {
        bead.priority = priority;
        bead.created_at = ago(created);
        bead.updated_at = ago(updated);
    }
    beads
}

/// A TUI state with a tree panel width and the default sort mode.
pub fn ui_state(tree_width: u16, tree_width_setting: u16) -> UiState {
    UiState {
        tree_width,
        tree_width_setting,
        sort: TreeSort::Default,
        sort_setting: TreeSort::Default,
    }
}

pub fn session(bead_id: &str, status: AgentStatus) -> SessionView {
    let created_at = Utc
        .with_ymd_and_hms(2026, 12, 4, 10, 0, 0)
        .single()
        .unwrap_or_default();
    SessionView {
        session: AgentSession {
            name: session_name_for_bead(bead_id),
            bead_id: bead_id.to_owned(),
            agent: "claude".to_owned(),
            workdir: PathBuf::from("/work/demo"),
            agent_session_id: None,
            created_at,
            resumed_at: None,
            start_prompt: false,
            ended_at: None,
            exit_code: None,
            review: None,
            branch_review: None,
            validation: None,
            reading: None,
            worktree: None,
            wrapper: Some(Vec::new()),
            sandbox: Some(!bead_id.is_empty()),
            model: None,
            effort: None,
            custom_name: None,
            owner: None,
            promotion: None,
            paths: None,
            start_commit: None,
            root_start: None,
            root_lock: None,
            run: None,
        },
        status,
        attached: false,
        last_activity: created_at,
        worktree_state: None,
        root_changes: None,
        pane_title: None,
    }
}

/// Session number `n` (2 or more) of a bead: `n` minutes newer than
/// [`session`], in the worktree `bead/<id>-<n>`.
pub fn extra_session(bead_id: &str, status: AgentStatus, n: u32) -> SessionView {
    let mut view = session(bead_id, status);
    view.session.name = format!("{}-{n}", view.session.name);
    view.session.created_at += chrono::TimeDelta::minutes(i64::from(n));
    view.last_activity = view.session.created_at;
    view.session.worktree = Some(Worktree {
        path: PathBuf::from(format!("/work/demo/.bdm/worktrees/{}", view.session.name)),
        branch: format!("bead/{bead_id}-{n}"),
        chosen: false,
    });
    view
}

/// A running agent on `bdtest-hkd.2` and a waiting one on `bdtest-hkd.1`.
pub fn sessions() -> Arc<Vec<SessionView>> {
    Arc::new(vec![
        session("bdtest-hkd.2", AgentStatus::Running),
        session("bdtest-hkd.1", AgentStatus::Waiting),
    ])
}

pub fn init(width: u16, height: u16) -> AppInit {
    AppInit {
        workspace: "demo".to_owned(),
        project: ProjectInfo {
            root: PathBuf::from("/home/test/demo"),
            workspace: PathBuf::from("/home/test/demo/.beads"),
            backend: "bd CLI (bd)".to_owned(),
            home: Some(PathBuf::from("/home/test")),
            agent: AgentSection::default(),
            delegate: DelegateConfig::default(),
            promote: PromoteConfig::default(),
            routing: RoutingConfig::default(),
        },
        tools: ToolReport {
            bd: ToolState::Ok("1.0.5".to_owned()),
            tmux: ToolState::Ok("3.5a".to_owned()),
            claude: ToolState::Ok("2.0.0".to_owned()),
        },
        tmux: Ok(()),
        ui: UiConfig {
            default_view: PanelView::Agent,
            capture_interval_ms: 100,
            bell_on_waiting: true,
            // The pull request tests turn the section on.
            pull_requests: PrScope::Off,
            ..UiConfig::default()
        },
        ui_state: None,
        show_closed: false,
        sort: TreeSort::Default,
        warnings: Vec::new(),
        clock: clock(),
        local_offset: Utc.fix(),
        screen: (width, height),
        agents: AgentChoice::all(
            &AgentRegistry::builtin().expect("built-in agents"),
            &Config::default(),
        ),
        default_agent: "claude".to_owned(),
        window: None,
        // The Deployments tests give a link.
        deployments: None,
    }
}

/// The built-in agents and one configured check, for the courses.
pub fn machine() -> Machine {
    let mut config = Config::default();
    config.delegate.checks = vec![CheckConfig {
        name: "unit".to_owned(),
        command: vec!["cargo".to_owned(), "test".to_owned()],
        required: true,
        timeout_secs: 60,
        project: None,
    }];
    Machine {
        agents: AgentRegistry::builtin().expect("built-in agents"),
        config,
        project_root: PathBuf::from("/home/test/demo"),
    }
}

/// The section `[routing]` with these profiles: name, agent, model, effort.
pub fn routing(profiles: &[(&str, &str, &str, &str)]) -> RoutingConfig {
    let profiles = profiles.iter().map(|(name, agent, model, effort)| {
        let profile = Profile {
            agent: (*agent).to_owned(),
            model: (*model).to_owned(),
            effort: (*effort).to_owned(),
        };
        ((*name).to_owned(), profile)
    });
    RoutingConfig {
        profiles: profiles.collect(),
        ..RoutingConfig::default()
    }
}

/// The directories of the terminal menu: the project root, the worktree
/// of `extra_session("bdtest-hkd.2", _, 2)` and a worktree outside the
/// project.
pub fn terminal_dirs() -> Vec<TerminalDir> {
    let dir = |path: &str, branch: Option<&str>, root: bool| TerminalDir {
        path: PathBuf::from(path),
        branch: branch.map(str::to_owned),
        root,
    };
    vec![
        dir("/work/demo", Some("main"), true),
        dir(
            "/work/demo/.bdm/worktrees/bdm-bdtest-hkd_2-2",
            Some("bead/bdtest-hkd.2-2"),
            false,
        ),
        dir("/work/other", None, false),
    ]
}

/// An app with the snapshot and the sessions loaded.
pub fn loaded(width: u16, height: u16) -> App {
    let mut app = App::new(init(width, height));
    app.set_machine(machine());
    update(&mut app, Msg::BeadsLoaded(Ok(beads())));
    update(&mut app, Msg::Sessions(sessions()));
    app
}

/// The executor read the runs: the record `run` of a delegated run and the
/// sessions of the app. A plan run has its proposal.
pub fn with_team_run(app: &mut App, run: &RunRecord) {
    with_runs(app, |paths, workspace| {
        let store = RunStore::for_workspace(paths, workspace);
        if run.mode == RunMode::Plan {
            write(&store.proposal_file(&run.id).unwrap(), "");
        }
        let text = serde_json::to_string(run).unwrap();
        write(&store.record_file(&run.id).unwrap(), &text);
    });
}

/// As [`with_team_run`], for a deliver run with its proposal.
pub fn with_deliver_run(app: &mut App, status: &RunStatus) {
    let Some(Ok(deliver)) = &status.deliver else {
        panic!("{status:?}");
    };
    with_runs(app, |paths, workspace| {
        let store = RunStore::for_workspace(paths, workspace);
        let id = &status.run.id;
        let proposal = ProposalStore::new(&store).record_file(id).unwrap();
        let text = serde_json::to_string(&deliver.facts.proposal).unwrap();
        write(&proposal, &text);
        let text = serde_json::to_string(&status.run).unwrap();
        write(&store.record_file(id).unwrap(), &text);
    });
}

/// The executor read the queue `record`, and the runs with it.
pub fn with_queue(app: &mut App, record: QueueRecord) {
    with_runs(app, |paths, workspace| {
        let file = QueueStore::for_workspace(paths, workspace).record_file();
        write(&file, &serde_json::to_string(&record).unwrap());
    });
    update(app, Msg::Queue(Box::new(queue::Event::Record(Ok(record)))));
}

fn write(file: &Path, text: &str) {
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, text).unwrap();
}

/// `write` makes the records of a workspace, and the app gets their runs.
fn with_runs(app: &mut App, write: impl FnOnce(&Paths, &Path)) {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::new(dir.path().join("config"), dir.path().join("data"));
    let workspace = dir.path().join("demo/.beads");
    write(&paths, &workspace);
    let beads = app.tree.as_ref().unwrap().beads().cloned().collect();
    let sessions = Ok(app.sessions.to_vec());
    let work = beadmux_core::runs::Work::read(&paths, &workspace, sessions, Ok(beads));
    let found = Found::new(work.runs(), Fleet::default());
    update(app, Msg::Runs(Box::new(runs::Event::Found(found))));
}

pub fn key(code: KeyCode) -> Msg {
    Msg::Key(KeyEvent::new(code, KeyModifiers::NONE))
}

pub fn ctrl(c: char) -> Msg {
    Msg::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL))
}

pub fn press(app: &mut App, c: char) -> Vec<Cmd> {
    update(app, key(KeyCode::Char(c)))
}

/// `t`, then `Enter`: starts an agent with the default values of the start
/// window. Returns the commands of `Enter`.
pub fn press_start(app: &mut App) -> Vec<Cmd> {
    press(app, 't');
    update(app, key(KeyCode::Enter))
}

/// A model of the list of an agent CLI.
pub fn model(value: &str, name: &str, efforts: Option<&[&str]>) -> ModelEntry {
    ModelEntry {
        value: value.to_owned(),
        name: name.to_owned(),
        description: None,
        efforts: efforts.map(|levels| levels.iter().map(|l| (*l).to_owned()).collect()),
    }
}

/// The list of the agent `agent` arrives.
pub fn models_loaded(app: &mut App, agent: &str, models: Vec<ModelEntry>) -> Vec<Cmd> {
    update(
        app,
        Msg::ModelsLoaded {
            agent: agent.to_owned(),
            result: Ok(models),
        },
    )
}

/// Types each character of `text`.
pub fn type_text(app: &mut App, text: &str) -> Vec<Cmd> {
    text.chars().flat_map(|c| press(app, c)).collect()
}

/// Selects a bead by id with `j` presses from the top.
pub fn select(app: &mut App, id: &str) {
    press(app, 'g');
    for _ in 0..50 {
        if app.selected_id().map(BeadId::as_str) == Some(id) {
            return;
        }
        press(app, 'j');
    }
    panic!("bead {id} is not visible");
}

/// Loads the detail of a bead from the fake client, like the DetailLoader.
pub async fn detail(client: &FakeBeadsClient, id: &str) -> Msg {
    let id = BeadId::from(id);
    let result = match client.show(&id).await {
        Ok(detail) => Ok(Box::new(LoadedDetail {
            detail,
            comments: client.comments(&id).await.map_err(|e| e.to_string()),
        })),
        Err(e) => Err(e),
    };
    Msg::DetailLoaded(id, result)
}

/// Writes an executable fake editor script with `body` in `dir` and
/// returns its path.
pub fn fake_editor(dir: &Path, name: &str, body: &str) -> String {
    let path = dir.join(name);
    beadmux_testutil::write_executable(&path, &format!("#!/bin/sh\n{body}\n"));
    path.to_str().unwrap().to_owned()
}

/// An editor with the files in `<dir>/edit`, and only `VISUAL` set, to
/// `visual`. An edit that does not change the file returns at once, also
/// in a busy test run.
pub fn visual(dir: &Path, visual: String) -> Editor {
    Editor::with_env(dir.join("edit"), None, move |name| {
        (name == "VISUAL").then(|| visual.clone())
    })
    .with_at_once(std::time::Duration::from_secs(60))
}

/// A terminal of the bead `bead` (`None`: the project section) in `dir`,
/// `n` minutes newer than [`session`], that runs `command`.
pub fn terminal(name: &str, bead: Option<&str>, dir: &str, command: &str, n: i64) -> TerminalView {
    TerminalView {
        name: name.to_owned(),
        dir: PathBuf::from(dir),
        bead_id: bead.map(str::to_owned),
        created_at: clock() - chrono::TimeDelta::minutes(4) + chrono::TimeDelta::minutes(n),
        command: Some(command.to_owned()),
        title: None,
        custom_name: None,
        attached: false,
    }
}

/// Two terminals of `bdtest-hkd.2` in its worktree, one of the project
/// root, and one of a bead that the tree does not have.
pub fn terminals() -> Arc<Vec<TerminalView>> {
    let tree = "/work/demo/.bdm/worktrees/bdm-bdtest-hkd_2";
    Arc::new(vec![
        terminal(
            "bdmsh-bdm-bdtest-hkd_2-1a2b3c4d",
            Some("bdtest-hkd.2"),
            tree,
            "node",
            0,
        ),
        terminal(
            "bdmsh-bdm-bdtest-hkd_2-1a2b3c4d-2",
            Some("bdtest-hkd.2"),
            tree,
            "zsh",
            1,
        ),
        terminal("bdmsh-demo-5e6f7a8b", None, "/home/test/demo", "zsh", 2),
        terminal(
            "bdmsh-gone-9c0d1e2f",
            Some("bdtest-zzz"),
            "/work/gone",
            "vim",
            3,
        ),
    ])
}

/// An open pull request of the head branch `head`, changed `minutes` before
/// [`clock`].
pub fn open_pr(number: u64, title: &str, head: &str, minutes: i64) -> OpenPullRequest {
    OpenPullRequest {
        number,
        title: title.to_owned(),
        url: format!("https://example.test/demo/pull/{number}"),
        head: head.to_owned(),
        head_oid: format!("{number:040x}"),
        base: "main".to_owned(),
        author: "alice".to_owned(),
        draft: false,
        cross_repository: false,
        review: Some(ReviewDecision::ReviewRequired),
        checks: Some(Checks::Passing),
        updated_at: ago(minutes),
        created_at: ago(minutes),
    }
}

/// Four open pull requests, the newest change first: one of
/// `bdtest-hkd.2`, one of the closed bead `bdtest-a91`, one of a branch
/// without a bead, and a draft of `bdtest-hkd.2` with failing checks.
pub fn open_prs() -> Vec<OpenPullRequest> {
    let mut draft = open_pr(12, "Try a second store", "bead/bdtest-hkd.2-2", 90);
    draft.draft = true;
    draft.checks = Some(Checks::Failing);
    let mut typo = open_pr(8, "Fix typo in footer", "bead/bdtest-a91", 30);
    typo.review = Some(ReviewDecision::Approved);
    vec![
        open_pr(7, "Session store", "bead/bdtest-hkd.2", 5),
        typo,
        open_pr(9, "Bump tokio", "deps/tokio", 60),
        draft,
    ]
}

/// The app of [`loaded`] with the pull request section of the user and the
/// pull requests of [`open_prs`].
pub fn with_prs(width: u16, height: u16) -> App {
    let mut init = init(width, height);
    init.ui.pull_requests = PrScope::Mine;
    let mut app = App::new(init);
    update(&mut app, Msg::BeadsLoaded(Ok(beads())));
    update(&mut app, Msg::Sessions(sessions()));
    update(
        &mut app,
        Msg::PullRequests {
            scope: PrScope::Mine,
            result: Ok(open_prs()),
        },
    );
    app
}

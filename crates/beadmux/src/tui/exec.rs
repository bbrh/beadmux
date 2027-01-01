//! The executor: it runs the commands of `update` and owns the background
//! tasks (ARCHITECTURE 4). Each task sends messages through one channel.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ansi_to_tui::IntoText;
use beadmux_beads::{
    BdCli, BeadChanges, BeadId, BeadsClient, Journal, JournalEvent, JournalRecord, JournalStop,
    NewBead, ReloadReason, WatchConfig, WorkspaceWatcher, bd_actor,
};
use beadmux_core::decisions::Decisions;
use beadmux_core::delegate::StepCaller;
use beadmux_core::deployments::Environment;
use beadmux_core::diff::{self, DiffSource, FileDiff, FilterError};
use beadmux_core::merged::Merged;
use beadmux_core::pr_list;
use beadmux_core::promote::StartValues;
use beadmux_core::promoter::{RUN_TIMEOUT, outlook};
use beadmux_core::pull_request::SystemRunner;
use beadmux_core::queue::{QueueRecord, QueueStore};
use beadmux_core::root_pull::RootPullFiles;
use beadmux_core::runtime::{
    CaptureRequest, CursorStyle, PaneCursor, PaneMirror, Runtime, SessionView, StartOptions,
};
use beadmux_core::slots::StartSlot;
use beadmux_core::start::{AgentRequest, Request};
use beadmux_core::terminal::{self, TerminalDir, TerminalView};
use beadmux_core::usage::Feature;
use beadmux_core::vercel::{self, ListEnvironment};
use beadmux_core::worktree;
use beadmux_core::{
    Config, CoreError, JournalMarkFile, Paths, ProjectGit, RootState, UiStateFile, project_git,
};
use futures::{StreamExt, TryStreamExt};
use ratatui::text::Text;
use tokio::sync::{Notify, mpsc, watch};
use tokio::task::JoinHandle;

use super::app::{
    BeadAction, Cmd, DiffTarget, LoadedDetail, Msg, PROJECT_ID, PrListError, RenameTarget,
    RenderedFiles, StreamTarget,
};
use super::decisions::run_action;
use super::deployments::DeploymentsError;
use super::input::{AgentInput, Batch, batches};
use super::queue;
use super::screen;
use crate::capacity;
use crate::cli::agent::PaneSize;
use crate::cli::{find_caller, session_caller};
use crate::context::{AgentCli, check_agent_start, project_root_of, workspace_bd};
use crate::delegate::DelegateEnv;
use crate::promoter;
use crate::pull_request::{self, Target};
use crate::queue_ops::QueueOps;
use crate::queue_starter::{self, Starter as QueueStarter};
use crate::start::{Started, Starter};

/// The wait after the last selection change before the details load.
const DETAIL_DEBOUNCE: Duration = Duration::from_millis(150);
/// The wait after a journal record for more records of the same change.
const JOURNAL_BATCH: Duration = Duration::from_millis(100);
/// The time for the journal record of a file change to come. A file change
/// without a record in this time comes from outside the journal, for
/// example from a Dolt pull, and causes a full reload.
const JOURNAL_GRACE: Duration = Duration::from_secs(2);
/// A journal batch with more beads than this causes a full reload.
const MAX_BEAD_RELOAD: usize = 50;

/// The time after a failure of the pane mirror of a session before the pane
/// stream tries tmux control mode again for that session.
const MIRROR_RETRY: Duration = Duration::from_secs(10);

/// The wait after the last selection change before a diff loads.
const DIFF_DEBOUNCE: Duration = Duration::from_millis(250);
/// The number of filter runs of one diff at the same time.
const FILTER_RUNS: usize = 8;
/// A file patch with more bytes than this does not go through the filter.
const FILTER_LIMIT: usize = 512 * 1024;

/// The time limit of all steps of a pull request. Each git and `gh` call
/// also has its own limit.
const PULL_REQUEST_TIMEOUT: Duration = Duration::from_secs(600);

/// The time between two checks for a request of an agent for a pull of the
/// project root.
const ROOT_PULL_INTERVAL: Duration = Duration::from_secs(1);

/// The time between two reads of the queue record.
const QUEUE_INTERVAL: Duration = Duration::from_secs(1);

mod course;
mod delegate;
mod runs;
mod start;

pub type MsgSender = mpsc::UnboundedSender<Msg>;

/// The files of one workspace that the executor reads and writes, and the
/// directory of `bdm` for the private directories of the Vercel CLI.
pub struct StateFiles {
    pub ui_state: UiStateFile,
    pub journal_mark: JournalMarkFile,
    /// The directories of `bdm`, for the delegated runs of the workspace.
    pub paths: Paths,
    /// `<data>/vercel` ([`Paths::vercel_dir`]).
    pub vercel_dir: PathBuf,
}

impl StateFiles {
    pub fn for_workspace(paths: &Paths, workspace: &Path) -> Self {
        Self {
            ui_state: UiStateFile::for_workspace(paths, workspace),
            journal_mark: JournalMarkFile::for_workspace(paths, workspace),
            paths: paths.clone(),
            vercel_dir: paths.vercel_dir(),
        }
    }
}

/// Runs commands and owns the background tasks. Dropping it stops them.
pub struct Executor {
    beads: Arc<dyn BeadsClient>,
    runtime: Option<Runtime>,
    ui_state: UiStateFile,
    /// The directory of `bdm` for the private directories of the Vercel
    /// CLI.
    vercel_dir: PathBuf,
    tx: MsgSender,
    reload: mpsc::Sender<()>,
    detail: mpsc::UnboundedSender<BeadId>,
    diff: mpsc::UnboundedSender<DiffRequest>,
    /// The setting `ui.diff_filter`.
    diff_filter: Arc<Vec<String>>,
    summary: mpsc::Sender<()>,
    stream: watch::Sender<Option<StreamTarget>>,
    /// Asks the pane stream for a capture now, for example after input.
    capture_now: Arc<Notify>,
    /// One input queue per session, for the live focus.
    inputs: HashMap<String, InputQueue>,
    /// The CLI of each agent definition, for the check before a start.
    agent_clis: Vec<AgentCli>,
    /// The id of the default agent (`agent.default`).
    default_agent: String,
    /// The directory that contains the workspace, for the terminal menu
    /// and the pull requests.
    project_root: PathBuf,
    /// The setting `agent.base_branch`, for the base branch menu.
    base_branch: Option<String>,
    /// The `bd` CLI for the bead comment of a pull request.
    bd: BdCli,
    /// The reads of the conversation history. `None`: the history is off.
    history: Option<super::history::jobs::Jobs>,
    /// The parts of the application for the Delegate window.
    delegate: DelegateEnv,
    /// The data for a read of the runs (9.18).
    run_source: runs::Source,
    tasks: Vec<JoinHandle<()>>,
}

/// The input queue of one session: one task sends the inputs in order.
struct InputQueue {
    tx: mpsc::UnboundedSender<AgentInput>,
    task: JoinHandle<()>,
}

impl Executor {
    /// Starts the BeadsSync, DetailLoader, SummaryLoader, Sessions and
    /// PaneStream tasks.
    pub fn start(
        beads: Arc<dyn BeadsClient>,
        workspace: PathBuf,
        runtime: Option<Runtime>,
        config: &Config,
        files: StateFiles,
        tx: MsgSender,
    ) -> Self {
        let StateFiles {
            ui_state,
            journal_mark,
            paths,
            vercel_dir,
        } = files;
        let (reload, reload_rx) = mpsc::channel(1);
        let (detail, detail_rx) = mpsc::unbounded_channel();
        let (diff, diff_rx) = mpsc::unbounded_channel();
        let (summary, summary_rx) = mpsc::channel(1);
        let project_root = project_root_of(&workspace);
        let bd = workspace_bd(config, &workspace);
        let delegate = DelegateEnv {
            config: Arc::new(config.clone()),
            paths,
            workspace: workspace.clone(),
            project_root: project_root.clone(),
            beads: Arc::clone(&beads),
            runtime: runtime.clone(),
            caller: session_caller(),
        };
        let source = SummarySource {
            runtime: runtime.clone(),
            project_root: project_root.clone(),
            worktree_dir: config.agent.worktree_dir.clone(),
            base_branch: config.agent.base_branch.clone(),
        };
        let (stream, stream_rx) = watch::channel(None);
        let sync_config = SyncConfig {
            watch: config.beads.watch_config(&workspace),
            journal: config.beads.journal,
            mark: journal_mark,
        };
        let (synced, synced_rx) = mpsc::unbounded_channel();
        let (shared_beads, shared_rx) = watch::channel(None);
        let mut tasks = vec![
            tokio::spawn(beads_sync(
                Arc::clone(&beads),
                workspace,
                sync_config,
                reload_rx,
                synced,
            )),
            tokio::spawn(runs::share_beads(synced_rx, shared_beads, tx.clone())),
            tokio::spawn(detail_loader(Arc::clone(&beads), detail_rx, tx.clone())),
            tokio::spawn(summary_loader(source, summary_rx, tx.clone())),
            tokio::spawn(diff_loader(project_root.clone(), diff_rx, tx.clone())),
        ];
        let capture_now = Arc::new(Notify::new());
        if let Some(runtime) = &runtime {
            tasks.push(tokio::spawn(forward_sessions(
                runtime.sessions(),
                tx.clone(),
            )));
            tasks.push(tokio::spawn(forward_terminals(
                runtime.terminals(),
                tx.clone(),
            )));
            tasks.push(tokio::spawn(forward_root_state(
                runtime.root_state(),
                tx.clone(),
            )));
            tasks.push(tokio::spawn(root_pull_requests(
                runtime.root_pull(),
                tx.clone(),
            )));
            let stream = StreamConfig {
                normal: Duration::from_millis(config.ui.capture_interval_ms.max(20)),
                focused: Duration::from_millis(config.ui.focus_capture_interval_ms.max(10)),
                control: config.tmux.control_mode,
            };
            tasks.push(tokio::spawn(pane_stream(
                runtime.clone(),
                stream,
                stream_rx,
                Arc::clone(&capture_now),
                tx.clone(),
            )));
        }
        tasks.push(tokio::spawn(queue_records(
            queue_store(&delegate),
            tx.clone(),
        )));
        let run_source = runs::Source {
            paths: delegate.paths.clone(),
            workspace: delegate.workspace.clone(),
            runtime: runtime.clone(),
            beads: shared_rx,
        };
        tasks.push(tokio::spawn(runs::records(run_source.clone(), tx.clone())));
        let size = PaneSize::of_terminal();
        if let Some(starter) = QueueStarter::new(delegate.clone(), (size.cols, size.rows)) {
            tasks.push(tokio::spawn(start_queue(starter, tx.clone())));
        }
        let agent_clis = runtime
            .as_ref()
            .map(|rt| AgentCli::all(config, rt.agents()))
            .unwrap_or_default();
        Self {
            beads,
            runtime,
            ui_state,
            vercel_dir,
            tx,
            reload,
            detail,
            diff,
            diff_filter: Arc::new(config.ui.diff_filter.clone()),
            summary,
            stream,
            capture_now,
            inputs: HashMap::new(),
            agent_clis,
            default_agent: config.agent.default.clone(),
            project_root,
            base_branch: config.agent.base_branch.clone(),
            bd,
            history: None,
            delegate,
            run_source,
            tasks,
        }
    }

    /// Gives the executor the reads of the conversation history (8.23).
    #[must_use]
    pub fn with_history(mut self, history: super::history::jobs::Jobs) -> Self {
        self.history = Some(history);
        self
    }

    /// Runs one command in the background. The main loop handles `Quit`,
    /// `Bell`, `Notify`, `Copy`, `Attach` and `OpenEditor`, because they need
    /// the terminal.
    pub fn run(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::Quit
            | Cmd::Bell
            | Cmd::Notify { .. }
            | Cmd::Copy { .. }
            | Cmd::Attach(_)
            | Cmd::OpenEditor { .. } => {}
            Cmd::ReloadBeads => {
                // A full channel already holds a reload request.
                let _ = self.reload.try_send(());
            }
            Cmd::LoadDetail(id) => {
                let _ = self.detail.send(id);
            }
            Cmd::Delegate(request, cmd) => self.run_delegate(request, cmd),
            Cmd::RecordVisit(seen) => self.record_visit(seen),
            Cmd::LoadSummary => {
                // A full channel already holds a request.
                let _ = self.summary.try_send(());
            }
            Cmd::StreamPane(target) => {
                self.stream.send_replace(target);
            }
            Cmd::SendInput { name, input } => self.send_input(name, input),
            Cmd::DropInputQueue(name) => {
                // The task ends when it has sent the waiting inputs.
                self.inputs.remove(&name);
            }
            Cmd::StartAgent {
                bead,
                title,
                options,
            } => {
                if self.runtime.is_none() {
                    let _ = self.tx.send(Msg::AgentFailed {
                        bead,
                        error: "tmux is not available.".to_owned(),
                    });
                    return;
                }
                let env = self.delegate.clone();
                self.spawn_agent_job(move |rt, tx| async move {
                    let mut options = options;
                    let values = StartValues {
                        promotion: options.promotion.take(),
                        paths: options.paths.take(),
                    };
                    let starter = operator_starter(&rt, &env);
                    let started = start_on_bead(&starter, &bead, title, options, values);
                    let msg = match started.await {
                        Ok(msg) => msg,
                        Err(error) => Msg::AgentFailed { bead, error },
                    };
                    let _ = tx.send(msg);
                });
            }
            Cmd::StartAgents {
                beads: starts,
                options,
                values,
            } => {
                if self.runtime.is_none() {
                    let _ = self.tx.send(all_failed(starts, "tmux is not available."));
                    return;
                }
                let env = self.delegate.clone();
                self.spawn_agent_job(move |rt, tx| async move {
                    // Each bead gets its own run. They share the check of the
                    // agent CLI, which comes before the first claim.
                    let starter = operator_starter(&rt, &env);
                    let start = |bead: BeadId, title: String| {
                        let (starter, options) = (&starter, options.clone());
                        let values = values.get(&bead).cloned();
                        async move {
                            let started = match values.unwrap_or(Ok(StartValues::default())) {
                                Ok(values) => {
                                    start_on_bead(starter, &bead, title, options, values).await
                                }
                                Err(error) => Err(error),
                            };
                            (bead, started)
                        }
                    };
                    start_each(starts, &tx, start).await;
                });
            }
            Cmd::StartReview {
                key,
                bead,
                review,
                options,
            } => {
                if self.runtime.is_none() {
                    let _ = self.tx.send(Msg::AgentFailed {
                        bead: key,
                        error: "tmux is not available.".to_owned(),
                    });
                    return;
                }
                let cli = self.agent_cli(options.agent.as_deref());
                self.spawn_agent_job(move |rt, tx| async move {
                    // `bdm review` runs the same checks.
                    if let Err(error) = check_agent_start(&rt, cli, &options).await {
                        let _ = tx.send(Msg::AgentFailed { bead: key, error });
                        return;
                    }
                    let bead_id = bead.as_ref().map_or("", BeadId::as_str);
                    let slot = rt.take_slot().await;
                    let over = slot.warning();
                    let options = StartOptions {
                        slot: Some(slot),
                        ..options
                    };
                    let msg = match rt.start_review(bead_id, &review, options).await {
                        Ok(started) => Msg::AgentStarted {
                            view: Box::new(started.view),
                            warnings: started
                                .warnings
                                .iter()
                                .map(ToString::to_string)
                                .chain(over)
                                .collect(),
                        },
                        Err(e) => Msg::AgentFailed {
                            bead: key,
                            error: e.to_string(),
                        },
                    };
                    let _ = tx.send(msg);
                });
            }
            Cmd::StartProject {
                size,
                allow_more,
                agent,
                model,
                effort,
                unlock,
            } => {
                if self.runtime.is_none() {
                    let _ = self.tx.send(Msg::AgentFailed {
                        bead: PROJECT_ID.clone(),
                        error: "tmux is not available.".to_owned(),
                    });
                    return;
                }
                let cli = self.agent_cli(agent.as_deref());
                let options = StartOptions {
                    size,
                    worktree: None,
                    allow_more,
                    agent,
                    no_wrapper: false,
                    branch: None,
                    no_prompt: false,
                    project_prompt: None,
                    model,
                    effort,
                    // The TUI is the operator, so its starts have no owner.
                    caller: None,
                    promotion: None,
                    stage_confirmed: false,
                    paths: None,
                    no_earlier_work: false,
                    unlock,
                    slot: None,
                    voyage: None,
                    run: None,
                };
                self.spawn_agent_job(move |rt, tx| async move {
                    if let Err(error) = check_cli(cli).await {
                        let _ = tx.send(Msg::AgentFailed {
                            bead: PROJECT_ID.clone(),
                            error,
                        });
                        return;
                    }
                    let msg = match rt.start_project_session_with(options).await {
                        Ok(view) => Msg::AgentStarted {
                            view: Box::new(view),
                            warnings: Vec::new(),
                        },
                        Err(e) => Msg::AgentFailed {
                            bead: PROJECT_ID.clone(),
                            error: e.to_string(),
                        },
                    };
                    let _ = tx.send(msg);
                });
            }
            Cmd::Bead(action) => {
                let metadata =
                    matches!(&action, BeadAction::Edit { edit, .. } if !edit.metadata.is_empty());
                let (beads, tx) = (writer(&self.beads, &self.bd, metadata), self.tx.clone());
                tokio::spawn(async move {
                    let _ = tx.send(bead_action(beads.as_ref(), action).await);
                });
            }
            Cmd::CreateBead(bead) => {
                let metadata = !bead.metadata.is_empty();
                let (beads, tx) = (writer(&self.beads, &self.bd, metadata), self.tx.clone());
                tokio::spawn(async move {
                    let _ = tx.send(create_bead(beads.as_ref(), bead).await);
                });
            }
            Cmd::History(request) => match &self.history {
                Some(history) => history.run(request, self.runtime.as_ref(), &self.tx),
                None => {
                    let text = "The conversation history is not available.".to_owned();
                    let _ = self.tx.send(Msg::ActionFailed(text));
                }
            },
            Cmd::LoadModels(agent) => {
                self.spawn_agent_job(move |rt, tx| async move {
                    let result = rt.list_models(&agent).await.map_err(|e| e.to_string());
                    let _ = tx.send(Msg::ModelsLoaded { agent, result });
                });
            }
            Cmd::LoadOutlook(bead, stage) => {
                self.spawn_agent_job(move |rt, tx| async move {
                    let root = &rt.options().project_root;
                    let found = outlook(&SystemRunner::default(), root, &stage).await;
                    let _ = tx.send(Msg::Outlook { bead, stage, found });
                });
            }
            Cmd::LoadReady => {
                let (beads, tx) = (Arc::clone(&self.beads), self.tx.clone());
                tokio::spawn(async move {
                    let _ = tx.send(Msg::ReadyLoaded(beads.ready().await));
                });
            }
            Cmd::SaveUiState(state) => {
                // The file is small. A synchronous write ends before a quit.
                if let Err(err) = self.ui_state.save(&state) {
                    tracing::warn!(%err, "cannot save the TUI state");
                    let text = format!("Cannot save the tree panel width: {err}");
                    let _ = self.tx.send(Msg::ActionFailed(text));
                }
            }
            Cmd::ResumeAgent { name, size } => {
                self.spawn_agent_job(move |rt, tx| async move {
                    let msg = match resume_session(&rt, &name, size).await {
                        Ok((view, warnings)) => Msg::AgentStarted {
                            view: Box::new(view),
                            warnings,
                        },
                        Err(e) => Msg::ActionFailed(format!("Cannot resume {name}: {e}")),
                    };
                    let _ = tx.send(msg);
                });
            }
            Cmd::UnlockSession { name, size } => {
                self.spawn_agent_job(move |rt, tx| async move {
                    let caller = match find_caller(&rt).await {
                        Ok(caller) => caller,
                        Err(e) => {
                            let _ = tx.send(Msg::ActionFailed(format!("{e:#}")));
                            return;
                        }
                    };
                    let msg = match rt.unlock_session(&name, size, caller.as_deref()).await {
                        Ok(view) => Msg::AgentStarted {
                            view: Box::new(view),
                            warnings: Vec::new(),
                        },
                        Err(e) => Msg::ActionFailed(format!("Cannot unlock {name}: {e}")),
                    };
                    let _ = tx.send(msg);
                });
            }
            Cmd::ApproveRootPull(offer) => {
                self.spawn_agent_job(move |rt, tx| async move {
                    let caller = match find_caller(&rt).await {
                        Ok(caller) => caller,
                        Err(e) => {
                            let _ = tx.send(Msg::ActionFailed(format!("{e:#}")));
                            return;
                        }
                    };
                    let msg = match rt.root_pull().approve(&offer, caller.as_deref()).await {
                        Ok(output) => {
                            let last = output.lines().last().unwrap_or("no output").trim();
                            Msg::ActionUsed(
                                Feature::RootPull,
                                format!("Pulled the project root: {last}"),
                            )
                        }
                        Err(e) => Msg::ActionFailed(e.to_string()),
                    };
                    let _ = tx.send(msg);
                });
            }
            Cmd::RefuseRootPull(offer) => {
                self.spawn_agent_job(move |rt, tx| async move {
                    let msg = match rt.root_pull().refuse(offer.request.id).await {
                        Ok(()) => Msg::ActionUsed(
                            Feature::RootPull,
                            "Refused the pull of the project root.".into(),
                        ),
                        Err(e) => Msg::ActionFailed(e.to_string()),
                    };
                    let _ = tx.send(msg);
                });
            }
            Cmd::StopAgent(name) => {
                self.spawn_agent_job(move |rt, tx| async move {
                    let msg = match rt.stop_agent(&name).await {
                        Ok(()) => Msg::ActionUsed(Feature::SessionStop, format!("Stopped {name}.")),
                        Err(e) => Msg::ActionFailed(format!("Cannot stop {name}: {e}")),
                    };
                    let _ = tx.send(msg);
                });
            }
            Cmd::RemoveWorktree {
                name,
                delete_branch,
            } => {
                self.spawn_agent_job(move |rt, tx| async move {
                    let result = rt
                        .remove_worktree(&name, delete_branch)
                        .await
                        .map_err(|e| e.to_string());
                    let _ = tx.send(Msg::WorktreeRemoved { name, result });
                });
            }
            Cmd::ForgetSession(name) => {
                self.spawn_agent_job(move |rt, tx| async move {
                    let msg = match rt.forget_session(&name).await {
                        Ok(()) => Msg::ActionUsed(
                            Feature::SessionRemove,
                            format!("Removed the agent {name}."),
                        ),
                        Err(e) => Msg::ActionFailed(format!("Cannot remove {name}: {e}")),
                    };
                    let _ = tx.send(msg);
                });
            }
            Cmd::LoadTerminalDirs => {
                let (root, tx) = (self.project_root.clone(), self.tx.clone());
                tokio::spawn(async move {
                    let msg = match terminal::list_dirs(&root).await {
                        Ok(dirs) => Msg::TerminalDirs { dirs, error: None },
                        Err(e) => Msg::TerminalDirs {
                            dirs: vec![TerminalDir::root(&root)],
                            error: Some(e.to_string()),
                        },
                    };
                    let _ = tx.send(msg);
                });
            }
            Cmd::LoadFolders => {
                let (root, tx) = (self.project_root.clone(), self.tx.clone());
                tokio::spawn(async move {
                    let found = worktree::folders(&root).await;
                    let _ = tx.send(Msg::Folders(found.map_err(|e| e.to_string())));
                });
            }
            Cmd::AcceptPaths { name, paths } => {
                self.spawn_agent_job(move |rt, tx| async move {
                    let caller = match find_caller(&rt).await {
                        Ok(caller) => caller,
                        Err(e) => {
                            let _ = tx.send(Msg::ActionFailed(format!("{e:#}")));
                            return;
                        }
                    };
                    let msg = match rt.accept_paths(&name, &paths, caller.as_deref()).await {
                        Ok(()) => Msg::ActionUsed(
                            Feature::PathsAccept,
                            format!("Accepted the changes of {name}."),
                        ),
                        Err(e) => Msg::ActionFailed(format!("Cannot accept the changes: {e}")),
                    };
                    let _ = tx.send(msg);
                });
            }
            Cmd::StartTerminal { dir, label, size } => {
                self.spawn_agent_job(move |rt, tx| async move {
                    let msg = match rt.start_terminal(&dir, size).await {
                        Ok(view) => Msg::TerminalStarted(view),
                        Err(e) => {
                            Msg::ActionFailed(format!("Cannot start a terminal in {label}: {e}"))
                        }
                    };
                    let _ = tx.send(msg);
                });
            }
            Cmd::OpenWindow { dir, label, mode } => {
                self.spawn_agent_job(move |rt, tx| async move {
                    let msg = match rt.open_window(&dir, &mode).await {
                        Ok(()) => Msg::ActionUsed(
                            Feature::TerminalWindow,
                            format!("Opened {label} in {}.", mode.label()),
                        ),
                        Err(e) => Msg::ActionFailed(format!("Cannot open {label}: {e}")),
                    };
                    let _ = tx.send(msg);
                });
            }
            Cmd::StopTerminal(name) => {
                self.spawn_agent_job(move |rt, tx| async move {
                    let msg = match rt.stop_terminal(&name).await {
                        Ok(()) => Msg::ActionUsed(
                            Feature::SessionStop,
                            format!("Stopped the terminal {name}."),
                        ),
                        Err(e) => {
                            Msg::ActionFailed(format!("Cannot stop the terminal {name}: {e}"))
                        }
                    };
                    let _ = tx.send(msg);
                });
            }
            Cmd::Rename { target, name } => {
                self.spawn_agent_job(move |rt, tx| async move {
                    let result = match &target {
                        RenameTarget::Session(session) => {
                            rt.rename_session(session, name.as_deref()).await
                        }
                        RenameTarget::Terminal(terminal) => {
                            rt.rename_terminal(terminal, name.as_deref()).await
                        }
                    };
                    let msg = match result {
                        Ok(()) => Msg::ActionUsed(
                            Feature::SessionRename,
                            target.done_text(name.is_some()),
                        ),
                        Err(e) => Msg::ActionFailed(format!(
                            "Cannot rename the {} {}: {e}",
                            target.noun(),
                            target.name()
                        )),
                    };
                    let _ = tx.send(msg);
                });
            }
            Cmd::LoadDecisions => {
                let (bd, tx) = (self.bd.clone(), self.tx.clone());
                tokio::spawn(async move {
                    // A read needs no actor.
                    let decisions = Decisions::new(bd, String::new());
                    let result = match decisions.list().await {
                        Ok(records) => decisions.inspect_all(records).await,
                        Err(e) => Err(e),
                    };
                    let _ = tx.send(Msg::DecisionsLoaded(result.map_err(|e| e.to_string())));
                });
            }
            Cmd::Queue(request) => self.run_queue(request),
            Cmd::Course(request) => {
                let (env, tx) = (self.delegate.clone(), self.tx.clone());
                tokio::spawn(async move {
                    let event = course::run(&env, request).await;
                    let _ = tx.send(Msg::Course(Box::new(event)));
                });
            }
            Cmd::Start(request) => {
                let (env, tx) = (self.delegate.clone(), self.tx.clone());
                let source = self.run_source.clone();
                tokio::spawn(async move {
                    let is_start = matches!(request, crate::tui::start::Request::Start { .. });
                    let event = start::run(&env, request).await;
                    if is_start {
                        runs::refresh(&source, &tx).await;
                    }
                    let _ = tx.send(Msg::Start(Box::new(event)));
                });
            }
            Cmd::Runs(request) => {
                let (env, bd, tx) = (self.delegate.clone(), self.bd.clone(), self.tx.clone());
                let source = self.run_source.clone();
                tokio::spawn(runs::run(env, bd, source, request, tx));
            }
            Cmd::ReadCapacity => {
                let (paths, runtime) = (self.delegate.paths.clone(), self.runtime.clone());
                let tx = self.tx.clone();
                tokio::spawn(async move {
                    let workers = capacity::workers(runtime.as_ref()).await;
                    let _ = tx.send(match capacity::read(&paths, workers).await {
                        Ok(report) => Msg::Capacity(Box::new(report)),
                        Err(e) => Msg::ActionFailed(format!("Cannot read the usage limits: {e:#}")),
                    });
                });
            }
            Cmd::RefreshCapacity => {
                let (paths, config) = (self.delegate.paths.clone(), self.delegate.config.clone());
                let tx = self.tx.clone();
                tokio::spawn(async move {
                    capacity::refresh(&paths, &config).await;
                    let _ = tx.send(Msg::CapacityRefreshed);
                });
            }
            Cmd::Decision(action) => {
                let (bd, tx) = (self.bd.clone(), self.tx.clone());
                let root = self.project_root.clone();
                tokio::spawn(async move {
                    let decisions = Decisions::new(bd, bd_actor(&root).await);
                    let result = run_action(&decisions, &action).await;
                    let feature = action.feature();
                    let _ = tx.send(Msg::DecisionDone { feature, result });
                });
            }
            Cmd::LoadPrBases {
                bead,
                name,
                branch,
                base,
            } => {
                let (root, tx) = (self.project_root.clone(), self.tx.clone());
                let setting = base.or_else(|| self.base_branch.clone());
                tokio::spawn(async move {
                    let result =
                        beadmux_core::worktree::base_branches(&root, setting.as_deref(), &branch)
                            .await
                            .map_err(|e| e.to_string());
                    let _ = tx.send(Msg::PrBases {
                        bead,
                        name,
                        branch,
                        result,
                    });
                });
            }
            Cmd::OpenPullRequest { bead, branch, base } => {
                let (beads, bd) = (Arc::clone(&self.beads), self.bd.clone());
                let (root, tx) = (self.project_root.clone(), self.tx.clone());
                tokio::spawn(async move {
                    let target = Target {
                        bead: bead.clone(),
                        branch: branch.clone(),
                        base,
                    };
                    let runner = SystemRunner::default();
                    let job = pull_request::open(&runner, beads.as_ref(), &bd, &root, &target);
                    let result = match tokio::time::timeout(PULL_REQUEST_TIMEOUT, job).await {
                        Ok(Ok(done)) => Ok(done),
                        Ok(Err(e)) => Err(format!("{e:#}")),
                        Err(_) => Err(format!(
                            "the steps did not finish in {}s",
                            PULL_REQUEST_TIMEOUT.as_secs()
                        )),
                    };
                    let _ = tx.send(Msg::PullRequestDone {
                        bead,
                        branch,
                        result,
                    });
                });
            }
            Cmd::Promote(view) => {
                let (beads, bd) = (Arc::clone(&self.beads), self.bd.clone());
                self.spawn_agent_job(move |rt, tx| async move {
                    let name = view.session.name.clone();
                    let job = promoter::promote_finished(&rt, beads.as_ref(), &bd, &view);
                    let result = match tokio::time::timeout(RUN_TIMEOUT, job).await {
                        Ok(Ok(None)) => None,
                        Ok(Ok(Some(report))) => {
                            let stage = view.session.promotion.as_ref();
                            Some(promoter::message(&name, stage, &report))
                        }
                        Ok(Err(e)) => Some(Err(format!("Cannot promote {name}: {e:#}"))),
                        Err(_) => Some(Err(format!(
                            "The promotion of {name} did not finish in {}s.",
                            RUN_TIMEOUT.as_secs()
                        ))),
                    };
                    let _ = tx.send(Msg::PromotionDone { name, result });
                });
            }
            Cmd::LoadPullRequests(scope) => {
                let (root, tx) = (self.project_root.clone(), self.tx.clone());
                tokio::spawn(async move {
                    let result = pr_list::list(&SystemRunner::default(), &root, scope)
                        .await
                        .map_err(|e| PrListError {
                            unavailable: pr_list::is_unavailable(&e),
                            text: e.to_string(),
                        });
                    let _ = tx.send(Msg::PullRequests { scope, result });
                });
            }
            Cmd::LoadMergedPrs { scope, since } => {
                let (root, tx) = (self.project_root.clone(), self.tx.clone());
                tokio::spawn(async move {
                    let result =
                        pr_list::list_merged(&SystemRunner::default(), &root, scope, since)
                            .await
                            .map_err(|e| e.to_string());
                    if let Err(error) = &result {
                        tracing::warn!(%error, "cannot list merged pull requests");
                    }
                    let _ = tx.send(Msg::MergedPrs { scope, result });
                });
            }
            Cmd::LoadDeployments => {
                let (root, tx) = (self.project_root.clone(), self.tx.clone());
                let base = self.vercel_dir.clone();
                tokio::spawn(async move {
                    let result = vercel::list(&SystemRunner::default(), &root, &base, None)
                        .await
                        .map_err(DeploymentsError::from);
                    let _ = tx.send(Msg::Deployments(result));
                });
            }
            Cmd::LoadCustomEnvironments => {
                let (root, tx) = (self.project_root.clone(), self.tx.clone());
                let base = self.vercel_dir.clone();
                tokio::spawn(async move {
                    let result =
                        vercel::custom_environments(&SystemRunner::default(), &root, &base)
                            .await
                            .map_err(|e| e.to_string());
                    if let Err(error) = &result {
                        tracing::warn!(%error, "cannot list the custom environments of Vercel");
                    }
                    let _ = tx.send(Msg::CustomEnvironments(result));
                });
            }
            Cmd::LoadEnvironmentDeployments(environment) => {
                let (root, tx) = (self.project_root.clone(), self.tx.clone());
                let base = self.vercel_dir.clone();
                tokio::spawn(async move {
                    let asked = match &environment {
                        Environment::Production => Some(ListEnvironment::Production),
                        Environment::Custom(name) => Some(ListEnvironment::Custom(name)),
                        // The TUI does not ask for it: `Preview` uses only
                        // the main list.
                        Environment::Preview => None,
                    };
                    let result = vercel::list(&SystemRunner::default(), &root, &base, asked)
                        .await
                        .map_err(DeploymentsError::from);
                    let _ = tx.send(Msg::EnvironmentDeployments {
                        environment,
                        result,
                    });
                });
            }
            Cmd::LoadDiff {
                target,
                head,
                source,
            } => {
                let _ = self.diff.send(DiffRequest {
                    target,
                    head,
                    source,
                });
            }
            Cmd::RenderDiff {
                target,
                head,
                width,
                files,
            } => {
                let (root, tx) = (self.project_root.clone(), self.tx.clone());
                let filter = Arc::clone(&self.diff_filter);
                tokio::spawn(async move {
                    let result = render_diff(filter, root, width, files).await;
                    let _ = tx.send(Msg::DiffRendered {
                        target,
                        head,
                        width,
                        result,
                    });
                });
            }
        }
    }

    /// Makes the pane stream capture and resize again, for example after an
    /// attach changed the window size.
    pub fn refresh_stream(&self) {
        self.stream.send_modify(|_| {});
    }

    /// Adds an input to the queue of the session. The queue starts at the
    /// first input of the session.
    fn send_input(&mut self, name: String, input: AgentInput) {
        let Some(runtime) = &self.runtime else {
            let _ = self.tx.send(Msg::InputFailed {
                name,
                error: "tmux is not available".to_owned(),
            });
            return;
        };
        let queue = self.inputs.entry(name.clone()).or_insert_with(|| {
            let (tx, rx) = mpsc::unbounded_channel();
            let task = tokio::spawn(input_queue(
                runtime.clone(),
                name.clone(),
                rx,
                Arc::clone(&self.capture_now),
                self.tx.clone(),
            ));
            InputQueue { tx, task }
        });
        if queue.tx.send(input).is_err() {
            tracing::debug!(session = %name, "the input queue stopped");
            self.inputs.remove(&name);
        }
    }

    /// The CLI of the agent of a start: `agent`, else the default agent.
    /// `Err` is the error of the start when no agent definition has the id.
    fn agent_cli(&self, agent: Option<&str>) -> Result<AgentCli, String> {
        let id = agent.unwrap_or(&self.default_agent);
        self.agent_clis
            .iter()
            .find(|cli| cli.id == id)
            .cloned()
            .ok_or_else(|| CoreError::UnknownAgent(id.to_owned()).to_string())
    }

    /// Runs a request for the queue. The answer to a change has the record and
    /// the runs after it, so the screen does not wait for their next read.
    fn run_queue(&self, request: queue::Request) {
        let (env, tx) = (self.delegate.clone(), self.tx.clone());
        let source = self.run_source.clone();
        tokio::spawn(async move {
            let event = match request {
                queue::Request::LoadRoom => {
                    let room = env.delegation().room().await;
                    queue::Event::Room(room.map_err(|e| format!("{e:#}")))
                }
                queue::Request::Change(change) => {
                    let outcome = match &env.runtime {
                        Some(runtime) => {
                            let ops = QueueOps::new(env.delegation(), runtime);
                            queue::run_change(&ops, change).await
                        }
                        None => queue::Outcome::failed("tmux is not available.".to_owned()),
                    };
                    runs::refresh(&source, &tx).await;
                    queue::Event::Done {
                        outcome,
                        record: read_queue(&queue_store(&env)).await,
                    }
                }
            };
            let _ = tx.send(Msg::Queue(Box::new(event)));
        });
    }

    fn spawn_agent_job<F, Fut>(&self, job: F)
    where
        F: FnOnce(Runtime, MsgSender) -> Fut,
        Fut: Future<Output = ()> + Send + 'static,
    {
        match &self.runtime {
            Some(runtime) => {
                tokio::spawn(job(runtime.clone(), self.tx.clone()));
            }
            None => {
                let _ = self
                    .tx
                    .send(Msg::ActionFailed("tmux is not available.".to_owned()));
            }
        }
    }
}

/// Resumes the agent session `name` in a free slot. Gives the session and the
/// warnings about the slot.
async fn resume_session(
    runtime: &Runtime,
    name: &str,
    size: (u16, u16),
) -> beadmux_core::Result<(SessionView, Vec<String>)> {
    let view = runtime.find_session(name);
    let is_plain = view.is_some_and(|v| v.session.is_project() && !v.session.is_helper());
    // A project session without an owner uses no slot.
    let slot = match is_plain {
        true => None,
        false => Some(runtime.take_slot().await),
    };
    let view = runtime.resume_agent(name, size, None).await?;
    let warnings = slot.iter().filter_map(StartSlot::warning).collect();
    Ok((view, warnings))
}

fn queue_store(env: &DelegateEnv) -> QueueStore {
    QueueStore::for_workspace(&env.paths, &env.workspace)
}

async fn read_queue(store: &QueueStore) -> Result<QueueRecord, String> {
    let record = store.run(QueueStore::load).await;
    record.map_err(|e| e.to_string())
}

/// Sends the queue record at the start and after each change, also of another
/// process. The first empty queue sends nothing.
pub(super) async fn queue_records(store: QueueStore, tx: MsgSender) {
    let mut last = Ok(QueueRecord::default());
    let mut timer = tokio::time::interval(QUEUE_INTERVAL);
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        timer.tick().await;
        let record = read_queue(&store).await;
        if record != last {
            let event = queue::Event::Record(record.clone());
            if tx.send(Msg::Queue(Box::new(event))).is_err() {
                return;
            }
            last = record;
        }
    }
}

/// Starts the entries of the queue while the TUI is open. An error of a step
/// shows one time, until it changes.
async fn start_queue(mut starter: QueueStarter, tx: MsgSender) {
    let mut last = None;
    loop {
        match starter.step().await {
            Ok(events) => {
                last = None;
                for event in events {
                    let _ = tx.send(queue_message(event));
                }
            }
            Err(error) => {
                let error = format!("The queue starts no agent: {error:#}");
                tracing::warn!(error);
                if last.as_ref() != Some(&error) {
                    let _ = tx.send(Msg::ActionFailed(error.clone()));
                    last = Some(error);
                }
            }
        }
        tokio::time::sleep(queue_starter::INTERVAL).await;
    }
}

/// The message in the status bar. A start of the queue does not move the
/// selection of the operator.
fn queue_message(event: queue_starter::Event) -> Msg {
    match event {
        queue_starter::Event::Started {
            bead,
            session,
            warnings,
        } => {
            let mut text = format!("The queue started {session} on {bead}.");
            for warning in warnings {
                text.push_str(&format!(" Warning: {warning}."));
            }
            Msg::ActionDone(text)
        }
        queue_starter::Event::Failed { bead, error } => {
            Msg::ActionFailed(format!("The queue did not start {bead}: {error}"))
        }
    }
}

/// The TUI is the operator, so its agents have no owner (8.20).
fn operator_starter<'a>(runtime: &'a Runtime, env: &'a DelegateEnv) -> Starter<'a> {
    let beads = env.beads.as_ref();
    Starter::new(runtime, &env.config, beads, StepCaller::Operator)
}

/// Starts an agent on a bead with the values that the operator saw. `Ok` is the
/// message of the new session. `Err` is the error of the start.
async fn start_on_bead(
    starter: &Starter<'_>,
    bead: &BeadId,
    title: String,
    options: StartOptions,
    values: StartValues,
) -> Result<Msg, String> {
    let is_confirmed = options.stage_confirmed;
    let request = Request::Agent(Box::new(AgentRequest {
        bead: bead.clone(),
        title: Some(title),
        options,
        values: Some(values),
    }));
    let preview = starter.preview(request).await;
    let preview = preview.map_err(|e| e.to_string())?;
    let consent = is_confirmed.then(|| preview.accept());
    let started = starter.start(preview, consent.as_ref()).await;
    match started.map_err(|e| e.to_string())? {
        Started::Agent { view, warnings } => Ok(Msg::AgentStarted { view, warnings }),
        other => Err(format!("{} is not an agent", other.run())),
    }
}

/// Runs the start of each bead of [`Cmd::StartAgents`] with `start`, all at
/// the same time. The runtime orders the starts of one process, and the
/// `bd` client runs one command at a time. Sends the message of each new
/// session when it comes, then one message with the failed starts.
async fn start_each<F, Fut>(starts: Vec<(BeadId, String)>, tx: &MsgSender, start: F)
where
    F: Fn(BeadId, String) -> Fut,
    Fut: Future<Output = (BeadId, Result<Msg, String>)>,
{
    let jobs = starts.into_iter().map(|(bead, title)| {
        let job = start(bead, title);
        async move {
            let (bead, started) = job.await;
            match started {
                Ok(msg) => {
                    let _ = tx.send(msg);
                    None
                }
                Err(error) => Some((bead, error)),
            }
        }
    });
    let failures: Vec<(BeadId, String)> = futures::future::join_all(jobs)
        .await
        .into_iter()
        .flatten()
        .collect();
    if !failures.is_empty() {
        let _ = tx.send(Msg::AgentsFailed { failures });
    }
}

/// The message for the starts of [`Cmd::StartAgents`] that all fail with
/// one error.
fn all_failed(starts: Vec<(BeadId, String)>, error: &str) -> Msg {
    let failures = starts
        .into_iter()
        .map(|(bead, _)| (bead, error.to_owned()))
        .collect();
    Msg::AgentsFailed { failures }
}

/// Runs the version check of the agent CLI before the start of a project
/// session (ARCHITECTURE 8.3), as `bdm start` does. `Err` is the error of
/// the start.
async fn check_cli(cli: Result<AgentCli, String>) -> Result<(), String> {
    cli?.check_start().await
}

/// The client for a write of a bead. A write with `metadata` uses the `bd` CLI
/// when the beads backend cannot write metadata.
fn writer(beads: &Arc<dyn BeadsClient>, bd: &BdCli, metadata: bool) -> Arc<dyn BeadsClient> {
    if metadata && !beads.writes_metadata() {
        Arc::new(bd.clone())
    } else {
        Arc::clone(beads)
    }
}

impl Drop for Executor {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
        for queue in self.inputs.values() {
            queue.task.abort();
        }
    }
}

/// Runs one bead action and returns the message with its result.
async fn bead_action(beads: &dyn BeadsClient, action: BeadAction) -> Msg {
    let result = match &action {
        BeadAction::Claim(target) => beads.claim_all(target.ids()).await,
        BeadAction::SetStatus(target, status) => beads.set_status_all(target.ids(), *status).await,
        BeadAction::Close {
            beads: target,
            reason,
        } => beads.close_all(target.ids(), reason).await,
        BeadAction::Reopen(target) => beads.reopen_all(target.ids()).await,
        BeadAction::Edit { bead, edit } => beads.edit(bead, edit).await,
    };
    Msg::BeadActionDone(action, result.map_err(|e| e.to_string()))
}

/// Creates one bead and returns the message with its result.
async fn create_bead(beads: &dyn BeadsClient, bead: NewBead) -> Msg {
    let result = beads.create(&bead).await.map_err(|e| e.to_string());
    Msg::BeadCreated(bead, result)
}

/// Sends the input batches of a queue to one session.
pub trait InputSink: Send + Sync + 'static {
    fn deliver(&self, name: &str, batch: Batch) -> impl Future<Output = Result<(), String>> + Send;
}

impl InputSink for Runtime {
    async fn deliver(&self, name: &str, batch: Batch) -> Result<(), String> {
        let result = match batch {
            Batch::Text(text) => self.send_literal(name, &text).await,
            Batch::Keys(keys) => {
                let keys: Vec<&str> = keys.iter().map(String::as_str).collect();
                self.send_keys(name, &keys).await
            }
            Batch::Paste(text) => self.paste(name, &text).await,
            Batch::Bytes(bytes) => self.send_bytes(name, &bytes).await,
        };
        result.map_err(|e| e.to_string())
    }
}

/// The task of one input queue. It takes all waiting inputs, joins them
/// into batches and sends the batches in order, one tmux call each. After
/// each round it asks the pane stream for a capture. After an error, it
/// drops the rest of the round and reports the error.
async fn input_queue<S: InputSink>(
    sink: S,
    name: String,
    mut rx: mpsc::UnboundedReceiver<AgentInput>,
    capture_now: Arc<Notify>,
    tx: MsgSender,
) {
    while let Some(first) = rx.recv().await {
        let mut round = vec![first];
        while let Ok(next) = rx.try_recv() {
            round.push(next);
        }
        for batch in batches(round) {
            if let Err(error) = sink.deliver(&name, batch).await {
                let msg = Msg::InputFailed {
                    name: name.clone(),
                    error,
                };
                if tx.send(msg).is_err() {
                    return;
                }
                break;
            }
        }
        capture_now.notify_one();
    }
}

/// The settings of the BeadsSync task.
#[derive(Debug, Clone)]
struct SyncConfig {
    watch: WatchConfig,
    /// Follow the events journal (`beads.journal`).
    journal: bool,
    /// The last journal record of the previous follow. The follow starts
    /// after it.
    mark: JournalMarkFile,
}

/// Loads the snapshot at start, on a workspace change, on the fallback timer
/// and on a reload request. A journal record loads only its bead
/// (ARCHITECTURE 7.3). A failed load keeps the last good snapshot in the
/// state, because `update` keeps the old tree on an error.
async fn beads_sync(
    beads: Arc<dyn BeadsClient>,
    workspace: PathBuf,
    config: SyncConfig,
    reload: mpsc::Receiver<()>,
    tx: MsgSender,
) {
    let (_watcher, signals) = match WorkspaceWatcher::start(&workspace, config.watch.clone()) {
        Ok(pair) => pair,
        Err(e) => {
            let _ = tx.send(Msg::Notice(format!(
                "{e}. The beads reload on a timer only."
            )));
            WorkspaceWatcher::fallback_only(config.watch)
        }
    };
    let journal = config
        .journal
        .then(|| beads.follow_journal(config.mark.load()));
    sync_loop(beads, signals, journal, config.mark, reload, tx).await;
}

/// The work of BeadsSync that waits.
#[derive(Debug, Default)]
struct SyncState {
    /// A full load is due.
    full: bool,
    /// The beads of journal records that wait for a load.
    pending: BTreeSet<BeadId>,
    /// The time of the load of `pending`.
    load_at: Option<tokio::time::Instant>,
    /// The time of the last journal record.
    last_record: Option<tokio::time::Instant>,
    /// The last journal record that is not in the mark file.
    unsaved: Option<JournalRecord>,
    /// The first and the last file change signal that wait for the check.
    changed: Option<(tokio::time::Instant, tokio::time::Instant)>,
}

impl SyncState {
    fn on_journal(&mut self, event: Option<JournalEvent>, journal: &mut Option<Journal>) {
        let now = tokio::time::Instant::now();
        match event {
            Some(JournalEvent::Record(record)) => {
                tracing::debug!(seq = record.seq, op = %record.op, id = %record.issue_id, "journal record");
                self.pending.insert(record.issue_id.clone());
                self.unsaved = Some(record);
                self.last_record = Some(now);
                self.load_at.get_or_insert(now + JOURNAL_BATCH);
            }
            Some(JournalEvent::Gap) => {
                tracing::info!("the journal follow lost records: loading all beads");
                self.full = true;
            }
            Some(JournalEvent::Stopped(_)) | None => {
                *journal = None;
                // No record can explain a waiting file change now.
                if self.changed.take().is_some() {
                    self.full = true;
                }
            }
        }
    }

    /// Writes the last journal record to the mark file, so that the follow of
    /// the next start begins after it. The loads call it, and not each
    /// record, because the first records of a follow can come in thousands.
    fn save_mark(&mut self, mark: &JournalMarkFile) {
        if let Some(record) = self.unsaved.take()
            && let Err(err) = mark.save(&record)
        {
            tracing::warn!(%err, "cannot write the journal mark file");
        }
    }

    /// The check after [`JOURNAL_GRACE`]: a file change that no journal
    /// record explains causes a full reload.
    fn check_changes(&mut self) {
        let Some((_, last)) = self.changed.take() else {
            return;
        };
        let explained = self.last_record.is_some_and(|t| t + JOURNAL_GRACE >= last);
        if !explained {
            tracing::info!(
                "the workspace changed without a journal record, for example after a Dolt pull: loading all beads"
            );
            self.full = true;
        }
    }
}

/// The loop of BeadsSync. With a journal, a file change signal waits for its
/// journal record, and a record loads only its bead.
async fn sync_loop(
    beads: Arc<dyn BeadsClient>,
    mut signals: mpsc::Receiver<ReloadReason>,
    mut journal: Option<Journal>,
    mark: JournalMarkFile,
    mut reload: mpsc::Receiver<()>,
    tx: MsgSender,
) {
    let mut state = SyncState {
        full: true,
        ..SyncState::default()
    };
    let mut have_snapshot = false;
    loop {
        if state.full {
            state.full = false;
            state.pending.clear();
            state.load_at = None;
            // The full load also covers the file changes that wait.
            state.changed = None;
            let result = beads.list_all().await;
            have_snapshot = result.is_ok();
            state.save_mark(&mark);
            if tx.send(Msg::BeadsLoaded(result)).is_err() {
                return;
            }
            continue;
        }
        if state
            .load_at
            .is_some_and(|t| t <= tokio::time::Instant::now())
        {
            // Take the records that wait, so that one load serves them all.
            while let Some(event) = journal.as_mut().and_then(Journal::try_recv) {
                state.on_journal(Some(event), &mut journal);
            }
            state.load_at = None;
            let ids: Vec<BeadId> = std::mem::take(&mut state.pending).into_iter().collect();
            if state.full || !have_snapshot || ids.len() > MAX_BEAD_RELOAD {
                state.full = true;
                continue;
            }
            tracing::info!(
                count = ids.len(),
                ?ids,
                "journal records: loading only the changed beads"
            );
            let msg = match beads.list_some(&ids).await {
                Ok(list) => Msg::BeadsChanged(BeadChanges { ids, beads: list }),
                Err(error) => {
                    have_snapshot = false;
                    Msg::BeadsLoaded(Err(error))
                }
            };
            state.save_mark(&mark);
            if tx.send(msg).is_err() {
                return;
            }
            continue;
        }
        let check_at = state.changed.map(|(first, _)| first + JOURNAL_GRACE);
        let load_at = state.load_at;
        tokio::select! {
            signal = signals.recv() => match signal {
                None => return,
                Some(ReloadReason::FilesChanged) if journal.is_some() => {
                    let now = tokio::time::Instant::now();
                    state.changed = Some(state.changed.map_or((now, now), |(first, _)| (first, now)));
                }
                Some(_) => state.full = true,
            },
            request = reload.recv() => match request {
                None => return,
                Some(()) => state.full = true,
            },
            event = next_journal_event(&mut journal) => {
                if let Some(JournalEvent::Stopped(reason)) = &event {
                    report_journal_stop(reason, &tx);
                }
                state.on_journal(event, &mut journal);
            }
            () = sleep_until_some(check_at) => state.check_changes(),
            () = sleep_until_some(load_at) => {}
        }
    }
}

async fn next_journal_event(journal: &mut Option<Journal>) -> Option<JournalEvent> {
    match journal {
        Some(journal) => journal.recv().await,
        None => std::future::pending().await,
    }
}

async fn sleep_until_some(at: Option<tokio::time::Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

/// Logs the end of the journal follow. A failure also goes to the status
/// bar, because the reloads then cost more.
fn report_journal_stop(reason: &JournalStop, tx: &MsgSender) {
    match reason {
        JournalStop::Unsupported | JournalStop::Disabled => {
            tracing::info!(%reason, "no events journal: the beads reload after each file change");
        }
        JournalStop::Failed(_) => {
            tracing::warn!(%reason, "the journal follow stopped");
            let _ = tx.send(Msg::Notice(format!(
                "{reason}. The beads reload after each file change."
            )));
        }
    }
}

/// Loads `bd show` and `bd comments` for the last requested bead, after
/// [`DETAIL_DEBOUNCE`] without a new request.
async fn detail_loader(
    beads: Arc<dyn BeadsClient>,
    mut requests: mpsc::UnboundedReceiver<BeadId>,
    tx: MsgSender,
) {
    while let Some(mut id) = requests.recv().await {
        loop {
            match tokio::time::timeout(DETAIL_DEBOUNCE, requests.recv()).await {
                Ok(Some(next)) => id = next,
                Ok(None) => return,
                Err(_) => break,
            }
        }
        let result = match beads.show(&id).await {
            Ok(detail) => {
                let comments = beads.comments(&id).await.map_err(|e| e.to_string());
                Ok(Box::new(LoadedDetail { detail, comments }))
            }
            Err(e) => Err(e),
        };
        if tx.send(Msg::DetailLoaded(id, result)).is_err() {
            return;
        }
    }
}

/// One request of `Cmd::LoadDiff`.
struct DiffRequest {
    target: DiffTarget,
    head: String,
    source: DiffSource,
}

/// Loads the diff of the newest request after [`DIFF_DEBOUNCE`] without a
/// new request. An older request that waits gets no result. Each load runs
/// in its own task, so a slow `gh` does not stop the next request.
async fn diff_loader(
    root: PathBuf,
    mut requests: mpsc::UnboundedReceiver<DiffRequest>,
    tx: MsgSender,
) {
    while let Some(mut request) = requests.recv().await {
        loop {
            match tokio::time::timeout(DIFF_DEBOUNCE, requests.recv()).await {
                Ok(Some(next)) => request = next,
                Ok(None) => return,
                Err(_) => break,
            }
        }
        let (root, tx) = (root.clone(), tx.clone());
        tokio::spawn(async move {
            let result = diff::load(&SystemRunner::default(), &root, &request.source)
                .await
                .map(|patch| diff::split(&patch))
                .map_err(|e| e.to_string());
            let _ = tx.send(Msg::DiffLoaded {
                target: request.target,
                head: request.head,
                result,
            });
        });
    }
}

/// Sends each file patch through the filter `filter`, [`FILTER_RUNS`] at a
/// time, and converts the ANSI output to styled lines. A file whose run
/// fails, and a file above [`FILTER_LIMIT`], gets `None`. `Err` has the name
/// of a filter that is not on the `PATH`.
async fn render_diff(
    filter: Arc<Vec<String>>,
    root: PathBuf,
    width: u16,
    files: Arc<Vec<FileDiff>>,
) -> Result<RenderedFiles, String> {
    let root = Arc::new(root);
    let runs = (0..files.len()).map(|index| {
        let (filter, root, files) = (Arc::clone(&filter), Arc::clone(&root), Arc::clone(&files));
        async move {
            let Some(file) = files.get(index).filter(|f| f.patch.len() <= FILTER_LIMIT) else {
                return Ok(None);
            };
            match diff::filter(&filter, &root, width, &file.patch).await {
                Ok(output) => Ok(output.into_text().ok().map(|text| text.lines)),
                Err(FilterError::NotInstalled(program)) => Err(program),
                Err(error) => {
                    tracing::warn!(file = %file.path, %error, "the diff filter failed");
                    Ok(None)
                }
            }
        }
    });
    futures::stream::iter(runs)
        .buffered(FILTER_RUNS)
        .try_collect()
        .await
}

/// Where the SummaryLoader reads the git data of the project summary.
struct SummarySource {
    /// With a runtime, the worktrees of the sessions keep the states of
    /// its worktree check.
    runtime: Option<Runtime>,
    project_root: PathBuf,
    /// The setting `agent.worktree_dir`.
    worktree_dir: PathBuf,
    /// The setting `agent.base_branch`.
    base_branch: Option<String>,
}

impl SummarySource {
    async fn load(&self) -> Result<Arc<ProjectGit>, String> {
        let result = match &self.runtime {
            Some(runtime) => runtime.project_git().await,
            None => {
                let base = self.base_branch.as_deref();
                let (known, merged) = (HashMap::new(), Merged::default());
                // Without a runtime, no session has mount points.
                project_git::read(
                    &self.project_root,
                    &self.worktree_dir,
                    base,
                    &known,
                    &merged,
                    &[],
                )
                .await
            }
        };
        result.map(Arc::new).map_err(|e| e.to_string())
    }
}

/// Reads the git data of the project summary for each request.
async fn summary_loader(source: SummarySource, mut requests: mpsc::Receiver<()>, tx: MsgSender) {
    while requests.recv().await.is_some() {
        let msg = Msg::SummaryLoaded(source.load().await);
        if tx.send(msg).is_err() {
            return;
        }
    }
}

/// Sends each new session list of the runtime.
async fn forward_sessions(mut sessions: watch::Receiver<Arc<Vec<SessionView>>>, tx: MsgSender) {
    loop {
        let list = Arc::clone(&sessions.borrow_and_update());
        if tx.send(Msg::Sessions(list)).is_err() || sessions.changed().await.is_err() {
            return;
        }
    }
}

/// Sends each new terminal list of the runtime.
async fn forward_terminals(mut terminals: watch::Receiver<Arc<Vec<TerminalView>>>, tx: MsgSender) {
    loop {
        let list = Arc::clone(&terminals.borrow_and_update());
        if tx.send(Msg::Terminals(list)).is_err() || terminals.changed().await.is_err() {
            return;
        }
    }
}

/// Sends each new git state of the project root.
async fn forward_root_state(mut state: watch::Receiver<Option<RootState>>, tx: MsgSender) {
    loop {
        let current = state.borrow_and_update().clone();
        if tx.send(Msg::RootState(current)).is_err() || state.changed().await.is_err() {
            return;
        }
    }
}

/// Tells the agents that this TUI runs, and sends each change of the
/// request for a pull of the project root (ARCHITECTURE 8.29).
async fn root_pull_requests(files: RootPullFiles, tx: MsgSender) {
    let mut presence = None;
    let mut last = None;
    let mut timer = tokio::time::interval(ROOT_PULL_INTERVAL);
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        timer.tick().await;
        if presence.is_none() {
            let files = files.clone();
            let lock = tokio::task::spawn_blocking(move || files.announce_tui()).await;
            match lock {
                Ok(Ok(lock)) => presence = lock,
                Ok(Err(err)) => tracing::warn!(%err, "cannot show the agents that a TUI runs"),
                Err(err) => tracing::warn!(%err, "the lock of the TUI failed"),
            }
        }
        let offer = match files.offer().await {
            Ok(offer) => offer,
            Err(err) => {
                tracing::warn!(%err, "cannot read the request for a pull");
                None
            }
        };
        if offer != last {
            if tx.send(Msg::RootPull(offer.clone())).is_err() {
                return;
            }
            last = offer;
        }
    }
}

/// The settings of the pane stream.
#[derive(Debug, Clone, Copy)]
struct StreamConfig {
    /// The capture interval, and the shortest time between two frames of a
    /// pane mirror.
    normal: Duration,
    /// The same while the target has the live focus.
    focused: Duration,
    /// Follow a live pane through tmux control mode (`tmux.control_mode`).
    control: bool,
}

impl StreamConfig {
    fn interval(&self, target: &StreamTarget) -> Duration {
        if target.focused {
            self.focused
        } else {
            self.normal
        }
    }
}

/// The wait before the next resize of the pane of `name`. `last` is the
/// session and the time of the last resize. A pane gets one resize in each
/// capture interval or less, so key repeats of `<` and `>` and a drag of
/// the separator do not resize it at each event.
fn resize_wait(
    last: Option<&(String, Instant)>,
    name: &str,
    interval: Duration,
    now: Instant,
) -> Duration {
    match last {
        Some((last_name, at)) if last_name == name => {
            interval.saturating_sub(now.saturating_duration_since(*at))
        }
        _ => Duration::ZERO,
    }
}

/// The text of a frame.
#[derive(Debug, Clone, PartialEq)]
enum FrameBody {
    /// The raw text of a capture, with ANSI codes.
    Capture(String),
    /// The text of the screen of a pane mirror.
    Screen(Text<'static>),
}

/// The last frame that the pane stream sent.
#[derive(Debug, Clone, PartialEq)]
struct FrameKey {
    name: String,
    scrollback: u32,
    body: FrameBody,
    cursor: Option<PaneCursor>,
    alternate: bool,
    /// The history size of a capture. A mirror does not know it.
    history: Option<u32>,
    /// The program in the pane reads the mouse in the SGR encoding.
    mouse: bool,
}

impl FrameKey {
    fn message(&self) -> Msg {
        let text = match &self.body {
            FrameBody::Capture(raw) => to_text(raw),
            FrameBody::Screen(text) => text.clone(),
        };
        Msg::PaneFrame {
            name: self.name.clone(),
            scrollback: self.scrollback,
            text,
            cursor: self.cursor,
            alternate: self.alternate,
            history: self.history,
            mouse: self.mouse,
        }
    }
}

/// Why the wait of the pane stream ended.
enum Wake {
    /// The interval passed, or a capture was asked for.
    Timer,
    /// The screen of the mirror changed.
    Mirror,
    /// The mirror stopped. The stream uses capture-pane.
    MirrorFailed(beadmux_core::CoreError),
    /// The target changed. An error means that the sender is gone.
    Target(Result<(), watch::error::RecvError>),
}

/// Sends the frames of the target session (ARCHITECTURE 8.7).
///
/// A live session gets a pane mirror (tmux control mode): a frame follows
/// each change of the screen, not more often than once in each interval,
/// and nothing runs while the screen does not change. The scroll view of a
/// mirrored session captures the history after each change of the screen.
/// An exited session, a session whose mirror failed in the last
/// [`MIRROR_RETRY`], and all sessions when `tmux.control_mode` is off use
/// `capture-pane` at each interval, and at once on `capture_now`.
///
/// The stream resizes the pane when the panel size changes, but not more
/// often than once in each interval.
async fn pane_stream(
    runtime: Runtime,
    config: StreamConfig,
    mut targets: watch::Receiver<Option<StreamTarget>>,
    capture_now: Arc<Notify>,
    tx: MsgSender,
) {
    let mut last: Option<FrameKey> = None;
    let mut last_error: Option<String> = None;
    let mut sent_at: Option<Instant> = None;
    let mut sized: Option<(String, (u16, u16))> = None;
    let mut resized: Option<(String, Instant)> = None;
    let mut mirror: Option<PaneMirror> = None;
    // The session whose mirror failed, and the time of the failure. It uses
    // capture-pane for MIRROR_RETRY, or until the target changes to another
    // session or the session exits.
    let mut failed: Option<(String, Instant)> = None;
    // The pane id and the last cursor style of each session with a mirror. A
    // new mirror does not know the style before tmux 3.6.
    let mut styles: HashMap<String, (String, CursorStyle)> = HashMap::new();
    // A notification also asks for a resize, for example after an attach.
    let mut notified = false;
    loop {
        if std::mem::take(&mut notified) {
            sized = None;
        }
        let target = targets.borrow_and_update().clone();
        let Some(target) = target else {
            (mirror, failed, last, last_error) = (None, None, None, None);
            if targets.changed().await.is_err() {
                return;
            }
            notified = true;
            continue;
        };
        if !target.live
            || failed
                .as_ref()
                .is_some_and(|(name, at)| *name != target.name || at.elapsed() >= MIRROR_RETRY)
        {
            failed = None;
        }
        let interval = config.interval(&target);
        let resize = target.live && !target.attached;
        if resize && sized.as_ref() != Some(&(target.name.clone(), target.size)) {
            let wait = resize_wait(resized.as_ref(), &target.name, interval, Instant::now());
            if !wait.is_zero() {
                // A new target during the wait replaces this one.
                tokio::select! {
                    () = tokio::time::sleep(wait) => {}
                    changed = targets.changed() => {
                        if changed.is_err() {
                            return;
                        }
                        notified = true;
                    }
                }
                continue;
            }
            let (w, h) = target.size;
            if let Err(e) = runtime.resize(&target.name, w, h).await {
                tracing::debug!(session = %target.name, error = %e, "pane resize failed");
            }
            sized = Some((target.name.clone(), target.size));
            resized = Some((target.name.clone(), Instant::now()));
        }

        let follow = config.control && target.live && failed.is_none();
        if !follow || mirror.as_ref().is_some_and(|m| m.session() != target.name) {
            mirror = None;
        }
        if follow && mirror.is_none() {
            match runtime.mirror_pane(&target.name).await {
                Ok(mut new) => {
                    if let Some((pane, style)) = styles.get(&target.name)
                        && pane == new.pane()
                    {
                        new.restore_cursor_style(*style);
                    }
                    mirror = Some(new);
                }
                Err(e) => {
                    tracing::info!(session = %target.name, error = %e, "pane stream: capture-pane replaces the control mode");
                    failed = Some((target.name.clone(), Instant::now()));
                }
            }
        }

        let frame = match &mirror {
            Some(mirror) if target.scrollback == 0 => Ok(mirror_frame(mirror, &target)),
            _ => capture_frame(&runtime, &target).await,
        };
        match frame {
            Ok(key) => {
                last_error = None;
                if last.as_ref() != Some(&key) {
                    if tx.send(key.message()).is_err() {
                        return;
                    }
                    sent_at = Some(Instant::now());
                    last = Some(key);
                }
            }
            Err(error) => {
                if last_error.as_ref() != Some(&error) {
                    let msg = Msg::PaneError {
                        name: target.name.clone(),
                        error: error.clone(),
                    };
                    if tx.send(msg).is_err() {
                        return;
                    }
                    last_error = Some(error);
                }
                last = None;
            }
        }

        let wake = match &mut mirror {
            Some(mirror) => {
                let wake = wait_mirror(mirror, &mut targets, interval, sent_at).await;
                let style = mirror.cursor().style.unwrap_or_default();
                styles.insert(target.name.clone(), (mirror.pane().to_owned(), style));
                wake
            }
            None if target.live => tokio::select! {
                () = tokio::time::sleep(interval) => Wake::Timer,
                () = capture_now.notified() => Wake::Timer,
                changed = targets.changed() => Wake::Target(changed),
            },
            None => Wake::Target(targets.changed().await),
        };
        match wake {
            Wake::Timer | Wake::Mirror => {}
            Wake::MirrorFailed(e) => {
                tracing::info!(session = %target.name, error = %e, "pane stream: capture-pane replaces the control mode");
                mirror = None;
                // A new session can have the same name and pane id.
                styles.remove(&target.name);
                failed = Some((target.name.clone(), Instant::now()));
            }
            Wake::Target(Err(_)) => return,
            Wake::Target(Ok(())) => notified = true,
        }
    }
}

/// Waits for a change of the screen of the mirror or of the target. After
/// a change of the screen, it waits until `interval` after the last frame,
/// and applies more changes of the screen in this time.
async fn wait_mirror(
    mirror: &mut PaneMirror,
    targets: &mut watch::Receiver<Option<StreamTarget>>,
    interval: Duration,
    sent_at: Option<Instant>,
) -> Wake {
    tokio::select! {
        result = mirror.changed() => {
            if let Err(e) = result {
                return Wake::MirrorFailed(e);
            }
        }
        changed = targets.changed() => return Wake::Target(changed),
    }
    let Some(deadline) = sent_at.map(|at| at + interval) else {
        return Wake::Mirror;
    };
    let deadline = tokio::time::Instant::from_std(deadline);
    loop {
        tokio::select! {
            () = tokio::time::sleep_until(deadline) => return Wake::Mirror,
            result = mirror.changed() => {
                if let Err(e) = result {
                    return Wake::MirrorFailed(e);
                }
            }
            changed = targets.changed() => return Wake::Target(changed),
        }
    }
}

/// The frame of the screen of a mirror. The cursor shows only with the live
/// focus.
fn mirror_frame(mirror: &PaneMirror, target: &StreamTarget) -> FrameKey {
    let screen = mirror.screen();
    FrameKey {
        name: target.name.clone(),
        scrollback: 0,
        body: FrameBody::Screen(screen::screen_text(screen)),
        cursor: target.focused.then(|| mirror.cursor()),
        alternate: screen.alternate_screen(),
        history: None,
        mouse: mirror.mouse().reads_sgr(),
    }
}

/// The frame of a capture of the pane of the target, with its history when
/// the target has a scroll offset.
async fn capture_frame(runtime: &Runtime, target: &StreamTarget) -> Result<FrameKey, String> {
    let request = CaptureRequest {
        ansi: true,
        scrollback: target.scrollback,
    };
    let (raw, state) = runtime
        .capture_with_state(&target.name, request)
        .await
        .map_err(|e| e.to_string())?;
    // The cursor shows only with the live focus. Without the focus, a cursor
    // move does not send a new frame.
    Ok(FrameKey {
        name: target.name.clone(),
        scrollback: target.scrollback,
        body: FrameBody::Capture(raw),
        cursor: target.focused.then_some(state.cursor),
        alternate: state.alternate,
        history: Some(state.history),
        mouse: state.mouse.reads_sgr(),
    })
}

/// Converts captured pane text with ANSI codes to styled text.
pub fn to_text(raw: &str) -> Text<'static> {
    raw.into_text()
        .unwrap_or_else(|_| Text::raw(beadmux_core::strip_ansi(raw)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use beadmux_beads::fake::{FakeBeadsClient, FakeOp, bead};
    use beadmux_beads::{BdCliConfig, BeadEdit, BeadStatus, HttpClient, HttpConfig};
    use beadmux_core::{EffortChoice, LockProgram, ModelChoice, ReviewBrief};

    #[test]
    fn only_a_metadata_write_leaves_the_serve_backend() {
        let serve: Arc<dyn BeadsClient> = Arc::new(HttpClient::new(HttpConfig {
            addr: ([127, 0, 0, 1], 1).into(),
            token: None,
            actor: "test".to_owned(),
            timeout: Duration::from_secs(1),
        }));
        let bd = BdCli::new(BdCliConfig::default());
        assert!(Arc::ptr_eq(&writer(&serve, &bd, false), &serve));
        assert!(writer(&serve, &bd, true).writes_metadata());
        let cli: Arc<dyn BeadsClient> = Arc::new(bd.clone());
        assert!(Arc::ptr_eq(&writer(&cli, &bd, true), &cli));
    }

    #[test]
    fn resize_waits_for_the_capture_interval_of_the_same_session() {
        let interval = Duration::from_millis(100);
        let now = Instant::now();
        let last = ("bdm-x".to_owned(), now);
        assert_eq!(resize_wait(None, "bdm-x", interval, now), Duration::ZERO);
        assert_eq!(resize_wait(Some(&last), "bdm-x", interval, now), interval);
        let later = now + Duration::from_millis(30);
        assert_eq!(
            resize_wait(Some(&last), "bdm-x", interval, later),
            Duration::from_millis(70)
        );
        let after = now + Duration::from_millis(150);
        assert_eq!(
            resize_wait(Some(&last), "bdm-x", interval, after),
            Duration::ZERO
        );
        assert_eq!(
            resize_wait(Some(&last), "bdm-y", interval, now),
            Duration::ZERO,
            "another session does not wait"
        );
    }

    #[test]
    fn converts_ansi_text() {
        let text = to_text("\u{1b}[32mgreen\u{1b}[0m plain\nline two");
        assert_eq!(text.lines.len(), 2);
        assert_eq!(text.lines[0].to_string(), "green plain");
    }

    async fn next(rx: &mut mpsc::UnboundedReceiver<Msg>) -> Msg {
        tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("a message in time")
            .expect("an open channel")
    }

    /// The bead and the error of the next failed start. Other messages do
    /// not count.
    async fn next_failure(rx: &mut mpsc::UnboundedReceiver<Msg>) -> (String, String) {
        loop {
            match next(rx).await {
                Msg::AgentFailed { bead, error } => return (bead.as_str().to_owned(), error),
                Msg::AgentStarted { view, .. } => panic!("started {}", view.session.name),
                _ => {}
            }
        }
    }

    /// The beads and the errors of the next failed start of some beads.
    /// Other messages do not count.
    async fn next_failures(rx: &mut mpsc::UnboundedReceiver<Msg>) -> Vec<(String, String)> {
        loop {
            match next(rx).await {
                Msg::AgentsFailed { failures } => {
                    let text = |(bead, error): (BeadId, String)| (bead.as_str().to_owned(), error);
                    return failures.into_iter().map(text).collect();
                }
                Msg::AgentStarted { view, .. } => panic!("started {}", view.session.name),
                _ => {}
            }
        }
    }

    #[tokio::test]
    async fn a_start_with_a_missing_agent_cli_fails_before_the_claim() {
        let dir = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap();
        let root = base.join("project");
        let workspace = root.join(".beads");
        std::fs::create_dir_all(&workspace).unwrap();
        let mut config = Config::default();
        for id in ["claude", "codex"] {
            config.agents.entry(id.to_owned()).or_default().command =
                Some(base.join(format!("no-{id}")).display().to_string());
        }
        let socket = format!("bdm-test-{}-exec", std::process::id());
        let tmux = beadmux_tmux::Tmux::new(socket.clone()).with_config_file("/dev/null");
        let options = beadmux_core::runtime::RuntimeOptions {
            tmux_socket: socket,
            bd: None,
            bdm_exe: PathBuf::from("/usr/local/bin/bdm"),
            project_root: root,
            workspace: workspace.clone(),
            monitor_interval: Duration::from_secs(1),
            gh: base.join("no-gh"),
            lock_program: Some(LockProgram::Bubblewrap(beadmux_testutil::fake_bwrap(&base))),
        };
        let paths = beadmux_core::Paths::new(base.join("config"), base.join("data"));
        let agents = beadmux_core::AgentRegistry::builtin().unwrap();
        let runtime =
            Runtime::open_with_tmux(paths.clone(), config.clone(), agents, options, tmux.clone())
                .await
                .unwrap();
        let client = Arc::new(FakeBeadsClient::with_beads(vec![bead("x-1", "One")]));
        let (tx, mut rx) = mpsc::unbounded_channel();
        let files = StateFiles::for_workspace(&paths, &workspace);
        let beads: Arc<dyn BeadsClient> = client.clone();
        let mut exec = Executor::start(beads, workspace, Some(runtime), &config, files, tx);
        let options = |agent: Option<&str>| StartOptions {
            size: (80, 24),
            worktree: Some(false),
            allow_more: false,
            agent: agent.map(str::to_owned),
            no_wrapper: false,
            branch: None,
            no_prompt: false,
            project_prompt: None,
            model: None,
            effort: None,
            caller: None,
            promotion: None,
            stage_confirmed: false,
            paths: None,
            no_earlier_work: false,
            unlock: false,
            slot: None,
            voyage: None,
            run: None,
        };
        let start = |agent: Option<&str>| Cmd::StartAgent {
            bead: BeadId::from("x-1"),
            title: "One".to_owned(),
            options: options(agent),
        };
        let codex_missing = "the Codex CLI is not installed: \
                             npm install -g @openai/codex, or brew install --cask codex";

        exec.run(start(None));
        assert_eq!(
            next_failure(&mut rx).await,
            (
                "x-1".to_owned(),
                "the Claude Code CLI is not installed: \
                 npm install -g @anthropic-ai/claude-code"
                    .to_owned()
            )
        );
        exec.run(start(Some("codex")));
        assert_eq!(
            next_failure(&mut rx).await,
            ("x-1".to_owned(), codex_missing.to_owned())
        );
        exec.run(start(Some("nope")));
        assert_eq!(
            next_failure(&mut rx).await,
            ("x-1".to_owned(), "unknown agent \"nope\"".to_owned())
        );
        exec.run(Cmd::StartProject {
            size: (80, 24),
            allow_more: false,
            agent: Some("codex".to_owned()),
            model: None,
            effort: None,
            unlock: false,
        });
        assert_eq!(
            next_failure(&mut rx).await,
            (PROJECT_ID.as_str().to_owned(), codex_missing.to_owned())
        );
        // The start of some beads has one check, and one message for all
        // beads.
        let starts = |ids: &[&str]| -> Vec<(BeadId, String)> {
            let start = |id: &&str| (BeadId::from(*id), "One".to_owned());
            ids.iter().map(start).collect()
        };
        exec.run(Cmd::StartAgents {
            beads: starts(&["x-1", "x-2"]),
            options: options(Some("codex")),
            values: HashMap::new(),
        });
        assert_eq!(
            next_failures(&mut rx).await,
            [
                ("x-1".to_owned(), codex_missing.to_owned()),
                ("x-2".to_owned(), codex_missing.to_owned())
            ]
        );
        assert_eq!(client.calls(FakeOp::Show), 0);
        assert_eq!(client.calls(FakeOp::Claim), 0);

        drop(exec);
        // The checks fail before a start, so the server normally does not
        // exist.
        let _ = tmux.kill_server().await;
    }

    #[tokio::test]
    async fn the_picked_beads_get_their_own_agents_with_the_confirmed_stage() {
        use crate::course_worker::tests::{config, runtime};

        let dir = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap();
        let config = config(&base);
        let runtime = runtime(&base, &config).await;
        let (paths, workspace) = (runtime.paths().clone(), runtime.options().workspace.clone());
        let beads = ["x-1", "x-2", "x-3"].map(|id| bead(id, "One"));
        let beads: Arc<dyn BeadsClient> = Arc::new(FakeBeadsClient::with_beads(beads.into()));
        let (tx, mut rx) = mpsc::unbounded_channel();
        let files = StateFiles::for_workspace(&paths, &workspace);
        let mut exec = Executor::start(beads, workspace, Some(runtime), &config, files, tx);
        let mut staged = bead("x-1", "One");
        staged.metadata = [("bdm_promote".to_owned(), "main".to_owned())].into();
        let values = config.promote.for_start([&staged]);
        exec.run(Cmd::StartAgents {
            beads: ["x-1", "x-2", "x-3"]
                .map(|id| (BeadId::from(id), "One".to_owned()))
                .into(),
            options: StartOptions {
                size: (80, 24),
                stage_confirmed: true,
                ..StartOptions::default()
            },
            values: HashMap::from([
                (BeadId::from("x-1"), values),
                (BeadId::from("x-3"), Err("no stage".to_owned())),
            ]),
        });
        let mut stages = HashMap::new();
        loop {
            match next(&mut rx).await {
                Msg::AgentStarted { view, .. } => {
                    let to = view.session.promotion.map(|found| found.to);
                    stages.insert(view.session.name, to);
                }
                Msg::AgentsFailed { failures } => {
                    assert_eq!(failures, [(BeadId::from("x-3"), "no stage".to_owned())]);
                    break;
                }
                _ => {}
            }
        }
        let expected = [
            ("bdm-x-1".to_owned(), Some("main".to_owned())),
            ("bdm-x-2".to_owned(), None),
        ];
        assert_eq!(stages, HashMap::from(expected));
    }

    #[tokio::test]
    async fn the_start_of_some_beads_sends_each_session_and_the_failures_in_one_message() {
        let starts = |ids: &[&str]| -> Vec<(BeadId, String)> {
            ids.iter()
                .map(|id| (BeadId::from(*id), format!("Title of {id}")))
                .collect()
        };
        // The start of `x-2` is complete. The other starts fail.
        let start = |bead: BeadId, title: String| async move {
            let started = match bead.as_str() {
                "x-2" => Ok(Msg::ActionDone(format!("started {bead}: {title}"))),
                id => Err(format!("no worktree for {id}")),
            };
            (bead, started)
        };
        let (tx, mut rx) = mpsc::unbounded_channel();
        start_each(starts(&["x-1", "x-2", "x-3"]), &tx, start).await;
        assert!(matches!(
            rx.try_recv(),
            Ok(Msg::ActionDone(text)) if text == "started x-2: Title of x-2"
        ));
        assert_eq!(
            next_failures(&mut rx).await,
            [
                ("x-1".to_owned(), "no worktree for x-1".to_owned()),
                ("x-3".to_owned(), "no worktree for x-3".to_owned())
            ]
        );
        assert!(rx.try_recv().is_err(), "no other message");

        // Without a failed start, there is no message for the failures.
        start_each(starts(&["x-2"]), &tx, start).await;
        assert!(matches!(rx.try_recv(), Ok(Msg::ActionDone(_))));
        assert!(rx.try_recv().is_err(), "no other message");
    }

    /// A `tmux` without a server: each session is exited.
    async fn runtime_without_sessions(
        base: &Path,
        workspace: &Path,
        paths: &beadmux_core::Paths,
    ) -> Runtime {
        let program = base.join("tmux");
        let script = "#!/bin/sh\n[ \"$1\" = -V ] && echo 'tmux 3.4' && exit 0\n\
                      echo 'no server running on /tmp/none' >&2\nexit 1\n";
        beadmux_testutil::write_executable(&program, script);
        let socket = format!("bdm-test-{}-exec-usage", std::process::id());
        let options = beadmux_core::runtime::RuntimeOptions {
            tmux_socket: socket.clone(),
            bd: None,
            bdm_exe: PathBuf::from("/usr/local/bin/bdm"),
            project_root: base.to_path_buf(),
            workspace: workspace.to_path_buf(),
            monitor_interval: Duration::from_secs(1),
            gh: base.join("no-gh"),
            lock_program: None,
        };
        let agents = beadmux_core::AgentRegistry::builtin().unwrap();
        let tmux = beadmux_tmux::Tmux::new(socket).with_binary(program);
        Runtime::open_with_tmux(paths.clone(), Config::default(), agents, options, tmux)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn only_a_success_names_the_feature_that_it_uses() {
        let dir = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap();
        let workspace = base.join(".beads");
        std::fs::create_dir_all(&workspace).unwrap();
        let paths = beadmux_core::Paths::new(base.join("config"), base.join("data"));
        let exited = beadmux_core::AgentStatus::Exited { code: Some(0) };
        let record = crate::tui::testutil::session("x-1", exited).session;
        let name = record.name.clone();
        beadmux_core::SessionStore::for_workspace(&paths, &workspace)
            .update(|records| records.push(record))
            .unwrap();
        let runtime = runtime_without_sessions(&base, &workspace, &paths).await;
        let beads: Arc<dyn BeadsClient> = Arc::new(FakeBeadsClient::with_beads(Vec::new()));
        let (tx, mut rx) = mpsc::unbounded_channel();
        let files = StateFiles::for_workspace(&paths, &workspace);
        let config = Config::default();
        let mut exec = Executor::start(beads, workspace, Some(runtime), &config, files, tx);
        let window = |command: &str| Cmd::OpenWindow {
            dir: base.clone(),
            label: "x".to_owned(),
            mode: crate::tui::WindowMode::Command(vec![command.to_owned()]),
        };
        let cases = [
            (
                Cmd::Rename {
                    target: RenameTarget::Session(name.clone()),
                    name: Some("A name".to_owned()),
                },
                Some(Feature::SessionRename),
            ),
            (window("true"), Some(Feature::TerminalWindow)),
            (window("bdm-no-such-program"), None),
            (Cmd::StopTerminal("bdmsh-none".to_owned()), None),
            (
                Cmd::ForgetSession(name.clone()),
                Some(Feature::SessionRemove),
            ),
            // The record is gone.
            (Cmd::ForgetSession(name.clone()), None),
            (Cmd::StopAgent(name), None),
        ];
        for (cmd, expected) in cases {
            let text = format!("{cmd:?}");
            exec.run(cmd);
            let used = loop {
                match next(&mut rx).await {
                    Msg::ActionUsed(feature, _) => break Some(feature),
                    Msg::ActionFailed(_) => break None,
                    Msg::ActionDone(_) => panic!("{text} gives no feature"),
                    _ => {}
                }
            };
            assert_eq!(used, expected, "{text}");
        }
    }

    #[tokio::test]
    async fn the_start_of_some_beads_without_tmux_fails_for_each_bead() {
        let dir = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap();
        let workspace = base.join("project").join(".beads");
        std::fs::create_dir_all(&workspace).unwrap();
        let config = Config::default();
        let paths = beadmux_core::Paths::new(base.join("config"), base.join("data"));
        let client = Arc::new(FakeBeadsClient::with_beads(vec![
            bead("x-1", "One"),
            bead("x-2", "Two"),
        ]));
        let (tx, mut rx) = mpsc::unbounded_channel();
        let files = StateFiles::for_workspace(&paths, &workspace);
        let beads: Arc<dyn BeadsClient> = client.clone();
        let mut exec = Executor::start(beads, workspace, None, &config, files, tx);
        exec.run(Cmd::StartAgents {
            beads: vec![
                (BeadId::from("x-1"), "One".to_owned()),
                (BeadId::from("x-2"), "Two".to_owned()),
            ],
            options: StartOptions::default(),
            values: HashMap::new(),
        });
        let error = "tmux is not available.".to_owned();
        assert_eq!(
            next_failures(&mut rx).await,
            [("x-1".to_owned(), error.clone()), ("x-2".to_owned(), error)]
        );
        assert_eq!(client.calls(FakeOp::Claim), 0);
    }

    #[tokio::test]
    async fn a_start_that_the_sandbox_refuses_fails_before_the_claim() {
        let dir = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap();
        let root = base.join("project");
        let workspace = root.join(".beads");
        std::fs::create_dir_all(&workspace).unwrap();
        let mut config = Config::default();
        for id in ["claude", "opencode"] {
            config.agents.entry(id.to_owned()).or_default().command =
                Some("/usr/bin/true".to_owned());
        }
        if let Some(claude) = config.agents.get_mut("claude") {
            claude.permission_mode = Some("bypassPermissions".to_owned());
        }
        let socket = format!("bdm-test-{}-exec-sandbox", std::process::id());
        let tmux = beadmux_tmux::Tmux::new(socket.clone()).with_config_file("/dev/null");
        let options = beadmux_core::runtime::RuntimeOptions {
            tmux_socket: socket,
            bd: None,
            bdm_exe: PathBuf::from("/usr/local/bin/bdm"),
            project_root: root,
            workspace: workspace.clone(),
            monitor_interval: Duration::from_secs(1),
            gh: base.join("no-gh"),
            lock_program: Some(LockProgram::Bubblewrap(beadmux_testutil::fake_bwrap(&base))),
        };
        let paths = beadmux_core::Paths::new(base.join("config"), base.join("data"));
        let agents = beadmux_core::AgentRegistry::builtin().unwrap();
        let runtime =
            Runtime::open_with_tmux(paths.clone(), config.clone(), agents, options, tmux.clone())
                .await
                .unwrap();
        let client = Arc::new(FakeBeadsClient::with_beads(vec![bead("x-1", "One")]));
        let (tx, mut rx) = mpsc::unbounded_channel();
        let files = StateFiles::for_workspace(&paths, &workspace);
        let beads: Arc<dyn BeadsClient> = client.clone();
        let mut exec = Executor::start(beads, workspace, Some(runtime), &config, files, tx);
        let start = |agent: Option<&str>| Cmd::StartAgent {
            bead: BeadId::from("x-1"),
            title: "One".to_owned(),
            options: StartOptions {
                size: (80, 24),
                worktree: Some(false),
                allow_more: false,
                agent: agent.map(str::to_owned),
                no_wrapper: false,
                branch: None,
                no_prompt: false,
                project_prompt: None,
                model: None,
                effort: None,
                caller: None,
                promotion: None,
                stage_confirmed: false,
                paths: None,
                no_earlier_work: false,
                unlock: false,
                slot: None,
                voyage: None,
                run: None,
            },
        };

        exec.run(start(None));
        let (bead, error) = next_failure(&mut rx).await;
        assert_eq!(bead, "x-1");
        assert!(
            error.starts_with("agents.claude.permission_mode = \"bypassPermissions\""),
            "{error}"
        );
        exec.run(start(Some("opencode")));
        let (_, error) = next_failure(&mut rx).await;
        assert!(
            error.starts_with("the OpenCode agent has no sandbox"),
            "{error}"
        );
        // An effort that the agent does not have fails there too, and also
        // for a review session and a project session.
        let effort = Some(EffortChoice::Level("huge".to_owned()));
        let mut unknown_effort = start(None);
        if let Cmd::StartAgent { options, .. } = &mut unknown_effort {
            options.effort = effort.clone();
        }
        let review = Cmd::StartReview {
            key: BeadId::from("#7"),
            bead: None,
            review: ReviewBrief::default(),
            options: StartOptions {
                effort: effort.clone(),
                ..StartOptions::default()
            },
        };
        let project = Cmd::StartProject {
            size: (80, 24),
            allow_more: false,
            agent: None,
            model: None,
            effort,
            unlock: false,
        };
        for (cmd, row) in [
            (unknown_effort, "x-1"),
            (review, "#7"),
            (project, PROJECT_ID.as_str()),
        ] {
            exec.run(cmd);
            let (bead, error) = next_failure(&mut rx).await;
            assert_eq!(bead, row);
            assert!(
                error.starts_with("the effort \"huge\" is not valid"),
                "{error}"
            );
        }
        // A model that is a flag fails in the same way.
        let mut flag = start(None);
        if let Cmd::StartAgent { options, .. } = &mut flag {
            options.model = Some(ModelChoice::Model("--yolo".to_owned()));
        }
        exec.run(flag);
        let (_, error) = next_failure(&mut rx).await;
        assert!(
            error.starts_with("the model \"--yolo\" is not valid"),
            "{error}"
        );
        assert_eq!(client.calls(FakeOp::Show), 0);
        assert_eq!(client.calls(FakeOp::Claim), 0);

        drop(exec);
        let _ = tmux.kill_server().await;
    }

    #[tokio::test]
    async fn beads_sync_loads_reloads_and_reports_errors() {
        let dir = tempfile::tempdir().unwrap();
        let marks = tempfile::tempdir().unwrap();
        let client = Arc::new(FakeBeadsClient::with_beads(vec![bead("x-1", "One")]));
        let (reload_tx, reload_rx) = mpsc::channel(1);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let config = sync_config(&marks);
        let task = tokio::spawn(beads_sync(
            client.clone(),
            dir.path().to_path_buf(),
            config.clone(),
            reload_rx,
            tx.clone(),
        ));
        assert!(matches!(next(&mut rx).await, Msg::BeadsLoaded(Ok(b)) if b.len() == 1));
        client.fail_next(FakeOp::ListAll, beadmux_beads::BeadsError::Closed);
        reload_tx.send(()).await.unwrap();
        assert!(matches!(
            next(&mut rx).await,
            Msg::BeadsLoaded(Err(beadmux_beads::BeadsError::Closed))
        ));
        reload_tx.send(()).await.unwrap();
        assert!(matches!(next(&mut rx).await, Msg::BeadsLoaded(Ok(_))));
        task.abort();

        let (_reload_tx, reload_rx) = mpsc::channel(1);
        let missing = dir.path().join("missing");
        let task = tokio::spawn(beads_sync(client, missing, config, reload_rx, tx));
        assert!(matches!(next(&mut rx).await, Msg::Notice(text) if text.contains("timer")));
        assert!(matches!(next(&mut rx).await, Msg::BeadsLoaded(Ok(_))));
        task.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn server_changes_without_file_events_reload_every_two_seconds() {
        let dir = tempfile::tempdir().unwrap();
        let marks = tempfile::tempdir().unwrap();
        let workspace = dir.path();
        std::fs::write(workspace.join("metadata.json"), r#"{"dolt_mode":"server"}"#).unwrap();
        let client = Arc::new(FakeBeadsClient::with_beads(Vec::new()));
        let (_reload_tx, reload_rx) = mpsc::channel(1);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let config = SyncConfig {
            watch: Config::default().beads.watch_config(workspace),
            journal: false,
            ..sync_config(&marks)
        };
        let task = tokio::spawn(beads_sync(
            client.clone(),
            workspace.to_path_buf(),
            config,
            reload_rx,
            tx,
        ));
        assert!(matches!(next(&mut rx).await, Msg::BeadsLoaded(Ok(b)) if b.is_empty()));
        for title in ["One", "Two"] {
            let start = tokio::time::Instant::now();
            client.set_beads(vec![bead("x-1", title)]);
            assert!(matches!(next(&mut rx).await, Msg::BeadsLoaded(Ok(b)) if b[0].title == title));
            assert_eq!(start.elapsed(), Duration::from_secs(2));
        }
        task.abort();
    }

    /// The settings of BeadsSync with the journal, without the fallback timer,
    /// and with the mark file in `marks`.
    fn sync_config(marks: &tempfile::TempDir) -> SyncConfig {
        SyncConfig {
            watch: WatchConfig {
                fallback: None,
                ..WatchConfig::default()
            },
            journal: true,
            mark: JournalMarkFile::new(marks.path().join("journal.json")),
        }
    }

    fn journal_record(seq: u64, id: &str) -> JournalRecord {
        JournalRecord {
            seq,
            ts: "2026-12-04T22:18:54Z".to_owned(),
            op: "update".to_owned(),
            issue_id: BeadId::from(id),
        }
    }

    fn record(seq: u64, id: &str) -> JournalEvent {
        JournalEvent::Record(journal_record(seq, id))
    }

    /// A `sync_loop` with a journal, and the ends of its channels.
    struct JournalSync {
        client: Arc<FakeBeadsClient>,
        journal: mpsc::UnboundedSender<JournalEvent>,
        signals: mpsc::Sender<ReloadReason>,
        rx: mpsc::UnboundedReceiver<Msg>,
        task: JoinHandle<()>,
        _reload: mpsc::Sender<()>,
        _marks: tempfile::TempDir,
    }

    fn journal_sync(beads: Vec<beadmux_beads::Bead>) -> JournalSync {
        let client = Arc::new(FakeBeadsClient::with_beads(beads));
        let journal = client.journal();
        let (signals, signal_rx) = mpsc::channel(4);
        let (reload, reload_rx) = mpsc::channel(1);
        let (tx, rx) = mpsc::unbounded_channel();
        let marks = tempfile::tempdir().unwrap();
        let mark = sync_config(&marks).mark;
        let follow = Some(client.follow_journal(None));
        let task = tokio::spawn(sync_loop(
            client.clone(),
            signal_rx,
            follow,
            mark,
            reload_rx,
            tx,
        ));
        JournalSync {
            client,
            journal,
            signals,
            rx,
            task,
            _reload: reload,
            _marks: marks,
        }
    }

    async fn no_message(rx: &mut mpsc::UnboundedReceiver<Msg>, wait: Duration) {
        let more = tokio::time::timeout(wait, rx.recv()).await;
        assert!(more.is_err(), "unexpected message {more:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_journal_record_loads_only_its_bead() {
        let JournalSync {
            client,
            journal,
            signals,
            mut rx,
            task,
            _reload,
            _marks,
        } = journal_sync(vec![bead("x-1", "One"), bead("x-2", "Two")]);
        assert!(matches!(next(&mut rx).await, Msg::BeadsLoaded(Ok(b)) if b.len() == 2));

        client.set_beads(vec![bead("x-1", "One"), bead("x-2", "Two again")]);
        journal.send(record(7, "x-2")).unwrap();
        journal.send(record(8, "x-2")).unwrap();
        let Msg::BeadsChanged(changes) = next(&mut rx).await else {
            panic!("expected the changed beads");
        };
        assert_eq!(changes.ids, vec![BeadId::from("x-2")]);
        assert_eq!(changes.beads, vec![bead("x-2", "Two again")]);
        assert_eq!(client.list_some_calls(), vec![vec![BeadId::from("x-2")]]);

        // The file change of the same write: the record explains it.
        signals.send(ReloadReason::FilesChanged).await.unwrap();
        no_message(&mut rx, JOURNAL_GRACE * 2).await;
        assert_eq!(client.calls(FakeOp::ListAll), 1);

        // A deleted bead is not in the result of `list_some`.
        client.set_beads(vec![bead("x-1", "One")]);
        journal.send(record(9, "x-2")).unwrap();
        let Msg::BeadsChanged(changes) = next(&mut rx).await else {
            panic!("expected the changed beads");
        };
        assert_eq!(changes.ids, vec![BeadId::from("x-2")]);
        assert!(changes.beads.is_empty());
        assert_eq!(client.calls(FakeOp::ListAll), 1);
        task.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn a_file_change_without_a_record_loads_all_beads() {
        let JournalSync {
            client,
            journal,
            signals,
            mut rx,
            task,
            _reload,
            _marks,
        } = journal_sync(vec![bead("x-1", "One")]);
        assert!(matches!(next(&mut rx).await, Msg::BeadsLoaded(Ok(_))));

        // A Dolt pull changes the files, but gives no journal record.
        let start = tokio::time::Instant::now();
        signals.send(ReloadReason::FilesChanged).await.unwrap();
        assert!(matches!(next(&mut rx).await, Msg::BeadsLoaded(Ok(_))));
        assert!(start.elapsed() >= JOURNAL_GRACE);
        assert_eq!(client.calls(FakeOp::ListAll), 2);

        // An old record does not explain a new change.
        journal.send(record(1, "x-1")).unwrap();
        assert!(matches!(next(&mut rx).await, Msg::BeadsChanged(_)));
        tokio::time::sleep(JOURNAL_GRACE * 2).await;
        signals.send(ReloadReason::FilesChanged).await.unwrap();
        assert!(matches!(next(&mut rx).await, Msg::BeadsLoaded(Ok(_))));

        // The fallback timer and a reload request load all beads at once.
        signals.send(ReloadReason::Fallback).await.unwrap();
        assert!(matches!(next(&mut rx).await, Msg::BeadsLoaded(Ok(_))));
        assert_eq!(client.calls(FakeOp::ListAll), 4);
        task.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn a_gap_many_records_or_a_failed_load_load_all_beads() {
        let beads: Vec<_> = (0..60).map(|i| bead(&format!("x-{i}"), "B")).collect();
        let JournalSync {
            client,
            journal,
            signals,
            mut rx,
            task,
            _reload,
            _marks,
        } = journal_sync(beads);
        assert!(matches!(next(&mut rx).await, Msg::BeadsLoaded(Ok(_))));

        journal.send(JournalEvent::Gap).unwrap();
        assert!(matches!(next(&mut rx).await, Msg::BeadsLoaded(Ok(_))));

        // A full load also covers a file change that waits for its check.
        signals.send(ReloadReason::FilesChanged).await.unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;
        journal.send(JournalEvent::Gap).unwrap();
        assert!(matches!(next(&mut rx).await, Msg::BeadsLoaded(Ok(_))));
        no_message(&mut rx, JOURNAL_GRACE * 2).await;

        for i in 0..=MAX_BEAD_RELOAD {
            journal.send(record(i as u64, &format!("x-{i}"))).unwrap();
        }
        assert!(matches!(next(&mut rx).await, Msg::BeadsLoaded(Ok(_))));
        assert!(client.list_some_calls().is_empty());

        client.fail_next(FakeOp::ListSome, beadmux_beads::BeadsError::Closed);
        journal.send(record(100, "x-1")).unwrap();
        assert!(matches!(
            next(&mut rx).await,
            Msg::BeadsLoaded(Err(beadmux_beads::BeadsError::Closed))
        ));
        // Without a good snapshot, the next record loads all beads.
        journal.send(record(101, "x-1")).unwrap();
        assert!(matches!(next(&mut rx).await, Msg::BeadsLoaded(Ok(_))));
        assert_eq!(client.calls(FakeOp::ListAll), 5);
        task.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn after_the_journal_stops_a_file_change_loads_all_beads() {
        let JournalSync {
            client,
            journal,
            signals,
            mut rx,
            task,
            _reload,
            _marks,
        } = journal_sync(vec![bead("x-1", "One")]);
        assert!(matches!(next(&mut rx).await, Msg::BeadsLoaded(Ok(_))));
        journal
            .send(JournalEvent::Stopped(JournalStop::Failed(
                "boom".to_owned(),
            )))
            .unwrap();
        assert!(matches!(next(&mut rx).await, Msg::Notice(text) if text.contains("boom")));
        let start = tokio::time::Instant::now();
        signals.send(ReloadReason::FilesChanged).await.unwrap();
        assert!(matches!(next(&mut rx).await, Msg::BeadsLoaded(Ok(_))));
        assert!(start.elapsed() < JOURNAL_GRACE, "no wait for a record");
        assert_eq!(client.calls(FakeOp::ListAll), 2);
        task.abort();
    }

    #[tokio::test]
    async fn the_follow_starts_after_the_saved_record_and_a_load_saves_the_last_record() {
        let workspace = tempfile::tempdir().unwrap();
        let marks = tempfile::tempdir().unwrap();
        let config = sync_config(&marks);
        let mark = config.mark.clone();
        mark.save(&journal_record(5, "x-1")).unwrap();
        let client = Arc::new(FakeBeadsClient::with_beads(vec![bead("x-1", "One")]));
        let journal = client.journal();
        let (_reload_tx, reload_rx) = mpsc::channel(1);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let task = tokio::spawn(beads_sync(
            client.clone(),
            workspace.path().to_path_buf(),
            config,
            reload_rx,
            tx,
        ));
        assert!(matches!(next(&mut rx).await, Msg::BeadsLoaded(Ok(_))));
        assert_eq!(client.follow_calls(), [Some(journal_record(5, "x-1"))]);
        assert_eq!(mark.load(), Some(journal_record(5, "x-1")));

        journal.send(record(6, "x-1")).unwrap();
        journal.send(record(7, "x-2")).unwrap();
        assert!(matches!(next(&mut rx).await, Msg::BeadsChanged(_)));
        assert_eq!(mark.load(), Some(journal_record(7, "x-2")));

        // A full load also saves the last record.
        journal.send(record(8, "x-1")).unwrap();
        journal.send(JournalEvent::Gap).unwrap();
        while !matches!(next(&mut rx).await, Msg::BeadsLoaded(Ok(_))) {}
        assert_eq!(mark.load(), Some(journal_record(8, "x-1")));
        task.abort();
    }

    #[tokio::test]
    async fn without_the_journal_setting_no_follow_starts() {
        let workspace = tempfile::tempdir().unwrap();
        let marks = tempfile::tempdir().unwrap();
        let config = SyncConfig {
            journal: false,
            ..sync_config(&marks)
        };
        config.mark.save(&journal_record(5, "x-1")).unwrap();
        let client = Arc::new(FakeBeadsClient::with_beads(vec![bead("x-1", "One")]));
        let (_reload_tx, reload_rx) = mpsc::channel(1);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let task = tokio::spawn(beads_sync(
            client.clone(),
            workspace.path().to_path_buf(),
            config,
            reload_rx,
            tx,
        ));
        assert!(matches!(next(&mut rx).await, Msg::BeadsLoaded(Ok(_))));
        assert!(client.follow_calls().is_empty());
        task.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn a_client_without_a_journal_reloads_as_before() {
        let client = Arc::new(FakeBeadsClient::with_beads(vec![bead("x-1", "One")]));
        let (signal_tx, signal_rx) = mpsc::channel(4);
        let (_reload_tx, reload_rx) = mpsc::channel(1);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let marks = tempfile::tempdir().unwrap();
        // The fake has no journal: it reports `Unsupported`, with no notice.
        let journal = Some(client.follow_journal(None));
        let task = tokio::spawn(sync_loop(
            client.clone(),
            signal_rx,
            journal,
            sync_config(&marks).mark,
            reload_rx,
            tx,
        ));
        assert!(matches!(next(&mut rx).await, Msg::BeadsLoaded(Ok(_))));
        tokio::task::yield_now().await;
        let start = tokio::time::Instant::now();
        signal_tx.send(ReloadReason::FilesChanged).await.unwrap();
        assert!(matches!(next(&mut rx).await, Msg::BeadsLoaded(Ok(_))));
        assert!(start.elapsed() < JOURNAL_GRACE);
        task.abort();
    }

    /// The contract tests with the real `bd` run only when
    /// `BDM_CONTRACT_TESTS=1`.
    fn contract_tests() -> bool {
        std::env::var("BDM_CONTRACT_TESTS").as_deref() == Ok("1")
    }

    /// Runs the real `bd` in `dir`, with the workspace `dir/.beads`.
    fn run_bd(dir: &std::path::Path, args: &[&str]) -> String {
        let out = std::process::Command::new("bd")
            .args(args)
            .env("BEADS_DIR", dir.join(".beads"))
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "bd {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    fn bd_create(dir: &std::path::Path, title: &str) -> BeadId {
        let made: serde_json::Value =
            serde_json::from_str(&run_bd(dir, &["create", title, "--json"])).unwrap();
        BeadId::from(made["id"].as_str().unwrap())
    }

    /// The ends of the channels of a `beads_sync` task.
    type RealSync = (
        mpsc::UnboundedReceiver<Msg>,
        JoinHandle<()>,
        mpsc::Sender<()>,
    );

    /// The mark file of [`start_real_sync`]: in `dir`, outside the workspace.
    fn real_mark(dir: &std::path::Path) -> JournalMarkFile {
        JournalMarkFile::new(dir.join("journal.json"))
    }

    /// Starts `beads_sync` with the real `bd` on the workspace in `dir`, with
    /// the journal follow and without the fallback timer.
    fn start_real_sync(dir: &std::path::Path) -> RealSync {
        let beads_dir = dir.join(".beads");
        let client = Arc::new(beadmux_beads::BdCli::new(beadmux_beads::BdCliConfig {
            beads_dir: Some(beads_dir.clone()),
            working_dir: Some(dir.to_path_buf()),
            timeout: Duration::from_secs(120),
            ..beadmux_beads::BdCliConfig::default()
        }));
        let (reload_tx, reload_rx) = mpsc::channel(1);
        let (tx, rx) = mpsc::unbounded_channel();
        let config = SyncConfig {
            watch: WatchConfig {
                fallback: None,
                ..WatchConfig::default()
            },
            journal: true,
            mark: real_mark(dir),
        };
        let task = tokio::spawn(beads_sync(client, beads_dir, config, reload_rx, tx));
        (rx, task, reload_tx)
    }

    /// Runs [`start_real_sync`]. Waits for the first snapshot of `count`
    /// beads and for the beads of the kept records.
    async fn real_sync(dir: &std::path::Path, count: usize) -> RealSync {
        let (mut rx, task, reload_tx) = start_real_sync(dir);
        let first = tokio::time::timeout(Duration::from_secs(120), rx.recv()).await;
        assert!(
            matches!(&first, Ok(Some(Msg::BeadsLoaded(Ok(b)))) if b.len() == count),
            "{first:?}"
        );
        while let Ok(Some(msg)) = tokio::time::timeout(Duration::from_secs(5), rx.recv()).await {
            assert!(matches!(msg, Msg::BeadsChanged(_)), "{msg:?}");
        }
        (rx, task, reload_tx)
    }

    #[tokio::test]
    async fn real_bd_update_loads_only_its_bead() {
        if !contract_tests() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        run_bd(dir, &["init", "--quiet", "--stealth", "--skip-agents"]);
        run_bd(dir, &["config", "set", "events-journal", "true"]);
        let one = bd_create(dir, "One");
        bd_create(dir, "Two");
        let (mut rx, task, _reload) = real_sync(dir, 2).await;

        run_bd(dir, &["update", one.as_str(), "--title", "Changed"]);
        let msg = tokio::time::timeout(Duration::from_secs(60), rx.recv()).await;
        let Ok(Some(Msg::BeadsChanged(changes))) = msg else {
            panic!("expected the changed bead, not {msg:?}");
        };
        assert_eq!(changes.ids, [one]);
        assert_eq!(changes.beads.len(), 1);
        assert_eq!(changes.beads[0].title, "Changed");
        // The record explains the file change, so no full reload follows.
        let more = tokio::time::timeout(JOURNAL_GRACE * 3, rx.recv()).await;
        assert!(more.is_err(), "unexpected message {more:?}");
        task.abort();
    }

    /// The second start follows the journal after the last record of the
    /// first start. Thus it gets only the record of the change between the
    /// two starts.
    #[tokio::test]
    async fn real_bd_second_start_follows_after_the_saved_record() {
        if !contract_tests() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        run_bd(dir, &["init", "--quiet", "--stealth", "--skip-agents"]);
        run_bd(dir, &["config", "set", "events-journal", "true"]);
        let one = bd_create(dir, "One");
        let two = bd_create(dir, "Two");
        let (_rx, task, _reload) = real_sync(dir, 2).await;
        task.abort();
        let saved = real_mark(dir).load().expect("a saved record");
        assert_eq!((saved.op.as_str(), &saved.issue_id), ("create", &two));

        run_bd(dir, &["update", one.as_str(), "--title", "Changed"]);
        let (mut rx, task, _reload) = start_real_sync(dir);
        let first = tokio::time::timeout(Duration::from_secs(120), rx.recv()).await;
        assert!(
            matches!(&first, Ok(Some(Msg::BeadsLoaded(Ok(b)))) if b.len() == 2),
            "{first:?}"
        );
        let msg = tokio::time::timeout(Duration::from_secs(60), rx.recv()).await;
        let Ok(Some(Msg::BeadsChanged(changes))) = msg else {
            panic!("expected the changed bead, not {msg:?}");
        };
        assert_eq!(changes.ids, [one], "only the record after the saved one");
        let saved = real_mark(dir).load().expect("a saved record");
        assert_eq!(saved.op, "update");
        task.abort();
    }

    /// A Dolt pull changes the files of the workspace, but gives no journal
    /// record. Thus `BeadsSync` loads all beads.
    #[tokio::test]
    async fn real_bd_pull_loads_all_beads() {
        if !contract_tests() {
            return;
        }
        let root = tempfile::tempdir().unwrap();
        let [a, b, remote] = ["a", "b", "remote"].map(|name| root.path().join(name));
        for dir in [&a, &b, &remote] {
            std::fs::create_dir(dir).unwrap();
        }
        let url = format!("file://{}", remote.display());
        run_bd(&a, &["init", "--quiet", "--stealth", "--skip-agents"]);
        let id = bd_create(&a, "Pulled");
        run_bd(&a, &["dolt", "remote", "add", "origin", &url]);
        run_bd(&a, &["dolt", "push"]);
        run_bd(
            &b,
            &[
                "init",
                "--quiet",
                "--stealth",
                "--skip-agents",
                "--remote",
                &url,
            ],
        );
        run_bd(&b, &["config", "set", "events-journal", "true"]);
        let (mut rx, task, _reload) = real_sync(&b, 1).await;

        run_bd(&a, &["update", id.as_str(), "--title", "Changed in a"]);
        run_bd(&a, &["dolt", "push"]);
        let pull = std::time::Instant::now();
        run_bd(&b, &["dolt", "pull"]);
        let msg = tokio::time::timeout(Duration::from_secs(60), rx.recv()).await;
        let Ok(Some(Msg::BeadsLoaded(Ok(beads)))) = msg else {
            panic!("expected a full load, not {msg:?}");
        };
        assert!(
            pull.elapsed() >= JOURNAL_GRACE,
            "the load waits for a record"
        );
        assert_eq!(beads.len(), 1);
        assert_eq!(
            (&beads[0].id, beads[0].title.as_str()),
            (&id, "Changed in a")
        );
        task.abort();
    }

    /// Records the batches. Each delivery uses a permit of `gate`, so that
    /// more inputs can wait in the queue.
    #[derive(Clone)]
    struct RecordingSink {
        batches: Arc<std::sync::Mutex<Vec<Batch>>>,
        started: Arc<Notify>,
        gate: Arc<tokio::sync::Semaphore>,
    }

    impl InputSink for RecordingSink {
        async fn deliver(&self, name: &str, batch: Batch) -> Result<(), String> {
            assert_eq!(name, "bdm-x");
            self.started.notify_one();
            // Each delivery uses one permit.
            self.gate
                .acquire()
                .await
                .map_err(|e| e.to_string())?
                .forget();
            let failed = batch == Batch::Text("bad".into());
            self.batches.lock().unwrap().push(batch);
            if failed {
                Err("no such session".to_owned())
            } else {
                Ok(())
            }
        }
    }

    fn text(s: &str) -> AgentInput {
        AgentInput::Text(s.to_owned())
    }

    fn key(s: &str) -> AgentInput {
        AgentInput::Key(s.to_owned())
    }

    // The test runtime has one thread: the queue task runs only when the
    // test waits.
    #[tokio::test]
    async fn input_queue_sends_batches_in_order() {
        let sink = RecordingSink {
            batches: Arc::default(),
            started: Arc::new(Notify::new()),
            gate: Arc::new(tokio::sync::Semaphore::new(0)),
        };
        let (input_tx, input_rx) = mpsc::unbounded_channel();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let capture_now = Arc::new(Notify::new());
        let task = tokio::spawn(input_queue(
            sink.clone(),
            "bdm-x".to_owned(),
            input_rx,
            Arc::clone(&capture_now),
            tx,
        ));
        input_tx.send(text("h")).unwrap();
        sink.started.notified().await;
        // The first delivery waits at the gate. The next inputs wait in the
        // queue and become the batches of the next round.
        for input in [
            text("e"),
            text("y;"),
            key("BSpace"),
            key("Enter"),
            AgentInput::Paste("a\nb".to_owned()),
            AgentInput::Paste("c".to_owned()),
            key("BTab"),
            text("!"),
        ] {
            input_tx.send(input).unwrap();
        }
        sink.gate.add_permits(1);
        capture_now.notified().await;
        assert_eq!(*sink.batches.lock().unwrap(), [Batch::Text("h".into())]);
        sink.gate.add_permits(100);
        capture_now.notified().await;
        assert_eq!(
            *sink.batches.lock().unwrap(),
            [
                Batch::Text("h".into()),
                Batch::Text("ey;".into()),
                Batch::Keys(vec!["BSpace".into(), "Enter".into()]),
                Batch::Paste("a\nb".into()),
                Batch::Paste("c".into()),
                Batch::Keys(vec!["BTab".into()]),
                Batch::Text("!".into()),
            ]
        );

        // An error drops the rest of the round and reports the error.
        sink.batches.lock().unwrap().clear();
        for input in [text("bad"), key("Enter")] {
            input_tx.send(input).unwrap();
        }
        match next(&mut rx).await {
            Msg::InputFailed { name, error } => {
                assert_eq!(name, "bdm-x");
                assert_eq!(error, "no such session");
            }
            other => panic!("unexpected message: {other:?}"),
        }
        capture_now.notified().await;
        input_tx.send(text("ok")).unwrap();
        capture_now.notified().await;
        assert_eq!(
            *sink.batches.lock().unwrap(),
            [Batch::Text("bad".into()), Batch::Text("ok".into())]
        );
        task.abort();
    }

    async fn first_status(client: &FakeBeadsClient) -> Option<BeadStatus> {
        let beads = client.list_all().await.ok()?;
        beads.first().map(|b| b.status)
    }

    #[tokio::test]
    async fn bead_actions_change_the_beads_through_the_client() {
        let client = FakeBeadsClient::with_beads(vec![bead("x-1", "One")]);
        let id = BeadId::from("x-1");
        let msg = bead_action(&client, BeadAction::Claim(id.clone().into())).await;
        assert!(matches!(
            msg,
            Msg::BeadActionDone(BeadAction::Claim(_), Ok(()))
        ));
        assert_eq!(client.calls(FakeOp::Claim), 1);
        assert_eq!(first_status(&client).await, Some(BeadStatus::InProgress));

        let blocked = BeadAction::SetStatus(id.clone().into(), BeadStatus::Blocked);
        bead_action(&client, blocked).await;
        assert_eq!(first_status(&client).await, Some(BeadStatus::Blocked));
        let close = BeadAction::Close {
            beads: id.clone().into(),
            reason: "Done".to_owned(),
        };
        bead_action(&client, close).await;
        assert_eq!(first_status(&client).await, Some(BeadStatus::Closed));
        bead_action(&client, BeadAction::Reopen(id.clone().into())).await;
        assert_eq!(first_status(&client).await, Some(BeadStatus::Open));
        let edit = BeadAction::Edit {
            bead: id.clone(),
            edit: Box::new(BeadEdit {
                title: Some("Uno".to_owned()),
                ..BeadEdit::default()
            }),
        };
        bead_action(&client, edit).await;
        let beads = client.list_all().await.unwrap_or_default();
        assert_eq!(beads.first().map(|b| b.title.as_str()), Some("Uno"));
        assert_eq!(client.calls(FakeOp::Edit), 1);

        client.fail_next(FakeOp::Claim, beadmux_beads::BeadsError::Closed);
        match bead_action(&client, BeadAction::Claim(id.into())).await {
            Msg::BeadActionDone(BeadAction::Claim(_), Err(error)) => assert!(!error.is_empty()),
            other => panic!("unexpected message: {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_bead_action_on_picked_beads_is_one_call_of_the_client() {
        let client = FakeBeadsClient::with_beads(vec![bead("x-1", "One"), bead("x-2", "Two")]);
        let picked = |ids: &[&str]| crate::tui::app::BeadTarget::Picked {
            ids: ids.iter().map(|id| BeadId::from(*id)).collect(),
            skipped: 0,
        };
        let statuses = || async {
            let beads = client.list_all().await.unwrap_or_default();
            beads.iter().map(|b| b.status).collect::<Vec<_>>()
        };
        let both = picked(&["x-1", "x-2"]);

        bead_action(&client, BeadAction::Claim(both.clone())).await;
        assert_eq!(statuses().await, [BeadStatus::InProgress; 2]);
        let blocked = BeadAction::SetStatus(both.clone(), BeadStatus::Blocked);
        bead_action(&client, blocked).await;
        assert_eq!(statuses().await, [BeadStatus::Blocked; 2]);
        let close = BeadAction::Close {
            beads: both.clone(),
            reason: "Done".to_owned(),
        };
        bead_action(&client, close).await;
        assert_eq!(statuses().await, [BeadStatus::Closed; 2]);
        let msg = bead_action(&client, BeadAction::Reopen(both)).await;
        assert!(matches!(msg, Msg::BeadActionDone(_, Ok(()))));
        assert_eq!(statuses().await, [BeadStatus::Open; 2]);
        for op in [
            FakeOp::Claim,
            FakeOp::SetStatus,
            FakeOp::Close,
            FakeOp::Reopen,
        ] {
            assert_eq!(client.calls(op), 1, "{op:?}");
        }

        // One bead fails: the error names it, and the other bead changes.
        let close = BeadAction::Close {
            beads: picked(&["x-1", "x-nope"]),
            reason: String::new(),
        };
        match bead_action(&client, close).await {
            Msg::BeadActionDone(_, Err(error)) => assert!(error.contains("x-nope"), "{error}"),
            other => panic!("unexpected message: {other:?}"),
        }
        assert_eq!(statuses().await, [BeadStatus::Closed, BeadStatus::Open]);
    }

    #[tokio::test]
    async fn create_bead_adds_a_bead_through_the_client() {
        let client = FakeBeadsClient::with_beads(vec![bead("fake-1", "One")]);
        let mut new = NewBead::task("Two");
        new.parent = Some(BeadId::from("fake-1"));
        match create_bead(&client, new.clone()).await {
            Msg::BeadCreated(sent, Ok(id)) => {
                assert_eq!(sent, new);
                assert_eq!(id, BeadId::from("fake-1.1"));
            }
            other => panic!("unexpected message: {other:?}"),
        }
        assert_eq!(client.list_all().await.map(|b| b.len()), Ok(2));

        new.parent = Some(BeadId::from("nope"));
        match create_bead(&client, new).await {
            Msg::BeadCreated(_, Err(error)) => assert!(error.contains("nope"), "{error}"),
            other => panic!("unexpected message: {other:?}"),
        }
    }

    #[tokio::test]
    async fn the_diff_filter_gives_styled_lines_for_each_file() {
        let files = Arc::new(diff::split(
            "diff --git a/a.rs b/a.rs\n@@ -1 +1 @@\n-a\n+b\ndiff --git a/b.rs b/b.rs\n@@ -1 +1 @@\n-c\n+d\n",
        ));
        let dir = std::env::temp_dir();
        let color = ["printf", "\\033[32m{width} columns\\033[0m\\nplain\\n"].map(str::to_owned);
        let rendered = render_diff(Arc::new(color.to_vec()), dir.clone(), 80, files.clone())
            .await
            .unwrap();
        assert_eq!(rendered.len(), 2);
        let lines = rendered[1].as_ref().unwrap();
        assert_eq!(lines[0].spans[0].content, "80 columns");
        assert_eq!(
            lines[0].spans[0].style.fg,
            Some(ratatui::style::Color::Green)
        );
        assert_eq!(lines[1].spans[0].content, "plain");

        let failing = Arc::new(vec!["false".to_owned()]);
        let rendered = render_diff(failing, dir.clone(), 80, files.clone())
            .await
            .unwrap();
        assert_eq!(rendered, [None, None], "the view uses plain colors");

        let missing = Arc::new(vec!["bdm-no-such-filter".to_owned()]);
        let result = render_diff(missing, dir, 80, files).await;
        assert_eq!(result, Err("bdm-no-such-filter".to_owned()));
    }

    #[tokio::test]
    async fn detail_loader_debounces_requests() {
        let client = Arc::new(FakeBeadsClient::with_beads(vec![
            bead("x-1", "One"),
            bead("x-2", "Two"),
        ]));
        let (req_tx, req_rx) = mpsc::unbounded_channel();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let task = tokio::spawn(detail_loader(client.clone(), req_rx, tx));
        req_tx.send(BeadId::from("x-1")).ok();
        req_tx.send(BeadId::from("x-2")).ok();
        let msg = rx.recv().await;
        match msg {
            Some(Msg::DetailLoaded(id, Ok(loaded))) => {
                assert_eq!(id, BeadId::from("x-2"));
                assert_eq!(loaded.detail.title, "Two");
                assert_eq!(loaded.comments, Ok(Vec::new()));
            }
            other => panic!("unexpected message: {other:?}"),
        }
        assert_eq!(client.calls(FakeOp::Show), 1);
        task.abort();
    }
}

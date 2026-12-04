//! The executor: it runs the commands of `update` and owns the background
//! tasks (ARCHITECTURE 4). Each task sends messages through one channel.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ansi_to_tui::IntoText;
use bdd_beads::{BeadId, BeadsClient, NewBead, WatchConfig, WorkspaceWatcher};
use bdd_core::runtime::{CaptureRequest, PaneCursor, Runtime, SessionView};
use bdd_core::{Config, UiStateFile};
use ratatui::text::Text;
use tokio::sync::{Notify, mpsc, watch};
use tokio::task::JoinHandle;

use super::app::{BeadAction, Cmd, LoadedDetail, Msg, PROJECT_ID, StreamTarget};
use super::input::{AgentInput, Batch, batches};
use crate::brief;

/// The wait after the last selection change before the details load.
const DETAIL_DEBOUNCE: Duration = Duration::from_millis(150);

pub type MsgSender = mpsc::UnboundedSender<Msg>;

/// Runs commands and owns the background tasks. Dropping it stops them.
pub struct Executor {
    beads: Arc<dyn BeadsClient>,
    runtime: Option<Runtime>,
    ui_state: UiStateFile,
    tx: MsgSender,
    reload: mpsc::Sender<()>,
    detail: mpsc::UnboundedSender<BeadId>,
    stream: watch::Sender<Option<StreamTarget>>,
    /// Asks the pane stream for a capture now, for example after input.
    capture_now: Arc<Notify>,
    /// One input queue per session, for the live focus.
    inputs: HashMap<String, InputQueue>,
    tasks: Vec<JoinHandle<()>>,
}

/// The input queue of one session: one task sends the inputs in order.
struct InputQueue {
    tx: mpsc::UnboundedSender<AgentInput>,
    task: JoinHandle<()>,
}

impl Executor {
    /// Starts the BeadsSync, DetailLoader, Sessions and PaneStream tasks.
    pub fn start(
        beads: Arc<dyn BeadsClient>,
        workspace: PathBuf,
        runtime: Option<Runtime>,
        config: &Config,
        ui_state: UiStateFile,
        tx: MsgSender,
    ) -> Self {
        let (reload, reload_rx) = mpsc::channel(1);
        let (detail, detail_rx) = mpsc::unbounded_channel();
        let (stream, stream_rx) = watch::channel(None);
        let watch_config = WatchConfig {
            fallback: (config.beads.reload_interval_secs > 0)
                .then(|| Duration::from_secs(config.beads.reload_interval_secs)),
            ..WatchConfig::default()
        };
        let mut tasks = vec![
            tokio::spawn(beads_sync(
                Arc::clone(&beads),
                workspace,
                watch_config,
                reload_rx,
                tx.clone(),
            )),
            tokio::spawn(detail_loader(Arc::clone(&beads), detail_rx, tx.clone())),
        ];
        let capture_now = Arc::new(Notify::new());
        if let Some(runtime) = &runtime {
            tasks.push(tokio::spawn(forward_sessions(
                runtime.sessions(),
                tx.clone(),
            )));
            let intervals = Intervals {
                normal: Duration::from_millis(config.ui.capture_interval_ms.max(20)),
                focused: Duration::from_millis(config.ui.focus_capture_interval_ms.max(10)),
            };
            tasks.push(tokio::spawn(pane_stream(
                runtime.clone(),
                intervals,
                stream_rx,
                Arc::clone(&capture_now),
                tx.clone(),
            )));
        }
        Self {
            beads,
            runtime,
            ui_state,
            tx,
            reload,
            detail,
            stream,
            capture_now,
            inputs: HashMap::new(),
            tasks,
        }
    }

    /// Runs one command in the background. The main loop handles `Quit`,
    /// `Bell` and `Attach`, because they need the terminal.
    pub fn run(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::Quit | Cmd::Bell | Cmd::Attach(_) => {}
            Cmd::ReloadBeads => {
                // A full channel already holds a reload request.
                let _ = self.reload.try_send(());
            }
            Cmd::LoadDetail(id) => {
                let _ = self.detail.send(id);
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
                let beads = Arc::clone(&self.beads);
                self.spawn_agent_job(move |rt, tx| async move {
                    let prepared = brief::prepare(beads.as_ref(), &bead, &title).await;
                    let started = rt.start_agent_with(bead.as_str(), &prepared.brief, options);
                    let msg = match started.await {
                        Ok(started) => {
                            let mut warnings: Vec<String> =
                                started.warning.iter().map(ToString::to_string).collect();
                            warnings.extend(prepared.warnings);
                            Msg::AgentStarted {
                                view: started.view,
                                warnings,
                            }
                        }
                        Err(e) => Msg::AgentFailed {
                            bead,
                            error: e.to_string(),
                        },
                    };
                    let _ = tx.send(msg);
                });
            }
            Cmd::StartProject { size, allow_more } => {
                if self.runtime.is_none() {
                    let _ = self.tx.send(Msg::AgentFailed {
                        bead: PROJECT_ID.clone(),
                        error: "tmux is not available.".to_owned(),
                    });
                    return;
                }
                self.spawn_agent_job(move |rt, tx| async move {
                    let msg = match rt.start_project_session(size, allow_more).await {
                        Ok(view) => Msg::AgentStarted {
                            view,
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
                let (beads, tx) = (Arc::clone(&self.beads), self.tx.clone());
                tokio::spawn(async move {
                    let _ = tx.send(bead_action(beads.as_ref(), action).await);
                });
            }
            Cmd::CreateBead(bead) => {
                let (beads, tx) = (Arc::clone(&self.beads), self.tx.clone());
                tokio::spawn(async move {
                    let _ = tx.send(create_bead(beads.as_ref(), bead).await);
                });
            }
            Cmd::LoadReady => {
                let (beads, tx) = (Arc::clone(&self.beads), self.tx.clone());
                tokio::spawn(async move {
                    let _ = tx.send(Msg::ReadyLoaded(beads.ready().await));
                });
            }
            Cmd::Notify { title, body } => {
                tokio::task::spawn_blocking(move || {
                    if let Err(e) = bdd_core::notify::desktop(&title, &body) {
                        tracing::warn!(error = %e, "cannot show a desktop notification");
                    }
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
                    let msg = match rt.resume_agent(&name, size).await {
                        Ok(view) => Msg::AgentStarted {
                            view,
                            warnings: Vec::new(),
                        },
                        Err(e) => Msg::ActionFailed(format!("Cannot resume {name}: {e}")),
                    };
                    let _ = tx.send(msg);
                });
            }
            Cmd::StopAgent(name) => {
                self.spawn_agent_job(move |rt, tx| async move {
                    let msg = match rt.stop_agent(&name).await {
                        Ok(()) => Msg::ActionDone(format!("Stopped {name}.")),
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
            Cmd::SendPrompt { name, text } => {
                self.spawn_agent_job(move |rt, tx| async move {
                    let msg = match rt.send_prompt(&name, &text).await {
                        Ok(()) => Msg::ActionDone(format!("Sent the prompt to {name}.")),
                        Err(e) => Msg::ActionFailed(format!("Cannot send the prompt: {e}")),
                    };
                    let _ = tx.send(msg);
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
        BeadAction::Claim(id) => beads.claim(id).await,
        BeadAction::SetStatus(id, status) => beads.set_status(id, *status).await,
        BeadAction::Close { bead, reason } => beads.close(bead, reason).await,
        BeadAction::Reopen(id) => beads.reopen(id).await,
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

/// Loads the snapshot at start, on a workspace change, on the fallback timer
/// and on a reload request. A failed load keeps the last good snapshot in the
/// state, because `update` keeps the old tree on an error.
async fn beads_sync(
    beads: Arc<dyn BeadsClient>,
    workspace: PathBuf,
    config: WatchConfig,
    mut reload: mpsc::Receiver<()>,
    tx: MsgSender,
) {
    let (_watcher, mut signals) = match WorkspaceWatcher::start(&workspace, config.clone()) {
        Ok(pair) => pair,
        Err(e) => {
            let _ = tx.send(Msg::Notice(format!(
                "{e}. The beads reload on a timer only."
            )));
            WorkspaceWatcher::fallback_only(config)
        }
    };
    loop {
        let result = beads.list_all().await;
        if tx.send(Msg::BeadsLoaded(result)).is_err() {
            return;
        }
        tokio::select! {
            signal = signals.recv() => if signal.is_none() { return },
            request = reload.recv() => if request.is_none() { return },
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

/// Sends each new session list of the runtime.
async fn forward_sessions(mut sessions: watch::Receiver<Arc<Vec<SessionView>>>, tx: MsgSender) {
    loop {
        let list = Arc::clone(&sessions.borrow_and_update());
        if tx.send(Msg::Sessions(list)).is_err() || sessions.changed().await.is_err() {
            return;
        }
    }
}

/// The capture intervals of the pane stream.
#[derive(Debug, Clone, Copy)]
struct Intervals {
    normal: Duration,
    /// The interval while the target has the live focus.
    focused: Duration,
}

impl Intervals {
    fn of(&self, target: &StreamTarget) -> Duration {
        if target.focused {
            self.focused
        } else {
            self.normal
        }
    }
}

/// The wait before the next resize of the pane of `name`. `last` is the
/// session and the time of the last resize. A pane gets one resize in each
/// capture interval or less, so key repeats of `<` and `>` do not resize it
/// at each key.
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

/// The last frame that the pane stream sent: the session, the scroll back,
/// the raw text, the cursor and the alternate screen flag.
type FrameKey = (String, u32, String, Option<PaneCursor>, bool);

/// Captures the pane of the target session at each interval, and at once
/// on `capture_now`. Sends a frame when the text or the cursor changed.
/// Resizes the pane when the panel size changes, but not more often than
/// once in each capture interval.
async fn pane_stream(
    runtime: Runtime,
    intervals: Intervals,
    mut targets: watch::Receiver<Option<StreamTarget>>,
    capture_now: Arc<Notify>,
    tx: MsgSender,
) {
    let mut last_text: Option<FrameKey> = None;
    let mut last_error: Option<String> = None;
    let mut sized: Option<(String, (u16, u16))> = None;
    let mut resized: Option<(String, Instant)> = None;
    // A notification also asks for a resize, for example after an attach.
    let mut notified = false;
    loop {
        if std::mem::take(&mut notified) {
            sized = None;
        }
        let target = targets.borrow_and_update().clone();
        let Some(target) = target else {
            last_text = None;
            last_error = None;
            if targets.changed().await.is_err() {
                return;
            }
            notified = true;
            continue;
        };
        let resize = target.live && !target.attached;
        if resize && sized.as_ref() != Some(&(target.name.clone(), target.size)) {
            let interval = intervals.of(&target);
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
        let request = CaptureRequest {
            ansi: true,
            scrollback: target.scrollback,
        };
        match runtime.capture_with_state(&target.name, request).await {
            Ok((raw, state)) => {
                last_error = None;
                // The cursor shows only with the live focus. Without the
                // focus, a cursor move does not send a new frame.
                let cursor = target.focused.then_some(state.cursor);
                let key = (
                    target.name.clone(),
                    target.scrollback,
                    raw,
                    cursor,
                    state.alternate,
                );
                if last_text.as_ref() != Some(&key) {
                    let text = to_text(&key.2);
                    let msg = Msg::PaneFrame {
                        name: target.name.clone(),
                        scrollback: target.scrollback,
                        text,
                        cursor,
                        alternate: state.alternate,
                    };
                    if tx.send(msg).is_err() {
                        return;
                    }
                    last_text = Some(key);
                }
            }
            Err(e) => {
                let error = e.to_string();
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
                last_text = None;
            }
        }
        let changed = if target.live {
            tokio::select! {
                () = tokio::time::sleep(intervals.of(&target)) => None,
                () = capture_now.notified() => None,
                changed = targets.changed() => Some(changed),
            }
        } else {
            Some(targets.changed().await)
        };
        match changed {
            Some(Err(_)) => return,
            Some(Ok(())) => notified = true,
            None => {}
        }
    }
}

/// Converts captured pane text with ANSI codes to styled text.
pub fn to_text(raw: &str) -> Text<'static> {
    raw.into_text()
        .unwrap_or_else(|_| Text::raw(bdd_core::strip_ansi(raw)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use bdd_beads::fake::{FakeBeadsClient, FakeOp, bead};
    use bdd_beads::{BeadEdit, BeadStatus};

    #[test]
    fn resize_waits_for_the_capture_interval_of_the_same_session() {
        let interval = Duration::from_millis(100);
        let now = Instant::now();
        let last = ("bdd-x".to_owned(), now);
        assert_eq!(resize_wait(None, "bdd-x", interval, now), Duration::ZERO);
        assert_eq!(resize_wait(Some(&last), "bdd-x", interval, now), interval);
        let later = now + Duration::from_millis(30);
        assert_eq!(
            resize_wait(Some(&last), "bdd-x", interval, later),
            Duration::from_millis(70)
        );
        let after = now + Duration::from_millis(150);
        assert_eq!(
            resize_wait(Some(&last), "bdd-x", interval, after),
            Duration::ZERO
        );
        assert_eq!(
            resize_wait(Some(&last), "bdd-y", interval, now),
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

    #[tokio::test]
    async fn beads_sync_loads_reloads_and_reports_errors() {
        let dir = tempfile::tempdir().unwrap();
        let client = Arc::new(FakeBeadsClient::with_beads(vec![bead("x-1", "One")]));
        let (reload_tx, reload_rx) = mpsc::channel(1);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let config = WatchConfig {
            fallback: None,
            ..WatchConfig::default()
        };
        let task = tokio::spawn(beads_sync(
            client.clone(),
            dir.path().to_path_buf(),
            config.clone(),
            reload_rx,
            tx.clone(),
        ));
        assert!(matches!(next(&mut rx).await, Msg::BeadsLoaded(Ok(b)) if b.len() == 1));
        client.fail_next(FakeOp::ListAll, bdd_beads::BeadsError::Closed);
        reload_tx.send(()).await.unwrap();
        assert!(matches!(
            next(&mut rx).await,
            Msg::BeadsLoaded(Err(bdd_beads::BeadsError::Closed))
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
            assert_eq!(name, "bdd-x");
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
            "bdd-x".to_owned(),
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
                assert_eq!(name, "bdd-x");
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
        let msg = bead_action(&client, BeadAction::Claim(id.clone())).await;
        assert!(matches!(
            msg,
            Msg::BeadActionDone(BeadAction::Claim(_), Ok(()))
        ));
        assert_eq!(client.calls(FakeOp::Claim), 1);
        assert_eq!(first_status(&client).await, Some(BeadStatus::InProgress));

        let blocked = BeadAction::SetStatus(id.clone(), BeadStatus::Blocked);
        bead_action(&client, blocked).await;
        assert_eq!(first_status(&client).await, Some(BeadStatus::Blocked));
        let close = BeadAction::Close {
            bead: id.clone(),
            reason: "Done".to_owned(),
        };
        bead_action(&client, close).await;
        assert_eq!(first_status(&client).await, Some(BeadStatus::Closed));
        bead_action(&client, BeadAction::Reopen(id.clone())).await;
        assert_eq!(first_status(&client).await, Some(BeadStatus::Open));
        let edit = BeadAction::Edit {
            bead: id.clone(),
            edit: BeadEdit {
                title: Some("Uno".to_owned()),
                ..BeadEdit::default()
            },
        };
        bead_action(&client, edit).await;
        let beads = client.list_all().await.unwrap_or_default();
        assert_eq!(beads.first().map(|b| b.title.as_str()), Some("Uno"));
        assert_eq!(client.calls(FakeOp::Edit), 1);

        client.fail_next(FakeOp::Claim, bdd_beads::BeadsError::Closed);
        match bead_action(&client, BeadAction::Claim(id)).await {
            Msg::BeadActionDone(BeadAction::Claim(_), Err(error)) => assert!(!error.is_empty()),
            other => panic!("unexpected message: {other:?}"),
        }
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

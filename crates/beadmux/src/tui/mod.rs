//! The terminal UI (ARCHITECTURE 9). `app` holds the state and the pure
//! update function, `view` draws it, `exec` runs the commands and the
//! background tasks, and this module runs the main loop.

mod activity;
mod app;
mod clipboard;
mod course;
mod decisions;
mod deployments;
mod details;
mod diff;
mod editor;
mod exec;
mod fields;
mod help;
mod hidden;
mod history;
mod hit;
mod input;
mod keymap;
mod last_update;
mod layout;
mod mark;
mod markdown;
mod pr_details;
mod queue;
mod runs;
mod screen;
mod select;
mod start;
mod summary;
mod terminal;
#[cfg(test)]
pub(crate) mod testutil;
pub(crate) mod text;
mod textarea;
mod theme;
mod usage;
mod view;

use std::collections::VecDeque;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::Context as _;
use beadmux_core::runtime::Runtime;
use beadmux_core::terminal::WindowMode;
use beadmux_core::usage::Feature;
use beadmux_core::{AgentRegistry, notify, project_dir_name};
use chrono::Utc;
use crossterm::event::{Event, EventStream, MouseEventKind};
use futures::StreamExt;
use tokio::sync::mpsc;
use tokio::time::MissedTickBehavior;

use self::app::{AgentChoice, App, AppInit, Cmd, EditorTarget, Msg, Overlay, ProjectInfo, update};
use self::editor::Editor;
use self::exec::{Executor, StateFiles};
use self::terminal::{KeyMode, Term};
use self::usage::Counter;
use crate::cli::session_caller;
use crate::context::{AppContext, ToolState};

/// The interval of the scroll timer while a selection drag is past the top
/// or the bottom edge of a panel (ARCHITECTURE 9.9).
const EDGE_SCROLL_INTERVAL: Duration = Duration::from_millis(50);

/// The time between two steps of the animation of the push marker.
const ANIMATION_STEP: Duration = Duration::from_millis(500);

/// Runs the TUI until the user quits. The agents continue to run.
pub async fn run(ctx: AppContext) -> anyhow::Result<()> {
    let AppContext {
        paths,
        config,
        warnings,
        workspace,
        project_root,
        beads,
        backend,
        runtime,
        tools,
        usage: _,
    } = ctx;
    let tmux = match (&runtime, &tools.tmux) {
        (Some(_), _) => Ok(()),
        (None, ToolState::Missing(hint)) => Err(format!("tmux is not installed. {hint}")),
        (None, ToolState::Error(e)) => Err(format!("tmux does not work: {e}")),
        (None, ToolState::Ok(_)) => Err("tmux is not available for this workspace.".to_owned()),
    };
    let label = project_root
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .or_else(|| workspace.prefix.clone())
        .unwrap_or_default();
    let files = StateFiles::for_workspace(&paths, &workspace.path);
    // The terminal title uses the name of the session names.
    let name = project_dir_name(&project_root);
    let deployments = deployments::link(&config.ui, &project_root);
    let project = ProjectInfo {
        root: project_root,
        workspace: workspace.path.clone(),
        backend,
        home: std::env::var_os("HOME").map(PathBuf::from),
        agent: config.agent.clone(),
        delegate: config.delegate.clone(),
        promote: config.promote.clone(),
        routing: config.routing.clone(),
    };
    let mut app = App::new(AppInit {
        workspace: label,
        project,
        tools,
        tmux,
        ui: config.ui.clone(),
        ui_state: files.ui_state.load(),
        show_closed: config.beads.show_closed,
        sort: config.beads.sort,
        warnings,
        clock: Utc::now(),
        local_offset: *chrono::Local::now().offset(),
        screen: (0, 0),
        agents: runtime
            .as_ref()
            .map(|rt| AgentChoice::all(rt.agents(), &config))
            .unwrap_or_default(),
        default_agent: config.agent.default.clone(),
        window: WindowMode::detect(&config.ui),
        deployments,
    });
    // Without tmux there is no runtime, and the editor of a course still works.
    let registry = match &runtime {
        Some(runtime) => Some(runtime.agents().clone()),
        None => AgentRegistry::load(&paths).ok().map(|(agents, _)| agents),
    };
    // The conversation history: off unless the global file turns it on.
    let history = history::jobs::Jobs::new(&paths, &config, &app.project.root, &workspace.path);
    app.set_history(history.setting());
    if let Some(agents) = registry {
        app.set_machine(course::Machine {
            agents,
            config: config.clone(),
            project_root: app.project.root.clone(),
        });
    }
    let (tx, mut rx) = mpsc::unbounded_channel();
    let monitor = runtime.as_ref().map(Runtime::spawn_monitor);
    let editor = Editor::new(paths.edit_dir(), config.ui.editor.clone());
    let mut exec = Executor::start(beads, workspace.path, runtime.clone(), &config, files, tx)
        .with_history(history);
    let recorder = crate::usage::recorder(&paths, &config.usage, session_caller().as_deref());
    let uses = Counter::start(recorder);
    let result = match Term::enter(config.ui.mouse, &name).context("cannot set up the terminal") {
        Ok(mut term) => {
            uses.count(vec![Feature::ScreenOpen]);
            let runtime = runtime.as_ref();
            main_loop(
                &mut app, &mut term, &mut exec, runtime, &editor, &mut rx, &uses,
            )
            .await
        }
        Err(e) => Err(e),
    };
    uses.finish().await;
    drop(exec);
    if let Some(monitor) = monitor {
        monitor.abort();
    }
    if terminal::panicked() {
        anyhow::bail!(
            "bdm stopped after an internal error. The log is {}. The agents continue to run.",
            paths.log_file().display()
        );
    }
    result
}

async fn main_loop(
    app: &mut App,
    term: &mut Term,
    exec: &mut Executor,
    runtime: Option<&Runtime>,
    editor: &Editor,
    rx: &mut mpsc::UnboundedReceiver<Msg>,
    uses: &Counter,
) -> anyhow::Result<()> {
    let size = term.size()?;
    let mut queue: VecDeque<Cmd> = update(app, Msg::Resize(size.width, size.height)).into();
    let mut events = EventStream::new();
    let mut ticker = tokio::time::interval(Duration::from_secs(1));
    ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut edge_ticker = tokio::time::interval(EDGE_SCROLL_INTERVAL);
    edge_ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut animation = tokio::time::interval(ANIMATION_STEP);
    animation.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut animated = false;
    let mut edge_scrolling = false;
    loop {
        while let Some(cmd) = queue.pop_front() {
            // `Quit` ends the loop, so the uses go first.
            uses.count(app.take_uses());
            match cmd {
                Cmd::Quit => return Ok(()),
                Cmd::Bell => term.bell()?,
                Cmd::Notify { title, body } => show_notification(term, &title, &body),
                Cmd::Copy {
                    text,
                    label,
                    feature,
                } => {
                    let msg = copy(term, &text, &label, feature).await;
                    queue.extend(update(app, msg));
                }
                Cmd::Attach(name) => {
                    let Some(runtime) = runtime else { continue };
                    // The event stream reads stdin in a background thread.
                    // It must stop before tmux gets the terminal.
                    drop(events);
                    let msg = attach(term, runtime, &name).await?;
                    events = EventStream::new();
                    queue.extend(resumed(app, term, exec, msg)?);
                }
                Cmd::OpenEditor {
                    target,
                    label,
                    text,
                } => {
                    drop(events);
                    let msg = open_editor(term, editor, target, &label, &text).await?;
                    events = EventStream::new();
                    queue.extend(resumed(app, term, exec, msg)?);
                }
                other => exec.run(other),
            }
        }
        uses.count(app.take_uses());
        if terminal::panicked() {
            return Ok(());
        }
        // Shift-Enter needs the keyboard enhancement: the live focus sends it
        // to the agent, and the bead form starts a new line.
        let mode = if app.focus.is_some()
            || matches!(app.overlay, Some(Overlay::BeadForm(_) | Overlay::Course(_)))
        {
            KeyMode::Disambiguate
        } else if app.wants_all_keys() {
            KeyMode::AllKeys
        } else {
            KeyMode::Plain
        };
        term.set_key_mode(mode)?;
        if app.take_dirty() {
            term.draw(app)?;
        }
        // An idle interval ticks at once. A new animation shows its first
        // step for a full step.
        let animates = app.animates();
        if animates && !animated {
            animation.reset();
        }
        animated = animates;
        let edge_due = app.edge_scroll_due();
        if edge_due && !edge_scrolling {
            edge_ticker.reset();
        }
        edge_scrolling = edge_due;
        // During a selection, a move without a button tells that the
        // terminal lost the release (9.9).
        let moves = app.selection.is_some();
        let msg = tokio::select! {
            event = events.next() => match event {
                Some(Ok(Event::Key(key))) => Msg::Key(key),
                Some(Ok(Event::Resize(w, h))) => Msg::Resize(w, h),
                Some(Ok(Event::Paste(text))) => Msg::Paste(text),
                Some(Ok(Event::FocusLost)) => Msg::FocusLost,
                // The capture reports each move of the mouse.
                Some(Ok(Event::Mouse(mouse))) if moves || mouse.kind != MouseEventKind::Moved => {
                    Msg::Mouse(mouse)
                }
                Some(Ok(_)) => continue,
                Some(Err(e)) => return Err(e).context("cannot read the terminal input"),
                None => return Ok(()),
            },
            Some(msg) = rx.recv() => msg,
            _ = ticker.tick() => Msg::Tick(Utc::now()),
            _ = edge_ticker.tick(), if edge_due => Msg::EdgeScroll,
            _ = animation.tick(), if animates => Msg::Animate,
        };
        queue.extend(update(app, msg));
        while let Ok(msg) = rx.try_recv() {
            queue.extend(update(app, msg));
        }
    }
}

/// Updates the state after the TUI takes the terminal again: the clock,
/// the screen size, and `msg`, the result of the program that had the
/// terminal.
fn resumed(app: &mut App, term: &Term, exec: &Executor, msg: Msg) -> anyhow::Result<Vec<Cmd>> {
    let size = term.size()?;
    let mut cmds = update(app, Msg::Tick(Utc::now()));
    cmds.extend(update(app, Msg::Resize(size.width, size.height)));
    cmds.extend(update(app, msg));
    exec.refresh_stream();
    Ok(cmds)
}

/// Gives the terminal to the editor until it exits. The agents continue to
/// run, and their statuses update after the editor.
async fn open_editor(
    term: &mut Term,
    editor: &Editor,
    target: EditorTarget,
    label: &str,
    text: &str,
) -> anyhow::Result<Msg> {
    term.suspend().context("cannot leave the TUI screen")?;
    let result = editor.edit(label, text).await;
    term.resume().context("cannot restore the TUI screen")?;
    Ok(Msg::EditorClosed { target, result })
}

/// Copies `text` to the system clipboard: with a clipboard program, else
/// with the OSC 52 sequence of the terminal (ARCHITECTURE 9.9). `label`
/// names the text in the message. A copy is a use of `feature`. The terminal
/// does not tell if it accepts the sequence.
async fn copy(term: &mut Term, text: &str, label: &str, feature: Feature) -> Msg {
    match clipboard::to_program(text).await {
        Ok(_) => Msg::ActionUsed(feature, format!("Copied {label} to the clipboard.")),
        Err(errors) => {
            if !errors.is_empty() {
                tracing::warn!(?errors, "no clipboard program works");
            }
            match term.set_clipboard(text) {
                Ok(()) => Msg::ActionUsed(
                    feature,
                    format!("Sent {label} to the clipboard of the terminal (OSC 52)."),
                ),
                Err(e) => Msg::ActionFailed(format!("Cannot copy the text: {e}")),
            }
        }
    }
}

/// Shows a notification: with the notification program of the system, else
/// through the terminal (ARCHITECTURE 8.11). The program runs in the
/// background, so the main loop does not wait for it.
fn show_notification(term: &mut Term, title: &str, body: &str) {
    let Err(reason) = notify::desktop(title, body) else {
        return;
    };
    tracing::debug!(%reason, "the notification goes to the terminal");
    if let Err(error) = term.notify(title, body) {
        tracing::warn!(%error, "cannot show a notification through the terminal");
    }
}

/// Gives the terminal to `tmux attach` until the user detaches.
async fn attach(term: &mut Term, runtime: &Runtime, name: &str) -> anyhow::Result<Msg> {
    term.suspend().context("cannot leave the TUI screen")?;
    let status = tokio::process::Command::from(runtime.attach_command(name))
        .status()
        .await;
    term.resume().context("cannot restore the TUI screen")?;
    Ok(match status {
        Ok(status) if status.success() => {
            Msg::ActionUsed(Feature::SessionAttach, format!("Detached from {name}."))
        }
        Ok(status) => Msg::ActionFailed(format!("tmux attach to {name} failed: {status}")),
        Err(e) => Msg::ActionFailed(format!("Cannot run tmux attach: {e}")),
    })
}

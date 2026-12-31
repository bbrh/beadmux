//! The Agent view: a status line and the last pane frame of the agent
//! session or of the terminal of the selected row.

use beadmux_core::AgentStatus;
use beadmux_core::terminal::TerminalView;
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use super::Cursor;
use crate::tui::app::{App, PROJECT_ID};
use crate::tui::layout;
use crate::tui::summary::{git_state, lock_state, path_state};
use crate::tui::text;
use crate::tui::theme;

/// The shortest pane title in the status line. With more room, the title
/// takes the room that the other parts leave.
const MIN_TITLE: usize = 16;

/// Draws the status line and the pane. Returns the pane cursor
/// while the agent has the live focus and shows its cursor.
pub fn render(app: &App, area: Rect, buf: &mut Buffer) -> Option<Cursor> {
    if let Some(terminal) = app.selected_terminal() {
        return render_terminal(app, terminal, area, buf);
    }
    let Some(view) = app.selected_session() else {
        if app.project_selected() {
            project_start(app, area, buf);
        }
        return None;
    };
    let session = &view.session;
    let sep = || Span::styled(" · ", theme::faint());
    let style = theme::agent(view.status);
    let mut spans = Vec::new();
    // With more than one session, the position comes first: `[` and `]`
    // change it.
    if let Some((position, count)) = app.session_position().filter(|&(_, n)| n > 1) {
        spans.push(Span::styled(
            format!("{position}/{count}"),
            theme::accent_bold(),
        ));
        spans.push(sep());
    }
    spans.extend([
        Span::styled(format!("{} {}", view.status.glyph(), view.status), style),
        sep(),
    ]);
    // The custom name or the pane title comes after the status. The parts
    // after it keep their room, so the title gets the rest.
    let title_at = spans.len();
    spans.extend([
        Span::raw(session.agent.clone()),
        sep(),
        Span::styled(
            text::age(app.clock - session.run_started_at()),
            theme::dim(),
        ),
        sep(),
    ]);
    // An exited session has no lock: the next run gets a new one.
    if session.is_project() && view.is_live() {
        spans.push(lock_state(session.root_lock));
        spans.push(sep());
    }
    // The session name comes last: a narrow panel cuts it first.
    if let Some(worktree) = &session.worktree {
        let short = |oid: &str| -> String { oid.chars().take(7).collect() };
        let place = match (&session.review, &session.branch_review) {
            (Some(review), _) => {
                format!(
                    "review of #{} at {}",
                    review.number,
                    short(&review.head_oid)
                )
            }
            (None, Some(review)) => {
                format!("review of {} at {}", review.branch, short(&review.head_oid))
            }
            (None, None) => match &session.validation {
                Some(checks) => format!("checks of {} at {}", checks.run, short(&checks.head_oid)),
                None => match &session.reading {
                    Some(reading) => {
                        format!("{} at {}", reading.task.label(), short(&reading.head_oid))
                    }
                    None => worktree.branch.clone(),
                },
            },
        };
        spans.push(Span::styled(place, theme::accent()));
        spans.push(sep());
        for part in git_state(view.worktree_state.as_ref()) {
            spans.push(part);
            spans.push(sep());
        }
        if let Some(part) = path_state(view) {
            spans.push(part);
            spans.push(sep());
        }
    }
    if let Some(changes) = &view.root_changes {
        spans.push(Span::styled(format!("root: {changes}"), theme::work()));
        spans.push(sep());
    }
    spans.push(Span::styled(session.name.clone(), theme::dim()));
    if let Some(owner) = &session.owner {
        spans.push(sep());
        spans.push(Span::styled(format!("helper of {owner}"), theme::dim()));
    }
    if view.attached {
        spans.push(sep());
        spans.push(Span::styled("attached", theme::accent()));
    }
    scroll_spans(app, &session.name, &mut spans);
    if matches!(view.status, AgentStatus::Exited { .. }) {
        spans.push(sep());
        spans.push(Span::styled("r", theme::accent()));
        spans.push(Span::styled(" resume", theme::dim()));
    }
    if let Some(title) = view.title() {
        let used: usize = spans.iter().map(Span::width).sum::<usize>() + 3;
        let room = usize::from(area.width).saturating_sub(used);
        let room = room.max(text::width(title).min(MIN_TITLE));
        let bold = Style::new().add_modifier(Modifier::BOLD);
        let title = Span::styled(text::truncate(title, room), bold);
        spans.splice(title_at..title_at, [title, sep()]);
    }
    buf.set_line(area.x, area.y, &Line::from(spans), area.width);
    let waiting = if view.is_live() {
        "Waiting for the agent output…"
    } else {
        "Loading the last output…"
    };
    pane(app, &session.name, view.is_live(), waiting, area, buf)
}

/// The Agent view of a terminal: `$ label · directory · session name`, then
/// the pane.
fn render_terminal(
    app: &App,
    terminal: &TerminalView,
    area: Rect,
    buf: &mut Buffer,
) -> Option<Cursor> {
    let sep = || Span::styled(" · ", theme::faint());
    let mut spans = vec![
        Span::styled("$ ", theme::accent()),
        Span::styled(
            terminal.label().to_owned(),
            Style::new().add_modifier(Modifier::BOLD),
        ),
        sep(),
        Span::styled(terminal.dir.display().to_string(), theme::accent()),
        sep(),
        Span::styled(terminal.name.clone(), theme::dim()),
    ];
    if terminal.attached {
        spans.push(sep());
        spans.push(Span::styled("attached", theme::accent()));
    }
    scroll_spans(app, &terminal.name, &mut spans);
    buf.set_line(area.x, area.y, &Line::from(spans), area.width);
    pane(
        app,
        &terminal.name,
        true,
        "Waiting for the terminal…",
        area,
        buf,
    )
}

/// The scroll state after the status line: the lines above the live end,
/// or `scrolled` for a pane that a scroll key of bdm scrolled.
fn scroll_spans(app: &App, name: &str, spans: &mut Vec<Span<'static>>) {
    let sep = || Span::styled(" · ", theme::faint());
    if app.agent_scroll > 0 {
        spans.push(sep());
        spans.push(Span::styled(
            format!("↑{} lines", app.agent_scroll),
            theme::accent(),
        ));
        spans.push(Span::styled(" esc live", theme::dim()));
    } else if app.pane_scrolled.contains(name) {
        // The program keeps the scroll position, so bdm does not know the
        // number of lines.
        spans.push(sep());
        spans.push(Span::styled("scrolled", theme::accent()));
        spans.push(Span::styled(" esc live", theme::dim()));
    }
}

/// Draws the last frame of the pane `name` below the status line. `waiting`
/// is the text before the first frame. Returns the pane cursor
/// during the live focus on the pane.
fn pane(
    app: &App,
    name: &str,
    live: bool,
    waiting: &str,
    area: Rect,
    buf: &mut Buffer,
) -> Option<Cursor> {
    let body = layout::pane_area(area);
    let frame = app.frames.get(name);
    let error = app.pane_errors.get(name);
    // An exited agent keeps its last frame: it often shows why it stopped.
    let frame = match (frame, error) {
        (Some(frame), _) if !live => frame,
        (_, Some(error)) => {
            let line = Line::styled(format!("Cannot capture the pane: {error}"), theme::dim());
            buf.set_line(body.x, body.y, &line, body.width);
            return None;
        }
        (Some(frame), None) => frame,
        (None, None) => {
            buf.set_line(
                body.x,
                body.y,
                &Line::styled(waiting.to_owned(), theme::faint()),
                body.width,
            );
            return None;
        }
    };
    let top = frame.top(app.agent_scroll, body.height);
    for (y, line) in (body.y..body.bottom()).zip(top..) {
        let Some(line) = frame.line(line) else { break };
        buf.set_line(body.x, y, line, body.width);
    }
    let focused = app.focus.as_ref().is_some_and(|f| f.name == name);
    let cursor = frame.cursor.filter(|c| c.visible)?;
    if !focused || app.agent_scroll > 0 {
        return None;
    }
    let row = i64::from(cursor.y) - top;
    let y = body.y.checked_add(u16::try_from(row).ok()?)?;
    let x = body.x.checked_add(cursor.x)?;
    (y < body.bottom() && x < body.right()).then_some(Cursor {
        position: Position::new(x, y),
        style: cursor.style.unwrap_or_default(),
    })
}

/// The Agent view of the project section without a project session.
fn project_start(app: &App, area: Rect, buf: &mut Buffer) {
    let lines = if app.starting.contains(&PROJECT_ID) {
        vec![text::DocLine::new(vec![Span::styled(
            "Starting an agent on the project root…",
            theme::faint(),
        )])]
    } else {
        vec![
            text::DocLine::new(vec![Span::raw("No agent runs in the project root.")]),
            text::DocLine::blank(),
            text::DocLine::new(vec![
                Span::styled("Press ", theme::dim()),
                Span::styled("⏎", theme::accent()),
                Span::styled(" or ", theme::dim()),
                Span::styled("t", theme::accent()),
                Span::styled(
                    " to open the start window. An agent in the project root \
                     has no bead and no worktree. It keeps its permission checks.",
                    theme::dim(),
                ),
            ]),
        ]
    };
    for (y, line) in (area.y..area.bottom()).zip(text::wrap(&lines, usize::from(area.width))) {
        buf.set_line(area.x, y, &line, area.width);
    }
}

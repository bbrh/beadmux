//! The Agent view: a status line and the last pane frame.

use bdd_core::{AgentStatus, WorktreeState};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::tui::app::{App, PROJECT_ID};
use crate::tui::text;
use crate::tui::theme;

/// The shortest pane title in the status line. With more room, the title
/// takes the room that the other parts leave.
const MIN_TITLE: usize = 16;

/// Draws the status line and the pane. Returns the position of the pane
/// cursor while the agent has the live focus and shows its cursor.
pub fn render(app: &App, area: Rect, buf: &mut Buffer) -> Option<Position> {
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
    // The pane title comes after the status. The parts after it keep their
    // room, so the title gets the rest.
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
    // The session name comes last: a narrow panel cuts it first.
    if let Some(worktree) = &session.worktree {
        spans.push(Span::styled(worktree.branch.clone(), theme::accent()));
        spans.push(sep());
        for part in git_state(view.worktree_state.as_ref()) {
            spans.push(part);
            spans.push(sep());
        }
    }
    spans.push(Span::styled(session.name.clone(), theme::dim()));
    if view.attached {
        spans.push(sep());
        spans.push(Span::styled("attached", theme::accent()));
    }
    if app.agent_scroll > 0 {
        spans.push(sep());
        spans.push(Span::styled(
            format!("↑{} lines", app.agent_scroll),
            theme::accent(),
        ));
        spans.push(Span::styled(" esc live", theme::dim()));
    } else if app.pane_scrolled.contains(&session.name) {
        // The agent keeps the scroll position, so bdd does not know the
        // number of lines.
        spans.push(sep());
        spans.push(Span::styled("scrolled", theme::accent()));
        spans.push(Span::styled(" esc live", theme::dim()));
    }
    if matches!(view.status, AgentStatus::Exited { .. }) {
        spans.push(sep());
        spans.push(Span::styled("r", theme::accent()));
        spans.push(Span::styled(" resume", theme::dim()));
    }
    if let Some(title) = &view.pane_title {
        let used: usize = spans.iter().map(Span::width).sum::<usize>() + 3;
        let room = usize::from(area.width).saturating_sub(used);
        let room = room.max(text::width(title).min(MIN_TITLE));
        let bold = Style::new().add_modifier(Modifier::BOLD);
        let title = Span::styled(text::truncate(title, room), bold);
        spans.splice(title_at..title_at, [title, sep()]);
    }
    buf.set_line(area.x, area.y, &Line::from(spans), area.width);

    let body = Rect::new(
        area.x,
        area.y + 1,
        area.width,
        area.height.saturating_sub(1),
    );
    let frame = app.frames.get(&session.name);
    let error = app.pane_errors.get(&session.name);
    // An exited agent keeps its last frame: it often shows why it stopped.
    let frame = match (frame, error) {
        (Some(frame), _) if !view.is_live() => frame,
        (_, Some(error)) => {
            let line = Line::styled(format!("Cannot capture the pane: {error}"), theme::dim());
            buf.set_line(body.x, body.y, &line, body.width);
            return None;
        }
        (Some(frame), None) => frame,
        (None, None) => {
            let text = if view.is_live() {
                "Waiting for the agent output…"
            } else {
                "Loading the last output…"
            };
            buf.set_line(
                body.x,
                body.y,
                &Line::styled(text, theme::faint()),
                body.width,
            );
            return None;
        }
    };
    let lines = &frame.text.lines;
    let used = lines
        .iter()
        .rposition(|l| l.spans.iter().any(|s| !s.content.trim().is_empty()))
        .map_or(0, |i| i + 1);
    // At the live end, keep the bottom of the output (the input box) on the
    // screen when the pane is taller than the panel.
    let skip = if app.agent_scroll == 0 {
        used.saturating_sub(usize::from(body.height))
    } else {
        0
    };
    for (y, line) in (body.y..body.bottom()).zip(lines.iter().take(used).skip(skip)) {
        buf.set_line(body.x, y, line, body.width);
    }
    let focused = app.focus.as_ref().is_some_and(|f| f.name == session.name);
    let cursor = frame.cursor.filter(|c| c.visible)?;
    if !focused || app.agent_scroll > 0 {
        return None;
    }
    let row = usize::from(cursor.y).checked_sub(skip)?;
    let y = body.y.checked_add(u16::try_from(row).ok()?)?;
    let x = body.x.checked_add(cursor.x)?;
    (y < body.bottom() && x < body.right()).then_some(Position::new(x, y))
}

/// The git state of a worktree for the status line: `3 changed` and
/// `2 not in main`. A clean and merged worktree, and a worktree before its
/// first check, give nothing.
pub(super) fn git_state(state: Option<&WorktreeState>) -> Vec<Span<'static>> {
    let counts = match state {
        None => return Vec::new(),
        Some(WorktreeState::Unknown) => {
            return vec![Span::styled("git state unknown", theme::faint())];
        }
        Some(WorktreeState::Known(counts)) => counts,
    };
    let mut parts = Vec::new();
    if counts.uncommitted() > 0 {
        parts.push(Span::styled(
            format!("{} changed", counts.uncommitted()),
            theme::work(),
        ));
    }
    if counts.unmerged_commits > 0 {
        parts.push(Span::styled(
            format!("{} not in {}", counts.unmerged_commits, counts.base),
            theme::work(),
        ));
    }
    parts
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
                Span::styled("s", theme::accent()),
                Span::styled(
                    " to start one. The agent has no bead and no worktree. \
                     It keeps the permission checks of the agent.",
                    theme::dim(),
                ),
            ]),
        ]
    };
    for (y, line) in (area.y..area.bottom()).zip(text::wrap(&lines, usize::from(area.width))) {
        buf.set_line(area.x, y, &line, area.width);
    }
}

//! The lines and the size of the help overlay. `update` and the view use
//! the same functions, so the scroll limit agrees with the drawn dialog.

use beadmux_beads::BeadStatus;
use beadmux_core::AgentStatus;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

use super::app::App;
use super::keymap;
use super::text::{self, DocLine};
use super::theme;

/// The largest width of the help dialog, with its border.
pub const MAX_WIDTH: u16 = 72;

/// The width of the help dialog on a screen.
pub fn width(screen: Rect) -> u16 {
    MAX_WIDTH.min(screen.width.saturating_sub(4))
}

/// The number of help lines that the dialog shows at one time. The dialog
/// stays above the status bar, so its hints stay on the screen.
pub fn visible_rows(screen: Rect) -> usize {
    usize::from(screen.height.saturating_sub(7))
}

/// The largest scroll position of the help.
pub fn max_scroll(app: &App) -> usize {
    lines(app).len().saturating_sub(visible_rows(app.screen))
}

/// The help lines, wrapped to the inner width of the dialog.
pub fn lines(app: &App) -> Vec<Line<'static>> {
    let exit_key = app.exit_key.label();
    let rows: Vec<(&str, &str)> = keymap::HELP
        .iter()
        .map(|&(key, action)| {
            let key = if key == keymap::EXIT_KEY {
                exit_key.as_str()
            } else {
                key
            };
            (key, action)
        })
        .collect();
    let key_width = rows.iter().map(|(k, _)| text::width(k)).max().unwrap_or(0) + 2;
    let mut docs: Vec<DocLine> = rows
        .iter()
        .map(|(key, action)| {
            DocLine::new(vec![
                Span::styled(text::pad(key, key_width), theme::accent()),
                Span::raw((*action).to_owned()),
            ])
        })
        .collect();
    let agent = |status: AgentStatus, label: &'static str| {
        [
            Span::styled(status.glyph().to_string(), theme::agent(status)),
            Span::styled(format!(" {label}  "), theme::dim()),
        ]
    };
    let mut agents = vec![Span::styled(text::pad("Agents", key_width), theme::dim())];
    agents.extend(agent(AgentStatus::Running, "running"));
    agents.extend(agent(AgentStatus::Waiting, "waits"));
    agents.extend(agent(AgentStatus::Idle, "idle"));
    agents.extend(agent(AgentStatus::Starting, "starting"));
    agents.extend(agent(AgentStatus::Exited { code: None }, "exited"));
    let bead = |status: BeadStatus, blocked: bool| {
        let (glyph, style) = theme::bead_status(status, blocked);
        [
            Span::styled(glyph.to_string(), style),
            Span::styled(
                format!(" {}  ", theme::bead_status_label(status, blocked)),
                theme::dim(),
            ),
        ]
    };
    let mut beads = vec![Span::styled(text::pad("Beads", key_width), theme::dim())];
    beads.extend(bead(BeadStatus::Open, false));
    beads.extend(bead(BeadStatus::InProgress, false));
    beads.extend(bead(BeadStatus::Open, true));
    beads.extend(bead(BeadStatus::Deferred, false));
    beads.extend(bead(BeadStatus::Closed, false));
    let worktree = vec![
        Span::styled(text::pad("Worktree", key_width), theme::dim()),
        Span::styled(theme::WORK_GLYPH.to_string(), theme::work()),
        Span::styled(" changes or commits that are not merged", theme::dim()),
    ];
    docs.push(DocLine::blank());
    docs.push(DocLine::new(agents));
    docs.push(DocLine::new(beads));
    docs.push(DocLine::new(worktree));
    let inner = width(app.screen).saturating_sub(4);
    text::wrap(&docs, usize::from(inner))
}

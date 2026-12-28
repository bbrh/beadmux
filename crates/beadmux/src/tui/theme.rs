//! Colors, styles and glyphs. The palette uses the 256-color table, so it
//! works in terminals without true color.

use beadmux_beads::BeadStatus;
use beadmux_core::AgentStatus;
use ratatui::style::{Color, Modifier, Style};

/// The warm amber accent: selection, active tab, keys, headings.
pub const ACCENT: Color = Color::Indexed(172);
/// The bright accent: the selected id and the dialog borders.
pub const ACCENT_BRIGHT: Color = Color::Indexed(214);
/// Borders and separators.
pub const BORDER: Color = Color::Indexed(239);
/// Secondary text: ids, hints, metadata.
pub const DIM: Color = Color::Indexed(245);
/// Text that is not available or not important.
pub const FAINT: Color = Color::Indexed(240);
/// Success and running agents.
pub const GREEN: Color = Color::Indexed(71);
/// Agents that wait for input.
pub const AMBER: Color = Color::Indexed(214);
/// Errors, blocked beads and failed agents.
pub const RED: Color = Color::Indexed(167);
/// Idle and starting agents, inline code.
pub const TEAL: Color = Color::Indexed(73);
/// The background of the selected tree row.
pub const SELECTION_BG: Color = Color::Indexed(236);

pub fn border() -> Style {
    Style::new().fg(BORDER)
}

pub fn dim() -> Style {
    Style::new().fg(DIM)
}

pub fn faint() -> Style {
    Style::new().fg(FAINT)
}

pub fn accent() -> Style {
    Style::new().fg(ACCENT)
}

pub fn accent_bright() -> Style {
    Style::new().fg(ACCENT_BRIGHT)
}

pub fn accent_bold() -> Style {
    Style::new().fg(ACCENT).add_modifier(Modifier::BOLD)
}

pub fn error() -> Style {
    Style::new().fg(RED)
}

pub fn heading() -> Style {
    Style::new().fg(ACCENT).add_modifier(Modifier::BOLD)
}

/// The text of the help that matches the search.
pub fn search_hit() -> Style {
    Style::new()
        .fg(ACCENT_BRIGHT)
        .add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
}

/// The number of `Alt-0` to `Alt-9` on a tree row.
pub fn number_hint() -> Style {
    Style::new()
        .fg(Color::Black)
        .bg(ACCENT_BRIGHT)
        .add_modifier(Modifier::BOLD)
}

pub fn code() -> Style {
    Style::new().fg(TEAL)
}

/// The marker and the counts of a worktree with work that is not merged,
/// and of a project root that changed during a project session.
pub fn work() -> Style {
    Style::new().fg(AMBER)
}

/// The tree marker of a bead with a worktree that has changes that are not
/// committed, or commits that are not in the base branch. On a project
/// session row: the project root changed since the start of the session.
pub const WORK_GLYPH: char = '±';

/// The tree marker of a bead while `bdm` pushes its branch and opens its
/// pull request. It replaces [`WORK_GLYPH`].
pub const PUSH_GLYPH: char = '↑';

/// The tree marker of a bead when open pull requests have all the work of
/// its worktrees. It replaces [`WORK_GLYPH`].
pub const SENT_GLYPH: char = '↑';

/// The tree marker of a bead with a change outside the expected paths that
/// the operator did not accept. It follows the marker of the work.
pub const OUTSIDE_GLYPH: char = '!';

/// The marker of a picked bead (`space`). It is in the padding column at
/// the left of the row, so the selection highlight does not hide it.
pub const PICKED_GLYPH: char = '▌';

/// The style of the marker [`PICKED_GLYPH`] and of the number of picked
/// beads in the status bar.
pub fn picked() -> Style {
    Style::new().fg(ACCENT_BRIGHT).add_modifier(Modifier::BOLD)
}

/// The style of the marker [`SENT_GLYPH`].
pub fn sent() -> Style {
    Style::new().fg(GREEN)
}

/// The style of the push marker in the animation step `step`: the marker
/// blinks between bright and dim.
pub fn push(step: u32) -> Style {
    if step.is_multiple_of(2) {
        Style::new().fg(AMBER).add_modifier(Modifier::BOLD)
    } else {
        dim()
    }
}

/// The style of an agent status glyph or label.
pub fn agent(status: AgentStatus) -> Style {
    let color = match status {
        AgentStatus::Running => GREEN,
        AgentStatus::Waiting => AMBER,
        AgentStatus::Idle | AgentStatus::Starting => TEAL,
        AgentStatus::Exited { code: Some(code) } if code != 0 => RED,
        AgentStatus::Exited { .. } | AgentStatus::Unknown => DIM,
    };
    Style::new().fg(color)
}

/// The glyph and the style of a bead status. A blocked bead that is not
/// closed shows the blocked marker.
pub fn bead_status(status: BeadStatus, blocked: bool) -> (char, Style) {
    match status {
        BeadStatus::Closed => ('✓', Style::new().fg(GREEN)),
        _ if blocked => ('⊘', Style::new().fg(RED)),
        BeadStatus::Blocked => ('⊘', Style::new().fg(RED)),
        BeadStatus::InProgress => ('◐', Style::new().fg(AMBER)),
        BeadStatus::Deferred => ('◌', dim()),
        BeadStatus::Open => ('○', Style::new()),
        BeadStatus::Other => ('?', dim()),
    }
}

/// The display name of a bead status.
pub fn bead_status_label(status: BeadStatus, blocked: bool) -> &'static str {
    match status {
        BeadStatus::Closed => "closed",
        _ if blocked => "blocked",
        BeadStatus::Open => "open",
        BeadStatus::InProgress => "in progress",
        BeadStatus::Blocked => "blocked",
        BeadStatus::Deferred => "deferred",
        BeadStatus::Other => "other",
    }
}

/// The style of a priority label: P0 red, P1 amber, P2 plain, lower dim.
pub fn priority(priority: u8) -> Style {
    match priority {
        0 => Style::new().fg(RED),
        1 => Style::new().fg(AMBER),
        2 => Style::new(),
        _ => dim(),
    }
}

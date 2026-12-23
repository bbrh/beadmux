//! The places on the screen that the mouse can hit (ARCHITECTURE 9.9): the
//! lines of the tree panel, the view tabs of the right panel title and the
//! separator.
//! `update` and the view use the same functions, so a click hits the row or
//! the tab that the screen shows.

use std::ops::Range;

use beadmux_beads::{BeadId, TreeRow};
use beadmux_core::config::PanelView;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

use super::app::{App, PROJECT_ID};
use super::layout::Panel;
use super::mark::AgentMark;
use super::theme;

/// The width of one indent level of the tree, and of the expand arrow with
/// the space after it.
const INDENT: usize = 2;

/// One line of the tree panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TreeLine {
    /// The title row `⌂ Project root`.
    ProjectTitle,
    /// A session row of the project section: the position in
    /// [`App::project_sessions`].
    ProjectSession(usize),
    /// The start row of the project section without a session.
    ProjectStart,
    /// A terminal row of the project section: the position in the
    /// terminals of the project section.
    ProjectTerminal(usize),
    /// The row `Map of the beads` of the project section.
    Map,
    Activity,
    /// The row `Deployments` of the project section.
    Deployments,
    /// The title row of the pull request section.
    PrTitle,
    /// A row of the pull request section: the position in
    /// [`App::section_prs`].
    PrRow(usize),
    /// The rule below the sections above the beads.
    ProjectRule,
    /// The empty line between two groups of roots.
    Gap,
    /// A bead row: the position in [`App::rows`].
    Bead(usize),
    /// An agent session row below a bead row: the position of the bead row
    /// in [`App::rows`] and the position in [`App::session_rows_of`] the
    /// bead.
    BeadSession(usize, usize),
    /// A terminal row below a bead row: the position of the bead row in
    /// [`App::rows`] and the position in the terminals of the bead.
    Terminal(usize, usize),
    /// A pull request row below a bead row: the position of the bead row in
    /// [`App::rows`] and the position in [`App::prs_of`] the bead.
    BeadPr(usize, usize),
}

impl TreeLine {
    /// True for a line of the sections above the beads.
    pub fn in_project(self) -> bool {
        matches!(
            self,
            Self::ProjectTitle
                | Self::ProjectSession(_)
                | Self::ProjectStart
                | Self::ProjectTerminal(_)
                | Self::Map
                | Self::Activity
                | Self::Deployments
                | Self::PrTitle
                | Self::PrRow(_)
                | Self::ProjectRule
        )
    }
}

/// The lines of the tree panel from its top: the project section, the pull
/// request section, then the bead lines from `App::tree_offset`, with the
/// empty lines between the groups of roots. The list stops at the filter
/// line. `rows` is [`App::rows`].
pub fn tree_lines(app: &App, rows: &[TreeRow<AgentMark>]) -> Vec<TreeLine> {
    let mut lines = vec![TreeLine::ProjectTitle];
    let sessions = app.sessions_of(&PROJECT_ID).len();
    // Without a session, the start row takes the place of the session rows.
    let session_rows = sessions.max(1);
    lines.extend(app.project_window().map(|i| match i {
        _ if i >= session_rows => TreeLine::ProjectTerminal(i - session_rows),
        _ if sessions == 0 => TreeLine::ProjectStart,
        _ => TreeLine::ProjectSession(i),
    }));
    lines.push(TreeLine::Map);
    lines.push(TreeLine::Activity);
    if app.deployments_shown() {
        lines.push(TreeLine::Deployments);
    }
    if app.pr_section_shown() {
        lines.push(TreeLine::PrTitle);
        lines.extend(app.pr_window().map(TreeLine::PrRow));
    }
    lines.push(TreeLine::ProjectRule);
    let beads = bead_lines(app, rows)
        .into_iter()
        .skip(app.tree_offset)
        .take(app.tree_height());
    lines.extend(beads);
    let height = app.areas().tree.map_or(0, |r| usize::from(r.height));
    lines.truncate(height);
    lines
}

/// All lines of the beads, before the scroll offset: each bead row with
/// the empty line above it, and its session rows, its terminal rows and its
/// pull request rows below it.
pub fn bead_lines(app: &App, rows: &[TreeRow<AgentMark>]) -> Vec<TreeLine> {
    let mut lines = Vec::with_capacity(rows.len());
    for (i, row) in rows.iter().enumerate() {
        if row.gap_above {
            lines.push(TreeLine::Gap);
        }
        lines.push(TreeLine::Bead(i));
        let sessions = app.session_rows_of(&row.id).len();
        lines.extend((0..sessions).map(|j| TreeLine::BeadSession(i, j)));
        let terminals = app.terminals_of(&row.id).len();
        lines.extend((0..terminals).map(|j| TreeLine::Terminal(i, j)));
        let prs = app.prs_of(&row.id).len();
        lines.extend((0..prs).map(|j| TreeLine::BeadPr(i, j)));
    }
    lines
}

/// The columns of the expand arrow of a bead row at `depth`, from the left
/// side of the panel content. The indent of the row comes before them.
pub fn arrow_columns(depth: usize) -> Range<usize> {
    let start = INDENT * depth;
    start..start + INDENT
}

/// The view tabs at the right end of the right panel title.
#[derive(Debug, Clone, PartialEq)]
pub struct TitleTabs {
    /// The first column of the tabs. The title ends one column before it.
    pub x: u16,
    /// The tab line. `None` when the title has no room for it.
    pub line: Option<Line<'static>>,
    /// The columns of each view tab. Empty during the live focus, and when
    /// the line is not on the screen.
    pub tabs: Vec<(PanelView, Range<u16>)>,
}

/// The tabs of the right panel title between the columns `left` and
/// `right` (the corner). During the live focus, the `LIVE` badge replaces
/// the tabs. `None` when the panel has no title: no row is selected.
pub fn title_tabs(app: &App, left: u16, right: u16) -> Option<TitleTabs> {
    if app.map_selected() {
        // The map has one view, so its title has no tabs.
        return Some(TitleTabs {
            x: right,
            line: None,
            tabs: Vec::new(),
        });
    }
    if app.selected_bead().is_none() && !app.project_selected() && !app.pr_section_selected() {
        return None;
    }
    let view = app.right_view();
    let terminal = app.selected_terminal().is_some();
    let has_agent = terminal || app.selected_session().is_some();
    let tab = |name: &'static str, this: PanelView| {
        let unused = this == PanelView::Agent && !has_agent;
        let style = if unused {
            theme::faint()
        } else if view == this {
            theme::accent_bold()
        } else {
            theme::dim()
        };
        (Some(this), Span::styled(name, style))
    };
    let parts = if app.focus.is_some() {
        let badge = Style::new()
            .fg(Color::Black)
            .bg(theme::ACCENT)
            .add_modifier(Modifier::BOLD);
        vec![
            (None, Span::raw(" ")),
            (None, Span::styled(" LIVE ", badge)),
            (None, Span::raw(" ")),
        ]
    } else {
        vec![
            (None, Span::raw(" ")),
            tab(
                if terminal { "Terminal" } else { "Agent" },
                PanelView::Agent,
            ),
            (None, Span::styled(" │ ", theme::border())),
            tab("Details", PanelView::Details),
            (None, Span::raw(" ")),
        ]
    };
    let width = |span: &Span<'_>| u16::try_from(span.width()).unwrap_or(0);
    let x = right.saturating_sub(parts.iter().map(|(_, s)| width(s)).sum());
    if x <= left + 4 {
        return Some(TitleTabs {
            x,
            line: None,
            tabs: Vec::new(),
        });
    }
    let mut tabs = Vec::new();
    let mut spans = Vec::new();
    let mut column = x;
    for (this, span) in parts {
        let next = column + width(&span);
        if let Some(this) = this {
            tabs.push((this, column..next));
        }
        spans.push(span);
        column = next;
    }
    Some(TitleTabs {
        x,
        line: Some(Line::from(spans)),
        tabs,
    })
}

/// What a mouse position hits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    ProjectTitle,
    /// A session row of the project section: the position in
    /// [`App::project_sessions`].
    ProjectSession(usize),
    ProjectStart,
    /// The row `Map of the beads`.
    Map,
    Activity,
    /// The row `Deployments`.
    Deployments,
    /// An agent session row of a bead: the bead and the session name.
    Session {
        bead: BeadId,
        name: String,
    },
    /// A terminal row of a bead, or of the project section with
    /// [`PROJECT_ID`]: the bead and the terminal name.
    Terminal {
        bead: BeadId,
        name: String,
    },
    /// The title row of the pull request section. `arrow`: the position is
    /// on its expand arrow.
    PrTitle {
        arrow: bool,
    },
    /// A pull request row: of the section with `None`, else of the bead.
    Pr {
        bead: Option<BeadId>,
        number: u64,
    },
    /// A bead row. `arrow`: the position is on the expand arrow of a bead
    /// with children.
    Bead {
        id: BeadId,
        arrow: bool,
    },
    /// A view tab of the right panel title.
    Tab(PanelView),
    /// Another place in a panel: a title, the rule, an empty line or an
    /// empty area.
    Panel(Panel),
    /// The separator between the panels in the wide layout, from the top
    /// border to the rule above the status bar.
    Separator,
    /// Not in a panel: the rule or the status bar.
    Outside,
}

impl Target {
    /// The panel that contains the target.
    pub fn panel(&self) -> Option<Panel> {
        match self {
            Self::ProjectTitle
            | Self::Map
            | Self::Activity
            | Self::Deployments
            | Self::ProjectSession(_)
            | Self::ProjectStart
            | Self::Session { .. }
            | Self::Terminal { .. }
            | Self::PrTitle { .. }
            | Self::Pr { .. }
            | Self::Bead { .. } => Some(Panel::Tree),
            Self::Tab(_) => Some(Panel::Right),
            Self::Panel(panel) => Some(*panel),
            Self::Separator | Self::Outside => None,
        }
    }
}

/// The target at a screen position.
pub fn target(app: &App, column: u16, row: u16) -> Target {
    let areas = app.areas();
    match areas.panel_at(column, row) {
        None if areas.on_separator(column, row) => Target::Separator,
        None => Target::Outside,
        Some(Panel::Tree) => areas
            .tree
            .and_then(|area| tree_target(app, area, column, row))
            .unwrap_or(Target::Panel(Panel::Tree)),
        Some(Panel::Right) => areas
            .right_title()
            .filter(|_| row == areas.frame.y)
            .and_then(|(left, right)| title_tabs(app, left, right))
            .and_then(|t| t.tabs.into_iter().find(|(_, c)| c.contains(&column)))
            .map_or(Target::Panel(Panel::Right), |(view, _)| Target::Tab(view)),
    }
}

/// The row of the tree panel at a position. A row takes the full width of
/// the panel, as its selection band.
fn tree_target(app: &App, area: Rect, column: u16, row: u16) -> Option<Target> {
    let index = usize::from(row.checked_sub(area.y)?);
    let rows = app.rows();
    Some(match *tree_lines(app, &rows).get(index)? {
        TreeLine::ProjectTitle => Target::ProjectTitle,
        TreeLine::ProjectSession(i) => Target::ProjectSession(i),
        TreeLine::ProjectStart => Target::ProjectStart,
        TreeLine::ProjectTerminal(j) => Target::Terminal {
            bead: PROJECT_ID.clone(),
            name: app.terminals_of(&PROJECT_ID).get(j)?.name.clone(),
        },
        TreeLine::BeadSession(i, j) => {
            let bead = rows.get(i)?.id.clone();
            let name = app.session_rows_of(&bead).get(j)?.session.name.clone();
            Target::Session { bead, name }
        }
        TreeLine::Terminal(i, j) => {
            let bead = rows.get(i)?.id.clone();
            let name = app.terminals_of(&bead).get(j)?.name.clone();
            Target::Terminal { bead, name }
        }
        TreeLine::Map => Target::Map,
        TreeLine::Activity => Target::Activity,
        TreeLine::Deployments => Target::Deployments,
        TreeLine::PrTitle => {
            let offset = column.checked_sub(area.x).map(usize::from);
            Target::PrTitle {
                arrow: offset.is_some_and(|c| arrow_columns(0).contains(&c)),
            }
        }
        TreeLine::PrRow(i) => Target::Pr {
            bead: None,
            number: app.section_prs().get(i)?.number(),
        },
        TreeLine::BeadPr(i, j) => {
            let bead = rows.get(i)?.id.clone();
            let number = app.prs_of(&bead).get(j)?.number();
            Target::Pr {
                bead: Some(bead),
                number,
            }
        }
        TreeLine::ProjectRule | TreeLine::Gap => return None,
        TreeLine::Bead(i) => {
            let bead = rows.get(i)?;
            let offset = column.checked_sub(area.x).map(usize::from);
            let arrow =
                bead.has_children && offset.is_some_and(|c| arrow_columns(bead.depth).contains(&c));
            Target::Bead {
                id: bead.id.clone(),
                arrow,
            }
        }
    })
}

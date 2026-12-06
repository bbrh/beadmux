//! The rows of the pull request section and the pull request rows below a
//! bead (ARCHITECTURE 8.16), also of a pull request that is not in the list
//! and has review agents (8.17).

use beadmux_core::AgentStatus;
use beadmux_core::pr_list::{OpenPullRequest, ReviewDecision};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::tui::app::{App, PrItem, review_key};
use crate::tui::mark::AgentMark;
use crate::tui::pr_details::{NOT_LISTED, checks_glyph, open_count, scope_label};
use crate::tui::text;
use crate::tui::theme;

/// The title of the pull request section.
pub const PR_TITLE: &str = "Pull requests";
/// The shortest title of a pull request row that the right part leaves.
/// With less room, the rows hide the right part.
const MIN_TITLE: usize = 12;

/// The title row: `▾ Pull requests · mine · 2 open`. The arrow tells
/// whether the section shows its rows.
pub fn title_line(app: &App, width: usize) -> Line<'static> {
    let arrow = if app.prs_open { "▾ " } else { "▸ " };
    let sep = || Span::styled(" · ", theme::faint());
    let mut spans = vec![
        Span::styled(arrow, theme::accent()),
        Span::styled(PR_TITLE, theme::accent_bold()),
        sep(),
        Span::styled(scope_label(app.prs.scope), theme::dim()),
    ];
    match (&app.prs.list, &app.prs.error) {
        (Some(list), error) => {
            spans.extend([sep(), Span::styled(open_count(list.len()), theme::dim())]);
            if error.is_some() {
                spans.extend([sep(), Span::styled("stale", theme::error())]);
            }
        }
        (None, Some(_)) => spans.extend([sep(), Span::styled("error", theme::error())]),
        (None, None) if app.prs.loading => {
            spans.extend([sep(), Span::styled("loading…", theme::faint())]);
        }
        (None, None) if app.prs.unavailable.is_some() => {
            spans.extend([sep(), Span::styled("not available", theme::dim())]);
        }
        (None, None) => {}
    }
    let line = Line::from(spans);
    if line.width() <= width {
        return line;
    }
    let mut used = 0;
    let mut kept = Vec::new();
    for span in line.spans {
        let w = span.width();
        if used + w > width {
            kept.push(Span::styled(
                text::truncate(&span.content, width - used),
                span.style,
            ));
            break;
        }
        used += w;
        kept.push(span);
    }
    Line::from(kept)
}

/// The state of a pull request on the right of its row: `draft`, else the
/// review decision.
pub fn state_label(pr: &OpenPullRequest) -> (&'static str, Style) {
    if pr.draft {
        return ("draft", theme::faint());
    }
    match pr.review {
        Some(ReviewDecision::Approved) => ("approved", Style::new().fg(theme::GREEN)),
        Some(ReviewDecision::ChangesRequested) => ("changes", Style::new().fg(theme::RED)),
        Some(ReviewDecision::ReviewRequired) => ("review", theme::faint()),
        None => ("", theme::faint()),
    }
}

/// The parts of a pull request row before the layout.
pub struct PrRow {
    indent: usize,
    checks: (char, Style),
    number: String,
    title: String,
    /// The title is dim: the row of a pull request that is not in the list.
    dim: bool,
    state: (&'static str, Style),
    age: String,
    /// The mark of the review agents: the most urgent status, and the
    /// number of agents when there is more than one. Empty without one.
    mark: (String, Style),
    selected: bool,
}

/// The widths of the right columns of the pull request rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Columns {
    state: usize,
    age: usize,
    mark: usize,
}

impl PrRow {
    /// A row of `item`. `indent` is the column of the checks glyph. A pull
    /// request that is not in the list has no checks, state and age.
    pub fn new(app: &App, item: PrItem<'_>, indent: usize, selected: bool) -> Self {
        let number = item.number();
        let row = Self {
            indent,
            checks: checks_glyph(None),
            number: format!("#{number}"),
            title: NOT_LISTED.to_owned(),
            dim: true,
            state: ("", theme::faint()),
            age: String::new(),
            mark: review_mark(app, number),
            selected,
        };
        match item {
            PrItem::Open(pr) => Self {
                checks: checks_glyph(pr.checks),
                title: pr.title.clone(),
                dim: false,
                state: state_label(pr),
                age: text::coarse_age(app.clock - pr.updated_at),
                ..row
            },
            PrItem::Gone(_) => row,
        }
    }

    /// True when the row is the selected row.
    pub fn selected(&self) -> bool {
        self.selected
    }

    /// The width of the left part: the indent, the glyph and the number.
    fn left_width(&self) -> usize {
        self.indent + 2 + text::width(&self.number) + 1
    }

    /// Lays out the row: the checks glyph, the number and the title, then
    /// on the right the state, the age and the review mark in their
    /// columns. A state column of 0 and an age column of 0 hide the state
    /// and the age. A long title loses its end.
    pub fn line(self, columns: Columns, width: usize) -> Line<'static> {
        let Columns {
            state: state_column,
            age: age_column,
            mark: mark_column,
        } = columns;
        let mut right = Vec::new();
        if age_column > 0 {
            if state_column > 0 {
                let state = text::pad(self.state.0, state_column);
                right.push(Span::styled(state, self.state.1));
                right.push(Span::raw(" "));
            }
            right.push(Span::styled(
                format!("{:>age_column$}", self.age),
                theme::dim(),
            ));
        }
        if mark_column > 0 {
            if !right.is_empty() {
                right.push(Span::raw(" "));
            }
            let (mark, style) = &self.mark;
            right.push(Span::styled(text::pad(mark, mark_column), *style));
        }
        let right_width: usize = right.iter().map(Span::width).sum();
        let sep = usize::from(right_width > 0);
        let room = width.saturating_sub(self.left_width() + right_width + sep);
        let title = text::truncate(&self.title, room);
        let gap = room.saturating_sub(text::width(&title)) + sep;
        let title_style = if self.dim { theme::dim() } else { Style::new() };
        let (number_style, title_style) = if self.selected {
            (
                Style::new()
                    .fg(theme::ACCENT_BRIGHT)
                    .add_modifier(Modifier::BOLD),
                title_style.add_modifier(Modifier::BOLD),
            )
        } else {
            (theme::accent(), title_style)
        };
        let mut spans = vec![
            Span::raw(" ".repeat(self.indent)),
            Span::styled(format!("{} ", self.checks.0), self.checks.1),
            Span::styled(format!("{} ", self.number), number_style),
            Span::styled(title, title_style),
            Span::raw(" ".repeat(gap)),
        ];
        spans.extend(right);
        Line::from(spans)
    }
}

/// The mark of the review agents of the pull request `number`, like the
/// agent mark of a bead row: `◆`, or `◆×2` with two agents.
fn review_mark(app: &App, number: u64) -> (String, Style) {
    let key = review_key(number);
    let mut marks: Vec<AgentMark> = app
        .sessions_of(&key)
        .iter()
        .map(|view| AgentMark(view.status))
        .collect();
    if app.starting.contains(&key) {
        marks.push(AgentMark(AgentStatus::Starting));
    }
    let Some(top) = marks.iter().max().copied() else {
        return (String::new(), Style::new());
    };
    let glyph = match marks.len() {
        1 => top.0.glyph().to_string(),
        n => format!("{}×{n}", top.0.glyph()),
    };
    (glyph, theme::agent(top.0))
}

/// The widths of the right columns of the rows. The state column and the
/// age column are 0, and the rows hide the state and the age, when a title
/// would get less than [`MIN_TITLE`] columns, or less than its full width
/// when it is shorter. The mark column is 0 when no row has a review agent.
pub fn columns(rows: &[&PrRow], width: usize) -> Columns {
    let mark = rows
        .iter()
        .map(|row| text::width(&row.mark.0))
        .max()
        .unwrap_or(0);
    let mark_part = if mark > 0 { mark + 1 } else { 0 };
    let state = rows
        .iter()
        .map(|row| text::width(row.state.0))
        .max()
        .unwrap_or(0);
    let age = rows
        .iter()
        .map(|row| text::width(&row.age))
        .max()
        .unwrap_or(0);
    let right = if state > 0 { state + 1 + age } else { age };
    let fits = rows.iter().all(|row| {
        let title = text::width(&row.title).min(MIN_TITLE);
        row.left_width() + title + 1 + right + mark_part <= width
    });
    if fits {
        Columns { state, age, mark }
    } else {
        Columns {
            state: 0,
            age: 0,
            mark,
        }
    }
}

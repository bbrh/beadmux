//! The rows of the pull request section and the pull request rows below a
//! bead (ARCHITECTURE 8.16).

use beadmux_core::pr_list::{OpenPullRequest, ReviewDecision};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::tui::app::App;
use crate::tui::pr_details::{checks_glyph, open_count, scope_label};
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
    state: (&'static str, Style),
    age: String,
    selected: bool,
}

impl PrRow {
    /// A row of `pr`. `indent` is the column of the checks glyph.
    pub fn new(app: &App, pr: &OpenPullRequest, indent: usize, selected: bool) -> Self {
        Self {
            indent,
            checks: checks_glyph(pr.checks),
            number: format!("#{}", pr.number),
            title: pr.title.clone(),
            state: state_label(pr),
            age: text::coarse_age(app.clock - pr.updated_at),
            selected,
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
    /// on the right the state and the age in their columns. A state column
    /// of 0 and an age column of 0 hide the right part. A long title loses
    /// its end.
    pub fn line(self, (state_column, age_column): (usize, usize), width: usize) -> Line<'static> {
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
        let right_width: usize = right.iter().map(Span::width).sum();
        let sep = usize::from(right_width > 0);
        let room = width.saturating_sub(self.left_width() + right_width + sep);
        let title = text::truncate(&self.title, room);
        let gap = room.saturating_sub(text::width(&title)) + sep;
        let (number_style, title_style) = if self.selected {
            (
                Style::new()
                    .fg(theme::ACCENT_BRIGHT)
                    .add_modifier(Modifier::BOLD),
                Style::new().add_modifier(Modifier::BOLD),
            )
        } else {
            (theme::accent(), Style::new())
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

/// The widths of the state column and of the age column of the rows. Both
/// are 0, and the rows hide the right part, when a title would get less
/// than [`MIN_TITLE`] columns, or less than its full width when it is
/// shorter.
pub fn columns(rows: &[&PrRow], width: usize) -> (usize, usize) {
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
        row.left_width() + title + 1 + right <= width
    });
    if fits { (state, age) } else { (0, 0) }
}

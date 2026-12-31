//! Deployments in the project section: the row `▲ Deployments`, its
//! summary, the panel, the loads and the highlight of the focus.
//! [`beadmux_core::deployments`] is the model, and [`beadmux_core::vercel`]
//! is the source.

use std::path::Path;

use beadmux_core::config::{DeploymentsMode, UiConfig};
use beadmux_core::deployments::{Deployment, DeploymentState, Environment};
use beadmux_core::vercel::{self, VercelError};
use chrono::{DateTime, FixedOffset, TimeDelta, Utc};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};

use super::app::{App, Cmd, ProjectRow};
use super::text::{self, DocLine};
use super::{layout, theme, view};

/// The text of the row, and the title of the panel.
const TITLE: &str = "Deployments";

/// The time from a result to the next load while a deployment is in
/// progress or while the panel is on the screen. A build can take less
/// than [`IDLE_INTERVAL`].
const ACTIVE_INTERVAL: TimeDelta = TimeDelta::seconds(10);
/// The time from a result to the next load at other times.
const IDLE_INTERVAL: TimeDelta = TimeDelta::seconds(60);

/// The most rows of the group `Production`.
const PRODUCTION_ROWS: usize = 5;
/// The columns of an item before the branch: the indent, the state glyph
/// and a space.
const ITEM_INDENT: usize = 4;
/// The longest branch name of an item, in columns.
const MAX_BRANCH: usize = 24;
/// The columns that the right columns leave for the branch, the commit and
/// the commit message of an item. With less room, the panel hides right
/// columns.
const MIN_LEFT: usize = 24;

/// The longest text of an error, in columns. The text can be the stderr of
/// the Vercel CLI, and the panel shows the last list below it.
const MAX_ERROR: usize = 240;

/// The link of a project root to its deployments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeploymentsLink {
    /// The project name of the link file.
    pub project: Option<String>,
}

/// The link of the project root to its deployments, at the start of the
/// TUI. `None` gives no Deployments row and no call of `vercel`: the
/// setting `ui.deployments` is `off`, or the project root has no valid link
/// file. The function reads only the link file.
pub fn link(ui: &UiConfig, project_root: &Path) -> Option<DeploymentsLink> {
    match ui.deployments {
        DeploymentsMode::Auto => vercel::detect(project_root).map(|link| DeploymentsLink {
            project: link.project_name,
        }),
        DeploymentsMode::Off => None,
    }
}

/// A failed load of the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeploymentsError {
    pub text: String,
    /// The list is not available until the user changes the Vercel CLI
    /// ([`vercel::is_unavailable`]). The loads stop until `R`.
    pub unavailable: bool,
}

impl From<VercelError> for DeploymentsError {
    fn from(error: VercelError) -> Self {
        Self {
            unavailable: vercel::is_unavailable(&error),
            text: error.to_string(),
        }
    }
}

/// The deployments of the project that the project root links.
#[derive(Debug, Default)]
pub struct DeploymentsState {
    /// The project root has a link. Without a link, the project section has
    /// no Deployments row and no load starts.
    linked: bool,
    /// The project name of the link file.
    project: Option<String>,
    loading: bool,
    /// The clock when the last result came.
    loaded_at: Option<DateTime<Utc>>,
    /// `R` came while a load ran: the list loads again after the result.
    again: bool,
    /// The last list, the newest deployment first.
    list: Option<Vec<Deployment>>,
    /// The error of the last load. The last list stays.
    error: Option<String>,
    /// The reason when the list is not available: no list, and no load
    /// until `R`.
    unavailable: Option<String>,
    /// The panel has the focus: the keys move the highlight.
    pub focus: bool,
    /// The id of the highlighted deployment. The highlight stays on this
    /// deployment when a load changes the lines above it.
    cursor: Option<String>,
    /// The first line of the panel on the screen.
    top: usize,
}

impl DeploymentsState {
    pub fn new(link: Option<DeploymentsLink>) -> Self {
        Self {
            linked: link.is_some(),
            project: link.and_then(|link| link.project),
            ..Self::default()
        }
    }

    /// `R`: the list loads again at the next sync, also after a list that
    /// is not available.
    pub fn reload(&mut self) {
        self.unavailable = None;
        self.loaded_at = None;
        self.again = self.loading;
    }

    /// The result of a load at the clock `now`. An error keeps the last
    /// list. Returns the message for the status bar when the error is not
    /// the error of the load before.
    pub fn on_result(
        &mut self,
        result: Result<Vec<Deployment>, DeploymentsError>,
        now: DateTime<Utc>,
    ) -> Option<String> {
        self.loading = false;
        let again = std::mem::take(&mut self.again);
        self.loaded_at = (!again).then_some(now);
        match result {
            Ok(mut list) => {
                list.sort_by_key(|deployment| std::cmp::Reverse(deployment.created_at));
                self.list = Some(list);
                self.error = None;
                None
            }
            Err(error) if error.unavailable => {
                self.list = None;
                self.error = None;
                self.unavailable = Some(one_line(&error.text));
                None
            }
            Err(error) => {
                let text = one_line(&error.text);
                let new = self.error.as_deref() != Some(text.as_str());
                let message = new.then(|| format!("Cannot list the deployments: {text}"));
                self.error = Some(text);
                message
            }
        }
    }

    /// The number of deployments in progress.
    fn in_progress(&self) -> usize {
        let list = self.list.as_deref().unwrap_or_default();
        list.iter().filter(|d| d.state.in_progress()).count()
    }

    /// The project name: the name of the link file, else the name of the
    /// newest deployment.
    fn project(&self) -> Option<&str> {
        let listed = || Some(self.list.as_ref()?.first()?.project.as_str());
        self.project
            .as_deref()
            .or_else(listed)
            .filter(|name| !name.is_empty())
    }
}

/// The text of an error on one line, without control characters, and not
/// longer than [`MAX_ERROR`]. The text can be the stderr of the Vercel CLI.
fn one_line(text: &str) -> String {
    let words: Vec<String> = text
        .split_whitespace()
        .map(|word| word.chars().filter(|c| !c.is_control()).collect())
        .collect();
    text::truncate(&words.join(" "), MAX_ERROR)
}

impl App {
    /// True when the project section shows the Deployments row.
    pub fn deployments_shown(&self) -> bool {
        self.deployments.linked
    }

    pub fn deployments_selected(&self) -> bool {
        self.project_row() == Some(ProjectRow::Deployments)
    }

    /// True when the Deployments panel is on the screen.
    fn deployments_visible(&self) -> bool {
        self.deployments_selected() && self.right_visible() && layout::fits(self.screen)
    }

    /// Asks for the list at the start, then [`ACTIVE_INTERVAL`] after the
    /// last result while a deployment is in progress or while the panel is
    /// on the screen, else [`IDLE_INTERVAL`] after the last result. One
    /// load at a time. Without a link, and while the list is not available,
    /// no load starts. Ends the focus when the panel is not on the screen.
    pub(super) fn sync_deployments(&mut self, cmds: &mut Vec<Cmd>) {
        if !self.deployments_selected() || !self.right_visible() {
            self.deployments.focus = false;
            self.deployments.top = 0;
        }
        let visible = self.deployments_visible();
        let state = &mut self.deployments;
        if !state.linked || state.loading || state.unavailable.is_some() {
            return;
        }
        let interval = if visible || state.in_progress() > 0 {
            ACTIVE_INTERVAL
        } else {
            IDLE_INTERVAL
        };
        if state.loaded_at.is_none_or(|at| self.clock - at >= interval) {
            state.loading = true;
            cmds.push(Cmd::LoadDeployments);
        }
    }

    /// The texts of the row and of the panel that change with the clock.
    /// A tick draws the screen again when they change.
    pub(super) fn deployment_times(&self) -> Vec<String> {
        if !self.deployments_shown() {
            return Vec::new();
        }
        let summary = summary(self);
        let mut times = vec![summary.iter().map(|span| span.content.as_ref()).collect()];
        if self.deployments_visible()
            && let Some(list) = &self.deployments.list
        {
            let time = |d| time_text(d, self.clock, self.local_offset);
            times.extend(list.iter().map(time));
        }
        times
    }
}

/// A group of the panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Group {
    InProgress,
    Production,
    Preview,
}

impl Group {
    /// The heading of the group.
    fn heading(self) -> &'static str {
        match self {
            Self::InProgress => "In progress",
            Self::Production => "Production",
            Self::Preview => "Preview",
        }
    }

    /// The name of the group after its count in the panel title.
    fn count_name(self) -> &'static str {
        match self {
            Self::InProgress => "in progress",
            Self::Production => "production",
            Self::Preview => "preview",
        }
    }
}

/// The deployments of each group of the panel, from `list`, which has the
/// newest deployment first. Each group keeps this order. A deployment is in
/// one group at most.
///
/// - `In progress`: all deployments in progress.
/// - `Production`: the current production deployment, then the newest
///   other production deployments, [`PRODUCTION_ROWS`] at most.
/// - `Preview`: the newest deployment of each branch in each environment
///   that is not the production environment. The deployments without a
///   branch count as one branch.
fn groups(list: &[Deployment]) -> [(Group, Vec<&Deployment>); 3] {
    let (in_progress, done): (Vec<&Deployment>, Vec<&Deployment>) =
        list.iter().partition(|d| d.state.in_progress());
    let (mut production, others): (Vec<&Deployment>, Vec<&Deployment>) = done
        .into_iter()
        .partition(|d| d.environment == Environment::Production);
    // The sort is stable: the other deployments keep their order.
    production.sort_by_key(|d| !d.current);
    production.truncate(PRODUCTION_ROWS);
    let mut branches: Vec<(&Environment, Option<&str>)> = Vec::new();
    let preview = others
        .into_iter()
        .filter(|d| {
            let branch = (&d.environment, d.branch.as_deref());
            let newest = !branches.contains(&branch);
            if newest {
                branches.push(branch);
            }
            newest
        })
        .collect();
    [
        (Group::InProgress, in_progress),
        (Group::Production, production),
        (Group::Preview, preview),
    ]
}

/// The glyph of a state, its style, and the word of the state when the
/// glyph does not tell it. A state that `bdm` does not know shows as its
/// text.
fn state_mark(state: &DeploymentState) -> (char, Style, Option<&str>) {
    let amber = Style::new().fg(theme::AMBER);
    match state {
        DeploymentState::Queued => ('◌', amber, Some("queued")),
        DeploymentState::Initializing => ('◌', amber, Some("initializing")),
        DeploymentState::Building => ('◌', amber, Some("building")),
        DeploymentState::Ready => ('✓', Style::new().fg(theme::GREEN), None),
        DeploymentState::Error => ('✕', theme::error(), None),
        DeploymentState::Cancelled => ('⊘', theme::dim(), Some("cancelled")),
        DeploymentState::Other(text) if text.trim().is_empty() => {
            ('?', theme::dim(), Some("unknown"))
        }
        DeploymentState::Other(text) => ('?', theme::dim(), Some(text.as_str())),
    }
}

/// A duration with its seconds: `52s`, `1m04s`, `1h02m`.
fn duration(delta: TimeDelta) -> String {
    let secs = delta.num_seconds().max(0);
    match secs {
        0..60 => format!("{secs}s"),
        60..3600 => format!("{}m{:02}s", secs / 60, secs % 60),
        _ => format!("{}h{:02}m", secs / 3600, secs % 3600 / 60),
    }
}

/// The time of an item. A deployment in progress shows the time since the
/// build start, or since the creation when the build did not start. Other
/// deployments show the local time of the creation when it is of the local
/// day of `clock`, else the age.
fn time_text(d: &Deployment, clock: DateTime<Utc>, offset: FixedOffset) -> String {
    if d.state.in_progress() {
        return duration(clock - d.building_at.unwrap_or(d.created_at));
    }
    let created = d.created_at.with_timezone(&offset);
    if created.date_naive() == clock.with_timezone(&offset).date_naive() {
        created.format("%H:%M").to_string()
    } else {
        text::coarse_age(clock - d.created_at)
    }
}

/// The right cells of an item.
struct Cells {
    /// `current` on the current production deployment, `production` on a
    /// production deployment in progress, or the name of a custom
    /// environment.
    mark: Option<(String, Style)>,
    /// The word of the state ([`state_mark`]).
    state: Option<(String, Style)>,
    time: String,
    /// The build time, when the deployment has the start and the end of
    /// the build.
    build: Option<String>,
}

impl Cells {
    fn of(d: &Deployment, clock: DateTime<Utc>, offset: FixedOffset) -> Self {
        let mark = match &d.environment {
            Environment::Production if d.current => {
                Some(("current".to_owned(), Style::new().fg(theme::GREEN)))
            }
            Environment::Production if d.state.in_progress() => {
                Some(("production".to_owned(), theme::accent()))
            }
            Environment::Production | Environment::Preview => None,
            Environment::Custom(name) => Some((name.clone(), theme::code())),
        };
        let (_, style, word) = state_mark(&d.state);
        let build = match (d.building_at, d.ready_at) {
            (Some(start), Some(end)) if end >= start => Some(duration(end - start)),
            _ => None,
        };
        Self {
            mark,
            state: word.map(|word| (word.to_owned(), style)),
            time: time_text(d, clock, offset),
            build,
        }
    }
}

/// The widths of the right columns of the items of one group. A column of
/// 0 does not show.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Columns {
    mark: usize,
    state: usize,
    time: usize,
    build: usize,
}

impl Columns {
    /// The columns of `cells` in a panel of `width` columns. When the left
    /// part of an item would get less than [`MIN_LEFT`] columns, the build
    /// time does not show, then the mark, then the state.
    fn of(cells: &[Cells], width: usize) -> Self {
        fn word_width(cell: &Option<(String, Style)>) -> usize {
            cell.as_ref().map_or(0, |(word, _)| text::width(word))
        }
        let widest = |cell: fn(&Cells) -> usize| cells.iter().map(cell).max().unwrap_or(0);
        let mut columns = Self {
            mark: widest(|c| word_width(&c.mark)),
            state: widest(|c| word_width(&c.state)),
            time: widest(|c| text::width(&c.time)),
            build: widest(|c| c.build.as_deref().map_or(0, text::width)),
        };
        let fits = |columns: &Self| ITEM_INDENT + MIN_LEFT + columns.width() <= width;
        if !fits(&columns) {
            columns.build = 0;
        }
        if !fits(&columns) {
            columns.mark = 0;
        }
        if !fits(&columns) {
            columns.state = 0;
        }
        columns
    }

    /// The width of the columns that show, each with the space before it.
    fn width(&self) -> usize {
        [self.mark, self.state, self.time, self.build]
            .into_iter()
            .filter(|column| *column > 0)
            .map(|column| column + 1)
            .sum()
    }
}

/// One line of the panel. An item has two lines, or one line without a
/// URL.
enum Row<'a> {
    Text(Line<'static>),
    /// The first line of an item, with the columns of its group.
    Item(&'a Deployment, Cells, Columns),
    /// The second line of an item: its URL.
    Url(&'a Deployment),
}

impl<'a> Row<'a> {
    /// The deployment of the first line of an item.
    fn item(&self) -> Option<&'a Deployment> {
        match self {
            Self::Item(d, ..) => Some(*d),
            Self::Text(_) | Self::Url(_) => None,
        }
    }
}

/// The last line of the item with the first line `first`.
fn last_line(rows: &[Row<'_>], first: usize) -> usize {
    first + usize::from(matches!(rows.get(first + 1), Some(Row::Url(_))))
}

/// The first line of an item: the state glyph, the branch, the pull request
/// number, the first 7 characters of the commit and the first line of the
/// commit message, then the right columns. A long branch and a long
/// message lose their end.
fn item_line(d: &Deployment, cells: &Cells, columns: Columns, width: usize) -> Line<'static> {
    let failed = d.state == DeploymentState::Error;
    // A failed deployment is red.
    let style = |style: Style| if failed { theme::error() } else { style };
    let (glyph, glyph_style, _) = state_mark(&d.state);
    let commit = d.commit.as_deref().map(|id| id.chars().take(7).collect());
    let parts: [(Option<String>, Style, usize); 4] = [
        (d.branch.clone(), theme::accent(), MAX_BRANCH),
        (
            d.pull_request.map(|number| format!("#{number}")),
            theme::dim(),
            usize::MAX,
        ),
        (commit, theme::dim(), usize::MAX),
        (d.commit_subject.clone(), Style::new(), usize::MAX),
    ];
    let room = width.saturating_sub(ITEM_INDENT + columns.width());
    let mut spans = vec![
        Span::raw("  "),
        Span::styled(format!("{glyph} "), glyph_style),
    ];
    let mut used = 0;
    for (part, part_style, longest) in parts {
        let Some(part) = part else { continue };
        let gap = usize::from(used > 0);
        let free = room.saturating_sub(used + gap).min(longest);
        if free == 0 {
            break;
        }
        let shown = text::truncate(&part, free);
        used += gap + text::width(&shown);
        if gap > 0 {
            spans.push(Span::raw(" "));
        }
        spans.push(Span::styled(shown, style(part_style)));
    }
    spans.push(Span::raw(" ".repeat(room.saturating_sub(used))));
    let word = |cell: &Option<(String, Style)>, column: usize| {
        let (word, word_style) = cell.clone().unwrap_or_default();
        Span::styled(format!(" {}", text::pad(&word, column)), style(word_style))
    };
    let number = |cell: &str, column: usize| {
        let gap = column.saturating_sub(text::width(cell)) + 1;
        Span::styled(format!("{}{cell}", " ".repeat(gap)), style(theme::dim()))
    };
    if columns.mark > 0 {
        spans.push(word(&cells.mark, columns.mark));
    }
    if columns.state > 0 {
        spans.push(word(&cells.state, columns.state));
    }
    if columns.time > 0 {
        spans.push(number(&cells.time, columns.time));
    }
    if columns.build > 0 {
        spans.push(number(cells.build.as_deref().unwrap_or(""), columns.build));
    }
    Line::from(spans)
}

/// The second line of an item: the URL below the branch, in a faint style.
/// The highlight makes the URL brighter, because `y` copies it.
fn url_line(d: &Deployment, width: usize, highlighted: bool) -> Line<'static> {
    let room = width.saturating_sub(ITEM_INDENT);
    let style = if highlighted {
        theme::dim()
    } else {
        theme::faint()
    };
    Line::from(vec![
        Span::raw(" ".repeat(ITEM_INDENT)),
        Span::styled(text::truncate(&d.url, room), style),
    ])
}

/// A text of the panel on lines of `width` columns.
fn text_lines(text: String, style: Style, width: usize) -> Vec<Line<'static>> {
    text::wrap(&[DocLine::new(vec![Span::styled(text, style)])], width)
}

/// The lines of the panel for a width of `width` columns. A group that is
/// empty does not show. The view, the keys and the mouse use the same
/// lines.
fn rows(app: &App, width: usize) -> Vec<Row<'_>> {
    let state = &app.deployments;
    let mut rows = Vec::new();
    let mut wrapped = |text: String, style: Style| {
        rows.extend(text_lines(text, style, width).into_iter().map(Row::Text));
    };
    if let Some(reason) = &state.unavailable {
        wrapped(
            format!("The deployments are not available: {reason}."),
            Style::new(),
        );
        wrapped(
            "Press R to load the deployments again.".to_owned(),
            theme::dim(),
        );
        return rows;
    }
    if let Some(error) = &state.error {
        wrapped(
            format!("Cannot list the deployments: {error}"),
            theme::error(),
        );
    }
    let Some(list) = &state.list else {
        if state.error.is_none() {
            let line = Line::styled("Loading the deployments…", theme::dim());
            rows.push(Row::Text(line));
        }
        return rows;
    };
    if list.is_empty() {
        let line = Line::styled("The project has no deployments.", theme::dim());
        rows.push(Row::Text(line));
    }
    for (group, items) in groups(list) {
        if items.is_empty() {
            continue;
        }
        rows.push(Row::Text(Line::from(vec![
            Span::styled(group.heading(), theme::heading()),
            Span::styled(format!(" · {}", items.len()), theme::dim()),
        ])));
        let cells: Vec<Cells> = items
            .iter()
            .map(|d| Cells::of(d, app.clock, app.local_offset))
            .collect();
        let columns = Columns::of(&cells, width);
        for (d, cells) in items.into_iter().zip(cells) {
            rows.push(Row::Item(d, cells, columns));
            if !d.url.is_empty() {
                rows.push(Row::Url(d));
            }
        }
    }
    rows
}

/// The panel title: `Deployments`, the project name, the state of the last
/// load and the count of each group that is not empty. The project name
/// shows only when the title has room for it.
fn title(app: &App, width: usize) -> Line<'static> {
    let state = &app.deployments;
    let with = |project: Option<&str>| {
        let mut spans = vec![Span::styled(format!(" {TITLE} "), theme::accent())];
        if let Some(project) = project {
            spans.push(Span::raw(format!("· {project} ")));
        }
        match (&state.list, &state.error) {
            (Some(_), Some(_)) => spans.push(Span::styled("· stale ", theme::error())),
            (None, Some(_)) => spans.push(Span::styled("· error ", theme::error())),
            (_, None) if state.unavailable.is_some() => {
                spans.push(Span::styled("· not available ", theme::dim()));
            }
            (_, None) => {}
        }
        let counts: Vec<String> = groups(state.list.as_deref().unwrap_or_default())
            .iter()
            .filter(|(_, items)| !items.is_empty())
            .map(|(group, items)| format!("{} {}", items.len(), group.count_name()))
            .collect();
        if !counts.is_empty() {
            spans.push(Span::styled(
                format!("· {} ", counts.join(" · ")),
                theme::dim(),
            ));
        }
        Line::from(spans)
    };
    let full = with(state.project());
    if full.width() <= width {
        full
    } else {
        with(None)
    }
}

/// The summary of the list, at the right of the row.
fn summary(app: &App) -> Vec<Span<'static>> {
    let state = &app.deployments;
    if state.unavailable.is_some() {
        return vec![Span::styled("not available", theme::dim())];
    }
    let Some(list) = &state.list else {
        return vec![match state.error {
            Some(_) => Span::styled("error", theme::error()),
            None => Span::styled("loading…", theme::faint()),
        }];
    };
    let in_progress = state.in_progress();
    if in_progress > 0 {
        let text = format!("◌ {in_progress} building");
        return vec![Span::styled(text, Style::new().fg(theme::AMBER))];
    }
    let mut production = list
        .iter()
        .filter(|d| d.environment == Environment::Production);
    // The list has the newest deployment first.
    if production
        .clone()
        .next()
        .is_some_and(|d| d.state == DeploymentState::Error)
    {
        return vec![Span::styled("✕ failed", theme::error())];
    }
    match production.find(|d| d.current) {
        Some(current) => vec![
            Span::styled("✓ ", Style::new().fg(theme::GREEN)),
            Span::styled(
                text::coarse_age(app.clock - current.created_at),
                theme::dim(),
            ),
        ],
        None => Vec::new(),
    }
}

/// The row of the project section: `▲ Deployments`, and the summary at the
/// right when it fits.
pub fn row_line(app: &App, width: usize) -> Line<'static> {
    let mut spans = vec![Span::styled("▲ ", theme::accent()), Span::raw(TITLE)];
    let summary = summary(app);
    let used: usize = spans.iter().map(Span::width).sum();
    let right: usize = summary.iter().map(Span::width).sum();
    if right > 0 && used + 1 + right <= width {
        spans.push(Span::raw(" ".repeat(width - used - right)));
        spans.extend(summary);
    }
    Line::from(spans)
}

impl DeploymentsState {
    /// The first line of the highlighted item: the item of the cursor,
    /// else the first item.
    fn selected(&self, rows: &[Row<'_>]) -> Option<usize> {
        let item_of = |id: &str| {
            rows.iter()
                .position(|row| row.item().is_some_and(|d| d.id == id))
        };
        self.cursor
            .as_deref()
            .and_then(item_of)
            .or_else(|| rows.iter().position(|row| row.item().is_some()))
    }

    /// The first line on the screen of a panel of `height` lines. The
    /// lines of the item with the first line `selected` stay on the
    /// screen. When the panel has no room for the two lines, the first
    /// line stays.
    fn offset(&self, rows: &[Row<'_>], height: usize, selected: Option<usize>) -> usize {
        let top = self.top.min(rows.len().saturating_sub(height));
        match selected {
            Some(first) => {
                let below = (last_line(rows, first) + 1).saturating_sub(height);
                top.max(below).min(first)
            }
            None => top,
        }
    }
}

impl App {
    /// The highlighted deployment of the panel.
    pub(super) fn highlighted_deployment(&self) -> Option<&Deployment> {
        let (width, _) = self.areas().right_size();
        let rows = rows(self, usize::from(width));
        rows.get(self.deployments.selected(&rows)?)?.item()
    }

    /// Gives the focus to the panel. A click on a line of an item
    /// highlights the item. A click uses the lines that were on the screen
    /// before the click.
    pub(super) fn highlight_deployment(&mut self, click: Option<u16>) {
        let Some(area) = self.areas().right else {
            return;
        };
        let rows = rows(self, usize::from(area.width));
        let state = &self.deployments;
        let selected = state.selected(&rows);
        let height = usize::from(area.height);
        let top = state.offset(&rows, height, selected.filter(|_| state.focus));
        let hit = click
            .and_then(|y| y.checked_sub(area.y))
            .map(|y| top + usize::from(y))
            .and_then(|i| match rows.get(i)? {
                Row::Item(..) => Some(i),
                // The first line of the item is above its URL.
                Row::Url(_) => i.checked_sub(1),
                Row::Text(_) => None,
            });
        let next = hit.or(selected);
        let cursor = next.and_then(|i| rows[i].item()).map(|d| d.id.clone());
        let top = state.offset(&rows, height, next);
        self.deployments.top = top;
        self.deployments.cursor = cursor;
        self.deployments.focus = true;
    }

    /// Moves the highlight by `delta` items. A negative value moves it up.
    /// The panel scrolls to keep the highlight on the screen.
    pub(super) fn move_deployment(&mut self, delta: isize) {
        let (width, height) = self.areas().right_size();
        let rows = rows(self, usize::from(width));
        let Some(mut at) = self.deployments.selected(&rows) else {
            return;
        };
        let item = |row: &Row| row.item().is_some();
        for _ in 0..delta.unsigned_abs() {
            let next = if delta < 0 {
                rows[..at].iter().rposition(item)
            } else {
                rows[at + 1..].iter().position(item).map(|i| at + 1 + i)
            };
            let Some(i) = next else { break };
            at = i;
        }
        let cursor = rows[at].item().map(|d| d.id.clone());
        // The first item shows with the lines above it.
        let top = if rows[..at].iter().any(item) {
            self.deployments
                .offset(&rows, usize::from(height), Some(at))
        } else {
            0
        };
        self.deployments.top = top;
        self.deployments.cursor = cursor;
    }
}

/// Draws the panel and its title. The panel has no view tabs. During the
/// focus, a band shows the lines of the highlighted item.
pub fn render(app: &App, area: Rect, buf: &mut Buffer) {
    let width = usize::from(area.width);
    buf.set_line(
        area.x - 1,
        area.y - 1,
        &title(app, width + 1),
        area.width + 1,
    );
    let rows = rows(app, width);
    let state = &app.deployments;
    let selected = state.selected(&rows).filter(|_| state.focus);
    let height = usize::from(area.height);
    let top = state.offset(&rows, height, selected);
    let hidden = rows.len().saturating_sub(top + height);
    let highlight = selected.map(|first| first..=last_line(&rows, first));
    for (y, (i, row)) in (area.y..area.bottom()).zip(rows.into_iter().enumerate().skip(top)) {
        let highlighted = highlight.as_ref().is_some_and(|lines| lines.contains(&i));
        let line = match row {
            Row::Text(line) => line,
            Row::Item(d, cells, columns) => item_line(d, &cells, columns, width),
            Row::Url(d) => url_line(d, width, highlighted),
        };
        if highlighted {
            let band = Rect::new(area.x - 1, y, area.width + 2, 1);
            buf.set_style(band, Style::new().bg(theme::SELECTION_BG));
        }
        buf.set_line(area.x, y, &line, area.width);
    }
    view::more(hidden, area, buf);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::app::{Level, Msg, update};
    use crate::tui::hit::{self, TreeLine};
    use crate::tui::testutil::{self, beads, clock, key, open_prs, press, sessions};
    use beadmux_core::config::PrScope;
    use chrono::Offset;
    use crossterm::event::{KeyCode, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::style::Color;

    fn terminal(app: &App) -> Terminal<TestBackend> {
        let mut term =
            Terminal::new(TestBackend::new(app.screen.width, app.screen.height)).unwrap();
        term.draw(|frame| {
            view::render(app, frame);
        })
        .unwrap();
        term
    }

    fn draw(app: &App) -> String {
        terminal(app).backend().to_string()
    }

    fn webapp() -> DeploymentsLink {
        DeploymentsLink {
            project: Some("webapp".to_owned()),
        }
    }

    /// An app with a link, the beads and the sessions. The first message
    /// starts the first load, so a load runs.
    fn linked(width: u16, height: u16) -> App {
        let mut init = testutil::init(width, height);
        init.deployments = Some(webapp());
        let mut app = App::new(init);
        update(&mut app, Msg::BeadsLoaded(Ok(beads())));
        update(&mut app, Msg::Sessions(sessions()));
        app
    }

    /// A deployment that became ready: the creation was `minutes` before
    /// [`clock`], and the build took 52 seconds.
    fn deployment(
        id: &str,
        branch: &str,
        state: DeploymentState,
        environment: Environment,
        minutes: i64,
    ) -> Deployment {
        let created_at = clock() - TimeDelta::minutes(minutes);
        Deployment {
            id: format!("dpl_{id}"),
            url: format!("https://webapp-{id}-example-team.vercel.app"),
            project: "webapp".to_owned(),
            state,
            environment,
            current: false,
            created_at,
            building_at: Some(created_at + TimeDelta::seconds(1)),
            ready_at: Some(created_at + TimeDelta::seconds(53)),
            branch: Some(branch.to_owned()),
            branch_url: None,
            commit: Some(format!("{id}{}", "0".repeat(37))),
            commit_subject: Some(format!("Change {id}")),
            pull_request: None,
            creator: Some("alice".to_owned()),
        }
    }

    fn ready(id: &str, branch: &str, environment: Environment, minutes: i64) -> Deployment {
        deployment(id, branch, DeploymentState::Ready, environment, minutes)
    }

    /// The current production deployment, 2 hours old.
    fn current() -> Deployment {
        let mut current = ready("ex1", "main", Environment::Production, 120);
        current.current = true;
        current
    }

    /// A build in progress of a preview deployment. The build started 59
    /// seconds before [`clock`].
    fn building() -> Deployment {
        let state = DeploymentState::Building;
        let mut building = deployment("ex6", "feat/login", state, Environment::Preview, 1);
        building.pull_request = Some(61);
        building.ready_at = None;
        building
    }

    /// Deployments for each group, not in the order of the creation: 2 in
    /// progress, 3 of the production environment, and 5 others. One of the
    /// others is an older deployment of the branch `bead/bdtest-a91`.
    fn sample() -> Vec<Deployment> {
        const DAY: i64 = 1440;
        let mut queued = deployment(
            "ex7",
            "main",
            DeploymentState::Queued,
            Environment::Production,
            0,
        );
        queued.created_at = clock() - TimeDelta::seconds(10);
        queued.building_at = None;
        queued.ready_at = None;
        let mut failed = deployment(
            "ex5",
            "main",
            DeploymentState::Error,
            Environment::Production,
            DAY + 30,
        );
        failed.ready_at = failed.building_at.map(|at| at + TimeDelta::seconds(8));
        let mut preview = ready("ex2", "bead/bdtest-a91", Environment::Preview, 30);
        preview.pull_request = Some(57);
        let older = ready("ex0", "bead/bdtest-a91", Environment::Preview, 180);
        let custom = ready(
            "ex3",
            "dev",
            Environment::Custom("dev".to_owned()),
            DAY + 60,
        );
        let mut blocked = deployment(
            "ex8",
            "feat/example",
            DeploymentState::Other("BLOCKED".to_owned()),
            Environment::Preview,
            107 * DAY,
        );
        blocked.pull_request = Some(57);
        blocked.building_at = None;
        blocked.ready_at = Some(blocked.created_at);
        let mut cancelled = deployment(
            "ex9",
            "feat/old",
            DeploymentState::Cancelled,
            Environment::Preview,
            3 * DAY,
        );
        cancelled.ready_at = None;
        vec![
            blocked,
            older,
            current(),
            building(),
            ready("ex4", "main", Environment::Production, 2 * DAY),
            custom,
            failed,
            cancelled,
            queued,
            preview,
        ]
    }

    fn loaded(app: &mut App, list: Vec<Deployment>) -> Vec<Cmd> {
        update(app, Msg::Deployments(Ok(list)))
    }

    fn failed(app: &mut App, error: VercelError) -> Vec<Cmd> {
        update(app, Msg::Deployments(Err(error.into())))
    }

    fn loads(cmds: &[Cmd]) -> bool {
        cmds.contains(&Cmd::LoadDeployments)
    }

    fn tick(seconds: i64) -> Msg {
        Msg::Tick(clock() + TimeDelta::seconds(seconds))
    }

    /// Selects the Deployments row from the first bead. The pull request
    /// section is off, so the row is directly above the first bead.
    fn select_row(app: &mut App) -> Vec<Cmd> {
        let cmds = press(app, 'k');
        assert!(app.deployments_selected());
        cmds
    }

    /// The line of the tree panel with the Deployments row, and the color
    /// of the first character of its summary.
    fn row(app: &App) -> (String, Option<Color>) {
        let tree = app.areas().tree.unwrap();
        let lines = hit::tree_lines(app, &app.rows());
        let index = lines
            .iter()
            .position(|line| *line == TreeLine::Deployments)
            .unwrap();
        let y = tree.y + u16::try_from(index).unwrap();
        let term = terminal(app);
        let buffer = term.backend().buffer();
        let cells: Vec<_> = (tree.x..tree.right()).map(|x| &buffer[(x, y)]).collect();
        let text: String = cells.iter().map(|cell| cell.symbol()).collect();
        let summary = cells
            .iter()
            .skip(TITLE.len() + 2)
            .find(|c| c.symbol() != " ");
        (text.trim_end().to_owned(), summary.map(|cell| cell.fg))
    }

    /// The lines of the right panel of a wide screen, without the borders.
    fn panel(app: &App) -> Vec<String> {
        let right = app.areas().right.unwrap();
        let term = terminal(app);
        let buffer = term.backend().buffer();
        (right.y..right.bottom())
            .map(|y| {
                let line: String = (right.x..right.right())
                    .map(|x| buffer[(x, y)].symbol())
                    .collect();
                line.trim_end().to_owned()
            })
            .collect()
    }

    fn flash_text(app: &App) -> &str {
        app.flash.as_ref().map_or("", |flash| flash.text.as_str())
    }

    #[test]
    fn the_row_shows_only_with_a_link_file_and_the_setting_auto() {
        let dir = tempfile::tempdir().unwrap();
        let auto = UiConfig::default();
        assert_eq!(auto.deployments, DeploymentsMode::Auto);
        let off = UiConfig {
            deployments: DeploymentsMode::Off,
            ..UiConfig::default()
        };
        assert_eq!(link(&auto, dir.path()), None, "no link file");
        std::fs::create_dir(dir.path().join(".vercel")).unwrap();
        std::fs::write(
            dir.path().join(".vercel/project.json"),
            r#"{"projectId":"prj_example/..","orgId":"team_example"}"#,
        )
        .unwrap();
        assert_eq!(link(&auto, dir.path()), None, "an id that is not valid");
        std::fs::write(
            dir.path().join(".vercel/project.json"),
            r#"{"projectId":"prj_example","orgId":"team_example","projectName":"webapp"}"#,
        )
        .unwrap();
        assert_eq!(link(&off, dir.path()), None, "the setting off");
        let found = link(&auto, dir.path());
        assert_eq!(found, Some(webapp()));

        for (link, shown) in [(found, true), (None, false)] {
            let mut init = testutil::init(120, 30);
            init.deployments = link;
            let mut app = App::new(init);
            let cmds = update(&mut app, Msg::BeadsLoaded(Ok(beads())));
            assert_eq!(loads(&cmds), shown, "the load at the start");
            assert_eq!(app.deployments_shown(), shown);
            let lines = hit::tree_lines(&app, &app.rows());
            assert_eq!(lines.contains(&TreeLine::Deployments), shown);
            assert_eq!(draw(&app).contains("▲ Deployments"), shown);
            if !shown {
                // No row and no load, also after the reload key.
                assert!(!loads(&update(&mut app, tick(600))));
                assert!(!loads(&press(&mut app, 'R')));
                press(&mut app, 'k');
                press(&mut app, 'k');
                assert!(app.activity_selected());
                press(&mut app, 'j');
                press(&mut app, 'j');
                assert!(app.selected_bead().is_some());
            }
        }
    }

    #[test]
    fn j_and_k_go_through_the_row_and_the_bead_keys_do_nothing() {
        let mut app = linked(120, 30);
        let without = testutil::loaded(120, 30);
        assert_eq!(app.tree_height() + 1, without.tree_height());
        press(&mut app, 'g');
        let mut path = Vec::new();
        for _ in 0..5 {
            press(&mut app, 'j');
            path.push(app.project_row());
        }
        assert_eq!(
            path,
            [
                Some(ProjectRow::Session),
                Some(ProjectRow::Activity),
                Some(ProjectRow::Queue),
                Some(ProjectRow::Deployments),
                None
            ]
        );
        assert!(app.selected_bead().is_some());
        select_row(&mut app);
        assert_eq!(app.selected_id(), None);
        assert!(!draw(&app).lines().next().unwrap().contains("Details"));
        for c in ['h', 'l', ' ', 'c', 'm', 'C', 'o', 'e', 'y'] {
            let cmds = press(&mut app, c);
            assert!(app.overlay.is_none() && app.deployments_selected(), "{c}");
            assert!(
                cmds.iter()
                    .all(|cmd| !matches!(cmd, Cmd::Bead(_) | Cmd::Copy { .. })),
                "{c}"
            );
        }
        press(&mut app, 'k');
        assert!(app.queue_selected());
        press(&mut app, 'k');
        assert!(app.activity_selected());
        press(&mut app, 'k');
        assert!(app.project_selected());
    }

    #[test]
    fn the_row_is_between_the_queue_and_the_pull_request_section() {
        let mut init = testutil::init(120, 40);
        init.ui.pull_requests = PrScope::Mine;
        init.deployments = Some(webapp());
        let mut app = App::new(init);
        update(&mut app, Msg::BeadsLoaded(Ok(beads())));
        let prs = Msg::PullRequests {
            scope: PrScope::Mine,
            result: Ok(open_prs()),
        };
        update(&mut app, prs);
        let lines = hit::tree_lines(&app, &app.rows());
        assert_eq!(
            lines[..7],
            [
                TreeLine::ProjectTitle,
                TreeLine::ProjectStart,
                TreeLine::Activity,
                TreeLine::Queue,
                TreeLine::Deployments,
                TreeLine::PrTitle,
                TreeLine::PrRow(0),
            ]
        );
        assert_eq!(lines[10], TreeLine::ProjectRule);
        press(&mut app, 'g');
        for _ in 0..4 {
            press(&mut app, 'j');
        }
        assert!(app.deployments_selected());
        press(&mut app, 'j');
        assert!(app.pr_title_selected());
        press(&mut app, 'k');
        assert!(app.deployments_selected());
    }

    #[test]
    fn a_click_selects_the_row_and_the_wheel_does_nothing_without_the_focus() {
        let mut app = linked(120, 30);
        let mouse = |kind, column, row| {
            Msg::Mouse(MouseEvent {
                kind,
                column,
                row,
                modifiers: KeyModifiers::NONE,
            })
        };
        let tree = app.areas().tree.unwrap();
        let click = MouseEventKind::Down(MouseButton::Left);
        update(&mut app, mouse(click, tree.x + 2, tree.y + 4));
        assert!(app.deployments_selected());
        let right = app.areas().right.unwrap();
        app.take_dirty();
        update(
            &mut app,
            mouse(MouseEventKind::ScrollDown, right.x, right.y),
        );
        assert!(app.deployments_selected() && !app.take_dirty());
        assert!(!app.right_has_keys());
        // A click in the panel gives the focus to the panel.
        update(&mut app, mouse(click, right.x, right.y));
        assert!(app.deployments_selected() && app.right_has_keys());
    }

    #[test]
    fn the_row_shows_one_summary_of_the_list() {
        let mut app = linked(120, 30);
        let (text, color) = row(&app);
        assert!(text.starts_with("▲ Deployments  "), "{text}");
        assert!(text.ends_with("  loading…"), "{text}");
        assert_eq!(color, Some(theme::FAINT));

        // The builds in progress come first.
        loaded(&mut app, sample());
        let (text, color) = row(&app);
        assert!(text.ends_with(" ◌ 2 building"), "{text}");
        assert_eq!(color, Some(theme::AMBER));

        // The newest production deployment failed.
        let mut list: Vec<Deployment> = sample()
            .into_iter()
            .filter(|d| !d.state.in_progress())
            .collect();
        let state = DeploymentState::Error;
        list.push(deployment(
            "ex10",
            "main",
            state,
            Environment::Production,
            5,
        ));
        loaded(&mut app, list.clone());
        let (text, color) = row(&app);
        assert!(text.ends_with(" ✕ failed"), "{text}");
        assert_eq!(color, Some(theme::RED));

        // An older production deployment that failed does not count.
        list.pop();
        list.push(ready("ex11", "main", Environment::Production, 5));
        loaded(&mut app, list);
        let (text, color) = row(&app);
        assert!(text.ends_with(" ✓ 2h"), "{text}");
        assert_eq!(color, Some(theme::GREEN));

        // No production deployment is the current one.
        loaded(&mut app, vec![building()]);
        loaded(
            &mut app,
            vec![ready("ex2", "feat/x", Environment::Preview, 30)],
        );
        assert_eq!(row(&app).0, "▲ Deployments");

        failed(&mut app, VercelError::NotInstalled);
        let (text, color) = row(&app);
        assert!(text.ends_with(" not available"), "{text}");
        assert_eq!(color, Some(theme::DIM));
    }

    #[test]
    fn the_panel_shows_the_three_groups() {
        let mut app = linked(126, 28);
        loaded(&mut app, sample());
        select_row(&mut app);
        let frame = draw(&app);
        let title = frame.lines().next().unwrap();
        assert!(
            title.contains(" Deployments · webapp · 2 in progress · 3 production · 4 preview "),
            "{title}"
        );
        assert!(!title.contains("Details") && !title.contains("stale"));
        let lines = panel(&app);
        let line = |text: &str| {
            lines
                .iter()
                .find(|line| line.contains(text))
                .unwrap_or_else(|| panic!("{text}\n{frame}"))
                .as_str()
        };
        // The build did not start: the time since the creation.
        let queued = line("◌ main ex70000 Change ex7");
        assert!(queued.ends_with(" production queued   10s"), "{queued}");
        let building = line("◌ feat/login #61 ex60000 Change ex6");
        assert!(building.ends_with(" building 59s"), "{building}");
        // The deployment is of the local day: the local time.
        let current = line("✓ main ex10000 Change ex1");
        assert!(current.ends_with(" current 08:04 52s"), "{current}");
        assert!(line("✕ main ex50000 Change ex5").ends_with("    1d  8s"));
        let preview = line("✓ bead/bdtest-a91 #57 ex20000 Change ex2");
        assert!(preview.ends_with(" 09:34 52s"), "{preview}");
        assert!(line("✓ dev ex30000 Change ex3").contains(" dev "));
        // A state that bdm does not know shows as its text.
        let blocked = line("? feat/example #57 ex80000 Change ex8");
        assert!(blocked.ends_with(" BLOCKED    107d"), "{blocked}");
        assert!(line("⊘ feat/old ex90000 Change ex9").contains(" cancelled "));
        // The older deployment of a branch does not show.
        assert!(!frame.contains("ex0"), "{frame}");
        let headings: Vec<usize> = ["In progress · 2", "Production · 3", "Preview · 4"]
            .iter()
            .map(|heading| lines.iter().position(|l| l == heading).unwrap())
            .collect();
        assert_eq!(headings, [0, 5, 12]);
        // The current production deployment is first in its group.
        assert_eq!(lines[6], current);
        assert_eq!(lines[7], "    https://webapp-ex1-example-team.vercel.app");
        insta::assert_snapshot!(frame);
    }

    #[test]
    fn a_failed_deployment_is_red_and_the_url_is_faint() {
        let mut app = linked(126, 28);
        loaded(&mut app, sample());
        select_row(&mut app);
        let lines = panel(&app);
        let right = app.areas().right.unwrap();
        let term = terminal(&app);
        let buffer = term.backend().buffer();
        let colors = |text: &str| -> Vec<Color> {
            let index = lines.iter().position(|l| l.contains(text)).unwrap();
            let y = right.y + u16::try_from(index).unwrap();
            (right.x..right.right())
                .map(|x| &buffer[(x, y)])
                .filter(|cell| cell.symbol() != " ")
                .map(|cell| cell.fg)
                .collect()
        };
        let failed = colors("Change ex5");
        assert!(failed.iter().all(|color| *color == theme::RED));
        let url = colors("https://webapp-ex5-example-team.vercel.app");
        assert!(url.iter().all(|color| *color == theme::FAINT));
        let building = colors("Change ex6");
        assert_eq!(building[0], theme::AMBER);
        let current = colors("Change ex1");
        assert_eq!(current[0], theme::GREEN);
        assert!(current.contains(&theme::ACCENT) && !current.contains(&theme::RED));
    }

    #[test]
    fn the_production_group_has_at_most_5_rows_and_the_current_one_first() {
        let mut list: Vec<Deployment> = (1..=8)
            .map(|n| {
                let id = format!("p{n}");
                ready(&id, "main", Environment::Production, n * 10)
            })
            .collect();
        list[6].current = true;
        let grouped = groups(&list);
        let ids = |group: usize| -> Vec<&str> {
            grouped[group].1.iter().map(|d| d.id.as_str()).collect()
        };
        assert!(ids(0).is_empty());
        assert_eq!(ids(1), ["dpl_p7", "dpl_p1", "dpl_p2", "dpl_p3", "dpl_p4"]);
        assert!(ids(2).is_empty());

        // The newest deployment of a branch that is not in progress shows
        // in Preview. A custom environment has its own branches.
        let custom = || Environment::Custom("dev".to_owned());
        let mut running = building();
        running.branch = Some("feat/x".to_owned());
        let mut no_branch = ready("n1", "", Environment::Preview, 3);
        no_branch.branch = None;
        let mut no_branch_older = ready("n2", "", Environment::Preview, 4);
        no_branch_older.branch = None;
        let list = vec![
            running,
            ready("a1", "feat/x", Environment::Preview, 2),
            no_branch,
            no_branch_older,
            ready("a2", "feat/x", Environment::Preview, 5),
            ready("c1", "feat/x", custom(), 6),
            ready("c2", "feat/x", custom(), 7),
        ];
        let grouped = groups(&list);
        let ids = |group: usize| -> Vec<&str> {
            grouped[group].1.iter().map(|d| d.id.as_str()).collect()
        };
        assert_eq!(ids(0), ["dpl_ex6"]);
        assert_eq!(ids(2), ["dpl_a1", "dpl_n1", "dpl_c1"]);
    }

    #[test]
    fn a_narrow_panel_hides_the_build_time_then_the_mark_then_the_state() {
        let state = DeploymentState::Cancelled;
        let custom = Environment::Custom("dev".to_owned());
        let d = deployment("ex9", "feat/old", state, custom, 3 * 1440);
        let cells = [Cells::of(&d, clock(), Utc.fix())];
        let all = Columns {
            mark: 3,
            state: 9,
            time: 2,
            build: 3,
        };
        for (width, columns) in [
            (49, all),
            (48, Columns { build: 0, ..all }),
            (45, Columns { build: 0, ..all }),
            (
                44,
                Columns {
                    build: 0,
                    mark: 0,
                    ..all
                },
            ),
            (
                40,
                Columns {
                    time: 2,
                    ..Columns::default()
                },
            ),
        ] {
            assert_eq!(Columns::of(&cells, width), columns, "{width}");
            let line = item_line(&d, &cells[0], columns, width);
            assert_eq!(line.width(), width, "{line}");
        }
        let line = item_line(&d, &cells[0], all, 52);
        assert_eq!(
            line.to_string(),
            "  ⊘ feat/old ex90000 Change ex9 dev cancelled 3d 52s"
        );
        let mut long = d.clone();
        long.branch = Some("feat/a-branch-with-a-very-long-name".to_owned());
        long.commit_subject = Some("A commit message that does not fit in the line".to_owned());
        let line = item_line(&long, &cells[0], all, 70);
        assert_eq!(
            line.to_string(),
            "  ⊘ feat/a-branch-with-a-ve… ex90000 A commit me… dev cancelled 3d 52s"
        );
    }

    #[test]
    fn an_empty_list_shows_one_line_and_the_title_uses_the_name_of_the_list() {
        let mut app = linked(120, 30);
        loaded(&mut app, Vec::new());
        select_row(&mut app);
        let frame = draw(&app);
        assert!(
            frame
                .lines()
                .next()
                .unwrap()
                .contains(" Deployments · webapp ─")
        );
        assert_eq!(panel(&app)[..2], ["The project has no deployments.", ""]);
        assert_eq!(row(&app).0, "▲ Deployments");

        // A link file without the project name.
        let mut init = testutil::init(120, 30);
        init.deployments = Some(DeploymentsLink { project: None });
        let mut app = App::new(init);
        update(&mut app, Msg::BeadsLoaded(Ok(beads())));
        select_row(&mut app);
        let frame = draw(&app);
        assert!(frame.lines().next().unwrap().contains(" Deployments ─"));
        assert_eq!(panel(&app)[..2], ["Loading the deployments…", ""]);
        let mut shop = current();
        shop.project = "shop".to_owned();
        loaded(&mut app, vec![shop]);
        let frame = draw(&app);
        let title = frame.lines().next().unwrap();
        assert!(
            title.contains(" Deployments · shop · 1 production ─"),
            "{title}"
        );
    }

    #[test]
    fn a_list_that_is_not_available_shows_the_reason_and_stops_the_loads_until_r() {
        for (error, reason) in [
            (VercelError::NotInstalled, "is not installed."),
            (VercelError::NoJson, "Update the Vercel CLI."),
        ] {
            let mut app = linked(126, 28);
            loaded(&mut app, sample());
            select_row(&mut app);
            assert!(loads(&update(&mut app, tick(10))));
            let text = error.to_string();
            assert!(!loads(&failed(&mut app, error)));
            assert!(app.flash.is_none());
            let frame = draw(&app);
            assert!(row(&app).0.ends_with(" not available"));
            let title = frame.lines().next().unwrap();
            assert!(title.contains(" Deployments · webapp · not available ─"));
            let lines = panel(&app).join(" ");
            let shown = format!("The deployments are not available: {text}.");
            assert!(lines.starts_with(&shown), "{lines}");
            assert!(lines.contains(reason), "{lines}");
            assert!(lines.contains("Press R to load the deployments again."));
            assert!(!lines.contains("Change ex1"), "{lines}");
            assert!(!loads(&update(&mut app, tick(600))));
            assert!(loads(&press(&mut app, 'R')));
            loaded(&mut app, sample());
            assert!(panel(&app).join(" ").contains("Change ex1"));
        }
    }

    #[test]
    fn an_error_keeps_the_last_list_and_the_status_bar_shows_it_one_time() {
        let error = || VercelError::Failed {
            command: "vercel list --json --limit 50".to_owned(),
            message: "Error: The token is not valid.\nRun `vercel login`.".to_owned(),
        };
        let message = "Cannot list the deployments: `vercel list --json --limit 50` failed: \
                       Error: The token is not valid. Run `vercel login`.";
        let mut app = linked(126, 28);
        select_row(&mut app);
        // An error before the first list.
        failed(&mut app, error());
        assert_eq!(flash_text(&app), message);
        assert_eq!(app.flash.as_ref().unwrap().level, Level::Error);
        assert!(row(&app).0.ends_with(" error"));
        assert!(draw(&app).lines().next().unwrap().contains("· error ─"));
        assert!(panel(&app)[0].starts_with("Cannot list the deployments: `vercel list"));

        loaded(&mut app, sample());
        assert!(!panel(&app).join(" ").contains("Cannot list"));
        assert!(!draw(&app).lines().next().unwrap().contains("error"));
        update(&mut app, tick(20));
        assert!(app.flash.is_none());
        failed(&mut app, error());
        assert_eq!(flash_text(&app), message);
        let frame = draw(&app);
        let title = frame.lines().next().unwrap();
        assert!(
            title.contains(" Deployments · webapp · stale · 2 in progress · 3 production "),
            "{title}"
        );
        let lines = panel(&app);
        assert!(
            lines[0].starts_with("Cannot list the deployments:"),
            "{frame}"
        );
        assert!(
            lines.iter().any(|line| line.contains("Change ex1")),
            "{frame}"
        );
        assert!(row(&app).0.ends_with(" ◌ 2 building"));

        // The same error shows one time. The loads continue.
        assert!(loads(&update(&mut app, tick(30))));
        assert!(app.flash.is_none());
        failed(&mut app, error());
        assert!(app.flash.is_none());
        assert!(draw(&app).lines().next().unwrap().contains("stale"));
        assert!(loads(&update(&mut app, tick(40))));
        loaded(&mut app, sample());
        assert!(!draw(&app).contains("stale"));
    }

    #[test]
    fn a_long_error_text_with_control_characters_becomes_one_short_line() {
        let stderr = format!("\u{1b}[31mError:\u{1b}[0m\r\n{}", "word ".repeat(200));
        let mut state = DeploymentsState::new(Some(webapp()));
        let error = VercelError::Failed {
            command: "vercel list".to_owned(),
            message: stderr,
        };
        let message = state.on_result(Err(error.into()), clock()).unwrap();
        assert!(
            message.starts_with(
                "Cannot list the deployments: `vercel list` failed: [31mError:[0m word"
            )
        );
        assert!(message.chars().all(|c| !c.is_control()));
        let text = state.error.as_deref().unwrap();
        assert_eq!(text::width(text), MAX_ERROR);
        assert!(text.ends_with('…'));
    }

    #[test]
    fn the_next_load_starts_after_10_seconds_for_a_build_or_the_panel_else_after_60_seconds() {
        let mut init = testutil::init(120, 30);
        init.deployments = Some(webapp());
        let mut app = App::new(init);
        assert!(loads(&update(&mut app, Msg::BeadsLoaded(Ok(beads())))));
        // One load runs at a time.
        assert!(!loads(&update(&mut app, tick(300))));

        // No build is in progress, and the panel is not on the screen.
        loaded(&mut app, vec![current()]);
        assert!(!loads(&update(&mut app, tick(359))));
        assert!(loads(&update(&mut app, tick(360))));

        // A build is in progress.
        loaded(&mut app, vec![current(), building()]);
        assert!(!loads(&update(&mut app, tick(369))));
        assert!(loads(&update(&mut app, tick(370))));

        // The build ended, and the panel is on the screen.
        loaded(&mut app, vec![current()]);
        assert!(!loads(&select_row(&mut app)));
        assert!(!loads(&update(&mut app, tick(379))));
        assert!(loads(&update(&mut app, tick(380))));

        // The selection goes to a bead.
        loaded(&mut app, vec![current()]);
        press(&mut app, 'j');
        assert!(!app.deployments_selected());
        assert!(!loads(&update(&mut app, tick(439))));
        assert!(loads(&update(&mut app, tick(440))));
    }

    #[test]
    fn in_a_one_panel_layout_only_the_shown_panel_gives_the_10_second_cycle() {
        let mut app = linked(80, 30);
        loaded(&mut app, vec![current()]);
        select_row(&mut app);
        assert!(!app.right_visible());
        assert!(!loads(&update(&mut app, tick(59))));
        assert!(loads(&update(&mut app, key(KeyCode::Tab))));
        assert!(app.right_visible());
        loaded(&mut app, vec![current()]);
        assert!(!loads(&update(&mut app, tick(68))));
        assert!(loads(&update(&mut app, tick(69))));
        let frame = draw(&app);
        assert!(frame.contains("✓ main ex10000 Change ex1"), "{frame}");
    }

    #[test]
    fn the_reload_key_loads_the_list_again_also_while_a_load_runs() {
        let mut app = linked(120, 30);
        // A load runs: the list loads again after its result.
        let cmds = press(&mut app, 'R');
        assert!(cmds.contains(&Cmd::ReloadBeads) && !loads(&cmds));
        assert!(loads(&loaded(&mut app, vec![current()])));
        assert!(!loads(&loaded(&mut app, vec![current()])));
        assert!(loads(&press(&mut app, 'R')));
    }

    #[test]
    fn a_tick_draws_the_time_of_a_build_in_progress_again() {
        let mut app = linked(126, 28);
        loaded(&mut app, vec![current(), building()]);
        select_row(&mut app);
        assert!(panel(&app)[1].ends_with(" building 59s"));
        app.take_dirty();
        update(&mut app, tick(1));
        assert!(app.take_dirty());
        assert!(panel(&app)[1].ends_with(" building 1m00s"));
    }

    #[test]
    fn the_status_bar_and_the_help_show_the_reload_key() {
        let status = |app: &App| {
            let frame = draw(app);
            frame.lines().rev().nth(1).unwrap().to_owned()
        };
        let mut app = linked(120, 30);
        select_row(&mut app);
        let hints = status(&app);
        assert!(hints.contains(" R reload  / filter  "), "{hints}");
        assert!(hints.contains("  q quit  ? help "), "{hints}");
        // A high screen shows all rows of the help.
        let mut app = linked(120, 140);
        press(&mut app, '?');
        let help = draw(&app);
        assert!(
            help.contains("R           Reload the beads, the pull requests and the deployments"),
            "{help}"
        );

        // `tab` shows the panel when the screen shows one panel.
        let mut app = linked(80, 30);
        select_row(&mut app);
        let hints = status(&app);
        assert!(hints.contains(" R reload  tab view  "), "{hints}");
    }
}

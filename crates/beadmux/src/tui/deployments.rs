//! Deployments in the project section: the row `▲ Deployments`, its
//! summary, the panel, the loads and the highlight of the focus.
//! [`beadmux_core::deployments`] is the model, and [`beadmux_core::vercel`]
//! is the source.

use std::path::Path;

use beadmux_core::config::{DeploymentsMode, UiConfig};
use beadmux_core::deployments::{Deployment, DeploymentState, Environment};
use beadmux_core::usage::Feature;
use beadmux_core::vercel::{self, VercelError};
use chrono::{DateTime, FixedOffset, TimeDelta, Utc};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};

use super::app::{App, Cmd, ProjectRow};
use super::text::{self, DocLine};
use super::{hit, layout, theme, view};

/// The text of the row, and the title of the panel.
const TITLE: &str = "Deployments";

/// The time from a result to the next load while a deployment is in
/// progress or while the panel is on the screen. A build can take less
/// than [`IDLE_INTERVAL`].
const ACTIVE_INTERVAL: TimeDelta = TimeDelta::seconds(10);
/// The time from a result to the next load at other times.
const IDLE_INTERVAL: TimeDelta = TimeDelta::seconds(60);
/// The time from a result of the list of an environment to the next load of
/// this list. A promotion or a rollback changes the current deployment
/// without a new deployment, so the main list does not always show it.
const ENVIRONMENT_INTERVAL: TimeDelta = TimeDelta::minutes(5);

/// The most rows of the section of the production environment or of a
/// custom environment.
const ENVIRONMENT_ROWS: usize = 10;
/// The columns of a deployment before its left part: the indent, the state
/// glyph and a space.
const ITEM_INDENT: usize = 4;
/// The longest branch name of a deployment, in columns.
const MAX_BRANCH: usize = 24;
/// The columns that the right columns leave for the branch, the pull
/// request and the commit message of a deployment. With less room, the
/// panel hides right columns.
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

/// One list of the Vercel CLI and its loads: the main list or the list of
/// an environment.
#[derive(Debug)]
struct Source {
    /// The list loads at the next free time.
    due: bool,
    /// The clock when the last result came.
    loaded_at: Option<DateTime<Utc>>,
    /// The last list, the newest deployment first.
    list: Option<Vec<Deployment>>,
    /// The number of the result with `list`. A newer result has a higher
    /// number.
    number: u64,
    /// The error of the last load. The last list stays.
    error: Option<String>,
}

impl Source {
    /// A list that did not load.
    fn new() -> Self {
        Self {
            due: true,
            loaded_at: None,
            list: None,
            number: 0,
            error: None,
        }
    }

    fn deployments(&self) -> &[Deployment] {
        self.list.as_deref().unwrap_or_default()
    }

    /// True when the list must load at the clock `now`.
    fn must_load(&self, now: DateTime<Utc>, interval: TimeDelta) -> bool {
        self.due || self.loaded_at.is_some_and(|at| now - at >= interval)
    }

    /// True when the main list shows that this list of `environment` is out
    /// of date: a deployment of the environment is newer than each
    /// deployment of this list, or a deployment of this list has another
    /// state or another value of `current`.
    fn is_old(&self, environment: &Environment, main: &[Deployment]) -> bool {
        let list = self.deployments();
        let newest = list.first().map(|d| d.created_at);
        main.iter()
            .any(|d| match list.iter().find(|known| is_same(known, d)) {
                Some(known) => known.state != d.state || known.current != d.current,
                None => d.environment == *environment && newest.is_none_or(|at| d.created_at > at),
            })
    }
}

/// True when two lists have the same deployment. A deployment without an id
/// has an empty id, so the id alone is not sufficient.
fn is_same(a: &Deployment, b: &Deployment) -> bool {
    a.id == b.id && a.url == b.url && a.created_at == b.created_at
}

/// The custom environments of the deployments of `list`.
fn custom_environments(list: &[Deployment]) -> impl Iterator<Item = &Environment> {
    list.iter()
        .map(|d| &d.environment)
        .filter(|environment| matches!(environment, Environment::Custom(_)))
}

/// The deployments of the project that the project root links.
#[derive(Debug)]
pub struct DeploymentsState {
    /// The project root has a link. Without a link, the project section has
    /// no Deployments row and no load starts.
    linked: bool,
    /// The project name of the link file.
    project: Option<String>,
    /// A call of the Vercel CLI runs. Only one call runs at a time.
    loading: bool,
    /// The newest deployments of all environments.
    main: Source,
    /// The names of the custom environments load at the next free time.
    names_due: bool,
    /// The list of the production environment, then the list of each custom
    /// environment in the order of the names.
    environments: Vec<(Environment, Source)>,
    /// The number of the last result.
    results: u64,
    /// The deployments of all lists, the newest first. Each deployment is
    /// in it one time, from the newest result. `None` before the first main
    /// list, when the other lists have no deployment.
    list: Option<Vec<Deployment>>,
    /// The reason when the main list is not available: no list, and no load
    /// until `R`.
    unavailable: Option<String>,
    /// The panel has the focus: the keys move the highlight.
    pub focus: bool,
    /// The highlighted item. The highlight stays on this item when a load
    /// changes the lines above it.
    cursor: Option<Item>,
    /// The sections that the operator opened or closed, so that they are
    /// not in their state of the start ([`Self::is_open`]).
    changed: Vec<Environment>,
    /// The first line of the panel on the screen.
    top: usize,
}

impl DeploymentsState {
    pub fn new(link: Option<DeploymentsLink>) -> Self {
        Self {
            linked: link.is_some(),
            project: link.and_then(|link| link.project),
            loading: false,
            main: Source::new(),
            names_due: true,
            environments: vec![(Environment::Production, Source::new())],
            results: 0,
            list: None,
            unavailable: None,
            focus: false,
            cursor: None,
            changed: Vec::new(),
            top: 0,
        }
    }

    /// `R`: all lists and the names of the custom environments load again,
    /// also after a main list that is not available. A load that runs now
    /// starts again after its result.
    pub fn reload(&mut self) {
        self.unavailable = None;
        self.main.due = true;
        self.names_due = true;
        for (_, source) in &mut self.environments {
            source.due = true;
        }
    }

    /// The next call of the Vercel CLI at the clock `now`: the main list,
    /// then the names of the custom environments, then the lists of the
    /// environments. `interval` is the cycle of the main list.
    fn next_load(&mut self, now: DateTime<Utc>, interval: TimeDelta) -> Option<Cmd> {
        if !self.linked || self.loading || self.unavailable.is_some() {
            return None;
        }
        let cmd = if self.main.must_load(now, interval) {
            self.main.due = false;
            Cmd::LoadDeployments
        } else if std::mem::take(&mut self.names_due) {
            Cmd::LoadCustomEnvironments
        } else {
            let (environment, source) = self
                .environments
                .iter_mut()
                .find(|(_, source)| source.must_load(now, ENVIRONMENT_INTERVAL))?;
            source.due = false;
            Cmd::LoadEnvironmentDeployments(environment.clone())
        };
        self.loading = true;
        Some(cmd)
    }

    /// The result of a load of the main list at the clock `now`. An error
    /// keeps the last list. Returns the message for the status bar when the
    /// error is a new one.
    pub fn on_result(
        &mut self,
        result: Result<Vec<Deployment>, DeploymentsError>,
        now: DateTime<Utc>,
    ) -> Option<String> {
        self.loading = false;
        if let Err(error) = &result
            && error.unavailable
        {
            self.unavailable = Some(one_line(&error.text));
            self.list = None;
            let environments = self.environments.iter_mut().map(|(_, source)| source);
            for source in std::iter::once(&mut self.main).chain(environments) {
                source.list = None;
                source.error = None;
            }
            return None;
        }
        let is_list = result.is_ok();
        let message = self.store(None, result, now);
        if is_list {
            let custom: Vec<_> = custom_environments(self.main.deployments())
                .cloned()
                .collect();
            self.add_environments(custom);
            for (environment, source) in &mut self.environments {
                source.due |= source.is_old(environment, self.main.deployments());
            }
        }
        message
    }

    /// The result of a load of the list of `environment`, as
    /// [`Self::on_result`]. Each error keeps the last list: only the main
    /// list tells that the deployments are not available.
    pub fn on_environment_result(
        &mut self,
        environment: &Environment,
        mut result: Result<Vec<Deployment>, DeploymentsError>,
        now: DateTime<Utc>,
    ) -> Option<String> {
        self.loading = false;
        if let Ok(list) = &mut result {
            list.retain(|d| d.environment == *environment);
        }
        self.store(Some(environment), result, now)
    }

    /// The names of the custom environments. An error keeps the last names:
    /// a Vercel CLI can be without this command. An environment that is not
    /// in the names and not in the main list goes away.
    pub fn on_custom_environments(&mut self, result: Result<Vec<String>, String>) {
        self.loading = false;
        let Ok(names) = result else {
            return;
        };
        let mut known: Vec<_> = names.into_iter().map(Environment::Custom).collect();
        known.extend(custom_environments(self.main.deployments()).cloned());
        self.environments.retain(|(environment, _)| {
            *environment == Environment::Production || known.contains(environment)
        });
        self.add_environments(known);
        self.merge();
    }

    /// Adds a list for each custom environment that has no list.
    fn add_environments(&mut self, custom: Vec<Environment>) {
        for environment in custom {
            if !self
                .environments
                .iter()
                .any(|(known, _)| *known == environment)
            {
                self.environments.push((environment, Source::new()));
            }
        }
        // `None` is the first: the production environment.
        self.environments
            .sort_by_cached_key(|(environment, _)| match environment {
                Environment::Custom(name) => Some(name.clone()),
                Environment::Production | Environment::Preview => None,
            });
    }

    /// Keeps the result of the main list (`None`) or of the list of an
    /// environment. Returns the message for the status bar when no list had
    /// this error before.
    fn store(
        &mut self,
        environment: Option<&Environment>,
        result: Result<Vec<Deployment>, DeploymentsError>,
        now: DateTime<Utc>,
    ) -> Option<String> {
        let result = result.map_err(|error| one_line(&error.text));
        let message = result
            .as_ref()
            .err()
            .filter(|text| !self.errors().contains(&text.as_str()))
            .map(|text| format!("Cannot list the deployments: {text}"));
        let source = match environment {
            None => &mut self.main,
            Some(environment) => {
                let mut lists = self.environments.iter_mut();
                &mut lists.find(|(known, _)| known == environment)?.1
            }
        };
        source.loaded_at = Some(now);
        match result {
            Ok(mut list) => {
                list.sort_by_key(|d| std::cmp::Reverse(d.created_at));
                self.results += 1;
                source.number = self.results;
                source.list = Some(list);
                source.error = None;
                self.merge();
            }
            Err(text) => source.error = Some(text),
        }
        message
    }

    /// The main list, then the lists of the environments.
    fn sources(&self) -> impl Iterator<Item = &Source> {
        std::iter::once(&self.main).chain(self.environments.iter().map(|(_, source)| source))
    }

    /// Makes `list` from all lists. The newer result gives a deployment
    /// that two lists have.
    fn merge(&mut self) {
        let mut sources: Vec<&Source> = self.sources().collect();
        sources.sort_by_key(|source| std::cmp::Reverse(source.number));
        let mut list: Vec<Deployment> = Vec::new();
        for d in sources.into_iter().flat_map(Source::deployments) {
            if !list.iter().any(|known| is_same(known, d)) {
                list.push(d.clone());
            }
        }
        list.sort_by_key(|d| std::cmp::Reverse(d.created_at));
        self.list = (self.main.list.is_some() || !list.is_empty()).then_some(list);
        self.settle();
    }

    /// The errors of the last loads, each text one time.
    fn errors(&self) -> Vec<&str> {
        let mut errors = Vec::new();
        for error in self.sources().filter_map(|source| source.error.as_deref()) {
            if !errors.contains(&error) {
                errors.push(error);
            }
        }
        errors
    }

    /// The number of deployments in progress of all lists.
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

    /// Starts the next load ([`DeploymentsState::next_load`]). The main list
    /// loads at the start, then [`ACTIVE_INTERVAL`] after its last result
    /// while a deployment is in progress or while the panel is on the
    /// screen, else [`IDLE_INTERVAL`] after its last result. One load at a
    /// time. Without a link, and while the main list is not available, no
    /// load starts. Ends the focus when the panel is not on the screen.
    pub(super) fn sync_deployments(&mut self, cmds: &mut Vec<Cmd>) {
        if !self.deployments_selected() || !self.right_visible() {
            self.deployments.focus = false;
            self.deployments.top = 0;
        }
        let visible = self.deployments_visible();
        let state = &mut self.deployments;
        let interval = if visible || state.in_progress() > 0 {
            ACTIVE_INTERVAL
        } else {
            IDLE_INTERVAL
        };
        cmds.extend(state.next_load(self.clock, interval));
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
            times.extend(list.iter().map(|d| age_text(d, self.clock)));
        }
        times
    }
}

/// An item of the highlight.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Item {
    /// The heading of the section of an environment.
    Heading(Environment),
    /// A deployment: its environment and its id.
    Deployment(Environment, String),
}

impl Item {
    fn of(d: &Deployment) -> Self {
        Self::Deployment(d.environment.clone(), d.id.clone())
    }

    /// The environment of the section with the item.
    fn section(&self) -> &Environment {
        match self {
            Self::Heading(environment) | Self::Deployment(environment, _) => environment,
        }
    }
}

/// The section of one environment.
struct Section<'a> {
    environment: Environment,
    /// The rows of the open section, the newest deployment first.
    rows: Vec<&'a Deployment>,
    /// The index of the current deployment in `rows`.
    current: Option<usize>,
}

impl<'a> Section<'a> {
    /// The section of `environment`, from `list`, which has the newest
    /// deployment first. `None` when the list has no deployment of the
    /// environment.
    fn of(environment: Environment, list: &'a [Deployment]) -> Option<Self> {
        let mut rows: Vec<&Deployment> = list
            .iter()
            .filter(|d| d.environment == environment)
            .collect();
        let mut current = match &environment {
            Environment::Production => rows.iter().position(|d| d.current),
            // Vercel sets `current` only on a production deployment.
            Environment::Custom(_) => rows.iter().position(|d| d.state == DeploymentState::Ready),
            Environment::Preview => None,
        };
        if environment == Environment::Preview {
            let mut branches: Vec<Option<&str>> = Vec::new();
            rows.retain(|d| {
                let branch = d.branch.as_deref();
                let newest = !branches.contains(&branch);
                if newest {
                    branches.push(branch);
                }
                newest
            });
        } else {
            if let Some(index) = current.filter(|index| *index >= ENVIRONMENT_ROWS) {
                rows.swap(ENVIRONMENT_ROWS - 1, index);
                current = Some(ENVIRONMENT_ROWS - 1);
            }
            rows.truncate(ENVIRONMENT_ROWS);
        }
        (!rows.is_empty()).then_some(Self {
            environment,
            rows,
            current,
        })
    }

    fn name(&self) -> &str {
        match &self.environment {
            Environment::Production => "Production",
            Environment::Preview => "Preview",
            Environment::Custom(name) => name,
        }
    }

    /// The rows that the open or the closed section shows. A closed
    /// environment section ends at the current deployment, or after the
    /// first row. A closed `Preview` has only the deployments in progress.
    fn shown(&self, open: bool) -> Vec<&'a Deployment> {
        let mut rows = self.rows.clone();
        if !open {
            if self.environment == Environment::Preview {
                rows.retain(|d| d.state.in_progress());
            } else {
                rows.truncate(self.current.unwrap_or(0) + 1);
            }
        }
        rows
    }

    /// True when the deployments show their branch: in `Preview`, and in a
    /// section with more than one branch.
    fn shows_branch(&self) -> bool {
        self.environment == Environment::Preview
            || self.rows.windows(2).any(|d| d[0].branch != d[1].branch)
    }
}

/// The sections of `list` in their order: `Production`, the custom
/// environments in the order of their names, and `Preview`. A section
/// without deployments is not in the result.
fn sections(list: &[Deployment]) -> Vec<Section<'_>> {
    let mut names: Vec<&str> = list
        .iter()
        .filter_map(|d| match &d.environment {
            Environment::Custom(name) => Some(name.as_str()),
            Environment::Production | Environment::Preview => None,
        })
        .collect();
    names.sort_unstable();
    names.dedup();
    let custom = names
        .into_iter()
        .map(|name| Environment::Custom(name.to_owned()));
    std::iter::once(Environment::Production)
        .chain(custom)
        .chain([Environment::Preview])
        .filter_map(|environment| Section::of(environment, list))
        .collect()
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

/// The text of the age column. A deployment in progress shows the time since
/// the build start, or since the creation when the build did not start.
fn age_text(d: &Deployment, clock: DateTime<Utc>) -> String {
    if d.state.in_progress() {
        duration(clock - d.building_at.unwrap_or(d.created_at))
    } else {
        text::coarse_age(clock - d.created_at)
    }
}

/// The right cells of a deployment.
struct Cells {
    /// `current` on the current deployment of its section.
    mark: &'static str,
    /// The word of the state ([`state_mark`]).
    state: Option<(String, Style)>,
    /// The local time of the creation. Empty for a deployment in progress.
    date: String,
    age: String,
}

impl Cells {
    fn of(d: &Deployment, current: bool, clock: DateTime<Utc>, offset: FixedOffset) -> Self {
        let (_, style, word) = state_mark(&d.state);
        let date = if d.state.in_progress() {
            String::new()
        } else {
            let created = d.created_at.with_timezone(&offset);
            created.format("%m-%d %H:%M").to_string()
        };
        Self {
            mark: if current { "current" } else { "" },
            state: word.map(|word| (word.to_owned(), style)),
            date,
            age: age_text(d, clock),
        }
    }
}

/// The widths of the right columns of the deployments of one section. A
/// column of 0 does not show.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Columns {
    mark: usize,
    state: usize,
    date: usize,
    age: usize,
}

impl Columns {
    /// The columns of `cells` in a panel of `width` columns. When the left
    /// part of a deployment would get less than [`MIN_LEFT`] columns, the
    /// date does not show, then the mark, then the state.
    fn of(cells: &[Cells], width: usize) -> Self {
        let widest = |cell: fn(&Cells) -> &str| {
            let widths = cells.iter().map(|cells| text::width(cell(cells)));
            widths.max().unwrap_or(0)
        };
        let mut columns = Self {
            mark: widest(|c| c.mark),
            state: widest(|c| c.state.as_ref().map_or("", |(word, _)| word)),
            date: widest(|c| &c.date),
            age: widest(|c| &c.age),
        };
        let fits = |columns: &Self| ITEM_INDENT + MIN_LEFT + columns.width() <= width;
        if !fits(&columns) {
            columns.date = 0;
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
        [self.mark, self.state, self.date, self.age]
            .into_iter()
            .filter(|column| *column > 0)
            .map(|column| column + 1)
            .sum()
    }
}

/// One line of the panel.
enum Row<'a> {
    Text(Line<'static>),
    /// The heading of the section of an environment.
    Heading(Environment, Line<'static>),
    /// The line of a deployment.
    Item(&'a Deployment, Line<'static>),
    /// The second line of the highlighted deployment.
    Detail(Line<'static>),
}

impl Row<'_> {
    /// The item of the highlight that starts on this line.
    fn item(&self) -> Option<Item> {
        match self {
            Self::Heading(environment, _) => Some(Item::Heading(environment.clone())),
            Self::Item(d, _) => Some(Item::of(d)),
            Self::Text(_) | Self::Detail(_) => None,
        }
    }
}

/// The last line of the item with the first line `first`.
fn last_line(rows: &[Row<'_>], first: usize) -> usize {
    first + usize::from(matches!(rows.get(first + 1), Some(Row::Detail(_))))
}

/// The heading of a section: the arrow of the tree, the name and the number
/// of rows of the open section.
fn heading_line(section: &Section<'_>, open: bool) -> Line<'static> {
    Line::from(vec![
        Span::styled(if open { "▾ " } else { "▸ " }, theme::accent()),
        Span::styled(section.name().to_owned(), theme::heading()),
        Span::styled(format!(" · {}", section.rows.len()), theme::dim()),
    ])
}

/// The line of a deployment: the state glyph, the branch when `branch` is
/// true, the pull request number and the first line of the commit message,
/// then the right columns. A long branch and a long message lose their end.
fn item_line(
    d: &Deployment,
    branch: bool,
    cells: &Cells,
    columns: Columns,
    width: usize,
) -> Line<'static> {
    let failed = d.state == DeploymentState::Error;
    // A failed deployment is red.
    let style = |style: Style| if failed { theme::error() } else { style };
    let (glyph, glyph_style, _) = state_mark(&d.state);
    let parts: [(Option<String>, Style, usize); 3] = [
        (
            d.branch.clone().filter(|_| branch),
            theme::accent(),
            MAX_BRANCH,
        ),
        (
            d.pull_request.map(|number| format!("#{number}")),
            theme::dim(),
            usize::MAX,
        ),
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
    let word = |word: &str, column: usize, word_style: Style| {
        Span::styled(format!(" {}", text::pad(word, column)), style(word_style))
    };
    let number = |cell: &str, column: usize| {
        let gap = column.saturating_sub(text::width(cell)) + 1;
        Span::styled(format!("{}{cell}", " ".repeat(gap)), style(theme::dim()))
    };
    if columns.mark > 0 {
        let green = Style::new().fg(theme::GREEN);
        spans.push(word(cells.mark, columns.mark, green));
    }
    if columns.state > 0 {
        let (state, state_style) = cells.state.clone().unwrap_or_default();
        spans.push(word(&state, columns.state, state_style));
    }
    if columns.date > 0 {
        spans.push(number(&cells.date, columns.date));
    }
    if columns.age > 0 {
        spans.push(number(&cells.age, columns.age));
    }
    Line::from(spans)
}

/// The second line of the highlighted deployment: the URL, the first 7
/// characters of the commit and the build time. `None` for a deployment
/// without these values.
fn detail_line(d: &Deployment, width: usize) -> Option<Line<'static>> {
    let url = (!d.url.is_empty()).then(|| d.url.clone());
    let commit = d.commit.as_deref().map(|id| id.chars().take(7).collect());
    let build = match (d.building_at, d.ready_at) {
        (Some(start), Some(end)) if end >= start => Some(duration(end - start)),
        _ => None,
    };
    let parts: Vec<String> = [url, commit, build].into_iter().flatten().collect();
    if parts.is_empty() {
        return None;
    }
    let room = width.saturating_sub(ITEM_INDENT);
    Some(Line::from(vec![
        Span::raw(" ".repeat(ITEM_INDENT)),
        Span::styled(text::truncate(&parts.join(" · "), room), theme::dim()),
    ]))
}

/// A text of the panel on lines of `width` columns.
fn text_lines(text: String, style: Style, width: usize) -> Vec<Line<'static>> {
    text::wrap(&[DocLine::new(vec![Span::styled(text, style)])], width)
}

/// The lines of the panel for a width of `width` columns. During the focus,
/// the highlighted deployment has a second line. The view, the keys and the
/// mouse use the same lines.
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
    let errors = state.errors();
    for error in &errors {
        wrapped(
            format!("Cannot list the deployments: {error}"),
            theme::error(),
        );
    }
    let Some(list) = &state.list else {
        if errors.is_empty() {
            let line = Line::styled("Loading the deployments…", theme::dim());
            rows.push(Row::Text(line));
        }
        return rows;
    };
    if list.is_empty() {
        let line = Line::styled("The project has no deployments.", theme::dim());
        rows.push(Row::Text(line));
    }
    let highlighted = state.selected().filter(|_| state.focus);
    for section in sections(list) {
        let open = state.is_open(&section.environment);
        let heading = heading_line(&section, open);
        rows.push(Row::Heading(section.environment.clone(), heading));
        let shown = section.shown(open);
        let cells: Vec<Cells> = shown
            .iter()
            .enumerate()
            .map(|(i, d)| Cells::of(d, section.current == Some(i), app.clock, app.local_offset))
            .collect();
        let columns = Columns::of(&cells, width);
        let branch = section.shows_branch();
        for (d, cells) in shown.into_iter().zip(&cells) {
            rows.push(Row::Item(d, item_line(d, branch, cells, columns, width)));
            if highlighted.as_ref() == Some(&Item::of(d)) {
                rows.extend(detail_line(d, width).map(Row::Detail));
            }
        }
    }
    rows
}

/// The panel title: `Deployments`, the project name, the state of the last
/// load and the number of deployments in progress. The project name shows
/// only when the title has room for it.
fn title(app: &App, width: usize) -> Line<'static> {
    let state = &app.deployments;
    let with = |project: Option<&str>| {
        let mut spans = vec![Span::styled(format!(" {TITLE} "), theme::accent())];
        if let Some(project) = project {
            spans.push(Span::raw(format!("· {project} ")));
        }
        if state.unavailable.is_some() {
            spans.push(Span::styled("· not available ", theme::dim()));
        } else if !state.errors().is_empty() {
            let text = match state.list {
                Some(_) => "· stale ",
                None => "· error ",
            };
            spans.push(Span::styled(text, theme::error()));
        }
        let in_progress = state.in_progress();
        if in_progress > 0 {
            let text = format!("· {in_progress} in progress ");
            spans.push(Span::styled(text, theme::dim()));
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
        return vec![if state.errors().is_empty() {
            Span::styled("loading…", theme::faint())
        } else {
            Span::styled("error", theme::error())
        }];
    };
    let in_progress = state.in_progress();
    if in_progress > 0 {
        let text = format!("◌ {in_progress} building");
        return vec![Span::styled(text, Style::new().fg(theme::AMBER))];
    }
    let Some(production) = Section::of(Environment::Production, list) else {
        return Vec::new();
    };
    // The section has the newest deployment first.
    if production
        .rows
        .first()
        .is_some_and(|d| d.state == DeploymentState::Error)
    {
        return vec![Span::styled("✕ failed", theme::error())];
    }
    match production.current.map(|index| production.rows[index]) {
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
    /// True when the section of `environment` is open. At the start, only
    /// `Preview` is open.
    fn is_open(&self, environment: &Environment) -> bool {
        (*environment == Environment::Preview) != self.changed.contains(environment)
    }

    /// The items of the highlight in the order of the panel.
    fn items(&self) -> Vec<Item> {
        let mut items = Vec::new();
        for section in sections(self.list.as_deref().unwrap_or_default()) {
            let shown = section.shown(self.is_open(&section.environment));
            items.push(Item::Heading(section.environment));
            items.extend(shown.into_iter().map(Item::of));
        }
        items
    }

    /// The highlighted item: the item of the cursor, else the heading of its
    /// section, else the first item.
    fn selected(&self) -> Option<Item> {
        let items = self.items();
        let heading = |item: &Item| Item::Heading(item.section().clone());
        self.cursor
            .iter()
            .flat_map(|cursor| [cursor.clone(), heading(cursor)])
            .find(|item| items.contains(item))
            .or_else(|| items.into_iter().next())
    }

    /// Moves the cursor to the highlighted item after a change of the
    /// items. Thus the highlight does not go back when an item shows again.
    fn settle(&mut self) {
        if self.focus || self.cursor.is_some() {
            self.cursor = self.selected().or_else(|| self.cursor.take());
        }
    }

    /// The first line of the highlighted item.
    fn selected_line(&self, rows: &[Row<'_>]) -> Option<usize> {
        let selected = self.selected()?;
        rows.iter()
            .position(|row| row.item().as_ref() == Some(&selected))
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
    /// The highlighted deployment of the panel. `None` on a heading.
    pub(super) fn highlighted_deployment(&self) -> Option<&Deployment> {
        let Item::Deployment(_, id) = self.deployments.selected()? else {
            return None;
        };
        self.deployments.list.as_ref()?.iter().find(|d| d.id == id)
    }

    /// True when the highlight is on the heading of a section.
    pub(super) fn deployments_heading(&self) -> bool {
        matches!(self.deployments.selected(), Some(Item::Heading(_)))
    }

    /// Gives the focus to the panel. A click at a column and a row of the
    /// screen highlights the item on this line, and a click on the arrow of
    /// a heading opens or closes the section. A click uses the lines that
    /// were on the screen before the click.
    pub(super) fn highlight_deployment(&mut self, click: Option<(u16, u16)>) {
        let Some(area) = self.areas().right else {
            return;
        };
        let rows = rows(self, usize::from(area.width));
        let state = &self.deployments;
        let selected = state.selected_line(&rows).filter(|_| state.focus);
        let top = state.offset(&rows, usize::from(area.height), selected);
        let hit = click.and_then(|(x, y)| {
            let line = top + usize::from(y.checked_sub(area.y)?);
            match rows.get(line)? {
                row @ Row::Heading(..) => {
                    let column = x.checked_sub(area.x).map(usize::from);
                    let arrow = column.is_some_and(|c| hit::arrow_columns(0).contains(&c));
                    Some((row.item()?, arrow))
                }
                row @ Row::Item(..) => Some((row.item()?, false)),
                // The line of the deployment is above its second line.
                Row::Detail(_) => Some((rows.get(line.checked_sub(1)?)?.item()?, false)),
                Row::Text(_) => None,
            }
        });
        let (item, arrow) = hit.unzip();
        let cursor = item.or_else(|| state.selected());
        self.deployments.top = top;
        self.deployments.cursor = cursor;
        self.deployments.focus = true;
        if arrow == Some(true) {
            self.toggle_deployments_section();
        }
        self.show_highlight();
    }

    /// Scrolls the panel to keep the highlighted item on the screen.
    fn show_highlight(&mut self) {
        let (width, height) = self.areas().right_size();
        let rows = rows(self, usize::from(width));
        let state = &self.deployments;
        let top = state.offset(&rows, usize::from(height), state.selected_line(&rows));
        self.deployments.top = top;
    }

    /// Moves the highlight by `delta` items. A negative value moves it up.
    /// The panel scrolls to keep the highlight on the screen.
    pub(super) fn move_deployment(&mut self, delta: isize) {
        let state = &mut self.deployments;
        let Some(selected) = state.selected() else {
            return;
        };
        let items = state.items();
        let at = items.iter().position(|item| *item == selected).unwrap_or(0);
        let next = at.saturating_add_signed(delta).min(items.len() - 1);
        state.cursor = items.into_iter().nth(next);
        if next == 0 {
            // The first item shows with the lines above it.
            state.top = 0;
        }
        self.show_highlight();
    }

    /// Opens or closes the section of the highlighted item. When a closed
    /// section does not show the item, its heading gets the highlight.
    pub(super) fn toggle_deployments_section(&mut self) {
        let state = &mut self.deployments;
        let Some(selected) = state.selected() else {
            return;
        };
        let environment = selected.section();
        if state.changed.contains(environment) {
            state.changed.retain(|changed| changed != environment);
        } else {
            state.changed.push(environment.clone());
        }
        state.settle();
        self.show_highlight();
        self.used(Feature::DeploymentsSection);
    }

    /// Opens the section of the highlighted item, or closes it. A section
    /// that is in this state does not change.
    pub(super) fn set_deployments_section(&mut self, open: bool) {
        let state = &self.deployments;
        if state
            .selected()
            .is_some_and(|item| state.is_open(item.section()) != open)
        {
            self.toggle_deployments_section();
        }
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
    let selected = state.selected_line(&rows).filter(|_| state.focus);
    let height = usize::from(area.height);
    let top = state.offset(&rows, height, selected);
    let hidden = rows.len().saturating_sub(top + height);
    let highlight = selected.map(|first| first..=last_line(&rows, first));
    for (y, (i, row)) in (area.y..area.bottom()).zip(rows.iter().enumerate().skip(top)) {
        if highlight.as_ref().is_some_and(|lines| lines.contains(&i)) {
            let band = Rect::new(area.x - 1, y, area.width + 2, 1);
            buf.set_style(band, Style::new().bg(theme::SELECTION_BG));
        }
        let (Row::Text(line) | Row::Heading(_, line) | Row::Item(_, line) | Row::Detail(line)) =
            row;
        buf.set_line(area.x, y, line, area.width);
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

    fn dev() -> Environment {
        Environment::Custom("dev".to_owned())
    }

    /// Deployments of each section, not in the order of the creation: 4 of
    /// the production environment, 1 of the custom environment `dev`, and 5
    /// of the preview environment. One of the preview deployments is an
    /// older deployment of the branch `bead/bdtest-a91`. 2 deployments are
    /// in progress.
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
        let custom = ready("ex3", "dev", dev(), DAY + 60);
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

    /// The result of the main list. The lists of the environments that load
    /// then are empty, so the panel shows only the main list. Returns the
    /// commands of all results.
    fn loaded(app: &mut App, list: Vec<Deployment>) -> Vec<Cmd> {
        let cmds = update(app, Msg::Deployments(Ok(list)));
        finish_others(app, cmds)
    }

    /// An error of the main list, as [`loaded`].
    fn failed(app: &mut App, error: VercelError) -> Vec<Cmd> {
        let cmds = update(app, Msg::Deployments(Err(error.into())));
        finish_others(app, cmds)
    }

    /// Gives an empty result to each load that is not a load of the main
    /// list, until no such load starts.
    fn finish_others(app: &mut App, mut cmds: Vec<Cmd>) -> Vec<Cmd> {
        let mut all = Vec::new();
        loop {
            let next = calls(&cmds).into_iter().find_map(|call| match call {
                Cmd::LoadCustomEnvironments => Some(Msg::CustomEnvironments(Ok(Vec::new()))),
                Cmd::LoadEnvironmentDeployments(environment) => Some(of(environment, Vec::new())),
                _ => None,
            });
            all.append(&mut cmds);
            match next {
                Some(msg) => cmds = update(app, msg),
                None => return all,
            }
        }
    }

    /// The result of the list of an environment.
    fn of(environment: Environment, list: Vec<Deployment>) -> Msg {
        Msg::EnvironmentDeployments {
            environment,
            result: Ok(list),
        }
    }

    /// The calls of the Vercel CLI in `cmds`.
    fn calls(cmds: &[Cmd]) -> Vec<Cmd> {
        cmds.iter()
            .filter(|cmd| {
                matches!(
                    cmd,
                    Cmd::LoadDeployments
                        | Cmd::LoadCustomEnvironments
                        | Cmd::LoadEnvironmentDeployments(_)
                )
            })
            .cloned()
            .collect()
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

    /// Gives the focus to the panel and presses `keys`.
    fn focus(app: &mut App, keys: &str) {
        update(app, key(KeyCode::Enter));
        assert!(app.deployments.focus);
        for c in keys.chars() {
            press(app, c);
        }
    }

    /// The name, the ids of the shown rows and the number of the open rows
    /// of each section.
    fn shown(list: &[Deployment], open: bool) -> Vec<(String, Vec<String>, usize)> {
        let id = |d: &Deployment| d.id.trim_start_matches("dpl_").to_owned();
        sections(list)
            .iter()
            .map(|section| {
                let rows = section.shown(open).into_iter().map(id).collect();
                (section.name().to_owned(), rows, section.rows.len())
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
    fn the_panel_shows_one_section_for_each_environment() {
        let mut app = linked(126, 28);
        loaded(&mut app, sample());
        select_row(&mut app);
        let frame = draw(&app);
        let title = frame.lines().next().unwrap();
        assert!(
            title.contains(" Deployments · webapp · 2 in progress ─"),
            "{title}"
        );
        assert!(!title.contains("Details") && !title.contains("stale"));
        let lines = panel(&app);
        // The environment sections are closed, and Preview is open. The
        // build of ex7 did not start: the time since the creation.
        let start = [
            ("▸ Production · 4", ""),
            ("  ◌ Change ex7", " queued             10s"),
            ("  ✓ Change ex1", " current        12-04 08:04  2h"),
            ("▸ dev · 1", ""),
            ("  ✓ Change ex3", " current 12-03 09:04 1d"),
            ("▾ Preview · 4", ""),
            (
                "  ◌ feat/login #61 Change ex6",
                " building               59s",
            ),
            (
                "  ✓ bead/bdtest-a91 #57 Change ex2",
                "           12-04 09:34  30m",
            ),
            ("  ⊘ feat/old Change ex9", " cancelled 12-01 10:04   3d"),
            (
                "  ? feat/example #57 Change ex8",
                " BLOCKED   08-19 10:04 107d",
            ),
            ("", ""),
        ];
        for (line, (left, right)) in lines.iter().zip(start) {
            assert!(
                line.starts_with(left) && line.ends_with(right),
                "{left}{right}
{frame}"
            );
        }
        // The commit, the build time and the URL do not show, and the older
        // deployment of a branch does not show.
        for text in ["ex10000", "52s", "https://", "ex0"] {
            assert!(
                !frame.contains(text),
                "{text}
{frame}"
            );
        }

        // The open sections, with the highlight on a deployment.
        focus(&mut app, "ljjjjjljjjj");
        let frame = draw(&app);
        let lines = panel(&app);
        assert_eq!(lines[0], "▾ Production · 4");
        assert!(lines[3].starts_with("  ✕ Change ex5") && lines[3].ends_with("12-03 09:34  1d"));
        assert_eq!(lines[5], "▾ dev · 1");
        assert!(lines[9].starts_with("  ✓ bead/bdtest-a91 #57 Change ex2"));
        assert_eq!(
            lines[10],
            "    https://webapp-ex2-example-team.vercel.app · ex20000 · 52s"
        );
        assert_eq!(frame.matches("https://").count(), 1, "{frame}");
        insta::assert_snapshot!(frame);

        // Without the focus, no deployment shows its URL.
        update(&mut app, key(KeyCode::Esc));
        assert!(!draw(&app).contains("https://"));
    }

    #[test]
    fn a_failed_deployment_is_red_and_the_current_mark_is_green() {
        let mut app = linked(126, 28);
        loaded(&mut app, sample());
        select_row(&mut app);
        focus(&mut app, "ljjj");
        let lines = panel(&app);
        let right = app.areas().right.unwrap();
        let term = terminal(&app);
        let buffer = term.backend().buffer();
        let colors = |text: &str| -> Vec<(String, Color)> {
            let index = lines.iter().position(|l| l.contains(text)).unwrap();
            let y = right.y + u16::try_from(index).unwrap();
            (right.x..right.right())
                .map(|x| &buffer[(x, y)])
                .filter(|cell| cell.symbol() != " ")
                .map(|cell| (cell.symbol().to_owned(), cell.fg))
                .collect()
        };
        let failed = colors("Change ex5");
        assert!(failed.iter().all(|(_, color)| *color == theme::RED));
        let url = colors("https://webapp-ex5-example-team.vercel.app");
        assert!(url.iter().all(|(_, color)| *color == theme::DIM));
        assert_eq!(colors("Change ex6")[0].1, theme::AMBER);
        let current = colors("Change ex1");
        assert_eq!(current[0].1, theme::GREEN);
        let mark: String = current
            .iter()
            .skip(1)
            .filter(|(_, color)| *color == theme::GREEN)
            .map(|(symbol, _)| symbol.as_str())
            .collect();
        assert_eq!(mark, "current");
        assert!(
            colors("Change ex2")
                .iter()
                .any(|(_, c)| *c == theme::ACCENT)
        );
    }

    #[test]
    fn the_sections_are_in_order_and_a_section_without_deployments_does_not_show() {
        let custom = |name: &str| Environment::Custom(name.to_owned());
        let list = [
            ready("v1", "feat/x", Environment::Preview, 1),
            ready("s1", "main", custom("staging"), 2),
            ready("d1", "main", custom("dev"), 3),
            ready("p1", "main", Environment::Production, 4),
        ];
        let names = |list: &[Deployment]| -> Vec<String> {
            let sections = shown(list, true);
            sections.into_iter().map(|(name, ..)| name).collect()
        };
        assert_eq!(names(&list), ["Production", "dev", "staging", "Preview"]);
        assert_eq!(names(&list[1..3]), ["dev", "staging"]);
        assert_eq!(names(&list[3..]), ["Production"]);
        assert!(names(&[]).is_empty());
    }

    #[test]
    fn an_environment_section_has_the_newest_10_rows_and_the_current_deployment() {
        let twelve = |environment: &Environment, state: &DeploymentState| -> Vec<Deployment> {
            (1..=12)
                .map(|n| {
                    let id = format!("n{n}");
                    deployment(&id, "main", state.clone(), environment.clone(), n)
                })
                .collect()
        };
        let ids = |list: &[Deployment], open: bool| -> Vec<String> {
            let mut sections = shown(list, open);
            assert_eq!((sections.len(), sections[0].2), (1, 10));
            sections.remove(0).1
        };
        let newest =
            |count: usize| -> Vec<String> { (1..=count).map(|n| format!("n{n}")).collect() };

        // Production: the deployment with `current`.
        let mut list = twelve(&Environment::Production, &DeploymentState::Ready);
        assert_eq!(ids(&list, true), newest(10));
        assert_eq!(ids(&list, false), ["n1"], "no current deployment");
        list[2].current = true;
        assert_eq!(ids(&list, true), newest(10));
        assert_eq!(ids(&list, false), newest(3));
        list[2].current = false;
        list[9].current = true;
        assert_eq!(ids(&list, true), newest(10), "the row 10");
        // Not one of the newest 10: the last row, after the newest 9.
        list[9].current = false;
        list[11].current = true;
        let mut rows = newest(9);
        rows.push("n12".to_owned());
        assert_eq!(ids(&list, true), rows);
        assert_eq!(ids(&list, false), rows);
        assert_eq!(sections(&list)[0].current, Some(9));

        // A custom environment: the newest deployment that is ready.
        let mut list = twelve(&dev(), &DeploymentState::Error);
        assert_eq!(ids(&list, false), ["n1"], "no current deployment");
        list[10].state = DeploymentState::Ready;
        list[11].state = DeploymentState::Ready;
        let mut rows = newest(9);
        rows.push("n11".to_owned());
        assert_eq!(ids(&list, true), rows);
        list[1].state = DeploymentState::Ready;
        list[0].state = DeploymentState::Building;
        assert_eq!(ids(&list, false), newest(2));
        assert_eq!(ids(&list, true), newest(10));
    }

    #[test]
    fn preview_has_the_newest_deployment_of_each_branch() {
        let mut running = building();
        running.branch = Some("feat/x".to_owned());
        let mut no_branch = ready("n1", "", Environment::Preview, 3);
        no_branch.branch = None;
        let mut no_branch_older = ready("n2", "", Environment::Preview, 4);
        no_branch_older.branch = None;
        let list = [
            running,
            ready("a1", "feat/x", Environment::Preview, 2),
            no_branch,
            no_branch_older,
            ready("a2", "feat/y", Environment::Preview, 5),
            ready("a3", "feat/y", Environment::Preview, 6),
        ];
        let preview = |rows: &[&str]| {
            let rows = rows.iter().map(|id| (*id).to_owned()).collect();
            [("Preview".to_owned(), rows, 3)]
        };
        assert_eq!(shown(&list, true), preview(&["ex6", "n1", "a2"]));
        // A closed section shows only the deployments in progress.
        assert_eq!(shown(&list, false), preview(&["ex6"]));
        assert_eq!(sections(&list)[0].current, None);
    }

    #[test]
    fn an_environment_section_shows_the_branch_only_with_more_than_one_branch() {
        let mut app = linked(126, 28);
        select_row(&mut app);
        let mut list = vec![
            current(),
            ready("ex4", "main", Environment::Production, 200),
            ready("ex3", "dev", dev(), 5),
        ];
        loaded(&mut app, list.clone());
        let lines = panel(&app);
        assert!(lines[1].starts_with("  ✓ Change ex1"), "{lines:?}");
        assert!(lines[3].starts_with("  ✓ Change ex3"), "{lines:?}");
        // The branch of a row that the closed section hides counts.
        list[1].branch = Some("hotfix".to_owned());
        loaded(&mut app, list);
        let lines = panel(&app);
        assert!(lines[1].starts_with("  ✓ main Change ex1"), "{lines:?}");
        assert!(lines[3].starts_with("  ✓ Change ex3"), "{lines:?}");
    }

    #[test]
    fn a_narrow_panel_hides_the_date_then_the_mark_then_the_state() {
        let state = DeploymentState::Cancelled;
        let d = deployment("ex9", "feat/old", state, dev(), 3 * 1440);
        let cells = [Cells::of(&d, true, clock(), Utc.fix())];
        let all = Columns {
            mark: 7,
            state: 9,
            date: 11,
            age: 2,
        };
        let no_date = Columns { date: 0, ..all };
        let no_mark = Columns { mark: 0, ..no_date };
        let only_age = Columns {
            state: 0,
            ..no_mark
        };
        for (width, columns) in [
            (61, all),
            (60, no_date),
            (49, no_date),
            (48, no_mark),
            (41, no_mark),
            (40, only_age),
            (20, only_age),
        ] {
            assert_eq!(Columns::of(&cells, width), columns, "{width}");
            let line = item_line(&d, true, &cells[0], columns, width);
            assert_eq!(line.width(), width, "{line}");
        }
        let line = item_line(&d, true, &cells[0], all, 61);
        assert_eq!(
            line.to_string(),
            "  ⊘ feat/old Change ex9      current cancelled 12-01 10:04 3d"
        );
        let mut long = d.clone();
        long.branch = Some("feat/a-branch-with-a-very-long-name".to_owned());
        long.commit_subject = Some("A commit message that does not fit in the line".to_owned());
        let line = item_line(&long, true, &cells[0], all, 77);
        assert_eq!(
            line.to_string(),
            "  ⊘ feat/a-branch-with-a-ve… A commit messa… current cancelled 12-01 10:04 3d"
        );
    }

    #[test]
    fn the_date_uses_the_local_time() {
        let offset = FixedOffset::east_opt(2 * 3600).unwrap();
        let mut d = ready("ex1", "main", Environment::Production, 0);
        d.created_at = "2026-12-30T23:30:00Z".parse().unwrap();
        let cells = Cells::of(&d, false, clock(), offset);
        assert_eq!(cells.date, "12-31 01:30");
    }

    #[test]
    fn the_second_line_has_only_the_values_of_the_deployment() {
        let text = |d: &Deployment, width| detail_line(d, width).map(|line| line.to_string());
        let mut d = building();
        let url = "    https://webapp-ex6-example-team.vercel.app";
        assert_eq!(text(&d, 74), Some(format!("{url} · ex60000")));
        d.commit = None;
        assert_eq!(text(&d, 74).as_deref(), Some(url));
        assert_eq!(text(&d, 20).as_deref(), Some("    https://webapp-…"));
        d.url = String::new();
        assert_eq!(text(&d, 74), None);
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
        assert!(title.contains(" Deployments · shop ─"), "{title}");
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
            title.contains(" Deployments · webapp · stale · 2 in progress ─"),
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
        let text = state.errors()[0];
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
        assert!(frame.contains("✓ Change ex1"), "{frame}");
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

    /// An app with a link after the first message, which starts the load of
    /// the main list.
    fn started() -> App {
        let mut init = testutil::init(126, 28);
        init.deployments = Some(webapp());
        let mut app = App::new(init);
        let cmds = update(&mut app, Msg::BeadsLoaded(Ok(beads())));
        assert_eq!(calls(&cmds), [Cmd::LoadDeployments]);
        app
    }

    fn main_list(list: Vec<Deployment>) -> Msg {
        Msg::Deployments(Ok(list))
    }

    fn names(names: &[&str]) -> Msg {
        Msg::CustomEnvironments(Ok(names.iter().map(|name| (*name).to_owned()).collect()))
    }

    fn environment_error(environment: Environment, message: &str) -> Msg {
        let error = VercelError::Failed {
            command: "vercel list".to_owned(),
            message: message.to_owned(),
        };
        Msg::EnvironmentDeployments {
            environment,
            result: Err(error.into()),
        }
    }

    /// Sends `msg` and gives the calls of the Vercel CLI that it starts.
    fn sent(app: &mut App, msg: Msg) -> Vec<Cmd> {
        calls(&update(app, msg))
    }

    fn load_of(environment: Environment) -> Cmd {
        Cmd::LoadEnvironmentDeployments(environment)
    }

    /// An app after the loads of the start: the main list, no names, and
    /// the list of the production environment.
    fn with_production(main: Vec<Deployment>, production: Vec<Deployment>) -> App {
        let mut app = started();
        sent(&mut app, main_list(main));
        assert_eq!(
            sent(&mut app, names(&[])),
            [load_of(Environment::Production)]
        );
        assert_eq!(sent(&mut app, of(Environment::Production, production)), []);
        app
    }

    /// The ids of the open sections of the panel.
    fn open_rows(app: &App) -> Vec<(String, Vec<String>, usize)> {
        shown(app.deployments.list.as_deref().unwrap(), true)
    }

    fn section(name: &str, ids: &[&str]) -> (String, Vec<String>, usize) {
        let rows = ids.iter().map(|id| (*id).to_owned()).collect();
        (name.to_owned(), rows, ids.len())
    }

    #[test]
    fn the_loads_start_in_order_and_one_call_runs_at_a_time() {
        let staging = || Environment::Custom("staging".to_owned());
        let preview = || vec![ready("v1", "feat/x", Environment::Preview, 5)];
        let mut app = started();
        assert_eq!(sent(&mut app, tick(1)), []);
        assert_eq!(
            sent(&mut app, main_list(preview())),
            [Cmd::LoadCustomEnvironments]
        );
        assert_eq!(sent(&mut app, tick(2)), []);
        assert_eq!(
            sent(&mut app, names(&["staging", "dev"])),
            [load_of(Environment::Production)]
        );
        assert_eq!(sent(&mut app, tick(3)), []);
        assert_eq!(
            sent(&mut app, of(Environment::Production, vec![current()])),
            [load_of(dev())]
        );
        // The main list is due during the call. It goes before `staging`.
        assert_eq!(sent(&mut app, tick(62)), []);
        assert_eq!(
            sent(&mut app, of(dev(), Vec::new())),
            [Cmd::LoadDeployments]
        );
        assert_eq!(sent(&mut app, main_list(preview())), [load_of(staging())]);
        assert_eq!(sent(&mut app, of(staging(), Vec::new())), []);
        assert_eq!(sent(&mut app, tick(63)), []);
    }

    #[test]
    fn the_reload_key_loads_the_names_and_all_lists_again() {
        let mut app = with_production(vec![current()], vec![current()]);
        assert_eq!(calls(&press(&mut app, 'R')), [Cmd::LoadDeployments]);
        assert_eq!(
            sent(&mut app, main_list(vec![current()])),
            [Cmd::LoadCustomEnvironments]
        );
        assert_eq!(
            sent(&mut app, names(&["dev"])),
            [load_of(Environment::Production)]
        );
        // `R` during a call: this list also loads again.
        assert_eq!(calls(&press(&mut app, 'R')), []);
        assert_eq!(
            sent(&mut app, of(Environment::Production, vec![current()])),
            [Cmd::LoadDeployments]
        );
        assert_eq!(
            sent(&mut app, main_list(vec![current()])),
            [Cmd::LoadCustomEnvironments]
        );
        assert_eq!(
            sent(&mut app, names(&["dev"])),
            [load_of(Environment::Production)]
        );
        assert_eq!(
            sent(&mut app, of(Environment::Production, vec![current()])),
            [load_of(dev())]
        );
        assert_eq!(sent(&mut app, of(dev(), Vec::new())), []);
    }

    #[test]
    fn an_error_of_the_names_keeps_the_environments_and_shows_no_message() {
        let error = || Msg::CustomEnvironments(Err("no such command".to_owned()));
        let custom = || ready("d1", "dev", dev(), 5);
        let mut app = started();
        sent(&mut app, main_list(vec![custom()]));
        assert_eq!(sent(&mut app, error()), [load_of(Environment::Production)]);
        assert!(app.flash.is_none());
        assert!(!draw(&app).contains("no such command"));
        // The custom environment of the main list.
        assert_eq!(
            sent(&mut app, of(Environment::Production, Vec::new())),
            [load_of(dev())]
        );
        assert_eq!(sent(&mut app, of(dev(), vec![custom()])), []);

        // The main list has no deployment of `dev` now: its list stays, also
        // after one more error of the names.
        press(&mut app, 'R');
        sent(&mut app, main_list(Vec::new()));
        sent(&mut app, error());
        assert_eq!(
            sent(&mut app, of(Environment::Production, Vec::new())),
            [load_of(dev())]
        );
        assert_eq!(open_rows(&app), [section("dev", &["d1"])]);
        sent(&mut app, of(dev(), vec![custom()]));

        // Names without `dev`: the environment is not in the project.
        press(&mut app, 'R');
        sent(&mut app, main_list(Vec::new()));
        sent(&mut app, names(&[]));
        assert_eq!(open_rows(&app), []);
        assert_eq!(sent(&mut app, of(Environment::Production, Vec::new())), []);
    }

    #[test]
    fn a_main_list_that_differs_loads_the_list_of_the_environment_again() {
        let old = || ready("p2", "main", Environment::Production, 200);
        let known = || vec![current(), old()];
        let production = [load_of(Environment::Production)];
        // The next main list after 60 seconds.
        let next = |main: Vec<Deployment>| {
            let mut app = with_production(known(), known());
            assert_eq!(sent(&mut app, tick(60)), [Cmd::LoadDeployments]);
            let calls = sent(&mut app, main_list(main));
            (app, calls)
        };
        // The same deployments, or only a part of them.
        assert_eq!(next(known()).1, []);
        assert_eq!(next(vec![old()]).1, []);
        // An older deployment, and a new deployment of another environment.
        let older = ready("p3", "main", Environment::Production, 300);
        let preview = ready("v1", "feat/x", Environment::Preview, 1);
        assert_eq!(next(vec![preview, current(), old(), older]).1, []);

        // A new deployment.
        let new = || ready("p0", "main", Environment::Production, 1);
        let (mut app, calls) = next(vec![new(), current()]);
        assert_eq!(calls, production);
        // The new list agrees with the main list: no second load.
        sent(
            &mut app,
            of(Environment::Production, vec![new(), current()]),
        );
        assert_eq!(sent(&mut app, tick(120)), [Cmd::LoadDeployments]);
        assert_eq!(sent(&mut app, main_list(vec![new(), current()])), []);

        // Another state.
        let mut failed = old();
        failed.state = DeploymentState::Error;
        assert_eq!(next(vec![current(), failed]).1, production);
        // Another value of `current`.
        let mut rolled_back = old();
        rolled_back.current = true;
        assert_eq!(next(vec![rolled_back]).1, production);
        // The first deployment of a custom environment.
        let custom = ready("d1", "dev", dev(), 5);
        assert_eq!(next(vec![custom, current()]).1, [load_of(dev())]);
    }

    #[test]
    fn the_list_of_an_environment_loads_again_after_5_minutes() {
        let mut app = with_production(vec![current()], vec![current()]);
        // The main list loads each 60 seconds and agrees.
        for seconds in [60, 120, 180, 240] {
            assert_eq!(sent(&mut app, tick(seconds)), [Cmd::LoadDeployments]);
            assert_eq!(sent(&mut app, main_list(vec![current()])), []);
        }
        assert_eq!(sent(&mut app, tick(299)), []);
        assert_eq!(sent(&mut app, tick(300)), [Cmd::LoadDeployments]);
        assert_eq!(
            sent(&mut app, main_list(vec![current()])),
            [load_of(Environment::Production)]
        );
        // An error also starts the time again.
        let error = environment_error(Environment::Production, "no network");
        assert_eq!(sent(&mut app, error), []);
        assert_eq!(sent(&mut app, tick(301)), []);
    }

    #[test]
    fn the_rows_come_from_both_lists_and_the_newer_result_gives_a_deployment() {
        let mut build = deployment(
            "p0",
            "main",
            DeploymentState::Building,
            Environment::Production,
            1,
        );
        let old = ready("p2", "main", Environment::Production, 200);
        let preview = ready("v1", "feat/x", Environment::Preview, 5);
        let other = ready("v2", "feat/y", Environment::Preview, 6);
        let custom = ready("d2", "dev", dev(), 7);
        // The list of the environment has a deployment that the main list
        // does not have. Deployments of another environment stay out.
        let mut app = with_production(
            vec![build.clone(), current(), preview.clone()],
            vec![build.clone(), current(), old, other, custom],
        );
        let rows = [
            section("Production", &["p0", "ex1", "p2"]),
            section("Preview", &["v1"]),
        ];
        assert_eq!(open_rows(&app), rows);
        assert!(row(&app).0.ends_with(" ◌ 1 building"));

        // The main list is newer.
        update(&mut app, tick(10));
        build.state = DeploymentState::Error;
        sent(
            &mut app,
            main_list(vec![build.clone(), current(), preview.clone()]),
        );
        assert_eq!(open_rows(&app), rows);
        assert!(row(&app).0.ends_with(" ✕ failed"));

        // The list of the environment is newer.
        build.state = DeploymentState::Ready;
        sent(
            &mut app,
            of(Environment::Production, vec![build, current()]),
        );
        assert_eq!(
            open_rows(&app),
            [
                section("Production", &["p0", "ex1"]),
                section("Preview", &["v1"]),
            ]
        );
        assert!(row(&app).0.ends_with(" ✓ 2h"));
    }

    #[test]
    fn deployments_without_an_id_all_show() {
        let no_id = |id: &str, minutes| {
            let mut d = ready(id, id, Environment::Preview, minutes);
            d.id = String::new();
            d
        };
        let app = with_production(vec![no_id("a", 1), no_id("b", 2)], Vec::new());
        assert_eq!(open_rows(&app)[0].2, 2);
    }

    #[test]
    fn production_shows_when_the_main_list_has_no_production_deployment() {
        let preview = || ready("v1", "feat/x", Environment::Preview, 5);
        let mut app = with_production(vec![preview()], vec![current()]);
        assert!(row(&app).0.ends_with(" ✓ 2h"));
        select_row(&mut app);
        let lines = panel(&app);
        assert_eq!(lines[0], "▸ Production · 1");
        assert!(lines[1].starts_with("  ✓ Change ex1"), "{lines:?}");
        assert!(lines[2].starts_with("▾ Preview · 1"), "{lines:?}");
        // The focus and the keys use the same rows.
        focus(&mut app, "j");
        assert_eq!(app.highlighted_deployment(), Some(&current()));

        let failed = deployment(
            "p0",
            "main",
            DeploymentState::Error,
            Environment::Production,
            60,
        );
        let app = with_production(vec![preview()], vec![current(), failed]);
        assert!(row(&app).0.ends_with(" ✕ failed"));
    }

    #[test]
    fn a_build_of_the_list_of_an_environment_counts_and_gives_the_10_second_cycle() {
        let mut build = building();
        build.id = "dpl_p0".to_owned();
        build.environment = Environment::Production;
        // One build in both lists, and one build in each list alone.
        let mut only_production = build.clone();
        only_production.id = "dpl_p1".to_owned();
        let app = with_production(
            vec![build.clone(), building()],
            vec![build.clone(), only_production],
        );
        assert!(row(&app).0.ends_with(" ◌ 3 building"));

        let mut app = with_production(vec![current()], vec![current(), build]);
        assert!(row(&app).0.ends_with(" ◌ 1 building"));
        assert_eq!(sent(&mut app, tick(9)), []);
        assert_eq!(sent(&mut app, tick(10)), [Cmd::LoadDeployments]);
        // Without the build, the cycle has 60 seconds.
        let mut app = with_production(vec![current()], vec![current()]);
        assert_eq!(sent(&mut app, tick(59)), []);
        assert_eq!(sent(&mut app, tick(60)), [Cmd::LoadDeployments]);
    }

    #[test]
    fn an_error_of_the_list_of_an_environment_keeps_the_list_and_shows_one_time() {
        let preview = || vec![ready("v1", "feat/x", Environment::Preview, 5)];
        let message = "Cannot list the deployments: `vercel list` failed: no network";
        let error = |environment| environment_error(environment, "no network");
        let mut app = with_production(preview(), vec![current()]);
        select_row(&mut app);
        press(&mut app, 'R');
        sent(&mut app, main_list(preview()));
        sent(&mut app, names(&["dev"]));
        app.flash = None;
        assert_eq!(
            sent(&mut app, error(Environment::Production)),
            [load_of(dev())]
        );
        assert_eq!(flash_text(&app), message);
        assert_eq!(app.flash.as_ref().unwrap().level, Level::Error);
        let title = |app: &App| draw(app).lines().next().unwrap().to_owned();
        assert!(title(&app).contains(" Deployments · webapp · stale ─"));
        let lines = panel(&app);
        assert_eq!(lines[..2], [message, "▸ Production · 1"]);
        assert!(row(&app).0.ends_with(" ✓ 2h"));

        // The same error of another list gives no second text.
        app.flash = None;
        sent(&mut app, error(dev()));
        assert!(app.flash.is_none());
        assert_eq!(panel(&app).join("\n").matches(message).count(), 1);

        // A result of the main list does not clear the error.
        assert_eq!(sent(&mut app, tick(10)), [Cmd::LoadDeployments]);
        assert_eq!(sent(&mut app, main_list(preview())), []);
        assert!(title(&app).contains("· stale ─"));
        press(&mut app, 'R');
        sent(&mut app, main_list(preview()));
        sent(&mut app, names(&["dev"]));
        sent(&mut app, of(Environment::Production, vec![current()]));
        assert!(title(&app).contains("· stale ─"));
        sent(&mut app, of(dev(), Vec::new()));
        assert!(!title(&app).contains("stale"));
        assert_eq!(panel(&app)[0], "▸ Production · 1");
    }

    #[test]
    fn no_other_call_starts_while_the_main_list_is_not_available() {
        let not_available = || Msg::Deployments(Err(VercelError::NotInstalled.into()));
        // At the start.
        let mut app = started();
        assert_eq!(sent(&mut app, not_available()), []);
        assert_eq!(sent(&mut app, tick(600)), []);

        // After the lists: they go away.
        let mut app = with_production(vec![current()], vec![current(), building()]);
        assert_eq!(sent(&mut app, tick(300)), [Cmd::LoadDeployments]);
        assert_eq!(sent(&mut app, not_available()), []);
        assert!(row(&app).0.ends_with(" not available"));
        assert_eq!(sent(&mut app, tick(900)), []);
        assert_eq!(calls(&press(&mut app, 'R')), [Cmd::LoadDeployments]);
        assert!(row(&app).0.ends_with(" loading…"));
        assert_eq!(
            sent(&mut app, main_list(vec![current()])),
            [Cmd::LoadCustomEnvironments]
        );
        assert_eq!(
            sent(&mut app, names(&[])),
            [load_of(Environment::Production)]
        );
    }

    #[test]
    fn a_tick_draws_the_time_of_a_build_in_progress_again() {
        let mut app = linked(126, 28);
        loaded(&mut app, vec![current(), building()]);
        select_row(&mut app);
        let line = |app: &App| panel(app)[3].clone();
        assert!(line(&app).ends_with(" building 59s"));
        app.take_dirty();
        update(&mut app, tick(1));
        assert!(app.take_dirty());
        assert!(line(&app).ends_with(" building 1m00s"));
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
        update(&mut app, key(KeyCode::Tab));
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

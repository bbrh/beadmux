//! Activity in the project section (ARCHITECTURE 9.15).

use beadmux_beads::BeadId;
use beadmux_core::activity::{self, Digest, Item, PullRequests, Subject, View, Window};
use beadmux_core::config::PrScope;
use beadmux_core::pr_list::{MERGED_LIMIT, MergedPullRequest};
use chrono::{DateTime, NaiveDate, NaiveTime, Utc};
use crossterm::event::KeyCode;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};

use super::app::{App, Cmd, PR_INTERVAL, ProjectRow};
use super::voyages;
use super::{decisions, layout, text, theme, view};

#[derive(Debug, Default)]
pub struct ActivityState {
    view: View,
    periods: u32,
    merges: Merges,
    pub focus: bool,
    cursor: Option<Cursor>,
    top: usize,
}

#[derive(Debug, Default)]
struct Merges {
    scope: PrScope,
    loading: Option<NaiveDate>,
    loaded: Option<(NaiveDate, DateTime<Utc>)>,
    list: Vec<MergedPullRequest>,
    stale: bool,
}

impl Merges {
    /// `gh` can have more pull requests than the list.
    fn limited(&self) -> bool {
        self.list.len() >= MERGED_LIMIT
    }

    /// The mark after each count of merged pull requests.
    fn mark(&self) -> &'static str {
        if self.limited() { "+" } else { "" }
    }
}

impl ActivityState {
    pub fn change_window(&mut self, key: KeyCode) -> bool {
        match key {
            KeyCode::Char('v') => {
                self.view = match self.view {
                    View::Today => View::Yesterday,
                    View::Yesterday => View::Week,
                    View::Week => View::Today,
                };
                self.periods = 0;
            }
            KeyCode::Char('[') if self.view == View::Today => self.view = View::Yesterday,
            KeyCode::Char('[') => self.periods = self.periods.saturating_add(1),
            KeyCode::Char(']') if self.periods > 0 => self.periods -= 1,
            KeyCode::Char(']') if self.view == View::Yesterday => self.view = View::Today,
            KeyCode::Char(']') => {}
            _ => return false,
        }
        self.cursor = None;
        self.top = 0;
        true
    }
}

impl App {
    pub fn activity_selected(&self) -> bool {
        self.project_row() == Some(ProjectRow::Activity)
    }

    pub(super) fn local_day(&self) -> NaiveDate {
        self.clock.with_timezone(&self.local_offset).date_naive()
    }

    pub(super) fn activity_window(&self) -> Window {
        Window::new(self.local_day(), self.activity.view, self.activity.periods)
    }

    fn merged_since(&self) -> NaiveDate {
        // The first local day can start on the previous UTC date.
        self.activity_window()
            .first
            .and_time(NaiveTime::MIN)
            .checked_sub_offset(self.local_offset)
            .map_or(NaiveDate::MIN, |midnight| midnight.date())
    }

    pub(super) fn sync_activity(&mut self, cmds: &mut Vec<Cmd>) {
        if !self.activity_selected() || !self.right_visible() {
            self.activity.focus = false;
            self.activity.top = 0;
        }
        let scope = self.prs.scope;
        if self.activity.merges.scope != scope {
            self.activity.merges = Merges {
                scope,
                loading: self.activity.merges.loading,
                ..Merges::default()
            };
        }
        if !self.activity_selected()
            || !self.right_visible()
            || !layout::fits(self.screen)
            || !self.pr_list_on()
            || self.activity.merges.loading.is_some()
        {
            return;
        }
        let since = self.merged_since();
        let merges = &mut self.activity.merges;
        if merges
            .loaded
            .is_some_and(|(first, at)| first <= since && self.clock - at < PR_INTERVAL)
        {
            return;
        }
        merges.loading = Some(since);
        cmds.push(Cmd::LoadMergedPrs { scope, since });
    }

    pub(super) fn on_merged_prs(
        &mut self,
        scope: PrScope,
        result: Result<Vec<MergedPullRequest>, String>,
    ) {
        let merges = &mut self.activity.merges;
        let Some(since) = merges.loading.take() else {
            return;
        };
        if scope != self.prs.scope {
            return;
        }
        merges.loaded = Some((since, self.clock));
        merges.stale = result.is_err();
        if let Ok(list) = result {
            merges.list = list;
        }
    }

    fn activity_digest(&self) -> Digest<'_> {
        let beads = self.tree.iter().flat_map(|tree| tree.beads());
        let prs = if self.pr_list_on() {
            PullRequests {
                open: self.prs.all(),
                merged: &self.activity.merges.list,
            }
        } else {
            PullRequests::default()
        };
        activity::digest(
            beads,
            prs,
            &self.sessions,
            self.activity_window(),
            self.local_offset,
        )
    }
}

fn title(app: &App, digest: &Digest<'_>, width: u16) -> Line<'static> {
    let window = app.activity_window();
    let label = match app.activity.view {
        View::Today => "Today",
        View::Yesterday if app.activity.periods == 0 => "Yesterday",
        View::Yesterday => "Day",
        View::Week => "7 days",
    };
    let prs = app.pr_list_on();
    let stale = app.beads_error.is_some()
        || (prs && (app.activity.merges.stale || app.prs.error.is_some()));
    let available = usize::from(width).saturating_sub(if stale { 8 } else { 0 });
    let dates = if window.first == window.last {
        window.first.to_string()
    } else if available < 44 {
        format!(
            "{}–{}",
            window.first.format("%m-%d"),
            window.last.format("%m-%d")
        )
    } else {
        format!("{}–{}", window.first, window.last)
    };
    let mut spans = Vec::new();
    if available >= label.len() + text::width(&dates) + 17 {
        spans.push(Span::styled(" Activity · ", theme::accent()));
    } else {
        spans.push(Span::raw(" "));
    }
    spans.push(Span::styled(format!("{label} "), theme::accent()));
    if stale {
        spans.push(Span::styled("· stale ", theme::error()));
    }
    spans.push(Span::raw(format!("· {dates} ")));
    let mut counts = format!(
        "· ✓{} ○{} ~{}",
        digest.closed.len(),
        digest.created.len(),
        digest.changed.len()
    );
    if prs {
        counts.push_str(&format!(
            " ⇡{}{} ↑{}",
            digest.merged.len(),
            app.activity.merges.mark(),
            digest.opened.len()
        ));
    }
    counts.push_str(&format!(" ●{} ", digest.sessions.len()));
    spans.push(Span::styled(counts, theme::dim()));
    Line::from(spans)
}

fn item_line(item: &Item<'_>, glyph: char, width: u16, week: bool) -> Line<'static> {
    let (mark, id, title) = match item.subject {
        Subject::Bead(bead) => (
            Span::styled(glyph.to_string(), theme::accent()),
            bead.id.to_string(),
            bead.title.as_str(),
        ),
        Subject::PullRequest {
            number,
            title,
            bead,
        } => {
            let id = match bead {
                Some(id) => format!("#{number} {id}"),
                None => format!("#{number}"),
            };
            (Span::styled(glyph.to_string(), theme::code()), id, title)
        }
        Subject::Session(view) => {
            let s = &view.session;
            let id = if let Some(review) = &s.review {
                format!("#{}", review.number)
            } else if let Some(review) = &s.branch_review {
                format!("review {}", review.branch)
            } else if let Some(validation) = &s.validation {
                format!("checks {}", validation.run)
            } else if s.is_project() {
                s.name.clone()
            } else {
                s.bead_id.clone()
            };
            (
                Span::styled(view.status.glyph().to_string(), theme::agent(view.status)),
                id,
                view.title().unwrap_or(&s.agent),
            )
        }
    };
    let time = item
        .at
        .format(if week && width >= 32 {
            "%m-%d %H:%M"
        } else {
            "%H:%M"
        })
        .to_string();
    let space = usize::from(width).saturating_sub(time.len() + 5);
    let id = text::truncate(&id, space.saturating_sub(1));
    let room = space.saturating_sub(text::width(&id) + 1);
    let title = text::pad(&text::truncate(title, room), room);
    Line::from(vec![
        Span::raw("  "),
        mark,
        Span::styled(format!(" {id} "), theme::dim()),
        Span::raw(title),
        Span::styled(format!(" {time}"), theme::dim()),
    ])
}

// Keep the same item highlighted when a load inserts items above it.
#[derive(Debug)]
enum Cursor {
    Bead(char, BeadId),
    Pr(u64),
    Session(String),
}

enum Row<'a> {
    Text(Line<'static>),
    Item(char, Item<'a>),
}

impl Row<'_> {
    fn cursor(&self) -> Option<Cursor> {
        let Self::Item(glyph, item) = self else {
            return None;
        };
        Some(match item.subject {
            Subject::Bead(b) => Cursor::Bead(*glyph, b.id.clone()),
            Subject::PullRequest { number, .. } => Cursor::Pr(number),
            Subject::Session(s) => Cursor::Session(s.session.name.clone()),
        })
    }

    fn matches(&self, cursor: &Cursor) -> bool {
        let Self::Item(glyph, item) = self else {
            return false;
        };
        match (item.subject, cursor) {
            (Subject::Bead(b), Cursor::Bead(group, id)) => glyph == group && b.id == *id,
            (Subject::PullRequest { number, .. }, Cursor::Pr(n)) => number == *n,
            (Subject::Session(s), Cursor::Session(name)) => s.session.name == *name,
            _ => false,
        }
    }
}

/// The view, the keys and the mouse use the same rows.
fn rows<'a>(app: &App, d: &Digest<'a>) -> Vec<Row<'a>> {
    let prs = app.pr_list_on();
    let merges = &app.activity.merges;
    let loading = || Some("Loading…".to_owned());
    let merged_note = if !prs {
        None
    } else if merges
        .loaded
        .is_none_or(|(first, _)| first > app.merged_since())
    {
        loading()
    } else if merges.limited() {
        Some(format!("{}+ (list limit {MERGED_LIMIT})", d.merged.len()))
    } else {
        None
    };
    let opened_note = if prs && app.prs.list.is_none() && app.prs.error.is_none() {
        loading()
    } else {
        None
    };
    // A note replaces the count and keeps the header of an empty group.
    let groups = [
        ("Closed", '✓', &d.closed, None),
        ("Created", '○', &d.created, None),
        ("Changed", '~', &d.changed, None),
        ("PRs merged", '⇡', &d.merged, merged_note),
        ("PRs opened", '↑', &d.opened, opened_note),
        ("Agent sessions", '●', &d.sessions, None),
    ];
    let mut rows = Vec::new();
    for day in &d.days {
        let merged = if prs {
            format!(" ⇡{}{}", day.merged, merges.mark())
        } else {
            String::new()
        };
        let row = Line::from(vec![
            Span::styled(day.date.format("%a %m-%d").to_string(), theme::dim()),
            Span::raw(format!("  ✓{} ○{}{merged}", day.closed, day.created)),
        ]);
        rows.push(Row::Text(row));
    }
    for (name, glyph, items, note) in groups {
        if items.is_empty() && note.is_none() {
            continue;
        }
        let count = note.unwrap_or_else(|| items.len().to_string());
        let header = Line::from(vec![
            Span::styled(name, theme::heading()),
            Span::styled(format!(" · {count}"), theme::dim()),
        ]);
        rows.push(Row::Text(header));
        rows.extend(items.iter().map(|item| Row::Item(glyph, *item)));
    }
    if rows.is_empty() {
        rows.push(Row::Text(Line::styled("No activity.", theme::dim())));
    }
    // The decision records that wait for the operator (ARCHITECTURE 8.22).
    if let Some(line) = decisions::activity_line(app) {
        rows.insert(0, Row::Text(line));
    }
    if let Some(line) = voyages::activity_line(app) {
        rows.insert(0, Row::Text(line));
    }
    rows
}

impl ActivityState {
    fn selected(&self, rows: &[Row<'_>]) -> Option<usize> {
        self.cursor
            .as_ref()
            .and_then(|key| rows.iter().position(|row| row.matches(key)))
            .or_else(|| rows.iter().position(|row| matches!(row, Row::Item(..))))
    }

    fn offset(&self, len: usize, height: usize, selected: Option<usize>) -> usize {
        let top = self.top.min(len.saturating_sub(height));
        match selected {
            Some(i) => top.min(i).max((i + 1).saturating_sub(height)),
            None => top,
        }
    }
}

impl App {
    pub(super) fn activity_subject(&self) -> Option<Subject<'_>> {
        let rows = rows(self, &self.activity_digest());
        match rows.get(self.activity.selected(&rows)?)? {
            Row::Item(_, item) => Some(item.subject),
            Row::Text(_) => None,
        }
    }

    /// A click uses the window that was on the screen before the click.
    pub(super) fn highlight_activity(&mut self, click: Option<u16>) {
        let Some(area) = self.areas().right else {
            return;
        };
        let rows = rows(self, &self.activity_digest());
        let selected = self.activity.selected(&rows);
        let height = usize::from(area.height);
        let top =
            self.activity
                .offset(rows.len(), height, selected.filter(|_| self.activity.focus));
        let hit = click
            .and_then(|y| y.checked_sub(area.y))
            .map(|y| top + usize::from(y))
            .filter(|&i| matches!(rows.get(i), Some(Row::Item(..))));
        let next = hit.or(selected);
        let cursor = next.and_then(|i| rows[i].cursor());
        self.activity.top = self.activity.offset(rows.len(), height, next);
        self.activity.cursor = cursor;
        self.activity.focus = true;
    }

    pub(super) fn move_activity(&mut self, delta: isize) {
        let rows = rows(self, &self.activity_digest());
        let Some(mut at) = self.activity.selected(&rows) else {
            return;
        };
        for _ in 0..delta.unsigned_abs() {
            let item = |row: &Row| matches!(row, Row::Item(..));
            let next = if delta < 0 {
                rows[..at].iter().rposition(item)
            } else {
                rows[at + 1..].iter().position(item).map(|i| at + 1 + i)
            };
            let Some(i) = next else { break };
            at = i;
        }
        let height = usize::from(self.areas().right_size().1);
        let cursor = rows[at].cursor();
        let first = !rows[..at].iter().any(|r| matches!(r, Row::Item(..)));
        self.activity.top = if first {
            0
        } else {
            self.activity.offset(rows.len(), height, Some(at))
        };
        self.activity.cursor = cursor;
    }
}

pub fn render(app: &App, area: Rect, buf: &mut Buffer) {
    let d = app.activity_digest();
    // Draw the title here so the title and the rows use the same digest.
    buf.set_line(
        area.x - 1,
        area.y - 1,
        &title(app, &d, area.width),
        area.width + 1,
    );
    let rows = rows(app, &d);
    let state = &app.activity;
    let selected = state.selected(&rows).filter(|_| state.focus);
    let height = usize::from(area.height);
    let top = state.offset(rows.len(), height, selected);
    let hidden = rows.len().saturating_sub(top + height);
    for (y, (i, row)) in (area.y..area.bottom()).zip(rows.into_iter().enumerate().skip(top)) {
        let line = match row {
            Row::Text(line) => line,
            Row::Item(glyph, item) => item_line(&item, glyph, area.width, !d.days.is_empty()),
        };
        if selected == Some(i) {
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
    use crate::tui::app::{Msg, update};
    use crate::tui::testutil::{clock, key, loaded, press, with_prs};
    use chrono::{FixedOffset, TimeDelta};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn draw(app: &App) -> String {
        let mut term =
            Terminal::new(TestBackend::new(app.screen.width, app.screen.height)).unwrap();
        term.draw(|frame| {
            view::render(app, frame);
        })
        .unwrap();
        term.backend().to_string()
    }

    fn select_activity(app: &mut App) -> Vec<Cmd> {
        press(app, 'g');
        press(app, 'j');
        assert!(app.project_selected());
        let cmds = press(app, 'j');
        assert!(app.activity_selected());
        assert_eq!(app.selected_id(), None);
        cmds
    }

    fn load(cmds: &[Cmd]) -> Option<(PrScope, NaiveDate)> {
        cmds.iter().find_map(|cmd| match cmd {
            Cmd::LoadMergedPrs { scope, since } => Some((*scope, *since)),
            _ => None,
        })
    }

    fn merged() -> Msg {
        Msg::MergedPrs {
            scope: PrScope::Mine,
            result: Ok(vec![MergedPullRequest {
                number: 31,
                title: "Fix the footer".into(),
                url: String::new(),
                author: "alice".into(),
                head: "bead/bdtest-a91".into(),
                cross_repository: false,
                merged_at: clock(),
            }]),
        }
    }

    #[test]
    fn today_shows_local_times_and_all_groups_without_tabs() {
        let mut app = with_prs(126, 28);
        app.local_offset = FixedOffset::east_opt(7200).unwrap();
        let mut beads = crate::tui::testutil::beads();
        beads[6].closed_at = Some(clock());
        beads[2].created_at = clock() - TimeDelta::hours(4);
        update(&mut app, Msg::BeadsLoaded(Ok(beads)));
        let cmds = select_activity(&mut app);
        assert_eq!(
            load(&cmds),
            Some((PrScope::Mine, "2026-12-03".parse().unwrap()))
        );
        assert!(draw(&app).contains("PRs merged · Loading…"));
        update(&mut app, merged());
        let frame = draw(&app);
        assert!(!frame.lines().next().unwrap().contains("Details"));
        for text in [
            "◷ Activity",
            "Activity · Today",
            "Closed · 1",
            "Created · 1",
            "Changed · 3",
            "PRs merged · 1",
            "PRs opened · 4",
            "Agent sessions · 2",
            "⇡ #31 bdtest-a91 Fix the footer",
            "↑ #7 bdtest-hkd.2 Session store",
            "12:04",
        ] {
            assert!(frame.contains(text), "{text}\n{frame}");
        }
        insta::assert_snapshot!(frame);
    }

    #[test]
    fn the_row_is_above_the_beads_and_off_hides_both_pr_groups() {
        let mut app = loaded(120, 26);
        press(&mut app, 'k');
        assert_eq!(load(&press(&mut app, 'k')), None);
        assert!(app.activity_selected());
        assert!(!draw(&app).contains("PRs "));
        for c in ['h', 'l', ' ', 'c', 'm', 'C', 'o'] {
            let cmds = press(&mut app, c);
            assert!(app.overlay.is_none());
            assert!(
                cmds.iter()
                    .all(|cmd| !matches!(cmd, Cmd::Bead(_) | Cmd::LoadMergedPrs { .. }))
            );
        }
        press(&mut app, 'k');
        assert!(app.project_selected());
        press(&mut app, 'j');
        assert!(app.activity_selected());
        press(&mut app, 'j');
        press(&mut app, 'j');
        assert!(app.selected_bead().is_some());
    }

    #[test]
    fn only_a_visible_panel_loads_and_an_error_keeps_the_last_list() {
        let mut app = with_prs(80, 28);
        assert_eq!(load(&select_activity(&mut app)), None);
        let tick = |n| Msg::Tick(clock() + TimeDelta::seconds(n));
        let cmds = update(&mut app, key(KeyCode::Tab));
        assert!(load(&cmds).is_some());
        assert_eq!(load(&update(&mut app, tick(75))), None);
        update(&mut app, merged());
        assert_eq!(load(&update(&mut app, tick(134))), None);
        assert!(load(&update(&mut app, tick(135))).is_some());
        update(
            &mut app,
            Msg::MergedPrs {
                scope: PrScope::Mine,
                result: Err("offline".into()),
            },
        );
        let frame = draw(&app);
        assert!(
            frame.contains("stale") && frame.contains("Fix the footer"),
            "{frame}"
        );
        update(&mut app, key(KeyCode::Esc));
        assert_eq!(load(&update(&mut app, tick(200))), None);
    }

    #[test]
    fn v_cycles_the_views_and_the_week_starts_with_seven_daily_counts() {
        let mut app = with_prs(130, 36);
        let mut beads = crate::tui::testutil::beads();
        beads[0].created_at = clock() - TimeDelta::days(6);
        update(&mut app, Msg::BeadsLoaded(Ok(beads)));
        select_activity(&mut app);
        update(&mut app, merged());
        assert!(draw(&app).contains("Today · 2026-12-04"));
        let cmds = press(&mut app, 'v');
        assert_eq!(
            load(&cmds),
            Some((PrScope::Mine, "2026-12-03".parse().unwrap()))
        );
        let yesterday = draw(&app);
        assert!(yesterday.contains("Yesterday · 2026-12-03"));
        assert!(yesterday.contains("Closed · 1"));
        assert!(!yesterday.contains("Agent sessions"));
        // The load for the week waits for the load for yesterday.
        assert_eq!(load(&press(&mut app, 'v')), None);
        let cmds = update(&mut app, merged());
        assert_eq!(
            load(&cmds),
            Some((PrScope::Mine, "2026-11-28".parse().unwrap()))
        );
        update(&mut app, merged());
        let week = draw(&app);
        assert!(week.contains("7 days · 2026-11-28–2026-12-04"), "{week}");
        for (row, expected) in [
            "Fri 12-04  ✓0 ○0 ⇡1",
            "Thu 12-03  ✓1 ○0 ⇡0",
            "Wed 12-02  ✓0 ○0 ⇡0",
            "Tue 12-01  ✓0 ○0 ⇡0",
            "Mon 11-30  ✓0 ○0 ⇡0",
            "Sun 11-29  ✓0 ○0 ⇡0",
            "Sat 11-28  ✓0 ○1 ⇡0",
            "Closed · 1",
            "12-03 10:04",
            "Created · 1",
        ]
        .iter()
        .enumerate()
        {
            assert!(
                week.lines().nth(row + 1).unwrap().contains(expected),
                "{expected}\n{week}"
            );
        }
        assert_eq!(load(&press(&mut app, 'v')), None, "the list covers today");
        assert!(draw(&app).contains("Today · 2026-12-04"));
    }

    #[test]
    fn a_list_at_the_limit_marks_the_merged_counts_also_for_an_empty_period() {
        let merged = |count| {
            let mut msg = merged();
            if let Msg::MergedPrs {
                result: Ok(list), ..
            } = &mut msg
            {
                *list = vec![list[0].clone(); count];
            }
            msg
        };
        let mut app = with_prs(130, 36);
        select_activity(&mut app);
        update(&mut app, merged(MERGED_LIMIT - 1));
        press(&mut app, 'v');
        press(&mut app, 'v');
        update(&mut app, merged(MERGED_LIMIT - 1));
        update(&mut app, merged(MERGED_LIMIT - 1));
        let frame = draw(&app);
        assert!(frame.contains("PRs merged · 199 "), "{frame}");
        assert!(frame.contains("Fri 12-04  ✓0 ○0 ⇡199 "), "{frame}");
        assert!(!frame.contains("list limit"), "{frame}");

        // The result for an earlier period reaches the limit.
        assert!(load(&press(&mut app, '[')).is_some());
        update(&mut app, merged(MERGED_LIMIT));
        let frame = draw(&app);
        assert!(
            frame.contains("PRs merged · 0+ (list limit 200)"),
            "{frame}"
        );
        assert!(frame.contains("Fri 11-27  ✓0 ○0 ⇡0+"), "{frame}");
        press(&mut app, ']');
        let frame = draw(&app);
        assert!(
            frame.contains("PRs merged · 200+ (list limit 200)"),
            "{frame}"
        );
        assert!(frame.contains(" ⇡200+ ↑"), "{frame}");
        assert!(frame.contains("Fri 12-04  ✓0 ○0 ⇡200+"), "{frame}");
    }

    #[test]
    fn the_merged_list_starts_at_the_utc_date_of_local_midnight() {
        for (hours, since) in [(2, "2026-12-03"), (0, "2026-12-04"), (-5, "2026-12-04")] {
            let mut app = with_prs(120, 28);
            app.local_offset = FixedOffset::east_opt(hours * 3600).unwrap();
            assert_eq!(
                load(&select_activity(&mut app)),
                Some((PrScope::Mine, since.parse().unwrap())),
                "{hours}"
            );
        }
    }

    #[test]
    fn brackets_move_whole_periods_up_to_today_and_off_omits_merged_counts() {
        let mut app = loaded(120, 26);
        select_activity(&mut app);
        for (key, date) in [
            (']', "Today · 2026-12-04"),
            ('[', "Yesterday · 2026-12-03"),
            ('[', "Day · 2026-12-02"),
            (']', "Yesterday · 2026-12-03"),
            (']', "Today · 2026-12-04"),
            ('v', "Yesterday · 2026-12-03"),
            ('v', "7 days · 2026-11-28–2026-12-04"),
            ('[', "7 days · 2026-11-21–2026-11-27"),
            (']', "7 days · 2026-11-28–2026-12-04"),
            (']', "7 days · 2026-11-28–2026-12-04"),
        ] {
            assert_eq!(load(&press(&mut app, key)), None);
            let frame = draw(&app);
            assert!(frame.contains(date), "{date}\n{frame}");
            assert!(!frame.contains('⇡'));
        }
    }

    #[test]
    fn changing_the_scope_discards_the_old_result() {
        let mut app = with_prs(120, 28);
        select_activity(&mut app);
        assert_eq!(load(&press(&mut app, 'M')), None);
        let cmds = update(&mut app, merged());
        assert_eq!(load(&cmds), Some((PrScope::All, clock().date_naive())));
        let frame = draw(&app);
        assert!(frame.contains("PRs opened · Loading…"));
        assert!(!frame.contains("Fix the footer"));
    }
}

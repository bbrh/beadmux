//! Activity in the project section (ARCHITECTURE 9.15).

use beadmux_core::activity::{self, Digest, Item, PullRequests, Subject, View, Window};
use beadmux_core::config::PrScope;
use beadmux_core::pr_list::MergedPullRequest;
use chrono::{DateTime, NaiveDate, NaiveTime, Utc};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

use super::app::{App, Cmd, PR_INTERVAL, ProjectRow};
use super::{layout, text, theme, view};

#[derive(Debug, Default)]
pub struct ActivityState {
    scope: PrScope,
    loading: bool,
    loaded_at: Option<DateTime<Utc>>,
    merged: Vec<MergedPullRequest>,
    stale: bool,
}

impl App {
    pub fn activity_selected(&self) -> bool {
        self.project_row() == Some(ProjectRow::Activity)
    }

    pub(super) fn local_day(&self) -> NaiveDate {
        self.clock.with_timezone(&self.local_offset).date_naive()
    }

    fn activity_window(&self) -> Window {
        Window::new(self.local_day(), View::Today, 0)
    }

    pub(super) fn sync_activity(&mut self, cmds: &mut Vec<Cmd>) {
        let scope = self.prs.scope;
        if self.activity.scope != scope {
            self.activity = ActivityState {
                scope,
                loading: self.activity.loading,
                ..ActivityState::default()
            };
        }
        if !self.activity_selected()
            || !self.right_visible()
            || !layout::fits(self.screen)
            || !self.pr_list_on()
            || self.activity.loading
            || self
                .activity
                .loaded_at
                .is_some_and(|at| self.clock - at < PR_INTERVAL)
        {
            return;
        }
        // The first local day can start on the previous UTC date.
        let since = self
            .activity_window()
            .first
            .and_time(NaiveTime::MIN)
            .checked_sub_offset(self.local_offset)
            .map_or(NaiveDate::MIN, |midnight| midnight.date());
        self.activity.loading = true;
        cmds.push(Cmd::LoadMergedPrs { scope, since });
    }

    pub(super) fn on_merged_prs(
        &mut self,
        scope: PrScope,
        result: Result<Vec<MergedPullRequest>, String>,
    ) {
        self.activity.loading = false;
        if scope != self.prs.scope {
            return;
        }
        self.activity.loaded_at = Some(self.clock);
        self.activity.stale = result.is_err();
        if let Ok(list) = result {
            self.activity.merged = list;
        }
    }

    fn activity_digest(&self) -> Digest<'_> {
        let beads = self.tree.iter().flat_map(|tree| tree.beads());
        let prs = if self.pr_list_on() {
            PullRequests {
                open: self.prs.all(),
                merged: &self.activity.merged,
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

fn title(app: &App, digest: &Digest<'_>) -> Line<'static> {
    let mut spans = vec![Span::styled(" Activity · Today ", theme::accent())];
    let prs = app.pr_list_on();
    if app.beads_error.is_some() || (prs && (app.activity.stale || app.prs.error.is_some())) {
        spans.push(Span::styled("· stale ", theme::error()));
    }
    let mut counts = format!(
        "· ✓{} ○{} ~{}",
        digest.closed.len(),
        digest.created.len(),
        digest.changed.len()
    );
    if prs {
        counts.push_str(&format!(
            " ⇡{} ↑{}",
            digest.merged.len(),
            digest.opened.len()
        ));
    }
    counts.push_str(&format!(" ●{} ", digest.sessions.len()));
    spans.push(Span::styled(counts, theme::dim()));
    Line::from(spans)
}

fn item_line(item: &Item<'_>, glyph: char, width: u16) -> Line<'static> {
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
    let time = item.at.format("%H:%M").to_string();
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

pub fn render(app: &App, area: Rect, buf: &mut Buffer) {
    let d = app.activity_digest();
    // Draw the title here so the title and the rows use the same digest.
    buf.set_line(area.x - 1, area.y - 1, &title(app, &d), area.width + 1);
    let prs = app.pr_list_on();
    let groups = [
        ("Closed", '✓', &d.closed, false),
        ("Created", '○', &d.created, false),
        ("Changed", '~', &d.changed, false),
        (
            "PRs merged",
            '⇡',
            &d.merged,
            prs && app.activity.loaded_at.is_none(),
        ),
        (
            "PRs opened",
            '↑',
            &d.opened,
            prs && app.prs.list.is_none() && app.prs.error.is_none(),
        ),
        ("Agent sessions", '●', &d.sessions, false),
    ];
    let mut y = area.y;
    let mut hidden = 0;
    for (name, glyph, items, loading) in groups {
        if items.is_empty() && !loading {
            continue;
        }
        let count = if loading {
            "Loading…".to_owned()
        } else {
            items.len().to_string()
        };
        let header = Line::from(vec![
            Span::styled(name, theme::heading()),
            Span::styled(format!(" · {count}"), theme::dim()),
        ]);
        if y < area.bottom() {
            buf.set_line(area.x, y, &header, area.width);
            y += 1;
        }
        for item in items {
            if y == area.bottom() {
                hidden += 1;
            } else {
                buf.set_line(area.x, y, &item_line(item, glyph, area.width), area.width);
                y += 1;
            }
        }
    }
    if y == area.y {
        buf.set_line(
            area.x,
            y,
            &Line::styled("No activity.", theme::dim()),
            area.width,
        );
    }
    view::more(hidden, area, buf);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::app::{Msg, update};
    use crate::tui::testutil::{clock, key, loaded, press, with_prs};
    use chrono::{FixedOffset, TimeDelta};
    use crossterm::event::KeyCode;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn draw(app: &App) -> String {
        let mut term =
            Terminal::new(TestBackend::new(app.screen.width, app.screen.height)).unwrap();
        term.draw(|frame| view::render(app, frame)).unwrap();
        term.backend().to_string()
    }

    fn select_activity(app: &mut App) -> Vec<Cmd> {
        press(app, 'g');
        press(app, 'j');
        press(app, 'j');
        assert!(app.map_selected());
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
        assert!(app.map_selected());
        press(&mut app, 'j');
        assert!(app.activity_selected());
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

//! Draws the runs (`W`, ARCHITECTURE 9.18). The text comes from
//! [`crate::tui::runs`].

use beadmux_core::course::question::Choice;
use beadmux_core::delegate::counted;
use beadmux_core::runs::ActionKind;
use beadmux_core::worktree::WorktreeState;
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::Style;
use ratatui::text::Line;

use super::overlay::{dialog, input_dialog, mark_hidden};
use crate::tui::app::App;
use crate::tui::runs::{Ask, Dialog, Window, confirm_lines, detail, gone, head, list, note};
use crate::tui::text;
use crate::tui::theme;

const WIDTH: u16 = 104;
const QUESTION_WIDTH: u16 = 76;
/// The rows of the border and of the space around the window.
const FRAME_ROWS: u16 = 4;

pub fn visible(screen: Rect) -> usize {
    usize::from(screen.height.saturating_sub(FRAME_ROWS)).max(1)
}

/// The lines of the window.
struct Page {
    /// They do not scroll.
    head: Vec<Line<'static>>,
    lines: Vec<Line<'static>>,
    /// The first one of `lines` on the screen.
    top: usize,
}

impl Page {
    fn new(app: &App, window: &Window, screen: Rect) -> Self {
        let mut page = Self {
            head: Vec::new(),
            lines: Vec::new(),
            top: 0,
        };
        let Some(found) = &app.runs else {
            let text = Line::styled("Reading the runs…", theme::faint());
            page.lines.push(text);
            return page;
        };
        let room = usize::from(WIDTH.min(screen.width.saturating_sub(4))).saturating_sub(4);
        if window.detail {
            let text = match window.target(found) {
                Some(run) => detail(app, run, found),
                None => gone(),
            };
            page.lines = text::wrap(&text, room);
            page.top = window.scroll.min(page.below(screen, 0));
            return page;
        }
        page.head = text::wrap(&head(app, window, found, room), room);
        // A small screen keeps space for the list.
        page.head.truncate(visible(screen) / 2);
        let rows = window.rows(found);
        page.lines
            .extend(text::wrap(note(window, &rows).as_slice(), room));
        let at = window.index(&rows);
        for (index, row) in list(app, &rows, at).iter().enumerate() {
            let start = page.lines.len();
            page.lines.extend(text::wrap(row, room));
            if Some(index) == at {
                page.top = page.below(screen, 0).min(start);
            }
        }
        page
    }

    /// The rows for `lines`.
    fn height(&self, screen: Rect) -> usize {
        visible(screen).saturating_sub(self.head.len()).max(1)
    }

    /// The number of lines below the screen when `top` is the first line.
    fn below(&self, screen: Rect, top: usize) -> usize {
        self.lines.len().saturating_sub(top + self.height(screen))
    }
}

/// The largest first line of the details.
pub fn max_scroll(app: &App, window: &Window, screen: Rect) -> usize {
    Page::new(app, window, screen).below(screen, 0)
}

/// Draws the window. Returns the cursor position of an input.
pub fn render(app: &App, window: &Window, area: Rect, buf: &mut Buffer) -> Option<Position> {
    let page = Page::new(app, window, area);
    let body = page.lines.iter().skip(page.top).take(page.height(area));
    let shown: Vec<Line<'static>> = page.head.iter().chain(body).cloned().collect();
    let title = match (&window.busy, window.detail) {
        (Some(_), _) => " Runs · working… ",
        (None, true) => " Run ",
        (None, false) => " Runs ",
    };
    let color = theme::ACCENT_BRIGHT;
    let inner = dialog(area, buf, title, color, WIDTH, &shown);
    mark_hidden(inner, buf, page.top, page.below(area, page.top));

    dialog_over(app, window, area, buf)
}

/// Draws the question over the window.
fn dialog_over(app: &App, window: &Window, area: Rect, buf: &mut Buffer) -> Option<Position> {
    let color = theme::ACCENT_BRIGHT;
    let mut ask = |title: &str, lines: &[Line<'static>]| {
        dialog(area, buf, title, color, QUESTION_WIDTH, lines);
        None
    };
    match window.dialog.as_ref()? {
        Dialog::Confirm(action, reach) => {
            let found = app.runs.as_ref()?;
            let run = found.run(window.selected.as_deref()?)?;
            let lines = confirm_lines(action, reach, run, found);
            let mut lines: Vec<Line<'static>> = lines.into_iter().map(Line::raw).collect();
            if action.kind == ActionKind::Remove
                && let Some(state) = worktree_state(app, action.session.as_deref())
            {
                lines.push(state);
            }
            ask(&format!(" {} ", action.kind.label()), &lines)
        }
        Dialog::Choose(_, _, selected) => {
            let choices = Choice::ALL.into_iter().enumerate();
            let lines = choices.flat_map(|(at, choice)| {
                let note = format!("{}.", choice.consequence());
                row(at == *selected, choice.label(), Some(&note))
            });
            ask(" Answer ", &lines.collect::<Vec<_>>())
        }
        Dialog::Menu(menu) => {
            let notes = menu.notes.iter();
            let notes = notes.map(|note| Line::styled(note.clone(), theme::dim()));
            let mut lines: Vec<Line<'static>> = notes.collect();
            for (at, entry) in menu.rows.iter().enumerate() {
                let note = entry.note.as_ref().map(|note| format!("It {note}."));
                lines.extend(row(at == menu.at, &entry.label, note.as_deref()));
            }
            ask(menu.title, &lines)
        }
        Dialog::Input(what, _, input) => {
            let (title, hint, note) = match what {
                Ask::PauseReason => (
                    " Pause ",
                    "Why (optional)",
                    "An action that runs continues. No new action starts.",
                ),
                Ask::TakeOverReason => (
                    " Continue manually ",
                    "Why (optional)",
                    "This ends the run. The session, the branch and the worktree stay.",
                ),
                Ask::Note(_, choice) => (
                    " Answer ",
                    "A note for the next attempt (optional)",
                    choice.label(),
                ),
            };
            let notes = vec![Line::styled(note, theme::dim())];
            Some(input_dialog(area, buf, title, input, hint, notes))
        }
        Dialog::Form(_, form) => {
            super::queue::render_form(form, area, buf);
            None
        }
        Dialog::Reading(..) => ask(" Approve ", &[Line::raw("Making the plan…")]),
        Dialog::Plan(_, plan, text) => {
            let question = format!("{} y/n", plan.question());
            super::start::plan_dialog(text, " Approve ", &question, false, area, buf);
            None
        }
    }
}

/// A row of a menu, with what it does.
fn row(is_selected: bool, label: &str, note: Option<&str>) -> Vec<Line<'static>> {
    let (pointer, style) = match is_selected {
        true => ("› ", theme::accent_bold()),
        false => ("  ", Style::new()),
    };
    let mut lines = vec![Line::styled(format!("{pointer}{label}"), style)];
    lines.extend(note.map(|note| Line::styled(format!("  {note}"), theme::dim())));
    lines
}

/// The work that the worktree of the session `name` has. git keeps a worktree
/// with changes.
fn worktree_state(app: &App, name: Option<&str>) -> Option<Line<'static>> {
    let mut sessions = app.sessions.iter();
    let view = sessions.find(|view| Some(view.session.name.as_str()) == name)?;
    let Some(WorktreeState::Known(counts)) = &view.worktree_state else {
        return None;
    };
    let text = format!(
        "The worktree has {} without a commit and {}.",
        counted(
            counts.changed_files + counts.untracked_files,
            "file",
            "files"
        ),
        counted(
            counts.unmerged_commits,
            "unmerged commit",
            "unmerged commits"
        )
    );
    Some(Line::styled(text, theme::work()))
}

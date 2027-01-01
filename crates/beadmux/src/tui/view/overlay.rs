//! Dialogs over the main screen: help, the close reason input, the rename
//! dialog, the status menu, the start window, the terminal menu, the base
//! branch menu of a pull request, the bead form, confirmations and errors.

use beadmux_core::decisions::clean_line;
use beadmux_core::terminal::TerminalDir;
use beadmux_core::{BaseBranch, is_valid_session_name};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Padding, Widget};
use tui_input::Input;

use crate::tui::app::{App, BeadTarget, Overlay, PROJECT_ID, STATUS_CHOICES, label, status_label};
use crate::tui::help;
use crate::tui::text::{self, DocLine};
use crate::tui::theme;

/// Draws the overlay. Returns the cursor position of an input.
pub fn render(app: &App, area: Rect, buf: &mut Buffer) -> Option<Position> {
    match app.overlay.as_ref()? {
        Overlay::Filter(_) => None,
        Overlay::Help { scroll, query } => Some(help(app, *scroll, query, area, buf)),
        Overlay::CloseReason { beads, input } => {
            let title = format!(" Close {} ", beads.title());
            let hint = "Reason (optional)";
            Some(input_dialog(area, buf, &title, input, hint, Vec::new()))
        }
        Overlay::Rename(dialog) => {
            let target = &dialog.target;
            let title = format!(" Rename the {} {} ", target.noun(), target.name());
            let note = Line::from(vec![
                Span::styled("Default name: ", theme::dim()),
                Span::raw(dialog.default.clone()),
                Span::styled(". Ctrl-r or an empty name resets to it.", theme::dim()),
            ]);
            let (input, hint) = (&dialog.input, dialog.default.as_str());
            Some(input_dialog(area, buf, &title, input, hint, vec![note]))
        }
        Overlay::Folders(picker) => {
            super::paths::folders(picker, area, buf);
            None
        }
        Overlay::Paths(window) => {
            super::paths::window(window, area, buf);
            None
        }
        Overlay::StatusMenu { beads, index } => {
            status_menu(app, beads, *index, area, buf);
            None
        }
        Overlay::StartForm(form) => super::start::render(form, area, buf),
        Overlay::History(browser) => crate::tui::history::view::render(app, browser, area, buf),
        Overlay::Delegate(window) => {
            super::delegate::render(window, area, buf);
            None
        }
        Overlay::TerminalMenu { dirs, index } => {
            terminal_menu(dirs, *index, area, buf);
            None
        }
        Overlay::PrMenu {
            branch,
            bases,
            index,
            ..
        } => {
            pr_menu(branch, bases, *index, area, buf);
            None
        }
        Overlay::ConfirmPr {
            branch,
            base,
            uncommitted,
            ..
        } => {
            let noun = if *uncommitted == 1 { "file" } else { "files" };
            let verb = if *uncommitted == 1 { "has" } else { "have" };
            let lines = vec![
                Line::from(vec![
                    Span::raw("Open a pull request of "),
                    Span::styled(branch.clone(), theme::accent()),
                    Span::raw(" to "),
                    Span::styled(base.clone(), theme::accent()),
                    Span::raw("? y/n"),
                ]),
                Line::styled(
                    format!(
                        "{uncommitted} {noun} in the worktree {verb} changes that are not \
                         committed. The pull request does not contain them."
                    ),
                    theme::dim(),
                ),
            ];
            dialog(
                area,
                buf,
                " Pull request ",
                theme::ACCENT_BRIGHT,
                64,
                &lines,
            );
            None
        }
        Overlay::BeadForm(form) => super::form::render(app, form, area, buf),
        Overlay::Capacity(window) => {
            super::capacity::render(window, area, buf);
            None
        }
        Overlay::Decisions(inbox) => super::decisions::render(app, inbox, area, buf),
        Overlay::Course(window) => super::course::render(window, app.machine.as_ref()?, area, buf),
        Overlay::Runs(window) => super::runs::render(app, window, area, buf),
        Overlay::QueueForm(form) => {
            super::queue::render_form(form, area, buf);
            None
        }
        Overlay::QueueRemove(target) => {
            let line = Line::from(vec![
                Span::raw("Remove "),
                Span::styled(clean_line(&target.bead), theme::accent()),
                Span::raw(" from the queue? y/n"),
            ]);
            let color = theme::ACCENT_BRIGHT;
            dialog(area, buf, " Remove from the queue ", color, 64, &[line]);
            None
        }
        Overlay::ConfirmStart { bead, choice, .. } => {
            let live = app.sessions_of(bead).iter().filter(|s| s.is_live()).count();
            let question = if live == 1 {
                "Start a second agent on "
            } else {
                "Start one more agent on "
            };
            let noun = if live == 1 { "agent" } else { "agents" };
            let owner = if *bead == PROJECT_ID {
                "The project root"
            } else {
                "The bead"
            };
            let mut detail = format!("{owner} has {live} live {noun}.");
            if choice.worktree == Some(false) {
                detail.push_str(" The new agent runs in the project root.");
            }
            let lines = vec![
                Line::from(vec![
                    Span::raw(question),
                    Span::styled(label(bead), theme::accent()),
                    Span::raw("? y/n"),
                ]),
                Line::styled(detail, theme::dim()),
            ];
            dialog(area, buf, " Start agent ", theme::ACCENT_BRIGHT, 64, &lines);
            None
        }
        Overlay::ConfirmStop { bead, name } => {
            let lines = vec![
                Line::from(vec![
                    Span::raw("Stop the agent on "),
                    Span::styled(label(bead), theme::accent()),
                    Span::raw("?"),
                ]),
                Line::styled(
                    format!("tmux kills {name}. The record stays, so r can resume it."),
                    theme::dim(),
                ),
            ];
            dialog(area, buf, " Stop agent ", theme::ACCENT_BRIGHT, 64, &lines);
            None
        }
        Overlay::ConfirmUnlock { name, live } => {
            let mut lines = vec![Line::from(vec![
                Span::raw("Unlock the project files for "),
                Span::styled(name.clone(), theme::accent()),
                Span::raw("? y/n"),
            ])];
            let first = if *live {
                "The agent stops now. Then the same conversation resumes without the lock."
            } else {
                "The conversation resumes without the lock."
            };
            for text in [
                first,
                "The agent can then change all files in the project root.",
                "The next resume with r locks the session again.",
            ] {
                lines.push(Line::styled(text, theme::dim()));
            }
            dialog(area, buf, " Unlock ", theme::ACCENT_BRIGHT, 64, &lines);
            None
        }
        Overlay::ConfirmRootPull(offer) => {
            let state = match &offer.state {
                Ok(state) => {
                    let head: String = state.head.chars().take(7).collect();
                    Line::from(vec![
                        Span::styled(state.branch.clone(), theme::accent()),
                        Span::raw(format!(" at {head}, from {}", state.upstream)),
                    ])
                }
                Err(error) => Line::styled(error.clone(), theme::error()),
            };
            // An agent wrote the name, so only a valid name shows.
            let session = offer.request.session.as_deref();
            let who = session
                .filter(|name| is_valid_session_name(name))
                .unwrap_or("A bdm command");
            let lines = vec![
                Line::from(vec![
                    Span::raw("Run "),
                    Span::styled("git pull --ff-only", theme::accent()),
                    Span::raw(" in the project root? y/n"),
                ]),
                state,
                Line::styled(format!("{who} asks for it."), theme::dim()),
                Line::styled(
                    "bdm runs the command one time, outside the lock, with the git hooks.",
                    theme::dim(),
                ),
            ];
            dialog(
                area,
                buf,
                " Pull the project root ",
                theme::ACCENT_BRIGHT,
                64,
                &lines,
            );
            None
        }
        Overlay::ConfirmStopTerminal { name, label } => {
            let lines = vec![
                Line::from(vec![
                    Span::raw("Stop the terminal "),
                    Span::styled(name.clone(), theme::accent()),
                    Span::raw("?"),
                ]),
                Line::styled(
                    format!("tmux kills the shell and the programs in it: {label}."),
                    theme::dim(),
                ),
            ];
            dialog(
                area,
                buf,
                " Stop terminal ",
                theme::ACCENT_BRIGHT,
                64,
                &lines,
            );
            None
        }
        Overlay::ConfirmRemove {
            name,
            worktree,
            state,
            terminals,
        } => {
            let mut lines = vec![
                Line::from(vec![
                    Span::raw("Remove the worktree of "),
                    Span::styled(name.clone(), theme::accent()),
                    Span::raw("? y/b/n"),
                ]),
                Line::styled(worktree.path.display().to_string(), theme::dim()),
            ];
            let mut work = Vec::new();
            for part in crate::tui::summary::git_state(state.as_ref()) {
                if !work.is_empty() {
                    work.push(Span::styled(" · ", theme::dim()));
                }
                work.push(part);
            }
            if !work.is_empty() {
                lines.push(Line::from(work));
            }
            match terminals {
                0 => {}
                1 => lines.push(Line::styled(
                    "A terminal runs in the worktree. It stops with the worktree.",
                    theme::accent(),
                )),
                n => lines.push(Line::styled(
                    format!("{n} terminals run in the worktree. They stop with the worktree."),
                    theme::accent(),
                )),
            }
            lines.extend([
                Line::styled(
                    "git does not remove a worktree with changes or untracked files. \
                     The record of the agent goes away.",
                    theme::dim(),
                ),
                Line::styled(
                    if worktree.branch.is_empty() {
                        "The worktree of a review has no branch. y removes it.".to_owned()
                    } else {
                        format!(
                            "y keeps the branch {}. b also deletes it with git branch -d.",
                            worktree.branch
                        )
                    },
                    theme::dim(),
                ),
            ]);
            dialog(
                area,
                buf,
                " Remove worktree ",
                theme::ACCENT_BRIGHT,
                72,
                &lines,
            );
            None
        }
        Overlay::ConfirmForget { bead, name } => {
            let lines = vec![
                Line::from(vec![
                    Span::raw("Remove the agent on "),
                    Span::styled(label(bead), theme::accent()),
                    Span::raw("? y/n"),
                ]),
                Line::styled(
                    format!("The record of {name} goes away, so r cannot resume it."),
                    theme::dim(),
                ),
                Line::styled(
                    "The agent has no worktree. The project files do not change.",
                    theme::dim(),
                ),
            ];
            dialog(
                area,
                buf,
                " Remove agent ",
                theme::ACCENT_BRIGHT,
                72,
                &lines,
            );
            None
        }
        Overlay::ConfirmQuit => {
            let detail = match app.live_agents() {
                0 => "No agent is live.".to_owned(),
                1 => "The live agent continues to run in tmux.".to_owned(),
                n => format!("The {n} live agents continue to run in tmux."),
            };
            let lines = vec![
                Line::raw("Quit bdm? y/n"),
                Line::styled(detail, theme::dim()),
            ];
            dialog(area, buf, " Quit ", theme::ACCENT_BRIGHT, 48, &lines);
            None
        }
        Overlay::Error { title, body } => {
            let width = area.width.saturating_sub(8).min(90);
            let inner = usize::from(width.saturating_sub(4));
            let docs: Vec<DocLine> = body
                .lines()
                .map(|l| DocLine::new(vec![Span::raw(l.to_owned())]))
                .collect();
            let mut lines = text::wrap(&docs, inner);
            let max = usize::from(area.height.saturating_sub(8));
            if lines.len() > max {
                lines.drain(..lines.len() - max);
            }
            dialog(area, buf, &format!(" {title} "), theme::RED, width, &lines);
            None
        }
    }
}

/// Draws a centered box with the lines. Returns the inner area.
pub(super) fn dialog(
    area: Rect,
    buf: &mut Buffer,
    title: &str,
    color: Color,
    width: u16,
    lines: &[Line<'static>],
) -> Rect {
    let width = width.min(area.width.saturating_sub(4));
    let docs: Vec<DocLine> = lines
        .iter()
        .map(|l| DocLine::new(l.spans.clone()))
        .collect();
    let lines = text::wrap(&docs, usize::from(width.saturating_sub(4)));
    let height =
        (u16::try_from(lines.len()).unwrap_or(u16::MAX) + 2).min(area.height.saturating_sub(2));
    let rect = Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    );
    Clear.render(rect, buf);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(color))
        .title(Line::styled(title.to_owned(), Style::new().fg(color)))
        .padding(Padding::horizontal(1));
    let inner = block.inner(rect);
    block.render(rect, buf);
    for (y, line) in (inner.y..inner.bottom()).zip(&lines) {
        buf.set_line(inner.x, y, line, inner.width);
    }
    inner
}

/// The help: the search line, a rule, and the visible help lines. Returns
/// the cursor position of the search.
fn help(app: &App, scroll: usize, query: &Input, area: Rect, buf: &mut Buffer) -> Position {
    let help = help::build(app, query.value());
    let visible = help::visible_rows(area);
    let scroll = scroll.min(help.lines.len().saturating_sub(visible));
    let width = help::width(area);
    let rule = "─".repeat(usize::from(width.saturating_sub(4)));
    // The search line goes on the first row after `dialog` draws the box.
    let mut shown = vec![Line::default(), Line::styled(rule, theme::border())];
    shown.extend(help.lines.iter().skip(scroll).take(visible).cloned());
    let inner = dialog(area, buf, " Keys ", theme::ACCENT_BRIGHT, width, &shown);
    let hidden = help.lines.len().saturating_sub(scroll + visible);
    mark_hidden(inner, buf, scroll, hidden);
    help_search(query, help.matches, inner, buf)
}

/// The search line of the help: the query, or a hint for an empty query,
/// and the number of matches at the right. Returns the cursor position.
fn help_search(query: &Input, matches: Option<usize>, inner: Rect, buf: &mut Buffer) -> Position {
    let count = match matches {
        None => String::new(),
        Some(0) => "no match".to_owned(),
        Some(1) => "1 match".to_owned(),
        Some(n) => format!("{n} matches"),
    };
    let count = Line::styled(count, theme::faint());
    let count_width = u16::try_from(count.width()).unwrap_or(0);
    let field = usize::from(inner.width.saturating_sub(count_width + 3));
    let line = Line::from(vec![
        Span::styled("› ", theme::accent_bold()),
        input_span(query, help::SEARCH_HINT, field),
    ]);
    buf.set_line(inner.x, inner.y, &line, inner.width);
    let x = inner.right().saturating_sub(count_width);
    buf.set_line(x, inner.y, &count, count_width);
    let scroll = query.visual_scroll(field);
    let cursor = u16::try_from(query.visual_cursor().saturating_sub(scroll)).unwrap_or(0);
    Position::new(inner.x + 2 + cursor, inner.y)
}

/// Shows on the bottom border of a dialog how many rows it hides: below the
/// last row, else above the first row.
pub(super) fn mark_hidden(inner: Rect, buf: &mut Buffer, above: usize, below: usize) {
    let more = match (above > 0, below > 0) {
        (_, true) => format!(" ↓ {below} more "),
        (true, false) => format!(" ↑ {above} more "),
        (false, false) => return,
    };
    let more = Line::styled(more, theme::faint());
    let width = u16::try_from(more.width()).unwrap_or(0);
    let x = inner.right().saturating_sub(width);
    buf.set_line(x, inner.bottom(), &more, width);
}

/// The status menu: one row for each choice, the current status marked.
fn status_menu(app: &App, beads: &BeadTarget, index: usize, area: Rect, buf: &mut Buffer) {
    // The picked beads can have different statuses: no choice is current.
    let current = match beads {
        BeadTarget::One(id) => app.tree.as_ref().and_then(|t| t.bead(id)),
        BeadTarget::Picked { .. } => None,
    }
    .map(|b| b.status);
    let lines: Vec<Line<'static>> = STATUS_CHOICES
        .iter()
        .enumerate()
        .map(|(i, &(status, key))| {
            let (glyph, style) = theme::bead_status(status, false);
            let selected = i == index;
            let pointer = if selected { "› " } else { "  " };
            let label_style = if selected {
                theme::accent_bold()
            } else {
                Style::new()
            };
            let mut spans = vec![
                Span::styled(pointer, theme::accent_bold()),
                Span::styled(format!("{key}  "), theme::accent()),
                Span::styled(format!("{glyph} "), style),
                Span::styled(status_label(status), label_style),
            ];
            if current == Some(status) {
                spans.push(Span::styled("  (current)", theme::dim()));
            }
            Line::from(spans)
        })
        .collect();
    let title = format!(" Status of {} ", beads.title());
    dialog(area, buf, &title, theme::ACCENT_BRIGHT, 44, &lines);
}

/// The width of the terminal menu.
const TERMINAL_MENU_WIDTH: u16 = 64;

/// The terminal menu: the project root and the worktrees, each with its
/// branch. A long list shows a window of rows around the selected row.
fn terminal_menu(dirs: &[TerminalDir], index: usize, area: Rect, buf: &mut Buffer) {
    // The border, the padding and the pointer of the dialog.
    let room = usize::from(TERMINAL_MENU_WIDTH.min(area.width.saturating_sub(4))).saturating_sub(6);
    let names: Vec<String> = dirs
        .iter()
        .map(|dir| {
            let name = if dir.root {
                "Project root".to_owned()
            } else {
                dir.name()
            };
            text::truncate(&name, room / 2)
        })
        .collect();
    let name_width = names.iter().map(|n| text::width(n)).max().unwrap_or(0) + 2;
    let rows = usize::from(area.height.saturating_sub(4)).max(1);
    let first = (index + 1).saturating_sub(rows);
    let lines: Vec<Line<'static>> = dirs
        .iter()
        .zip(names)
        .enumerate()
        .skip(first)
        .take(rows)
        .map(|(i, (dir, name))| {
            let selected = i == index;
            let pointer = if selected { "› " } else { "  " };
            let name_style = if selected {
                theme::accent_bold()
            } else {
                Style::new()
            };
            let branch = dir.branch.as_deref().unwrap_or_default();
            let branch = text::truncate(branch, room.saturating_sub(name_width));
            Line::from(vec![
                Span::styled(pointer, theme::accent_bold()),
                Span::styled(text::pad(&name, name_width), name_style),
                Span::styled(branch, theme::dim()),
            ])
        })
        .collect();
    dialog(
        area,
        buf,
        " New terminal ",
        theme::ACCENT_BRIGHT,
        TERMINAL_MENU_WIDTH,
        &lines,
    );
}

/// The width of the base branch menu.
const PR_MENU_WIDTH: u16 = 64;

/// The base branch menu of a pull request: the base branch first, then the
/// other branches, each with its place: local, origin or both. A long list
/// shows a window of rows around the selected row.
fn pr_menu(branch: &str, bases: &[BaseBranch], index: usize, area: Rect, buf: &mut Buffer) {
    // The border, the padding and the pointer of the dialog.
    let room = usize::from(PR_MENU_WIDTH.min(area.width.saturating_sub(4))).saturating_sub(6);
    let names: Vec<String> = bases
        .iter()
        .map(|base| text::truncate(&base.name, room * 2 / 3))
        .collect();
    let name_width = names.iter().map(|n| text::width(n)).max().unwrap_or(0) + 2;
    // The question line and the rows.
    let rows = usize::from(area.height.saturating_sub(5)).max(1);
    let first = (index + 1).saturating_sub(rows);
    let mut lines = vec![Line::styled("Select the base branch.", theme::dim())];
    lines.extend(
        bases
            .iter()
            .zip(names)
            .enumerate()
            .skip(first)
            .take(rows)
            .map(|(i, (base, name))| {
                let selected = i == index;
                let pointer = if selected { "› " } else { "  " };
                let name_style = if selected {
                    theme::accent_bold()
                } else {
                    Style::new()
                };
                let place = base_place(base, i == 0);
                let place = text::truncate(&place, room.saturating_sub(name_width));
                Line::from(vec![
                    Span::styled(pointer, theme::accent_bold()),
                    Span::styled(text::pad(&name, name_width), name_style),
                    Span::styled(place, theme::dim()),
                ])
            }),
    );
    let title = format!(" Pull request of {} ", text::truncate(branch, room));
    dialog(
        area,
        buf,
        &title,
        theme::ACCENT_BRIGHT,
        PR_MENU_WIDTH,
        &lines,
    );
}

/// Where a base branch is, for the base branch menu, for example
/// `base · local, origin`.
fn base_place(base: &BaseBranch, first: bool) -> String {
    let place = match (base.local, base.remote) {
        (true, true) => "local, origin",
        (true, false) => "local",
        (false, true) => "origin",
        (false, false) => "not found",
    };
    if first {
        format!("base · {place}")
    } else {
        place.to_owned()
    }
}

/// The visible part of an input in `field` columns. An empty input shows
/// the `hint`.
pub(super) fn input_span(input: &Input, hint: &str, field: usize) -> Span<'static> {
    if input.value().is_empty() {
        return Span::styled(text::truncate(hint, field), theme::faint());
    }
    let scroll = input.visual_scroll(field);
    let shown: String = input.value().chars().skip(scroll).collect();
    Span::raw(text::truncate(&shown, field))
}

/// A one-line input in a dialog, with the lines `notes` below it. An empty
/// input shows the `hint`. Returns the cursor position.
pub(super) fn input_dialog(
    area: Rect,
    buf: &mut Buffer,
    title: &str,
    input: &Input,
    hint: &str,
    notes: Vec<Line<'static>>,
) -> Position {
    let width = area.width.saturating_sub(8).min(90);
    let field = usize::from(width.saturating_sub(6));
    let mut lines = vec![Line::from(vec![
        Span::styled("› ", theme::accent_bold()),
        input_span(input, hint, field),
    ])];
    lines.extend(notes);
    let inner = dialog(area, buf, title, theme::ACCENT_BRIGHT, width, &lines);
    let scroll = input.visual_scroll(field);
    let cursor = u16::try_from(input.visual_cursor().saturating_sub(scroll)).unwrap_or(0);
    Position::new(inner.x + 2 + cursor, inner.y)
}

//! Dialogs over the main screen: help, prompt and close reason inputs, the
//! status menu, the agent menu, the terminal menu, the base branch menu of
//! a pull request, the bead form, confirmations and errors.

use beadmux_beads::{BeadId, NewBead};
use beadmux_core::BaseBranch;
use beadmux_core::terminal::TerminalDir;
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Padding, Widget};
use tui_input::Input;

use crate::tui::app::{
    App, BeadForm, FormField, Overlay, PROJECT_ID, STATUS_CHOICES, label, status_label,
};
use crate::tui::help;
use crate::tui::text::{self, DocLine};
use crate::tui::theme;

/// Draws the overlay. Returns the cursor position of an input.
pub fn render(app: &App, area: Rect, buf: &mut Buffer) -> Option<Position> {
    match app.overlay.as_ref()? {
        Overlay::Filter(_) => None,
        Overlay::Help { scroll } => {
            help(app, *scroll, area, buf);
            None
        }
        Overlay::Prompt { bead, input, .. } => {
            let title = format!(" Prompt for {} ", label(bead));
            Some(input_dialog(area, buf, &title, input, ""))
        }
        Overlay::CloseReason { bead, input } => {
            let title = format!(" Close {bead} ");
            Some(input_dialog(area, buf, &title, input, "Reason (optional)"))
        }
        Overlay::StatusMenu { bead, index } => {
            status_menu(app, bead, *index, area, buf);
            None
        }
        Overlay::AgentMenu { bead, index, .. } => {
            agent_menu(app, bead, *index, area, buf);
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
        Overlay::BeadForm(form) => bead_form(form, area, buf),
        Overlay::ConfirmStart { bead, worktree, .. } => {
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
            if *worktree == Some(false) {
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
                    format!(
                        "y keeps the branch {}. b also deletes it with git branch -d.",
                        worktree.branch
                    ),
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
fn dialog(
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

fn help(app: &App, scroll: usize, area: Rect, buf: &mut Buffer) {
    let lines = help::lines(app);
    let visible = help::visible_rows(area);
    let scroll = scroll.min(lines.len().saturating_sub(visible));
    let shown: Vec<Line<'static>> = lines.iter().skip(scroll).take(visible).cloned().collect();
    let inner = dialog(
        area,
        buf,
        " Keys ",
        theme::ACCENT_BRIGHT,
        help::width(area),
        &shown,
    );
    let hidden = lines.len().saturating_sub(scroll + visible);
    mark_hidden(inner, buf, scroll, hidden);
}

/// Shows on the bottom border of a dialog how many rows it hides: below the
/// last row, else above the first row.
fn mark_hidden(inner: Rect, buf: &mut Buffer, above: usize, below: usize) {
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
fn status_menu(app: &App, bead: &BeadId, index: usize, area: Rect, buf: &mut Buffer) {
    let current = app
        .tree
        .as_ref()
        .and_then(|t| t.bead(bead))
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
    let title = format!(" Status of {bead} ");
    dialog(area, buf, &title, theme::ACCENT_BRIGHT, 44, &lines);
}

/// The agent menu: one row for each agent definition. The default agent has
/// a mark.
fn agent_menu(app: &App, bead: &BeadId, index: usize, area: Rect, buf: &mut Buffer) {
    let name_width = app
        .agents
        .iter()
        .map(|a| text::width(&a.name))
        .max()
        .unwrap_or(0)
        + 2;
    let lines: Vec<Line<'static>> = app
        .agents
        .iter()
        .enumerate()
        .map(|(i, agent)| {
            let selected = i == index;
            let pointer = if selected { "› " } else { "  " };
            let name_style = if selected {
                theme::accent_bold()
            } else {
                Style::new()
            };
            let mut spans = vec![
                Span::styled(pointer, theme::accent_bold()),
                Span::styled(text::pad(&agent.name, name_width), name_style),
                Span::styled(agent.id.clone(), theme::dim()),
            ];
            if agent.id == app.default_agent {
                spans.push(Span::styled("  (default)", theme::dim()));
            }
            Line::from(spans)
        })
        .collect();
    let title = if *bead == PROJECT_ID {
        " Start an agent in the project root ".to_owned()
    } else {
        format!(" Start an agent on {bead} ")
    };
    dialog(area, buf, &title, theme::ACCENT_BRIGHT, 48, &lines);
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

/// The most rows that the description in the bead form shows.
const DESCRIPTION_ROWS: usize = 8;

/// The bead form: one row for each field, and more rows for a long
/// description. Returns the cursor position when a text field is active.
fn bead_form(form: &BeadForm, area: Rect, buf: &mut Buffer) -> Option<Position> {
    let width = area.width.saturating_sub(8).min(80);
    let label_width = FormField::ALL
        .iter()
        .map(|f| text::width(f.label()))
        .max()
        .unwrap_or(0)
        + 2;
    // The pointer, the label and the inner padding of the dialog.
    let value_x = 2 + label_width;
    let field = usize::from(width.saturating_sub(4)).saturating_sub(value_x + 1);
    let description = form.description.wrap(field);
    // The other fields and the dialog take 8 rows of the screen.
    let visible = DESCRIPTION_ROWS
        .min(usize::from(area.height.saturating_sub(8)))
        .max(1);
    let scroll = description.cursor.0.saturating_sub(visible - 1);
    let mut rows = description.rows.iter().skip(scroll).take(visible);
    let mut lines: Vec<Line<'static>> = FormField::ALL
        .iter()
        .map(|&row| {
            let active = row == form.field;
            let (pointer, label_style) = if active {
                ("› ", theme::accent_bold())
            } else {
                ("  ", theme::dim())
            };
            let mut spans = vec![
                Span::styled(pointer, theme::accent_bold()),
                Span::styled(text::pad(row.label(), label_width), label_style),
            ];
            match row {
                FormField::Title => spans.push(input_span(&form.title, "Required", field)),
                FormField::Description => {
                    let row = rows.next().map_or("", |r| r.trim_end());
                    spans.push(if form.description.is_empty() {
                        Span::styled(text::truncate("Optional", field), theme::faint())
                    } else {
                        Span::raw(row.to_owned())
                    });
                }
                FormField::Type => {
                    let kind = form.kind;
                    spans.extend(radio(form.types.iter().cloned(), |i| i == kind));
                }
                FormField::Priority => {
                    let names = (0..=NewBead::MAX_PRIORITY).map(|p| format!("P{p}"));
                    let priority = usize::from(form.priority);
                    spans.extend(radio(names, |i| i == priority));
                }
                FormField::Parent => spans.push(match form.parent_choice() {
                    Some(choice) => {
                        let value = format!("{}  {}", choice.id, choice.title);
                        Span::raw(text::truncate(value.trim_end(), field))
                    }
                    None => Span::styled("none", theme::dim()),
                }),
            }
            Line::from(spans)
        })
        .collect();
    let indent = " ".repeat(value_x);
    lines.extend(rows.map(|r| Line::raw(format!("{indent}{}", r.trim_end()))));
    let title = match &form.target {
        Some(target) => format!(" Edit {} ", target.id),
        None => " New bead ".to_owned(),
    };
    let inner = dialog(area, buf, &title, theme::ACCENT_BRIGHT, width, &lines);
    let hidden = description.rows.len().saturating_sub(scroll + visible);
    mark_hidden(inner, buf, scroll, hidden);
    let index = FormField::ALL.iter().position(|f| *f == form.field)?;
    let (row, column) = match form.field {
        FormField::Title => {
            let title = &form.title;
            (
                0,
                title
                    .visual_cursor()
                    .saturating_sub(title.visual_scroll(field)),
            )
        }
        FormField::Description => (description.cursor.0 - scroll, description.cursor.1),
        _ => return None,
    };
    let x = u16::try_from(value_x + column).unwrap_or(0);
    let y = u16::try_from(index + row).unwrap_or(0);
    Some(Position::new(inner.x + x, inner.y + y))
}

/// The choices of a form field as radio buttons: `● ` before the selected
/// choice, `○ ` before the others.
fn radio(
    names: impl Iterator<Item = String>,
    selected: impl Fn(usize) -> bool,
) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    for (i, name) in names.enumerate() {
        if i > 0 {
            spans.push(Span::raw("  "));
        }
        if selected(i) {
            spans.push(Span::styled(format!("● {name}"), theme::accent_bold()));
        } else {
            spans.push(Span::styled(format!("○ {name}"), theme::dim()));
        }
    }
    spans
}

/// The visible part of an input in `field` columns. An empty input shows
/// the `hint`.
fn input_span(input: &Input, hint: &str, field: usize) -> Span<'static> {
    if input.value().is_empty() {
        return Span::styled(text::truncate(hint, field), theme::faint());
    }
    let scroll = input.visual_scroll(field);
    let shown: String = input.value().chars().skip(scroll).collect();
    Span::raw(text::truncate(&shown, field))
}

/// A one-line input in a dialog. An empty input shows the `hint`. Returns
/// the cursor position.
fn input_dialog(area: Rect, buf: &mut Buffer, title: &str, input: &Input, hint: &str) -> Position {
    let width = area.width.saturating_sub(8).min(90);
    let field = usize::from(width.saturating_sub(6));
    let lines = vec![Line::from(vec![
        Span::styled("› ", theme::accent_bold()),
        input_span(input, hint, field),
    ])];
    let inner = dialog(area, buf, title, theme::ACCENT_BRIGHT, width, &lines);
    let scroll = input.visual_scroll(field);
    let cursor = u16::try_from(input.visual_cursor().saturating_sub(scroll)).unwrap_or(0);
    Position::new(inner.x + 2 + cursor, inner.y)
}

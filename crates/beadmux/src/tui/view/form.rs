//! The bead form (ARCHITECTURE 9.6). The form fills the screen above the
//! status bar. The title is the header. Below it, the multi-line text fields
//! are in the left column, and the other fields are in the right column. A
//! narrow form puts the other fields below the text fields. The top labels
//! of the workspace follow the labels field.

use beadmux_beads::NewBead;
use beadmux_core::expected;
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Padding, Widget};

use super::overlay::input_span;
use crate::promotion::paths_of;
use crate::tui::app::{App, BeadForm, FormField, status_label};
use crate::tui::{layout, text, theme};

/// The widest form, with its border.
const MAX_WIDTH: u16 = 160;
/// The narrowest inner width that has two columns.
const TWO_COLUMNS: u16 = 90;
/// The narrowest and the widest right column.
const RIGHT_WIDTH: (u16, u16) = (40, 54);
/// The columns between the left and the right column: a space, a line and a
/// space.
const GAP: u16 = 3;
/// The width of the pointer `› ` in front of a label.
const POINTER: usize = 2;
/// The rows that the active multi-line field gets at least, also when its
/// text is shorter, unless this is more than half of the rows.
const ACTIVE_MIN_ROWS: usize = 5;
/// The rows that the multi-line fields of a narrow form keep before the top
/// labels get rows: a heading row and one row for each field, and
/// [`ACTIVE_MIN_ROWS`] for the active field.
const TEXT_MIN_ROWS: usize = 2 * FormField::TEXTS.len() + ACTIVE_MIN_ROWS - 1;
/// The hint of an empty labels field.
const LABELS_HINT: &str = "Optional: ui, api";
/// The hint of an empty feature branch field.
const FEATURE_HINT: &str = "Optional: a branch";

/// The text of a paths field without a value.
const PATHS_HINT: &str = "Optional: folders";

/// Lines for a part of the form, and the cursor position in these lines.
struct Part {
    lines: Vec<Line<'static>>,
    /// The row and the column of the cursor, when the active field of the
    /// form is in this part and has a cursor.
    cursor: Option<(usize, usize)>,
    /// The row after the active field, when the field is in this part.
    active_end: Option<usize>,
}

impl Part {
    /// Removes rows at the top, so that `height` rows show the active field.
    fn scrolled(mut self, height: usize) -> Self {
        let hidden = self.active_end.map_or(0, |end| end.saturating_sub(height));
        self.lines.drain(..hidden.min(self.lines.len()));
        self.cursor = self
            .cursor
            .map(|(row, column)| (row.saturating_sub(hidden), column));
        self
    }

    /// Draws the lines in `rect`. Returns the cursor position when the
    /// cursor is in `rect`.
    fn draw(&self, rect: Rect, buf: &mut Buffer) -> Option<Position> {
        for (y, line) in (rect.y..rect.bottom()).zip(&self.lines) {
            buf.set_line(rect.x, y, line, rect.width);
        }
        let (row, column) = self.cursor?;
        let row = u16::try_from(row).ok().filter(|r| *r < rect.height)?;
        let column = u16::try_from(column).ok().filter(|c| *c < rect.width)?;
        Some(Position::new(rect.x + column, rect.y + row))
    }
}

/// Draws the form. Returns the cursor position when a text field is active.
pub fn render(app: &App, form: &BeadForm, area: Rect, buf: &mut Buffer) -> Option<Position> {
    let rule = layout::compute(area, app.panel, app.tree_percent, app.full_screen).rule;
    let width = area.width.saturating_sub(4).min(MAX_WIDTH);
    let top = area.y + 1;
    let rect = Rect::new(
        area.x + (area.width - width) / 2,
        top,
        width,
        rule.saturating_sub(top),
    );
    Clear.render(rect, buf);
    let title = match &form.target {
        Some(target) => format!(" Edit {} ", target.id),
        None => " New bead ".to_owned(),
    };
    let mut block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(theme::ACCENT_BRIGHT))
        .title(Line::styled(title, Style::new().fg(theme::ACCENT_BRIGHT)))
        .padding(Padding::horizontal(1));
    if let Some(notice) = hidden_notice(form) {
        block = block.title_bottom(super::fit(
            Line::styled(notice, theme::error()),
            rect.width.saturating_sub(2),
        ));
    }
    let inner = block.inner(rect);
    block.render(rect, buf);
    if inner.is_empty() {
        return None;
    }

    let mut cursor = header(form, usize::from(inner.width)).draw(inner, buf);
    // The header row and the rule below it.
    let body = Rect {
        y: inner.y + 2,
        height: inner.height.saturating_sub(2),
        ..inner
    };
    let rule_y = inner.y + 1;
    if inner.width >= TWO_COLUMNS {
        let right_width = (inner.width / 3).clamp(RIGHT_WIDTH.0, RIGHT_WIDTH.1);
        let left = Rect {
            width: inner.width - right_width - GAP,
            ..body
        };
        let right = Rect {
            x: left.right() + GAP,
            width: right_width,
            ..body
        };
        let line_x = left.right() + 1;
        rule_line(buf, inner, rule_y, Some(line_x));
        for y in body.y..body.bottom() {
            buf.set_string(line_x, y, "│", theme::faint());
        }
        let texts = texts(form, usize::from(left.width), usize::from(left.height));
        let height = usize::from(right.height);
        let properties = properties(form, usize::from(right.width), height).scrolled(height);
        let in_texts = texts.draw(left, buf);
        let in_properties = properties.draw(right, buf);
        cursor = cursor.or(in_texts).or(in_properties);
    } else {
        rule_line(buf, inner, rule_y, None);
        let height = usize::from(body.height).saturating_sub(TEXT_MIN_ROWS + 1);
        let properties = properties(form, usize::from(body.width), height);
        let below = u16::try_from(properties.lines.len() + 1).unwrap_or(u16::MAX);
        let top = Rect {
            height: body.height.saturating_sub(below),
            ..body
        };
        let bottom = Rect {
            y: top.bottom() + 1,
            height: body.bottom().saturating_sub(top.bottom() + 1),
            ..body
        };
        rule_line(buf, inner, top.bottom(), None);
        let texts = texts(form, usize::from(top.width), usize::from(top.height));
        // A small form does not have a row for each field.
        let texts = texts.scrolled(usize::from(top.height));
        let in_texts = texts.draw(top, buf);
        let in_properties = properties.draw(bottom, buf);
        cursor = cursor.or(in_texts).or(in_properties);
    }
    cursor
}

/// The notice for the fields with hidden characters. The form shows the text
/// without them, and a save keeps them.
fn hidden_notice(form: &BeadForm) -> Option<String> {
    let fields: Vec<String> = form
        .hidden()
        .into_iter()
        .map(|(field, count)| format!("{} {count}", field.label()))
        .collect();
    (!fields.is_empty()).then(|| {
        format!(
            " Hidden characters, a save keeps them: {} ",
            fields.join(", ")
        )
    })
}

/// A faint horizontal line over the width of `inner` in the row `y`. A
/// `┬` joins the vertical line in the column `join`.
fn rule_line(buf: &mut Buffer, inner: Rect, y: u16, join: Option<u16>) {
    if y >= inner.bottom() {
        return;
    }
    for x in inner.x..inner.right() {
        let symbol = if Some(x) == join { "┬" } else { "─" };
        buf.set_string(x, y, symbol, theme::faint());
    }
}

/// The pointer and the label of a field. The pointer `› ` marks the active
/// field.
fn label(field: FormField, active: bool, width: usize) -> [Span<'static>; 2] {
    let (pointer, style) = if active {
        ("› ", theme::accent_bold())
    } else {
        ("  ", theme::dim())
    };
    [
        Span::styled(pointer, theme::accent_bold()),
        Span::styled(text::pad(field.label(), width), style),
    ]
}

/// The title row over the full width.
fn header(form: &BeadForm, width: usize) -> Part {
    let active = form.field == FormField::Title;
    let label_width = text::width(FormField::Title.label()) + 2;
    let field = width.saturating_sub(POINTER + label_width);
    let mut spans = label(FormField::Title, active, label_width).to_vec();
    spans.push(input_span(&form.title, "Required", field));
    let column = form
        .title
        .visual_cursor()
        .saturating_sub(form.title.visual_scroll(field));
    Part {
        lines: vec![Line::from(spans)],
        cursor: active.then_some((0, POINTER + label_width + column)),
        active_end: active.then_some(1),
    }
}

/// The multi-line fields, each with a heading row, in `width` columns and
/// `height` rows. The active field shows the rows around the cursor. The
/// other fields show their first rows. A heading tells how many rows the
/// field hides.
fn texts(form: &BeadForm, width: usize, height: usize) -> Part {
    let fields = FormField::TEXTS;
    let columns = width.saturating_sub(POINTER).max(1);
    let wrapped: Vec<_> = fields
        .iter()
        .filter_map(|f| form.text(*f))
        .map(|area| area.wrap(columns))
        .collect();
    let wants: Vec<usize> = wrapped.iter().map(|w| w.rows.len()).collect();
    let active = fields.iter().position(|f| *f == form.field);
    let rows = body_rows(
        &wants,
        active.unwrap_or(0),
        height.saturating_sub(fields.len()),
    );
    let mut lines = Vec::new();
    let mut cursor = None;
    let mut active_end = None;
    for (i, (field, wrapped)) in fields.iter().zip(&wrapped).enumerate() {
        let is_active = active == Some(i);
        let shown = rows.get(i).copied().unwrap_or(1);
        let scroll = if is_active {
            wrapped.cursor.0.saturating_sub(shown.saturating_sub(1))
        } else {
            0
        };
        let below = wrapped.rows.len().saturating_sub(scroll + shown);
        let more = match (scroll > 0, below > 0) {
            (_, true) => format!("↓ {below} more"),
            (true, false) => format!("↑ {scroll} more"),
            (false, false) => String::new(),
        };
        let room = width.saturating_sub(POINTER + text::width(&more));
        let mut heading = label(*field, is_active, room).to_vec();
        heading.push(Span::styled(more, theme::faint()));
        lines.push(Line::from(heading));
        if is_active {
            let (row, column) = wrapped.cursor;
            cursor = Some((lines.len() + row - scroll, POINTER + column));
        }
        let empty = form.text(*field).is_none_or(|area| area.is_empty());
        for row in 0..shown {
            let line = match wrapped.rows.get(scroll + row) {
                Some(_) if empty => Line::from(vec![
                    Span::raw("  "),
                    Span::styled(text::truncate("Optional", columns), theme::faint()),
                ]),
                Some(text) => Line::raw(format!("  {}", text.trim_end())),
                None => Line::default(),
            };
            lines.push(line);
        }
        if is_active {
            active_end = Some(lines.len());
        }
    }
    Part {
        lines,
        cursor,
        active_end,
    }
}

/// The rows of each multi-line field, without the heading rows. The other
/// fields get the rows of their text up to a common limit, and the `active`
/// field gets the remaining rows. The limit is as high as possible, so that
/// the active field gets the rows of its text, at least [`ACTIVE_MIN_ROWS`],
/// but not more than half of `total`. Each field gets at least one row, also
/// when `total` is too small.
fn body_rows(wants: &[usize], active: usize, total: usize) -> Vec<usize> {
    let wants: Vec<usize> = wants.iter().map(|w| (*w).max(1)).collect();
    let need = wants
        .get(active)
        .copied()
        .unwrap_or(1)
        .max(ACTIVE_MIN_ROWS)
        .min((total / 2).max(1));
    let others = |limit: usize| -> usize {
        wants
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != active)
            .map(|(_, w)| (*w).min(limit))
            .sum()
    };
    let most = wants.iter().copied().max().unwrap_or(1);
    let limit = (1..=most)
        .rev()
        .find(|limit| others(*limit) + need <= total)
        .unwrap_or(1);
    let rest = total.saturating_sub(others(limit)).max(1);
    wants
        .iter()
        .enumerate()
        .map(|(i, w)| if i == active { rest } else { (*w).min(limit) })
        .collect()
}

/// The fields of the right column in `width` columns. A field that is too
/// wide for one row continues in the next rows. The form for a new bead
/// has no Status row. The top labels follow the labels field, in `height`
/// rows at most: `● ` marks a label that the field contains.
fn properties(form: &BeadForm, width: usize, height: usize) -> Part {
    let label_width = FormField::PROPERTIES
        .iter()
        .map(|f| text::width(f.label()))
        .max()
        .unwrap_or(0)
        + 2;
    let value_x = POINTER + label_width;
    let field = width.saturating_sub(value_x).max(1);
    let kind = form.kind;
    let status = form.status;
    let statuses = form.statuses.iter().map(|s| status_label(*s).to_owned());
    let priority = usize::from(form.priority);
    let priorities = (0..=NewBead::MAX_PRIORITY).map(|p| format!("P{p}"));
    let parent = match form.parent_choice() {
        Some(choice) => {
            let id = text::truncate(choice.id.as_str(), field);
            let room = field.saturating_sub(text::width(&id) + 2);
            vec![
                Span::raw(id),
                Span::raw("  "),
                Span::styled(text::truncate(&choice.title, room), theme::dim()),
            ]
        }
        None => vec![Span::styled("none", theme::dim())],
    };
    let paths = match &form.paths {
        Some(value) if expected::parse(value).is_ok() => Span::raw(paths_of(value)),
        Some(value) => Span::styled(format!("not valid: {}", paths_of(value)), theme::error()),
        None => Span::styled(PATHS_HINT, theme::faint()),
    };
    let paths = Span::styled(text::truncate(&paths.content, field), paths.style);
    let promote = form.promote;
    let promotes = form.promotes.iter().cloned();
    let rows = [
        (
            FormField::Type,
            radio(form.types.iter().cloned(), |i| i == kind, field),
        ),
        (FormField::Status, radio(statuses, |i| i == status, field)),
        (
            FormField::Priority,
            radio(priorities, |i| i == priority, field),
        ),
        (FormField::Parent, vec![parent]),
        (
            FormField::Assignee,
            vec![vec![input_span(&form.assignee, "Optional", field)]],
        ),
        (FormField::Promote, radio(promotes, |i| i == promote, field)),
        (
            FormField::Feature,
            vec![vec![input_span(&form.feature_branch, FEATURE_HINT, field)]],
        ),
        (FormField::Paths, vec![vec![paths]]),
        (
            FormField::Labels,
            vec![vec![input_span(&form.labels, LABELS_HINT, field)]],
        ),
    ];
    let mut lines = Vec::new();
    let mut cursor = None;
    let mut active_end = None;
    for (field_kind, values) in rows {
        if !form.has_field(field_kind) {
            continue;
        }
        let active = field_kind == form.field;
        let input = match field_kind {
            FormField::Assignee => Some(&form.assignee),
            FormField::Feature => Some(&form.feature_branch),
            FormField::Labels => Some(&form.labels),
            _ => None,
        };
        if active && let Some(input) = input {
            let column = input
                .visual_cursor()
                .saturating_sub(input.visual_scroll(field));
            cursor = Some((lines.len(), value_x + column));
        }
        for (i, value) in values.into_iter().enumerate() {
            let mut spans = if i == 0 {
                label(field_kind, active, label_width).to_vec()
            } else {
                vec![Span::raw(" ".repeat(value_x))]
            };
            spans.extend(value);
            lines.push(Line::from(spans));
        }
        if active {
            active_end = Some(lines.len());
        }
    }
    if !form.top_labels.is_empty() {
        let names = form.top_labels.iter().cloned();
        let marked = |i: usize| form.top_labels.get(i).is_some_and(|l| form.has_label(l));
        let room = height.saturating_sub(lines.len());
        for value in radio(names, marked, field).into_iter().take(room) {
            let mut spans = vec![Span::raw(" ".repeat(value_x))];
            spans.extend(value);
            lines.push(Line::from(spans));
        }
    }
    Part {
        lines,
        cursor,
        active_end,
    }
}

/// The choices of a field as radio buttons: `● ` before the selected
/// choice, `○ ` before the others. A choice that does not fit in `width`
/// columns goes to the next row.
pub(super) fn radio(
    names: impl Iterator<Item = String>,
    selected: impl Fn(usize) -> bool,
    width: usize,
) -> Vec<Vec<Span<'static>>> {
    let mut rows: Vec<Vec<Span<'static>>> = vec![Vec::new()];
    let mut used = 0;
    for (i, name) in names.enumerate() {
        let (text, style) = if selected(i) {
            (format!("● {name}"), theme::accent_bold())
        } else {
            (format!("○ {name}"), theme::dim())
        };
        let size = text::width(&text);
        if used > 0 && used + 2 + size > width {
            rows.push(Vec::new());
            used = 0;
        }
        if let Some(row) = rows.last_mut() {
            if used > 0 {
                row.push(Span::raw("  "));
                used += 2;
            }
            row.push(Span::styled(text, style));
            used += size;
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::body_rows;

    #[test]
    fn the_active_field_gets_the_free_rows() {
        // All text fits: each field gets its rows, the active field the rest.
        assert_eq!(body_rows(&[2, 1, 3, 1], 1, 20), [2, 14, 3, 1]);
        // The active field gets at least 5 rows when the others need them.
        assert_eq!(body_rows(&[1, 9, 9, 9], 0, 20), [5, 5, 5, 5]);
        // A long active text gets half of the rows. The others share a limit.
        assert_eq!(body_rows(&[30, 9, 2, 9], 0, 20), [10, 4, 2, 4]);
        // Too few rows: each field keeps one row.
        assert_eq!(body_rows(&[3, 3, 3, 3], 2, 2), [1, 1, 1, 1]);
    }
}

//! Draws the browser of the conversation history.
//!
//! The text of a conversation is untrusted. The core gives it without
//! escape sequences and without control characters other than the line
//! break and the tab. This module splits the text at line breaks and
//! replaces each tab with spaces, so no control character comes to the
//! screen buffer.

use beadmux_core::history::{Author, Conversation, Entry};
use chrono::{DateTime, FixedOffset, Utc};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Padding, Widget};

use super::{Browser, Entries, List, Opened, Row, Share, ShareStep};
use crate::tui::app::App;
use crate::tui::text::{self, DocLine};
use crate::tui::theme;

/// The largest width of the browser.
const WIDTH_MAX: u16 = 124;
/// The rows above the list, the entries and the preview.
const HEAD_ROWS: u16 = 3;
/// The rows below them.
const FOOT_ROWS: u16 = 1;
/// The columns of a tab.
const TAB: &str = "    ";
const TITLE: &str = " Conversation history ";

/// The box of the browser on the screen.
fn frame(screen: Rect) -> Rect {
    let width = screen.width.saturating_sub(4).min(WIDTH_MAX);
    // The rows of the status bar stay visible.
    let height = screen.height.saturating_sub(4);
    Rect::new(
        screen.x + (screen.width - width) / 2,
        screen.y + 1,
        width,
        height,
    )
}

/// The area in the box, without the border and the padding.
fn inner(screen: Rect) -> Rect {
    let frame = frame(screen);
    Rect::new(
        frame.x + 2,
        frame.y + 1,
        frame.width.saturating_sub(4),
        frame.height.saturating_sub(2),
    )
}

/// The columns and the rows of the text of a conversation or of a preview.
pub fn text_size(screen: Rect) -> (usize, usize) {
    let inner = inner(screen);
    let rows = inner.height.saturating_sub(HEAD_ROWS + FOOT_ROWS);
    (usize::from(inner.width).max(1), usize::from(rows).max(1))
}

/// The rows of the list.
pub fn list_rows(screen: Rect) -> usize {
    text_size(screen).1
}

/// The lines of one exchange, and the first line of each entry.
pub struct Doc {
    pub lines: Vec<Line<'static>>,
    /// The position of each entry in the conversation, and its first line.
    starts: Vec<(usize, usize)>,
}

impl Doc {
    /// The first line of the entry at `position`.
    pub fn start_of(&self, position: usize) -> usize {
        self.starts
            .iter()
            .find(|(at, _)| *at == position)
            .map_or(0, |(_, line)| *line)
    }
}

/// A text of a conversation for one line of the screen.
fn plain(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).collect::<String>()
}

fn author_style(author: Author) -> Style {
    match author {
        Author::Operator => theme::accent_bold(),
        Author::Unverified => theme::accent(),
        Author::Agent => Style::new().fg(theme::TEAL),
        Author::Generated => theme::dim(),
    }
}

/// The lines of the exchange with the selected entry of `opened`, wrapped
/// to `width` columns. The times are in UTC here: [`render`] draws the
/// head with the local time, and the number of lines does not change.
pub fn exchange_doc(opened: &Opened, width: usize) -> Doc {
    exchange_doc_at(opened, width, None)
}

fn exchange_doc_at(opened: &Opened, width: usize, offset: Option<FixedOffset>) -> Doc {
    let mut docs: Vec<DocLine> = Vec::new();
    let mut starts = Vec::new();
    let mut wrapped: Vec<Line<'static>> = Vec::new();
    for position in opened.exchange() {
        let entry = &opened.entries[position];
        if !wrapped.is_empty() || !docs.is_empty() {
            docs.push(DocLine::blank());
        }
        // The lines before this entry, so its first line is known.
        wrapped.extend(text::wrap(&docs, width));
        docs.clear();
        starts.push((position, wrapped.len()));
        docs.push(head_line(opened, position, entry, offset));
        let hidden = entry.author == Author::Generated && !opened.generated;
        if hidden {
            continue;
        }
        for line in entry.text.lines() {
            let line = line.replace('\t', TAB);
            if line.trim().is_empty() {
                docs.push(DocLine::blank());
            } else {
                docs.push(
                    DocLine::new(vec![Span::raw(format!("    {}", plain(&line)))]).indented(4),
                );
            }
        }
        if entry.truncated {
            docs.push(DocLine::new(vec![Span::styled(
                "    [the entry is longer: bdm shows its first part]",
                theme::dim(),
            )]));
        }
    }
    wrapped.extend(text::wrap(&docs, width));
    Doc {
        lines: wrapped,
        starts,
    }
}

/// `▸ ● [7] operator · 2026-10-02 09:02`
fn head_line(
    opened: &Opened,
    position: usize,
    entry: &Entry,
    offset: Option<FixedOffset>,
) -> DocLine {
    let selected = position == opened.cursor;
    let pointer = if selected { "▸ " } else { "  " };
    let mark = if opened.marked.contains(&position) {
        "● "
    } else {
        "  "
    };
    let mut spans = vec![
        Span::styled(pointer, theme::accent_bold()),
        Span::styled(mark, Style::new().fg(theme::GREEN)),
        Span::styled(
            format!("[{}] {}", entry.index, entry.author.label()),
            author_style(entry.author).add_modifier(if selected {
                Modifier::BOLD
            } else {
                Modifier::empty()
            }),
        ),
    ];
    if let Some(time) = entry.time {
        spans.push(Span::styled(
            format!(" · {}", time_text(Some(time), offset)),
            theme::dim(),
        ));
    }
    if entry.author == Author::Generated && !opened.generated {
        let lines = entry.text.lines().count();
        let noun = if lines == 1 { "line" } else { "lines" };
        spans.push(Span::styled(
            format!(" ({lines} {noun}, g shows the text)"),
            theme::faint(),
        ));
    }
    DocLine::new(spans)
}

fn time_text(time: Option<DateTime<Utc>>, offset: Option<FixedOffset>) -> String {
    let format = "%Y-%m-%d %H:%M";
    match (time, offset) {
        (None, _) => "not known".to_owned(),
        (Some(time), Some(offset)) => time.with_timezone(&offset).format(format).to_string(),
        (Some(time), None) => time.format(format).to_string(),
    }
}

/// The lines of the preview of a share: the exact text for the recipient,
/// or the reason why `bdm` cannot send the excerpt.
pub fn preview_lines(share: &Share, width: usize) -> Vec<Line<'static>> {
    let docs: Vec<DocLine> = match share.message() {
        Ok(message) => message
            .lines()
            .map(|line| {
                let line = plain(&line.replace('\t', TAB));
                // The next rows of a wrapped line start below its text:
                // after one quote mark for a label, and after two for
                // the text of an entry.
                let marks = line.len() - line.trim_start_matches("> ").len();
                let indent = marks.min(4);
                DocLine::new(vec![Span::raw(line)]).indented(indent)
            })
            .collect(),
        Err(err) => vec![DocLine::new(vec![Span::styled(
            format!("bdm cannot send this excerpt: {err}."),
            theme::error(),
        )])],
    };
    text::wrap(&docs, width)
}

/// Draws the browser. Returns the cursor position of an input.
pub fn render(app: &App, browser: &Browser, screen: Rect, buf: &mut Buffer) -> Option<Position> {
    let rect = frame(screen);
    Clear.render(rect, buf);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(theme::ACCENT_BRIGHT))
        .title(Line::styled(TITLE, Style::new().fg(theme::ACCENT_BRIGHT)))
        .padding(Padding::horizontal(1));
    let area = block.inner(rect);
    block.render(rect, buf);
    if area.width == 0 || area.height == 0 {
        return None;
    }
    let mut page = Page {
        area,
        buf,
        offset: app.local_offset,
    };
    if let Some(config_file) = &browser.off {
        page.off(&config_file.display().to_string());
        return None;
    }
    match (&browser.share, &browser.opened) {
        (Some(share), Some(opened)) => page.share(share, &opened.conversation),
        (_, Some(opened)) => {
            page.conversation(opened);
            None
        }
        (_, None) => page.list(&browser.list),
    }
}

/// The area of the browser and the buffer.
struct Page<'a> {
    area: Rect,
    buf: &'a mut Buffer,
    offset: FixedOffset,
}

impl Page<'_> {
    fn width(&self) -> usize {
        usize::from(self.area.width)
    }

    /// Draws `line` in the row `row` of the area.
    fn line(&mut self, row: u16, line: &Line<'_>) {
        if row < self.area.height {
            self.buf
                .set_line(self.area.x, self.area.y + row, line, self.area.width);
        }
    }

    fn text(&mut self, row: u16, text: &str, style: Style) {
        let line = Line::styled(text::truncate(text, self.width()), style);
        self.line(row, &line);
    }

    /// The row below the text.
    fn foot(&self) -> u16 {
        self.area.height.saturating_sub(FOOT_ROWS)
    }

    /// Draws the wrapped `lines` from the line `scroll` below the head.
    /// The foot shows the number of the lines above and below.
    fn body(&mut self, lines: &[Line<'static>], scroll: usize) {
        let rows = usize::from(self.foot().saturating_sub(HEAD_ROWS));
        let scroll = scroll.min(lines.len().saturating_sub(rows));
        for (row, line) in (HEAD_ROWS..self.foot()).zip(lines.iter().skip(scroll)) {
            self.line(row, line);
        }
        let below = lines.len().saturating_sub(scroll + rows);
        let more = match (scroll > 0, below > 0) {
            (true, true) => format!("↑ {scroll} more lines · ↓ {below} more lines"),
            (true, false) => format!("↑ {scroll} more lines"),
            (false, true) => format!("↓ {below} more lines"),
            (false, false) => String::new(),
        };
        self.text(self.foot(), &more, theme::faint());
    }

    fn off(&mut self, config_file: &str) {
        let docs = [
            DocLine::new(vec![Span::raw("The conversation history is off.")]),
            DocLine::blank(),
            DocLine::new(vec![Span::raw(
                "bdm reads no conversation of an agent. To turn the history on, set this in \
                 the global configuration file:",
            )]),
            DocLine::blank(),
            DocLine::new(vec![Span::styled("    [history]", theme::code())]),
            DocLine::new(vec![Span::styled("    enabled = true", theme::code())]),
            DocLine::blank(),
            DocLine::new(vec![
                Span::styled("File: ", theme::dim()),
                Span::raw(plain(config_file)),
            ]),
            DocLine::blank(),
            DocLine::new(vec![Span::styled(
                "Then start bdm again. The history is local: bdm reads the files of Claude Code \
                 and Codex for this project only, and it keeps no index.",
                theme::dim(),
            )]),
        ];
        for (row, line) in (0..self.area.height).zip(text::wrap(&docs, self.width())) {
            self.line(row, &line);
        }
    }

    fn list(&mut self, list: &List) -> Option<Position> {
        // The search input.
        let field = self.width().saturating_sub(2);
        let scroll = list.query.visual_scroll(field);
        let value: String = list.query.value().chars().skip(scroll).collect();
        let input = if list.query.value().is_empty() {
            Span::styled(
                text::truncate("/ searches the prompts and the replies", field),
                theme::faint(),
            )
        } else {
            Span::raw(text::truncate(&value, field))
        };
        let pointer = if list.typing {
            theme::accent_bold()
        } else {
            theme::dim()
        };
        self.line(0, &Line::from(vec![Span::styled("› ", pointer), input]));
        // The filters.
        let chip = |name: &str, value: String, on: bool| {
            let style = if on { theme::accent() } else { theme::dim() };
            vec![
                Span::styled(format!("{name}: "), theme::dim()),
                Span::styled(value, style),
            ]
        };
        let provider = list
            .provider
            .map_or_else(|| "all".to_owned(), |provider| provider.name().to_owned());
        let bead = list.bead.clone().unwrap_or_else(|| "all".to_owned());
        let mut filters = chip("provider", provider, list.provider.is_some());
        filters.push(Span::styled("  ·  ", theme::faint()));
        filters.extend(chip("bead", plain(&bead), list.bead.is_some()));
        filters.push(Span::styled("  ·  ", theme::faint()));
        let all = list.period == super::Period::All;
        filters.extend(chip("period", list.period.label().to_owned(), !all));
        self.line(1, &Line::from(filters));
        // The rows.
        let last = if list.searched {
            "MATCH"
        } else {
            "FIRST PROMPT"
        };
        let widths = Columns::of(&list.rows, self.width());
        let head = widths.row("  ", "CHANGED", "PROVIDER", "BEAD", "SESSION", last);
        self.text(2, &head, theme::dim());
        let notes: Vec<&String> = list.notes.iter().take(2).collect();
        let notes_rows = u16::try_from(notes.len()).unwrap_or(0);
        let bottom = self.foot().saturating_sub(notes_rows);
        let visible = usize::from(bottom.saturating_sub(HEAD_ROWS));
        let top = (list.selected + 1).saturating_sub(visible);
        for (row, (i, item)) in (HEAD_ROWS..bottom).zip(list.rows.iter().enumerate().skip(top)) {
            let selected = i == list.selected;
            let text = widths.row(
                if selected { "▸ " } else { "  " },
                &time_text(item.conversation.time(), Some(self.offset)),
                item.conversation.provider.id(),
                &label(
                    item.conversation
                        .link
                        .bead
                        .as_ref()
                        .map(|bead| bead.label()),
                ),
                &label(item.conversation.link.session.as_ref().map(|s| s.label())),
                &row_text(item),
            );
            let style = if selected {
                Style::new()
                    .bg(theme::SELECTION_BG)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::new()
            };
            let text = text::pad(&text::truncate(&text, self.width()), self.width());
            self.line(row, &Line::styled(text, style));
        }
        for (row, note) in (bottom..self.foot()).zip(&notes) {
            self.text(
                row,
                &format!("note: {}", plain(note)),
                Style::new().fg(theme::AMBER),
            );
        }
        let noun = match (list.searched, list.rows.len()) {
            (true, 1) => "match",
            (true, _) => "matches",
            (false, 1) => "conversation",
            (false, _) => "conversations",
        };
        let status = match (&list.message, list.loading, list.rows.len()) {
            (Some(message), _, _) => plain(message),
            (None, true, 0) => "Reading the conversations of this project…".to_owned(),
            (None, true, count) => format!("{count} {noun} · reading more…"),
            (None, false, 0) if list.searched => {
                "No match in the conversations of this project.".to_owned()
            }
            (None, false, 0) => "No conversation of this project.".to_owned(),
            (None, false, count) if list.more => {
                format!("{count} {noun} · the list stops here: use the search or a filter")
            }
            (None, false, count) => format!("{count} {noun}"),
        };
        let more_notes = list.notes.len().saturating_sub(notes.len());
        let status = if more_notes > 0 {
            format!("{status} · {more_notes} more notes: bdm history list shows them")
        } else {
            status
        };
        let style = if list.message.is_some() {
            Style::new().fg(theme::AMBER)
        } else {
            theme::dim()
        };
        self.text(self.foot(), &status, style);
        list.typing.then(|| {
            let cursor = list.query.visual_cursor().saturating_sub(scroll);
            let column = u16::try_from(cursor)
                .unwrap_or(0)
                .min(self.area.width.saturating_sub(3));
            Position::new(self.area.x + 2 + column, self.area.y)
        })
    }

    /// The two head lines of a conversation.
    fn conversation_head(&mut self, conversation: &Conversation, second: &str) {
        let mut head = format!(
            "{} · {} · started {}",
            plain(&conversation.short_key()),
            conversation.provider.name(),
            time_text(conversation.started_at, Some(self.offset)),
        );
        if let Some(bead) = &conversation.link.bead {
            head.push_str(&format!(" · bead {}", plain(&bead.label())));
        }
        if let Some(session) = &conversation.link.session {
            head.push_str(&format!(" · session {}", plain(&session.label())));
        }
        self.text(0, &head, theme::accent());
        self.text(1, second, theme::dim());
    }

    fn conversation(&mut self, opened: &Opened) {
        match &opened.state {
            Entries::Loading => {
                self.conversation_head(&opened.conversation, "");
                self.text(HEAD_ROWS, "Reading the conversation…", theme::dim());
                return;
            }
            Entries::Failed(error) => {
                self.conversation_head(&opened.conversation, "");
                let text = format!("bdm cannot read the conversation: {}", plain(error));
                self.text(HEAD_ROWS, &text, theme::error());
                return;
            }
            Entries::Ready => {}
        }
        let (number, total) = opened.exchange_number();
        let mut second = format!(
            "Exchange {number} of {total} · {} entries",
            opened.entries.len()
        );
        if !opened.marked.is_empty() {
            second.push_str(&format!(" · {} marked for a share", opened.marked.len()));
        }
        let skipped = opened.skipped;
        if !skipped.is_empty() {
            let lines = skipped.malformed + skipped.too_long + usize::from(skipped.partial);
            second.push_str(&format!(" · {lines} lines that bdm cannot read"));
        }
        self.conversation_head(&opened.conversation, &second);
        if opened.entries.is_empty() {
            let text = "The conversation has no prompt and no visible reply.";
            self.text(HEAD_ROWS, text, theme::dim());
            return;
        }
        let doc = exchange_doc_at(opened, self.width(), Some(self.offset));
        self.body(&doc.lines, opened.scroll);
    }

    fn share(&mut self, share: &Share, conversation: &Conversation) -> Option<Position> {
        let numbers: Vec<String> = share.entries.iter().map(ToString::to_string).collect();
        let noun = if numbers.len() == 1 {
            "entry"
        } else {
            "entries"
        };
        let what = format!(
            "Share the {noun} {} of {}",
            numbers.join(", "),
            plain(&conversation.short_key())
        );
        let recipient = share.recipient.as_ref().map(|recipient| {
            let bead = match recipient.bead_id() {
                "" => "project session".to_owned(),
                bead => format!("bead {}", plain(bead)),
            };
            format!("agent session {} ({bead})", plain(recipient.name()))
        });
        match share.step {
            ShareStep::Pick => {
                self.text(
                    0,
                    &format!("{what} with one idle agent session."),
                    theme::accent(),
                );
                let second =
                    "The session gets the text as quoted context. The next step shows the text.";
                self.text(1, second, theme::dim());
                if share.candidates.is_empty() {
                    let text = "No agent session is idle. bdm sends an excerpt only to an idle \
                                agent session.";
                    self.text(HEAD_ROWS, text, Style::new().fg(theme::AMBER));
                    return None;
                }
                let name_width = share
                    .candidates
                    .iter()
                    .map(|view| text::width(&view.session.name))
                    .max()
                    .unwrap_or(0);
                let visible = usize::from(self.foot().saturating_sub(HEAD_ROWS));
                let top = (share.index + 1).saturating_sub(visible);
                let rows = share.candidates.iter().enumerate().skip(top);
                for (row, (i, view)) in (HEAD_ROWS..self.foot()).zip(rows) {
                    let selected = i == share.index;
                    let bead = match view.session.bead_id.as_str() {
                        "" => "project session".to_owned(),
                        bead => plain(bead),
                    };
                    let text = format!(
                        "{}{}  {bead}",
                        if selected { "▸ " } else { "  " },
                        text::pad(&plain(&view.session.name), name_width),
                    );
                    let style = if selected {
                        Style::new()
                            .bg(theme::SELECTION_BG)
                            .add_modifier(Modifier::BOLD)
                    } else {
                        Style::new()
                    };
                    let text = text::pad(&text::truncate(&text, self.width()), self.width());
                    self.line(row, &Line::styled(text, style));
                }
                None
            }
            ShareStep::Preview | ShareStep::Confirm => {
                let recipient = recipient.unwrap_or_default();
                self.text(0, &format!("{what} with the {recipient}."), theme::accent());
                let second = match share.message() {
                    Ok(message) => format!(
                        "The session gets exactly this text: {} bytes, {} lines.",
                        message.len(),
                        message.lines().count()
                    ),
                    Err(_) => "Trim the text with e, or go back with esc.".to_owned(),
                };
                self.text(1, &second, theme::dim());
                let lines = preview_lines(share, self.width());
                self.body(&lines, share.scroll);
                if share.step == ShareStep::Confirm {
                    let question = format!("Send this excerpt to the {recipient}?  y / n");
                    let text = text::pad(&text::truncate(&question, self.width()), self.width());
                    self.line(self.foot(), &Line::styled(text, theme::accent_bold()));
                }
                None
            }
            ShareStep::Edit => {
                self.text(0, &format!("{what}: trim the text."), theme::accent());
                let second =
                    "A line with > is the text of an entry. bdm adds one more > to each line.";
                self.text(1, second, theme::dim());
                let wrapped = share.body.wrap(self.width().saturating_sub(1).max(1));
                let rows = usize::from(self.foot().saturating_sub(HEAD_ROWS));
                let (cursor_row, cursor_column) = wrapped.cursor;
                let top = (cursor_row + 1).saturating_sub(rows);
                for (row, text) in (HEAD_ROWS..self.foot()).zip(wrapped.rows.iter().skip(top)) {
                    self.line(row, &Line::raw(plain(&text.replace('\t', " "))));
                }
                let row = u16::try_from(cursor_row - top).unwrap_or(0);
                let column = u16::try_from(cursor_column).unwrap_or(0);
                Some(Position::new(
                    self.area.x + column.min(self.area.width.saturating_sub(1)),
                    self.area.y + HEAD_ROWS + row,
                ))
            }
        }
    }
}

/// `-` for a value that `bdm` does not know.
fn label(value: Option<String>) -> String {
    value.map_or_else(|| "-".to_owned(), |value| plain(&value))
}

/// The last column of a row: the match, else the first prompt.
fn row_text(row: &Row) -> String {
    match &row.hit {
        Some(hit) => format!(
            "[{}] {}: {}",
            hit.entry,
            hit.author.label(),
            plain(&hit.snippet)
        ),
        None => row
            .conversation
            .title
            .as_deref()
            .map_or_else(|| "-".to_owned(), plain),
    }
}

/// The widths of the columns of the list.
struct Columns {
    bead: usize,
    session: usize,
}

impl Columns {
    const TIME: usize = 16;
    const PROVIDER: usize = 8;
    const BEAD_MAX: usize = 14;
    const SESSION_MAX: usize = 22;

    /// The widths for `rows`. A narrow screen gives the session column no
    /// room.
    fn of(rows: &[Row], width: usize) -> Columns {
        let widest = |value: fn(&Row) -> Option<String>, head: &str, max: usize| {
            rows.iter()
                .filter_map(value)
                .map(|label| text::width(&label))
                .chain([text::width(head)])
                .max()
                .unwrap_or(0)
                .min(max)
        };
        let bead = widest(
            |row| row.conversation.link.bead.as_ref().map(|bead| bead.label()),
            "BEAD",
            Self::BEAD_MAX,
        );
        let session = widest(
            |row| row.conversation.link.session.as_ref().map(|s| s.label()),
            "SESSION",
            Self::SESSION_MAX,
        );
        Columns {
            bead,
            session: if width < 90 { 0 } else { session },
        }
    }

    fn row(
        &self,
        pointer: &str,
        time: &str,
        provider: &str,
        bead: &str,
        session: &str,
        last: &str,
    ) -> String {
        let cell = |text: &str, width: usize| text::pad(&text::truncate(text, width), width);
        let mut out = format!(
            "{pointer}{}  {}  {}  ",
            cell(time, Self::TIME),
            cell(provider, Self::PROVIDER),
            cell(bead, self.bead)
        );
        if self.session > 0 {
            out.push_str(&cell(session, self.session));
            out.push_str("  ");
        }
        out.push_str(last);
        out
    }
}

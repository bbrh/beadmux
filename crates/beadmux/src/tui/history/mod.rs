//! The browser of the conversation history (`B`, ARCHITECTURE 8.23): the
//! past prompts and the visible replies of the agents in this project.
//!
//! The browser is an overlay. It reads nothing until the operator opens
//! it. Then it loads in steps: first the list of the conversations, then
//! the entries of the conversation that the operator opens. With the
//! setting `history.enabled = false`, the browser shows how to turn the
//! history on, and it sends no request.
//!
//! This module holds the state and the keys. [`view`] draws the browser,
//! and [`jobs`] reads the provider files for the executor. The share is a
//! second step: the operator marks entries, selects an idle agent session,
//! reads the exact text, can trim it, and confirms. A view of a
//! conversation sends nothing to an agent.

pub mod jobs;
pub mod view;

#[cfg(test)]
mod tests;

use std::collections::BTreeSet;
use std::path::PathBuf;

use beadmux_core::AgentStatus;
use beadmux_core::history::excerpt::{Excerpt, ExcerptError};
use beadmux_core::history::share::Recipient;
use beadmux_core::history::{
    Author, Conversation, Entry, Filter, Loaded, Provider, Query, SkippedLines, exchange_at,
    exchanges,
};
use beadmux_core::runtime::SessionView;
use chrono::{DateTime, Duration, Utc};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use tui_input::{Input, InputRequest};

use crate::tui::textarea::{self, TextArea};

/// The largest number of rows in the list.
pub const LIST_LIMIT: usize = 200;

/// The setting `history.enabled` at the start of the TUI, and the file
/// that turns the history on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Setting {
    pub enabled: bool,
    /// The global configuration file.
    pub config_file: PathBuf,
}

/// A request of the browser for the executor.
#[derive(Debug, Clone, PartialEq)]
pub enum Request {
    /// Read the list of the conversations, or the matches of `query`.
    List {
        seq: u64,
        filter: Filter,
        query: Option<Query>,
    },
    /// Read the entries of one conversation.
    Load {
        seq: u64,
        conversation: Box<Conversation>,
    },
    /// Stop the read of a list: the browser closed.
    Stop,
    /// Send the text of an excerpt to the agent session of the preview.
    Share {
        recipient: Recipient,
        message: String,
    },
}

/// An answer of the executor.
#[derive(Debug, Clone)]
pub enum Event {
    /// More rows of the list `seq`.
    Rows { seq: u64, rows: Vec<Row> },
    /// The end of the list `seq`. `Err`: `bdm` could not read the history.
    Listed {
        seq: u64,
        result: Result<ListEnd, String>,
    },
    /// The entries of the conversation of the request `seq`.
    Loaded {
        seq: u64,
        result: Result<Loaded, String>,
    },
    /// The result of a share to the agent session `name`.
    Shared {
        name: String,
        result: Result<(), String>,
    },
}

/// The end of a list.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListEnd {
    /// The directories and the files that gave no result.
    pub notes: Vec<String>,
    /// The list stopped at [`LIST_LIMIT`]: more rows exist.
    pub more: bool,
}

/// One row of the list: a conversation, or a match of the search in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub conversation: Conversation,
    pub hit: Option<Hit>,
}

/// The entry of a match.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    /// The number of the entry.
    pub entry: usize,
    pub author: Author,
    /// One line of the entry around the first word of the search.
    pub snippet: String,
}

/// The period filter of the list.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Period {
    #[default]
    All,
    Day,
    Week,
    Month,
}

impl Period {
    fn next(self) -> Period {
        match self {
            Period::All => Period::Day,
            Period::Day => Period::Week,
            Period::Week => Period::Month,
            Period::Month => Period::All,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Period::All => "all",
            Period::Day => "1 day",
            Period::Week => "7 days",
            Period::Month => "30 days",
        }
    }

    fn since(self, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        let days = match self {
            Period::All => return None,
            Period::Day => 1,
            Period::Week => 7,
            Period::Month => 30,
        };
        Some(now - Duration::days(days))
    }
}

/// The list of the conversations, with the search and the filters.
#[derive(Debug, Clone, Default)]
pub struct List {
    /// The words of the search. Empty: the list of the conversations.
    pub query: Input,
    /// The keys go to the search input.
    pub typing: bool,
    pub provider: Option<Provider>,
    /// The bead filter, when it is on.
    pub bead: Option<String>,
    /// The bead of the selected tree row at the open of the browser.
    pub row_bead: Option<String>,
    pub period: Period,
    pub rows: Vec<Row>,
    pub selected: usize,
    /// The executor reads the list.
    pub loading: bool,
    /// The rows are matches of a search.
    pub searched: bool,
    pub notes: Vec<String>,
    pub more: bool,
    /// Why the list is empty, or what a key could not do.
    pub message: Option<String>,
}

/// The entries of an open conversation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entries {
    Loading,
    Failed(String),
    Ready,
}

/// The open conversation.
#[derive(Debug, Clone)]
pub struct Opened {
    pub conversation: Conversation,
    pub state: Entries,
    pub entries: Vec<Entry>,
    pub skipped: SkippedLines,
    /// The number of the entry of the match, until the entries come.
    want: Option<usize>,
    /// The position of the selected entry in `entries`.
    pub cursor: usize,
    /// The first visible line of the exchange.
    pub scroll: usize,
    /// The positions of the entries that the operator marked for a share.
    pub marked: BTreeSet<usize>,
    /// Show the generated text of the user turn.
    pub generated: bool,
}

impl Opened {
    /// The positions of the entries of the shown exchange.
    pub fn exchange(&self) -> std::ops::Range<usize> {
        if self.entries.is_empty() {
            return 0..0;
        }
        exchange_at(&self.entries, self.cursor)
    }

    /// The number of the shown exchange and of all exchanges.
    pub fn exchange_number(&self) -> (usize, usize) {
        let all = exchanges(&self.entries);
        let shown = self.exchange();
        let number = all.iter().position(|range| *range == shown).unwrap_or(0);
        (number + 1, all.len())
    }
}

/// A step of the share window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShareStep {
    /// Select the recipient.
    Pick,
    /// Read the text that the recipient gets.
    Preview,
    /// Trim the text.
    Edit,
    /// The last question before the send.
    Confirm,
}

/// The share window: the second step after the view of a conversation.
#[derive(Debug, Clone)]
pub struct Share {
    pub step: ShareStep,
    /// The idle agent sessions at the open of the window.
    pub candidates: Vec<SessionView>,
    pub index: usize,
    /// The numbers of the entries in the excerpt.
    pub entries: Vec<usize>,
    excerpt: Excerpt,
    /// The text of the excerpt. The operator can trim it.
    pub body: TextArea,
    pub recipient: Option<Recipient>,
    /// The first visible line of the preview.
    pub scroll: usize,
}

impl Share {
    /// The exact text that the recipient gets.
    pub fn message(&self) -> Result<String, ExcerptError> {
        self.excerpt.clone().with_body(self.body.value()).message()
    }
}

/// What a key or an event of the browser asks from the application.
#[derive(Debug, Default, PartialEq)]
pub struct Outcome {
    pub requests: Vec<Request>,
    /// Close the browser.
    pub close: bool,
}

/// The values of the application that a key of the browser needs.
#[derive(Debug, Clone, Copy)]
pub struct Ctx<'a> {
    pub now: DateTime<Utc>,
    pub screen: Rect,
    /// The agent sessions, for the recipients of a share.
    pub sessions: &'a [SessionView],
}

/// The browser of the conversation history.
#[derive(Debug, Clone, Default)]
pub struct Browser {
    /// With the history off: the file that turns it on.
    pub off: Option<PathBuf>,
    pub list: List,
    pub opened: Option<Opened>,
    pub share: Option<Share>,
    list_seq: u64,
    load_seq: u64,
}

impl Browser {
    /// Opens the browser. `row_bead` is the bead of the selected tree row.
    /// With the history on, the first request reads the list.
    pub fn open(
        setting: &Setting,
        row_bead: Option<String>,
        now: DateTime<Utc>,
    ) -> (Self, Outcome) {
        let mut browser = Browser::default();
        if !setting.enabled {
            browser.off = Some(setting.config_file.clone());
            return (browser, Outcome::default());
        }
        browser.list.row_bead = row_bead;
        let mut outcome = Outcome::default();
        browser.reload(now, &mut outcome);
        (browser, outcome)
    }

    /// The hints of the status bar.
    pub fn hints(&self) -> &'static [(&'static str, &'static str)] {
        if self.off.is_some() {
            return &[("esc", "close")];
        }
        match (&self.share, &self.opened) {
            (Some(share), _) => match share.step {
                ShareStep::Pick => &[("↑↓", "session"), ("⏎", "preview"), ("esc", "back")],
                ShareStep::Preview => &[
                    ("⏎", "send"),
                    ("e", "trim the text"),
                    ("↑↓", "scroll"),
                    ("esc", "back"),
                ],
                ShareStep::Edit => &[("⏎", "new line"), ("esc", "end the edit")],
                ShareStep::Confirm => &[("y", "send"), ("n", "do not send")],
            },
            (None, Some(_)) => &[
                ("↑↓", "entry"),
                ("[ ]", "exchange"),
                ("space", "mark"),
                ("s", "share"),
                ("g", "generated text"),
                ("esc", "list"),
            ],
            (None, None) if self.list.typing => &[("⏎", "search"), ("esc", "end the input")],
            (None, None) => &[
                ("⏎", "open"),
                ("/", "search"),
                ("p", "provider"),
                ("b", "bead"),
                ("d", "period"),
                ("r", "read again"),
                ("esc", "close"),
            ],
        }
    }

    /// Asks for the list again, with the search and the filters of now.
    fn reload(&mut self, now: DateTime<Utc>, outcome: &mut Outcome) {
        self.list_seq += 1;
        let list = &mut self.list;
        let query = Query::new(list.query.value());
        list.rows.clear();
        list.selected = 0;
        list.loading = true;
        list.searched = query.is_some();
        list.notes.clear();
        list.more = false;
        list.message = None;
        outcome.requests.push(Request::List {
            seq: self.list_seq,
            filter: Filter {
                provider: list.provider,
                bead: list.bead.clone(),
                session: None,
                since: list.period.since(now),
                until: None,
            },
            query,
        });
    }

    /// A pasted text: it goes to the search input or to the text of the
    /// excerpt. Returns false when no input takes it.
    pub fn paste(&mut self, pasted: &str) -> bool {
        if let Some(share) = &mut self.share {
            if share.step != ShareStep::Edit {
                return false;
            }
            let clean: String = pasted
                .chars()
                .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
                .collect();
            share.body.insert_str(&clean);
            return true;
        }
        if self.opened.is_none() && self.list.typing {
            for c in pasted.chars() {
                let c = if c.is_control() { ' ' } else { c };
                self.list.query.handle(InputRequest::InsertChar(c));
            }
            return true;
        }
        false
    }

    /// Applies an answer of the executor. An answer to an old request has
    /// no effect.
    pub fn on_event(&mut self, event: Event) {
        match event {
            Event::Rows { seq, rows } if seq == self.list_seq => {
                let room = LIST_LIMIT.saturating_sub(self.list.rows.len());
                self.list.rows.extend(rows.into_iter().take(room));
            }
            Event::Listed { seq, result } if seq == self.list_seq => {
                self.list.loading = false;
                match result {
                    Ok(end) => {
                        self.list.notes = end.notes;
                        self.list.more = end.more;
                    }
                    Err(error) => self.list.message = Some(error),
                }
            }
            Event::Loaded { seq, result } if seq == self.load_seq => {
                let Some(opened) = &mut self.opened else {
                    return;
                };
                match result {
                    Ok(loaded) => {
                        opened.entries = loaded.entries;
                        opened.skipped = loaded.skipped;
                        opened.state = Entries::Ready;
                        let last = opened.entries.len().saturating_sub(1);
                        let wanted = opened.want.take().map_or(0, |n| n.saturating_sub(1));
                        opened.cursor = wanted.min(last);
                        opened.scroll = 0;
                    }
                    Err(error) => opened.state = Entries::Failed(error),
                }
            }
            Event::Rows { .. }
            | Event::Listed { .. }
            | Event::Loaded { .. }
            | Event::Shared { .. } => {}
        }
    }

    /// Applies a key.
    pub fn on_key(&mut self, key: KeyEvent, ctx: &Ctx<'_>) -> Outcome {
        let mut outcome = Outcome::default();
        if self.off.is_some() {
            outcome.close = matches!(
                key.code,
                KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q' | 'B')
            );
        } else if self.share.is_some() {
            self.on_share_key(key, ctx, &mut outcome);
        } else if self.opened.is_some() {
            self.on_conversation_key(key, ctx);
        } else if self.list.typing {
            self.on_search_key(key, ctx, &mut outcome);
        } else {
            self.on_list_key(key, ctx, &mut outcome);
        }
        if outcome.close && self.list.loading {
            outcome.requests.push(Request::Stop);
        }
        outcome
    }

    fn on_search_key(&mut self, key: KeyEvent, ctx: &Ctx<'_>, outcome: &mut Outcome) {
        match key.code {
            KeyCode::Esc => self.list.typing = false,
            KeyCode::Enter => {
                self.list.typing = false;
                self.reload(ctx.now, outcome);
            }
            _ => {
                textarea::edit(&mut self.list.query, key);
            }
        }
    }

    fn on_list_key(&mut self, key: KeyEvent, ctx: &Ctx<'_>, outcome: &mut Outcome) {
        let page = view::list_rows(ctx.screen).max(1);
        let last = self.list.rows.len().saturating_sub(1);
        let list = &mut self.list;
        match key.code {
            KeyCode::Esc | KeyCode::Char('q' | 'B') => outcome.close = true,
            KeyCode::Char('/') => {
                list.typing = true;
                list.message = None;
            }
            KeyCode::Char('j') | KeyCode::Down => list.selected = (list.selected + 1).min(last),
            KeyCode::Char('k') | KeyCode::Up => list.selected = list.selected.saturating_sub(1),
            KeyCode::PageDown => list.selected = (list.selected + page).min(last),
            KeyCode::PageUp => list.selected = list.selected.saturating_sub(page),
            KeyCode::Char('g') | KeyCode::Home => list.selected = 0,
            KeyCode::Char('G') | KeyCode::End => list.selected = last,
            KeyCode::Char('p') => {
                list.provider = match list.provider {
                    None => Some(Provider::Claude),
                    Some(Provider::Claude) => Some(Provider::Codex),
                    Some(Provider::Codex) => Some(Provider::Opencode),
                    Some(Provider::Opencode) => None,
                };
                self.reload(ctx.now, outcome);
            }
            KeyCode::Char('b') => match (&list.bead, &list.row_bead) {
                (Some(_), _) => {
                    list.bead = None;
                    self.reload(ctx.now, outcome);
                }
                (None, Some(bead)) => {
                    list.bead = Some(bead.clone());
                    self.reload(ctx.now, outcome);
                }
                (None, None) => {
                    list.message = Some(
                        "The bead filter uses the bead of the selected row. Close the browser \
                         and select a bead first."
                            .to_owned(),
                    );
                }
            },
            KeyCode::Char('d') => {
                list.period = list.period.next();
                self.reload(ctx.now, outcome);
            }
            KeyCode::Char('r') => self.reload(ctx.now, outcome),
            KeyCode::Enter => {
                let Some(row) = list.rows.get(list.selected) else {
                    return;
                };
                self.load_seq += 1;
                outcome.requests.push(Request::Load {
                    seq: self.load_seq,
                    conversation: Box::new(row.conversation.clone()),
                });
                self.opened = Some(Opened {
                    conversation: row.conversation.clone(),
                    state: Entries::Loading,
                    entries: Vec::new(),
                    skipped: SkippedLines::default(),
                    want: row.hit.as_ref().map(|hit| hit.entry),
                    cursor: 0,
                    scroll: 0,
                    marked: BTreeSet::new(),
                    generated: false,
                });
            }
            _ => {}
        }
    }

    fn on_conversation_key(&mut self, key: KeyEvent, ctx: &Ctx<'_>) {
        let Some(opened) = &mut self.opened else {
            return;
        };
        if matches!(key.code, KeyCode::Esc | KeyCode::Char('q')) {
            // A late answer of the load has no effect.
            self.load_seq += 1;
            self.opened = None;
            return;
        }
        if opened.state != Entries::Ready || opened.entries.is_empty() {
            return;
        }
        let last = opened.entries.len() - 1;
        let exchange = opened.exchange();
        let (width, height) = view::text_size(ctx.screen);
        let page = (height / 2).max(1);
        let before = opened.cursor;
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => opened.cursor = (opened.cursor + 1).min(last),
            KeyCode::Char('k') | KeyCode::Up => opened.cursor = opened.cursor.saturating_sub(1),
            KeyCode::Char(']') => {
                if exchange.end <= last {
                    opened.cursor = exchange.end;
                }
            }
            KeyCode::Char('[') => {
                if exchange.start > 0 {
                    opened.cursor = exchange_at(&opened.entries, exchange.start - 1).start;
                }
            }
            KeyCode::Char('g') => opened.generated = !opened.generated,
            KeyCode::Char(' ') => {
                if !opened.marked.remove(&opened.cursor) {
                    opened.marked.insert(opened.cursor);
                }
            }
            KeyCode::Char('x') => {
                // Marks the prompts and the replies of the exchange.
                let wanted: Vec<usize> = exchange
                    .filter(|i| opened.generated || opened.entries[*i].author != Author::Generated)
                    .collect();
                if wanted.iter().all(|i| opened.marked.contains(i)) {
                    opened.marked.retain(|i| !wanted.contains(i));
                } else {
                    opened.marked.extend(wanted);
                }
            }
            KeyCode::PageDown | KeyCode::PageUp => {
                let doc = view::exchange_doc(opened, width);
                let max = doc.lines.len().saturating_sub(height);
                opened.scroll = if key.code == KeyCode::PageDown {
                    (opened.scroll + page).min(max)
                } else {
                    opened.scroll.min(max).saturating_sub(page)
                };
                return;
            }
            KeyCode::Char('s') => {
                self.share = Some(start_share(opened, ctx.sessions));
                return;
            }
            _ => return,
        }
        // Keeps the selected entry on the screen.
        let doc = view::exchange_doc(opened, width);
        let moved = opened.cursor != before;
        let start = doc.start_of(opened.cursor);
        let max = doc.lines.len().saturating_sub(height);
        if opened.exchange() != exchange_at(&opened.entries, before) {
            opened.scroll = start.min(max);
        } else if moved || key.code == KeyCode::Char('g') {
            if start < opened.scroll {
                opened.scroll = start;
            } else if start >= opened.scroll + height {
                opened.scroll = start.saturating_sub(height.saturating_sub(2));
            }
            opened.scroll = opened.scroll.min(max);
        }
    }

    fn on_share_key(&mut self, key: KeyEvent, ctx: &Ctx<'_>, outcome: &mut Outcome) {
        let Some(share) = &mut self.share else {
            return;
        };
        let (_, height) = view::text_size(ctx.screen);
        let page = (height / 2).max(1);
        match share.step {
            ShareStep::Pick => {
                let last = share.candidates.len().saturating_sub(1);
                match key.code {
                    KeyCode::Esc | KeyCode::Char('q') => self.share = None,
                    KeyCode::Char('j') | KeyCode::Down => share.index = (share.index + 1).min(last),
                    KeyCode::Char('k') | KeyCode::Up => share.index = share.index.saturating_sub(1),
                    KeyCode::Enter => {
                        let picked = share.candidates.get(share.index);
                        if let Some(Ok(recipient)) = picked.map(Recipient::of) {
                            share.recipient = Some(recipient);
                            share.step = ShareStep::Preview;
                            share.scroll = 0;
                        }
                    }
                    _ => {}
                }
            }
            ShareStep::Preview => match key.code {
                KeyCode::Esc | KeyCode::Char('q') => {
                    share.recipient = None;
                    share.step = ShareStep::Pick;
                }
                KeyCode::Char('e') => share.step = ShareStep::Edit,
                KeyCode::Char('j') | KeyCode::Down => share.scroll += 1,
                KeyCode::Char('k') | KeyCode::Up => share.scroll = share.scroll.saturating_sub(1),
                KeyCode::PageDown => share.scroll += page,
                KeyCode::PageUp => share.scroll = share.scroll.saturating_sub(page),
                // An excerpt that bdm cannot send stays in the preview.
                KeyCode::Enter if share.message().is_ok() => share.step = ShareStep::Confirm,
                _ => {}
            },
            ShareStep::Edit => match key.code {
                KeyCode::Esc => {
                    share.step = ShareStep::Preview;
                    share.scroll = 0;
                }
                KeyCode::Enter => share.body.newline(),
                KeyCode::Up => {
                    share.body.up();
                }
                KeyCode::Down => {
                    share.body.down();
                }
                _ => share.body.handle(key),
            },
            ShareStep::Confirm => match key.code {
                KeyCode::Char('y' | 'Y')
                    if key.modifiers.difference(KeyModifiers::SHIFT).is_empty() =>
                {
                    if let (Some(recipient), Ok(message)) =
                        (share.recipient.clone(), share.message())
                    {
                        outcome.requests.push(Request::Share { recipient, message });
                    }
                    self.share = None;
                }
                KeyCode::Char('n' | 'N' | 'q') | KeyCode::Esc => share.step = ShareStep::Preview,
                _ => {}
            },
        }
        // The preview cannot scroll below its last line.
        if let Some(share) = &mut self.share
            && share.step == ShareStep::Preview
        {
            let (width, height) = view::text_size(ctx.screen);
            let lines = view::preview_lines(share, width).len();
            share.scroll = share.scroll.min(lines.saturating_sub(height));
        }
    }
}

/// The share window for the marked entries of `opened`, else for the
/// selected entry. The candidates are the idle agent sessions.
fn start_share(opened: &Opened, sessions: &[SessionView]) -> Share {
    let positions: Vec<usize> = if opened.marked.is_empty() {
        vec![opened.cursor]
    } else {
        opened.marked.iter().copied().collect()
    };
    let chosen = positions.iter().filter_map(|i| opened.entries.get(*i));
    let excerpt = Excerpt::new(&opened.conversation, chosen, None);
    let candidates = sessions
        .iter()
        .filter(|view| view.status == AgentStatus::Idle)
        .cloned()
        .collect();
    Share {
        step: ShareStep::Pick,
        candidates,
        index: 0,
        entries: positions.iter().map(|i| i + 1).collect(),
        body: TextArea::new(excerpt.body()),
        excerpt,
        recipient: None,
        scroll: 0,
    }
}

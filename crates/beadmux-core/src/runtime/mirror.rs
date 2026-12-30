//! A copy of the screen of one agent pane (ARCHITECTURE 8.7).
//!
//! A [`PaneMirror`] attaches a tmux control mode client to the session and
//! gives the `%output` bytes of the pane to a `vt100` parser. The first
//! screen comes from a capture through the same client, so the output that
//! follows the capture applies to it.
//!
//! The mirror captures the screen again (a resync) when tmux changes the
//! screen itself: after a layout change (a resize) and when the program
//! leaves the alternate screen, because the parser does not know the normal
//! screen behind it. The mirror also compares itself with a capture after
//! each burst of output (a check): 250 ms after the last output, and at
//! least every 3 seconds while the output continues. A check that finds a
//! difference replaces the screen, so a wrong character width or an escape
//! sequence that the parser does not know cannot stay on the screen. A
//! mirror without output does no capture.
//!
//! The mirror keeps the cursor that the program saved, as tmux keeps it
//! (see [`SavedCursor`]). A restore of a saved cursor that the mirror does
//! not know also starts a resync. During a resync, the copy is not correct,
//! so the mirror gives no change until the capture.
//!
//! tmux tells the cursor style only from version 3.6. With an older tmux, the
//! mirror keeps the style of the output across the captures.

use std::fmt::Write as _;
use std::num::NonZeroU16;
use std::time::Duration;

use beadmux_tmux::{ControlClient, ControlEvent, PaneMouse, ScreenCapture};
use tokio::time::Instant;

use super::{CursorStyle, PaneCursor};
use crate::Result;
use crate::error::CoreError;

/// The time without output before a check.
const QUIET: Duration = Duration::from_millis(250);
/// The longest time between two checks while the output continues.
const CHECK_INTERVAL: Duration = Duration::from_secs(3);

/// Why the mirror asked for a capture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Request {
    /// tmux changed the screen, so the copy is not correct.
    Resync,
    /// A comparison of a correct copy with tmux.
    Check,
}

/// The counts of one mirror, for the log and for measurements.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MirrorStats {
    /// The `%output` notifications of the pane.
    pub outputs: u64,
    /// The captures after a layout change or an exit from the alternate
    /// screen.
    pub resyncs: u64,
    /// The comparisons with a capture.
    pub checks: u64,
    /// The checks that found a difference.
    pub mismatches: u64,
}

/// A copy of the screen of the current pane of one session, kept up to date
/// from tmux control mode.
pub struct PaneMirror {
    client: ControlClient,
    parser: vt100::Parser,
    /// The saved cursor. A capture does not change it.
    saved: SavedCursor,
    /// The pane id, for example `%3`. The output of other panes of the
    /// session does not apply.
    pane: String,
    /// The open capture requests, in order.
    requests: Vec<Request>,
    /// The captures tell the cursor style.
    captures_style: bool,
    /// The time of the first output since the last check.
    dirty_since: Option<Instant>,
    /// The time of the last output.
    last_output: Instant,
    stats: MirrorStats,
}

impl PaneMirror {
    /// Attaches a control client to the session and copies its screen.
    /// Gives up after `timeout` without the first screen.
    pub(super) async fn open(mut client: ControlClient, timeout: Duration) -> Result<PaneMirror> {
        let name = client.session().to_owned();
        client.request_screen().await?;
        let first = async {
            loop {
                match client.next_event().await {
                    ControlEvent::Screen(result) => return result,
                    ControlEvent::Exit(reason) => {
                        return Err(reason.unwrap_or_else(|| "the client ended".to_owned()));
                    }
                    // This output is in the capture.
                    ControlEvent::Output { .. } | ControlEvent::LayoutChange => {}
                }
            }
        };
        let capture = match tokio::time::timeout(timeout, first).await {
            Ok(Ok(capture)) => capture,
            Ok(Err(reason)) => return Err(mirror_error(&name, reason)),
            Err(_) => return Err(mirror_error(&name, "no first screen in time".to_owned())),
        };
        Ok(PaneMirror {
            pane: capture.state.pane_id.clone(),
            parser: parser_from(&capture),
            saved: SavedCursor::default(),
            client,
            requests: Vec::new(),
            captures_style: capture.state.cursor.style.is_some(),
            dirty_since: None,
            last_output: Instant::now(),
            stats: MirrorStats::default(),
        })
    }

    /// The session of the mirror.
    pub fn session(&self) -> &str {
        self.client.session()
    }

    /// The pane id, for example `%3`.
    pub fn pane(&self) -> &str {
        &self.pane
    }

    /// Sets the cursor style that an earlier mirror of the pane saw. Call it
    /// before [`changed`](Self::changed). It has no effect when tmux tells
    /// the style.
    pub fn restore_cursor_style(&mut self, style: CursorStyle) {
        if !self.captures_style {
            self.parser.process(decscusr(style).as_bytes());
        }
    }

    /// The current screen.
    pub fn screen(&self) -> &vt100::Screen {
        self.parser.screen()
    }

    /// The cursor of the current screen.
    pub fn cursor(&self) -> PaneCursor {
        let screen = self.parser.screen();
        let (y, x) = screen.cursor_position();
        PaneCursor {
            x,
            y,
            visible: !screen.hide_cursor(),
            style: Some(screen_cursor_style(screen)),
        }
    }

    /// The mouse modes of the current screen.
    pub fn mouse(&self) -> PaneMouse {
        screen_mouse(self.parser.screen())
    }

    /// The counts of the mirror.
    pub fn stats(&self) -> MirrorStats {
        self.stats
    }

    /// Waits until the screen changes. Gives an error when the control
    /// client ends or a capture fails: the caller then uses `capture-pane`.
    ///
    /// The future is cancel safe: a cancel loses no output.
    pub async fn changed(&mut self) -> Result<()> {
        loop {
            let check_at = self.check_at();
            let event = tokio::select! {
                event = self.client.next_event() => event,
                () = sleep_until(check_at), if check_at.is_some() => {
                    self.dirty_since = None;
                    self.request(Request::Check).await?;
                    continue;
                }
            };
            match event {
                ControlEvent::Output { pane, data } => {
                    if pane != self.pane {
                        continue;
                    }
                    self.stats.outputs += 1;
                    let now = Instant::now();
                    self.last_output = now;
                    self.dirty_since.get_or_insert(now);
                    let resyncing = self.resyncing();
                    let alternate = self.parser.screen().alternate_screen();
                    let correct = self.saved.feed(&mut self.parser, &data, !resyncing);
                    let left_alternate = alternate && !self.parser.screen().alternate_screen();
                    // The capture of a pending resync comes after this
                    // output, so it also corrects this output.
                    if !resyncing && (!correct || left_alternate) {
                        if !correct {
                            tracing::debug!(session = %self.session(), "the pane mirror does not know the saved cursor");
                        }
                        self.request(Request::Resync).await?;
                    }
                    if self.resyncing() {
                        continue;
                    }
                    return Ok(());
                }
                ControlEvent::LayoutChange => self.request(Request::Resync).await?,
                ControlEvent::Screen(result) => {
                    let request = if self.requests.is_empty() {
                        Request::Resync
                    } else {
                        self.requests.remove(0)
                    };
                    let capture = result.map_err(|reason| mirror_error(self.session(), reason))?;
                    let changed = self.apply(request, &capture);
                    // The end of a resync also gives the output that came
                    // during the resync.
                    if changed || (request == Request::Resync && !self.resyncing()) {
                        return Ok(());
                    }
                }
                ControlEvent::Exit(reason) => {
                    let reason = reason.unwrap_or_else(|| "the control client ended".to_owned());
                    return Err(mirror_error(self.session(), reason));
                }
            }
        }
    }

    /// The time of the next check: [`QUIET`] after the last output, or
    /// [`CHECK_INTERVAL`] after the first output since the last check.
    /// `None` when no output came since the last check, or when a capture
    /// is open.
    fn check_at(&self) -> Option<Instant> {
        if !self.requests.is_empty() {
            return None;
        }
        let since = self.dirty_since?;
        Some((self.last_output + QUIET).min(since + CHECK_INTERVAL))
    }

    /// True while a resync is open: the copy is then not correct.
    fn resyncing(&self) -> bool {
        self.requests.contains(&Request::Resync)
    }

    async fn request(&mut self, request: Request) -> Result<()> {
        if request == Request::Resync {
            self.stats.resyncs += 1;
        } else {
            self.stats.checks += 1;
        }
        self.client.request_screen().await?;
        self.requests.push(request);
        Ok(())
    }

    /// Replaces the screen with a capture. Returns true when the screen
    /// changed.
    fn apply(&mut self, request: Request, capture: &ScreenCapture) -> bool {
        let mut fresh = parser_from(capture);
        if capture.state.pane_id == self.pane {
            keep_cursor_style(self.parser.screen(), capture, &mut fresh);
        }
        self.pane.clone_from(&capture.state.pane_id);
        // The capture has all output before its reply.
        self.dirty_since = None;
        let same = same_screen(self.parser.screen(), fresh.screen());
        if !same && request == Request::Check {
            self.stats.mismatches += 1;
            tracing::debug!(session = %self.session(), "the pane mirror differed from tmux");
        }
        self.parser = fresh;
        !same
    }
}

impl Drop for PaneMirror {
    fn drop(&mut self) {
        tracing::debug!(session = %self.client.session(), stats = ?self.stats, "pane mirror closed");
    }
}

async fn sleep_until(at: Option<Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

fn mirror_error(name: &str, reason: String) -> CoreError {
    CoreError::Mirror {
        name: name.to_owned(),
        reason,
    }
}

/// The cursor that the program in the pane saved, as tmux keeps it: one for
/// the pane, also across the alternate screen. `ESC 7` and `CSI s` save the
/// position and the attributes, `ESC 8` and `CSI u` restore them, and
/// `ESC c` resets them. `vt100` keeps one for each screen, does not know
/// `CSI s` and `CSI u`, and a parser from a capture starts without it. Thus
/// a prompt that saves the cursor before it draws, for example the prompts
/// of `gh`, would draw at the top of the screen after a capture.
#[derive(Debug, Default)]
struct SavedCursor {
    /// `None` when the mirror does not know the saved cursor: the program
    /// saved it before the mirror started, or while the copy was not
    /// correct.
    cursor: Option<Saved>,
    escape: Escape,
}

impl SavedCursor {
    /// Gives `data` to the parser and saves and restores the cursor like
    /// tmux. `correct` tells if the copy is correct before the data. Returns
    /// false when the copy is not correct after the data: it was not
    /// correct before, or the data restored a cursor that the mirror does
    /// not know.
    fn feed(&mut self, parser: &mut vt100::Parser, data: &[u8], mut correct: bool) -> bool {
        let mut start = 0;
        for (end, &byte) in data.iter().enumerate() {
            let Some(op) = self.escape.next(byte) else {
                continue;
            };
            parser.process(&data[start..=end]);
            start = end + 1;
            match op {
                CursorOp::Save => self.cursor = correct.then(|| Saved::of(parser.screen())),
                CursorOp::Reset => self.cursor = Some(Saved::of(parser.screen())),
                CursorOp::Restore => match &self.cursor {
                    Some(saved) if correct => parser.process(saved.restore().as_bytes()),
                    _ => correct = false,
                },
            }
        }
        parser.process(&data[start..]);
        correct
    }
}

/// A saved cursor: the position and the attributes.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Saved {
    row: u16,
    col: u16,
    /// The attributes as an SGR sequence.
    attrs: String,
}

impl Saved {
    fn of(screen: &vt100::Screen) -> Saved {
        let (row, col) = screen.cursor_position();
        Saved {
            row,
            col,
            attrs: screen.attributes_formatted(),
        }
    }

    /// The sequence that restores the cursor. As in tmux, the position is
    /// on the full screen, also in the origin mode. The parser does not show
    /// the origin mode, so the restore clears it.
    fn restore(&self) -> String {
        format!(
            "{}\x1b[?6l\x1b[{};{}H",
            self.attrs,
            u32::from(self.row) + 1,
            u32::from(self.col) + 1
        )
    }
}

/// An escape sequence that changes the saved cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CursorOp {
    /// `ESC 7` or `CSI s`.
    Save,
    /// `ESC 8` or `CSI u`.
    Restore,
    /// `ESC c`, the full reset.
    Reset,
}

/// The position in an escape sequence, as far as [`CursorOp`] needs it. The
/// steps are those of the `vte` parser of `vt100`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Escape {
    #[default]
    None,
    /// After `ESC`.
    Esc,
    /// After `ESC [`.
    Csi,
}

impl Escape {
    /// Moves over one byte. Returns the operation of the sequence that ends
    /// with this byte.
    fn next(&mut self, byte: u8) -> Option<CursorOp> {
        let (state, op) = match (*self, byte) {
            (_, 0x1b) => (Escape::Esc, None),
            (_, 0x18 | 0x1a) => (Escape::None, None),
            // The other control characters do not stop a sequence.
            (state, 0x00..=0x1f | 0x7f..) => (state, None),
            (Escape::Esc, b'7') | (Escape::Csi, b's') => (Escape::None, Some(CursorOp::Save)),
            (Escape::Esc, b'8') | (Escape::Csi, b'u') => (Escape::None, Some(CursorOp::Restore)),
            (Escape::Esc, b'c') => (Escape::None, Some(CursorOp::Reset)),
            (Escape::Esc, b'[') => (Escape::Csi, None),
            _ => (Escape::None, None),
        };
        *self = state;
        op
    }
}

/// Makes a parser with the captured screen: the rows, the scroll region,
/// the origin mode, the cursor, the alternate screen and the mouse modes.
/// The parser does not keep a history.
pub(crate) fn parser_from(capture: &ScreenCapture) -> vt100::Parser {
    let state = &capture.state;
    let rows = NonZeroU16::new(state.height).unwrap_or(NonZeroU16::MIN);
    let cols = NonZeroU16::new(state.width).unwrap_or(NonZeroU16::MIN);
    let mut parser = vt100::Parser::new(rows, cols, 0);
    let mut out = String::new();
    if state.alternate {
        out.push_str("\x1b[?1049h");
    }
    // capture-pane keeps the attributes from one row to the next, so the
    // rows go to the parser in order, each at its own position.
    for (row, line) in capture
        .text
        .split_terminator('\n')
        .take(usize::from(state.height))
        .enumerate()
    {
        let _ = write!(out, "\x1b[{};1H{line}", row + 1);
    }
    out.push_str("\x1b[0m");
    let (upper, lower) = state.scroll_region;
    if (upper, lower) != (0, state.height.saturating_sub(1)) {
        // DECSTBM moves the cursor, so it comes before the cursor position.
        let _ = write!(out, "\x1b[{};{}r", upper + 1, lower + 1);
    }
    let (x, mut y) = (state.cursor.x, state.cursor.y);
    if state.origin {
        out.push_str("\x1b[?6h");
        y = y.saturating_sub(upper);
    }
    let _ = write!(out, "\x1b[{};{}H", y + 1, x + 1);
    if !state.cursor.visible {
        out.push_str("\x1b[?25l");
    }
    if let Some(style) = state.cursor.style {
        out.push_str(decscusr(style));
    }
    if let Some(mode) = state.mouse.tracking {
        let _ = write!(out, "\x1b[?{mode}h");
    }
    if state.mouse.sgr {
        out.push_str("\x1b[?1006h");
    }
    parser.process(out.as_bytes());
    parser
}

/// Gives the cursor style of `old` to `fresh`, the parser from `capture`,
/// when the capture does not tell the style.
fn keep_cursor_style(old: &vt100::Screen, capture: &ScreenCapture, fresh: &mut vt100::Parser) {
    if capture.state.cursor.style.is_none() {
        fresh.process(decscusr(screen_cursor_style(old)).as_bytes());
    }
}

/// The cursor style of a parser screen.
fn screen_cursor_style(screen: &vt100::Screen) -> CursorStyle {
    match screen.cursor_style() {
        vt100::CursorStyle::Default => CursorStyle::Default,
        vt100::CursorStyle::BlinkBlock => CursorStyle::BlinkingBlock,
        vt100::CursorStyle::SteadyBlock => CursorStyle::SteadyBlock,
        vt100::CursorStyle::BlinkUnderline => CursorStyle::BlinkingUnderline,
        vt100::CursorStyle::SteadyUnderline => CursorStyle::SteadyUnderline,
        vt100::CursorStyle::BlinkVerticalBar => CursorStyle::BlinkingBar,
        vt100::CursorStyle::SteadyVerticalBar => CursorStyle::SteadyBar,
    }
}

/// The DECSCUSR sequence that sets `style`.
fn decscusr(style: CursorStyle) -> &'static str {
    match style {
        CursorStyle::Default => "\x1b[0 q",
        CursorStyle::BlinkingBlock => "\x1b[1 q",
        CursorStyle::SteadyBlock => "\x1b[2 q",
        CursorStyle::BlinkingUnderline => "\x1b[3 q",
        CursorStyle::SteadyUnderline => "\x1b[4 q",
        CursorStyle::BlinkingBar => "\x1b[5 q",
        CursorStyle::SteadyBar => "\x1b[6 q",
    }
}

/// The mouse modes of a parser screen.
fn screen_mouse(screen: &vt100::Screen) -> PaneMouse {
    let tracking = match screen.mouse_protocol_mode() {
        vt100::MouseProtocolMode::None => None,
        vt100::MouseProtocolMode::Press => Some(9),
        vt100::MouseProtocolMode::PressRelease => Some(1000),
        vt100::MouseProtocolMode::ButtonMotion => Some(1002),
        vt100::MouseProtocolMode::AnyMotion => Some(1003),
    };
    PaneMouse {
        tracking,
        sgr: screen.mouse_protocol_encoding() == vt100::MouseProtocolEncoding::Sgr,
    }
}

/// Returns true when two screens show the same cells, the same cursor and
/// the same screen (normal or alternate). An empty cell and a space are the
/// same.
fn same_screen(a: &vt100::Screen, b: &vt100::Screen) -> bool {
    if a.size() != b.size()
        || a.cursor_position() != b.cursor_position()
        || a.hide_cursor() != b.hide_cursor()
        || a.cursor_style() != b.cursor_style()
        || a.alternate_screen() != b.alternate_screen()
    {
        return false;
    }
    let (rows, cols) = a.size();
    (0..rows.get()).all(|row| {
        (0..cols.get()).all(|col| match (a.cell(row, col), b.cell(row, col)) {
            (Some(x), Some(y)) => same_cell(x, y),
            (None, None) => true,
            _ => false,
        })
    })
}

fn same_cell(a: &vt100::Cell, b: &vt100::Cell) -> bool {
    fn text(cell: &vt100::Cell) -> &str {
        match cell.contents() {
            "" => " ",
            contents => contents,
        }
    }
    text(a) == text(b)
        && a.is_wide() == b.is_wide()
        && a.fgcolor() == b.fgcolor()
        && a.bgcolor() == b.bgcolor()
        && a.bold() == b.bold()
        && a.dim() == b.dim()
        && a.italic() == b.italic()
        && a.underline() == b.underline()
        && a.inverse() == b.inverse()
}

#[cfg(test)]
mod tests {
    use super::*;
    use beadmux_tmux::ScreenState;

    fn capture(text: &str, width: u16, height: u16) -> ScreenCapture {
        ScreenCapture {
            text: text.to_owned(),
            state: ScreenState {
                pane_id: "%1".to_owned(),
                width,
                height,
                cursor: PaneCursor {
                    x: 2,
                    y: 1,
                    visible: true,
                    style: None,
                },
                alternate: false,
                scroll_region: (0, height - 1),
                origin: false,
                dead: false,
                mouse: PaneMouse::default(),
            },
        }
    }

    #[test]
    fn a_capture_gives_the_rows_the_colors_and_the_cursor() {
        let text = "\x1b[31mred\x1b[39m 漢字\nnext\n\n";
        let parser = parser_from(&capture(text, 10, 3));
        let screen = parser.screen();
        assert_eq!(screen.contents(), "red 漢字\nnext");
        let cell = screen.cell(0, 0).expect("a cell");
        assert_eq!(cell.fgcolor(), vt100::Color::Idx(1));
        assert_eq!(
            screen.cell(0, 3).map(vt100::Cell::fgcolor),
            Some(vt100::Color::Default)
        );
        assert!(screen.cell(0, 4).is_some_and(vt100::Cell::is_wide));
        assert_eq!(screen.cursor_position(), (1, 2));
        assert!(!screen.hide_cursor());
    }

    #[test]
    fn a_capture_keeps_the_alternate_screen_the_region_and_a_hidden_cursor() {
        let mut capture = capture("a\nb\nc\nd\n", 5, 4);
        capture.state.alternate = true;
        capture.state.scroll_region = (1, 2);
        capture.state.origin = true;
        capture.state.cursor = PaneCursor {
            x: 0,
            y: 2,
            visible: false,
            style: None,
        };
        let mut parser = parser_from(&capture);
        assert!(parser.screen().alternate_screen());
        assert!(parser.screen().hide_cursor());
        assert_eq!(parser.screen().cursor_position(), (2, 0));
        // A line feed at the bottom of the region scrolls only the region.
        parser.process(b"\nx");
        assert_eq!(parser.screen().contents(), "a\nc\nx\nd");
        // The exit from the alternate screen gives the normal screen, which
        // the parser does not know.
        parser.process(b"\x1b[?1049l");
        assert!(!parser.screen().alternate_screen());
    }

    /// The capture of the screen of `parser`, as tmux gives it.
    fn capture_of(parser: &vt100::Parser) -> ScreenCapture {
        let screen = parser.screen();
        let (rows, cols) = screen.size();
        let mut capture = capture("", cols.get(), rows.get());
        capture.text = screen
            .rows_formatted(0, cols.get())
            .map(|row| row + "\n")
            .collect();
        let (y, x) = screen.cursor_position();
        capture.state.cursor = PaneCursor {
            x,
            y,
            visible: !screen.hide_cursor(),
            style: None,
        };
        capture
    }

    /// One draw of a select prompt of survey v2.3.7, the prompts of `gh`: a
    /// restore of the saved cursor, an erase of the last draw, the new draw,
    /// a save and a move up to the selected option.
    fn select_draw(selected: usize, first: bool) -> String {
        let options = ["merge", "squash", "rebase"];
        let mut out = String::from("\x1b8\x1b[0G\x1b[2K");
        if !first {
            out.push_str(&"\x1b[1A\x1b[0G\x1b[2K".repeat(options.len() + 1));
        }
        out.push_str("? What merge method?\r\n");
        for (i, option) in options.iter().enumerate() {
            let mark = if i == selected { '>' } else { ' ' };
            let _ = write!(out, "{mark} {option}\r\n");
        }
        out.push_str("\x1b7");
        out.push_str(&"\x1b[1A\x1b[0G".repeat(options.len() - selected));
        out
    }

    #[test]
    fn a_prompt_restores_its_saved_cursor_after_a_capture() {
        // The screen of tmux: a parser that gets all output.
        let size = |n| NonZeroU16::new(n).expect("a size");
        let mut tmux = vt100::Parser::new(size(8), size(30), 0);
        tmux.process(b"$ gh pr merge 7\r\n");
        let mut mirror = parser_from(&capture_of(&tmux));
        let mut saved = SavedCursor::default();
        let start = format!("\x1b7\x1b[?25l{}", select_draw(0, true));
        tmux.process(start.as_bytes());
        assert!(saved.feed(&mut mirror, start.as_bytes(), true));
        for selected in [1, 2] {
            // A check replaces the parser before each key.
            mirror = parser_from(&capture_of(&tmux));
            let draw = select_draw(selected, false);
            tmux.process(draw.as_bytes());
            assert!(saved.feed(&mut mirror, draw.as_bytes(), true));
            assert!(
                same_screen(mirror.screen(), tmux.screen()),
                "{:?}",
                mirror.screen().contents()
            );
        }
        assert_eq!(
            tmux.screen().contents(),
            "$ gh pr merge 7\n? What merge method?\n  merge\n  squash\n> rebase"
        );
    }

    #[test]
    fn a_restore_of_an_unknown_saved_cursor_makes_the_copy_wrong() {
        let mut parser = parser_from(&capture("$ gh pr merge 7\n", 30, 8));
        let mut saved = SavedCursor::default();
        // The mirror started after the prompt saved the cursor. The draw
        // saves the cursor after the wrong restore, so it stays unknown.
        let draw = select_draw(1, false);
        assert!(!saved.feed(&mut parser, draw.as_bytes(), true));
        assert!(!saved.feed(&mut parser, draw.as_bytes(), true));
        // A save while the copy is correct makes it known.
        assert!(saved.feed(&mut parser, b"\x1b7\x1b8", true));
        assert!(!saved.feed(&mut parser, b"\x1b7", false));
        assert!(!saved.feed(&mut parser, b"\x1b8", true));
    }

    #[test]
    fn the_saved_cursor_is_one_for_the_pane_and_knows_csi_s_and_csi_u() {
        let mut parser = parser_from(&capture("\n\n", 10, 2));
        let mut saved = SavedCursor::default();
        // CSI s and CSI u, split over the outputs, keep the attributes.
        for data in [&b"\x1b[Hab\x1b[31m\x1b["[..], b"s\x1b[mcd\x1b", b"[uX"] {
            assert!(saved.feed(&mut parser, data, true));
        }
        assert_eq!(parser.screen().contents(), "abXd");
        let cell = parser.screen().cell(0, 2).expect("a cell");
        assert_eq!(cell.fgcolor(), vt100::Color::Idx(1));
        // The alternate screen restores the cursor of the normal screen.
        assert!(saved.feed(&mut parser, b"\x1b7\x1b[?1049h\x1b[2;1Hy\x1b8z", true));
        assert_eq!(parser.screen().cursor_position(), (0, 4));
        // A full reset also resets the saved cursor.
        assert!(saved.feed(&mut parser, b"\x1bc\x1b[2;3H\x1b8w", true));
        assert_eq!(parser.screen().contents(), "w");
    }

    #[test]
    fn the_scan_finds_the_sequences_as_vte_does() {
        use CursorOp::{Reset, Restore, Save};
        let ops = |data: &[u8]| {
            let mut escape = Escape::default();
            data.iter()
                .filter_map(|&byte| escape.next(byte))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            ops(b"\x1b7\x1b[s\x1b8\x1b[u\x1bc"),
            [Save, Save, Restore, Restore, Reset]
        );
        // A parameter, an intermediate, a cancel and the text of an OSC.
        assert_eq!(ops(b"\x1b[1s\x1b[?u\x1b#8\x1b\x187\x1b]2;7\x07"), []);
        // A control character does not stop a sequence, and ESC starts a
        // new one.
        assert_eq!(ops(b"\x1b\r7\x1b[\x1b8"), [Save, Restore]);
    }

    #[test]
    fn a_capture_keeps_the_mouse_modes_and_the_output_changes_them() {
        let parser = parser_from(&capture("a\n", 4, 2));
        assert_eq!(screen_mouse(parser.screen()), PaneMouse::default());
        let mut capture = capture("a\n", 4, 2);
        capture.state.mouse = PaneMouse {
            tracking: Some(1002),
            sgr: true,
        };
        let mut parser = parser_from(&capture);
        assert_eq!(screen_mouse(parser.screen()), capture.state.mouse);
        // The program turns off the mode that the capture gave.
        parser.process(b"\x1b[?1002l");
        assert!(!screen_mouse(parser.screen()).reads_sgr());
        parser.process(b"\x1b[?1003h");
        assert_eq!(screen_mouse(parser.screen()).tracking, Some(1003));
    }

    #[test]
    fn the_cursor_style_follows_the_output_and_stays_after_a_capture() {
        let mut parser = parser_from(&capture("a\n", 4, 2));
        let style = |parser: &vt100::Parser| screen_cursor_style(parser.screen());
        assert_eq!(style(&parser), CursorStyle::Default);
        for (output, expected) in [
            (&b"\x1b[1 q"[..], CursorStyle::BlinkingBlock),
            (b"\x1b[2 q", CursorStyle::SteadyBlock),
            (b"\x1b[3 q", CursorStyle::BlinkingUnderline),
            (b"\x1b[4 q", CursorStyle::SteadyUnderline),
            (b"\x1b[5 q", CursorStyle::BlinkingBar),
            (b"\x1b[ q", CursorStyle::Default),
            (b"\x1b[6 q", CursorStyle::SteadyBar),
        ] {
            parser.process(output);
            assert_eq!(style(&parser), expected);
        }

        // tmux before 3.6 does not tell the style: it stays.
        let mut capture = capture_of(&parser);
        let mut fresh = parser_from(&capture);
        assert_eq!(style(&fresh), CursorStyle::Default);
        keep_cursor_style(parser.screen(), &capture, &mut fresh);
        assert_eq!(style(&fresh), CursorStyle::SteadyBar);
        assert!(same_screen(parser.screen(), fresh.screen()));

        // A later tmux tells the style: the capture is right.
        capture.state.cursor.style = Some(CursorStyle::SteadyBlock);
        let mut fresh = parser_from(&capture);
        keep_cursor_style(parser.screen(), &capture, &mut fresh);
        assert_eq!(style(&fresh), CursorStyle::SteadyBlock);
        assert!(!same_screen(parser.screen(), fresh.screen()));
    }

    #[test]
    fn same_screen_ignores_empty_cells_but_not_colors() {
        let a = parser_from(&capture("ab\n\n", 4, 2));
        let mut b = vt100::Parser::new(
            NonZeroU16::new(2).expect("2"),
            NonZeroU16::new(4).expect("4"),
            0,
        );
        b.process(b"ab\x1b[2;3H");
        assert!(same_screen(a.screen(), b.screen()));
        b.process(b"\x1b[1;1H\x1b[32ma\x1b[2;3H");
        assert!(!same_screen(a.screen(), b.screen()));
    }
}

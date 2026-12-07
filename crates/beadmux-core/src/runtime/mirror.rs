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

use std::fmt::Write as _;
use std::num::NonZeroU16;
use std::time::Duration;

use beadmux_tmux::{ControlClient, ControlEvent, PaneMouse, ScreenCapture};
use tokio::time::Instant;

use super::PaneCursor;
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
    /// The pane id, for example `%3`. The output of other panes of the
    /// session does not apply.
    pane: String,
    /// The open capture requests, in order.
    requests: Vec<Request>,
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
            client,
            requests: Vec::new(),
            dirty_since: None,
            last_output: Instant::now(),
            stats: MirrorStats::default(),
        })
    }

    /// The session of the mirror.
    pub fn session(&self) -> &str {
        self.client.session()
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
                    let alternate = self.parser.screen().alternate_screen();
                    self.parser.process(&data);
                    if alternate && !self.parser.screen().alternate_screen() {
                        self.request(Request::Resync).await?;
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
                    if self.apply(request, &capture) {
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
        let fresh = parser_from(capture);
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
    if let Some(mode) = state.mouse.tracking {
        let _ = write!(out, "\x1b[?{mode}h");
    }
    if state.mouse.sgr {
        out.push_str("\x1b[?1006h");
    }
    parser.process(out.as_bytes());
    parser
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

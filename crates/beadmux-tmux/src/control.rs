//! A tmux control mode client (`tmux -C`) for one session.
//!
//! A control client is attached to one session and gets the output of the
//! panes of that session as `%output` notifications. It also runs commands,
//! and tmux sends each reply in a `%begin` / `%end` block. tmux keeps the
//! order: output that tmux read before a command ran comes before the reply
//! of that command. Thus a screen capture through the control client marks
//! the point from which the output applies to the captured screen.
//!
//! The client attaches with `-f ignore-size`, so it does not change the
//! window size. It is not read-only: tmux refuses a `send-keys` of another
//! tmux process with "client is read-only" while a read-only client is
//! attached to the session. It starts tmux with `-N`, so it never starts a
//! server. A control client counts in `#{session_attached}`.
//! [`crate::Tmux::list_panes`] does not count it.

use std::process::Stdio;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::error::{TmuxError, classify};
use crate::model::{SCREEN_FORMAT, ScreenState, parse_screen_state};

/// The attach flags of a control client.
const ATTACH_FLAGS: &str = "ignore-size";

/// An event from a control client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlEvent {
    /// A program in a pane of the session wrote these bytes.
    Output { pane: String, data: Vec<u8> },
    /// The layout of a window of the session changed, for example after a
    /// resize. tmux then changed the screen of its panes itself.
    LayoutChange,
    /// The reply to [`ControlClient::request_screen`]. The replies come in
    /// the order of the requests.
    Screen(Result<ScreenCapture, String>),
    /// The client ended. The text is the reason from tmux, if any. No event
    /// comes after this one.
    Exit(Option<String>),
}

/// The screen of a pane: the text with escape sequences
/// (`capture-pane -p -e -N`) and the terminal state, from one tmux command
/// line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenCapture {
    /// One line for each row of the pane, each with a line feed.
    pub text: String,
    pub state: ScreenState,
}

/// A line of the control client, or the end of its output.
#[derive(Debug)]
enum Raw {
    /// A `%begin` / `%end` or `%error` block.
    Block {
        flags: u32,
        ok: bool,
        text: String,
    },
    Output {
        pane: String,
        data: Vec<u8>,
    },
    LayoutChange,
    Exit(Option<String>),
}

/// A control mode client attached to one session. Dropping it stops the
/// tmux client process.
#[derive(Debug)]
pub struct ControlClient {
    name: String,
    stdin: ChildStdin,
    raw: mpsc::UnboundedReceiver<Raw>,
    /// The capture text of a screen request whose second reply did not come
    /// yet.
    capture: Option<Result<String, String>>,
    /// The number of screen requests without a reply.
    pending: usize,
    exited: bool,
    reader: JoinHandle<()>,
    // The process stops when the client drops (`kill_on_drop`).
    _child: Child,
}

impl ControlClient {
    /// Starts `tmux -C attach-session` for the session and waits for the
    /// result of the attach. The caller checks the name.
    pub(crate) async fn attach(
        mut command: tokio::process::Command,
        name: &str,
        timeout: std::time::Duration,
    ) -> Result<Self, TmuxError> {
        command
            .args(["-C", "attach-session", "-t", &format!("={name}")])
            .args(["-f", ATTACH_FLAGS])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = command.spawn().map_err(|err| match err.kind() {
            std::io::ErrorKind::NotFound => TmuxError::NotInstalled,
            _ => TmuxError::Io(err),
        })?;
        let (Some(stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            return Err(TmuxError::UnexpectedOutput(
                "the control client has no pipes".to_owned(),
            ));
        };
        let (tx, mut raw) = mpsc::unbounded_channel();
        let reader = tokio::spawn(read(stdout, stderr, tx));
        // The first block is the reply to attach-session.
        let first = async {
            loop {
                match raw.recv().await {
                    Some(Raw::Block { ok, text, .. }) => return Ok((ok, text)),
                    Some(Raw::Exit(reason)) => return Err(reason),
                    None => return Err(None),
                    Some(_) => {}
                }
            }
        };
        let args = vec![
            "-C".to_owned(),
            "attach-session".to_owned(),
            name.to_owned(),
        ];
        let result = match tokio::time::timeout(timeout, first).await {
            Err(_) => {
                reader.abort();
                return Err(TmuxError::Timeout { args, timeout });
            }
            Ok(result) => result,
        };
        let failure = match result {
            Ok((true, _)) => None,
            Ok((false, text)) => Some(text),
            Err(reason) => Some(reason.unwrap_or_default()),
        };
        if let Some(text) = failure {
            reader.abort();
            let text = text.trim().to_owned();
            return Err(classify(&text, Some(name)).unwrap_or(TmuxError::Failed {
                args,
                status: None,
                stderr: text,
            }));
        }
        tracing::debug!(session = name, "tmux: control client attached");
        Ok(Self {
            name: name.to_owned(),
            stdin,
            raw,
            capture: None,
            pending: 0,
            exited: false,
            reader,
            _child: child,
        })
    }

    /// The session of the client.
    pub fn session(&self) -> &str {
        &self.name
    }

    /// Asks for the screen of the current pane of the session. The reply
    /// comes as [`ControlEvent::Screen`]. The output events before the reply
    /// are in the captured screen. The output events after it are not.
    pub async fn request_screen(&mut self) -> Result<(), TmuxError> {
        let target = format!("={}:", self.name);
        // One command line: tmux runs both commands with no pane output
        // between them.
        let line = [
            vec!["capture-pane", "-p", "-e", "-N", "-t", &target],
            vec![";"],
            vec!["display-message", "-p", "-t", &target, SCREEN_FORMAT],
        ]
        .concat();
        let mut text = command_line(&line)?;
        text.push('\n');
        self.stdin.write_all(text.as_bytes()).await?;
        self.stdin.flush().await?;
        self.pending += 1;
        Ok(())
    }

    /// Waits for the next event. After [`ControlEvent::Exit`], each call
    /// gives `Exit(None)` at once.
    pub async fn next_event(&mut self) -> ControlEvent {
        loop {
            if self.exited {
                return ControlEvent::Exit(None);
            }
            let Some(raw) = self.raw.recv().await else {
                self.exited = true;
                return ControlEvent::Exit(None);
            };
            match raw {
                Raw::Output { pane, data } => return ControlEvent::Output { pane, data },
                Raw::LayoutChange => return ControlEvent::LayoutChange,
                Raw::Exit(reason) => {
                    self.exited = true;
                    tracing::debug!(session = %self.name, ?reason, "tmux: control client ended");
                    return ControlEvent::Exit(reason);
                }
                // A block of a command that this client did not send, for
                // example from a hook.
                Raw::Block { flags: 0, .. } => {}
                Raw::Block { ok, text, .. } => {
                    let reply = if ok { Ok(text) } else { Err(text) };
                    if let Some(event) = self.on_reply(reply) {
                        return event;
                    }
                }
            }
        }
    }

    /// Pairs the two replies of a screen request.
    fn on_reply(&mut self, reply: Result<String, String>) -> Option<ControlEvent> {
        if self.pending == 0 {
            tracing::debug!(session = %self.name, "tmux: control reply without a request");
            return None;
        }
        let Some(capture) = self.capture.take() else {
            self.capture = Some(reply);
            return None;
        };
        self.pending -= 1;
        let screen = capture.and_then(|text| {
            let line = reply?;
            let state = parse_screen_state(&line, &self.name)
                .ok_or_else(|| format!("unexpected screen state: {line:?}"))?;
            Ok(ScreenCapture { text, state })
        });
        Some(ControlEvent::Screen(screen))
    }
}

impl Drop for ControlClient {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

/// Reads the output of the control client and sends one [`Raw`] value for
/// each block and each notification. At the end of the output, it sends
/// [`Raw::Exit`] with the reason, else with the stderr text.
async fn read(stdout: ChildStdout, mut stderr: ChildStderr, tx: mpsc::UnboundedSender<Raw>) {
    let mut lines = BufReader::new(stdout);
    let mut line = Vec::new();
    // The open block: its guard arguments, its flags and its text.
    let mut block: Option<(Vec<u8>, u32, Vec<u8>)> = None;
    loop {
        line.clear();
        match lines.read_until(b'\n', &mut line).await {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        if line.last() == Some(&b'\n') {
            line.pop();
        }
        if let Some((guard, flags, text)) = &mut block {
            let end = line
                .strip_prefix(b"%end ")
                .map(|rest| (true, rest))
                .or_else(|| line.strip_prefix(b"%error ").map(|rest| (false, rest)));
            match end {
                Some((ok, rest)) if rest == guard.as_slice() => {
                    // tmux ends each output line with a line feed.
                    let text = String::from_utf8_lossy(text).into_owned();
                    let raw = Raw::Block {
                        flags: *flags,
                        ok,
                        text,
                    };
                    block = None;
                    if tx.send(raw).is_err() {
                        return;
                    }
                }
                _ => {
                    text.extend_from_slice(&line);
                    text.push(b'\n');
                }
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix(b"%begin ") {
            let flags = rest
                .rsplit(|b| *b == b' ')
                .next()
                .and_then(|f| std::str::from_utf8(f).ok())
                .and_then(|f| f.parse().ok())
                .unwrap_or(0);
            block = Some((rest.to_vec(), flags, Vec::new()));
            continue;
        }
        let raw = if let Some(rest) = line.strip_prefix(b"%output ") {
            parse_output(rest)
        } else if line.starts_with(b"%layout-change ") {
            Some(Raw::LayoutChange)
        } else if line == b"%exit" {
            Some(Raw::Exit(None))
        } else {
            line.strip_prefix(b"%exit ")
                .map(|reason| Raw::Exit(Some(String::from_utf8_lossy(reason).into_owned())))
        };
        if let Some(raw) = raw {
            let exit = matches!(raw, Raw::Exit(_));
            if tx.send(raw).is_err() || exit {
                return;
            }
        }
    }
    let mut text = String::new();
    let _ = stderr.read_to_string(&mut text).await;
    let text = text.trim();
    let _ = tx.send(Raw::Exit((!text.is_empty()).then(|| text.to_owned())));
}

/// Parses the part of an `%output` line after `%output `: the pane id, a
/// space and the escaped data.
fn parse_output(rest: &[u8]) -> Option<Raw> {
    let space = rest.iter().position(|b| *b == b' ');
    let (pane, data) = match space {
        Some(at) => (&rest[..at], &rest[at + 1..]),
        None => (rest, &[][..]),
    };
    let pane = std::str::from_utf8(pane).ok()?.to_owned();
    Some(Raw::Output {
        pane,
        data: unescape(data),
    })
}

/// Decodes the `%output` data: tmux writes each byte below a space, and
/// the backslash, as a backslash and three octal digits.
pub(crate) fn unescape(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut i = 0;
    while i < data.len() {
        if data[i] == b'\\'
            && let Some(digits) = data.get(i + 1..i + 4)
            && digits.iter().all(|d| (b'0'..=b'7').contains(d))
        {
            let value = digits
                .iter()
                .fold(0u32, |acc, d| acc * 8 + u32::from(d - b'0'));
            out.push(u8::try_from(value).unwrap_or(u8::MAX));
            i += 4;
            continue;
        }
        out.push(data[i]);
        i += 1;
    }
    out
}

/// Joins argv elements into one control mode command line. Each element
/// goes in single quotes, except the command separator `;`. An element with
/// a single quote or a control character is refused.
fn command_line(args: &[&str]) -> Result<String, TmuxError> {
    let mut line = String::new();
    for arg in args {
        if !line.is_empty() {
            line.push(' ');
        }
        if *arg == ";" {
            line.push(';');
            continue;
        }
        if arg.contains('\'') || arg.chars().any(char::is_control) {
            return Err(TmuxError::InvalidArgument(format!(
                "a control mode argument cannot contain {arg:?}"
            )));
        }
        line.push('\'');
        line.push_str(arg);
        line.push('\'');
    }
    Ok(line)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unescape_octal_bytes() {
        assert_eq!(unescape(br"a\033[31mb\015\012"), b"a\x1b[31mb\r\n");
        assert_eq!(unescape(br"back\134slash"), b"back\\slash");
        assert_eq!(unescape("漢字".as_bytes()), "漢字".as_bytes());
        // An incomplete escape stays.
        assert_eq!(unescape(br"end\01"), br"end\01");
        assert_eq!(unescape(br"\9"), br"\9");
        assert_eq!(unescape(b""), b"");
    }

    #[test]
    fn output_lines() {
        match parse_output(br"%12 hi\012") {
            Some(Raw::Output { pane, data }) => {
                assert_eq!(pane, "%12");
                assert_eq!(data, b"hi\n");
            }
            other => panic!("{other:?}"),
        }
        match parse_output(b"%3") {
            Some(Raw::Output { pane, data }) => {
                assert_eq!(pane, "%3");
                assert!(data.is_empty());
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn command_lines_quote_each_argument() {
        let line = command_line(&["capture-pane", "-t", "=a:", ";", "display", "#{x}|~|y"]);
        assert_eq!(
            line.ok().as_deref(),
            Some("'capture-pane' '-t' '=a:' ; 'display' '#{x}|~|y'")
        );
        assert!(command_line(&["it's"]).is_err());
        assert!(command_line(&["a\nb"]).is_err());
    }
}

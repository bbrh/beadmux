//! The keys of the overview.
//!
//! The bridge does not use the event reader of crossterm. That reader takes
//! all available bytes in a thread, so it can take bytes for the guest or
//! keep them. It also reads some replies of a terminal as keys. [`Input`]
//! reads one byte at a time, and only while the caller waits for a key.

use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::time::Duration;

use rustix::io::Errno;
use rustix::termios::{QueueSelector, tcflush};
use tokio::io::Interest;
use tokio::io::unix::AsyncFd;
use tokio::time::timeout;

/// The maximum time between two bytes of one escape sequence. After it, a
/// single Escape has no effect on the next key.
const SEQUENCE_GAP: Duration = Duration::from_millis(500);

const PASTE_START: &[u8] = b"200";
const PASTE_END: &[u8] = b"\x1b[201~";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Up,
    Down,
    Enter,
    /// Ctrl-C, which is no signal in raw mode.
    Interrupt,
    /// A printable ASCII character.
    Char(char),
}

/// The keys from stdin. The terminal must be in the mode of
/// [`super::terminal::Screen`]: then a read never blocks.
pub struct Input {
    fd: AsyncFd<OwnedFd>,
    decoder: Decoder,
}

impl Input {
    #[expect(
        deprecated,
        reason = "the replacement is unsafe, and this workspace forbids unsafe code; an \
                  `OwnedFd` obeys its rule, because it stays open and never changes"
    )]
    pub fn open() -> io::Result<Self> {
        let fd = io::stdin().as_fd().try_clone_to_owned()?;
        Ok(Self {
            fd: AsyncFd::with_interest(fd, Interest::READABLE)?,
            decoder: Decoder::default(),
        })
    }

    /// The next key, or `None` when the terminal is closed. A cancelled call
    /// loses nothing. The bytes after the key stay in the terminal.
    pub async fn key(&mut self) -> io::Result<Option<Key>> {
        loop {
            let mut guard = if self.decoder.state == State::Ground {
                self.fd.readable().await?
            } else {
                match timeout(SEQUENCE_GAP, self.fd.readable()).await {
                    Ok(guard) => guard?,
                    Err(_) => {
                        self.decoder = Decoder::default();
                        continue;
                    }
                }
            };
            let mut byte = [0];
            match rustix::io::read(self.fd.get_ref(), &mut byte) {
                Ok(0) | Err(Errno::AGAIN) => {
                    if guard.ready().is_read_closed() {
                        return Ok(None);
                    }
                    guard.clear_ready();
                }
                Ok(_) => {
                    if let Some(key) = self.decoder.feed(byte[0]) {
                        return Ok(Some(key));
                    }
                }
                Err(Errno::INTR) => {}
                // The other side of the terminal is closed.
                Err(Errno::IO) => return Ok(None),
                Err(err) => return Err(err.into()),
            }
        }
    }

    /// Drops all input until now, also an incomplete sequence.
    pub fn discard(&mut self) -> io::Result<()> {
        self.decoder = Decoder::default();
        Ok(tcflush(self.fd.get_ref(), QueueSelector::IFlush)?)
    }
}

/// Finds the keys in the bytes of a terminal. It drops pasted text and each
/// sequence that is not a key, for example the reply to a query of a guest.
#[derive(Default)]
struct Decoder {
    state: State,
}

#[derive(Debug, Default, PartialEq, Eq)]
enum State {
    #[default]
    Ground,
    /// After ESC.
    Escape,
    /// After `ESC [`, with the parameters until now.
    Csi(Vec<u8>),
    /// After `ESC O`.
    Ss3,
    /// In a string that ends with BEL or `ESC \`, for example an OSC reply.
    Text,
    /// In pasted text, with the number of bytes of [`PASTE_END`] until now.
    Paste(usize),
}

impl Decoder {
    fn feed(&mut self, byte: u8) -> Option<Key> {
        let (next, key) = match (std::mem::take(&mut self.state), byte) {
            (State::Paste(found), _) => {
                let found = match byte {
                    _ if byte == PASTE_END[found] => found + 1,
                    0x1b => 1,
                    _ => 0,
                };
                if found == PASTE_END.len() {
                    (State::Ground, None)
                } else {
                    (State::Paste(found), None)
                }
            }
            // The `\` after this ESC then ends the string.
            (_, 0x1b) => (State::Escape, None),
            (State::Text, 0x07) => (State::Ground, None),
            (State::Text, _) => (State::Text, None),
            (State::Escape, b'[') => (State::Csi(Vec::new()), None),
            (State::Escape, b'O') => (State::Ss3, None),
            (State::Escape, b']' | b'P' | b'X' | b'^' | b'_') => (State::Text, None),
            // A key with Alt.
            (State::Escape, _) => (State::Ground, None),
            (State::Csi(params), b'~') if params == PASTE_START => (State::Paste(0), None),
            (State::Csi(params), 0x40..=0x7e) => {
                let key = if params.is_empty() { arrow(byte) } else { None };
                (State::Ground, key)
            }
            (State::Csi(mut params), _) => {
                params.push(byte);
                (State::Csi(params), None)
            }
            (State::Ss3, _) => (State::Ground, arrow(byte)),
            (State::Ground, _) => {
                let key = match byte {
                    b'\r' | b'\n' => Some(Key::Enter),
                    0x03 => Some(Key::Interrupt),
                    b' '..=b'~' => Some(Key::Char(char::from(byte))),
                    _ => None,
                };
                (State::Ground, key)
            }
        };
        self.state = next;
        key
    }
}

fn arrow(byte: u8) -> Option<Key> {
    match byte {
        b'A' => Some(Key::Up),
        b'B' => Some(Key::Down),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(bytes: &[u8]) -> Vec<Key> {
        let mut decoder = Decoder::default();
        bytes
            .iter()
            .filter_map(|byte| decoder.feed(*byte))
            .collect()
    }

    #[test]
    fn finds_the_keys() {
        assert_eq!(
            keys(b"j\x1b[A\x1b[B\x1bOA\x1bOB\r\n\x03q"),
            [
                Key::Char('j'),
                Key::Up,
                Key::Down,
                Key::Up,
                Key::Down,
                Key::Enter,
                Key::Enter,
                Key::Interrupt,
                Key::Char('q'),
            ]
        );
    }

    #[test]
    fn a_reply_a_paste_and_a_key_with_a_modifier_are_no_keys() {
        for bytes in [
            // Device attributes, a mode report, the cursor, the keyboard flags.
            b"\x1b[?62;1;4c".as_slice(),
            b"\x1b[>41;354;0c",
            b"\x1b[?2026;2$y",
            b"\x1b[12;40R",
            b"\x1b[?1u",
            // The colors, with both ends, and the name of the terminal.
            b"\x1b]11;rgb:1e1e/1e1e/1e1e\x07",
            b"\x1b]10;rgb:q/t/r\x1b\\",
            b"\x1bP>|kitty(0.35.2)\x1b\\",
            // The mouse and the focus.
            b"\x1b[<35;10;20M\x1b[<0;1;1m\x1b[I\x1b[O",
            // Pasted text with a different sequence and a partial end in it.
            b"\x1b[200~q\rt\x1b[A\x1b[20\x1b\x1b[201~",
            // Alt-q, Ctrl-Up, Delete, and text that is not ASCII.
            b"\x1bq\x1b[1;5A\x1b[3~",
            "\u{fc}\u{1f600}".as_bytes(),
        ] {
            let mut bytes = bytes.to_vec();
            assert_eq!(keys(&bytes), [], "{bytes:?}");
            bytes.push(b'q');
            assert_eq!(keys(&bytes), [Key::Char('q')], "{bytes:?}");
        }
    }
}

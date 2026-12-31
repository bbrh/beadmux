//! Desktop notifications.
//!
//! macOS: `osascript` with a fixed script. The title and the body go to the
//! script as `argv` items, never into the script text. Linux and other
//! systems: `notify-send` when it is on the `PATH`. The notification program
//! runs in the background, so [`desktop`] does not wait for it.
//!
//! Without a notification program, for example in a machine without a
//! desktop, the TUI writes the sequence of [`osc9`] to its terminal.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::error::{CoreError, Result};
use crate::hidden::plain_line;

/// The longest title or body, in characters.
const MAX_CHARS: usize = 200;

/// The fixed AppleScript. `argv` is the list of the arguments after `--`.
const APPLESCRIPT: [&str; 3] = [
    "on run argv",
    "display notification (item 2 of argv) with title (item 1 of argv)",
    "end run",
];

/// The kind of system, for the choice of the notification program.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum System {
    MacOs,
    Other,
}

/// Shows a desktop notification. Pass the bead text as arguments only:
/// never put it into a script or a shell command.
pub fn desktop(title: &str, body: &str) -> Result<()> {
    let system = if cfg!(target_os = "macos") {
        System::MacOs
    } else {
        System::Other
    };
    let notify_send = find_on_path("notify-send", std::env::var_os("PATH"));
    let argv = notification_argv(system, notify_send.as_deref(), title, body).ok_or_else(|| {
        CoreError::Notify("notify-send is not on the PATH (install libnotify)".to_owned())
    })?;
    let (program, args) = argv
        .split_first()
        .ok_or_else(|| CoreError::Notify("empty command".to_owned()))?;
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|err| {
            CoreError::Notify(format!("cannot run {}: {err}", program.to_string_lossy()))
        })?;
    // A thread collects the exit status, so the caller does not wait and no
    // zombie process stays.
    std::thread::spawn(move || {
        if let Ok(status) = child.wait()
            && !status.success()
        {
            tracing::debug!(%status, "the notification program failed");
        }
    });
    Ok(())
}

/// The OSC 9 sequence that shows a notification through the terminal. OSC 9
/// has one text and no title, so the text is `<title>: <body>`.
///
/// The text has no `;`: WezTerm drops a text with a `;`, foot splits the text
/// there, and `9;4;` is the progress bar of some terminals.
///
/// With `in_tmux`, the sequence is in the passthrough sequence of tmux. An
/// outer tmux ignores OSC 9, and sends the content of a passthrough sequence
/// to its terminal only with the option `allow-passthrough`.
pub fn osc9(title: &str, body: &str, in_tmux: bool) -> String {
    let text = format!("{}: {}", clean(title), clean(body)).replace(';', ",");
    if in_tmux {
        // tmux needs each ESC of the content two times.
        format!("\x1bPtmux;\x1b\x1b]9;{text}\x07\x1b\\")
    } else {
        format!("\x1b]9;{text}\x07")
    }
}

/// The argv of the notification program. `None` when the system has no
/// known program.
fn notification_argv(
    system: System,
    notify_send: Option<&Path>,
    title: &str,
    body: &str,
) -> Option<Vec<OsString>> {
    let title = clean(title);
    let body = clean(body);
    match system {
        System::MacOs => {
            let mut argv: Vec<OsString> = vec!["osascript".into()];
            for line in APPLESCRIPT {
                argv.extend(["-e".into(), line.into()]);
            }
            argv.extend(["--".into(), title.into(), body.into()]);
            Some(argv)
        }
        System::Other => notify_send.map(|program| {
            vec![
                program.as_os_str().to_owned(),
                "--app-name=bdm".into(),
                "--".into(),
                title.into(),
                body.into(),
            ]
        }),
    }
}

/// Removes the control characters and the hidden characters
/// ([`plain_line`]), and limits the length.
fn clean(text: &str) -> String {
    let text = plain_line(text);
    let mut out: String = text.chars().take(MAX_CHARS).collect();
    if text.chars().count() > MAX_CHARS {
        out.pop();
        out.push('…');
    }
    out
}

/// Finds an executable file in the directories of `path`.
fn find_on_path(program: &str, path: Option<OsString>) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    std::env::split_paths(&path?)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(program))
        .find(|file| {
            file.metadata()
                .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(argv: &[OsString]) -> Vec<String> {
        argv.iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn macos_gives_the_text_as_arguments_after_the_script() {
        let title = "bd-1 \"waits\" & $(rm -rf ~)";
        let argv = notification_argv(System::MacOs, None, title, "-e body").unwrap();
        assert_eq!(
            strings(&argv),
            vec![
                "osascript",
                "-e",
                "on run argv",
                "-e",
                "display notification (item 2 of argv) with title (item 1 of argv)",
                "-e",
                "end run",
                "--",
                title,
                "-e body",
            ]
        );
    }

    #[test]
    fn other_systems_use_notify_send_from_the_path() {
        let program = Path::new("/usr/bin/notify-send");
        let argv = notification_argv(System::Other, Some(program), "t", "b").unwrap();
        assert_eq!(
            strings(&argv),
            vec!["/usr/bin/notify-send", "--app-name=bdm", "--", "t", "b"]
        );
        assert_eq!(notification_argv(System::Other, None, "t", "b"), None);
    }

    #[test]
    fn text_loses_control_characters_and_gets_a_limit() {
        assert_eq!(clean("a\nb\u{1b}[31mc"), "a b [31mc");
        let long = "x".repeat(MAX_CHARS + 5);
        let cleaned = clean(&long);
        assert_eq!(cleaned.chars().count(), MAX_CHARS);
        assert!(cleaned.ends_with('…'));
        assert_eq!(clean(&"y".repeat(MAX_CHARS)), "y".repeat(MAX_CHARS));
    }

    #[test]
    fn a_notification_has_no_hidden_character() {
        use crate::hidden::{NORMAL, SAMPLES};
        let program = Path::new("/usr/bin/notify-send");
        let texts = |raw: &str| {
            let send = notification_argv(System::Other, Some(program), raw, raw).unwrap();
            let mac = notification_argv(System::MacOs, None, raw, raw).unwrap();
            let mut texts = strings(&send)[3..].to_vec();
            texts.extend_from_slice(&strings(&mac)[8..]);
            (texts, osc9(raw, raw, false))
        };
        for c in SAMPLES {
            let clean = if matches!(c, '\u{2028}' | '\u{2029}') {
                "a  b"
            } else {
                "a b"
            };
            let (args, sequence) = texts(&format!("a {c}b"));
            assert_eq!(args, [clean; 4], "{c:?}");
            assert_eq!(sequence, format!("\x1b]9;{clean}: {clean}\x07"), "{c:?}");
        }
        let (args, sequence) = texts(NORMAL);
        assert_eq!(args, [NORMAL; 4]);
        assert_eq!(sequence, format!("\x1b]9;{NORMAL}: {NORMAL}\x07"));
    }

    #[test]
    fn osc9_has_the_title_and_the_body_in_one_text() {
        assert_eq!(
            osc9("bdm · demo", "bd-1 waits for input: Login", false),
            "\x1b]9;bdm · demo: bd-1 waits for input: Login\x07"
        );
        assert_eq!(
            osc9("bdm", "bd-1 waits", true),
            "\x1bPtmux;\x1b\x1b]9;bdm: bd-1 waits\x07\x1b\\"
        );
    }

    #[test]
    fn text_cannot_leave_the_osc9_sequence() {
        // BEL, ST and the 8-bit forms of ST, OSC and CSI.
        let evil = "a\x07b\x1b\\c\u{9c}d\u{9d}e\u{9b}f\x1b]52;c;eA==\x07\r\n";
        for in_tmux in [false, true] {
            let sequence = osc9(evil, evil, in_tmux);
            let (start, end) = if in_tmux {
                ("\x1bPtmux;\x1b\x1b]9;", "\x07\x1b\\")
            } else {
                ("\x1b]9;", "\x07")
            };
            let text = sequence
                .strip_prefix(start)
                .and_then(|rest| rest.strip_suffix(end))
                .unwrap();
            assert!(!text.contains(char::is_control), "{text:?}");
            assert!(!text.contains(';'), "{text:?}");
        }
        let long = osc9(&"x".repeat(900), &"y".repeat(900), false);
        assert!(long.chars().count() < 2 * MAX_CHARS + 10);
    }

    #[test]
    fn osc9_text_is_not_a_progress_bar() {
        assert_eq!(osc9("4;1;50", "x", false), "\x1b]9;4,1,50: x\x07");
    }

    #[test]
    fn find_on_path_needs_an_executable_file() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("notify-send");
        std::fs::write(&file, "#!/bin/sh\n").unwrap();
        let path = Some(OsString::from(format!("relative:{}", dir.path().display())));
        assert_eq!(find_on_path("notify-send", path.clone()), None);
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(find_on_path("notify-send", path), Some(file));
        assert_eq!(find_on_path("notify-send", None), None);
    }
}

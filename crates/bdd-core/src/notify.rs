//! Desktop notifications.
//!
//! macOS: `osascript` with a fixed script. The title and the body go to the
//! script as `argv` items, never into the script text. Linux and other
//! systems: `notify-send` when it is on the `PATH`. The notification program
//! runs in the background, so [`desktop`] does not wait for it.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::error::{CoreError, Result};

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
                "--app-name=bdd".into(),
                "--".into(),
                title.into(),
                body.into(),
            ]
        }),
    }
}

/// Removes control characters and limits the length.
fn clean(text: &str) -> String {
    let mut out: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(MAX_CHARS)
        .collect();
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
            vec!["/usr/bin/notify-send", "--app-name=bdd", "--", "t", "b"]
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

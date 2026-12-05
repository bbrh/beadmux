//! The copy of the selected text to the system clipboard (ARCHITECTURE
//! 9.9). bdm gives the text to a clipboard program of the system. When no
//! program works, bdm sends the OSC 52 sequence, and the terminal sets its
//! clipboard. In an SSH session, bdm sends only the sequence, because a
//! program would set the clipboard of the remote machine.

use std::process::Stdio;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use tokio::io::AsyncWriteExt as _;

/// The longest wait for a clipboard program.
const PROGRAM_TIMEOUT: Duration = Duration::from_secs(2);

/// The clipboard programs to try, in order. Each program reads the text
/// from stdin. `set` tells if an environment variable has a value.
fn programs(macos: bool, set: impl Fn(&str) -> bool) -> Vec<&'static [&'static str]> {
    if set("SSH_CONNECTION") || set("SSH_TTY") {
        return Vec::new();
    }
    if macos {
        return vec![&["pbcopy"]];
    }
    let mut list: Vec<&'static [&'static str]> = Vec::new();
    if set("WAYLAND_DISPLAY") {
        list.push(&["wl-copy"]);
    }
    if set("DISPLAY") {
        list.push(&["xclip", "-selection", "clipboard"]);
        list.push(&["xsel", "--clipboard", "--input"]);
    }
    list
}

/// Gives `text` to the first clipboard program that works. Returns the
/// name of that program, or the errors of all programs. The list of errors
/// is empty when the system has no program to try.
pub async fn to_program(text: &str) -> Result<&'static str, Vec<String>> {
    let set = |name: &str| std::env::var_os(name).is_some_and(|value| !value.is_empty());
    let mut errors = Vec::new();
    for argv in programs(cfg!(target_os = "macos"), set) {
        match run(argv, text).await {
            Ok(()) => return Ok(argv[0]),
            Err(e) => errors.push(format!("{}: {e}", argv[0])),
        }
    }
    Err(errors)
}

/// Runs a clipboard program with `text` on stdin.
async fn run(argv: &[&str], text: &str) -> Result<(), String> {
    let (program, args) = argv.split_first().ok_or("no program")?;
    let mut child = tokio::process::Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| e.to_string())?;
    let job = async {
        // The program reads to the end of stdin: drop the pipe to close it.
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(text.as_bytes()).await?;
        }
        child.wait().await
    };
    match tokio::time::timeout(PROGRAM_TIMEOUT, job).await {
        Err(_) => Err(format!(
            "the program did not stop in {}s",
            PROGRAM_TIMEOUT.as_secs()
        )),
        Ok(Err(e)) => Err(e.to_string()),
        Ok(Ok(status)) if status.success() => Ok(()),
        Ok(Ok(status)) => Err(status.to_string()),
    }
}

/// The OSC 52 sequence that sets the clipboard of the terminal to `text`.
pub fn osc52(text: &str) -> String {
    format!("\x1b]52;c;{}\x07", STANDARD.encode(text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_programs_follow_the_system_and_the_display() {
        let env = |names: &'static [&'static str]| move |name: &str| names.contains(&name);
        let pbcopy: &[&str] = &["pbcopy"];
        let wayland: &[&str] = &["wl-copy"];
        let xclip: &[&str] = &["xclip", "-selection", "clipboard"];
        let xsel: &[&str] = &["xsel", "--clipboard", "--input"];
        assert_eq!(programs(true, env(&["DISPLAY"])), [pbcopy]);
        assert_eq!(programs(false, env(&[])), Vec::<&[&str]>::new());
        assert_eq!(programs(false, env(&["WAYLAND_DISPLAY"])), [wayland]);
        assert_eq!(programs(false, env(&["DISPLAY"])), [xclip, xsel]);
        assert_eq!(
            programs(false, env(&["DISPLAY", "WAYLAND_DISPLAY"])),
            [wayland, xclip, xsel]
        );
        let ssh: [&'static [&'static str]; 2] =
            [&["SSH_CONNECTION", "DISPLAY"], &["SSH_TTY", "DISPLAY"]];
        for names in ssh {
            assert!(programs(true, env(names)).is_empty(), "{names:?}");
            assert!(programs(false, env(names)).is_empty(), "{names:?}");
        }
    }

    #[tokio::test]
    async fn a_program_gets_the_text_on_stdin() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("clipboard");
        let path = file.to_str().unwrap();
        run(&["tee", path], "one\ntwo ünï").await.unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "one\ntwo ünï");
        assert!(run(&["false"], "x").await.is_err());
        assert!(run(&["bdm-test-no-such-program"], "x").await.is_err());
        assert!(run(&[], "x").await.is_err());
    }

    #[test]
    fn osc52_encodes_the_text_in_base64() {
        assert_eq!(osc52("hi\n"), "\x1b]52;c;aGkK\x07");
        assert_eq!(osc52(""), "\x1b]52;c;\x07");
    }
}

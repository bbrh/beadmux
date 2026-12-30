//! `bdm status-line` (ARCHITECTURE 8.35) with the real binary and fake status
//! line commands of the user.

use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Output, Stdio};

/// Runs `bdm status-line` as Claude Code does.
fn run(data: &Path, command: Option<&str>, input: &[u8]) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_bdm"));
    child
        .arg("status-line")
        .env("BDM_DATA_DIR", data)
        .env("BDM_CONFIG_DIR", data.join("config"))
        .env("COLUMNS", "77")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(command) = command {
        child.args(["--command", command]);
    }
    let mut child = child.spawn().expect("run bdm status-line");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(input)
        .expect("write the input");
    child.wait_with_output().expect("the output")
}

fn input(api_ms: u32) -> Vec<u8> {
    let text = include_str!("../../beadmux-core/tests/fixtures/capacity/claude.json");
    text.replace("2300", &api_ms.to_string()).into_bytes()
}

#[test]
fn the_command_of_the_user_gets_the_same_input_and_its_result_stays() {
    let dir = tempfile::tempdir().expect("temporary directory");
    let command = "cat; printf ' %s' \"$COLUMNS\"; echo error >&2; exit 7";
    // The second input does not fit into a pipe.
    let mut large = input(2);
    large.extend(std::iter::repeat_n(b' ', 300_000));
    for (n, input) in [input(1), large, b"not json".to_vec()].iter().enumerate() {
        let output = run(dir.path(), Some(command), input);
        assert_eq!(output.status.code(), Some(7));
        assert_eq!(output.stderr, b"error\n");
        let expected = [input.as_slice(), b" 77"].concat();
        assert!(output.stdout == expected, "input {n}");
    }
    let cache = std::fs::read_to_string(dir.path().join("capacity/claude.json")).expect("cache");
    assert!(cache.contains("23.5") && cache.contains("41.2"), "{cache}");
    assert!(!cache.contains("transcript"), "{cache}");
}

#[test]
fn without_a_command_of_the_user_the_line_is_empty() {
    let dir = tempfile::tempdir().expect("temporary directory");
    let output = run(dir.path(), None, &input(1));
    assert!(output.status.success());
    assert!(output.stdout.is_empty() && output.stderr.is_empty());
    assert!(
        dir.path()
            .join("capacity-work/claude-sessions.json")
            .exists()
    );
}

#[test]
fn a_failed_record_does_not_change_the_status_line() {
    let dir = tempfile::tempdir().expect("temporary directory");
    // `bdm` cannot make its directories below a file.
    let data = dir.path().join("file");
    std::fs::write(&data, "").expect("file");
    let output = run(&data, Some("echo line"), &input(1));
    assert!(output.status.success());
    assert_eq!(output.stdout, b"line\n");
    assert!(output.stderr.is_empty(), "{output:?}");
}

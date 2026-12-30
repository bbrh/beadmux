//! The binary from an unrelated directory, without tools on `PATH`.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use tempfile::TempDir;

/// Runs `bdm-bridge` in the empty directory `home`, which is also the home
/// directory and the only entry of `PATH`.
fn bridge(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_bdm-bridge"))
        .args(args)
        .current_dir(home)
        .env_clear()
        .env("HOME", home)
        .env("PATH", home)
        .output()
        .expect("start bdm-bridge")
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("UTF-8")
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).expect("UTF-8")
}

#[test]
fn help_needs_no_tools_and_no_configuration() {
    let home = TempDir::new().unwrap();
    let output = bridge(home.path(), &["--help"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(stdout(&output).contains("--config <FILE>"));
}

#[test]
fn keeps_the_guest_path_and_does_not_need_it_on_the_host() {
    let home = TempDir::new().unwrap();
    fs::write(
        home.path().join("bridge.toml"),
        "[targets.api]\ntransport = \"orb\"\nmachine = \"bdd\"\ndirectory = \"~/my src/api\"\n",
    )
    .unwrap();
    let output = bridge(home.path(), &["--config", "bridge.toml"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stdout(&output), "api\torb\tbdd\t~/my src/api\n");
}

#[test]
fn names_the_default_file_when_it_is_absent() {
    let home = TempDir::new().unwrap();
    let output = bridge(home.path(), &[]);
    assert_eq!(output.status.code(), Some(1));
    let err = stderr(&output);
    assert!(err.contains("bdm-bridge/config.toml"), "{err}");
    assert!(err.contains(&home.path().display().to_string()), "{err}");
}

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
fn a_good_configuration_without_a_terminal_is_an_error() {
    let home = TempDir::new().unwrap();
    fs::write(
        home.path().join("bridge.toml"),
        "[targets.api]\ntransport = \"orb\"\nmachine = \"bdd\"\ndirectory = \"~/my src/api\"\n",
    )
    .unwrap();
    let output = bridge(home.path(), &["--config", "bridge.toml"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(stdout(&output), "");
    let err = stderr(&output);
    assert!(err.contains("needs a terminal"), "{err}");
}

#[test]
fn names_the_default_file_when_it_is_absent() {
    let home = TempDir::new().unwrap();
    let output = bridge(home.path(), &[]);
    assert_eq!(output.status.code(), Some(1));
    let err = stderr(&output);
    assert!(err.contains("bdm-bridge/config.toml"), "{err}");
    assert!(err.contains(&home.path().display().to_string()), "{err}");
    assert!(err.contains("[targets.my-project]"), "{err}");
}

#[test]
fn the_option_replaces_the_file_of_the_variable() {
    let home = TempDir::new().unwrap();
    let run = |args: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_bdm-bridge"))
            .args(args)
            .current_dir(home.path())
            .env_clear()
            .env("HOME", home.path())
            .env("BDM_BRIDGE_CONFIG", "variable.toml")
            .output()
            .expect("start bdm-bridge");
        stderr(&output)
    };
    let err = run(&[]);
    assert!(err.contains("no configuration file variable.toml"), "{err}");
    let err = run(&["--config", "option.toml"]);
    assert!(err.contains("no configuration file option.toml"), "{err}");
}

/// The example in the message is a good configuration.
#[test]
fn a_file_without_targets_gives_an_example_that_works() {
    let home = TempDir::new().unwrap();
    let path = home.path().join("bridge.toml");
    fs::write(&path, "").unwrap();
    let output = bridge(home.path(), &["--config", "bridge.toml"]);
    let err = stderr(&output);
    let (message, example) = err.split_once("\n\n").expect("an example");
    assert!(message.contains("no targets in bridge.toml"), "{err}");
    fs::write(&path, example).unwrap();
    let targets = beadmux_bridge::config::load(&path).expect("a good example");
    assert_eq!(targets.len(), 1);
}

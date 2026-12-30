//! `bdm capacity` (ARCHITECTURE 8.35) with the real binary, stored limits and
//! fake programs. The count of the agents in a project is in `queue.rs`.

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use chrono::{SecondsFormat, TimeDelta, Utc};
use serde_json::{Value, json};

struct Fixture {
    _dir: tempfile::TempDir,
    base: PathBuf,
}

impl Fixture {
    /// Stored limits of the two providers, and programs that only write their
    /// name to the file `ran`.
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("temporary directory");
        let base = std::fs::canonicalize(dir.path()).expect("canonical path");
        for name in ["empty", "config", "bin", "data/capacity"] {
            std::fs::create_dir_all(base.join(name)).expect("directory");
        }
        let fx = Self { _dir: dir, base };
        for (name, text) in [
            ("claude", include_str!("fixtures/capacity/claude.json")),
            ("codex", include_str!("fixtures/capacity/codex.json")),
        ] {
            std::fs::write(fx.stored(name), with_times(text)).expect("stored limits");
        }
        for name in ["bd", "tmux", "codex", "claude"] {
            let ran = fx.base.join("ran");
            let script = format!("#!/bin/sh\necho {name} >> '{}'\nexit 3\n", ran.display());
            beadmux_testutil::write_executable(fx.base.join("bin").join(name), &script);
        }
        fx
    }

    fn stored(&self, provider: &str) -> PathBuf {
        self.base.join(format!("data/capacity/{provider}.json"))
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_bdm"))
            .arg("capacity")
            .args(args)
            .current_dir(self.base.join("empty"))
            .env_clear()
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", self.base.join("bin").display()),
            )
            .env("HOME", self.base.join("home"))
            .env("BDM_DATA_DIR", self.base.join("data"))
            .env("BDM_CONFIG_DIR", self.base.join("config"))
            .env("SECRET_FOR_TEST", "do-not-show")
            .output()
            .expect("bdm capacity")
    }

    fn ok(&self, args: &[&str]) -> String {
        let output = self.run(args);
        assert!(output.status.success(), "{output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
        let text = String::from_utf8(output.stdout).expect("UTF-8");
        assert!(!text.contains("do-not-show"), "{text}");
        text
    }

    fn json(&self, args: &[&str]) -> Value {
        serde_json::from_str(&self.ok(args)).expect("one JSON value")
    }

    fn ran(&self) -> Vec<String> {
        let text = std::fs::read_to_string(self.base.join("ran")).unwrap_or_default();
        text.lines().map(str::to_owned).collect()
    }
}

/// `@<seconds>@` is a time relative to now.
fn with_times(text: &str) -> String {
    let part = |(n, part): (usize, &str)| match part.parse() {
        Ok(seconds) if n % 2 == 1 => {
            (Utc::now() + TimeDelta::seconds(seconds)).to_rfc3339_opts(SecondsFormat::Secs, true)
        }
        _ => part.to_owned(),
    };
    text.split('@').enumerate().map(part).collect()
}

fn set_mode(path: &Path, mode: u32) {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("mode");
}

#[test]
fn the_stored_limits_show_without_a_project_and_without_a_probe() {
    let fx = Fixture::new();
    let json = fx.json(&["--json", "--cached"]);
    assert_eq!(json["version"], 1);
    assert_eq!(json["workers"], Value::Null);
    let missing = json!([{
        "metric": "workers",
        "code": "no_project",
        "reason": "bdm found no beads workspace here",
    }]);
    assert_eq!(json["unavailable"], missing);
    let limits = |provider: usize| &json["providers"][provider]["sample"]["limits"];
    let windows = &limits(0)[0]["windows"];
    assert_eq!(
        (&windows[0]["state"], &windows[0]["remaining_percent"]),
        (&json!("reset"), &Value::Null)
    );
    assert_eq!(
        (&windows[1]["state"], &windows[1]["remaining_percent"]),
        (&json!("current"), &json!(58.75))
    );
    assert_eq!(json["providers"][1]["problem"]["code"], "timed_out");
    assert_eq!(
        (
            &limits(1)[0]["exhausted"],
            &limits(1)[0]["reported_reached"]
        ),
        (&json!(true), &json!(false))
    );
    let text = fx.ok(&["--cached"]);
    for part in [
        "5-hour window: RESET 10m ago",
        "7-day window: current, 2m old: 41.3% used, 58.7% left",
        "without new values: the agent program did not answer in time",
        "limit Small model (codex_small): LIMIT REACHED",
        "not known: bdm found no beads workspace here",
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }
    assert!(!fx.ran().contains(&"codex".to_owned()));
}

#[test]
fn a_provider_that_fails_does_not_hide_the_other_one() {
    let fx = Fixture::new();
    let before = std::fs::read_to_string(fx.stored("claude")).expect("stored limits");
    let json = fx.json(&["--json"]);
    let codex = &json["providers"][1];
    assert_eq!(codex["problem"]["code"], "tool_error");
    // The last values stay.
    assert_eq!(codex["sample"]["limits"][0]["windows"][1]["state"], "stale");
    let window = &json["providers"][0]["sample"]["limits"][0]["windows"][1];
    assert_eq!(window["state"], "current");
    let probes = || fx.ran().iter().filter(|name| *name == "codex").count();
    assert_eq!(probes(), 1);
    // The next question comes at the earliest after 1 minute.
    fx.json(&["--json"]);
    assert_eq!(probes(), 1);
    let after = std::fs::read_to_string(fx.stored("claude")).expect("stored limits");
    assert_eq!(after, before);
    assert!(!fx.base.join("home").exists(), "no user setting changes");
}

/// As in the sandbox of an agent.
#[test]
fn with_read_access_only_the_stored_limits_show_and_no_program_runs() {
    let fx = Fixture::new();
    let dir = fx.base.join("data/capacity");
    set_mode(&dir, 0o500);
    let json = fx.json(&["--json"]);
    let text = fx.ok(&[]);
    set_mode(&dir, 0o700);
    assert_eq!(json["unavailable"][0]["code"], "no_access");
    assert_eq!(json["providers"][1]["problem"]["code"], "timed_out");
    assert!(text.contains("58.7% left"), "{text}");
    assert_eq!(fx.ran(), Vec::<String>::new());
    assert!(!fx.base.join("data/capacity-work").exists());
}

#[test]
fn a_configuration_that_is_not_valid_is_an_error() {
    let fx = Fixture::new();
    std::fs::write(fx.base.join("config/config.toml"), "[agent").expect("config");
    let output = fx.run(&["--json"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty() && !output.stderr.is_empty());
}

//! `bdm resources` (ARCHITECTURE 8.32) with the real binary: a read-only
//! sample of the machine that runs the tests.

use std::process::{Command, Output};

/// Runs `bdm resources` in an empty directory, without a `PATH`: a call of
/// `bd`, tmux or another program fails.
fn run(args: &[&str]) -> Output {
    let dir = tempfile::tempdir().expect("temporary directory");
    let home = dir.path().join("home");
    let output = Command::new(env!("CARGO_BIN_EXE_bdm"))
        .arg("resources")
        .args(args)
        .current_dir(dir.path())
        .env_clear()
        .env("HOME", &home)
        .env("SECRET_FOR_TEST", "do-not-show")
        .output()
        .expect("bdm resources");
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    // No log and no data directory.
    assert!(!home.exists());
    output
}

#[test]
fn a_live_sample_needs_no_workspace() {
    let output = run(&["--json"]);
    let text = String::from_utf8(output.stdout).expect("UTF-8");
    assert!(!text.contains("do-not-show"), "{text}");
    let json: serde_json::Value = serde_json::from_str(&text).expect("JSON");
    assert_eq!(json["version"], 1);
    assert!(json["disk"]["total_bytes"].as_u64() > Some(0), "{text}");
    assert!(json["disk"]["quota_bytes"].is_null());
    assert!(json["cpu"]["allowance"]["cpus"].as_f64() > Some(0.0));
    let linux = cfg!(target_os = "linux");
    assert_eq!(json["memory"].is_object(), linux, "{text}");
    assert_eq!(json["cpu"]["load"].is_object(), linux, "{text}");
    if linux {
        let memory = &json["memory"];
        let limit = memory["effective_limit"]["bytes"].as_u64().expect("limit");
        assert!(memory["headroom_bytes"].as_u64().expect("headroom") <= limit);
    }
}

#[test]
fn the_text_names_each_unavailable_metric_of_the_json() {
    let json: serde_json::Value = serde_json::from_slice(&run(&["--json"]).stdout).expect("JSON");
    let text = String::from_utf8(run(&[]).stdout).expect("UTF-8");
    for missing in json["unavailable"].as_array().expect("array") {
        let metric = missing["metric"].as_str().expect("metric");
        let reason = missing["reason"].as_str().expect("reason");
        assert!(text.contains(&format!("- {metric}: {reason}\n")), "{text}");
    }
}

use std::fs;
use std::path::PathBuf;

use beadmux_bridge::config::{ConfigError, Target, TransportKind, load};

const PARENT_EXAMPLE: &str = r#"
[targets.beadmux]
transport = "orb"
machine = "bdd"
directory = "~/src/beadmux"

[targets.api]
transport = "ssh"
machine = "devbox"
directory = "/srv/projects/api"
"#;

fn load_text(text: &str) -> Result<Vec<Target>, ConfigError> {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("config.toml");
    fs::write(&path, text).expect("write the file");
    load(&path)
}

fn target(machine: &str, directory: &str) -> String {
    format!("[targets.a]\ntransport = \"ssh\"\nmachine = {machine:?}\ndirectory = {directory:?}\n")
}

/// The message of a configuration that the loader must reject.
fn parse_error(text: &str) -> String {
    match load_text(text) {
        Err(err @ ConfigError::Parse { .. }) => err.to_string(),
        other => panic!("no parse error for {text}: {other:?}"),
    }
}

#[test]
fn loads_the_targets_of_both_transports() {
    let targets = load_text(PARENT_EXAMPLE).unwrap();
    let rows: Vec<_> = targets
        .iter()
        .map(|t| {
            (
                t.name.as_str(),
                t.transport,
                t.machine.as_str(),
                t.directory.as_str(),
            )
        })
        .collect();
    assert_eq!(
        rows,
        [
            ("api", TransportKind::Ssh, "devbox", "/srv/projects/api"),
            ("beadmux", TransportKind::Orb, "bdd", "~/src/beadmux"),
        ]
    );
}

#[test]
fn keeps_two_directories_on_one_machine_as_two_targets() {
    let targets = load_text(
        r#"
[targets.one]
transport = "orb"
machine = "shared"
directory = "~/src/one"
[targets.two]
transport = "orb"
machine = "shared"
directory = "~/src/two"
"#,
    )
    .unwrap();
    assert_eq!(targets.len(), 2);
    assert_eq!(targets[0].machine, targets[1].machine);
    assert_ne!(targets[0].name, targets[1].name);
    assert_ne!(targets[0].directory, targets[1].directory);
}

#[test]
fn an_absent_file_is_missing() {
    let path = PathBuf::from("/nonexistent/bridge.toml");
    let err = load(&path).unwrap_err();
    assert!(matches!(&err, ConfigError::Missing(p) if *p == path));
    assert!(err.to_string().contains("/nonexistent/bridge.toml"));
}

#[test]
fn a_file_without_targets_is_an_error() {
    for text in ["", "# only a comment\n", "[targets]\n"] {
        let err = load_text(text).unwrap_err();
        assert!(matches!(err, ConfigError::NoTargets(_)), "{text}: {err}");
    }
}

#[test]
fn rejects_duplicate_names() {
    let one = target("devbox", "/srv/a");
    let err = parse_error(&format!("{one}{one}"));
    assert!(err.contains("duplicate key"), "{err}");
}

#[test]
fn rejects_an_unknown_transport() {
    let err = parse_error(&PARENT_EXAMPLE.replace("\"orb\"", "\"docker\""));
    assert!(err.contains("docker"), "{err}");
    assert!(err.contains("`orb`") && err.contains("`ssh`"), "{err}");
}

#[test]
fn names_a_missing_value() {
    for key in ["transport", "machine", "directory"] {
        let text: String = target("devbox", "/srv/a")
            .lines()
            .filter(|line| !line.starts_with(key))
            .map(|line| format!("{line}\n"))
            .collect();
        let err = parse_error(&text);
        assert!(err.contains(&format!("missing field `{key}`")), "{err}");
    }
}

#[test]
fn rejects_an_unknown_key() {
    let err = parse_error(&format!("{}command = \"rm\"\n", target("devbox", "/srv/a")));
    assert!(err.contains("unknown field `command`"), "{err}");
    let err = parse_error("[target.a]\n");
    assert!(err.contains("unknown field `target`"), "{err}");
}

#[test]
fn rejects_bad_machine_names() {
    for machine in [
        "",
        "-oProxyCommand=id",
        "--help",
        "two words",
        "a;b",
        "$(id)",
        "a\nb",
        "user@host",
    ] {
        let err = parse_error(&target(machine, "/srv/a"));
        assert!(err.contains("bad machine name"), "{machine:?}: {err}");
    }
}

#[test]
fn rejects_bad_directories() {
    for directory in [
        "", "src/a", "./a", "~", "~other/a", "$HOME/a", " /a", "/a\nb", "/a\tb",
    ] {
        let err = parse_error(&target("devbox", directory));
        assert!(err.contains("bad directory"), "{directory:?}: {err}");
    }
}

#[test]
fn rejects_bad_target_names() {
    for name in [r#""""#, r#"" a""#, r#""a\u001b[2J""#] {
        let text = target("devbox", "/srv/a").replace("targets.a", &format!("targets.{name}"));
        let err = parse_error(&text);
        assert!(err.contains("bad target name"), "{name}: {err}");
    }
}

#[test]
fn keeps_the_directory_literal() {
    for directory in [
        "~/my projects/api  v2",
        "/srv/it's \"here\"/$(id)/`x`/$HOME/*",
        "~/a/../b/",
    ] {
        let targets = load_text(&target("devbox", directory)).unwrap();
        assert_eq!(targets[0].directory.as_str(), directory);
    }
}

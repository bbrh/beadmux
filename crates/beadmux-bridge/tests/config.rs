use std::fs;
use std::path::PathBuf;

use beadmux_bridge::config::{AccountName, ConfigError, Provider, Target, TransportKind, load};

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

/// The error for `text`. A failure names the line of the caller and prints no
/// part of the configuration.
#[track_caller]
fn load_error(text: &str) -> ConfigError {
    match load_text(text) {
        Err(err) => err,
        Ok(_) => panic!("the loader accepted the configuration"),
    }
}

/// The message of a configuration that the loader must reject. A
/// failure is as in [`load_error`].
#[track_caller]
fn parse_error(text: &str) -> String {
    match load_error(text) {
        err @ ConfigError::Parse { .. } => err.to_string(),
        _ => panic!("the error is not a parse error"),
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
    let Err(err) = load(&path) else {
        panic!("the file is absent");
    };
    assert!(matches!(&err, ConfigError::Missing(p) if *p == path));
    assert!(err.to_string().contains("/nonexistent/bridge.toml"));
}

#[test]
fn a_file_without_targets_is_an_error() {
    for text in ["", "# only a comment\n", "[targets]\n"] {
        let err = load_error(text);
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

/// Two targets on the machine `one` and one on `two`.
const MACHINES: &str = r#"
targets.a = { transport = "orb", machine = "one", directory = "/a" }
targets.b = { transport = "orb", machine = "one", directory = "/b" }
targets.c = { transport = "ssh", machine = "two", directory = "/c" }
"#;

#[test]
fn an_account_is_for_all_targets_of_its_machines() {
    let Ok(targets) = load_text(&format!(
        "{MACHINES}\n[accounts.claude.home]\ntargets = [\"a\", \"c\"]\n\
         [accounts.codex.home]\ntargets = [\"b\", \"a\"]\n"
    )) else {
        panic!("the loader rejected the accounts");
    };
    let accounts = |provider| -> Vec<_> {
        let names = targets.iter().map(|target| target.accounts.get(provider));
        names.map(|name| name.map(AccountName::as_str)).collect()
    };
    let home = Some("home");
    // `assert!` does not print the accounts.
    assert!(accounts(Provider::Claude) == [home, home, home]);
    assert!(accounts(Provider::Codex) == [home, home, None]);
}

#[test]
fn rejects_an_account_that_does_not_agree_with_the_targets() {
    // The text of an error can have a line of the table, so a failure tells
    // only the message that the case expects.
    for (accounts, message) in [
        (
            "[accounts.claude.x]\ntargets = [\"absent\"]",
            "the claude account x has the target absent, which is not in [targets]",
        ),
        (
            "[accounts.codex]\nx.targets = [\"a\"]\ny.targets = [\"b\"]",
            "the machine orb one is in the codex accounts x and y",
        ),
    ] {
        let result = load_text(&format!("{MACHINES}{accounts}"));
        let Err(err @ ConfigError::Account { .. }) = result else {
            panic!("no account error, expected: {message}");
        };
        assert!(err.to_string().contains(message), "expected: {message}");
    }
    for (accounts, message) in [
        (
            "[accounts.other.x]\ntargets = []",
            "unknown variant `other`",
        ),
        (
            "[accounts.claude.x]\nemail = \"x\"",
            "unknown field `email`",
        ),
        ("[accounts.claude.\" x\"]\ntargets = []", "bad account name"),
    ] {
        let result = load_text(&format!("{MACHINES}{accounts}"));
        let Err(err @ ConfigError::Parse { .. }) = result else {
            panic!("no parse error, expected: {message}");
        };
        assert!(err.to_string().contains(message), "expected: {message}");
    }
}

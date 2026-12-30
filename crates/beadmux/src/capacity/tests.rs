use std::collections::BTreeMap;

use beadmux_core::resources::time_text;

use super::*;

pub(crate) const CLAUDE: &str = include_str!("../../tests/fixtures/capacity/claude.json");
pub(crate) const CODEX: &str = include_str!("../../tests/fixtures/capacity/codex.json");
const NO_LOGIN: &str = r#"{"format": 1, "checked_at": "@-60@", "problem": "not_logged_in",
    "sample": null}"#;

pub(crate) fn now() -> DateTime<Utc> {
    DateTime::from_timestamp(1_798_626_000, 0).unwrap()
}

/// `@<seconds>@` is a time relative to `now`.
fn with_times(text: &str) -> String {
    let part = |(n, part): (usize, &str)| match part.parse() {
        Ok(seconds) if n % 2 == 1 => time_text(&(now() + TimeDelta::seconds(seconds))),
        _ => part.to_owned(),
    };
    text.split('@').enumerate().map(part).collect()
}

fn count(used: usize, starting: usize, by_agent: &[(&str, usize)]) -> WorkerCount {
    let by_agent = by_agent.iter().map(|(id, n)| ((*id).to_owned(), *n));
    WorkerCount {
        used,
        starting,
        by_agent: by_agent.collect::<BTreeMap<_, _>>(),
    }
}

/// The report of the stored files. An empty text gives no file.
pub(crate) fn report(claude: &str, codex: &str, workers: Result<Workers, Reason>) -> Report {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::new(dir.path().join("config"), dir.path().join("data"));
    std::fs::create_dir_all(paths.capacity_dir()).unwrap();
    for (id, text) in [("claude", claude), ("codex", codex)] {
        if !text.is_empty() {
            std::fs::write(paths.capacity_file(id), with_times(text)).unwrap();
        }
    }
    Report::read(&paths, workers, now())
}

fn text_of(report: &Report) -> String {
    plain_text(&view(report))
}

pub(crate) fn full() -> Report {
    let workers = Workers {
        project: count(3, 1, &[("claude", 2)]),
        machine: count(5, 1, &[("claude", 3), ("codex", 1)]),
    };
    report(CLAUDE, CODEX, Ok(workers))
}

/// No data of Claude Code, and no login of Codex.
pub(crate) fn empty() -> Report {
    report("", NO_LOGIN, Err(Reason::NoProject))
}

#[test]
fn the_text_names_each_state() {
    insta::assert_snapshot!(text_of(&full()));
    insta::assert_snapshot!(text_of(&empty()));
}

#[test]
fn one_provider_can_fail_while_the_other_one_shows() {
    let undated = CLAUDE.replace(
        r#""kind": "seven_day","#,
        r#""kind": "seven_day", "undated": true,"#,
    );
    let text = text_of(&report(&undated, "not json", Err(Reason::NoAccess)));
    for part in [
        "7-day window: AGE NOT KNOWN, can be old: 41.3% used, 58.7% left, resets in 4d",
        "no values: bdm cannot read its stored limits (never read)",
        "not known: bdm cannot write its data directory here",
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }
}

#[test]
fn an_exhausted_or_missing_value_never_looks_like_capacity() {
    let workers = || Err(Reason::NoTmux);
    // Codex permits no more use, also when its windows have a part left.
    let blocked = CODEX
        .replace(
            r#""ordinary_usage_allowed": true"#,
            r#""ordinary_usage_allowed": false"#,
        )
        .replace("100.0", "99.96");
    let text = text_of(&report("", &blocked, workers()));
    assert!(text.contains("LIMIT REACHED: the provider permits no more use of the plan"));
    assert!(
        text.contains("STALE, 2h5m old: 100% used, 0% left"),
        "{text}"
    );
    // Claude Code gave only one of its windows.
    let one = CLAUDE.replace("five_hour", "spend");
    let one = one.replace("-600", "600").replace("-7200", "-60");
    let text = text_of(&report(&one, "", workers()));
    assert!(
        text.contains("spend limit: current, 1m old: 90% used, 10% left"),
        "{text}"
    );
    assert!(
        text.contains("5-hour window: MISSING, the provider"),
        "{text}"
    );
}

#[test]
fn a_name_of_a_provider_cannot_change_the_terminal() {
    let codex = CODEX.replace("Small model", "a\\u001b[31m\\nb");
    let text = text_of(&report("", &codex, Err(Reason::NoTmux)));
    assert!(
        !text.contains('\u{1b}') && text.contains("(codex_small)"),
        "{text}"
    );
}

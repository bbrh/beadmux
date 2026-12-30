//! The counts from the JSON of `bdm ls --json`. The fixture has the fields of
//! `JsonRow` in `crates/beadmux/src/cli/ls.rs`.

use beadmux_bridge::summary::{AgentCounts, InvalidReply};

const LS: &str = include_str!("fixtures/ls.json");

#[test]
fn each_live_state_has_its_count() {
    assert_eq!(
        AgentCounts::parse(LS.as_bytes()),
        Ok(AgentCounts {
            waiting: 3,
            running: 2,
            starting: 1,
            idle: 4,
            unknown: 1,
        })
    );
}

#[test]
fn a_new_state_and_new_fields_are_accepted() {
    let reply = br#"[
        {"status": "paused", "session": "bdm-a", "usage": {"tokens": [1, 2]}},
        {"status": "idle", "status_text": "waiting"}
    ]"#;
    assert_eq!(
        AgentCounts::parse(reply),
        Ok(AgentCounts {
            idle: 1,
            unknown: 1,
            ..AgentCounts::default()
        })
    );
}

#[test]
fn no_live_sessions_is_a_good_reply() {
    for reply in ["[]\n", r#"[{"status": "exited", "exit_code": 1}]"#] {
        assert_eq!(
            AgentCounts::parse(reply.as_bytes()),
            Ok(AgentCounts::default())
        );
    }
}

#[test]
fn a_malformed_reply_is_an_error() {
    let cut = &LS[..LS.len() / 2];
    let noise = format!("Welcome to the VM\n{LS}");
    let twice = format!("{LS}{LS}");
    for reply in [
        "",
        "null",
        "{}",
        "No agent sessions.\n",
        r#"[{"session": "bdm-a"}]"#,
        r#"[{"status": null}]"#,
        r#"[{"status": 3}]"#,
        cut,
        &noise,
        &twice,
    ] {
        assert_eq!(
            AgentCounts::parse(reply.as_bytes()),
            Err(InvalidReply::Agents),
            "{reply}"
        );
    }
    assert_eq!(AgentCounts::parse(b"[\xff]"), Err(InvalidReply::Agents));
}

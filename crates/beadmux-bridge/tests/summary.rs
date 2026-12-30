//! The counts from the JSON of `bdm ls --json`. The fixture has the fields of
//! `JsonRow` in `crates/beadmux/src/cli/ls.rs`.

use beadmux_bridge::summary::{AgentCounts, Agents, InvalidReply};

const LS: &str = include_str!("fixtures/ls.json");

#[test]
fn each_live_state_has_its_count() {
    assert_eq!(
        Agents::parse(LS.as_bytes()),
        Ok(Agents {
            project: AgentCounts {
                idle: 1,
                ..AgentCounts::default()
            },
            beads: AgentCounts {
                waiting: 3,
                running: 2,
                starting: 1,
                idle: 3,
                unknown: 1,
            },
            reviews: AgentCounts::default(),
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
        Agents::parse(reply),
        Ok(Agents {
            beads: AgentCounts {
                idle: 1,
                unknown: 1,
                ..AgentCounts::default()
            },
            ..Agents::default()
        })
    );
}

/// The kind of one session with these fields: project, bead or review.
fn kind(fields: &str) -> [usize; 3] {
    let reply = format!(r#"[{{"status": "idle"{fields}}}]"#);
    let agents = Agents::parse(reply.as_bytes()).expect("a good reply");
    assert_eq!(agents.all().idle, 1);
    assert_eq!(agents.workers().idle, 1 - agents.project.idle);
    [agents.project, agents.beads, agents.reviews].map(|counts| counts.idle)
}

#[test]
fn a_project_session_has_no_bead_and_no_review() {
    let (project, bead, review) = ([1, 0, 0], [0, 1, 0], [0, 0, 1]);
    for (fields, expected) in [
        (r#", "bead_id": null, "review": null"#, project),
        (r#", "bead_id": "x-1", "review": null"#, bead),
        (r#", "bead_id": null, "review": 7"#, review),
        (r#", "bead_id": "x-1", "review": 7"#, review),
        // Without a field, or with a new form of it, it is a worker.
        ("", bead),
        (r#", "bead_id": null"#, bead),
        (r#", "review": null"#, bead),
        (r#", "bead_id": {"id": [1]}, "review": null"#, bead),
        // The other sessions without a bead and without a pull request.
        (
            r#", "bead_id": null, "review": null, "review_branch": null, "checks_run": null"#,
            project,
        ),
        (
            r#", "bead_id": null, "review": null, "review_branch": "a""#,
            review,
        ),
        (
            r#", "bead_id": null, "review": null, "checks_run": "r1""#,
            bead,
        ),
    ] {
        assert_eq!(kind(fields), expected, "{fields}");
    }
}

#[test]
fn no_live_sessions_is_a_good_reply() {
    for reply in ["[]\n", r#"[{"status": "exited", "exit_code": 1}]"#] {
        assert_eq!(Agents::parse(reply.as_bytes()), Ok(Agents::default()));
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
            Agents::parse(reply.as_bytes()),
            Err(InvalidReply::Agents),
            "{reply}"
        );
    }
    assert_eq!(Agents::parse(b"[\xff]"), Err(InvalidReply::Agents));
}

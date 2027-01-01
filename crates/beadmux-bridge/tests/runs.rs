//! The runs of the bridge against the JSON of the guest. One reply is the
//! snapshot of `bdm run summary --json` in `beadmux-core`, so a change of the
//! guest shows here.

use beadmux_bridge::runs::{Group, Run, Runs, State};
use beadmux_bridge::summary::InvalidReply;
use serde_json::{Value, json};

const GUEST: &str =
    include_str!("../../beadmux-core/src/runs/snapshots/beadmux_core__runs__tests__summary.snap");
const RUNS: &str = include_str!("fixtures/runs.json");
const VOYAGES: &str = include_str!("fixtures/voyages.json");

fn parse(reply: &Value, agents: &Value) -> Runs {
    Runs::parse(reply.to_string().as_bytes(), agents.to_string().as_bytes()).expect("a good reply")
}

fn fixture(text: &str) -> Value {
    serde_json::from_str(text).expect("JSON")
}

fn waiting(sessions: &[&str]) -> Value {
    let rows = sessions.iter().map(
        |name| json!({ "status": "waiting", "session": name, "bead_id": "x-1", "review": null }),
    );
    rows.collect()
}

#[test]
fn the_counts_the_reasons_and_the_ids_are_those_of_the_guest() {
    let snapshot = GUEST.splitn(3, "---\n").nth(2).expect("a snapshot");
    for reply in [fixture(snapshot), fixture(RUNS)] {
        let runs = parse(&reply, &json!([]));
        let counts = runs.counts;
        assert_eq!(
            json!([counts.needs_attention, counts.running, counts.queued]),
            json!([
                reply["counts"]["needs_attention"],
                reply["counts"]["running"],
                reply["counts"]["queued"]
            ])
        );
        assert_eq!(runs.attention(), counts.needs_attention);
        assert_eq!(json!(runs.problems), reply["problems"]);
        assert!(!runs.is_partial);
        let guest = reply["runs"].as_array().expect("runs");
        assert_eq!(runs.runs.len(), guest.len());
        for (run, guest) in runs.runs.iter().zip(guest) {
            assert_eq!(json!(run.id), guest["id"]);
            assert_eq!(json!(run.reason), guest["reason"]);
            assert_eq!(json!(run.beads), guest["beads"]);
            assert_eq!(json!(run.title), guest["title"]);
            assert_eq!(run.needs_operator(), guest["group"] == "needs-attention");
            assert_ne!(run.group, Group::Unknown);
            assert_ne!(run.state, State::Unknown);
        }
        // Direct, queued, coordinated and workflow runs.
        for source in ["session", "queue", "delegated", "voyage"] {
            assert!(guest.iter().any(|run| run["source"] == source), "{source}");
        }
    }
}

#[test]
fn a_waiting_agent_of_a_run_is_one_thing_that_needs_the_operator() {
    let reply = fixture(RUNS);
    // The run of bdm-app-1 is one of the four.
    assert_eq!(parse(&reply, &waiting(&["bdm-app-1"])).attention(), 4);
    // No run has the second agent.
    let two = waiting(&["bdm-app-1", "bdm-new"]);
    assert_eq!(parse(&reply, &two).attention(), 5);

    // The run of the second agent can be one that is not in the list.
    let mut more = reply.clone();
    more["counts"]["needs_attention"] = json!(5);
    assert_eq!(parse(&more, &two).attention(), 5);

    // A run with two waiting agents counts one time.
    let mut shared = reply;
    shared["runs"][2]["waiting_sessions"] = json!(["bdm-app-6", "bdm-app-7"]);
    let agents = waiting(&["bdm-app-1", "bdm-app-6", "bdm-app-7"]);
    assert_eq!(parse(&shared, &agents).attention(), 4);
}

#[test]
fn values_of_a_later_guest_are_accepted() {
    let mut reply = fixture(RUNS);
    reply["new"] = json!({ "a": [1] });
    let run = &mut reply["runs"][0];
    for field in ["source", "state", "outcome", "new"] {
        run[field] = json!("new-value");
    }
    run["needs"] = json!(["new-need"]);
    run["progress"]["unit"] = json!("new-unit");
    reply["runs"][4]["group"] = json!("new-group");
    let runs = parse(&reply, &json!([]));
    assert_eq!(runs.runs[0].label(), "needs you");
    assert_eq!(runs.runs[0].key(), None);
    assert_eq!(runs.runs[4].group, Group::Unknown);
    assert_eq!(runs.attention(), 4);
}

#[test]
fn another_reply_is_an_error() {
    let mut later = fixture(RUNS);
    later["version"] = json!(2);
    for reply in ["", "[]", "{}", VOYAGES, &later.to_string()] {
        assert_eq!(
            Runs::parse(reply.as_bytes(), b"[]"),
            Err(InvalidReply::Runs),
            "{reply}"
        );
    }
    assert_eq!(
        Runs::parse_voyages(RUNS.as_bytes(), b"[]"),
        Err(InvalidReply::Voyages)
    );
}

#[test]
fn each_run_tells_where_to_continue() {
    let runs = parse(&fixture(RUNS), &json!([]));
    let keys: Vec<_> = runs.runs.iter().take(4).map(Run::key).collect();
    assert_eq!(keys, [Some('W'), Some('i'), Some('O'), Some('Q')]);
}

#[test]
fn an_older_guest_gives_its_voyages_as_runs() {
    let parse = |agents: Value| {
        let agents = agents.to_string();
        Runs::parse_voyages(VOYAGES.as_bytes(), agents.as_bytes()).expect("a good reply")
    };
    let runs = parse(waiting(&["bdm-app-1"]));
    assert!(runs.is_partial);
    let counts = (runs.counts.needs_attention, runs.counts.running);
    assert_eq!(counts, (2, 2));
    assert_eq!(runs.recent.completed, 1);
    let shown = runs.runs.iter().map(|run| (run.id.as_str(), run.label()));
    assert_eq!(
        shown.collect::<Vec<_>>(),
        [
            ("v-1", "needs a decision"),
            ("v-2", "dialog in the session"),
            ("v-3", "paused"),
            ("v-4", "running"),
        ]
    );
    let reason = runs.runs[0].reason.as_deref();
    assert_eq!(
        reason,
        Some("implementation finished, voyage not; Page or API?")
    );
    // The dialog of the agent and its voyage are one thing.
    assert_eq!(runs.attention(), 2);
    assert_eq!(parse(waiting(&["bdm-app-1", "bdm-other"])).attention(), 3);
}

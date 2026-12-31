//! The usage limits from the JSON of `bdm capacity --json`, and the merge of
//! the machines that share an account. The fixture is a real reply of `bdm`
//! with the count of the agents added.

use std::time::Duration;

use beadmux_bridge::capacity::{
    Capacity, Reason, Shared, SharedWindow, Source, WindowState, accounts, merge,
};
use beadmux_bridge::config::{AccountName, Machine, Provider, TransportKind};
use beadmux_bridge::summary::InvalidReply;
use chrono::{DateTime, TimeDelta, Utc};
use serde_json::{Value, json};

const CAPACITY: &str = include_str!("fixtures/capacity.json");
const HOUR: i64 = 3600;
const NOW: Duration = Duration::ZERO;

fn machine(name: &str) -> Machine {
    Machine {
        transport: TransportKind::Orb,
        name: name.to_owned().try_into().expect("a good name"),
    }
}

fn now() -> DateTime<Utc> {
    "2026-12-31T14:00:00Z".parse().expect("a time")
}

/// A 5-hour window with an age and a time until the reset, in seconds.
fn window(state: &str, used: f64, age: i64, resets_in: i64) -> Value {
    json!({
        "kind": "five_hour", "state": state, "used_percent": used,
        "remaining_percent": 100.0 - used, "duration_minutes": 300,
        "resets_at": now() + TimeDelta::seconds(resets_in),
        "observed_at": now() - TimeDelta::seconds(age), "age_seconds": age,
    })
}

/// A reply with one Claude limit.
fn reply(windows: &[Value]) -> Value {
    json!({
        "version": 1, "sampled_at": now(), "workers": null,
        "providers": [{
            "provider": "claude", "checked_at": now(), "problem": null,
            "sample": {
                "observed_at": now(), "age_seconds": windows[0]["age_seconds"],
                "ordinary_usage_allowed": null,
                "limits": [{
                    "id": "account", "name": "account", "reported_reached": false,
                    "exhausted": false, "windows": windows,
                }],
            },
        }],
    })
}

fn parse(reply: &Value) -> Capacity {
    Capacity::parse(reply.to_string().as_bytes()).expect("a good reply")
}

/// Merges the replies of the machines `m0`, `m1` and so on, and gives the
/// result to `check`.
fn merged(replies: &[Value], since: Duration, check: impl FnOnce(Shared<'_>)) {
    let machines: Vec<_> = (0..replies.len())
        .map(|n| machine(&format!("m{n}")))
        .collect();
    let replies: Vec<_> = replies.iter().map(parse).collect();
    let sources: Vec<_> = machines
        .iter()
        .zip(&replies)
        .map(|(machine, capacity)| Source {
            machine,
            capacity,
            since,
        })
        .collect();
    check(merge(Provider::Claude, &sources));
}

/// The machine, the state and the used part of the only window, and the number
/// of conflicts.
fn only(shared: &Shared<'_>) -> (String, WindowState, Option<f64>, usize) {
    assert_eq!(shared.limits.len(), 1);
    let [SharedWindow { value, conflicts }] = &shared.limits[0].windows[..] else {
        panic!("one window: {shared:?}");
    };
    (
        value.machine.name.to_string(),
        value.state,
        value.used_percent,
        conflicts.len(),
    )
}

fn assert_only(
    replies: &[Value],
    since: Duration,
    (name, state, used, conflicts): (&str, WindowState, Option<f64>, usize),
) {
    merged(replies, since, |shared| {
        let wanted = (name.to_owned(), state, used, conflicts);
        assert_eq!(only(&shared), wanted, "{shared:?}");
    });
}

#[test]
fn reads_a_real_reply() {
    let capacity = Capacity::parse(CAPACITY.as_bytes()).expect("a good reply");
    let workers = capacity.workers().expect("the agents");
    assert_eq!((workers.used, workers.starting), (3, 1));
    assert_eq!(workers.by_agent["claude"], 2);
    assert_eq!(capacity.problem(Provider::Claude), None);
    assert_eq!(capacity.problem(Provider::Codex), Some(Reason::TimedOut));
    let machine = machine("m");
    let source = Source {
        machine: &machine,
        capacity: &capacity,
        since: NOW,
    };
    let claude = merge(Provider::Claude, &[source]);
    let windows: Vec<_> = claude.limits[0]
        .windows
        .iter()
        .map(|w| (w.value.name(), w.value.state, w.value.used_percent))
        .collect();
    assert_eq!(
        windows,
        [
            ("5-hour window".to_owned(), WindowState::Reset, None),
            ("7-day window".to_owned(), WindowState::Current, Some(41.25)),
        ]
    );
    let codex = merge(Provider::Codex, &[source]);
    let limits: Vec<_> = codex
        .limits
        .iter()
        .map(|limit| (limit.name, limit.reached.is_some(), limit.windows.len()))
        .collect();
    assert_eq!(limits, [("codex", false, 2), ("Small model", true, 1)]);
    assert!(codex.is_exhausted() && !claude.is_exhausted());
}

#[test]
fn a_malformed_reply_is_an_error() {
    let next = CAPACITY.replace("\"version\": 1", "\"version\": 2");
    for reply in ["", "null", "{}", "[]", &CAPACITY[..300], &next] {
        assert_eq!(
            Capacity::parse(reply.as_bytes()),
            Err(InvalidReply::Capacity),
            "{reply}"
        );
    }
}

#[test]
fn a_new_code_and_a_new_state_are_not_known() {
    let mut new = reply(&[window("new", 10.0, 5, HOUR)]);
    new["providers"][0]["problem"] = json!({"code": "new", "reason": "secret"});
    let capacity = parse(&new);
    assert_eq!(capacity.problem(Provider::Claude), Some(Reason::Unknown));
    assert_eq!(capacity.problem(Provider::Codex), Some(Reason::Unknown));
    assert_eq!(capacity.workers(), Err(Reason::Unknown));
    assert_only(&[new], NOW, ("m0", WindowState::Unknown, None, 0));
}

#[test]
fn the_latest_value_wins_and_nothing_is_added() {
    let old = reply(&[window("current", 30.0, 600, HOUR)]);
    let new = reply(&[window("current", 42.0, 5, HOUR + 20)]);
    let wanted = |name| (name, WindowState::Current, Some(42.0), 0);
    assert_only(&[old.clone(), new.clone()], NOW, wanted("m1"));
    assert_only(&[new.clone(), old.clone()], NOW, wanted("m0"));
    // The same quota three times is one quota.
    assert_only(&[new.clone(), new.clone(), new], NOW, wanted("m0"));
}

#[test]
fn each_window_has_its_own_latest_value() {
    let seven = |used, age| {
        let mut window = window("current", used, age, 90 * HOUR);
        window["kind"] = json!("seven_day");
        window
    };
    let a = reply(&[window("current", 10.0, 5, HOUR), seven(50.0, 700)]);
    let b = reply(&[window("current", 9.5, 300, HOUR), seven(51.0, 60)]);
    merged(&[a, b], NOW, |shared| {
        let windows = &shared.limits[0].windows;
        let found: Vec<_> = windows
            .iter()
            .map(|w| (w.value.machine.name.as_str(), w.value.used_percent))
            .collect();
        assert_eq!(found, [("m0", Some(10.0)), ("m1", Some(51.0))]);
        assert!(windows.iter().all(|w| w.conflicts.is_empty()));
    });
}

#[test]
fn the_clock_of_a_guest_does_not_change_the_latest_value() {
    let old = reply(&[window("current", 30.0, 600, HOUR)]);
    // This guest is one day behind: all its times are smaller.
    let text = reply(&[window("current", 42.0, 5, HOUR)])
        .to_string()
        .replace("2026-12-31", "2026-12-30");
    let behind = serde_json::from_str(&text).unwrap();
    let wanted = ("m1", WindowState::Current, Some(42.0), 0);
    assert_only(&[old, behind], NOW, wanted);
}

#[test]
fn a_value_gets_old_and_resets_without_a_new_reply() {
    let replies = [reply(&[window("current", 30.0, 60, HOUR)])];
    for (since, state, used) in [
        (14 * 60, WindowState::Current, Some(30.0)),
        (14 * 60 + 1, WindowState::Stale, Some(30.0)),
        (3599, WindowState::Stale, Some(30.0)),
        (3600, WindowState::Reset, None),
    ] {
        let since = Duration::from_secs(since);
        assert_only(&replies, since, ("m0", state, used, 0));
    }
}

#[test]
fn a_value_without_a_good_age_never_wins_over_a_dated_one() {
    let mut undated = window("undated", 80.0, 0, HOUR);
    undated["age_seconds"] = Value::Null;
    // `stale` with no age: the clock of the guest went back.
    let back = window("stale", 80.0, 0, HOUR);
    let stale = reply(&[window("stale", 30.0, 2000, HOUR)]);
    for value in [undated, back] {
        let value = reply(&[value]);
        let wanted = ("m1", WindowState::Stale, Some(30.0), 0);
        assert_only(&[value.clone(), stale.clone()], NOW, wanted);
        // Alone, it shows as a value without an age. The largest use wins.
        let mut less = value.clone();
        less["providers"][0]["sample"]["limits"][0]["windows"][0]["used_percent"] = json!(20.0);
        let wanted = ("m1", WindowState::Undated, Some(80.0), 0);
        assert_only(&[less, value], NOW, wanted);
    }
}

#[test]
fn values_of_different_accounts_are_a_conflict() {
    let new = reply(&[window("current", 42.0, 5, HOUR)]);
    let current = WindowState::Current;
    for (other, conflicts) in [
        // A different reset time.
        (window("current", 10.0, 60, 2 * HOUR), 1),
        // The use of a window never gets smaller.
        (window("stale", 60.0, 2000, HOUR), 1),
        (window("current", 42.9, 60, HOUR), 0),
        // The window before this one.
        (window("reset", 90.0, 9000, -HOUR), 0),
        (window("current", 10.0, 60, HOUR + 299), 0),
        // A window without use did not start.
        (window("current", 0.0, 60, 5 * HOUR), 0),
    ] {
        let replies = [new.clone(), reply(&[other])];
        assert_only(&replies, NOW, ("m0", current, Some(42.0), conflicts));
    }
    // The latest value is of a window that reset, but the other window runs.
    let over = reply(&[window("current", 42.0, 5, -1)]);
    let runs = reply(&[window("current", 10.0, 60, 2 * HOUR)]);
    assert_only(&[over, runs], NOW, ("m0", WindowState::Reset, None, 1));
}

#[test]
fn a_statement_of_the_provider_comes_from_the_latest_sample() {
    let with = |age: i64, allowed: bool, reached: bool| {
        let mut reply = reply(&[window("current", 10.0, age, HOUR)]);
        let sample = &mut reply["providers"][0]["sample"];
        sample["ordinary_usage_allowed"] = json!(allowed);
        sample["limits"][0]["reported_reached"] = json!(reached);
        reply
    };
    for (first, second, is_reached) in [
        (with(5, true, false), with(60, false, true), false),
        (with(60, true, false), with(5, false, true), true),
    ] {
        merged(&[first, second], NOW, |shared| {
            assert_eq!(shared.refused.is_some(), is_reached);
            assert_eq!(shared.limits[0].reached.is_some(), is_reached);
            assert_eq!(shared.is_exhausted(), is_reached);
        });
    }
    // An old statement can be wrong now, so it is not in the count.
    merged(&[with(1000, false, true)], NOW, |shared| {
        assert!(shared.refused.is_some_and(|said| !said.is_fresh));
        assert!(!shared.is_exhausted());
    });
}

#[test]
fn only_the_configuration_puts_machines_into_one_account() {
    let name = |text: &str| match AccountName::try_from(text.to_owned()) {
        Ok(name) => name,
        Err(_) => panic!("a name is not good"),
    };
    let (a, b) = (name("a"), name("b"));
    let names = [Some(&a), None, Some(&b), Some(&a), None];
    let accounts = accounts(Provider::Codex, names.into_iter());
    let groups: Vec<_> = accounts
        .iter()
        .map(|account| (account.name, account.machines.clone()))
        .collect();
    let wanted = [
        (Some(&a), vec![0, 3]),
        (None, vec![1]),
        (Some(&b), vec![2]),
        (None, vec![4]),
    ];
    // `assert!` does not print the accounts.
    assert!(groups == wanted);
}

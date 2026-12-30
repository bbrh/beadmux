//! The resources from the JSON of `bdm resources --json`, and the new OOM
//! kills. The fixture is a real reply with a different disk path.

use std::time::Duration;

use beadmux_bridge::clock::{Moment, host};
use beadmux_bridge::resources::{Disk, OomWatch, Past, RECENT, Resources, Scope};
use beadmux_bridge::summary::InvalidReply;
use tokio::time::advance;

const RESOURCES: &str = include_str!("fixtures/resources.json");
const GIB: u64 = 1 << 30;

fn top() -> Scope {
    Scope::Cgroup {
        path: "/".to_owned(),
    }
}

#[test]
fn reads_a_real_reply() {
    let sample = Resources::parse(RESOURCES.as_bytes(), 1).expect("a good reply");
    assert!(sample.system_is_shared);
    let memory = sample.memory.expect("memory");
    assert_eq!(memory.scope, top());
    assert_eq!(memory.limit_bytes, Some(8 * GIB));
    assert_eq!(memory.headroom_bytes, 6_367_760_384);
    assert!(!memory.is_low());
    assert_eq!(sample.swap.expect("swap").limit_bytes, 4 * GIB);
    assert_eq!(sample.allowance.expect("allowance").cpus, 6.0);
    assert_eq!(sample.load.expect("load").avg_1m, 3.22);
    let past = sample.past.expect("past");
    assert_eq!(past.oom_kills, Some(2));
    assert_eq!(past.scope, top());
    assert_eq!(
        sample.disks,
        [Some(Disk {
            total_bytes: 209_312_546_816,
            available_bytes: 31_933_050_880,
        })]
    );
}

#[test]
fn each_directory_keeps_its_disk() {
    let small = RESOURCES.replace("31933050880", "1048576");
    let start = RESOURCES.find("\"disk\": {").unwrap();
    let end = RESOURCES.find("\"past\"").unwrap();
    let absent = format!(
        "{}\"disk\": null, {}",
        &RESOURCES[..start],
        &RESOURCES[end..]
    );
    let reply = format!("{RESOURCES}\n{small}\n{absent}\n");
    let sample = Resources::parse(reply.as_bytes(), 3).expect("a good reply");
    let free: Vec<_> = sample
        .disks
        .iter()
        .map(|disk| disk.map(|disk| disk.available_bytes))
        .collect();
    assert_eq!(free, [Some(31_933_050_880), Some(1_048_576), None]);
}

#[test]
fn an_unknown_value_is_not_zero() {
    let reply = br#"{"version": 1, "system_is_shared": false, "memory": null, "swap": null,
        "cpu": {"allowance": null, "load": null, "pressure": null}, "disk": null,
        "past": {"scope": {"kind": "new"}, "counters_id": null, "oom_kills": null}, "new": 1}"#;
    let sample = Resources::parse(reply, 1).expect("a good reply");
    assert_eq!(sample.memory, None);
    assert_eq!(sample.swap, None);
    assert_eq!(sample.load, None);
    assert_eq!(sample.disks, [None]);
    assert_eq!(sample.past.expect("past").scope, Scope::Unknown);
}

#[test]
fn a_malformed_reply_is_an_error() {
    let next = RESOURCES.replace("\"version\": 1", "\"version\": 2");
    let cut = &RESOURCES[..RESOURCES.len() / 2];
    let noise = format!("Welcome\n{RESOURCES}");
    let twice = format!("{RESOURCES}{RESOURCES}");
    for reply in ["", "null", "{}", "[]", cut, &next, &noise, &twice] {
        assert_eq!(
            Resources::parse(reply.as_bytes(), 1),
            Err(InvalidReply::Resources),
            "{reply}"
        );
    }
}

#[test]
fn the_memory_is_low_near_the_limit() {
    let is_low = |headroom: u64, limit: &str| {
        let reply = RESOURCES
            .replace("6367760384", &headroom.to_string())
            .replace(
                "\"limit_bytes\": 8589934592",
                &format!("\"limit_bytes\": {limit}"),
            );
        let sample = Resources::parse(reply.as_bytes(), 1).expect("a good reply");
        sample.memory.expect("memory").is_low()
    };
    let start = 1536 << 20;
    assert!(is_low(start - 1, "8589934592"));
    assert!(!is_low(start, "8589934592"));
    // A tenth of 64 GiB is more than the space for a start.
    assert!(is_low(6 * GIB, "68719476736"));
    assert!(!is_low(7 * GIB, "68719476736"));
    assert!(is_low(0, "null"));
    assert!(!is_low(2 * GIB, "null"));
}

fn past(kills: u64, id: &str) -> Past {
    Past {
        scope: top(),
        counters_id: Some(id.to_owned()),
        oom_kills: Some(kills),
    }
}

/// Observes `samples`, 15 seconds apart, and gives the new kills after each.
async fn watch(watch: &mut OomWatch, samples: &[Option<Past>]) -> Vec<u64> {
    let mut counts = Vec::new();
    for sample in samples {
        advance(Duration::from_secs(15)).await;
        watch.observe(sample.as_ref(), Moment::now(&host()));
        counts.push(watch.new_kills().map_or(0, |new| new.count));
    }
    counts
}

#[tokio::test(start_paused = true)]
async fn only_an_increase_is_new() {
    let mut oom = OomWatch::default();
    let samples = [7, 7, 8, 8, 10].map(|kills| Some(past(kills, "a")));
    assert_eq!(watch(&mut oom, &samples).await, [0, 0, 1, 1, 3]);
    // The time is that of the last increase.
    let seen = oom.new_kills().unwrap().seen;
    watch(&mut oom, &[Some(past(10, "a"))]).await;
    assert_eq!(oom.new_kills().unwrap().seen, seen);
}

#[tokio::test(start_paused = true)]
async fn a_restart_of_the_counters_is_a_new_base() {
    let system = Past {
        scope: Scope::System,
        ..past(90, "b")
    };
    let samples = [
        Some(past(5, "a")),
        Some(past(9, "b")),
        Some(past(10, "b")),
        // The same id with a smaller count, and a different scope.
        Some(past(2, "b")),
        Some(system),
        Some(past(3, "b")),
        Some(past(4, "b")),
    ];
    let counts = watch(&mut OomWatch::default(), &samples).await;
    assert_eq!(counts, [0, 0, 1, 1, 1, 1, 2]);
}

#[tokio::test(start_paused = true)]
async fn a_missing_counter_keeps_the_base() {
    let unknown = Past {
        oom_kills: None,
        ..past(0, "a")
    };
    let samples = [Some(past(5, "a")), None, Some(unknown), Some(past(6, "a"))];
    let counts = watch(&mut OomWatch::default(), &samples).await;
    assert_eq!(counts, [0, 0, 0, 1]);

    // Without an id, nobody can tell a restart from an increase.
    let no_id = |kills| {
        Some(Past {
            counters_id: None,
            ..past(kills, "")
        })
    };
    let counts = watch(&mut OomWatch::default(), &[no_id(1), no_id(4)]).await;
    assert_eq!(counts, [0, 0]);
}

#[tokio::test(start_paused = true)]
async fn a_new_kill_is_recent_for_a_limited_time() {
    let mut oom = OomWatch::default();
    let samples = [1, 3].map(|kills| Some(past(kills, "a")));
    watch(&mut oom, &samples).await;
    assert!(oom.new_kills().unwrap().is_recent());
    advance(RECENT).await;
    assert!(!oom.new_kills().unwrap().is_recent());
    // The next kill starts a new count.
    assert_eq!(watch(&mut oom, &[Some(past(4, "a"))]).await, [1]);
}

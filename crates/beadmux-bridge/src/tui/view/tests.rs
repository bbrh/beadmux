//! The screen for real states of an overview with a fake transport.

use std::cell::Cell;
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, NaiveTime, TimeDelta, Utc};
use insta::assert_snapshot;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tokio::time::{Instant, advance, sleep, timeout};

use super::*;
use crate::clock::Clock;
use crate::config::{Accounts, GuestDirectory, Machine, Target, TransportKind};
use crate::transport::{
    GuestProgram, LimitsFrom, OpenError, RunsFrom, RunsReply, StatusLimits, StatusReply, Transport,
};

const RUNS: &str = include_str!("../../../tests/fixtures/runs.json");
const VOYAGES: &str = include_str!("../../../tests/fixtures/voyages.json");
const NO_VOYAGES: &str =
    r#"{"version": 1, "voyages": [], "more": 0, "finished": 0, "failed": 0, "unreadable": 0}"#;
const NO_RUNS: &str = r#"{"version": 1, "runs": [], "more": 0, "problems": 0,
    "counts": {"needs_attention": 0, "running": 0, "queued": 0, "finished": 0},
    "recent": {"completed": 0, "ended": 0, "failed": 0, "handed_off": 0}}"#;
const RESOURCES: &str = include_str!("../../../tests/fixtures/resources.json");

/// The first word of the directory of a target gives its reply, and the name
/// of a machine gives its resources. The sources in the set had their first
/// request.
#[derive(Default)]
struct Fake(Mutex<HashSet<String>>);

impl Fake {
    /// The first request has a reply, and each later one has none.
    async fn first_only(&self, source: String, limits: StatusLimits) -> Result<(), StatusError> {
        let is_first = self.0.lock().expect("no panic").insert(source);
        if is_first {
            return Ok(());
        }
        sleep(limits.timeout).await;
        Err(StatusError::TimedOut)
    }
}

const PROJECT: &str = r#""bead_id": null, "review": null"#;
const BEAD: &str = r#""bead_id": "x-1", "review": null"#;
const REVIEW: &str = r#""bead_id": null, "review": 7"#;

/// The headroom of a machine that is near its limit.
const LITTLE: &str = "419430400";

#[async_trait]
impl Transport for Fake {
    async fn status(
        &self,
        target: &Target,
        _: RunsFrom,
        limits: StatusLimits,
    ) -> Result<StatusReply, StatusError> {
        let agents = self.agents(target, limits).await?;
        let word = target.directory.as_str().split('/').nth(1);
        let beads = match word.unwrap_or_default() {
            "waiting" => bead_counts([12, 5, 3, 14, 1, 270]),
            "running" => bead_counts([12, 17, 7, 19, 0, 40]),
            "fading" => bead_counts([4, 1, 0, 4, 0, 0]),
            // A project without beads.
            "empty" | "quiet" => bead_counts([0; 6]),
            "garbage" => Ok(b"\x1b[31msecret".to_vec()),
            // An older guest.
            _ => Err(StatusError::CommandFailed {
                code: Some(2),
                reason: "`bdm beads --json` had exit code 2".to_owned(),
            }),
        };
        let runs = match word.unwrap_or_default() {
            "trips" => RunsReply::Runs(RUNS.into()),
            "fading" if target.name.as_str() == "runs" => RunsReply::Runs(RUNS.into()),
            "hostile" => RunsReply::Runs(
                RUNS.replace("Page or API?", "\\u001b[31mred\\u202e")
                    .into_bytes(),
            ),
            "workers" => RunsReply::Unsupported,
            "courses" => RunsReply::Voyages(VOYAGES.into()),
            "calm" => RunsReply::Voyages(NO_VOYAGES.into()),
            _ => RunsReply::Runs(NO_RUNS.into()),
        };
        Ok(StatusReply {
            agents,
            beads,
            runs: Ok(runs),
        })
    }

    async fn resources(
        &self,
        machine: &Machine,
        directories: &[GuestDirectory],
        limits: StatusLimits,
    ) -> Result<Vec<u8>, StatusError> {
        let sample = match machine.name.as_str() {
            "bdd" => RESOURCES.to_owned(),
            name if name.starts_with("cap-") => RESOURCES.to_owned(),
            "fading" => {
                self.first_only(machine.to_string(), limits).await?;
                RESOURCES.to_owned()
            }
            // A usual VM, and a slice with a smaller limit than its memory.
            "vm" => RESOURCES
                .replace("\"system_is_shared\": true", "\"system_is_shared\": false")
                .replace("6367760384", LITTLE)
                .replacen("\"path\": \"/\"", "\"path\": \"/secret.slice\"", 1),
            "mac" => r#"{"version": 1, "system_is_shared": false, "memory": null, "swap": null,
                "cpu": {"allowance": {"cpus": 8}, "load": null}, "disk": null, "past": null}"#
                .to_owned(),
            "old-machine" => return Err(StatusError::Stopped),
            "older" => {
                return Err(StatusError::CommandFailed {
                    code: Some(2),
                    reason: "`bdm resources --json` had exit code 2".to_owned(),
                });
            }
            _ => std::future::pending().await,
        };
        Ok(sample.repeat(directories.len()).into_bytes())
    }

    /// A question to Codex gets no answer on a machine with a login.
    async fn capacity(
        &self,
        machine: &Machine,
        _: &[GuestDirectory],
        from: LimitsFrom,
        _: StatusLimits,
    ) -> Result<Vec<u8>, StatusError> {
        match (machine.name.as_str(), from) {
            ("old-machine", _) => Err(StatusError::Stopped),
            ("hung", _) | ("cap-a" | "cap-new", LimitsFrom::Providers) => {
                std::future::pending().await
            }
            _ => self.limits(machine),
        }
    }

    async fn open(&self, _: &Target, _: GuestProgram) -> Result<(), OpenError> {
        unreachable!("a view opens nothing")
    }
}

/// A window with its age and the time until its reset, in minutes.
fn window(kind: &str, state: &str, used: f64, age: i64, resets_in: i64) -> serde_json::Value {
    let now = sampled_at();
    let is_undated = state == "undated";
    serde_json::json!({
        "kind": kind, "state": state, "duration_minutes": null,
        "used_percent": (state != "reset").then_some(used),
        "resets_at": now + TimeDelta::minutes(resets_in),
        "observed_at": (!is_undated).then(|| now - TimeDelta::minutes(age)),
        "age_seconds": (!is_undated).then_some(age * 60),
    })
}

/// The time of the first reply on the clock of the test.
fn sampled_at() -> DateTime<Utc> {
    "2026-12-31T14:32:05Z".parse().expect("a time")
}

impl Fake {
    /// The usage limits of a machine. A name without a rule is an older guest.
    fn limits(&self, machine: &Machine) -> Result<Vec<u8>, StatusError> {
        let claude = |age: i64, windows: &[serde_json::Value]| {
            serde_json::json!({
                "provider": "claude", "problem": null, "unavailable": [],
                "sample": {
                    "observed_at": sampled_at() - TimeDelta::minutes(age),
                    "age_seconds": age * 60, "ordinary_usage_allowed": null,
                    "limits": [{
                        "id": "account", "name": "account", "reported_reached": false,
                        "exhausted": false, "windows": windows,
                    }],
                },
            })
        };
        let no_codex = serde_json::json!({
            "provider": "codex", "problem": {"code": "not_logged_in", "reason": "secret"},
            "sample": null, "unavailable": [],
        });
        let codex = serde_json::json!({
            "provider": "codex", "problem": {"code": "timed_out", "reason": "secret"},
            "sample": {
                "observed_at": sampled_at() - TimeDelta::minutes(3), "age_seconds": 180,
                "ordinary_usage_allowed": true,
                "limits": [
                    {
                        "id": "codex", "name": "codex", "reported_reached": false,
                        "exhausted": true,
                        "windows": [window("seven_day", "current", 100.0, 3, 4000)],
                    },
                    {
                        "id": "small", "name": "Small\u{1b}[31m\u{202e} model",
                        "reported_reached": true, "exhausted": true,
                        "windows": [],
                    },
                ],
            },
            "unavailable": [],
        });
        let five = |state, used, age, reset| window("five_hour", state, used, age, reset);
        let seven = |state, used, age, reset| window("seven_day", state, used, age, reset);
        let (claude, codex) = match machine.name.as_str() {
            // Two machines with one account: each has the latest value of a
            // window.
            "cap-a" => {
                let windows = [
                    five("current", 42.5, 1, 128),
                    seven("stale", 60.0, 300, 4000),
                ];
                (claude(1, &windows), codex)
            }
            "cap-b" => {
                let windows = [
                    five("current", 31.0, 14, 128),
                    seven("current", 63.0, 14, 4000),
                ];
                (claude(14, &windows), no_codex)
            }
            "cap-other" => {
                let windows = [
                    five("reset", 0.0, 400, -100),
                    seven("stale", 12.0, 400, 9000),
                ];
                (claude(400, &windows), no_codex)
            }
            // Two machines that the operator put into one account by mistake.
            "cap-x" => (claude(2, &[five("current", 20.0, 2, 200)]), no_codex),
            "cap-y" => (claude(4, &[five("current", 70.0, 4, 45)]), no_codex),
            "cap-new" => {
                let windows = [five("undated", 5.0, 0, 200)];
                let no_data = serde_json::json!({
                    "provider": "codex", "problem": null, "sample": null,
                    "unavailable": [{"metric": "sample", "code": "no_data"}],
                });
                (claude(0, &windows), no_data)
            }
            _ => {
                return Err(StatusError::CommandFailed {
                    code: Some(2),
                    reason: "`bdm capacity --json` had exit code 2".to_owned(),
                });
            }
        };
        let workers = serde_json::json!({
            "used": 3, "starting": 1, "by_agent": {"claude": 1, "x\u{1b}[2J": 1},
        });
        let json = serde_json::json!({
            "version": 1, "sampled_at": sampled_at(), "providers": [claude, codex],
            "workers": {"project": workers, "machine": workers}, "unavailable": [],
        });
        Ok(json.to_string().into_bytes())
    }
}

/// The reply with the counts in the order of the details.
fn bead_counts(counts: [u64; 6]) -> Result<Vec<u8>, StatusError> {
    let [ready, in_progress, blocked, open, deferred, closed] = counts;
    let json = serde_json::json!({
        "version": 1, "ready": ready, "in_progress": in_progress, "blocked": blocked,
        "open": open, "deferred": deferred, "closed": closed,
    });
    Ok(json.to_string().into_bytes())
}

impl Fake {
    async fn agents(&self, target: &Target, limits: StatusLimits) -> Result<Vec<u8>, StatusError> {
        let reply = |sessions: &[(usize, &str, &str)]| {
            let rows: Vec<_> = sessions
                .iter()
                .flat_map(|(count, status, kind)| {
                    vec![format!(r#"{{"status": "{status}", {kind}}}"#); *count]
                })
                .collect();
            Ok(format!("[{}]", rows.join(",")).into_bytes())
        };
        match target.directory.as_str().split('/').nth(1) {
            Some("waiting") => reply(&[
                (2, "running", PROJECT),
                (1, "idle", PROJECT),
                (1, "waiting", BEAD),
                (8, "running", BEAD),
                (3, "idle", BEAD),
                (1, "waiting", REVIEW),
            ]),
            Some("running" | "garbage") => reply(&[(1, "running", PROJECT), (1, "idle", PROJECT)]),
            Some("workers") => {
                reply(&[(2, "idle", BEAD), (1, "starting", BEAD), (1, "new", REVIEW)])
            }
            Some("trips" | "hostile" | "courses") => {
                Ok(br#"[{"status": "waiting", "session": "bdm-app-1",
                "bead_id": "app-1", "review": null}]"#
                    .to_vec())
            }
            Some("empty" | "calm") => reply(&[(1, "exited", PROJECT)]),
            Some("fading") => {
                self.first_only(target.name.to_string(), limits).await?;
                reply(&[(1, "running", PROJECT), (2, "idle", BEAD)])
            }
            Some("quiet") => {
                self.first_only(target.name.to_string(), limits).await?;
                reply(&[])
            }
            Some("bad") => Ok(b"no JSON".to_vec()),
            Some("stopped") => Err(StatusError::Stopped),
            Some("offline") => Err(StatusError::Unavailable {
                reason: "the host key is not accepted; run `ssh vm` in a terminal to examine it"
                    .to_owned(),
            }),
            _ => std::future::pending().await,
        }
    }
}

/// A clock of the host that starts at 14:32:05 and follows the paused time.
fn test_clock() -> Clock {
    let start = Instant::now();
    let time = NaiveTime::from_hms_opt(14, 32, 5).expect("a time");
    let now = move || time + TimeDelta::from_std(start.elapsed()).expect("a short time");
    Clock {
        time_of_day: Box::new(now),
        local: |time| time.naive_utc(),
    }
}

/// An overview of `(name, machine, directory)` after the first replies.
async fn overview(targets: &[(&str, &str, &str)]) -> Overview {
    let targets = targets
        .iter()
        .map(|(name, machine, directory)| Target {
            name: (*name).to_owned().try_into().expect("a good value"),
            transport: if *machine == "vm" {
                TransportKind::Ssh
            } else {
                TransportKind::Orb
            },
            machine: (*machine).to_owned().try_into().expect("a good value"),
            directory: (*directory).to_owned().try_into().expect("a good value"),
            accounts: Accounts::default(),
        })
        .collect();
    let mut overview = Overview::new(targets, Arc::new(Fake::default()), test_clock());
    settle(&mut overview).await;
    overview
}

/// Runs the checks that have a reply.
async fn settle(overview: &mut Overview) {
    while timeout(Duration::from_millis(1), overview.changed())
        .await
        .is_ok()
    {}
}

fn screen(
    overview: &Overview,
    selector: &Selector,
    (width, height): (u16, u16),
) -> Terminal<TestBackend> {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("a terminal");
    terminal
        .draw(|frame| render(overview, selector, frame))
        .expect("draw");
    terminal
}

fn select(selected: usize) -> Selector {
    Selector {
        selected,
        ..Selector::default()
    }
}

fn text(overview: &Overview, selector: &Selector, size: (u16, u16)) -> String {
    screen(overview, selector, size).backend().to_string()
}

/// Machines in each state, with one target each.
const MACHINES: &[(&str, &str, &str)] = &[
    ("app", "bdd", "/empty/app"),
    ("ios", "mac", "/empty/ios"),
    ("legacy", "old-machine", "/stopped/legacy"),
    ("past", "older", "/empty/past"),
    ("small", "vm", "/empty/small"),
    ("wait", "hung", "/empty/wait"),
];

const MIXED: &[(&str, &str, &str)] = &[
    ("api", "vm", "/waiting/projects/api"),
    ("beadmux", "bdd", "~/running/beadmux"),
    ("docs", "bdd", "/empty/docs"),
    ("legacy", "old-machine", "/stopped/legacy"),
    ("mobile", "vm", "/offline/mobile"),
    ("tools", "bdd", "/bad/tools"),
    ("web", "bdd", "/slow/web"),
    ("workers", "bdd", "/workers"),
];

#[tokio::test(start_paused = true)]
async fn shows_each_state() {
    let mut overview = overview(MIXED).await;
    advance(Duration::from_secs(5)).await;
    assert_snapshot!("mixed_100", text(&overview, &select(0), (100, 20)));
    assert_snapshot!("mixed_80", text(&overview, &select(4), (80, 24)));

    // After a guest, the old counts are not current.
    overview.suspend();
    advance(Duration::from_secs(400)).await;
    overview.resume();
    let selector = Selector {
        selected: 0,
        failure: Some(
            "api: cannot connect: ssh could not connect or lost the connection".to_owned(),
        ),
        ..Selector::default()
    };
    assert_snapshot!("after_a_failed_open", text(&overview, &selector, (100, 20)));
}

/// The line of a machine.
fn line_of<'a>(text: &'a str, machine: &str) -> &'a str {
    let mut lines = text.lines();
    let line = lines.find(|line| line.contains(&format!(" {machine} · ")));
    line.unwrap_or_else(|| panic!("no {machine}:\n{text}"))
}

#[tokio::test(start_paused = true)]
async fn shows_the_resources_of_each_machine() {
    let mut overview = overview(MACHINES).await;
    advance(Duration::from_secs(5)).await;
    assert_snapshot!("machines_120", text(&overview, &select(4), (120, 30)));
    assert_snapshot!("machines_80", text(&overview, &select(0), (80, 30)));
    assert_snapshot!("machines_28", text(&overview, &select(4), (28, 30)));

    // A machine without a value never looks healthy.
    let wide = text(&overview, &select(0), (120, 30));
    for (machine, words) in [
        ("ssh vm", "! ssh vm · LOW 400 MiB headroom"),
        ("orb mac", "orb mac · memory not available"),
        ("orb old-machine", "✕ orb old-machine · stopped"),
        ("orb older", "✕ orb older · resources not available"),
        ("orb hung", "· orb hung · not checked yet"),
    ] {
        let line = line_of(&wide, machine);
        assert!(line.contains(words), "{line}");
        assert!(!line.contains(" GiB headroom"), "{line}");
    }

    // After a guest, the values are not current.
    overview.suspend();
    advance(Duration::from_secs(400)).await;
    overview.resume();
    let stale = text(&overview, &select(0), (120, 30));
    let line = line_of(&stale, "orb bdd");
    assert!(line.contains("last: 5.9 GiB headroom"), "{line}");
    assert!(stale.contains("last sample 14:32:05"), "{stale}");
    // The path of a cgroup and of a disk are text of the guest.
    assert!(!stale.contains("secret"), "{stale}");
}

#[tokio::test(start_paused = true)]
async fn waiting_agents_have_text_and_color() {
    let overview = overview(MIXED).await;
    let terminal = screen(&overview, &select(1), (100, 20));
    let buffer = terminal.backend().buffer();
    let line = |y| -> String { (0..100).map(|x| buffer[(x, y)].symbol()).collect() };
    let row = (0..20).find(|y| line(*y).contains("api")).expect("the row");
    let at = line(row).find("◆2").expect("the text");
    let x = u16::try_from(line(row)[..at].chars().count()).unwrap();
    assert_eq!(buffer[(x, row)].fg, AMBER);
    assert!(buffer[(x, row)].modifier.contains(Modifier::BOLD));
    assert!(line(0).contains("2 need you"), "{}", line(0));
}

#[tokio::test(start_paused = true)]
async fn a_failed_or_missing_check_never_shows_zero_agents() {
    let overview = overview(MIXED).await;
    for size in [(100, 20), (40, 20), (28, 20)] {
        let text = text(&overview, &select(0), size);
        let zero: Vec<_> = text.lines().filter(|l| l.contains("no ag")).collect();
        assert_eq!(zero.len(), 1, "{text}");
        assert!(zero[0].contains("docs"), "{text}");
    }
}

#[tokio::test(start_paused = true)]
async fn long_and_wide_values_stay_in_their_columns() {
    let overview = overview(&[
        (
            "a-very-long-project-name-without-an-end",
            "a-machine-with-a-very-long-name",
            "/waiting/one/two/three/four/five/six/seven/eight/nine/ten/eleven/twelve/thirteen/fourteen",
        ),
        ("日本語のプロジェクト名前です", "vm", "/running/日本語/プロジェクト"),
    ])
    .await;
    assert_snapshot!("long_100", text(&overview, &select(0), (100, 14)));
    assert_snapshot!("long_40", text(&overview, &select(1), (40, 14)));
}

#[tokio::test(start_paused = true)]
async fn the_selected_row_is_visible_in_a_long_list() {
    let names: Vec<String> = (0..30).map(|n| format!("target-{n:02}")).collect();
    let targets: Vec<_> = names
        .iter()
        .map(|name| (name.as_str(), "bdd", "/empty/x"))
        .collect();
    let overview = overview(&targets).await;
    assert_snapshot!("long_list", text(&overview, &select(15), (60, 14)));
    for size in [(28, 8), (32, 9), (60, 14), (200, 50)] {
        for selected in 0..30 {
            let text = text(&overview, &select(selected), size);
            let row = text.lines().find(|line| line.contains('›'));
            assert!(row.is_some_and(|row| row.contains("targe")), "{text}");
            let details = format!("│ target-{selected:02} · orb");
            assert!(text.contains(&details), "{text}");
        }
    }
}

#[tokio::test(start_paused = true)]
async fn each_size_has_a_screen() {
    let mixed = overview(MIXED).await;
    let none = overview(&[]).await;
    let failed = Selector {
        selected: 4,
        failure: Some("mobile: cannot connect: ssh could not connect ".repeat(9)),
        ..Selector::default()
    };
    for width in (1..40).chain([60, 79, 80, 81, 100, 200]) {
        for height in 1..30 {
            for selector in [&select(0), &failed] {
                let text = text(&mixed, selector, (width, height));
                if width >= MIN_SIZE.0 && height >= MIN_SIZE.1 {
                    assert!(text.contains('›'), "{text}");
                    assert!(text.contains("⏎ bdm  t shell  q quit"), "{text}");
                    let wanted = selector.selected != 0
                        || text.contains("◆ api      ◆2 ■8 □3")
                        || text.contains("◆ api      ■2 □1");
                    assert!(wanted, "{text}");
                    let failed = text.contains("✕ mobile: ");
                    assert_eq!(failed, selector.failure.is_some(), "{text}");
                }
            }
            text(&none, &select(0), (width, height));
        }
    }
    assert_snapshot!("smallest", text(&mixed, &failed, MIN_SIZE));
    assert_snapshot!("too_small", text(&mixed, &select(0), (20, 5)));
    assert_snapshot!("no_targets", text(&none, &select(0), (60, 10)));
}

#[test]
fn wraps_text_at_spaces_and_in_long_words() {
    assert_eq!(wrap("one two three", 7), ["one two", "three"]);
    assert_eq!(
        wrap("a /very/long/path", 6),
        ["a", "/very/", "long/p", "ath"]
    );
    assert_eq!(wrap("日本語", 4), ["日本", "語"]);
    assert_eq!(wrap("", 4), [""]);
}

/// Targets and machines whose first check is good or silent, and then no
/// check has a reply.
const SILENT: &[(&str, &str, &str)] = &[
    ("app", "fading", "/fading/app"),
    ("empty", "fading", "/quiet/empty"),
    ("healthy", "bdd", "/waiting/healthy"),
    ("never", "hung", "/silent/never"),
];

/// Runs the checks for `seconds`, as an event loop does.
async fn run(overview: &mut Overview, seconds: u64) {
    let _ = timeout(Duration::from_secs(seconds), async {
        loop {
            overview.changed().await;
        }
    })
    .await;
}

/// The line of a target.
fn row_of<'a>(text: &'a str, name: &str) -> &'a str {
    let is_row = |line: &&str| {
        let start: String = line.chars().skip(7).collect();
        start.starts_with(&format!("{name} "))
    };
    let row = text.lines().find(is_row);
    row.unwrap_or_else(|| panic!("no {name}:\n{text}"))
}

#[tokio::test(start_paused = true)]
async fn a_silent_target_gets_slow_and_then_unresponsive() {
    let mut overview = overview(SILENT).await;
    // `overview` used one millisecond.
    run(&mut overview, 29).await;
    let fresh = text(&overview, &select(0), (100, 24));
    for word in [SLOW, UNRESPONSIVE, "last: ", "cannot", "✕"] {
        assert!(!fresh.contains(word), "{word}\n{fresh}");
    }
    assert!(fresh.contains("Check failed: no reply"), "{fresh}");
    assert!(row_of(&fresh, "never").contains("not checked yet"));

    run(&mut overview, 1).await;
    let slow = text(&overview, &select(0), (100, 24));
    assert_snapshot!("slow_100", slow);
    assert_snapshot!("slow_40", text(&overview, &select(0), (40, 24)));
    // The counts do not move.
    let start = |text: &str| -> String { row_of(text, "app").chars().take(33).collect() };
    assert_eq!(start(&slow), start(&fresh));

    run(&mut overview, 29).await;
    let text_59 = text(&overview, &select(0), (100, 24));
    assert!(!text_59.contains(UNRESPONSIVE), "{text_59}");

    run(&mut overview, 1).await;
    let gone = text(&overview, &select(0), (100, 24));
    assert!(gone.lines().next().unwrap().contains("3 unresponsive"));
    assert_snapshot!("unresponsive_100", gone);
    assert_snapshot!("unresponsive_80", text(&overview, &select(3), (80, 24)));
    assert_snapshot!("unresponsive_28", text(&overview, &select(0), (28, 24)));

    // After a guest, nothing is unresponsive at first.
    overview.suspend();
    advance(Duration::from_secs(500)).await;
    overview.resume();
    let back = text(&overview, &select(0), (100, 24));
    assert!(!back.contains(UNRESPONSIVE) && !back.contains(SLOW));
    assert!(row_of(&back, "app").contains("last: ■1 □2"), "{back}");
    run(&mut overview, 31).await;
    let slow = text(&overview, &select(0), (100, 24));
    let row = row_of(&slow, "app");
    assert!(row.contains("slow · last: ■1 □2"), "{slow}");
}

#[tokio::test(start_paused = true)]
async fn old_counts_have_no_colors() {
    let mut overview = overview(SILENT).await;
    let color = |overview: &Overview, wanted: &str| {
        let terminal = screen(overview, &select(3), (100, 24));
        let buffer = terminal.backend().buffer();
        let is_app = |y: &u16| buffer[(6, *y)].symbol() == "a" && buffer[(7, *y)].symbol() == "p";
        let y = (2..24).find(is_app).expect("the row");
        let x = (10..99).find(|x| buffer[(*x, y)].symbol() == wanted);
        let x = x.unwrap_or_else(|| panic!("no {wanted}:\n{}", terminal.backend()));
        buffer[(x, y)].fg
    };
    for (seconds, agents, beads) in [(0, GREEN, AMBER), (45, GREEN, AMBER), (30, DIM, DIM)] {
        run(&mut overview, seconds).await;
        assert_eq!(color(&overview, "■"), agents);
        assert_eq!(color(&overview, "◐"), beads);
    }
}

#[tokio::test(start_paused = true)]
async fn steady_targets_do_not_change_the_screen() {
    let targets = [MIXED, MACHINES].concat();
    let mut overview = overview(&targets).await;
    let size = (120, 50);
    for selected in 0..targets.len() {
        let first = screen(&overview, &select(selected), size);
        advance(Duration::from_secs(1)).await;
        let next = screen(&overview, &select(selected), size);
        assert_eq!(first.backend().buffer(), next.backend().buffer());
    }

    // The next checks change only the clock times below the list. The silent
    // targets of these lists get slow, so they are not steady.
    let steady = [MIXED[0], MIXED[1], MIXED[2], MIXED[3], MIXED[5]];
    overview = self::overview(&steady).await;
    let mask = |text: String| text.replace("14:32:05", "TIME").replace("14:32:20", "TIME");
    let first = text(&overview, &select(0), size);
    assert!(first.contains("14:32:05"), "{first}");
    for _ in 0..20 {
        run(&mut overview, 1).await;
        let next = text(&overview, &select(0), size);
        assert_eq!(mask(first.clone()), mask(next));
    }
    assert!(text(&overview, &select(0), size).contains("14:32:20"));
}

/// A narrow screen drops DIRECTORY, DISK FREE, BEADS and then ROOT.
#[tokio::test(start_paused = true)]
async fn the_workers_are_the_last_column_of_a_narrow_screen() {
    let overview = overview(MIXED).await;
    let mut last = 0;
    for width in 28..120 {
        let text = text(&overview, &select(0), (width, 24));
        let heads = ["WORKERS", "ROOT", "BEADS", "DISK FREE", "DIRECTORY"];
        let shown: Vec<_> = heads.iter().map(|head| text.contains(head)).collect();
        let count = shown.iter().filter(|shown| **shown).count();
        assert!(shown[..count].iter().all(|shown| *shown), "{text}");
        assert!(count >= last.max(1), "{text}");
        last = count;
    }
    assert_eq!(last, 5);
    assert_snapshot!("mixed_28", text(&overview, &select(0), (28, 24)));
    assert_snapshot!("mixed_40", text(&overview, &select(0), (40, 24)));
}

#[test]
fn an_agent_status_is_a_square_or_the_diamond() {
    let glyphs = states(&AgentCounts::default()).map(|state| (state.label, state.glyph));
    let wanted = [
        ("waiting", '◆'),
        ("running", '■'),
        ("starting", '◧'),
        ("idle", '□'),
        ("unknown", '?'),
    ];
    assert_eq!(glyphs, wanted);
}

#[tokio::test(start_paused = true)]
async fn absent_bead_counts_never_look_like_zero_beads() {
    let overview = overview(&[
        ("full", "bdd", "/running/full"),
        ("none", "bdd", "/empty/none"),
        ("older", "bdd", "/workers/older"),
        ("garbage", "bdd", "/garbage/x"),
        ("stopped", "bdd", "/stopped/x"),
    ])
    .await;
    let size = (240, 30);
    let beads = |selected, name: &str| {
        let text = text(&overview, &select(selected), size);
        assert!(!text.contains("secret"), "{text}");
        let head = text.lines().nth(1).expect("the head");
        let at = head.find("BEADS").expect("the column");
        let start = head[..at].chars().count();
        let cell: String = row_of(&text, name)
            .chars()
            .skip(start)
            .take(BEADS)
            .collect();
        (cell.trim().to_owned(), text)
    };
    for (index, name, cell, words) in [
        (
            0,
            "full",
            "○12 ◐17 ⊘7",
            "beads: 12 ready, 17 in progress, 7 blocked, 19 open, 0 deferred, 40 closed",
        ),
        (
            1,
            "none",
            "none open",
            "beads: 0 ready, 0 in progress, 0 blocked, 0 open, 0 deferred, 0 closed",
        ),
        (
            2,
            "older",
            "",
            "bead counts not available: update bdm in the guest",
        ),
        (
            3,
            "garbage",
            "",
            "bead counts not available: the reply is not the JSON of `bdm beads --json`",
        ),
        (4, "stopped", "", "No good check yet"),
    ] {
        let (shown, text) = beads(index, name);
        assert_eq!(shown, cell, "{text}");
        assert!(text.contains(words), "{text}");
    }
    // The agents of an older guest are as before.
    let text = text(&overview, &select(2), size);
    assert!(row_of(&text, "older").contains("◧1 □2 ?1"), "{text}");
}

/// Loads `config` and runs the first checks.
async fn configured(config: &str) -> Overview {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("config.toml");
    std::fs::write(&path, config).expect("write the file");
    // The error can have a line of the accounts, so a failure does not print it.
    let Ok(targets) = crate::config::load(&path) else {
        panic!("the loader rejected the configuration");
    };
    let mut overview = Overview::new(targets, Arc::new(Fake::default()), test_clock());
    settle(&mut overview).await;
    overview
}

/// Two projects on `cap-a`, which shares its Claude account with `cap-b`.
const ACCOUNTS: &str = r#"
targets.api = { transport = "orb", machine = "cap-a", directory = "/empty/api" }
targets.docs = { transport = "orb", machine = "cap-a", directory = "/empty/docs" }
targets.web = { transport = "ssh", machine = "cap-b", directory = "/empty/web" }
targets.job = { transport = "orb", machine = "cap-other", directory = "/empty/job" }
targets.mix = { transport = "orb", machine = "cap-x", directory = "/empty/mix" }
targets.mix2 = { transport = "orb", machine = "cap-y", directory = "/empty/mix" }
targets.new = { transport = "orb", machine = "cap-new", directory = "/empty/new" }
targets.older = { transport = "orb", machine = "bdd", directory = "/empty/older" }
targets.off = { transport = "orb", machine = "old-machine", directory = "/stopped/x" }
targets.lost = { transport = "orb", machine = "hung", directory = "/offline/x" }

[accounts.claude]
home.targets = ["docs", "web", "off"]
work.targets = ["job"]
mixed.targets = ["mix", "mix2"]
"#;

fn limits_view() -> Selector {
    Selector {
        capacity: Some(Cell::default()),
        ..Selector::default()
    }
}

#[tokio::test(start_paused = true)]
async fn the_limits_show_one_time_for_each_account() {
    let mut overview = configured(ACCOUNTS).await;
    let size = (110, 75);
    let first = text(&overview, &limits_view(), size);
    assert_snapshot!("limits_110", first);
    assert_eq!(first.matches("42.5% used").count(), 1, "{first}");
    // The other values of the shared account and texts of the guest.
    for hidden in ["31% used", "60% used", "secret", "\u{1b}", "\u{202e}"] {
        assert!(!first.contains(hidden), "{hidden:?}\n{first}");
    }
    // The usual screen counts the account with a reached limit.
    let list = text(&overview, &select(0), (110, 30));
    assert!(list.contains("1 at limit"), "{list}");

    // Nothing moves without a new value.
    advance(Duration::from_secs(20)).await;
    assert_eq!(text(&overview, &limits_view(), size), first);

    // Only an account without current values tells that it asks Codex.
    overview.watch_limits(true);
    settle(&mut overview).await;
    let asks = text(&overview, &limits_view(), size);
    assert_eq!(asks.matches("asking Codex for").count(), 1, "{asks}");

    // Without a reply, the values get old and then reset.
    overview.suspend();
    advance(Duration::from_secs(16 * 60)).await;
    let old = text(&overview, &limits_view(), size);
    let wanted = "5-hour window: STALE, seen Dec 31 14:31, 42.5% used, 57.5% left";
    assert!(old.contains(wanted), "{old}");
    advance(Duration::from_secs(120 * 60)).await;
    let reset = text(&overview, &limits_view(), size);
    let wanted = "5-hour window: RESET Dec 31 16:40, the use since then is not known";
    assert!(reset.contains(wanted), "{reset}");
}

#[tokio::test(start_paused = true)]
async fn the_limits_fit_each_size_and_scroll_to_the_end() {
    let overview = configured(ACCOUNTS).await;
    assert_snapshot!("limits_40", text(&overview, &limits_view(), (40, 20)));
    for (width, height) in [MIN_SIZE, (40, 20), (80, 24), (200, 200)] {
        let selector = limits_view();
        let first = text(&overview, &selector, (width, height));
        assert!(first.contains("Claude Code"), "{first}");
        assert!(first.contains("%/q back"), "{first}");
        selector.capacity.as_ref().unwrap().set(usize::MAX);
        let last = text(&overview, &selector, (width, height));
        assert!(last.contains("sessions work."), "{last}");
        // The draw corrected the number, so the next key moves the text.
        assert!(selector.capacity.as_ref().unwrap().get() < 300);
    }
}

#[tokio::test(start_paused = true)]
async fn the_runs_show_what_needs_the_operator_and_count_each_agent_once() {
    let targets = [
        ("app", "bdd", "/trips/app"),
        ("plain", "bdd", "/running/plain"),
        ("older", "bdd", "/workers/older"),
        ("stopped", "bdd", "/stopped/x"),
    ];
    let overview = overview(&targets).await;
    let size = (150, 40);
    let shown = text(&overview, &select(0), size);
    assert_snapshot!("runs_150", shown);
    // One agent waits in a dialog: its run is not a second issue.
    let title = shown.lines().next().unwrap();
    assert!(title.contains(" · 4 need you · "), "{title}");
    assert!(shown.contains("runs: 4 need you, 1 running, 1 queued"));
    // The lines of the machine stay on a small screen with a short list.
    let small = text(&overview, &select(0), (100, 24));
    assert_snapshot!("runs_100", small);
    for line in [
        "app-6 +1 needs help with a bead",
        "OOM kills since the start",
    ] {
        assert!(small.contains(line), "{line}\n{small}");
    }
    // The other targets stay usable.
    assert!(row_of(&shown, "plain").contains("■1 □1"));
    let plain = text(&overview, &select(1), size);
    assert!(!plain.contains("runs"), "{plain}");
    let older = text(&overview, &select(2), (240, 40));
    assert!(older.contains("runs not available: update bdm in the guest"));
    assert!(row_of(&older, "older").contains("◧1 □2 ?1"), "{older}");
    let stopped = text(&overview, &select(3), size);
    assert!(!stopped.contains("runs not available"), "{stopped}");
    // The next target that needs the operator, also from itself.
    assert_eq!(overview.next_waiting(0), Some(0));
    assert_eq!(overview.next_waiting(2), Some(0));
    let calm = self::overview(&targets[1..]).await;
    assert_eq!(calm.next_waiting(0), None);
}

#[tokio::test(start_paused = true)]
async fn an_older_guest_shows_its_voyages_and_never_no_work() {
    let targets = [("app", "bdd", "/courses/app"), ("calm", "bdd", "/calm/x")];
    let overview = overview(&targets).await;
    let size = (240, 40);
    let shown = text(&overview, &select(0), size);
    assert!(shown.lines().next().unwrap().contains("2 need you"));
    for words in [
        "runs, only voyages (update bdm in the guest to see all): 2 need you, 2 running",
        "app-3 needs a decision · Local implementation · 3/4 Verify completeness · attempt 2",
        "implementation finished, run not; Page or API? · ⏎, then W",
    ] {
        assert!(shown.contains(words), "{words}\n{shown}");
    }
    let calm = text(&overview, &select(1), size);
    let none = "runs, only voyages (update bdm in the guest to see all): none open";
    assert!(calm.contains(none), "{calm}");
}

#[tokio::test(start_paused = true)]
async fn the_runs_of_a_guest_that_is_gone_are_old_and_call_for_nobody() {
    let targets = [
        ("runs", "bdd", "/fading/x"),
        ("none", "bdd", "/fading/y"),
        ("plain", "bdd", "/running/p"),
    ];
    let mut overview = overview(&targets).await;
    assert!(overview.rows()[0].needs_operator());
    let shown = text(&overview, &select(0), (150, 40));
    assert!(shown.lines().next().unwrap().contains("4 need you"));
    run(&mut overview, 60).await;
    let shown = text(&overview, &select(0), (150, 40));
    assert!(
        shown.contains("runs at 14:32:05, perhaps old: 4 need you"),
        "{shown}"
    );
    assert!(!shown.lines().next().unwrap().contains("need you"));
    assert!(!shown.contains("⏎, then"), "{shown}");
    assert!(!overview.rows()[0].needs_operator());
    // No run at that time is not no run now.
    let none = text(&overview, &select(1), (150, 40));
    assert!(none.contains("runs at 14:32:05, perhaps old: none open"));
    assert!(overview.rows()[2].reading().is_current);
}

#[tokio::test(start_paused = true)]
async fn the_text_of_a_run_cannot_change_the_screen() {
    let overview = overview(&[("app", "bdd", "/hostile/app")]).await;
    let shown = text(&overview, &select(0), (150, 40));
    assert!(shown.contains("?[31mred?"), "{shown}");
    assert!(!shown.contains(['\u{1b}', '\u{202e}']));
}

//! The checks of the overview with a fake transport and paused time.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use async_trait::async_trait;
use beadmux_bridge::config::{Target, TransportKind};
use beadmux_bridge::overview::{CHECK_INTERVAL, CheckError, MAX_CHECKS, Overview, TargetState};
use beadmux_bridge::summary::{AgentCounts, InvalidReply};
use beadmux_bridge::transport::{GuestProgram, OpenError, StatusError, StatusLimits, Transport};
use tokio::time::{Instant, sleep, timeout};

const LS: &str = include_str!("fixtures/ls.json");
const SECOND: Duration = Duration::from_secs(1);

type Reply = Result<Vec<u8>, StatusError>;

/// Gives the replies of the test after their delays. A target without a reply
/// hangs until the time limit.
#[derive(Default)]
struct Fake(Mutex<Log>);

#[derive(Default)]
struct Log {
    replies: HashMap<String, VecDeque<(Duration, Reply)>>,
    started: Vec<String>,
    active: usize,
    max_active: usize,
}

/// One request that runs. The drop is its end or its cancellation.
struct Active<'a>(&'a Fake);

impl Drop for Active<'_> {
    fn drop(&mut self) {
        self.0.log().active -= 1;
    }
}

impl Fake {
    fn log(&self) -> MutexGuard<'_, Log> {
        self.0.lock().expect("no panic with the lock")
    }

    fn reply(&self, target: &str, delay: Duration, reply: Reply) {
        let mut log = self.log();
        let replies = log.replies.entry(target.to_owned()).or_default();
        replies.push_back((delay, reply));
    }

    /// The number of requests for `target` until now.
    fn started(&self, target: &str) -> usize {
        let log = self.log();
        log.started.iter().filter(|name| *name == target).count()
    }

    fn active(&self) -> usize {
        self.log().active
    }
}

#[async_trait]
impl Transport for Fake {
    async fn status(&self, target: &Target, limits: StatusLimits) -> Reply {
        let name = target.name.as_str().to_owned();
        let reply = {
            let mut log = self.log();
            log.active += 1;
            log.max_active = log.max_active.max(log.active);
            let reply = log.replies.get_mut(&name).and_then(VecDeque::pop_front);
            log.started.push(name);
            reply
        };
        let _active = Active(self);
        match reply {
            Some((delay, reply)) => {
                sleep(delay).await;
                reply
            }
            None => {
                sleep(limits.timeout).await;
                Err(StatusError::TimedOut)
            }
        }
    }

    async fn open(&self, _: &Target, _: GuestProgram) -> Result<(), OpenError> {
        unreachable!("a check never opens a program")
    }
}

fn open(names: &[&str]) -> (Arc<Fake>, Overview) {
    let targets = names
        .iter()
        .map(|name| Target {
            name: (*name).to_owned().try_into().expect("a good value"),
            transport: TransportKind::Orb,
            machine: "vm".to_owned().try_into().expect("a good value"),
            directory: format!("/{name}").try_into().expect("a good value"),
        })
        .collect();
    let fake = Arc::new(Fake::default());
    let overview = Overview::new(targets, Arc::clone(&fake) as Arc<dyn Transport>);
    (fake, overview)
}

fn waiting(number: usize) -> Reply {
    let row = r#"{"session": "bdm-same", "status": "waiting"}"#;
    Ok(format!("[{}]", vec![row; number].join(",")).into_bytes())
}

/// The number of waiting agents when the row is current.
fn current(overview: &Overview, row: usize) -> Option<usize> {
    match overview.rows()[row].state() {
        TargetState::Current(counted) => Some(counted.counts.waiting),
        _ => None,
    }
}

/// Runs the checks for `time`, as an event loop does.
async fn run(overview: &mut Overview, time: Duration) {
    let _ = timeout(time, async {
        loop {
            overview.changed().await;
        }
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_hung_target_does_not_delay_the_others() {
    let (fake, mut overview) = open(&["hung", "slow", "fast"]);
    fake.reply("slow", 2 * SECOND, waiting(1));
    fake.reply("fast", SECOND, waiting(2));
    assert!(overview.rows().iter().all(|row| row.is_checking()));

    // The replies come in a different order than the requests.
    let start = Instant::now();
    overview.changed().await;
    assert_eq!(start.elapsed(), SECOND);
    assert_eq!(current(&overview, 2), Some(2));
    assert_eq!(overview.rows()[1].state(), &TargetState::NotChecked);

    overview.changed().await;
    assert_eq!(start.elapsed(), 2 * SECOND);
    assert_eq!(current(&overview, 1), Some(1));
    assert_eq!(overview.rows()[0].state(), &TargetState::NotChecked);
    assert!(overview.rows()[0].is_checking());
    assert!(!overview.rows()[1].is_checking());

    overview.changed().await;
    assert_eq!(start.elapsed(), StatusLimits::default().timeout);
    assert_eq!(
        overview.rows()[0].state(),
        &TargetState::Failed {
            error: StatusError::TimedOut.into(),
            last_good: None,
        }
    );
}

#[tokio::test(start_paused = true)]
async fn the_event_loop_gets_its_input_while_a_target_hangs() {
    let (fake, mut overview) = open(&["hung"]);
    let start = Instant::now();
    for _ in 0..5 {
        tokio::select! {
            () = sleep(SECOND) => {}
            () = overview.changed() => panic!("the target hangs"),
        }
    }
    assert_eq!(start.elapsed(), 5 * SECOND);

    // The cancelled calls did not stop or repeat the check.
    overview.changed().await;
    assert_eq!(start.elapsed(), StatusLimits::default().timeout);
    assert_eq!(fake.started("hung"), 1);
}

#[tokio::test(start_paused = true)]
async fn a_failure_keeps_the_last_good_counts_and_recovers() {
    let failures = [
        StatusError::Stopped,
        StatusError::Unavailable {
            reason: "no network".to_owned(),
        },
        StatusError::CommandFailed {
            code: Some(1),
            reason: "`bdm` had exit code 1".to_owned(),
        },
        StatusError::TimedOut,
        StatusError::OutputTooLarge,
    ];
    let (fake, mut overview) = open(&["a"]);
    fake.reply("a", SECOND, waiting(3));
    for error in &failures {
        fake.reply("a", SECOND, Err(error.clone()));
    }
    fake.reply("a", SECOND, Ok(b"{".to_vec()));
    fake.reply("a", SECOND, Ok(b"[]".to_vec()));

    overview.changed().await;
    let TargetState::Current(good) = *overview.rows()[0].state() else {
        panic!("the first check is good");
    };
    assert_eq!(good.counts.waiting, 3);

    let errors = failures.into_iter().map(CheckError::from);
    for error in errors.chain([InvalidReply.into()]) {
        overview.changed().await;
        assert_eq!(
            overview.rows()[0].state(),
            &TargetState::Failed {
                error,
                last_good: Some(good),
            }
        );
    }
    assert!(good.at.elapsed() >= 6 * CHECK_INTERVAL);

    overview.changed().await;
    let TargetState::Current(empty) = overview.rows()[0].state() else {
        panic!("the last check is good");
    };
    assert_eq!(empty.counts, AgentCounts::default());
}

#[tokio::test(start_paused = true)]
async fn the_checks_repeat_while_the_overview_is_visible() {
    let (fake, mut overview) = open(&["a"]);
    for number in 1..=3 {
        fake.reply("a", SECOND, waiting(number));
    }
    let start = Instant::now();
    for number in 1..=3 {
        overview.changed().await;
        assert_eq!(current(&overview, 0), Some(number));
    }
    assert_eq!(start.elapsed(), 3 * SECOND + 2 * CHECK_INTERVAL);
}

#[tokio::test(start_paused = true)]
async fn repeated_refreshes_make_one_check() {
    let (fake, mut overview) = open(&["a"]);
    fake.reply("a", 3 * SECOND, waiting(1));
    fake.reply("a", SECOND, waiting(2));

    // During a check.
    for _ in 0..3 {
        overview.refresh();
        run(&mut overview, SECOND / 2).await;
    }
    overview.changed().await;
    assert_eq!(fake.started("a"), 1);
    assert_eq!(current(&overview, 0), Some(1));

    // Between two checks.
    let start = Instant::now();
    overview.refresh();
    overview.refresh();
    assert!(overview.rows()[0].is_checking());
    overview.changed().await;
    assert_eq!(start.elapsed(), SECOND);
    assert_eq!(current(&overview, 0), Some(2));
    run(&mut overview, CHECK_INTERVAL - SECOND).await;
    assert_eq!(fake.started("a"), 2);
}

#[tokio::test(start_paused = true)]
async fn the_number_of_checks_has_a_limit() {
    let names: Vec<String> = (0..2 * MAX_CHECKS + 1).map(|n| format!("t{n}")).collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let (fake, mut overview) = open(&names);
    for name in &names {
        fake.reply(name, SECOND, waiting(1));
    }
    let start = Instant::now();
    for _ in &names {
        overview.changed().await;
    }
    assert_eq!(start.elapsed(), 3 * SECOND);
    assert_eq!(fake.log().max_active, MAX_CHECKS);
    assert!((0..names.len()).all(|row| current(&overview, row) == Some(1)));
}

#[tokio::test(start_paused = true)]
async fn suspend_cancels_the_checks_and_resume_starts_new_ones() {
    let (fake, mut overview) = open(&["good", "slow"]);
    fake.reply("good", SECOND, waiting(1));
    fake.reply("slow", 5 * SECOND, waiting(7));
    overview.changed().await;
    assert_eq!(fake.active(), 1);

    overview.suspend();
    assert_eq!(fake.active(), 0);
    let TargetState::Stale(counted) = overview.rows()[0].state() else {
        panic!("the counts are stale");
    };
    assert_eq!(counted.counts.waiting, 1);

    // No check starts, and the reply of the cancelled check has no effect.
    overview.refresh();
    run(&mut overview, 10 * CHECK_INTERVAL).await;
    assert_eq!((fake.started("good"), fake.started("slow")), (1, 1));
    assert_eq!(overview.rows()[1].state(), &TargetState::NotChecked);

    fake.reply("good", 2 * SECOND, waiting(2));
    fake.reply("slow", SECOND, waiting(8));
    overview.resume();
    assert!(overview.rows().iter().all(|row| row.is_checking()));
    let start = Instant::now();
    overview.changed().await;
    assert_eq!(current(&overview, 1), Some(8));
    assert!(matches!(overview.rows()[0].state(), TargetState::Stale(_)));
    overview.changed().await;
    assert_eq!(current(&overview, 0), Some(2));
    assert_eq!(start.elapsed(), 2 * SECOND);
}

#[tokio::test(start_paused = true)]
async fn the_drop_of_the_overview_cancels_the_checks() {
    let (fake, mut overview) = open(&["a", "b"]);
    run(&mut overview, SECOND).await;
    assert_eq!(fake.active(), 2);
    drop(overview);
    assert_eq!(fake.active(), 0);
}

#[tokio::test(start_paused = true)]
async fn a_row_has_no_text_of_the_guest() {
    let (fake, mut overview) = open(&["good", "bad"]);
    fake.reply("good", SECOND, Ok(LS.into()));
    let bad = "[{\"status\": \"\u{1b}[31mbdm-app-1 secret-project\", \"session\": ";
    fake.reply("bad", SECOND, Ok(bad.into()));
    overview.changed().await;
    overview.changed().await;

    let rows = overview.rows();
    let TargetState::Failed { error, .. } = rows[1].state() else {
        panic!("the reply is malformed");
    };
    assert_eq!(
        error.to_string(),
        "the reply is not the JSON of `bdm ls --json`"
    );
    let text = format!("{:?} {:?} {error}", rows[0].state(), rows[1].state());
    for private in ["\u{1b}", "\\u{1b}", "bdm-app", "secret-project"] {
        assert!(!text.contains(private), "{text}");
    }
}

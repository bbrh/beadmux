//! The checks of the overview with a fake transport and paused time.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use async_trait::async_trait;
use beadmux_bridge::clock;
use beadmux_bridge::config::{Accounts, GuestDirectory, Machine, Provider, Target, TransportKind};
use beadmux_bridge::overview::{
    CHECK_INTERVAL, CheckError, CheckState, Condition, LIMITS_INTERVAL, MAX_CHECKS, Overview,
    TargetState, WATCH_INTERVAL,
};
use beadmux_bridge::resources::Resources;
use beadmux_bridge::summary::{Agents, InvalidReply};
use beadmux_bridge::transport::{
    GuestProgram, LimitsFrom, OpenError, RunsFrom, RunsReply, StatusError, StatusLimits,
    StatusReply, Transport,
};
use tokio::time::{Instant, sleep, timeout};

const LS: &str = include_str!("fixtures/ls.json");
const BEADS: &str = include_str!("fixtures/beads.json");
const RUNS: &str = include_str!("fixtures/runs.json");
const VOYAGES: &str = include_str!("fixtures/voyages.json");
const CAPACITY: &str = include_str!("fixtures/capacity.json");
const RESOURCES: &str = include_str!("fixtures/resources.json");
const SECOND: Duration = Duration::from_secs(1);

type Reply = Result<Vec<u8>, StatusError>;

/// Gives the replies of the test after their delays. A target without a reply
/// hangs until the time limit. The key of a machine is `<transport> <name>`.
/// The machine `vm` always hangs and is not in the log, because the tests of
/// the targets do not use its resources.
#[derive(Default)]
struct Fake(Mutex<Log>);

#[derive(Default)]
struct Log {
    replies: HashMap<String, VecDeque<(Duration, Reply)>>,
    /// The replies for the bead counts. Without one, the reply is good.
    beads: HashMap<String, VecDeque<Reply>>,
    /// The replies for the runs. Without one, the reply is good.
    runs: HashMap<String, VecDeque<Result<RunsReply, StatusError>>>,
    /// The `from` of each status request.
    runs_from: Vec<RunsFrom>,
    started: Vec<String>,
    active: usize,
    max_active: usize,
    directories: Vec<Vec<String>>,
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

    /// Adds a good reply for the agents with this reply for the beads.
    fn reply_beads(&self, target: &str, beads: Reply) {
        self.reply(target, SECOND, waiting(1));
        let mut log = self.log();
        let replies = log.beads.entry(target.to_owned()).or_default();
        replies.push_back(beads);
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
    async fn status(
        &self,
        target: &Target,
        runs: RunsFrom,
        limits: StatusLimits,
    ) -> Result<StatusReply, StatusError> {
        let name = target.name.as_str();
        self.log().runs_from.push(runs);
        let agents = self.request(name.to_owned(), limits).await?;
        let beads = self.log().beads.get_mut(name).and_then(VecDeque::pop_front);
        let beads = beads.unwrap_or_else(|| Ok(BEADS.into()));
        let mut log = self.log();
        let runs = log.runs.get_mut(name).and_then(VecDeque::pop_front);
        let runs = runs.unwrap_or_else(|| Ok(RunsReply::Runs(RUNS.into())));
        Ok(StatusReply {
            agents,
            beads,
            runs,
        })
    }

    async fn resources(
        &self,
        machine: &Machine,
        directories: &[GuestDirectory],
        limits: StatusLimits,
    ) -> Reply {
        if machine.name.as_str() == "vm" {
            return std::future::pending().await;
        }
        let directories = directories.iter().map(ToString::to_string).collect();
        self.log().directories.push(directories);
        self.request(machine.to_string(), limits).await
    }

    /// The key is `limits <machine>`, or `ask <machine>` for a question to
    /// Codex. Without a reply of the test, the reply is good.
    async fn capacity(
        &self,
        machine: &Machine,
        _: &[GuestDirectory],
        from: LimitsFrom,
        limits: StatusLimits,
    ) -> Reply {
        if machine.name.as_str() == "vm" {
            return std::future::pending().await;
        }
        let kind = match from {
            LimitsFrom::Store => "limits",
            LimitsFrom::Providers => "ask",
        };
        let name = format!("{kind} {machine}");
        let has_reply = self.log().replies.get(&name).is_some_and(|r| !r.is_empty());
        if !has_reply {
            self.log().started.push(name);
            return Ok(CAPACITY.into());
        }
        self.request(name, limits).await
    }

    async fn open(&self, _: &Target, _: GuestProgram) -> Result<(), OpenError> {
        unreachable!("a check never opens a program")
    }
}

impl Fake {
    async fn request(&self, name: String, limits: StatusLimits) -> Reply {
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
}

fn open(names: &[&str]) -> (Arc<Fake>, Overview) {
    let directories: Vec<_> = names.iter().map(|name| format!("/{name}")).collect();
    let targets: Vec<_> = names
        .iter()
        .zip(&directories)
        .map(|(name, directory)| (*name, TransportKind::Orb, "vm", directory.as_str()))
        .collect();
    open_on(&targets)
}

/// Opens targets with a name, a transport, a machine and a directory.
fn open_on(targets: &[(&str, TransportKind, &str, &str)]) -> (Arc<Fake>, Overview) {
    let targets = targets
        .iter()
        .map(|(name, transport, machine, directory)| Target {
            name: (*name).to_owned().try_into().expect("a good value"),
            transport: *transport,
            machine: (*machine).to_owned().try_into().expect("a good value"),
            directory: (*directory).to_owned().try_into().expect("a good value"),
            accounts: Accounts::default(),
        })
        .collect();
    let fake = Arc::new(Fake::default());
    let overview = Overview::new(
        targets,
        Arc::clone(&fake) as Arc<dyn Transport>,
        clock::host(),
    );
    (fake, overview)
}

fn waiting(number: usize) -> Reply {
    let row = r#"{"session": "bdm-same", "status": "waiting"}"#;
    Ok(format!("[{}]", vec![row; number].join(",")).into_bytes())
}

/// The number of waiting agents when the row is current.
fn current(overview: &Overview, row: usize) -> Option<usize> {
    match overview.rows()[row].state() {
        TargetState::Current(counted) => Some(counted.value.all().waiting),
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
    assert_eq!(fake.active(), 1);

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
    assert_eq!(good.value.all().waiting, 3);

    let errors = failures.into_iter().map(CheckError::from);
    for error in errors.chain([InvalidReply::Agents.into()]) {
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
    assert_eq!(empty.value, Agents::default());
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
    assert_eq!(counted.value.all().waiting, 1);

    // No check starts, and the reply of the cancelled check has no effect.
    overview.refresh();
    run(&mut overview, 10 * CHECK_INTERVAL).await;
    assert_eq!((fake.started("good"), fake.started("slow")), (1, 1));
    assert_eq!(overview.rows()[1].state(), &TargetState::NotChecked);

    fake.reply("good", 2 * SECOND, waiting(2));
    fake.reply("slow", SECOND, waiting(8));
    overview.resume();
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

#[tokio::test(start_paused = true)]
async fn a_failure_of_the_bead_counts_does_not_fail_the_agents() {
    let (fake, mut overview) = open(&["a"]);
    let failed = |code| {
        Err(StatusError::CommandFailed {
            code: Some(code),
            reason: format!("`bdm beads --json` had exit code {code}"),
        })
    };
    let bad = |text: &str| Ok(text.as_bytes().to_vec());
    let replies = [
        (failed(2), "update bdm in the guest"),
        (
            failed(1),
            "the command in the guest failed: `bdm beads --json` had exit code 1",
        ),
        (Err(StatusError::TimedOut), "no reply in the time limit"),
        (Err(StatusError::OutputTooLarge), "the reply is too large"),
        (bad(""), "the reply is not the JSON"),
        (
            bad("{\"version\": 1, \"ready\": 3}"),
            "the reply is not the JSON",
        ),
        (bad("\u{1b}[31msecret"), "the reply is not the JSON"),
        (
            Ok(BEADS.replace("\"version\": 1", "\"version\": 2").into()),
            "the reply is not the JSON",
        ),
        (
            Ok(BEADS.replace("12", "\"secret\"").into()),
            "the reply is not the JSON",
        ),
    ];
    fake.reply_beads("a", Ok(BEADS.into()));
    overview.changed().await;
    let CheckState::Current(first) = *overview.rows()[0].beads() else {
        panic!("the counts are good");
    };
    let counts = first.value;
    assert_eq!(
        (counts.ready, counts.in_progress, counts.blocked),
        (12, 17, 7)
    );
    assert_eq!((counts.open, counts.deferred, counts.closed), (19, 1, 276));
    assert_eq!(overview.rows()[0].beads_error(), None);

    for (reply, reason) in replies {
        fake.reply_beads("a", reply);
        overview.changed().await;
        let row = &overview.rows()[0];
        assert_eq!(current(&overview, 0), Some(1), "{reason}");
        assert_eq!(row.beads().last_good(), Some(&first));
        let error = row.beads_error().expect("a reason").to_string();
        assert!(error.starts_with(reason), "{error}");
        assert!(!error.contains("secret"), "{error}");
    }

    // A failure of the full check is not a failure of the counts only.
    fake.reply("a", SECOND, Err(StatusError::Stopped));
    overview.changed().await;
    let row = &overview.rows()[0];
    assert!(matches!(row.beads(), CheckState::Failed { .. }));
    assert_eq!(row.beads_error(), None);

    fake.reply_beads("a", Ok(BEADS.into()));
    overview.changed().await;
    assert!(matches!(overview.rows()[0].beads(), CheckState::Current(_)));
    overview.suspend();
    assert!(matches!(overview.rows()[0].beads(), CheckState::Stale(_)));
    assert!(!overview.rows()[0].beads_reading().is_current);
}

impl Fake {
    /// Adds a good reply for the agents with this reply for the runs.
    fn reply_runs(&self, target: &str, runs: Result<RunsReply, StatusError>) {
        self.reply(target, SECOND, waiting(1));
        let mut log = self.log();
        let replies = log.runs.entry(target.to_owned()).or_default();
        replies.push_back(runs);
    }
}

#[tokio::test(start_paused = true)]
async fn a_failure_of_the_runs_fails_nothing_else() {
    let (fake, mut overview) = open(&["a"]);
    let runs = |text: &str| Ok(RunsReply::Runs(text.into()));
    fake.reply_runs("a", runs(RUNS));
    overview.changed().await;
    let row = &overview.rows()[0];
    let first = row.runs().last_good().expect("the runs").clone();
    assert_eq!(first.value.runs.len(), 6);
    // No run has the agent of this reply, because it has no name.
    assert_eq!(row.attention(), 5);
    for (reply, reason, attention) in [
        (
            Err(StatusError::CommandFailed {
                code: Some(1),
                reason: "`bdm run summary --json` had exit code 1".to_owned(),
            }),
            "the command in the guest failed",
            1,
        ),
        // The next check can be good, so the last runs still count.
        (Err(StatusError::TimedOut), "no reply in the time limit", 5),
        (runs("secret"), "the reply is not the JSON", 1),
        (
            runs(&RUNS.replacen("\"version\": 1", "\"version\": 2", 1)),
            "the reply is not the JSON of `bdm run summary",
            1,
        ),
    ] {
        fake.reply_runs("a", reply);
        overview.changed().await;
        let row = &overview.rows()[0];
        assert_eq!(current(&overview, 0), Some(1), "{reason}");
        assert!(matches!(row.beads(), CheckState::Current(_)));
        assert_eq!(row.runs().last_good(), Some(&first));
        let error = row.runs_error().expect("a reason").to_string();
        assert!(error.starts_with(reason), "{error}");
        assert!(!error.contains("secret"));
        assert_eq!(row.attention(), attention, "{reason}");
    }
    fake.reply_runs("a", runs(RUNS));
    overview.changed().await;
    assert!(overview.rows()[0].needs_operator());
    overview.suspend();
    assert!(matches!(overview.rows()[0].runs(), CheckState::Stale(_)));
    assert!(!overview.rows()[0].needs_operator());
}

/// No check repeats a command that the guest does not know, until the
/// operator can have updated the guest.
#[tokio::test(start_paused = true)]
async fn an_older_guest_gets_each_unknown_command_one_time() {
    use RunsFrom::{Any, Nothing, Voyages};
    let (fake, mut overview) = open(&["a"]);
    let voyages = || Ok(RunsReply::Voyages(VOYAGES.into()));
    for reply in [
        voyages(),
        voyages(),
        // A failure of a command is no news about the guest.
        Err(StatusError::TimedOut),
        voyages(),
    ] {
        let is_good = reply.is_ok();
        fake.reply_runs("a", reply);
        overview.changed().await;
        let row = &overview.rows()[0];
        assert_eq!(row.runs_error().is_none(), is_good);
        let good = row.runs().last_good().expect("the voyages");
        assert!(good.value.is_partial);
        assert_eq!(good.value.runs.len(), 4);
    }
    assert_eq!(fake.log().runs_from, [Any, Voyages, Voyages, Voyages]);

    // After a refresh, the guest has no courses either.
    overview.refresh();
    for _ in 0..2 {
        fake.reply_runs("a", Ok(RunsReply::Unsupported));
        overview.changed().await;
        let error = overview.rows()[0].runs_error().expect("a reason");
        assert_eq!(*error, CheckError::NoRuns);
        assert_eq!(current(&overview, 0), Some(1));
    }
    assert_eq!(fake.log().runs_from[4..], [Any, Nothing]);

    // The operator updated the guest and returned from it.
    overview.suspend();
    overview.resume();
    for _ in 0..2 {
        fake.reply_runs("a", Ok(RunsReply::Runs(RUNS.into())));
        overview.changed().await;
    }
    assert_eq!(fake.log().runs_from[6..], [Any, Any]);
    let good = overview.rows()[0].runs().last_good().expect("the runs");
    assert!(!good.value.is_partial);
}

/// A reply with one sample for each of `disks`, and `kills` OOM kills.
fn sample(disks: &[u64], kills: u64) -> Reply {
    let samples = disks.iter().map(|free| {
        RESOURCES
            .replace("31933050880", &free.to_string())
            .replace("\"oom_kills\": 2", &format!("\"oom_kills\": {kills}"))
    });
    Ok(samples.collect::<String>().into_bytes())
}

fn resources(overview: &Overview, machine: usize) -> Option<&Resources> {
    match overview.machines()[machine].resources() {
        CheckState::Current(good) => Some(&good.value),
        _ => None,
    }
}

#[tokio::test(start_paused = true)]
async fn each_machine_has_one_query_for_all_its_targets() {
    use TransportKind::{Orb, Ssh};
    let (fake, mut overview) = open_on(&[
        ("a", Orb, "one", "/a"),
        ("b", Orb, "two", "/b"),
        ("c", Orb, "one", "~/c"),
        ("d", Ssh, "one", "/a"),
        ("e", Orb, "one", "/a"),
    ]);
    fake.reply("orb one", SECOND, sample(&[10, 20], 2));
    fake.reply("orb two", SECOND, sample(&[30], 2));
    fake.reply("ssh one", SECOND, sample(&[40], 2));
    run(&mut overview, 2 * SECOND).await;

    let rows = overview.rows();
    let names: Vec<_> = rows.iter().map(|row| row.target().name.as_str()).collect();
    assert_eq!(names, ["a", "c", "e", "b", "d"]);
    let machines: Vec<_> = overview
        .machines()
        .iter()
        .map(|machine| machine.machine().to_string())
        .collect();
    assert_eq!(machines, ["orb one", "orb two", "ssh one"]);
    for machine in &machines {
        assert_eq!(fake.started(machine), 1, "{machine}");
    }
    assert_eq!(
        fake.log().directories,
        [vec!["/a", "~/c"], vec!["/b"], vec!["/a"]]
    );
    let disks: Vec<_> = rows
        .iter()
        .map(|row| {
            let sample = resources(&overview, row.machine()).expect("a sample");
            row.disk(sample).expect("a disk").available_bytes
        })
        .collect();
    assert_eq!(disks, [10, 20, 10, 30, 40]);
}

#[tokio::test(start_paused = true)]
async fn machines_that_hang_delay_no_target_and_no_other_check() {
    let names: Vec<String> = (0..=MAX_CHECKS).map(|n| format!("m{n}")).collect();
    let targets: Vec<_> = names
        .iter()
        .map(|name| (name.as_str(), TransportKind::Orb, name.as_str(), "/p"))
        .collect();
    let (fake, mut overview) = open_on(&targets);
    for name in &names {
        fake.reply(name, SECOND, waiting(1));
    }
    run(&mut overview, 3 * SECOND).await;
    assert!((0..names.len()).all(|row| current(&overview, row) == Some(1)));
    assert!((0..names.len()).all(|machine| resources(&overview, machine).is_none()));
}

#[tokio::test(start_paused = true)]
async fn a_failed_machine_check_keeps_the_last_sample_and_the_agents() {
    let failures = [
        (StatusError::Stopped, StatusError::Stopped.into()),
        (
            StatusError::CommandFailed {
                code: Some(2),
                reason: "exit code 2".to_owned(),
            },
            CheckError::NoResources,
        ),
        (StatusError::TimedOut, StatusError::TimedOut.into()),
    ];
    for (failure, expected) in failures {
        let (fake, mut overview) = open_on(&[("a", TransportKind::Orb, "one", "/a")]);
        for _ in 0..2 {
            fake.reply("a", SECOND, waiting(1));
        }
        fake.reply("orb one", SECOND, sample(&[1], 2));
        fake.reply("orb one", SECOND, Err(failure));
        run(&mut overview, 2 * SECOND).await;
        assert!(resources(&overview, 0).is_some());
        run(&mut overview, CHECK_INTERVAL).await;
        let CheckState::Failed { error, last_good } = overview.machines()[0].resources() else {
            panic!("the check failed");
        };
        assert_eq!(*error, expected);
        assert!(last_good.is_some());
        assert_eq!(current(&overview, 0), Some(1));
    }
}

#[tokio::test(start_paused = true)]
async fn a_new_oom_kill_shows_once_and_also_after_a_guest() {
    let (fake, mut overview) = open_on(&[("a", TransportKind::Orb, "one", "/a")]);
    for kills in [2, 2, 3, 3] {
        fake.reply("orb one", SECOND, sample(&[1], kills));
    }
    let new = |overview: &Overview| overview.machines()[0].new_kills().map(|new| new.count);
    run(&mut overview, 2 * SECOND).await;
    assert_eq!(new(&overview), None);
    run(&mut overview, CHECK_INTERVAL + SECOND).await;
    assert_eq!(new(&overview), None);

    // The base stays while a guest has the terminal.
    overview.suspend();
    assert!(matches!(
        overview.machines()[0].resources(),
        CheckState::Stale(_)
    ));
    let started = fake.started("orb one");
    run(&mut overview, 10 * CHECK_INTERVAL).await;
    assert_eq!(fake.started("orb one"), started);
    overview.resume();
    run(&mut overview, 2 * SECOND).await;
    assert_eq!(new(&overview), Some(1));
    run(&mut overview, CHECK_INTERVAL + SECOND).await;
    assert_eq!(fake.started("orb one"), 4);
    assert_eq!(new(&overview), Some(1));
}

/// Runs the checks until `time` after `start`.
async fn run_to(overview: &mut Overview, start: Instant, time: u64) {
    run(overview, start + Duration::from_secs(time) - Instant::now()).await;
}

const LIMITS: [(u64, Condition<'static>); 6] = [
    (0, Condition::Fresh),
    (29, Condition::Fresh),
    (30, Condition::Slow),
    (59, Condition::Slow),
    (60, Condition::Unresponsive),
    (600, Condition::Unresponsive),
];

#[tokio::test(start_paused = true)]
async fn silence_is_slow_after_30_and_unresponsive_after_60_seconds() {
    let (fake, mut overview) = open_on(&[
        ("lost", TransportKind::Orb, "one", "/a"),
        ("never", TransportKind::Orb, "two", "/b"),
    ]);
    let refused = || {
        Err(StatusError::Unavailable {
            reason: "no network".to_owned(),
        })
    };
    // The first check is good. Then the checks have no reply, in both forms.
    fake.reply("lost", Duration::ZERO, waiting(1));
    fake.reply("lost", Duration::ZERO, refused());
    fake.reply("orb one", Duration::ZERO, sample(&[1], 0));
    fake.reply("never", Duration::ZERO, refused());
    let start = Instant::now();
    for (time, condition) in LIMITS {
        run_to(&mut overview, start, time).await;
        let (rows, machines) = (overview.rows(), overview.machines());
        let (lost, never) = (rows[0].reading(), rows[1].reading());
        assert_eq!(lost.condition, condition, "{time}");
        assert_eq!(never.condition, condition, "{time}");
        assert_eq!(machines[0].reading().condition, condition, "{time}");
        assert_eq!(machines[1].reading().condition, condition, "{time}");
        // The old values stay, and they are current until the last limit.
        assert_eq!(lost.last_good.expect("a value").value.all().waiting, 1);
        assert_eq!(lost.is_current, time < 60, "{time}");
        assert!(never.last_good.is_none() && !never.is_current);
    }

    // One good check is sufficient.
    fake.reply("lost", Duration::ZERO, waiting(2));
    overview.refresh();
    run(&mut overview, CHECK_INTERVAL).await;
    let lost = overview.rows()[0].reading();
    assert!(lost.is_current && lost.condition == Condition::Fresh);
}

#[tokio::test(start_paused = true)]
async fn a_healthy_target_with_slow_replies_is_never_slow() {
    let (fake, mut overview) = open(&["a"]);
    for _ in 0..20 {
        fake.reply("a", Duration::from_millis(9_900), waiting(1));
    }
    run(&mut overview, 10 * SECOND).await;
    for _ in 0..200 {
        run(&mut overview, SECOND).await;
        let reading = overview.rows()[0].reading();
        assert!(reading.is_current && reading.condition == Condition::Fresh);
    }
}

#[tokio::test(start_paused = true)]
async fn a_definite_failure_shows_at_once() {
    let errors = [
        Err(StatusError::Stopped),
        Err(StatusError::CommandFailed {
            code: Some(1),
            reason: "exit code 1".to_owned(),
        }),
        Err(StatusError::OutputTooLarge),
        Ok(b"{".to_vec()),
    ];
    for error in errors {
        let (fake, mut overview) = open(&["a"]);
        fake.reply("a", Duration::ZERO, waiting(1));
        fake.reply("a", Duration::ZERO, error);
        run(&mut overview, CHECK_INTERVAL + SECOND).await;
        let reading = overview.rows()[0].reading();
        assert!(matches!(reading.condition, Condition::Failed(_)));
        assert!(!reading.is_current && reading.last_good.is_some());
        // Then the checks have no reply: the last good check is old.
        run(&mut overview, 60 * SECOND).await;
        let condition = overview.rows()[0].reading().condition;
        assert_eq!(condition, Condition::Unresponsive);
    }
}

#[tokio::test(start_paused = true)]
async fn the_time_starts_again_after_a_guest() {
    let (fake, mut overview) = open(&["good", "lost", "never"]);
    fake.reply("good", Duration::ZERO, waiting(1));
    fake.reply("lost", Duration::ZERO, waiting(1));
    run(&mut overview, 70 * SECOND).await;
    overview.suspend();
    run(&mut overview, 500 * SECOND).await;
    overview.resume();
    let start = Instant::now();
    fake.reply("good", SECOND, waiting(2));
    for (time, condition) in LIMITS {
        run_to(&mut overview, start, time).await;
        let rows = overview.rows();
        for row in &rows[1..] {
            let reading = row.reading();
            assert_eq!(reading.condition, condition, "{time}");
            // Also a failed check does not make the old counts current.
            assert!(!reading.is_current, "{time}");
        }
        let good = rows[0].reading();
        match time {
            0 => assert!(!good.is_current && good.condition == Condition::Fresh),
            29 => assert!(good.is_current),
            _ => {}
        }
    }
}

/// Two projects on `one`, which shares its accounts with `two`. The accounts of
/// `three` are not known.
fn open_accounts() -> (Arc<Fake>, Overview) {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("config.toml");
    let text = r#"
targets.a = { transport = "orb", machine = "one", directory = "/a" }
targets.b = { transport = "orb", machine = "one", directory = "/b" }
targets.c = { transport = "orb", machine = "two", directory = "/c" }
targets.d = { transport = "orb", machine = "three", directory = "/d" }
accounts.codex.home.targets = ["a", "c"]
"#;
    std::fs::write(&path, text).expect("write the file");
    // The error can have a line of the accounts, so a failure does not print it.
    let Ok(targets) = beadmux_bridge::config::load(&path) else {
        panic!("the loader rejected the accounts");
    };
    let fake = Arc::new(Fake::default());
    let transport = Arc::clone(&fake) as Arc<dyn Transport>;
    (fake, Overview::new(targets, transport, clock::host()))
}

const MACHINES: [&str; 3] = ["orb one", "orb two", "orb three"];

/// The number of reads of the limits and of questions for each machine.
fn reads(fake: &Fake, kind: &str) -> [usize; 3] {
    MACHINES.map(|machine| fake.started(&format!("{kind} {machine}")))
}

#[tokio::test(start_paused = true)]
async fn the_list_reads_the_limits_each_5_minutes_and_asks_nobody() {
    let (fake, mut overview) = open_accounts();
    run(&mut overview, LIMITS_INTERVAL - SECOND).await;
    // One read for two projects.
    assert_eq!(reads(&fake, "limits"), [1, 1, 1]);
    assert!(fake.started("a") > 10);
    run(&mut overview, 2 * SECOND).await;
    assert_eq!(reads(&fake, "limits"), [2, 2, 2]);
    overview.refresh();
    run(&mut overview, SECOND).await;
    assert_eq!(reads(&fake, "limits"), [3, 3, 3]);
    assert_eq!(reads(&fake, "ask"), [0, 0, 0]);
}

/// The operator opens targets again and again, and each time before the read of
/// the limits ends.
#[tokio::test(start_paused = true)]
async fn a_stopped_read_of_the_limits_starts_again_at_each_return() {
    let (fake, mut overview) = open_accounts();
    for _ in 0..6 {
        fake.reply("limits orb one", 2 * SECOND, Ok(CAPACITY.into()));
    }
    for stops in 1..=5 {
        run(&mut overview, SECOND).await;
        // It starts at once, and not at the next usual time.
        assert_eq!(fake.started("limits orb one"), stops);
        overview.suspend();
        run(&mut overview, 3 * SECOND).await;
        overview.resume();
    }
    let state = |overview: &Overview| overview.machines()[0].capacity().clone();
    assert!(matches!(state(&overview), CheckState::NotChecked));
    // The first return with sufficient time gives the limits.
    run(&mut overview, 2 * SECOND + SECOND / 2).await;
    assert!(matches!(state(&overview), CheckState::Current(_)));

    // The same is true after a good read: the next one is not 5 minutes later.
    overview.suspend();
    overview.resume();
    let before = fake.started("limits orb one");
    run(&mut overview, SECOND).await;
    assert_eq!(fake.started("limits orb one"), before + 1);
}

#[tokio::test(start_paused = true)]
async fn the_view_reads_at_once_and_asks_one_machine_of_each_account() {
    let (fake, mut overview) = open_accounts();
    run(&mut overview, 10 * SECOND).await;
    fake.reply("ask orb one", 7 * SECOND, Ok(CAPACITY.into()));
    overview.watch_limits(true);
    run(&mut overview, SECOND).await;
    assert_eq!(reads(&fake, "limits"), [2, 2, 2]);
    assert_eq!(reads(&fake, "ask"), [1, 0, 1]);
    assert!(overview.machines()[0].is_asking());

    // A new view and `r` do not ask again before the end of the minute.
    overview.watch_limits(false);
    overview.watch_limits(true);
    overview.refresh();
    run(&mut overview, 50 * SECOND).await;
    assert!(!overview.machines()[0].is_asking());
    assert_eq!(reads(&fake, "ask"), [1, 0, 1]);

    // Then the machines of the account take turns.
    run(&mut overview, WATCH_INTERVAL).await;
    assert_eq!(reads(&fake, "ask"), [1, 1, 2]);

    // The list asks nobody.
    overview.watch_limits(false);
    run(&mut overview, 4 * WATCH_INTERVAL).await;
    assert_eq!(reads(&fake, "ask"), [1, 1, 2]);
}

#[tokio::test(start_paused = true)]
async fn only_a_machine_that_answers_and_has_the_login_asks_codex() {
    let no_login = CAPACITY.replace("\"timed_out\"", "\"not_logged_in\"");
    let (fake, mut overview) = open_accounts();
    for _ in 0..12 {
        fake.reply("limits orb one", SECOND, Ok(no_login.clone().into()));
        fake.reply("limits orb three", SECOND, Err(StatusError::Stopped));
    }
    overview.watch_limits(true);
    run(&mut overview, 4 * WATCH_INTERVAL).await;
    let [one, two, three] = reads(&fake, "ask");
    assert_eq!((one, three), (0, 0));
    assert!(two >= 3, "{two}");
}

#[tokio::test(start_paused = true)]
async fn a_question_without_an_answer_delays_nothing_and_ends_with_a_guest() {
    let (fake, mut overview) = open_accounts();
    for name in MACHINES {
        fake.reply(&format!("ask {name}"), 500 * SECOND, Ok(CAPACITY.into()));
    }
    fake.reply("a", SECOND, waiting(1));
    fake.reply("a", SECOND, waiting(2));
    overview.watch_limits(true);
    run(&mut overview, CHECK_INTERVAL + 3 * SECOND).await;
    assert!(overview.machines()[0].is_asking());
    assert_eq!(current(&overview, 0), Some(2));
    // The stored values stay while the question runs.
    assert!(matches!(
        overview.machines()[0].capacity(),
        CheckState::Current(_)
    ));
    overview.suspend();
    assert!(!overview.machines()[0].is_asking());
    assert_eq!(fake.active(), 0);
}

#[tokio::test(start_paused = true)]
async fn the_limits_fail_without_the_resources_and_the_agents() {
    let failed = |code| StatusError::CommandFailed {
        code: Some(code),
        reason: "failed".to_owned(),
    };
    for (reply, error) in [
        // An older guest.
        (Err(failed(2)), CheckError::NoCapacity),
        (Err(failed(1)), failed(1).into()),
        (Err(StatusError::TimedOut), StatusError::TimedOut.into()),
        (Ok(b"{}".to_vec()), InvalidReply::Capacity.into()),
    ] {
        let (fake, mut overview) = open_on(&[("a", TransportKind::Orb, "one", "/a")]);
        fake.reply("a", SECOND, waiting(1));
        fake.reply("orb one", SECOND, sample(&[1], 2));
        fake.reply("limits orb one", SECOND, Ok(CAPACITY.into()));
        fake.reply("limits orb one", SECOND, reply);
        run(&mut overview, 2 * SECOND).await;
        assert!(matches!(
            overview.machines()[0].capacity(),
            CheckState::Current(_)
        ));
        overview.watch_limits(true);
        run(&mut overview, 2 * SECOND).await;
        let CheckState::Failed {
            error: found,
            last_good: Some(_),
        } = overview.machines()[0].capacity()
        else {
            panic!("the check failed and keeps the last values");
        };
        assert_eq!(*found, error);
        assert!(resources(&overview, 0).is_some());
        assert_eq!(current(&overview, 0), Some(1));
        // The last values still give the limits of the account.
        let accounts = overview.accounts(Provider::Claude);
        assert!(accounts.len() == 1);
        assert!(overview.limits(&accounts[0]).limits.len() == 1);
    }
}

#[tokio::test(start_paused = true)]
async fn a_failure_of_the_resources_keeps_the_limits() {
    let (fake, mut overview) = open_on(&[("a", TransportKind::Orb, "one", "/a")]);
    fake.reply("orb one", SECOND, Ok(b"{".to_vec()));
    run(&mut overview, 2 * SECOND).await;
    assert!(resources(&overview, 0).is_none());
    let accounts = overview.accounts(Provider::Codex);
    assert!(overview.limits(&accounts[0]).has_sample);
}

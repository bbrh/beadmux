//! Tests of the recorder and the store, with a clock that each test sets.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use chrono::{DateTime, Days, FixedOffset};
use serde_json::{Value, json};
use tempfile::TempDir;

use super::*;
use crate::config::{Config, ConfigOverrides, UsageConfig};
use crate::usage::Recorder;

const ON: UsageConfig = UsageConfig { enabled: true };

struct World {
    dir: TempDir,
    paths: Paths,
    now: Arc<Mutex<DateTime<FixedOffset>>>,
}

impl World {
    fn new(now: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::new(dir.path().join("config"), dir.path().join("data"));
        let now = Arc::new(Mutex::new(time(now)));
        Self { dir, paths, now }
    }

    fn set(&self, now: &str) {
        *self.now.lock().unwrap() = time(now);
    }

    /// A recorder as a new process makes it.
    fn recorder(&self, config: &UsageConfig) -> Recorder {
        let now = Arc::clone(&self.now);
        Recorder::with_clock(&self.paths, config, move || *now.lock().unwrap())
    }

    /// One process that counts `features`, saves and ends.
    fn run(&self, features: &[Feature]) {
        let recorder = self.recorder(&ON);
        for feature in features {
            recorder.record(*feature);
        }
        save(&recorder);
    }

    fn reset(&self) -> bool {
        until_free(|| match self.store().reset() {
            Err(UsageError::Busy { .. }) => None,
            result => Some(result.unwrap()),
        })
    }

    fn store(&self) -> UsageStore {
        UsageStore::new(&self.paths)
    }

    fn data(&self) -> UsageData {
        self.store().load().unwrap().unwrap()
    }

    fn file(&self) -> PathBuf {
        self.paths.usage_dir().join(DATA_FILE)
    }

    fn write(&self, text: &str) {
        fs::create_dir_all(self.paths.usage_dir()).unwrap();
        fs::write(self.file(), text).unwrap();
    }

    fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(self.paths.usage_dir())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }
}

/// Tries again until the lock is free, with a time limit. A child process of
/// another test can hold a copy of a released lock for a short time.
fn until_free<T>(mut attempt: impl FnMut() -> Option<T>) -> T {
    let begin = Instant::now();
    loop {
        if let Some(value) = attempt() {
            return value;
        }
        assert!(begin.elapsed() < Duration::from_secs(60), "no free lock");
    }
}

fn save(recorder: &Recorder) {
    until_free(|| recorder.flush().then_some(()));
}

fn time(text: &str) -> DateTime<FixedOffset> {
    DateTime::parse_from_rfc3339(text).unwrap()
}

fn day(text: &str) -> NaiveDate {
    text.parse().unwrap()
}

fn all() -> RangeInclusive<NaiveDate> {
    NaiveDate::MIN..=NaiveDate::MAX
}

const NOON: &str = "2026-12-30T12:00:00+02:00";

#[test]
fn without_the_setting_nothing_is_on_the_disk() {
    let world = World::new(NOON);
    let recorder = world.recorder(&UsageConfig::default());
    recorder.record(Feature::AgentStart);
    assert!(recorder.flush());
    assert!(world.store().load().unwrap().is_none());
    assert!(!world.reset());
    assert!(!world.paths.data_dir().exists());
}

#[test]
fn a_project_file_cannot_turn_the_counts_on() {
    let world = World::new(NOON);
    let project = world.dir.path().join("project");
    fs::create_dir_all(&project).unwrap();
    let text = "[usage]\nenabled = true\n";
    fs::write(project.join(".bdm.toml"), text).unwrap();
    let load = || {
        let overrides = ConfigOverrides::default();
        Config::load(&world.paths, Some(&project), &overrides).unwrap()
    };
    let recorder = world.recorder(&load().0.usage);
    recorder.record(Feature::AgentStart);
    save(&recorder);
    assert!(!world.paths.data_dir().exists());

    fs::create_dir_all(world.paths.config_dir()).unwrap();
    fs::write(world.paths.config_file(), text).unwrap();
    save(&world.recorder(&load().0.usage));
    assert!(world.file().exists());
}

#[test]
fn the_day_changes_at_local_midnight() {
    let world = World::new("2026-12-30T23:59:59+02:00");
    let recorder = world.recorder(&ON);
    recorder.record(Feature::TreeSort);
    // In UTC, the two uses are on one day.
    world.set("2026-12-31T00:00:00+02:00");
    recorder.record(Feature::TreeSort);
    recorder.record(Feature::TreeSort);
    save(&recorder);
    let use_on = |date| {
        let date = day(date);
        world.data().feature_use(Feature::TreeSort, &(date..=date))
    };
    assert_eq!(use_on("2026-12-30").uses, 1);
    assert_eq!(use_on("2026-12-31").uses, 2);
}

#[test]
fn many_uses_on_one_day_differ_from_uses_on_some_days() {
    let world = World::new(NOON);
    world.run(&[Feature::AgentStart; 10]);
    for date in ["2026-12-30", "2026-12-31", "2027-01-02"] {
        world.set(&format!("{date}T09:00:00+02:00"));
        world.run(&[Feature::BeadClose]);
    }
    let data = world.data();
    let days: Vec<_> = data.measured_days().collect();
    // Nothing ran on 2027-01-01, so it is a gap.
    assert_eq!(
        days,
        [day("2026-12-30"), day("2026-12-31"), day("2027-01-02")]
    );
    let expected = |active_days, uses, last: &str| FeatureUse {
        measured_days: 3,
        active_days,
        uses,
        last_used: Some(day(last)),
    };
    let start = data.feature_use(Feature::AgentStart, &all());
    assert_eq!(start, expected(1, 10, "2026-12-30"));
    let close = data.feature_use(Feature::BeadClose, &all());
    assert_eq!(close, expected(3, 3, "2027-01-02"));
    let period = day("2026-12-31")..=day("2027-01-01");
    let close = data.feature_use(Feature::BeadClose, &period);
    assert_eq!((close.measured_days, close.uses), (1, 1));
}

#[test]
fn a_day_without_an_action_is_a_measured_zero() {
    let world = World::new(NOON);
    let recorder = world.recorder(&ON);
    save(&recorder);
    let text = fs::read(world.file()).unwrap();
    // The TUI stays open and nothing happens.
    save(&recorder);
    assert_eq!(fs::read(world.file()).unwrap(), text);
    world.set("2026-12-31T00:05:00+02:00");
    save(&recorder);
    let zero = FeatureUse {
        measured_days: 2,
        ..FeatureUse::default()
    };
    for feature in Feature::ALL {
        assert_eq!(world.data().feature_use(*feature, &all()), zero);
    }
}

#[test]
fn a_feature_of_a_later_version_has_no_zero_for_the_days_before() {
    let world = World::new(NOON);
    let old = json!({
        "version": 1,
        "days": { "2026-12-01": { "agent.start": 2, "future.thing": 3 } }
    });
    world.write(&old.to_string());
    world.run(&[]);
    let data = world.data();
    let sort = data.feature_use(Feature::TreeSort, &all());
    assert_eq!((sort.measured_days, sort.uses), (1, 0));
    let start = data.feature_use(Feature::AgentStart, &all());
    assert_eq!((start.measured_days, start.uses), (2, 2));
    // Another version of bdm still needs its counts.
    let file: Value = serde_json::from_slice(&fs::read(world.file()).unwrap()).unwrap();
    assert_eq!(file["days"]["2026-12-01"], old["days"]["2026-12-01"]);
}

#[test]
fn the_file_has_only_days_features_and_counts() {
    let world = World::new(NOON);
    world.run(Feature::ALL);
    let file: Value = serde_json::from_slice(&fs::read(world.file()).unwrap()).unwrap();
    let ones = Feature::ALL.iter().map(|f| (f.id().to_owned(), json!(1)));
    let counts: serde_json::Map<String, Value> = ones.collect();
    let expected = json!({ "version": 1, "days": { "2026-12-30": counts } });
    assert_eq!(file, expected);
    assert_eq!(world.names(), [DATA_FILE, LOCK_FILE]);
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&world.paths.usage_dir()), 0o700);
    assert_eq!(mode(&world.file()), 0o600);
}

#[test]
fn the_file_keeps_a_limited_number_of_days() {
    let world = World::new(NOON);
    let mut data = UsageData::empty();
    let first = day("2024-01-01");
    for number in 0..KEPT_DAYS {
        let date = first.checked_add_days(Days::new(number as u64)).unwrap();
        data.add(date, &Pending::new());
    }
    world.write(&serde_json::to_string(&data).unwrap());
    world.run(&[Feature::QueueAdd]);
    let days: Vec<_> = world.data().measured_days().collect();
    assert_eq!(days.len(), KEPT_DAYS);
    assert_eq!(days[0], day("2024-01-02"));
    assert_eq!(days[KEPT_DAYS - 1], day("2026-12-30"));
}

#[test]
fn a_reset_clears_the_counts_and_the_measured_days() {
    let world = World::new(NOON);
    let recorder = world.recorder(&ON);
    recorder.record(Feature::AgentStart);
    save(&recorder);
    assert!(world.reset());
    assert!(world.store().load().unwrap().is_none());
    assert!(!world.reset());
    // A process that still runs measures the day again.
    save(&recorder);
    let start = world.data().feature_use(Feature::AgentStart, &all());
    assert_eq!((start.measured_days, start.uses), (1, 0));
}

#[test]
fn processes_at_the_same_time_lose_no_count() {
    const WRITERS: u64 = 6;
    const ROUNDS: u64 = 5;
    let world = World::new(NOON);
    std::thread::scope(|scope| {
        for _ in 0..WRITERS {
            scope.spawn(|| {
                // Each recorder opens the lock file itself, as a process does.
                for _ in 0..ROUNDS {
                    let recorder = world.recorder(&ON);
                    recorder.record(Feature::BeadClaim);
                    save(&recorder);
                }
            });
        }
    });
    let claim = world.data().feature_use(Feature::BeadClaim, &all());
    assert_eq!(claim.uses, WRITERS * ROUNDS);
}

#[test]
fn a_busy_lock_does_not_hold_the_action_and_the_counts_stay() {
    let world = World::new(NOON);
    world.run(&[]);
    let recorder = world.recorder(&ON);
    recorder.record(Feature::AgentStart);
    let lock = until_free(|| world.store().lock().ok());
    let begin = Instant::now();
    assert!(!recorder.flush());
    assert!(begin.elapsed() < Duration::from_secs(10));
    let reset = world.store().reset();
    assert!(matches!(reset, Err(UsageError::Busy { .. })), "{reset:?}");
    drop(lock);
    // The clones share the counts.
    save(&recorder.clone());
    let start = world.data().feature_use(Feature::AgentStart, &all());
    assert_eq!(start.uses, 1);
}

#[test]
fn a_storage_that_works_again_gets_the_counts() {
    let world = World::new(NOON);
    // A file in place of the directory: no write is possible, also for root.
    fs::create_dir_all(world.paths.data_dir()).unwrap();
    fs::write(world.paths.usage_dir(), "").unwrap();
    let recorder = world.recorder(&ON);
    recorder.record(Feature::AgentStart);
    assert!(!recorder.flush());
    recorder.record(Feature::AgentStart);
    assert!(!recorder.flush());
    fs::remove_file(world.paths.usage_dir()).unwrap();
    save(&recorder);
    save(&recorder);
    let start = world.data().feature_use(Feature::AgentStart, &all());
    assert_eq!(start.uses, 2);
}

#[test]
fn a_power_loss_loses_not_more_than_the_present_day() {
    let world = World::new("2026-12-29T12:00:00+02:00");
    world.run(&[Feature::AgentStart]);
    world.run(&[Feature::AgentStart]);
    world.set(NOON);
    world.run(&[Feature::AgentStart]);
    world.run(&[Feature::AgentStart]);
    assert_eq!(world.names(), [DATA_FILE, BACKUP_FILE, LOCK_FILE]);
    let uses = || {
        let data = world.data();
        let start = data.feature_use(Feature::AgentStart, &all());
        (start.active_days, start.uses)
    };
    assert_eq!(uses(), (2, 4));
    // The states of a file without a sync after a power loss.
    let size = fs::metadata(world.file()).unwrap().len() as usize;
    for text in ["", "{\"version\": 1, \"da", &"\0".repeat(size)] {
        world.write(text);
        // The report tells about the damage until the next save.
        assert!(world.store().load().is_err());
        world.run(&[Feature::AgentStart]);
        assert_eq!(uses(), (2, 3), "{text:?}");
        let copy = world.paths.usage_dir().join(DAMAGED_FILE);
        assert_eq!(fs::read_to_string(copy).unwrap(), text);
    }
    // A save stopped between its two renames.
    fs::remove_file(world.file()).unwrap();
    assert_eq!(uses(), (1, 2));
    world.run(&[Feature::AgentStart]);
    assert_eq!(uses(), (2, 3));
    assert!(world.reset());
    assert_eq!(world.names(), [LOCK_FILE]);
    assert!(world.store().load().unwrap().is_none());
}

#[test]
fn a_damaged_file_without_a_backup_starts_the_measurement_again() {
    for text in [
        "{\"version\": 1, \"days\": {\"2026-12",
        "",
        "[]",
        "{\"version\": 1, \"days\": {}, \"project\": \"x\"}",
        "{\"version\": 1, \"days\": {\"2026-12-01\": {\"/home/me/app\": 1}}}",
        "{\"version\": 1, \"days\": {\"2026-12-01\": {\"agent.start\": -1}}}",
    ] {
        let world = World::new(NOON);
        world.write(text);
        let error = world.store().load().unwrap_err();
        assert!(
            matches!(error, UsageError::File(CoreError::Json { .. })),
            "{text}: {error}"
        );
        world.run(&[Feature::AgentStart]);
        let days: Vec<_> = world.data().measured_days().collect();
        assert_eq!(days, [day("2026-12-30")], "{text}");
        assert_eq!(world.names(), [DATA_FILE, DAMAGED_FILE, LOCK_FILE]);
        let copy = world.paths.usage_dir().join(DAMAGED_FILE);
        assert_eq!(fs::read_to_string(copy).unwrap(), text);
        assert!(world.reset());
        assert_eq!(world.names(), [LOCK_FILE]);
    }
}

#[test]
fn the_file_of_a_newer_bdm_stays() {
    let world = World::new(NOON);
    let text = "{\"version\": 2, \"days\": [], \"more\": 1}";
    world.write(text);
    let recorder = world.recorder(&ON);
    recorder.record(Feature::AgentStart);
    assert!(!recorder.flush());
    assert_eq!(fs::read_to_string(world.file()).unwrap(), text);
    let error = world.store().load().unwrap_err();
    assert!(matches!(error, UsageError::Version { found: 2, .. }));
    assert!(world.reset());
    save(&recorder);
}

#[test]
fn a_write_that_did_not_end_changes_nothing() {
    let world = World::new(NOON);
    world.run(&[Feature::AgentStart]);
    let left = format!(".{DATA_FILE}.0123.tmp");
    fs::write(world.paths.usage_dir().join(left), "{\"version\": 1, \"da").unwrap();
    assert_eq!(world.names().len(), 3);
    // The next process reads the last complete file.
    world.run(&[Feature::AgentStart]);
    let start = world.data().feature_use(Feature::AgentStart, &all());
    assert_eq!(start.uses, 2);
    assert_eq!(world.names(), [DATA_FILE, LOCK_FILE]);
}

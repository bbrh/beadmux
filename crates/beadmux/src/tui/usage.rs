//! The usage counts of the TUI (ARCHITECTURE 8.34). [`update`] collects the
//! uses in [`App`], the main loop gives them to a [`Counter`], and a task
//! saves them in the background. No save runs in the main loop, and no result
//! of a save goes to it.
//!
//! [`App`]: super::app::App
//! [`update`]: super::app::update

use std::time::Duration;

use beadmux_core::usage::{Feature, Recorder};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::timeout;

/// The time from the first use to its save. The uses in this time go into the
/// same write.
const SAVE_DELAY: Duration = Duration::from_secs(3);

/// The longest time between two saves. A save also marks the day as measured,
/// so a TUI that stays open over midnight measures the new day.
const SAVE_INTERVAL: Duration = Duration::from_secs(5 * 60);

/// The longest wait for the last save at the exit.
const EXIT_WAIT: Duration = Duration::from_millis(500);

/// Counts the uses, and saves them in a task.
pub struct Counter {
    recorder: Recorder,
    /// Tells the task about new uses. Its end tells the task to stop.
    used: watch::Sender<()>,
    task: JoinHandle<()>,
}

impl Counter {
    /// Starts the task. It saves at once, so the day is measured also without
    /// a use.
    pub fn start(recorder: Recorder) -> Self {
        let (used, uses) = watch::channel(());
        let task = tokio::spawn(save_uses(recorder.clone(), uses));
        Self {
            recorder,
            used,
            task,
        }
    }

    /// Counts `uses`. It only changes the memory.
    pub fn count(&self, uses: Vec<Feature>) {
        if uses.is_empty() {
            return;
        }
        for feature in uses {
            self.recorder.record(feature);
        }
        self.used.send_replace(());
    }

    /// Saves the last uses. It does not wait longer than [`EXIT_WAIT`].
    pub async fn finish(self) {
        drop(self.used);
        if timeout(EXIT_WAIT, self.task).await.is_err() {
            tracing::warn!("the last save of the usage counts takes too long");
        }
    }
}

/// Saves at the start, after uses, at least each [`SAVE_INTERVAL`], and at the
/// end of the [`Counter`].
async fn save_uses(recorder: Recorder, mut uses: watch::Receiver<()>) {
    loop {
        save(&recorder).await;
        match timeout(SAVE_INTERVAL, uses.changed()).await {
            Err(_) => continue,
            Ok(Err(_)) => break,
            Ok(Ok(())) => {}
        }
        let end = async { while uses.changed().await.is_ok() {} };
        if timeout(SAVE_DELAY, end).await.is_ok() {
            break;
        }
    }
    save(&recorder).await;
}

/// A failed save keeps the uses for the next save, and the log has the error.
async fn save(recorder: &Recorder) {
    let recorder = recorder.clone();
    if let Err(error) = tokio::task::spawn_blocking(move || recorder.flush()).await {
        tracing::warn!(%error, "the save of the usage counts stopped");
    }
}

#[cfg(test)]
mod tests {
    use beadmux_core::Paths;
    use beadmux_core::config::UsageConfig;
    use beadmux_core::usage::UsageStore;
    use chrono::NaiveDate;

    use super::*;

    struct Data {
        _dir: tempfile::TempDir,
        paths: Paths,
    }

    impl Data {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let paths = Paths::new(dir.path().join("config"), dir.path().join("data"));
            Self { _dir: dir, paths }
        }

        fn counter(&self) -> Counter {
            Counter::start(Recorder::new(&self.paths, &UsageConfig { enabled: true }))
        }

        /// The uses of the help in the file. `None`: no measured day.
        fn helps(&self) -> Option<u64> {
            let data = UsageStore::new(&self.paths).load().unwrap()?;
            let period = NaiveDate::MIN..=NaiveDate::MAX;
            Some(data.feature_use(Feature::ScreenHelp, &period).uses)
        }

        /// Waits until the file has `helps`, with a limit.
        async fn wait_for(&self, helps: u64) {
            for _ in 0..6000 {
                if self.helps() == Some(helps) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("the file has {:?}, not {helps}", self.helps());
        }
    }

    #[tokio::test]
    async fn the_start_measures_the_day_and_the_exit_saves_the_last_uses() {
        let data = Data::new();
        let counter = data.counter();
        data.wait_for(0).await;
        counter.count(vec![Feature::ScreenHelp]);
        counter.count(vec![Feature::ScreenHelp, Feature::TreeSort]);
        assert_eq!(data.helps(), Some(0), "the save waits for more uses");
        let Counter {
            recorder,
            used,
            task,
        } = counter;
        drop(used);
        // Without the time limit of `finish`, for a slow machine.
        task.await.unwrap();
        assert_eq!(data.helps(), Some(2));
        assert!(recorder.flush());
        assert_eq!(data.helps(), Some(2), "each use is in the file one time");
    }

    #[tokio::test]
    async fn a_save_that_cannot_work_changes_nothing_for_the_tui() {
        let data = Data::new();
        // The data directory is a file, so each save fails.
        std::fs::write(data.paths.data_dir(), "x").unwrap();
        let counter = data.counter();
        counter.count(vec![Feature::ScreenHelp]);
        counter.finish().await;
    }

    #[tokio::test]
    async fn the_exit_does_not_wait_for_a_save_that_hangs() {
        let counter = Counter {
            recorder: Recorder::new(&Data::new().paths, &UsageConfig { enabled: false }),
            used: watch::channel(()).0,
            task: tokio::spawn(std::future::pending()),
        };
        let exit = timeout(Duration::from_secs(20), counter.finish()).await;
        assert!(exit.is_ok());
    }

    #[tokio::test]
    async fn a_burst_of_uses_gives_one_write() {
        let data = Data::new();
        let counter = data.counter();
        data.wait_for(0).await;
        for _ in 0..50 {
            counter.count(vec![Feature::ScreenHelp]);
        }
        let mut seen = vec![0];
        while seen.last() != Some(&50) {
            let helps = data.helps().unwrap();
            if seen.last() != Some(&helps) {
                seen.push(helps);
            }
            assert!(seen.len() < 4, "{seen:?}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(seen, [0, 50]);
        counter.finish().await;
    }
}

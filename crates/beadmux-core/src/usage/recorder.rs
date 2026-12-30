//! The one operation that counts a feature.

use std::collections::BTreeMap;
use std::mem;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use chrono::{DateTime, FixedOffset, Local, NaiveDate};

use super::catalog::Feature;
use super::store::UsageStore;
use crate::config::UsageConfig;
use crate::paths::Paths;

/// The uses that are not in the file yet.
pub(super) type Pending = BTreeMap<(NaiveDate, Feature), u64>;

/// Counts the actions of the operator. The clones share their counts.
///
/// Make a recorder only in a process that the operator started: the TUI, or a
/// command that the operator typed. An agent, a hook, a script or a probe must
/// not make one, because [`Recorder::flush`] also records that `bdm` ran.
///
/// [`Recorder::record`] only changes the memory. [`Recorder::flush`] saves the
/// counts. A short command calls it before the exit. The TUI calls it after an
/// action, at the start, at the exit and each few minutes, always off the async
/// threads and never from the draw of the screen. Thus a day without an action
/// also counts as a measured day.
/// The default recorder never counts and never touches a file.
#[derive(Clone, Default)]
pub struct Recorder {
    /// `None`: the collection is off.
    inner: Option<Arc<Inner>>,
}

struct Inner {
    store: UsageStore,
    clock: Box<dyn Fn() -> DateTime<FixedOffset> + Send + Sync>,
    pending: Mutex<Pending>,
}

impl Recorder {
    /// Makes the recorder. Without `usage.enabled`, it never counts and never
    /// touches a file.
    pub fn new(paths: &Paths, config: &UsageConfig) -> Self {
        Self::with_clock(paths, config, || Local::now().fixed_offset())
    }

    /// As [`Recorder::new`], with a different clock. The offset of the time
    /// decides the day.
    pub fn with_clock(
        paths: &Paths,
        config: &UsageConfig,
        clock: impl Fn() -> DateTime<FixedOffset> + Send + Sync + 'static,
    ) -> Self {
        let inner = config.enabled.then(|| {
            Arc::new(Inner {
                store: UsageStore::new(paths),
                clock: Box::new(clock),
                pending: Mutex::default(),
            })
        });
        Self { inner }
    }

    /// Counts one use of `feature` today. It does no I/O and cannot fail.
    pub fn record(&self, feature: Feature) {
        if let Some(inner) = &self.inner {
            let uses = [((inner.today(), feature), 1)];
            add(&mut inner.pending(), uses);
        }
    }

    /// Saves the counts, and records that `bdm` measures today. It blocks the
    /// thread for the file work and for a short wait for another process.
    ///
    /// Returns `false` when the counts are not in the file. The log has the
    /// error, and the counts stay for the next call. The caller must not change
    /// the result of an action because of it.
    pub fn flush(&self) -> bool {
        let Some(inner) = &self.inner else {
            return true;
        };
        // No lock on the memory during the file work: `record` never waits.
        let uses = mem::take(&mut *inner.pending());
        match inner.store.save(inner.today(), &uses) {
            Ok(()) => true,
            Err(error) => {
                tracing::warn!(%error, "bdm cannot save the usage counts");
                add(&mut inner.pending(), uses);
                false
            }
        }
    }
}

impl Inner {
    /// The day starts at midnight in the time zone of the machine.
    fn today(&self) -> NaiveDate {
        (self.clock)().date_naive()
    }

    fn pending(&self) -> MutexGuard<'_, Pending> {
        self.pending.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn add(pending: &mut Pending, uses: impl IntoIterator<Item = ((NaiveDate, Feature), u64)>) {
    for (key, count) in uses {
        let total = pending.entry(key).or_default();
        *total = total.saturating_add(count);
    }
}

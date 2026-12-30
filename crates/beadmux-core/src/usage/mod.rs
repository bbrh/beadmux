//! The use of the features by the operator: counts for each day, only on this
//! machine (ARCHITECTURE 8.34).
//!
//! - [`Feature`] is the catalog: the actions that `bdm` can count.
//!   [`PASSIVE`] and [`COMMANDS`] give the reason for each thing that has no
//!   counter.
//! - [`Recorder`] is the only way to count. It does nothing without
//!   `usage.enabled = true` in the global configuration file.
//! - [`UsageStore`] reads and clears the counts, also when the collection is
//!   off.
//!
//! The data has only ids of features, days and counts. Nothing here sends it.

mod catalog;
mod recorder;
mod store;

pub use catalog::{Availability, COMMANDS, CommandPolicy, Feature, PASSIVE, Passive, Policy};
pub use recorder::Recorder;
pub use store::{FeatureUse, KEPT_DAYS, USAGE_VERSION, UsageData, UsageError, UsageStore};

//! The recorder of the feature counts for a `bdm` process of the operator
//! (ARCHITECTURE 8.34).

use beadmux_core::Paths;
use beadmux_core::config::UsageConfig;
use beadmux_core::usage::Recorder;

/// The recorder of this process. `caller` is the agent session that runs it
/// ([`crate::cli::session_caller`]). With a caller, the recorder never counts
/// and never touches a file: only the operator uses a feature.
pub fn recorder(paths: &Paths, config: &UsageConfig, caller: Option<&str>) -> Recorder {
    let config = UsageConfig {
        enabled: config.enabled && caller.is_none(),
    };
    Recorder::new(paths, &config)
}

#[cfg(test)]
mod tests {
    use beadmux_core::usage::{Feature, UsageStore};
    use chrono::NaiveDate;

    use super::*;

    /// The number of uses in the file after one use with this setting and
    /// this caller. `None`: there is no file.
    fn uses(enabled: bool, caller: Option<&str>) -> Option<u64> {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let paths = Paths::new(dir.path().join("config"), data.clone());
        let recorder = recorder(&paths, &UsageConfig { enabled }, caller);
        recorder.record(Feature::ScreenHelp);
        assert!(recorder.flush());
        let counts = UsageStore::new(&paths).load().unwrap();
        assert_eq!(counts.is_some(), data.exists());
        let period = NaiveDate::MIN..=NaiveDate::MAX;
        counts.map(|counts| counts.feature_use(Feature::ScreenHelp, &period).uses)
    }

    #[test]
    fn only_the_operator_with_the_setting_gets_a_count() {
        assert_eq!(uses(true, None), Some(1));
        assert_eq!(uses(true, Some("bdm-x-1")), None);
        assert_eq!(uses(false, None), None);
    }
}

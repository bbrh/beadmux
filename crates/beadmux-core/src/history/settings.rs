//! The section `[history]` of the configuration.

use serde::{Deserialize, Serialize};

use super::model::Provider;

/// The section `[history]`. The conversation history is off by default:
/// then `bdm` reads no file of a provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HistoryConfig {
    /// Lets the operator read the conversation history of the project with
    /// `bdm history` and in the TUI. Only the global file can set `true`.
    /// A project file can set `false`.
    pub enabled: bool,
    /// The providers that `bdm` reads: `claude`, `codex` and `opencode`.
    /// Only the global file can set it.
    pub providers: Vec<String>,
}

impl Default for HistoryConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            providers: Provider::ALL
                .iter()
                .map(|provider| provider.id().to_owned())
                .collect(),
        }
    }
}

impl HistoryConfig {
    /// The keys of the section.
    pub const KEYS: &'static [&'static str] = &["enabled", "providers"];

    /// The providers of the setting `history.providers`.
    pub fn providers(&self) -> Vec<Provider> {
        self.providers
            .iter()
            .filter_map(|id| Provider::parse(id))
            .collect()
    }

    /// Checks the values. `Err` has the key and the reason.
    pub fn check(&self) -> std::result::Result<(), (&'static str, String)> {
        match self
            .providers
            .iter()
            .find(|id| Provider::parse(id).is_none())
        {
            Some(unknown) => {
                let known: Vec<&str> = Provider::ALL.iter().map(|p| p.id()).collect();
                let reason = format!(
                    "{unknown:?} is not a provider. The providers are {}",
                    known.join(", ")
                );
                Err(("history.providers", reason))
            }
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_history_is_off_by_default_and_the_default_has_all_providers() {
        let config = HistoryConfig::default();
        assert!(!config.enabled);
        assert_eq!(config.providers(), Provider::ALL);
        assert!(config.check().is_ok());
    }

    #[test]
    fn an_unknown_provider_is_an_error() {
        let config = HistoryConfig {
            enabled: true,
            providers: vec!["codex".to_owned(), "cursor".to_owned()],
        };
        let (key, reason) = config.check().unwrap_err();
        assert_eq!(key, "history.providers");
        assert_eq!(
            reason,
            "\"cursor\" is not a provider. The providers are claude, codex, opencode"
        );
    }
}

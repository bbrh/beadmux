//! The configuration of the tmux server of `bdm` (ARCHITECTURE 15, risk 10).
//!
//! With `tmux.user_config = false` (the default), `bdm` starts its tmux
//! server with `-f <data>/tmux.conf`. The file has only the settings that the
//! agents need, so the tmux configuration of the user cannot change the
//! agent panes. With `tmux.user_config = true`, tmux reads the configuration
//! of the user (`~/.tmux.conf`).
//!
//! tmux reads the file only when the server starts. A server that runs
//! already keeps its settings until `tmux -L <socket> kill-server`.

use std::path::PathBuf;

use beadmux_tmux::Tmux;

use crate::config::Config;
use crate::error::Result;
use crate::fsutil::{atomic_write, read_optional};
use crate::paths::Paths;

/// The content of `<data>/tmux.conf`.
pub const TMUX_CONF: &str = "\
# The configuration of the tmux server of bdm. bdm writes this file.
# tmux reads it only when the server starts. To use ~/.tmux.conf instead,
# set `user_config = true` in the [tmux] section of the global bdm config.

# Send keys with modifiers, for example Shift-Enter, to the agents.
set-option -s extended-keys on
# Read keys with modifiers from xterm-like terminals.
set-option -as terminal-features 'xterm*:extkeys'
# Send Escape to the agent without a long wait.
set-option -s escape-time 10
# Keep more lines of agent output.
set-option -g history-limit 10000
";

/// The configuration file of the tmux server: `<data>/tmux.conf`, or `None`
/// when tmux reads the configuration of the user.
pub fn config_file(paths: &Paths, config: &Config) -> Option<PathBuf> {
    (!config.tmux.user_config).then(|| paths.tmux_conf_file())
}

/// Prepares a tmux client for the server of `bdm`. With
/// `tmux.user_config = false`, it writes `<data>/tmux.conf` when the content
/// differs, and gives the client `-f <data>/tmux.conf`.
pub fn configure(paths: &Paths, config: &Config, tmux: Tmux) -> Result<Tmux> {
    let Some(path) = config_file(paths, config) else {
        return Ok(tmux);
    };
    if read_optional(&path)?.as_deref() != Some(TMUX_CONF.as_bytes()) {
        atomic_write(&path, TMUX_CONF.as_bytes())?;
    }
    Ok(tmux.with_config_file(path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_client_reads_the_file_of_bdm() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::new(dir.path().join("c"), dir.path().join("d"));
        let config = Config::default();
        let tmux = configure(&paths, &config, Tmux::new("bdm")).unwrap();
        assert_eq!(tmux.socket(), "bdm");
        assert_eq!(tmux.config_file(), Some(paths.tmux_conf_file().as_path()));
        let text = std::fs::read_to_string(paths.tmux_conf_file()).unwrap();
        assert_eq!(text, TMUX_CONF);
        // A changed file gets the content of bdm again.
        std::fs::write(paths.tmux_conf_file(), "set -g mouse on\n").unwrap();
        configure(&paths, &config, Tmux::new("bdm")).unwrap();
        let text = std::fs::read_to_string(paths.tmux_conf_file()).unwrap();
        assert_eq!(text, TMUX_CONF);
    }

    #[test]
    fn user_config_gives_no_file() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::new(dir.path().join("c"), dir.path().join("d"));
        let mut config = Config::default();
        config.tmux.user_config = true;
        let tmux = configure(&paths, &config, Tmux::new("other")).unwrap();
        assert_eq!(tmux.socket(), "other");
        assert_eq!(tmux.config_file(), None);
        assert_eq!(config_file(&paths, &config), None);
        assert!(!paths.tmux_conf_file().exists());
    }

    #[test]
    fn the_file_has_only_the_agent_settings() {
        let settings: Vec<&str> = TMUX_CONF
            .lines()
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .collect();
        assert_eq!(
            settings,
            vec![
                "set-option -s extended-keys on",
                "set-option -as terminal-features 'xterm*:extkeys'",
                "set-option -s escape-time 10",
                "set-option -g history-limit 10000",
            ]
        );
    }
}

//! What the operator lets a run do. The rule is the same for each run. Only
//! the place of the value differs: `control.json` of a voyage, `run.json` of
//! a delegated run.

use serde::{Deserialize, Serialize};

/// The permission of a run to start work.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Control {
    /// The run can start work.
    Active,
    /// The operator paused the run: it starts nothing and sends no retry. The
    /// work that runs continues.
    Paused,
    /// The operator has the remaining work. This value is final.
    HandedOff,
}

/// A command of the operator to a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Pause,
    Resume,
    HandOff,
}

/// Why a run refuses a command or a launch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    Paused,
    /// The run ended with a handoff.
    Ended,
}

impl Control {
    /// The name in the record and in the output.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Paused => "paused",
            Self::HandedOff => "handed_off",
        }
    }

    /// Returns true for a run that is not ended: active or paused.
    pub fn is_open(self) -> bool {
        self.check_open().is_ok()
    }

    /// The test before each change of a run.
    pub fn check_open(self) -> Result<(), Stop> {
        match self {
            Self::Active | Self::Paused => Ok(()),
            Self::HandedOff => Err(Stop::Ended),
        }
    }

    /// The test before each launch and each retry. The caller holds the lock
    /// that also orders the commands, so no launch follows a pause.
    pub fn check_launch(self) -> Result<(), Stop> {
        match self {
            Self::Active => Ok(()),
            Self::Paused => Err(Stop::Paused),
            Self::HandedOff => Err(Stop::Ended),
        }
    }

    /// The value after `command`. A command that is done already changes
    /// nothing, and nothing ends a handoff.
    pub fn apply(self, command: Command) -> Result<Self, Stop> {
        self.check_open()?;
        Ok(match command {
            Command::Pause => Self::Paused,
            Command::Resume => Self::Active,
            Command::HandOff => Self::HandedOff,
        })
    }
}

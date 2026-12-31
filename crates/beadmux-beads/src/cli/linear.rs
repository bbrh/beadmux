//! The import of one Linear issue with `bd linear pull`, and the search for the
//! bead that an earlier import made.
//!
//! The behavior of `bd` 1.3.4, from tests with a fake Linear server:
//!
//! - `bd linear pull <key>` asks Linear for the number in the configured team,
//!   and imports the issue only when its key is equal. The key must have
//!   uppercase letters. It makes one bead with the reference
//!   `https://linear.app/<workspace>/issue/<key>`.
//! - A second pull finds the bead by this reference, but it writes the values
//!   of Linear over the values of the bead.
//! - Without credentials or without a team, it fails.
//! - For an unknown issue, a wrong key and a server that does not answer, it
//!   gives the same warning, "not found", and the exit code 0.

use std::time::Duration;

use serde::Deserialize;

use super::{BdCli, BdCliConfig, argv, parse, run_with_retry};
use crate::error::BeadsError;
use crate::model::{BeadId, BeadStatus};

/// The time limit of one pull. It waits for a remote service.
const PULL_TIMEOUT: Duration = Duration::from_secs(120);

/// A bead with a link to an issue of another tracker.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ExternalBead {
    /// The bead id.
    pub id: BeadId,
    /// The title.
    #[serde(default)]
    pub title: String,
    /// The status.
    pub status: BeadStatus,
    /// The link, for example the URL of a Linear issue.
    #[serde(default)]
    pub external_ref: String,
}

/// The report of `bd linear pull`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct LinearPull {
    /// The warnings, for example that Linear does not have the issue.
    #[serde(default)]
    pub warnings: Vec<String>,
}

impl BdCli {
    /// Runs `bd list --all --limit 0 --external-contains=<text> --json`: the
    /// beads with `text` in their external reference, closed beads included.
    /// The case does not matter. `ENG-1` also finds `ENG-12`, so the caller
    /// must compare the references.
    pub async fn external_beads(&self, text: &str) -> Result<Vec<ExternalBead>, BeadsError> {
        let mut args = argv(&["list", "--all", "--limit", "0"]);
        args.push(format!("--external-contains={text}"));
        args.push("--json".to_owned());
        let command = args.join(" ");
        parse(&command, &self.run(args).await?)
    }

    /// Runs `bd linear pull --json -- <key>`: imports one Linear issue. It
    /// never runs a sync of a team and never writes to Linear. Search with
    /// [`BdCli::external_beads`] before and after it: the report does not
    /// name the bead, and a pull changes a bead that exists.
    pub async fn pull_linear(&self, key: &str) -> Result<LinearPull, BeadsError> {
        let config = BdCliConfig {
            timeout: PULL_TIMEOUT.max(self.config().timeout),
            ..self.config().clone()
        };
        let args = argv(&["linear", "pull", "--json", "--", key]);
        let out = run_with_retry(&config, &args).await?;
        parse(&args.join(" "), &out)
    }
}

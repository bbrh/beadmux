//! `bdm beads`: the number of beads of each status. `bdm-bridge` reads the
//! JSON (ARCHITECTURE 18).

use std::process::ExitCode;

use beadmux_beads::{BeadCounts, BeadsClient as _};
use beadmux_core::{Config, Paths};
use serde::Serialize;

use super::ls::aligned;
use crate::context::{LoadOptions, discover};

/// The version of the JSON form.
const VERSION: u32 = 1;

/// The JSON output. It has only numbers, so it has no text of a bead.
#[derive(Serialize)]
struct Json {
    version: u32,
    #[serde(flatten)]
    counts: BeadCounts,
}

/// Runs the command. It does not use [`crate::context::AppContext`], because
/// that also checks tmux and the agent CLI.
pub async fn run(options: &LoadOptions, json: bool) -> anyhow::Result<ExitCode> {
    let paths = Paths::from_env()?;
    let (config, _) = Config::load(&paths, None, &options.overrides())?;
    let (bd, _) = discover(&config, &options.dir).await?;
    let counts = BeadCounts::of(bd.list_all().await?);
    if json {
        let version = VERSION;
        println!(
            "{}",
            serde_json::to_string_pretty(&Json { version, counts })?
        );
    } else {
        print!("{}", text(&counts));
    }
    Ok(ExitCode::SUCCESS)
}

fn text(counts: &BeadCounts) -> String {
    let rows = [
        ("STATUS", "BEADS".to_owned()),
        ("ready", counts.ready.to_string()),
        ("in progress", counts.in_progress.to_string()),
        ("blocked", counts.blocked.to_string()),
        ("open", counts.open.to_string()),
        ("deferred", counts.deferred.to_string()),
        ("closed", counts.closed.to_string()),
    ]
    .map(|(status, count)| vec![status.to_owned(), count]);
    aligned(&rows)
}

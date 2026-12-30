//! `bdm capacity`: the usage limits of Claude Code and Codex, and the agents
//! that work now (ARCHITECTURE 8.35). It starts no agent and changes no
//! setting.

use std::process::ExitCode;

use beadmux_core::capacity::{Reason, Workers, check_writable};
use beadmux_core::decisions::escape_json;
use beadmux_core::{Config, CoreError, Paths};

use crate::capacity;
use crate::context::{AppContext, LoadOptions};

/// Prints the limits. `cached`: does not ask Codex.
pub async fn run(options: &LoadOptions, json: bool, cached: bool) -> anyhow::Result<ExitCode> {
    let paths = Paths::from_env()?;
    // A sandboxed agent only reads: a probe there has no login, and the count
    // needs a lock.
    let workers = if check_writable(&paths).await.is_err() {
        Err(Reason::NoAccess)
    } else {
        // Only the global configuration can set the program of an agent.
        let (config, _) = Config::load(&paths, None, &options.overrides())?;
        let refresh = async {
            if !cached {
                capacity::refresh(&paths, &config).await;
            }
        };
        tokio::join!(refresh, workers(options)).1
    };
    let report = capacity::read(&paths, workers).await?;
    if json {
        let text = serde_json::to_string_pretty(&report)?;
        println!("{}", escape_json(&text));
    } else {
        print!("{}", capacity::plain_text(&capacity::view(&report)));
    }
    Ok(ExitCode::SUCCESS)
}

async fn workers(options: &LoadOptions) -> Result<Workers, Reason> {
    let ctx = AppContext::load(options).await.map_err(|error| {
        tracing::warn!("cannot count the agents: {error:#}");
        // The configuration of the project or an agent definition.
        if error.is::<CoreError>() {
            Reason::CountFailed
        } else {
            Reason::NoProject
        }
    })?;
    capacity::workers(ctx.runtime.as_ref()).await
}

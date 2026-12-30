//! `bdm recommend`: the profile that fits a task now (ARCHITECTURE 8.37). It
//! starts no agent, claims no bead and changes no setting.

use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::process::ExitCode;

use beadmux_core::Paths;
use beadmux_core::capacity::{Reason, check_writable};
use beadmux_core::decisions::escape_json;
use beadmux_core::delegate::one_line;
use beadmux_core::routing::{Complexity, Recommendation, Request, Task, recommend};
use chrono::Utc;
use clap::ValueEnum;

use crate::capacity::{self, plain_text};
use crate::context::{AppContext, LoadOptions};
use crate::recommend::{Checks, view};

/// The values of `--complexity`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum TaskComplexity {
    /// The way to do the work is known.
    Routine,
    /// The work needs a design, or a mistake is expensive.
    Complex,
}

impl From<TaskComplexity> for Complexity {
    fn from(value: TaskComplexity) -> Self {
        match value {
            TaskComplexity::Routine => Self::Routine,
            TaskComplexity::Complex => Self::Complex,
        }
    }
}

/// The arguments of the command.
#[derive(Debug)]
pub struct RecommendArgs {
    pub task: Task,
    /// The profile that the caller selected.
    pub profile: Option<String>,
    pub json: bool,
    /// Do not ask Codex.
    pub cached: bool,
}

/// Prints the answer. A hold is an answer, so the exit code is 0.
pub async fn run(options: &LoadOptions, args: RecommendArgs) -> anyhow::Result<ExitCode> {
    let paths = Paths::from_env()?;
    // A sandboxed agent only reads, as in `bdm capacity`.
    let writable = check_writable(&paths).await.is_ok();
    let answer = if config_is_hidden(&paths, writable).await {
        Recommendation::config_not_readable(args.task, Utc::now())
    } else {
        let ctx = AppContext::load(options).await?;
        for warning in ctx.warnings.iter().filter(|w| w.contains("`routing.")) {
            // A project file can give a part of the warning.
            eprintln!("warning: {}", one_line(warning, usize::MAX));
        }
        answer(&ctx, &args, writable).await?
    };
    if args.json {
        let text = serde_json::to_string_pretty(&answer)?;
        println!("{}", escape_json(&text));
    } else {
        print!("{}", plain_text(&view(&answer)));
    }
    Ok(ExitCode::SUCCESS)
}

async fn answer(
    ctx: &AppContext,
    args: &RecommendArgs,
    writable: bool,
) -> anyhow::Result<Recommendation> {
    let pin = args.profile.as_deref();
    if let Some(name) = pin {
        // Before the questions to the agent programs.
        ctx.config.routing.resolve(name)?;
    }
    let refresh = async {
        if writable && !args.cached {
            capacity::refresh(&ctx.paths, &ctx.config).await;
        }
    };
    let workers = async {
        if writable {
            capacity::workers(ctx.runtime.as_ref()).await
        } else {
            Err(Reason::NoAccess)
        }
    };
    let agents = ctx.config.routing.candidate_agents(&args.task, pin);
    let checks = Checks::load(&ctx.paths, &ctx.config, agents);
    let ((), workers, checks) = tokio::join!(refresh, workers, checks);
    let (report, checks) = (capacity::read(&ctx.paths, workers).await?, checks?);
    let request = Request {
        routing: &ctx.config.routing,
        report: &report,
        task: &args.task,
        pin,
        check: &|profile| checks.check(profile),
        started: &BTreeMap::new(),
    };
    Ok(recommend(&request)?)
}

/// True when this process cannot read the global configuration. The sandbox of
/// Claude Code on Linux hides the file, so it looks like a missing one. Without
/// the file, `bdm` would tell that the operator defined no profile.
async fn config_is_hidden(paths: &Paths, writable: bool) -> bool {
    match tokio::fs::read(paths.config_file()).await {
        Ok(_) => false,
        Err(err) if err.kind() == ErrorKind::NotFound => !writable,
        Err(err) => err.kind() == ErrorKind::PermissionDenied,
    }
}

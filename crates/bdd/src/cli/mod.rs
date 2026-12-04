//! The command line.
//!
//! `bdd hook` is a fast path: it runs before the argument parser, without a
//! tokio runtime, a configuration file, `bd` or tmux. All other commands run
//! in a tokio runtime and log to `<data>/logs/bdd.log`, never to the terminal.

mod agent;
mod doctor;
mod hook;
mod logging;
mod ls;

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};

use crate::context::{AppContext, LoadOptions};
use agent::PaneSize;

/// A terminal UI for beads that runs coding agents on beads in tmux.
#[derive(Debug, Parser)]
#[command(name = "bdd", version)]
struct Cli {
    /// The directory where the workspace discovery starts.
    #[arg(short = 'C', long = "dir", value_name = "PATH", global = true)]
    dir: Option<PathBuf>,
    /// The tmux socket name. Overrides `tmux.socket`.
    #[arg(long, value_name = "NAME", global = true)]
    socket: Option<String>,
    /// The `bd` program. Overrides `beads.bd_path`.
    #[arg(long, value_name = "PATH", global = true)]
    bd: Option<String>,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Start an agent on a bead, without the TUI.
    Start {
        /// The bead id.
        bead: String,
        /// The pane size, COLUMNSxROWS. The default is the terminal size.
        #[arg(long, value_name = "COLSxROWS")]
        size: Option<PaneSize>,
    },
    /// List the agent sessions of the workspace.
    Ls {
        /// Write JSON instead of a table.
        #[arg(long)]
        json: bool,
    },
    /// Attach the terminal to the agent session of a bead.
    Attach {
        /// A bead id or a session name.
        target: String,
    },
    /// Stop the agent of a bead. The record stays, so a resume is possible.
    Stop {
        /// A bead id or a session name.
        target: String,
    },
    /// Start an exited agent session again, with its conversation.
    Resume {
        /// A bead id or a session name.
        target: String,
        /// The pane size, COLUMNSxROWS. The default is the terminal size.
        #[arg(long, value_name = "COLSxROWS")]
        size: Option<PaneSize>,
    },
    /// Check bd, tmux and the agent CLI, and show the paths of bdd.
    Doctor,
    /// Write a hook record. The agent runs this command.
    #[command(hide = true)]
    Hook {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<OsString>,
    },
}

/// Parses the command line and runs the command, or the TUI when there is
/// no command.
pub fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().collect();
    if args.get(1).is_some_and(|arg| arg == "hook") {
        return hook::run(&args[2..]);
    }
    let cli = Cli::parse_from(args);
    if let Some(Command::Hook { args }) = &cli.command {
        return hook::run(args);
    }
    let _log_guard = logging::init();
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(err) => return fail(&anyhow::Error::new(err).context("cannot start tokio")),
    };
    match runtime.block_on(run(cli)) {
        Ok(code) => code,
        Err(err) => fail(&err),
    }
}

fn fail(err: &anyhow::Error) -> ExitCode {
    tracing::error!("{err:#}");
    eprintln!("bdd: {err:#}");
    ExitCode::FAILURE
}

async fn run(cli: Cli) -> anyhow::Result<ExitCode> {
    let options = LoadOptions {
        dir: match cli.dir {
            Some(dir) => dir,
            None => std::env::current_dir()?,
        },
        socket: cli.socket,
        bd: cli.bd,
    };
    let Some(command) = cli.command else {
        let ctx = AppContext::load(&options).await?;
        crate::tui::run(ctx).await?;
        return Ok(ExitCode::SUCCESS);
    };
    match command {
        Command::Doctor => doctor::run(&options).await,
        Command::Start { bead, size } => {
            let ctx = AppContext::load(&options).await?;
            agent::start(&ctx, &bead, size).await
        }
        Command::Ls { json } => {
            let ctx = AppContext::load(&options).await?;
            ls::run(&ctx, json)
        }
        Command::Attach { target } => {
            let ctx = AppContext::load(&options).await?;
            agent::attach(&ctx, &target).await
        }
        Command::Stop { target } => {
            let ctx = AppContext::load(&options).await?;
            agent::stop(&ctx, &target).await
        }
        Command::Resume { target, size } => {
            let ctx = AppContext::load(&options).await?;
            agent::resume(&ctx, &target, size).await
        }
        Command::Hook { args } => Ok(hook::run(&args)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn the_command_line_definition_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn global_args_go_before_and_after_the_command() {
        let cli = Cli::parse_from(["bdd", "-C", "/w", "ls", "--json", "--socket", "s"]);
        assert_eq!(cli.dir, Some(PathBuf::from("/w")));
        assert_eq!(cli.socket.as_deref(), Some("s"));
        assert!(matches!(cli.command, Some(Command::Ls { json: true })));
    }

    #[test]
    fn start_takes_a_size() {
        let cli = Cli::parse_from(["bdd", "start", "x-1.2", "--size", "120x40"]);
        match cli.command {
            Some(Command::Start { bead, size }) => {
                assert_eq!(bead, "x-1.2");
                assert_eq!(
                    size,
                    Some(PaneSize {
                        cols: 120,
                        rows: 40
                    })
                );
            }
            other => panic!("{other:?}"),
        }
        assert!(Cli::try_parse_from(["bdd", "start", "x", "--size", "0x3"]).is_err());
    }

    #[test]
    fn hook_accepts_any_arguments() {
        let cli = Cli::parse_from(["bdd", "hook", "--event", "Stop", "--status", "idle", "-x"]);
        match cli.command {
            Some(Command::Hook { args }) => assert_eq!(args.len(), 5),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn no_command_opens_the_tui() {
        assert!(Cli::parse_from(["bdd"]).command.is_none());
    }
}

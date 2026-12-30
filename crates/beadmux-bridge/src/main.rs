use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use beadmux_bridge::config;
use beadmux_bridge::tools::HostTools;
use beadmux_bridge::tui::{self, End};
use clap::Parser;

/// Select a project on the host and run bdm inside its VM.
///
/// The overview shows the agents of each configured target. Enter opens the
/// bdm of the selected target, and t opens a shell in its directory. The end
/// of bdm or of the shell returns to the overview. q quits.
#[derive(Parser)]
#[command(name = "bdm-bridge", version)]
struct Args {
    /// The configuration file with the targets. The default is
    /// bdm-bridge/config.toml in the configuration directory of the user.
    #[arg(long, value_name = "FILE", env = "BDM_BRIDGE_CONFIG")]
    config: Option<PathBuf>,
}

fn main() -> ExitCode {
    match run(Args::parse()) {
        Ok(End::Quit) => ExitCode::SUCCESS,
        // The code of a program that the signal stopped.
        Ok(End::Signal(number)) => {
            u8::try_from(128 + number).map_or(ExitCode::FAILURE, ExitCode::from)
        }
        Err(err) => {
            // stderr can be a terminal that closed: `eprintln!` then panics.
            let _ = writeln!(io::stderr(), "bdm-bridge: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: Args) -> Result<End, Box<dyn std::error::Error>> {
    let path = args.config.map_or_else(config::default_path, Ok)?;
    let targets = config::load(&path)?;
    if !tui::available() {
        return Err("the overview needs a terminal as stdin and stdout".into());
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    Ok(runtime.block_on(tui::run(targets, Arc::new(HostTools::default())))?)
}

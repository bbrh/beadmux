use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use beadmux_bridge::config::{self, Target};
use clap::Parser;

/// Select a project on the host and run bdm inside its VM.
///
/// The command prints the configured targets. It does not connect to them.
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
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("bdm-bridge: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: Args) -> Result<(), Box<dyn std::error::Error>> {
    let path = args.config.map_or_else(config::default_path, Ok)?;
    let targets = config::load(&path)?;
    print_targets(&targets)?;
    Ok(())
}

fn print_targets(targets: &[Target]) -> io::Result<()> {
    let mut out = io::stdout().lock();
    for target in targets {
        writeln!(
            out,
            "{}\t{}\t{}\t{}",
            target.name, target.transport, target.machine, target.directory
        )?;
    }
    Ok(())
}

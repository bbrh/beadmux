//! Logs go to `<data>/logs/bdm.log`, never to the terminal: the TUI owns it.
//! The environment variable `BDM_LOG` sets the filter. The default is `info`.

use beadmux_core::Paths;
use tracing_appender::non_blocking::WorkerGuard;
use tracing_appender::rolling::{RollingFileAppender, Rotation};
use tracing_subscriber::EnvFilter;

/// The environment variable with the log filter, for example `debug`.
const LOG_ENV: &str = "BDM_LOG";

/// Starts the file logger. Keep the guard until the end of the program, so
/// that the last lines get written. Returns `None` when the log file cannot
/// open: then `bdm` runs without logs.
pub fn init() -> Option<WorkerGuard> {
    let paths = Paths::from_env().ok()?;
    let file = paths.log_file();
    let dir = file.parent()?;
    let name = file.file_name()?.to_str()?;
    std::fs::create_dir_all(dir).ok()?;
    let appender = RollingFileAppender::builder()
        .rotation(Rotation::NEVER)
        .filename_prefix(name)
        .build(dir)
        .ok()?;
    let (writer, guard) = tracing_appender::non_blocking(appender);
    let filter = EnvFilter::try_from_env(LOG_ENV).unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(writer)
        .with_ansi(false)
        .try_init()
        .ok()?;
    Some(guard)
}

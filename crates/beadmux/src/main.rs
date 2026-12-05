mod brief;
mod cli;
mod context;
mod pull_request;
mod tui;

fn main() -> std::process::ExitCode {
    cli::main()
}

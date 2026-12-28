mod brief;
mod cli;
mod context;
mod delegate;
mod promotion;
mod pull_request;
mod tui;

fn main() -> std::process::ExitCode {
    cli::main()
}

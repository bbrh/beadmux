mod brief;
mod capacity;
mod cli;
mod context;
mod delegate;
mod promoter;
mod promotion;
mod pull_request;
mod queue_ops;
mod queue_starter;
mod recommend;
mod tui;
mod usage;

fn main() -> std::process::ExitCode {
    cli::main()
}

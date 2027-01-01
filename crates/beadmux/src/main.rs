mod brief;
mod capacity;
mod cli;
mod context;
mod course_worker;
mod delegate;
mod promoter;
mod promotion;
mod pull_request;
mod queue_ops;
mod queue_starter;
mod recommend;
mod start;
mod tui;
mod usage;

fn main() -> std::process::ExitCode {
    cli::main()
}

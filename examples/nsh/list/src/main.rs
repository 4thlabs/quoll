use std::process::ExitCode;

use clap::Parser;
use list::{Cli, Command};

fn main() -> anyhow::Result<ExitCode> {
    // Every line the subscriber writes goes through `Scrubbed`, which takes the secrets out of it. nsh's own lines,
    // which it writes through `log`, come too.
    tracing_subscriber::fmt()
        .with_writer(|| quoll::log::Scrubbed::new(std::io::stdout()))
        .init();

    // Not `#[tokio::main]`: the window holds the main thread until it is closed, and `list serve` makes its runtime.
    match Cli::parse().command {
        Command::Serve(serve) => list::serve(serve).map(|()| ExitCode::SUCCESS),
        Command::Window(window) => list::window(window),
    }
}

use std::process::ExitCode;

use clap::Parser;

fn main() -> ExitCode {
    let cli = seek::cli::Cli::parse();
    ExitCode::from(seek::run(cli) as u8)
}

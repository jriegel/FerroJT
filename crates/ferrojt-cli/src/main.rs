//! `ferrojt` command line interface.

mod cli;

use anyhow::Result;
use clap::Parser;

use crate::cli::{Cli, Command};

fn main() {
    let code = match run() {
        Ok(()) => 0,
        Err(err) => {
            eprintln!("error: {err:#}");
            1
        }
    };
    std::process::exit(code);
}

fn run() -> Result<()> {
    let cli = Cli::parse();
    cli::init_tracing(cli.verbose, cli.log.as_deref())?;

    match &cli.command {
        Command::Info(args) => cli::info(args),
        Command::Inspect(args) => cli::inspect(args),
        Command::Dump(args) => cli::dump(args),
        Command::Convert(args) => cli::convert(args),
        Command::Write(args) => cli::write(args),
        Command::Jt2Jt(args) => cli::jt2jt(args),
        Command::Ls(args) => cli::ls(args),
    }
}

use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;
use pklang::cli::{Options, Session, exit_code};

/// Checks a pklang program for errors without compiling it
#[derive(Parser)]
#[command(name = "pkcheck", version)]
struct Cli {
    /// The `.pk` file to check
    file: PathBuf,

    #[command(flatten)]
    options: Options,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let checked = Session::open(&cli.file, &cli.options, false).and_then(|session| session.check());
    exit_code(checked.map(|_| ExitCode::SUCCESS))
}

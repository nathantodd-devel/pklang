use std::process::ExitCode;

use clap::Parser;

/// The pklang language server, for editors, on standard input and output
#[derive(Parser)]
#[command(name = "pklsp", version)]
struct Cli {}

fn main() -> ExitCode {
    Cli::parse();
    match pklang::lsp::run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("pklsp: {error}");
            ExitCode::FAILURE
        }
    }
}

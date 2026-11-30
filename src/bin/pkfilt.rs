use std::process::ExitCode;

use clap::Parser;
use pklang::cli::{Failed, exit_code};
use pklang::codegen::mangle;

/// Turns pklang symbol names back into how they read in source, like
/// `_P3geo3addFL5PointES_` into `geo::add(geo::Point, geo::Point)`
#[derive(Parser)]
#[command(name = "pkfilt", version)]
struct Cli {
    /// Symbols to demangle [default: demangle every symbol in standard
    /// input, as `c++filt` does, so `nm prog | pkfilt` works]
    symbols: Vec<String>,
}

/// Prints each of `symbols` demangled, or if there are none, standard input
/// with its symbols demangled.
fn demangle(symbols: &[String]) -> Result<ExitCode, Failed> {
    use std::io::{BufRead, Write};

    let mut out = std::io::stdout().lock();
    let written = if symbols.is_empty() {
        std::io::stdin().lock().lines().try_for_each(|line| {
            let line = line?;
            writeln!(out, "{}", mangle::demangle_text(&line))
        })
    } else {
        symbols.iter().try_for_each(|symbol| {
            writeln!(
                out,
                "{}",
                mangle::demangle(symbol).unwrap_or_else(|| symbol.clone())
            )
        })
    };
    match written {
        Ok(()) => Ok(ExitCode::SUCCESS),
        Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => Ok(ExitCode::SUCCESS),
        Err(error) => {
            eprintln!("error: {error}");
            Err(Failed)
        }
    }
}

fn main() -> ExitCode {
    exit_code(demangle(&Cli::parse().symbols))
}

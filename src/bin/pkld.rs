use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;
use pklang::cli::{Options, exit_code, link};

/// The pklang linker: links object files from `pkcc -c`, and the parts of the
/// standard library written in pklang, into an executable
#[derive(Parser)]
#[command(name = "pkld", version)]
struct Cli {
    /// The object files (`.o`) and archives (`.a`) to link
    #[arg(required = true)]
    objects: Vec<PathBuf>,

    /// Where to write the executable
    #[arg(short, long, default_value = "a.out")]
    output: PathBuf,

    /// Link a library, like `-lz`
    #[arg(short = 'l', value_name = "LIBRARY")]
    libraries: Vec<String>,

    /// Also look for libraries in this directory
    #[arg(short = 'L', value_name = "DIRECTORY")]
    directories: Vec<String>,

    /// Optimization level of the standard library's code
    #[arg(short = 'O', default_value_t = 0, value_parser = clap::value_parser!(u8).range(0..=3))]
    optimization: u8,

    #[command(flatten)]
    options: Options,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let directories = cli.directories.iter().map(|path| format!("-L{path}"));
    let libraries = cli.libraries.iter().map(|name| format!("-l{name}"));
    let link_options: Vec<_> = directories.chain(libraries).collect();
    let linked = link(
        &cli.objects,
        &link_options,
        &cli.output,
        cli.optimization,
        &cli.options,
    );
    exit_code(linked.map(|()| ExitCode::SUCCESS))
}

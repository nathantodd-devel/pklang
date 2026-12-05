use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;
use pklang::cli::{CompileOptions, Failed, Options, Session, exit_code};

/// The pklang compiler: compiles a program, and the files it imports, to an
/// executable
#[derive(Parser)]
#[command(name = "pkcc", version)]
struct Cli {
    /// The `.pk` file to compile
    file: PathBuf,

    /// Compile only this file, to an object file, without linking (link it
    /// with `pkld`)
    #[arg(short = 'c')]
    object: bool,

    /// Where to write the executable [default: the file's name, without
    /// `.pk`, or with `.o` instead for `-c`]
    #[arg(short, long)]
    output: Option<PathBuf>,

    #[command(flatten)]
    compile: CompileOptions,

    #[command(flatten)]
    options: Options,
}

fn compile(cli: &Cli) -> Result<ExitCode, Failed> {
    let session = Session::open(&cli.file, &cli.options, cli.compile.debug)?
        .with_stack_protector(cli.compile.stack_protector);
    let output = cli.output.clone().unwrap_or_else(|| {
        let mut stem = cli.file.file_stem().unwrap_or_default().to_owned();
        if cli.object {
            stem.push(".o");
        }
        PathBuf::from(stem)
    });
    session.build(&output, cli.compile.optimization, cli.object)?;
    Ok(ExitCode::SUCCESS)
}

fn main() -> ExitCode {
    exit_code(compile(&Cli::parse()))
}

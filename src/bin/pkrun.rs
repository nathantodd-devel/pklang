use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::Parser;
use pklang::cli::{CompileOptions, Failed, Options, Session, exit_code};

/// Compiles a pklang program and runs it
#[derive(Parser)]
#[command(name = "pkrun", version)]
struct Cli {
    /// The `.pk` file to compile
    file: PathBuf,

    #[command(flatten)]
    compile: CompileOptions,

    #[command(flatten)]
    options: Options,

    /// Arguments passed to the program
    #[arg(last = true)]
    args: Vec<String>,
}

/// Builds the program into a temporary directory and runs it, returning its
/// exit code.
fn run(session: &Session, path: &Path, optimization: u8, args: &[String]) -> Result<u8, Failed> {
    let directory = std::env::temp_dir().join(format!("pklang-run-{}", std::process::id()));
    std::fs::create_dir_all(&directory).map_err(|error| {
        session.fail(&format!("could not create a temporary directory: {error}"))
    })?;
    let stem = path.file_stem().unwrap_or_default();
    let executable = directory.join(stem);

    let built = session.build(&executable, optimization, false);
    let status = built.and_then(|()| {
        std::process::Command::new(&executable)
            .args(args)
            .status()
            .map_err(|error| session.fail(&format!("could not run the program: {error}")))
    });
    let _ = std::fs::remove_dir_all(&directory);

    let status = status?;
    // A program killed by a signal exits like a shell would report it
    #[cfg(unix)]
    if let Some(signal) = std::os::unix::process::ExitStatusExt::signal(&status) {
        return Ok(128u8.wrapping_add(signal as u8));
    }
    Ok(status.code().unwrap_or(1) as u8)
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let code = Session::open(&cli.file, &cli.options, cli.compile.debug)
        .map(|session| session.with_stack_protector(cli.compile.stack_protector))
        .and_then(|session| run(&session, &cli.file, cli.compile.optimization, &cli.args))
        .map(ExitCode::from);
    exit_code(code)
}

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, ValueEnum};
use pklang::cli::{Failed, Options, Session, exit_code};

/// Prints what one stage of the pklang compiler produces
#[derive(Parser)]
#[command(name = "pkemit", version)]
struct Cli {
    #[arg(value_enum)]
    stage: Stage,

    /// The `.pk` file to compile
    file: PathBuf,

    /// Write to this file instead of standard output
    #[arg(short, long)]
    output: Option<PathBuf>,

    /// With `llvm`, include debug info, for gdb and lldb: line tables,
    /// functions, and variables with their types
    #[arg(short = 'g')]
    debug: bool,

    #[command(flatten)]
    options: Options,
}

#[derive(Clone, Copy, ValueEnum)]
enum Stage {
    /// The tokens, as JSON
    Tokens,
    /// The syntax tree, as JSON
    Ast,
    /// The LLVM IR, as `.ll` text
    Llvm,
}

fn write_output(session: &Session, output: Option<&Path>, text: &str) -> Result<(), Failed> {
    match output {
        Some(path) => std::fs::write(path, text).map_err(|error| {
            session.fail(&format!("could not write `{}`: {error}", path.display()))
        }),
        None => {
            print!("{text}");
            Ok(())
        }
    }
}

fn emit(cli: &Cli) -> Result<ExitCode, Failed> {
    let session = Session::open(&cli.file, &cli.options, cli.debug)?;
    let text = match cli.stage {
        Stage::Tokens => {
            let tokens = session.tokens()?;
            serde_json::to_string_pretty(&tokens).expect("tokens serialize to JSON") + "\n"
        }
        Stage::Ast => {
            let ast = session.ast()?;
            serde_json::to_string_pretty(&ast).expect("the AST serializes to JSON") + "\n"
        }
        Stage::Llvm => session.llvm()?,
    };
    write_output(&session, cli.output.as_deref(), &text)?;
    Ok(ExitCode::SUCCESS)
}

fn main() -> ExitCode {
    exit_code(emit(&Cli::parse()))
}

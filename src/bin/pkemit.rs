use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, ValueEnum};
use pklang::cli::{Failed, Options, Session, StackProtectorChoice, exit_code};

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

    /// With `llvm` or `asm`, the optimization level LLVM's passes run at
    #[arg(short = 'O', default_value_t = 0, value_parser = clap::value_parser!(u8).range(0..=3))]
    optimization: u8,

    /// With `llvm` or `asm`, include debug info, for gdb and lldb: line tables,
    /// functions, and variables with their types
    #[arg(short = 'g')]
    debug: bool,

    /// With `llvm` or `asm`, which functions check for a smashed stack
    /// before they return
    #[arg(long, value_enum, default_value_t = StackProtectorChoice::Strong)]
    stack_protector: StackProtectorChoice,

    #[command(flatten)]
    options: Options,
}

#[derive(Clone, Copy, ValueEnum)]
enum Stage {
    /// The tokens, as JSON
    Tokens,
    /// The syntax tree, as JSON
    Ast,
    /// The LLVM IR, as `.ll` text, after LLVM's passes
    Llvm,
    /// The assembly the LLVM IR compiles to, for this machine
    Asm,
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
    let session = Session::open(&cli.file, &cli.options, cli.debug)?
        .with_stack_protector(cli.stack_protector);
    let text = match cli.stage {
        Stage::Tokens => {
            let tokens = session.tokens()?;
            serde_json::to_string_pretty(&tokens).expect("tokens serialize to JSON") + "\n"
        }
        Stage::Ast => {
            let ast = session.ast()?;
            serde_json::to_string_pretty(&ast).expect("the AST serializes to JSON") + "\n"
        }
        Stage::Llvm => session.llvm(cli.optimization)?,
        Stage::Asm => session.assembly(cli.optimization)?,
    };
    write_output(&session, cli.output.as_deref(), &text)?;
    Ok(ExitCode::SUCCESS)
}

fn main() -> ExitCode {
    exit_code(emit(&Cli::parse()))
}

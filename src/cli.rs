//! What the command-line tools in `src/bin` share.

use std::fmt;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

use clap::{Args, ValueEnum};

use crate::codegen::{self, StackProtector, mangle};
use crate::diagnostic::Renderer;
use crate::modules::{self, Imported};
use crate::{Ast, CheckedProgram, Checker, GenericError, Parser, TokenStream, Tokenizer};

/// Options of every tool that reads or links programs.
#[derive(Args)]
pub struct Options {
    /// Print how long each stage takes
    #[arg(long)]
    pub time: bool,

    /// When to color error messages
    #[arg(long, value_enum, default_value_t = ColorChoice::Auto)]
    pub color: ColorChoice,

    /// Use an optional library, like `http` for `std::http`, and link what it
    /// needs
    #[arg(
        id = "use",
        long = "use",
        value_name = "LIBRARY",
        value_delimiter = ','
    )]
    pub libraries: Vec<String>,

    /// Define a constant for `#if` and the program: `-D DEBUG` is `true`,
    /// and `-D SIZE=4096` an integer. `defined(NAME)` tests for one
    #[arg(short = 'D', value_name = "NAME[=VALUE]")]
    pub defines: Vec<String>,
}

impl Options {
    /// Sets the defines of `-D` for every file checked.
    fn define(&self) -> Result<(), Failed> {
        let defines = self
            .defines
            .iter()
            .map(|define| crate::checker::parse_define(define))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|message| fail(self.color(), &message))?;
        crate::checker::set_defines(defines);
        Ok(())
    }

    /// Makes the standard library include the libraries of `--use`.
    fn use_libraries(&self) -> Result<(), Failed> {
        modules::use_libraries(&self.libraries).map_err(|unknown| {
            let message = match modules::libraries().join(", ") {
                none if none.is_empty() => {
                    format!("there is no library `{unknown}`; no optional libraries are installed")
                }
                libraries => format!("there is no library `{unknown}`; there is: {libraries}"),
            };
            fail(self.color(), &message)
        })
    }

    /// Whether to color error messages.
    pub fn color(&self) -> bool {
        match self.color {
            ColorChoice::Always => true,
            ColorChoice::Never => false,
            ColorChoice::Auto => {
                std::io::stderr().is_terminal() && std::env::var_os("NO_COLOR").is_none()
            }
        }
    }
}

/// Options of the tools that compile programs.
#[derive(Args)]
pub struct CompileOptions {
    /// Optimization level
    #[arg(short = 'O', default_value_t = 0, value_parser = clap::value_parser!(u8).range(0..=3))]
    pub optimization: u8,

    /// Include debug info, for gdb and lldb: line tables, functions,
    /// and variables with their types
    #[arg(short = 'g')]
    pub debug: bool,

    /// Which functions check for a smashed stack before they return
    #[arg(long, value_enum, default_value_t = StackProtectorChoice::Strong)]
    pub stack_protector: StackProtectorChoice,
}

/// The choices of `--stack-protector`, as clang's `-fstack-protector`
/// options.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
pub enum StackProtectorChoice {
    /// None of them: `-fno-stack-protector`
    Off,
    /// Those with character arrays of 8 bytes or more: `-fstack-protector`
    Basic,
    /// Those with any local array, or a local whose address is taken:
    /// `-fstack-protector-strong`
    #[default]
    Strong,
    /// Every function: `-fstack-protector-all`
    All,
}

impl From<StackProtectorChoice> for StackProtector {
    fn from(choice: StackProtectorChoice) -> Self {
        match choice {
            StackProtectorChoice::Off => StackProtector::Off,
            StackProtectorChoice::Basic => StackProtector::Basic,
            StackProtectorChoice::Strong => StackProtector::Strong,
            StackProtectorChoice::All => StackProtector::All,
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
pub enum ColorChoice {
    /// Color when writing to a terminal, unless NO_COLOR is set
    Auto,
    Always,
    Never,
}

/// The exit code a tool's `main` returns.
pub fn exit_code(result: Result<ExitCode, Failed>) -> ExitCode {
    result.unwrap_or(ExitCode::FAILURE)
}

/// Prints an error that isn't at a place in a source file.
pub fn fail(color: bool, message: &str) -> Failed {
    eprintln!("{}", Renderer::new("", color).header(message));
    Failed
}

/// Runs one stage, printing how long it takes if `time` is set.
fn timed<T>(time: bool, stage: &str, run: impl FnOnce() -> T) -> T {
    let start = Instant::now();
    let result = run();
    if time {
        eprintln!("{stage}: {:.3} ms", start.elapsed().as_secs_f64() * 1000.0);
    }
    result
}

/// Links object files, and the standard library's own code, into an
/// executable.
pub fn link(
    objects: &[PathBuf],
    link_options: &[String],
    output: &Path,
    optimization: u8,
    options: &Options,
) -> Result<(), Failed> {
    let color = options.color();
    options.use_libraries()?;
    for object in objects {
        if let Err(error) = std::fs::File::open(object) {
            let file = object.display();
            return Err(fail(color, &format!("could not read `{file}`: {error}")));
        }
    }
    let prelude = timed(
        options.time,
        "Loading the standard library",
        modules::prelude,
    );
    if prelude.directory.is_none() {
        return Err(fail(color, NO_STANDARD_LIBRARY));
    }
    for file in &prelude.files {
        if !file.errors.is_empty() {
            return Err(fail(
                color,
                &format!("the standard library's `{}` has errors", file.name()),
            ));
        }
    }
    timed(options.time, "Linking", || {
        let modules = codegen::standard_modules()?;
        let modules: Vec<_> = modules.iter().collect();
        codegen::driver::link_objects(objects, &modules, link_options, output, optimization)
    })
    .map_err(|error| fail(color, &error.to_string()))
}

const NO_STANDARD_LIBRARY: &str =
    "could not find the standard library; set PKLANG_STD to its `std` directory";

/// Compiling stopped; the reason has already been printed.
pub struct Failed;

/// A file that passed the checker, with the files it imports.
pub struct Checked {
    ast: Ast,
    program: CheckedProgram,
    imported: Imported,
}

/// One source file going through the compiler.
pub struct Session {
    path: PathBuf,
    file: String,
    source: String,
    color: bool,
    time: bool,
    /// Build with debug info.
    debug: bool,
    /// Which functions get stack canaries.
    stack_protector: StackProtector,
}

impl Session {
    pub fn open(path: &Path, options: &Options, debug: bool) -> Result<Self, Failed> {
        let color = options.color();
        options.define()?;
        options.use_libraries()?;
        let file = path.display().to_string();

        match std::fs::read_to_string(path) {
            Ok(source) => Ok(Self {
                path: path.to_owned(),
                file,
                source,
                color,
                time: options.time,
                debug,
                stack_protector: StackProtector::default(),
            }),
            Err(error) => {
                let renderer = Renderer::new("", color);
                eprintln!(
                    "{}",
                    renderer.header(&format!("could not read `{file}`: {error}"))
                );
                Err(Failed)
            }
        }
    }

    fn timed<T>(&self, stage: &str, run: impl FnOnce() -> T) -> T {
        timed(self.time, stage, run)
    }

    /// Prints each error with its source line, then a summary.
    fn report<K: fmt::Display>(&self, errors: &[GenericError<K>]) -> Failed {
        self.report_file(&self.file, &self.source, errors)
    }

    fn report_file<K: fmt::Display>(
        &self,
        file: &str,
        source: &str,
        errors: &[GenericError<K>],
    ) -> Failed {
        let renderer = Renderer::new(source, self.color);
        for error in errors {
            eprintln!("{}\n", renderer.render(error));
        }
        let count = match errors.len() {
            1 => "an error".to_owned(),
            count => format!("{count} errors"),
        };
        eprintln!(
            "{}",
            renderer.header(&format!("could not compile `{file}` due to {count}"))
        );
        Failed
    }

    /// After an error in `source`, says if it's using an optional library
    /// without `--use`.
    fn suggest_library(&self, source: &str) {
        if let Some(library) = modules::missing_library(source) {
            eprintln!("help: `std::{library}` is an optional library; add `--use {library}`");
        }
    }

    pub fn fail(&self, message: &str) -> Failed {
        fail(self.color, message)
    }

    pub fn tokens(&self) -> Result<TokenStream, Failed> {
        let mut tokenizer = Tokenizer::new(self.source.clone(), Some(&self.file));
        self.timed("Tokenizing", || tokenizer.tokenize())
            .map_err(|errors| self.report(&errors))
    }

    pub fn ast(&self) -> Result<Ast, Failed> {
        let mut parser = Parser::new(self.tokens()?, Some(&self.file));
        self.timed("Parsing", || parser.parse().cloned())
            .map_err(|errors| self.report(errors))
    }

    /// Checks the file after the files it imports. If an imported file has
    /// errors, they're reported instead.
    pub fn check(&self) -> Result<Checked, Failed> {
        let ast = self.ast()?;
        let imported = self.timed("Loading imports", || {
            modules::load_imports(&self.path, &ast)
        });
        let prelude = self.timed("Loading the standard library", modules::prelude);
        if prelude.directory.is_none() {
            return Err(self.fail(NO_STANDARD_LIBRARY));
        }
        let mut failed = None;
        for file in prelude.files.iter().chain(&imported.files) {
            if !file.errors.is_empty() {
                failed = Some(self.report_file(&file.name(), &file.source, &file.errors));
                self.suggest_library(&file.source);
            }
        }
        if let Some(failed) = failed {
            return Err(failed);
        }

        let imports = imported.imports.clone();
        let program = self
            .timed("Checking", || {
                Checker::new(Some(&self.file))
                    .with_imports(imports)
                    .check(&ast)
            })
            .map_err(|errors| {
                let failed = self.report(&errors);
                self.suggest_library(&self.source);
                failed
            })?;
        Ok(Checked {
            ast,
            program,
            imported,
        })
    }

    /// Protects the stack of the code it builds at `choice`, instead of the
    /// default, `strong`.
    pub fn with_stack_protector(mut self, choice: StackProtectorChoice) -> Self {
        self.stack_protector = choice.into();
        self
    }

    fn lower(
        &self,
        file: &str,
        ast: &Ast,
        program: &CheckedProgram,
    ) -> Result<codegen::ir::Module, Failed> {
        let mut module = codegen::lower(ast, program, Some(file))
            .map_err(|error| self.fail(&error.to_string()))?;
        module.debug = self.debug;
        codegen::protect_stack(&mut module, self.stack_protector);
        Ok(module)
    }

    /// The LLVM IR of this file alone, after LLVM's passes at `optimization`:
    /// what its machine code is generated from.
    pub fn llvm(&self, optimization: u8) -> Result<String, Failed> {
        let checked = self.check()?;
        let module = self.timed("Generating code", || {
            self.lower(&self.file, &checked.ast, &checked.program)
        })?;
        self.timed("Building", || codegen::driver::llvm(&module, optimization))
            .map_err(|error| self.fail(&error.to_string()))
    }

    /// The assembly this file alone compiles to.
    pub fn assembly(&self, optimization: u8) -> Result<String, Failed> {
        let checked = self.check()?;
        let module = self.timed("Generating code", || {
            self.lower(&self.file, &checked.ast, &checked.program)
        })?;
        self.timed("Building", || {
            codegen::driver::assembly(&module, optimization)
        })
        .map_err(|error| self.fail(&error.to_string()))
    }

    /// Builds an executable from this file and the files it imports, or with
    /// `object`, an object file from this file alone.
    pub fn build(&self, output: &Path, optimization: u8, object: bool) -> Result<(), Failed> {
        let checked = self.check()?;
        let module = mangle::module_name(Some(&self.file));
        if let Some((first, second)) = checked.imported.clashing_modules(&module) {
            let first = if first.is_empty() { &self.file } else { &first };
            return Err(self.fail(&format!(
                "`{first}` and `{second}` have the same module name, so their symbols \
                 would clash; rename one"
            )));
        }

        let modules = self.timed("Generating code", || {
            let mut modules = vec![self.lower(&self.file, &checked.ast, &checked.program)?];
            if !object {
                let fail = |error: codegen::CodegenError| self.fail(&error.to_string());
                modules.extend(codegen::standard_modules().map_err(fail)?);
                for file in &checked.imported.files {
                    let mut module =
                        codegen::lower_module(&file.ast, &file.program, file.module.clone())
                            .map_err(fail)?;
                    module.source = Some(file.name());
                    modules.push(module);
                }
                for module in &mut modules {
                    module.debug = self.debug;
                    codegen::protect_stack(module, self.stack_protector);
                }
            }
            Ok(modules)
        })?;

        self.timed("Building", || {
            if object {
                codegen::driver::build_object(&modules[0], output, optimization)
            } else {
                let modules: Vec<_> = modules.iter().collect();
                codegen::driver::link_executable(&modules, output, optimization)
            }
        })
        .map_err(|error| self.fail(&error.to_string()))
    }
}

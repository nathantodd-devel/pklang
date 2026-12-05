//! Builds executables and object files from IR modules.
//!
//! With the `inkwell` feature (the default), each module is compiled to an
//! object file in-process through LLVM's API, and the system's C compiler
//! (`$CC`, or `cc`) only links them. Without it, each module is written as
//! `.ll` text and clang compiles and links it.

use std::path::{Path, PathBuf};
use std::process::Command;

use super::CodegenError;
use super::ir::Module;
use crate::modules::Link;

/// Compiles `modules` and links them into an executable at `output`. Their
/// names must differ.
pub fn link_executable(
    modules: &[&Module],
    output: &Path,
    optimization: u8,
) -> Result<(), CodegenError> {
    link_objects(&[], modules, &[], output, optimization)
}

/// Links `objects`, compiled earlier, with `modules`, compiled now, into an
/// executable at `output`. `options` are passed on to the C compiler.
pub fn link_objects(
    objects: &[PathBuf],
    modules: &[&Module],
    options: &[String],
    output: &Path,
    optimization: u8,
) -> Result<(), CodegenError> {
    let mut options = options.to_vec();
    options.extend(dead_code_options().iter().map(|&option| option.to_owned()));
    for link in &crate::modules::prelude().links {
        options.push(link_option(link));
    }
    link(objects, modules, &options, output, optimization)
}

/// Tells the linker to drop code and data nothing reaches from `main`, like
/// the standard library's functions a program doesn't call. Each function
/// and global is in a section of its own on ELF, so it can.
fn dead_code_options() -> &'static [&'static str] {
    if cfg!(target_os = "linux") {
        &["-Wl,--gc-sections"]
    } else if cfg!(target_vendor = "apple") {
        &["-Wl,-dead_strip"]
    } else {
        &[]
    }
}

/// How to tell the C compiler to link `library`. Distributions put the
/// `libcurl.so` that `-lcurl` looks for in a development package, but
/// linking only takes the library itself.
fn link_option(library: &Link) -> String {
    if cfg!(target_os = "linux")
        && let Some(file) = &library.file
    {
        // Prints the name back if it isn't found
        let installed = |name: &str| {
            Command::new(linker())
                .arg(format!("-print-file-name={name}"))
                .output()
                .is_ok_and(|output| output.stdout.contains(&b'/'))
        };
        let name = &library.name;
        if !installed(&format!("lib{name}.so"))
            && !installed(&format!("lib{name}.a"))
            && installed(file)
        {
            return format!("-l:{file}");
        }
    }
    format!("-l{}", library.name)
}

/// The C compiler that links executables.
fn linker() -> String {
    if cfg!(feature = "inkwell") {
        std::env::var("CC").unwrap_or_else(|_| "cc".to_owned())
    } else {
        "clang".to_owned()
    }
}

/// Compiles one module to an object file at `output`, for linking later.
pub fn build_object(module: &Module, output: &Path, optimization: u8) -> Result<(), CodegenError> {
    compile(module, output, optimization)
}

/// The assembly of the object file `build_object` makes, in the host's syntax.
#[cfg(feature = "inkwell")]
pub fn assembly(module: &Module, optimization: u8) -> Result<String, CodegenError> {
    super::inkwell::InkwellBackend { optimization }.assembly(module)
}

/// The assembly of the object file `build_object` makes, in the host's syntax.
#[cfg(not(feature = "inkwell"))]
pub fn assembly(module: &Module, optimization: u8) -> Result<String, CodegenError> {
    let scratch = Scratch::new()?;
    let sources = write_sources(&scratch, &[module])?;
    let output = scratch.0.join("output.s");
    let mut command = Command::new("clang");
    command.arg("-S").arg("-x").arg("ir").args(&sources);
    run_clang(command, &output, optimization)?;
    Ok(std::fs::read_to_string(output)?)
}

/// The LLVM IR after LLVM's passes at `optimization`, as `.ll` text: what
/// `build_object` generates machine code from.
#[cfg(feature = "inkwell")]
pub fn llvm(module: &Module, optimization: u8) -> Result<String, CodegenError> {
    super::inkwell::InkwellBackend { optimization }.ir(module)
}

/// The LLVM IR after LLVM's passes at `optimization`, as `.ll` text: what
/// `build_object` generates machine code from.
#[cfg(not(feature = "inkwell"))]
pub fn llvm(module: &Module, optimization: u8) -> Result<String, CodegenError> {
    let scratch = Scratch::new()?;
    let sources = write_sources(&scratch, &[module])?;
    let output = scratch.0.join("output.ll");
    let mut command = Command::new("clang");
    command
        .arg("-S")
        .arg("-emit-llvm")
        .arg("-x")
        .arg("ir")
        .args(&sources);
    run_clang(command, &output, optimization)?;
    Ok(std::fs::read_to_string(output)?)
}

/// A directory for intermediate files, removed when dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Result<Self, CodegenError> {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let directory = std::env::temp_dir().join(format!(
            "pklang-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&directory)?;
        Ok(Self(directory))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(feature = "inkwell")]
fn compile(module: &Module, output: &Path, optimization: u8) -> Result<(), CodegenError> {
    use super::Backend;
    use super::inkwell::InkwellBackend;

    let bytes = InkwellBackend { optimization }.emit(module)?;
    std::fs::write(output, bytes)?;
    Ok(())
}

#[cfg(feature = "inkwell")]
fn link(
    objects: &[PathBuf],
    modules: &[&Module],
    options: &[String],
    output: &Path,
    optimization: u8,
) -> Result<(), CodegenError> {
    let scratch = Scratch::new()?;
    let mut compiled = Vec::new();
    for module in modules {
        let path = scratch.0.join(format!("{}.o", module.name));
        compile(module, &path, optimization)?;
        compiled.push(path);
    }
    let linker = linker();
    let mut command = Command::new(&linker);
    command
        .args(objects)
        .args(&compiled)
        .args(options)
        // `std`'s math functions are in libm
        .arg("-lm")
        .arg("-o")
        .arg(output);
    run(
        command,
        &linker,
        "a C compiler is needed to link executables; install one, or set CC to one",
    )
}

#[cfg(not(feature = "inkwell"))]
fn compile(module: &Module, output: &Path, optimization: u8) -> Result<(), CodegenError> {
    let scratch = Scratch::new()?;
    let sources = write_sources(&scratch, &[module])?;
    let mut command = Command::new("clang");
    command.arg("-c").arg("-x").arg("ir").args(&sources);
    run_clang(command, output, optimization)
}

#[cfg(not(feature = "inkwell"))]
fn link(
    objects: &[PathBuf],
    modules: &[&Module],
    options: &[String],
    output: &Path,
    optimization: u8,
) -> Result<(), CodegenError> {
    let scratch = Scratch::new()?;
    let sources = write_sources(&scratch, modules)?;
    let mut command = Command::new("clang");
    command.args(objects).arg("-x").arg("ir").args(&sources);
    command
        .args(options)
        // `std`'s math functions are in libm
        .arg("-lm");
    run_clang(command, output, optimization)
}

/// Writes each module as `.ll` text.
#[cfg(not(feature = "inkwell"))]
fn write_sources(scratch: &Scratch, modules: &[&Module]) -> Result<Vec<PathBuf>, CodegenError> {
    use super::Backend;
    use super::text::TextBackend;

    let mut sources = Vec::new();
    for module in modules {
        let source = scratch.0.join(format!("{}.ll", module.name));
        std::fs::write(&source, TextBackend.emit(module)?)?;
        sources.push(source);
    }
    Ok(sources)
}

#[cfg(not(feature = "inkwell"))]
fn run_clang(mut command: Command, output: &Path, optimization: u8) -> Result<(), CodegenError> {
    command
        .arg("-o")
        .arg(output)
        .arg(format!("-O{optimization}"))
        // A section per function and global, as the inkwell backend makes,
        // for `dead_code_options`
        .arg("-ffunction-sections")
        .arg("-fdata-sections")
        // The module has no target triple, so clang supplies the host's
        .arg("-Wno-override-module");
    run(
        command,
        "clang",
        "clang is needed to build executables; install it, or use `pkemit llvm` to get the LLVM IR",
    )
}

/// Runs a tool, reporting how it failed if it did.
fn run(mut command: Command, tool: &str, missing: &str) -> Result<(), CodegenError> {
    let result = command.output().map_err(|error| CodegenError::Tool {
        tool: tool.to_owned(),
        message: if error.kind() == std::io::ErrorKind::NotFound {
            format!("{tool} was not found on the PATH; {missing}.")
        } else {
            error.to_string()
        },
    })?;
    if !result.status.success() {
        return Err(CodegenError::Tool {
            tool: tool.to_owned(),
            message: String::from_utf8_lossy(&result.stderr).into_owned(),
        });
    }
    Ok(())
}

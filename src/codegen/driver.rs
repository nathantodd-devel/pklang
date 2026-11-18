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

/// Compiles `modules` and links them into an executable at `output`. Their
/// names must differ.
pub fn link_executable(
    modules: &[&Module],
    output: &Path,
    optimization: u8,
) -> Result<(), CodegenError> {
    build(modules, output, optimization, false)
}

/// Compiles one module to an object file at `output`, for linking later.
pub fn build_object(module: &Module, output: &Path, optimization: u8) -> Result<(), CodegenError> {
    build(&[module], output, optimization, true)
}

/// A directory for intermediate files, removed when dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Result<Self, CodegenError> {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let directory = std::env::temp_dir().join(format!(
            "minlang-{}-{}",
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
fn build(
    modules: &[&Module],
    output: &Path,
    optimization: u8,
    object: bool,
) -> Result<(), CodegenError> {
    use super::Backend;
    use super::inkwell::InkwellBackend;

    let backend = InkwellBackend { optimization };
    if object {
        let bytes = backend.emit(modules[0])?;
        std::fs::write(output, bytes)?;
        return Ok(());
    }

    let scratch = Scratch::new()?;
    let mut objects = Vec::new();
    for module in modules {
        let path = scratch.0.join(format!("{}.o", module.name));
        std::fs::write(&path, backend.emit(module)?)?;
        objects.push(path);
    }
    let linker = std::env::var("CC").unwrap_or_else(|_| "cc".to_owned());
    let mut command = Command::new(&linker);
    command
        .args(&objects)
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
fn build(
    modules: &[&Module],
    output: &Path,
    optimization: u8,
    object: bool,
) -> Result<(), CodegenError> {
    use super::Backend;
    use super::text::TextBackend;

    let scratch = Scratch::new()?;
    let mut sources = Vec::new();
    for module in modules {
        let source = scratch.0.join(format!("{}.ll", module.name));
        std::fs::write(&source, TextBackend.emit(module)?)?;
        sources.push(source);
    }

    let mut command = Command::new("clang");
    command.arg("-x").arg("ir").args(&sources);
    if object {
        command.arg("-c");
    } else {
        // `std`'s math functions are in libm
        command.arg("-lm");
    }
    command
        .arg("-o")
        .arg(output)
        .arg(format!("-O{optimization}"))
        // The module has no target triple, so clang supplies the host's
        .arg("-Wno-override-module");
    run(
        command,
        "clang",
        "clang is needed to build executables; install it, or use `minlang emit llvm` to get the LLVM IR",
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

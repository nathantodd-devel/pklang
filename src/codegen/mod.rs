//! Code generation: lowering a checked program to LLVM IR, then emitting it
//! through a backend.
//!
//! Lowering produces a backend-neutral [`ir::Module`]. The text backend writes
//! it as `.ll`, which [`driver`] compiles with clang. An inkwell backend can
//! be added behind the `inkwell` feature without changing the lowering.

mod debug;
pub mod driver;
pub mod ir;
pub mod layout;
mod lower;
pub mod mangle;
pub mod text;

#[cfg(feature = "inkwell")]
mod dwarf;
#[cfg(feature = "inkwell")]
pub mod inkwell;

use std::fmt;

pub use lower::{lower, lower_module};
pub use text::TextBackend;

/// Which functions check for a smashed stack before they return, as
/// clang's `-fstack-protector` options choose. A protected function puts a
/// random value, the canary, between its locals and the return address,
/// and calls `__stack_chk_fail`, which aborts, if it changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StackProtector {
    /// None of them
    Off,
    /// Those with character arrays of 8 bytes or more, or `alloca`s:
    /// `-fstack-protector`
    Basic,
    /// Those with any local array, or a local whose address is taken:
    /// `-fstack-protector-strong`
    #[default]
    Strong,
    /// Every function: `-fstack-protector-all`
    All,
}

impl StackProtector {
    /// The LLVM function attribute that asks for it.
    fn attribute(self) -> Option<&'static str> {
        match self {
            StackProtector::Off => None,
            StackProtector::Basic => Some("ssp"),
            StackProtector::Strong => Some("sspstrong"),
            StackProtector::All => Some("sspreq"),
        }
    }
}

/// Protects the stack of every function `module` defines at `level`,
/// replacing the level it had.
pub fn protect_stack(module: &mut ir::Module, level: StackProtector) {
    let levels = [
        StackProtector::Basic,
        StackProtector::Strong,
        StackProtector::All,
    ]
    .map(|level| level.attribute());
    for function in &mut module.functions {
        function
            .attributes
            .retain(|attribute| !levels.contains(&Some(attribute.as_str())));
        if let Some(attribute) = level.attribute() {
            function.attributes.push(attribute.to_owned());
        }
    }
}

/// The standard library's modules that define code, which every executable
/// links: functions written in pklang, like `std::reflection::demangle`.
/// Their stacks are protected at the default level.
pub fn standard_modules() -> Result<Vec<ir::Module>, CodegenError> {
    let prelude = crate::modules::prelude();
    prelude
        .files
        .iter()
        .filter(|file| crate::modules::Prelude::defines_code(file))
        .map(|file| {
            let mut module = lower_module(&file.ast, &file.program, file.module.clone())?;
            module.source = Some(file.name());
            protect_stack(&mut module, StackProtector::default());
            Ok(module)
        })
        .collect()
}

/// Turns an IR module into some output, like `.ll` text or an object file.
pub trait Backend {
    type Output;

    fn emit(&self, module: &ir::Module) -> Result<Self::Output, CodegenError>;
}

#[derive(Debug)]
pub enum CodegenError {
    /// A construct code generation can't handle yet.
    Unsupported(String),
    /// An external tool, like clang, failed.
    Tool {
        tool: String,
        message: String,
    },
    Io(std::io::Error),
}

impl fmt::Display for CodegenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported(message) => f.write_str(message),
            Self::Tool { tool, message } => write!(f, "{tool} failed:\n{message}"),
            Self::Io(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for CodegenError {}

impl From<std::io::Error> for CodegenError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

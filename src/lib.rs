/// Names this compiler in what it builds: the producer of their debug info,
/// and the `.comment` section of their object files, as `readelf -p .comment`
/// shows.
pub const COMPILER_STRING: &str = concat!("pklang ", env!("CARGO_PKG_VERSION"), " (", env!("BUILD_DATE_0"), "-", env!("BUILD_DATE_1"), "-", env!("BUILD_DATE_2"), ")");

pub mod checker;
pub mod cli;
pub mod codegen;
pub mod diagnostic;
pub mod error;
pub mod lsp;
pub mod modules;
pub mod parser;
pub mod tokenizer;

pub use checker::*;
pub use error::*;
pub use parser::*;
pub use tokenizer::*;

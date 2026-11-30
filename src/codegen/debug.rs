//! What both backends need to describe a module for debuggers.

use std::collections::HashMap;
use std::path::Path;

use super::ir::{DebugComposite, DebugType, Module};

/// DWARF 4. Under 5, LLVM gives each object file a `.debug_names` index,
/// and gdb ignores the indexes of executables that link several, along
/// with, it turns out, their functions. LLVM's C API can't turn them off.
pub const DWARF_VERSION: u32 = 4;

/// The file a module is compiled from, as (name, directory). The directory
/// is absolute, so a debugger finds the file from anywhere.
pub fn source_file(module: &Module) -> (String, String) {
    let Some(source) = &module.source else {
        return (format!("{}.pk", module.name), String::new());
    };
    let path = std::path::absolute(source).unwrap_or_else(|_| Path::new(source).to_owned());
    let name = path.file_name().map_or_else(
        || source.clone(),
        |name| name.to_string_lossy().into_owned(),
    );
    let directory = path
        .parent()
        .map(|directory| directory.display().to_string())
        .unwrap_or_default();
    (name, directory)
}

/// The `(size, alignment)` in bytes of a module's composite types, by key.
pub type CompositeSizes = HashMap<String, (u64, u64)>;

pub fn composite_sizes(module: &Module) -> CompositeSizes {
    module
        .debug_types
        .iter()
        .map(|composite: &DebugComposite| {
            (composite.key.clone(), (composite.size, composite.align))
        })
        .collect()
}

/// `(size, alignment)` of a type in bits.
pub fn size_align(ty: &DebugType, composites: &CompositeSizes) -> (u64, u64) {
    match ty {
        DebugType::Void => (0, 8),
        DebugType::Basic { bits, .. } => (*bits, *bits),
        DebugType::Pointer(_) => (64, 64),
        DebugType::Array { element, count } => {
            let (size, align) = size_align(element, composites);
            (size * count, align)
        }
        DebugType::Named(key) => composites
            .get(key)
            .map_or((0, 8), |(size, align)| (size * 8, align * 8)),
    }
}

//! Debug info for the inkwell backend, built with LLVM's `DIBuilder` through
//! llvm-sys: inkwell's wrapper can't make the placeholder types that let
//! structs point at each other.

use std::collections::HashMap;

use inkwell::llvm_sys::LLVMModuleFlagBehavior;
use inkwell::llvm_sys::core as llvm;
use inkwell::llvm_sys::debuginfo as di;
use inkwell::llvm_sys::debuginfo::LLVMDIFlags;
use inkwell::llvm_sys::prelude::{
    LLVMBasicBlockRef, LLVMContextRef, LLVMDIBuilderRef, LLVMMetadataRef, LLVMModuleRef,
    LLVMValueRef,
};

use super::debug;
use super::ir::{
    DebugComposite, DebugCompositeKind, DebugEncoding, DebugType, Function, FunctionDebug, Linkage,
    Module,
};

// DWARF tags and encodings, which llvm-sys leaves as numbers
const DW_TAG_STRUCTURE_TYPE: u32 = 0x13;
const DW_TAG_UNION_TYPE: u32 = 0x17;
const DW_TAG_ENUMERATION_TYPE: u32 = 0x04;
const DW_ATE_BOOLEAN: u32 = 0x02;
const DW_ATE_FLOAT: u32 = 0x04;
const DW_ATE_SIGNED: u32 = 0x05;
const DW_ATE_UNSIGNED: u32 = 0x07;
const DW_ATE_UNSIGNED_CHAR: u32 = 0x08;

/// The compiler's name in a module, which ends up in the object file's
/// `.comment` section, debug info or not.
pub fn add_ident(context: LLVMContextRef, module: LLVMModuleRef) {
    let producer = crate::COMPILER_STRING;
    unsafe {
        let mut text =
            llvm::LLVMMDStringInContext2(context, producer.as_ptr().cast(), producer.len());
        let node = llvm::LLVMMDNodeInContext2(context, &mut text, 1);
        let name = c"llvm.ident";
        llvm::LLVMAddNamedMetadataOperand(
            module,
            name.as_ptr(),
            llvm::LLVMMetadataAsValue(context, node),
        );
    }
}

/// A module's debug info, while it's being built.
pub struct DebugBuilder {
    builder: LLVMDIBuilderRef,
    context: LLVMContextRef,
    file: LLVMMetadataRef,
    optimized: bool,
    composites: debug::CompositeSizes,
    /// Each composite's node: a placeholder until all are built.
    composite_nodes: HashMap<String, LLVMMetadataRef>,
    expression: LLVMMetadataRef,
}

fn flag(value: bool) -> i32 {
    i32::from(value)
}

impl DebugBuilder {
    pub fn new(
        context: LLVMContextRef,
        llvm_module: LLVMModuleRef,
        module: &Module,
        optimized: bool,
    ) -> Self {
        let (file, directory) = debug::source_file(module);
        let producer = crate::COMPILER_STRING;
        unsafe {
            let int = |value: u64| {
                llvm::LLVMValueAsMetadata(llvm::LLVMConstInt(
                    llvm::LLVMInt32TypeInContext(context),
                    value,
                    0,
                ))
            };
            let key = "Dwarf Version";
            llvm::LLVMAddModuleFlag(
                llvm_module,
                LLVMModuleFlagBehavior::LLVMModuleFlagBehaviorWarning,
                key.as_ptr().cast(),
                key.len(),
                int(u64::from(debug::DWARF_VERSION)),
            );
            let key = "Debug Info Version";
            llvm::LLVMAddModuleFlag(
                llvm_module,
                LLVMModuleFlagBehavior::LLVMModuleFlagBehaviorWarning,
                key.as_ptr().cast(),
                key.len(),
                int(u64::from(di::LLVMDebugMetadataVersion())),
            );

            let builder = di::LLVMCreateDIBuilder(llvm_module);
            let file = di::LLVMDIBuilderCreateFile(
                builder,
                file.as_ptr().cast(),
                file.len(),
                directory.as_ptr().cast(),
                directory.len(),
            );
            di::LLVMDIBuilderCreateCompileUnit(
                builder,
                di::LLVMDWARFSourceLanguage::LLVMDWARFSourceLanguageC11,
                file,
                producer.as_ptr().cast(),
                producer.len(),
                flag(optimized),
                c"".as_ptr(),
                0,
                0,
                c"".as_ptr(),
                0,
                di::LLVMDWARFEmissionKind::LLVMDWARFEmissionKindFull,
                0,
                0,
                0,
                c"".as_ptr(),
                0,
                c"".as_ptr(),
                0,
            );
            let expression = di::LLVMDIBuilderCreateExpression(builder, std::ptr::null_mut(), 0);

            let mut debug = Self {
                builder,
                context,
                file,
                optimized,
                composites: debug::composite_sizes(module),
                composite_nodes: HashMap::new(),
                expression,
            };
            debug.define_composites(module);
            debug
        }
    }

    /// Builds every composite type. Each starts as a placeholder that the
    /// others can point at, replaced once it's built.
    fn define_composites(&mut self, module: &Module) {
        for composite in &module.debug_types {
            let tag = match composite.kind {
                DebugCompositeKind::Struct(_) => DW_TAG_STRUCTURE_TYPE,
                DebugCompositeKind::Union(_) => DW_TAG_UNION_TYPE,
                DebugCompositeKind::Enumeration { .. } => DW_TAG_ENUMERATION_TYPE,
            };
            let placeholder = unsafe {
                di::LLVMDIBuilderCreateReplaceableCompositeType(
                    self.builder,
                    tag,
                    composite.name.as_ptr().cast(),
                    composite.name.len(),
                    self.file,
                    self.file,
                    composite.line,
                    0,
                    composite.size * 8,
                    (composite.align * 8) as u32,
                    di::LLVMDIFlagFwdDecl,
                    composite.key.as_ptr().cast(),
                    composite.key.len(),
                )
            };
            self.composite_nodes
                .insert(composite.key.clone(), placeholder);
        }
        let built: Vec<_> = module
            .debug_types
            .iter()
            .map(|composite| (composite.key.clone(), self.composite(composite)))
            .collect();
        for (key, node) in built {
            let placeholder = self.composite_nodes[&key];
            unsafe { di::LLVMMetadataReplaceAllUsesWith(placeholder, node) };
            self.composite_nodes.insert(key, node);
        }
    }

    fn composite(&mut self, composite: &DebugComposite) -> LLVMMetadataRef {
        let scope = self.composite_nodes[composite.key.as_str()];
        let size = composite.size * 8;
        let align = (composite.align * 8) as u32;
        let name = &composite.name;
        let key = &composite.key;
        unsafe {
            match &composite.kind {
                DebugCompositeKind::Struct(members) | DebugCompositeKind::Union(members) => {
                    let mut elements: Vec<_> = members
                        .iter()
                        .map(|member| {
                            let ty = self.ty(&member.ty);
                            di::LLVMDIBuilderCreateMemberType(
                                self.builder,
                                scope,
                                member.name.as_ptr().cast(),
                                member.name.len(),
                                self.file,
                                composite.line,
                                member.size * 8,
                                (member.align * 8) as u32,
                                member.offset * 8,
                                0,
                                ty,
                            )
                        })
                        .collect();
                    // A C type like `FILE`, whose fields are private
                    let flags: LLVMDIFlags = if composite.size == 0 {
                        di::LLVMDIFlagFwdDecl
                    } else {
                        0
                    };
                    if matches!(composite.kind, DebugCompositeKind::Union(_)) {
                        di::LLVMDIBuilderCreateUnionType(
                            self.builder,
                            self.file,
                            name.as_ptr().cast(),
                            name.len(),
                            self.file,
                            composite.line,
                            size,
                            align,
                            flags,
                            elements.as_mut_ptr(),
                            elements.len() as u32,
                            0,
                            key.as_ptr().cast(),
                            key.len(),
                        )
                    } else {
                        di::LLVMDIBuilderCreateStructType(
                            self.builder,
                            self.file,
                            name.as_ptr().cast(),
                            name.len(),
                            self.file,
                            composite.line,
                            size,
                            align,
                            flags,
                            std::ptr::null_mut(),
                            elements.as_mut_ptr(),
                            elements.len() as u32,
                            0,
                            std::ptr::null_mut(),
                            key.as_ptr().cast(),
                            key.len(),
                        )
                    }
                }
                DebugCompositeKind::Enumeration { base, values } => {
                    let unsigned = matches!(
                        **base,
                        DebugType::Basic {
                            encoding: DebugEncoding::Unsigned | DebugEncoding::UnsignedChar,
                            ..
                        }
                    );
                    let mut elements: Vec<_> = values
                        .iter()
                        .map(|(name, value)| {
                            di::LLVMDIBuilderCreateEnumerator(
                                self.builder,
                                name.as_ptr().cast(),
                                name.len(),
                                *value as i64,
                                flag(unsigned),
                            )
                        })
                        .collect();
                    let base = self.ty(base);
                    di::LLVMDIBuilderCreateEnumerationType(
                        self.builder,
                        self.file,
                        name.as_ptr().cast(),
                        name.len(),
                        self.file,
                        composite.line,
                        size,
                        align,
                        elements.as_mut_ptr(),
                        elements.len() as u32,
                        base,
                    )
                }
            }
        }
    }

    fn ty(&mut self, ty: &DebugType) -> LLVMMetadataRef {
        unsafe {
            match ty {
                DebugType::Void => std::ptr::null_mut(),
                DebugType::Named(key) => self
                    .composite_nodes
                    .get(key)
                    .copied()
                    .unwrap_or(std::ptr::null_mut()),
                DebugType::Basic {
                    name,
                    bits,
                    encoding,
                } => {
                    let encoding = match encoding {
                        DebugEncoding::Signed => DW_ATE_SIGNED,
                        DebugEncoding::Unsigned => DW_ATE_UNSIGNED,
                        DebugEncoding::UnsignedChar => DW_ATE_UNSIGNED_CHAR,
                        DebugEncoding::Float => DW_ATE_FLOAT,
                        DebugEncoding::Boolean => DW_ATE_BOOLEAN,
                    };
                    di::LLVMDIBuilderCreateBasicType(
                        self.builder,
                        name.as_ptr().cast(),
                        name.len(),
                        *bits,
                        encoding,
                        0,
                    )
                }
                DebugType::Pointer(pointee) => {
                    let pointee = self.ty(pointee);
                    di::LLVMDIBuilderCreatePointerType(
                        self.builder,
                        pointee,
                        64,
                        0,
                        0,
                        c"".as_ptr(),
                        0,
                    )
                }
                DebugType::Array { element, count } => {
                    let (size, align) = debug::size_align(ty, &self.composites);
                    let element = self.ty(element);
                    let mut range = [di::LLVMDIBuilderGetOrCreateSubrange(
                        self.builder,
                        0,
                        *count as i64,
                    )];
                    di::LLVMDIBuilderCreateArrayType(
                        self.builder,
                        size,
                        align as u32,
                        element,
                        range.as_mut_ptr(),
                        1,
                    )
                }
            }
        }
    }

    /// Describes `function`, whose LLVM function is `value`, returning the
    /// scope of its locations.
    pub fn subprogram(
        &mut self,
        value: LLVMValueRef,
        function: &Function,
        debug: &FunctionDebug,
    ) -> LLVMMetadataRef {
        let mut flags = di::LLVMDIFlagPrototyped;
        if debug.artificial {
            flags |= di::LLVMDIFlagArtificial;
        }
        unsafe {
            let mut types: Vec<_> = debug.signature.iter().map(|ty| self.ty(ty)).collect();
            let subroutine = di::LLVMDIBuilderCreateSubroutineType(
                self.builder,
                self.file,
                types.as_mut_ptr(),
                types.len() as u32,
                0,
            );
            // No linkage name: for C, gdb finds functions by it rather than
            // their name, and wouldn't know `_P…` names
            let subprogram = di::LLVMDIBuilderCreateFunction(
                self.builder,
                self.file,
                debug.name.as_ptr().cast(),
                debug.name.len(),
                c"".as_ptr(),
                0,
                self.file,
                debug.line,
                subroutine,
                flag(function.linkage != Linkage::External),
                1,
                debug.line,
                flags,
                flag(self.optimized),
            );
            di::LLVMSetSubprogram(value, subprogram);
            subprogram
        }
    }

    pub fn location(&self, line: u32, column: u32, scope: LLVMMetadataRef) -> LLVMMetadataRef {
        unsafe {
            di::LLVMDIBuilderCreateDebugLocation(
                self.context,
                line,
                column,
                scope,
                std::ptr::null_mut(),
            )
        }
    }

    /// Declares that variable `name` is stored at `slot`, at the end of
    /// `block`.
    #[allow(clippy::too_many_arguments)]
    pub fn declare(
        &mut self,
        slot: LLVMValueRef,
        name: &str,
        ty: &DebugType,
        line: u32,
        argument: Option<u32>,
        scope: LLVMMetadataRef,
        location: LLVMMetadataRef,
        block: LLVMBasicBlockRef,
    ) {
        let ty = self.ty(ty);
        unsafe {
            let variable = match argument {
                Some(argument) => di::LLVMDIBuilderCreateParameterVariable(
                    self.builder,
                    scope,
                    name.as_ptr().cast(),
                    name.len(),
                    argument,
                    self.file,
                    line,
                    ty,
                    1,
                    0,
                ),
                None => di::LLVMDIBuilderCreateAutoVariable(
                    self.builder,
                    scope,
                    name.as_ptr().cast(),
                    name.len(),
                    self.file,
                    line,
                    ty,
                    1,
                    0,
                    0,
                ),
            };
            di::LLVMDIBuilderInsertDeclareRecordAtEnd(
                self.builder,
                slot,
                variable,
                self.expression,
                location,
                block,
            );
        }
    }

    /// Finishes the debug info; call before verifying the module.
    pub fn finish(self) {
        unsafe {
            di::LLVMDIBuilderFinalize(self.builder);
            di::LLVMDisposeDIBuilder(self.builder);
        }
    }
}

//! The inkwell backend: builds each module through LLVM's API, optimizes it
//! with LLVM's pass pipeline and writes an object file, without going
//! through `.ll` text or clang.
//!
//! The IR is already LLVM-shaped, so each item maps onto one inkwell call.
//! Values are kept as raw `LLVMValueRef`s and wrapped for inkwell where it
//! needs them typed: generators pass LLVM's `token` values between coroutine
//! intrinsics, and inkwell has no token type, so calls (the only place tokens
//! go) are built with `llvm-sys`, through the same builder.

use std::collections::HashMap;
use std::num::NonZeroU32;

use inkwell::attributes::{Attribute, AttributeLoc};
use inkwell::basic_block::BasicBlock;
use inkwell::builder::Builder;
use inkwell::context::Context;
use inkwell::llvm_sys::core as llvm;
use inkwell::llvm_sys::prelude::{LLVMBuilderRef, LLVMMetadataRef, LLVMTypeRef, LLVMValueRef};
use inkwell::module::{Linkage as LlvmLinkage, Module as LlvmModule};
use inkwell::passes::PassBuilderOptions;
use inkwell::targets::{
    CodeModel, FileType, InitializationConfig, RelocMode, Target, TargetMachine,
};
use inkwell::types::{AsTypeRef, BasicType, BasicTypeEnum, StructType};
use inkwell::values::UnnamedAddress;
use inkwell::values::{
    AggregateValueEnum, AsValueRef, BasicValue, BasicValueEnum, FunctionValue, IntValue, PhiValue,
};
use inkwell::{AddressSpace, FloatPredicate as LlvmFloat, IntPredicate as LlvmInt};
use inkwell::{OptimizationLevel, support::LLVMString};

use super::dwarf::{self, DebugBuilder};
use super::ir::{
    BinaryOp, Block, CastOp, FloatPredicate, Function, Instruction, IntPredicate, IrType, Linkage,
    Module, Terminator, Typed, Value,
};
use super::{Backend, CodegenError};

/// Compiles modules to object files at an optimization level.
pub struct InkwellBackend {
    /// 0 to 3, as `-O`.
    pub optimization: u8,
}

impl Backend for InkwellBackend {
    /// Object file bytes.
    type Output = Vec<u8>;

    fn emit(&self, module: &Module) -> Result<Vec<u8>, CodegenError> {
        self.write(module, FileType::Object)
    }
}

impl InkwellBackend {
    /// The assembly of the object file `emit` makes.
    pub fn assembly(&self, module: &Module) -> Result<String, CodegenError> {
        let text = self.write(module, FileType::Assembly)?;
        Ok(String::from_utf8_lossy(&text).into_owned())
    }

    /// The LLVM IR, as `.ll` text, after LLVM's passes at this level: what
    /// machine code is generated from.
    pub fn ir(&self, module: &Module) -> Result<String, CodegenError> {
        let context = Context::create();
        let (llvm_module, _) = self.optimized(&context, module)?;
        Ok(llvm_module.print_to_string().to_string())
    }

    fn write(&self, module: &Module, file_type: FileType) -> Result<Vec<u8>, CodegenError> {
        let context = Context::create();
        let (llvm_module, machine) = self.optimized(&context, module)?;
        machine
            .write_to_memory_buffer(&llvm_module, file_type)
            .map(|buffer| buffer.as_slice().to_vec())
            .map_err(|error| llvm_error("generating machine code", &error))
    }

    /// The module built for the host and run through LLVM's pass pipeline.
    fn optimized<'ctx>(
        &self,
        context: &'ctx Context,
        module: &Module,
    ) -> Result<(LlvmModule<'ctx>, TargetMachine), CodegenError> {
        let llvm_module = build(context, module, self.optimization)?;
        let machine = target_machine(self.optimization)?;
        llvm_module.set_triple(&machine.get_triple());
        llvm_module.set_data_layout(&machine.get_target_data().get_data_layout());
        llvm_module
            .run_passes(
                &format!("default<O{}>", self.optimization),
                &machine,
                PassBuilderOptions::create(),
            )
            .map_err(|error| llvm_error("optimizing", &error))?;
        separate_sections(&llvm_module);
        Ok((llvm_module, machine))
    }
}

/// Puts each function and global defined in `module` in a section of its
/// own, as clang's `-ffunction-sections -fdata-sections` do, so the linker's
/// `--gc-sections` can drop the ones nothing reaches from `main`: unused
/// public functions of imported modules and the standard library, which
/// LLVM must keep since another module might call them.
///
/// It runs after LLVM's passes, so it also covers what they add, like
/// coroutines' resume and destroy functions. ELF only: Mach-O's linker
/// strips each symbol on its own already.
fn separate_sections(module: &LlvmModule) {
    if !cfg!(target_os = "linux") {
        return;
    }
    let unsectioned = |value: LLVMValueRef| unsafe {
        llvm::LLVMIsDeclaration(value) == 0 && llvm::LLVMGetSection(value).is_null()
    };
    for function in module.get_functions() {
        if unsectioned(function.as_value_ref()) {
            let name = function.get_name().to_string_lossy();
            function.set_section(Some(&format!(".text.{name}")));
        }
    }
    for global in module.get_globals() {
        let value = global.as_value_ref();
        let name = global.get_name().to_string_lossy();
        // `llvm.global_ctors` and the like are LLVM's own. Unnamed constants,
        // like string literals, stay in mergeable sections, so equal ones
        // are stored once.
        let literal = global.is_constant() && global.get_unnamed_address() != UnnamedAddress::None;
        if name.starts_with("llvm.") || literal || !unsectioned(value) {
            continue;
        }
        let zeroed = unsafe { llvm::LLVMIsNull(llvm::LLVMGetInitializer(value)) != 0 };
        let kind = if global.is_thread_local() {
            if zeroed { ".tbss" } else { ".tdata" }
        } else if global.is_constant() {
            ".rodata"
        } else if zeroed {
            ".bss"
        } else {
            ".data"
        };
        global.set_section(Some(&format!("{kind}.{name}")));
    }
}

fn llvm_error(what: &str, error: &LLVMString) -> CodegenError {
    CodegenError::Tool {
        tool: "LLVM".to_owned(),
        message: format!("{what}: {}", error.to_string_lossy()),
    }
}

/// A machine for the host, as clang would pick without flags.
fn target_machine(optimization: u8) -> Result<TargetMachine, CodegenError> {
    Target::initialize_native(&InitializationConfig::default()).map_err(|message| {
        CodegenError::Tool {
            tool: "LLVM".to_owned(),
            message,
        }
    })?;
    let triple = TargetMachine::get_default_triple();
    let target =
        Target::from_triple(&triple).map_err(|error| llvm_error("finding the target", &error))?;
    let level = match optimization {
        0 => OptimizationLevel::None,
        1 => OptimizationLevel::Less,
        2 => OptimizationLevel::Default,
        _ => OptimizationLevel::Aggressive,
    };
    target
        .create_target_machine(
            &triple,
            "generic",
            "",
            level,
            // Executables are position independent, as clang builds them
            RelocMode::PIC,
            CodeModel::Default,
        )
        .ok_or_else(|| CodegenError::Tool {
            tool: "LLVM".to_owned(),
            message: format!(
                "can't generate code for {}",
                triple.as_str().to_string_lossy()
            ),
        })
}

/// Builds `module` in `context`, and checks it with LLVM's verifier.
fn build<'ctx>(
    context: &'ctx Context,
    module: &Module,
    optimization: u8,
) -> Result<LlvmModule<'ctx>, CodegenError> {
    let llvm_module = context.create_module(&module.name);
    dwarf::add_ident(context.raw(), llvm_module.as_mut_ptr());
    let debug = module.debug.then(|| {
        DebugBuilder::new(
            context.raw(),
            llvm_module.as_mut_ptr(),
            module,
            optimization > 0,
        )
    });
    // One builder, used through inkwell and, for calls, through llvm-sys
    let raw_builder = unsafe { llvm::LLVMCreateBuilderInContext(context.raw()) };
    let builder = unsafe { Builder::new(raw_builder) };
    let mut translator = Translator {
        context,
        module: llvm_module,
        builder,
        raw_builder,
        named: HashMap::new(),
        locals: HashMap::new(),
        blocks: HashMap::new(),
        debug,
        scope: None,
    };
    translator.module_items(module)?;
    if let Some(debug) = translator.debug.take() {
        debug.finish();
    }
    translator
        .module
        .verify()
        .map_err(|error| llvm_error(&format!("checking module `{}`", module.name), &error))?;
    Ok(translator.module)
}

struct Translator<'ctx> {
    context: &'ctx Context,
    module: LlvmModule<'ctx>,
    builder: Builder<'ctx>,
    raw_builder: LLVMBuilderRef,
    named: HashMap<String, StructType<'ctx>>,
    /// The function being built's parameters and instruction results.
    locals: HashMap<String, LLVMValueRef>,
    blocks: HashMap<String, BasicBlock<'ctx>>,
    debug: Option<DebugBuilder>,
    /// The function being built's `DISubprogram`, with debug info.
    /// and its own location.
    scope: Option<(LLVMMetadataRef, LLVMMetadataRef)>,
}

fn unsupported(what: impl Into<String>) -> CodegenError {
    CodegenError::Unsupported(what.into())
}

fn builder_error(error: inkwell::builder::BuilderError) -> CodegenError {
    unsupported(format!("LLVM builder: {error}"))
}

impl<'ctx> Translator<'ctx> {
    fn module_items(&mut self, module: &Module) -> Result<(), CodegenError> {
        // Named types first, empty, since their fields may name each other
        for definition in &module.types {
            let ty = self.context.opaque_struct_type(&definition.name);
            self.named.insert(definition.name.clone(), ty);
        }
        for definition in &module.types {
            let fields = definition
                .fields
                .iter()
                .map(|field| self.basic(field))
                .collect::<Result<Vec<_>, _>>()?;
            self.named[&definition.name].set_body(&fields, false);
        }

        // Every global and function exists before any value refers to one
        for global in &module.globals {
            let ty = self.basic(&global.init.ty)?;
            let value = self.module.add_global(ty, None, &global.name);
            value.set_linkage(linkage(global.linkage));
            value.set_constant(global.constant);
            value.set_unnamed_addr(global.unnamed_addr);
        }
        for global in &module.external_globals {
            let ty = self.basic(&global.ty)?;
            let value = self.module.add_global(ty, None, &global.name);
            value.set_linkage(LlvmLinkage::External);
        }
        for declaration in &module.declarations {
            let params = declaration
                .params
                .iter()
                .map(|param| self.raw_type(param))
                .collect::<Vec<_>>();
            let return_type = self.raw_type(&declaration.return_type);
            self.add_function(&declaration.name, return_type, params, declaration.variadic);
        }
        for function in &module.functions {
            let params = function
                .params
                .iter()
                .map(|(ty, _)| self.raw_type(ty))
                .collect::<Vec<_>>();
            let return_type = self.raw_type(&function.return_type);
            let value = self.add_function(&function.name, return_type, params, false);
            value.set_linkage(linkage(function.linkage));
            for attribute in &function.attributes {
                let kind = Attribute::get_named_enum_kind_id(attribute);
                if kind == 0 {
                    return Err(unsupported(format!("unknown attribute `{attribute}`")));
                }
                let attribute = self.context.create_enum_attribute(kind, 0);
                value.add_attribute(AttributeLoc::Function, attribute);
            }
        }

        for global in &module.globals {
            let init = self.constant(&global.init)?;
            let value = self
                .module
                .get_global(&global.name)
                .ok_or_else(|| unsupported(format!("global `{}`", global.name)))?;
            unsafe { llvm::LLVMSetInitializer(value.as_value_ref(), init) };
        }
        for function in &module.functions {
            self.function(function)?;
        }
        Ok(())
    }

    /// Declares a function by its raw types, which may include `token`.
    fn add_function(
        &self,
        name: &str,
        return_type: LLVMTypeRef,
        mut params: Vec<LLVMTypeRef>,
        variadic: bool,
    ) -> FunctionValue<'ctx> {
        if let Some(existing) = self.module.get_function(name) {
            return existing;
        }
        let function_type = unsafe {
            llvm::LLVMFunctionType(
                return_type,
                params.as_mut_ptr(),
                params.len() as u32,
                i32::from(variadic),
            )
        };
        let name = std::ffi::CString::new(name).unwrap_or_default();
        unsafe {
            let function =
                llvm::LLVMAddFunction(self.module.as_mut_ptr(), name.as_ptr(), function_type);
            FunctionValue::new(function).expect("LLVMAddFunction returns a function")
        }
    }

    // -------------------------------------------------------------------------
    // Types
    // -------------------------------------------------------------------------

    fn basic(&self, ty: &IrType) -> Result<BasicTypeEnum<'ctx>, CodegenError> {
        Ok(match ty {
            IrType::Int(bits) => {
                let bits = NonZeroU32::new(*bits).ok_or_else(|| unsupported("i0"))?;
                self.context
                    .custom_width_int_type(bits)
                    .map_err(unsupported)?
                    .into()
            }
            IrType::Float => self.context.f32_type().into(),
            IrType::Double => self.context.f64_type().into(),
            IrType::Ptr => self.context.ptr_type(AddressSpace::default()).into(),
            IrType::Array(size, element) => {
                let size = u32::try_from(*size).map_err(|_| unsupported("an array this big"))?;
                self.basic(element)?.array_type(size).into()
            }
            IrType::Struct(fields) => {
                let fields = fields
                    .iter()
                    .map(|field| self.basic(field))
                    .collect::<Result<Vec<_>, _>>()?;
                self.context.struct_type(&fields, false).into()
            }
            IrType::Named(name) => (*self
                .named
                .get(name)
                .ok_or_else(|| unsupported(format!("type `{name}`")))?)
            .into(),
            IrType::Void | IrType::Token => {
                return Err(unsupported(format!("{ty:?} as a value's type")));
            }
        })
    }

    /// Any type, including `void` and `token`, as llvm-sys sees it.
    fn raw_type(&self, ty: &IrType) -> LLVMTypeRef {
        match ty {
            IrType::Void => unsafe { llvm::LLVMVoidTypeInContext(self.context.raw()) },
            IrType::Token => unsafe { llvm::LLVMTokenTypeInContext(self.context.raw()) },
            other => self
                .basic(other)
                .map(|ty| ty.as_type_ref())
                .unwrap_or_else(|_| unsafe { llvm::LLVMVoidTypeInContext(self.context.raw()) }),
        }
    }

    // -------------------------------------------------------------------------
    // Values
    // -------------------------------------------------------------------------

    /// A constant, as global initializers and instruction operands use them.
    fn constant(&self, typed: &Typed) -> Result<LLVMValueRef, CodegenError> {
        self.value(&typed.value, &typed.ty)
    }

    fn value(&self, value: &Value, ty: &IrType) -> Result<LLVMValueRef, CodegenError> {
        let raw = self.raw_type(ty);
        Ok(match value {
            Value::Local(name) => *self
                .locals
                .get(name)
                .ok_or_else(|| unsupported(format!("%{name} used before it's defined")))?,
            Value::Global(name) => {
                if let Some(global) = self.module.get_global(name) {
                    global.as_pointer_value().as_value_ref()
                } else if let Some(function) = self.module.get_function(name) {
                    function.as_global_value().as_pointer_value().as_value_ref()
                } else {
                    return Err(unsupported(format!("@{name} isn't declared")));
                }
            }
            Value::Int(int) => match self.basic(ty)? {
                // Wrapped to the type's width already, so the low bits are it
                BasicTypeEnum::IntType(int_type) => {
                    int_type.const_int(*int as u64, false).as_value_ref()
                }
                _ => return Err(unsupported(format!("integer constant of {ty:?}"))),
            },
            Value::Float(float) => match self.basic(ty)? {
                BasicTypeEnum::FloatType(float_type) => {
                    float_type.const_float(*float).as_value_ref()
                }
                _ => return Err(unsupported(format!("float constant of {ty:?}"))),
            },
            // `none` is the token type's null value
            Value::Null | Value::ZeroInitializer | Value::NoneToken => unsafe {
                llvm::LLVMConstNull(raw)
            },
            Value::Poison => unsafe { llvm::LLVMGetPoison(raw) },
            Value::Bytes(bytes) => self.context.const_string(bytes, false).as_value_ref(),
            Value::Aggregate(elements) => {
                let mut values = elements
                    .iter()
                    .map(|element| self.constant(element))
                    .collect::<Result<Vec<_>, _>>()?;
                let count = values.len() as u32;
                unsafe {
                    match ty {
                        IrType::Array(_, element) => llvm::LLVMConstArray2(
                            self.raw_type(element),
                            values.as_mut_ptr(),
                            u64::from(count),
                        ),
                        IrType::Named(_) => {
                            llvm::LLVMConstNamedStruct(raw, values.as_mut_ptr(), count)
                        }
                        _ => llvm::LLVMConstStructInContext(
                            self.context.raw(),
                            values.as_mut_ptr(),
                            count,
                            0,
                        ),
                    }
                }
            }
        })
    }

    /// An operand, typed for inkwell.
    fn operand(&self, value: &Value, ty: &IrType) -> Result<BasicValueEnum<'ctx>, CodegenError> {
        let raw = self.value(value, ty)?;
        Ok(unsafe { BasicValueEnum::new(raw) })
    }

    fn int(&self, value: &Value, ty: &IrType) -> Result<IntValue<'ctx>, CodegenError> {
        match self.operand(value, ty)? {
            BasicValueEnum::IntValue(int) => Ok(int),
            other => Err(unsupported(format!("{other:?} where an integer is wanted"))),
        }
    }

    // -------------------------------------------------------------------------
    // Functions
    // -------------------------------------------------------------------------

    fn function(&mut self, function: &Function) -> Result<(), CodegenError> {
        let value = self
            .module
            .get_function(&function.name)
            .ok_or_else(|| unsupported(format!("function `{}`", function.name)))?;
        self.locals.clear();
        self.blocks.clear();
        self.scope = None;
        if let (Some(debug), Some(info)) = (self.debug.as_mut(), &function.debug) {
            let scope = debug.subprogram(value.as_value_ref(), function, info);
            self.scope = Some((scope, debug.location(info.line, 0, scope)));
        }
        // No location until the body starts, as with clang, so debuggers
        // see the prologue as ending after the parameters are stored
        unsafe { llvm::LLVMSetCurrentDebugLocation2(self.raw_builder, std::ptr::null_mut()) };
        for (index, (_, name)) in function.params.iter().enumerate() {
            let param = value
                .get_nth_param(index as u32)
                .ok_or_else(|| unsupported("a missing parameter"))?;
            param.set_name(name);
            self.locals.insert(name.clone(), param.as_value_ref());
        }
        for block in &function.blocks {
            let llvm_block = self.context.append_basic_block(value, &block.label);
            self.blocks.insert(block.label.clone(), llvm_block);
        }

        // Phis may name values from blocks later in the list, so their
        // incoming values are added once every block is built
        let mut phis = Vec::new();
        for block in &function.blocks {
            self.block(block, &mut phis)?;
        }
        for (phi, ty, incoming) in phis {
            let incoming = incoming
                .iter()
                .map(|(value, label)| Ok((self.operand(value, &ty)?, self.block_named(label)?)))
                .collect::<Result<Vec<_>, CodegenError>>()?;
            let refs: Vec<(&dyn BasicValue<'ctx>, BasicBlock<'ctx>)> = incoming
                .iter()
                .map(|(value, block)| (value as &dyn BasicValue<'ctx>, *block))
                .collect();
            phi.add_incoming(&refs);
        }
        Ok(())
    }

    fn block_named(&self, label: &str) -> Result<BasicBlock<'ctx>, CodegenError> {
        self.blocks
            .get(label)
            .copied()
            .ok_or_else(|| unsupported(format!("block `{label}`")))
    }

    #[allow(clippy::type_complexity)]
    fn block(
        &mut self,
        block: &Block,
        phis: &mut Vec<(PhiValue<'ctx>, IrType, Vec<(Value, String)>)>,
    ) -> Result<(), CodegenError> {
        let llvm_block = self.block_named(&block.label)?;
        self.builder.position_at_end(llvm_block);
        for instruction in &block.instructions {
            if let Instruction::Phi {
                result,
                ty,
                incoming,
            } = instruction
            {
                let phi = self
                    .builder
                    .build_phi(self.basic(ty)?, result)
                    .map_err(builder_error)?;
                self.locals
                    .insert(result.clone(), phi.as_basic_value().as_value_ref());
                phis.push((phi, ty.clone(), incoming.clone()));
                continue;
            }
            self.instruction(instruction)?;
        }
        self.terminator(
            block
                .terminator
                .as_ref()
                .unwrap_or(&Terminator::Unreachable),
        )
    }

    fn define(&mut self, result: &str, value: impl AsValueRef) {
        self.locals.insert(result.to_owned(), value.as_value_ref());
    }

    fn instruction(&mut self, instruction: &Instruction) -> Result<(), CodegenError> {
        let b = &self.builder;
        match instruction {
            Instruction::Location { line, column } => {
                if let (Some(debug), Some((scope, _))) = (&self.debug, self.scope) {
                    let location = debug.location(*line, *column, scope);
                    unsafe { llvm::LLVMSetCurrentDebugLocation2(self.raw_builder, location) };
                }
            }
            Instruction::DeclareVariable {
                slot,
                name,
                ty,
                line,
                argument,
            } => {
                let slot = self.value(slot, &IrType::Ptr)?;
                let block = b
                    .get_insert_block()
                    .ok_or_else(|| unsupported("a declaration outside a block"))?
                    .as_mut_ptr();
                if let (Some(debug), Some((scope, start))) = (self.debug.as_mut(), self.scope) {
                    let mut location =
                        unsafe { llvm::LLVMGetCurrentDebugLocation2(self.raw_builder) };
                    if location.is_null() {
                        location = start;
                    }
                    debug.declare(slot, name, ty, *line, *argument, scope, location, block);
                }
            }
            Instruction::Alloca { result, ty } => {
                let value = b
                    .build_alloca(self.basic(ty)?, result)
                    .map_err(builder_error)?;
                self.define(result, value);
            }
            Instruction::Load { result, ty, ptr } => {
                let ptr = self.operand(ptr, &IrType::Ptr)?.into_pointer_value();
                let value = b
                    .build_load(self.basic(ty)?, ptr, result)
                    .map_err(builder_error)?;
                self.define(result, value);
            }
            Instruction::Store { value, ptr } => {
                let ptr = self.operand(ptr, &IrType::Ptr)?.into_pointer_value();
                let value = self.operand(&value.value, &value.ty)?;
                b.build_store(ptr, value).map_err(builder_error)?;
            }
            Instruction::Binary {
                result,
                op,
                ty,
                lhs,
                rhs,
            } => {
                let value = self.binary(*op, ty, lhs, rhs, result)?;
                self.define(result, value);
            }
            Instruction::ICmp {
                result,
                predicate,
                ty,
                lhs,
                rhs,
            } => {
                let predicate = int_predicate(*predicate);
                let value = match (self.operand(lhs, ty)?, self.operand(rhs, ty)?) {
                    (BasicValueEnum::PointerValue(lhs), BasicValueEnum::PointerValue(rhs)) => {
                        b.build_int_compare(predicate, lhs, rhs, result)
                    }
                    (lhs, rhs) => b.build_int_compare(
                        predicate,
                        lhs.into_int_value(),
                        rhs.into_int_value(),
                        result,
                    ),
                }
                .map_err(builder_error)?;
                self.define(result, value);
            }
            Instruction::FCmp {
                result,
                predicate,
                ty,
                lhs,
                rhs,
            } => {
                let lhs = self.operand(lhs, ty)?.into_float_value();
                let rhs = self.operand(rhs, ty)?.into_float_value();
                let value = b
                    .build_float_compare(float_predicate(*predicate), lhs, rhs, result)
                    .map_err(builder_error)?;
                self.define(result, value);
            }
            Instruction::Cast {
                result,
                op,
                value,
                to,
            } => {
                let value = self.cast(*op, value, to, result)?;
                self.define(result, value);
            }
            Instruction::GetElementPtr {
                result,
                base,
                ptr,
                indices,
            } => {
                let ptr = self.operand(ptr, &IrType::Ptr)?.into_pointer_value();
                let indices = indices
                    .iter()
                    .map(|index| self.int(&index.value, &index.ty))
                    .collect::<Result<Vec<_>, _>>()?;
                let value =
                    unsafe { b.build_in_bounds_gep(self.basic(base)?, ptr, &indices, result) }
                        .map_err(builder_error)?;
                self.define(result, value);
            }
            Instruction::InsertValue {
                result,
                aggregate,
                value,
                index,
            } => {
                let target = self.aggregate(aggregate)?;
                let value = self.operand(&value.value, &value.ty)?;
                let inserted = b
                    .build_insert_value(target, value, *index, result)
                    .map_err(builder_error)?;
                self.define(result, inserted);
            }
            Instruction::ExtractValue {
                result,
                aggregate,
                index,
            } => {
                let target = self.aggregate(aggregate)?;
                let value = b
                    .build_extract_value(target, *index, result)
                    .map_err(builder_error)?;
                self.define(result, value);
            }
            Instruction::Call {
                result,
                return_type,
                variadic_params,
                callee,
                args,
            } => {
                let value = self.call(
                    result.as_deref(),
                    return_type,
                    variadic_params,
                    callee,
                    args,
                )?;
                if let Some(result) = result {
                    self.locals.insert(result.clone(), value);
                }
            }
            Instruction::Phi { .. } => unreachable!("phis are built by `block`"),
        }
        Ok(())
    }

    fn aggregate(&self, typed: &Typed) -> Result<AggregateValueEnum<'ctx>, CodegenError> {
        Ok(match self.operand(&typed.value, &typed.ty)? {
            BasicValueEnum::StructValue(value) => value.into(),
            BasicValueEnum::ArrayValue(value) => value.into(),
            other => return Err(unsupported(format!("{other:?} isn't an aggregate"))),
        })
    }

    fn binary(
        &self,
        op: BinaryOp,
        ty: &IrType,
        lhs: &Value,
        rhs: &Value,
        name: &str,
    ) -> Result<BasicValueEnum<'ctx>, CodegenError> {
        let b = &self.builder;
        let float = matches!(
            op,
            BinaryOp::FAdd | BinaryOp::FSub | BinaryOp::FMul | BinaryOp::FDiv | BinaryOp::FRem
        );
        if float {
            let lhs = self.operand(lhs, ty)?.into_float_value();
            let rhs = self.operand(rhs, ty)?.into_float_value();
            let value = match op {
                BinaryOp::FAdd => b.build_float_add(lhs, rhs, name),
                BinaryOp::FSub => b.build_float_sub(lhs, rhs, name),
                BinaryOp::FMul => b.build_float_mul(lhs, rhs, name),
                BinaryOp::FDiv => b.build_float_div(lhs, rhs, name),
                _ => b.build_float_rem(lhs, rhs, name),
            };
            return value.map(Into::into).map_err(builder_error);
        }
        let lhs = self.int(lhs, ty)?;
        let rhs = self.int(rhs, ty)?;
        let value = match op {
            BinaryOp::Add => b.build_int_add(lhs, rhs, name),
            BinaryOp::Sub => b.build_int_sub(lhs, rhs, name),
            BinaryOp::Mul => b.build_int_mul(lhs, rhs, name),
            BinaryOp::SDiv => b.build_int_signed_div(lhs, rhs, name),
            BinaryOp::UDiv => b.build_int_unsigned_div(lhs, rhs, name),
            BinaryOp::SRem => b.build_int_signed_rem(lhs, rhs, name),
            BinaryOp::URem => b.build_int_unsigned_rem(lhs, rhs, name),
            BinaryOp::Shl => b.build_left_shift(lhs, rhs, name),
            BinaryOp::LShr => b.build_right_shift(lhs, rhs, false, name),
            BinaryOp::AShr => b.build_right_shift(lhs, rhs, true, name),
            BinaryOp::And => b.build_and(lhs, rhs, name),
            BinaryOp::Or => b.build_or(lhs, rhs, name),
            _ => b.build_xor(lhs, rhs, name),
        };
        value.map(Into::into).map_err(builder_error)
    }

    fn cast(
        &self,
        op: CastOp,
        value: &Typed,
        to: &IrType,
        name: &str,
    ) -> Result<BasicValueEnum<'ctx>, CodegenError> {
        let b = &self.builder;
        let from = self.operand(&value.value, &value.ty)?;
        let to = self.basic(to)?;
        let value: BasicValueEnum = match op {
            CastOp::Trunc => b
                .build_int_truncate(from.into_int_value(), to.into_int_type(), name)
                .map(Into::into),
            CastOp::ZExt => b
                .build_int_z_extend(from.into_int_value(), to.into_int_type(), name)
                .map(Into::into),
            CastOp::SExt => b
                .build_int_s_extend(from.into_int_value(), to.into_int_type(), name)
                .map(Into::into),
            CastOp::FPTrunc => b
                .build_float_trunc(from.into_float_value(), to.into_float_type(), name)
                .map(Into::into),
            CastOp::FPExt => b
                .build_float_ext(from.into_float_value(), to.into_float_type(), name)
                .map(Into::into),
            CastOp::UIToFP => b
                .build_unsigned_int_to_float(from.into_int_value(), to.into_float_type(), name)
                .map(Into::into),
            CastOp::SIToFP => b
                .build_signed_int_to_float(from.into_int_value(), to.into_float_type(), name)
                .map(Into::into),
            CastOp::PtrToInt => b
                .build_ptr_to_int(from.into_pointer_value(), to.into_int_type(), name)
                .map(Into::into),
            CastOp::IntToPtr => b
                .build_int_to_ptr(from.into_int_value(), to.into_pointer_type(), name)
                .map(Into::into),
        }
        .map_err(builder_error)?;
        Ok(value)
    }

    /// A call, built with llvm-sys since its arguments or result may be
    /// tokens.
    fn call(
        &self,
        result: Option<&str>,
        return_type: &IrType,
        variadic_params: &Option<Vec<IrType>>,
        callee: &Value,
        args: &[Typed],
    ) -> Result<LLVMValueRef, CodegenError> {
        let (mut params, variadic) = match variadic_params {
            Some(params) => (params.iter().map(|ty| self.raw_type(ty)).collect(), true),
            None => (
                args.iter()
                    .map(|arg| self.raw_type(&arg.ty))
                    .collect::<Vec<_>>(),
                false,
            ),
        };
        let function_type = unsafe {
            llvm::LLVMFunctionType(
                self.raw_type(return_type),
                params.as_mut_ptr(),
                params.len() as u32,
                i32::from(variadic),
            )
        };
        let callee = self.value(callee, &IrType::Ptr)?;
        let mut args = args
            .iter()
            .map(|arg| self.constant(arg))
            .collect::<Result<Vec<_>, _>>()?;
        // A call producing nothing can't be named
        let name = match (result, return_type) {
            (Some(result), ty) if *ty != IrType::Void => result,
            _ => "",
        };
        let name = std::ffi::CString::new(name).unwrap_or_default();
        Ok(unsafe {
            llvm::LLVMBuildCall2(
                self.raw_builder,
                function_type,
                callee,
                args.as_mut_ptr(),
                args.len() as u32,
                name.as_ptr(),
            )
        })
    }

    fn terminator(&self, terminator: &Terminator) -> Result<(), CodegenError> {
        let b = &self.builder;
        match terminator {
            Terminator::Ret(None) => b.build_return(None),
            Terminator::Ret(Some(value)) => {
                let value = self.operand(&value.value, &value.ty)?;
                b.build_return(Some(&value))
            }
            Terminator::Br(label) => b.build_unconditional_branch(self.block_named(label)?),
            Terminator::CondBr {
                condition,
                then,
                otherwise,
            } => b.build_conditional_branch(
                self.int(condition, &IrType::BOOL)?,
                self.block_named(then)?,
                self.block_named(otherwise)?,
            ),
            Terminator::Switch {
                value,
                default,
                cases,
            } => {
                let cases = cases
                    .iter()
                    .map(|(case, label)| {
                        Ok((self.int(&case.value, &case.ty)?, self.block_named(label)?))
                    })
                    .collect::<Result<Vec<_>, CodegenError>>()?;
                b.build_switch(
                    self.int(&value.value, &value.ty)?,
                    self.block_named(default)?,
                    &cases,
                )
            }
            Terminator::Unreachable => b.build_unreachable(),
        }
        .map_err(builder_error)?;
        Ok(())
    }
}

fn linkage(linkage: Linkage) -> LlvmLinkage {
    match linkage {
        Linkage::External => LlvmLinkage::External,
        Linkage::Internal => LlvmLinkage::Internal,
        Linkage::Private => LlvmLinkage::Private,
        Linkage::Appending => LlvmLinkage::Appending,
        Linkage::LinkOnceOdr => LlvmLinkage::LinkOnceODR,
    }
}

fn int_predicate(predicate: IntPredicate) -> LlvmInt {
    match predicate {
        IntPredicate::Eq => LlvmInt::EQ,
        IntPredicate::Ne => LlvmInt::NE,
        IntPredicate::Slt => LlvmInt::SLT,
        IntPredicate::Sgt => LlvmInt::SGT,
        IntPredicate::Sle => LlvmInt::SLE,
        IntPredicate::Sge => LlvmInt::SGE,
        IntPredicate::Ult => LlvmInt::ULT,
        IntPredicate::Ugt => LlvmInt::UGT,
        IntPredicate::Ule => LlvmInt::ULE,
        IntPredicate::Uge => LlvmInt::UGE,
    }
}

fn float_predicate(predicate: FloatPredicate) -> LlvmFloat {
    match predicate {
        FloatPredicate::Oeq => LlvmFloat::OEQ,
        FloatPredicate::Une => LlvmFloat::UNE,
        FloatPredicate::Olt => LlvmFloat::OLT,
        FloatPredicate::Ogt => LlvmFloat::OGT,
        FloatPredicate::Ole => LlvmFloat::OLE,
        FloatPredicate::Oge => LlvmFloat::OGE,
    }
}

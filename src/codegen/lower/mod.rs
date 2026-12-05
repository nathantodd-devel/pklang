//! Lowering from the checked AST to the backend-neutral IR.

mod control;
mod debug;
mod expr;
mod generator;
mod pattern;
mod reflect;

use std::collections::{HashMap, HashSet};

use num_bigint::BigInt;

use super::CodegenError;
use super::ir::{
    Block, DebugType, Declaration, ExternalGlobal, Function, FunctionDebug, Global, Instruction,
    IrType, Linkage, Module, Terminator, TypeDefinition, Typed, Value,
};
use super::layout::{self, NamedTypes};
use super::mangle;
use crate::checker::{CheckedProgram, IntType, Type, VariantShape};
use crate::parser::{Ast, Expression, ExpressionKind, TypeInfo};

/// How an enum is represented.
#[derive(Debug, Clone)]
enum EnumLayout {
    /// No variant carries data, so the enum is just its tag.
    Plain(IrType),
    /// `{ tag, payload }`, with each variant's fields stored in the payload as
    /// a struct of their types (`None` for variants without fields). A
    /// `reflect` enum is always one of these, starting with `_typeinfo`:
    /// `{ ptr, tag }`, or `{ ptr, tag, payload }` if variants carry data.
    Tagged {
        name: String,
        tag: IrType,
        payloads: Vec<Option<IrType>>,
        /// Whether it starts with `_typeinfo`.
        header: bool,
    },
}

impl EnumLayout {
    /// The index of the tag in a `Tagged` enum's struct.
    fn tag_index(&self) -> u32 {
        match self {
            Self::Tagged { header: true, .. } => 1,
            _ => 0,
        }
    }

    /// The index of the payload in a `Tagged` enum's struct.
    fn payload_index(&self) -> u32 {
        self.tag_index() + 1
    }
}

/// Where `break` and `continue` go inside a loop, `do` or `switch`.
struct LoopTarget {
    break_label: String,
    /// `None` for constructs `continue` can't target.
    continue_label: Option<String>,
}

/// The coroutine state of the generator being lowered.
struct GeneratorState {
    /// Where yielded values are stored for the consumer.
    promise: Value,
    item: Type,
    /// The `coro.id` token.
    id: Value,
    /// The coroutine handle, which is the `iter T` value.
    handle: Value,
    /// The block that runs the final suspend.
    finish_label: String,
    cleanup_label: String,
    suspend_label: String,
}

/// The function being built.
struct FunctionState {
    blocks: Vec<Block>,
    current: usize,
    allocas: Vec<Instruction>,
    next_temp: usize,
    next_label: usize,
    /// The allocas of local variables.
    variables: HashMap<usize, Value>,
    loops: Vec<LoopTarget>,
    return_type: Option<Type>,
    is_main: bool,
    generator: Option<GeneratorState>,
    /// The source line and column of the instructions being added.
    location: Option<(u32, u32)>,
}

impl FunctionState {
    fn new(return_type: Option<Type>, is_main: bool) -> Self {
        Self {
            blocks: vec![Block {
                label: "entry".to_owned(),
                instructions: Vec::new(),
                terminator: None,
            }],
            current: 0,
            allocas: Vec::new(),
            next_temp: 0,
            next_label: 0,
            variables: HashMap::new(),
            loops: Vec::new(),
            return_type,
            is_main,
            generator: None,
            location: None,
        }
    }
}

pub(super) struct Lowerer<'a> {
    program: &'a CheckedProgram,
    module_name: String,
    module: Module,
    named: NamedTypes,
    struct_types: Vec<String>,
    enum_layouts: Vec<EnumLayout>,
    /// Discriminant of each variant of each enum.
    discriminants: Vec<Vec<i128>>,
    function_names: Vec<String>,
    /// Function ids by the id of their declaring expression.
    function_ids: HashMap<usize, usize>,
    /// Functions found while lowering, still to be lowered.
    pending: Vec<&'a Expression>,
    strings: HashMap<Vec<u8>, String>,
    declared: HashSet<String>,
    /// Globals whose values are set at startup: (variable, value, type).
    deferred_globals: Vec<(usize, Option<&'a Expression>, Option<&'a TypeInfo>)>,
    /// The `std::reflection::TypeInfo` globals defined so far.
    type_infos: HashSet<String>,
    /// The keys of `module.debug_types` described so far.
    debug_keys: HashSet<String>,
    function: FunctionState,
}

/// Lowers a checked program to an IR module. `file` names the module.
pub fn lower(
    ast: &Ast,
    program: &CheckedProgram,
    file: Option<&str>,
) -> Result<Module, CodegenError> {
    let mut module = lower_module(ast, program, mangle::module_name(file))?;
    module.source = file.map(str::to_owned);
    Ok(module)
}

/// Lowers a checked program to an IR module named `module`, the first
/// segment of its symbols. A file's module name isn't always its file name:
/// the standard library's are `std_` and theirs, like `std_io`.
pub fn lower_module(
    ast: &Ast,
    program: &CheckedProgram,
    module_name: String,
) -> Result<Module, CodegenError> {
    let mut lowerer = Lowerer::new(program, module_name, ast);
    lowerer.lower_module(ast);
    Ok(lowerer.module)
}

impl<'a> Lowerer<'a> {
    fn new(program: &'a CheckedProgram, module_name: String, ast: &Ast) -> Self {
        let mut lowerer = Self {
            program,
            module: Module {
                name: module_name.clone(),
                ..Module::default()
            },
            module_name,
            named: NamedTypes::new(),
            struct_types: Vec::new(),
            enum_layouts: Vec::new(),
            discriminants: Vec::new(),
            function_names: Vec::new(),
            function_ids: HashMap::new(),
            pending: Vec::new(),
            strings: HashMap::new(),
            declared: HashSet::new(),
            deferred_globals: Vec::new(),
            type_infos: HashSet::new(),
            debug_keys: HashSet::new(),
            function: FunctionState::new(None, false),
        };
        lowerer.define_types();
        lowerer.discriminants = program
            .enums
            .iter()
            .zip(&lowerer.enum_layouts)
            .map(|(definition, layout)| {
                let bits = match layout {
                    EnumLayout::Plain(IrType::Int(bits))
                    | EnumLayout::Tagged {
                        tag: IrType::Int(bits),
                        ..
                    } => *bits,
                    _ => 32,
                };
                definition
                    .discriminants
                    .iter()
                    .map(|value| wrap_int(value, bits))
                    .collect()
            })
            .collect();
        lowerer.name_functions(ast);
        lowerer
    }

    // -------------------------------------------------------------------------
    // Types
    // -------------------------------------------------------------------------

    /// Defines the named LLVM types of every struct and enum with data.
    fn define_types(&mut self) {
        let program = self.program;

        for definition in &program.structs {
            self.struct_types.push(mangle::type_name(
                self.module_of(&definition.module),
                &definition.path,
                &definition.name,
            ));
        }

        for definition in &program.enums {
            let tag = match &definition.backing_type {
                Some(Type::Int(int)) => IrType::Int(u32::from(int_bits(*int))),
                _ => IrType::I32,
            };
            if !definition.has_data() && !definition.reflected {
                self.enum_layouts.push(EnumLayout::Plain(tag));
                continue;
            }
            let name = mangle::type_name(
                self.module_of(&definition.module),
                &definition.path,
                &definition.name,
            );
            self.enum_layouts.push(EnumLayout::Tagged {
                name,
                tag,
                payloads: Vec::new(),
                header: definition.reflected,
            });
        }

        // Field types may name other structs, so all names exist first
        for (id, definition) in program.structs.iter().enumerate() {
            let fields: Vec<_> = definition
                .fields
                .iter()
                .map(|(_, ty)| self.ir_type(ty))
                .collect();
            let name = self.struct_types[id].clone();
            self.named.insert(name.clone(), fields.clone());
            self.module.types.push(TypeDefinition { name, fields });
        }

        for (id, definition) in program.enums.iter().enumerate() {
            let payloads: Vec<Option<IrType>> = definition
                .variants
                .iter()
                .map(|(_, shape)| match shape {
                    VariantShape::Unit => None,
                    VariantShape::Tuple(types) => Some(IrType::Struct(
                        types.iter().map(|ty| self.ir_type(ty)).collect(),
                    )),
                    VariantShape::Struct(fields) => Some(IrType::Struct(
                        fields.iter().map(|(_, ty)| self.ir_type(ty)).collect(),
                    )),
                })
                .collect();

            if let EnumLayout::Tagged {
                name,
                tag,
                payloads: slot,
                header,
            } = &mut self.enum_layouts[id]
            {
                let variants: Vec<_> = payloads.iter().flatten().cloned().collect();
                let mut fields = Vec::new();
                if *header {
                    fields.push(IrType::Ptr);
                }
                fields.push(tag.clone());
                if definition.has_data() {
                    fields.push(layout::payload_type(&variants, &self.named));
                }
                self.named.insert(name.clone(), fields.clone());
                self.module.types.push(TypeDefinition {
                    name: name.clone(),
                    fields,
                });
                *slot = payloads;
            }
        }
    }

    /// The module an item is declared in, given its `module` field.
    fn module_of<'b>(&'b self, module: &'b Option<String>) -> &'b str {
        module.as_deref().unwrap_or(&self.module_name)
    }

    fn ir_type(&self, ty: &Type) -> IrType {
        match ty {
            Type::Int(int) => IrType::Int(u32::from(int_bits(*int))),
            Type::UntypedInt(_) => IrType::I32,
            Type::Float(32) => IrType::Float,
            Type::Float(_) | Type::UntypedFloat => IrType::Double,
            Type::Bool => IrType::BOOL,
            Type::Struct(id) => IrType::Named(self.struct_types[*id].clone()),
            Type::Enum(id) => match &self.enum_layouts[*id] {
                EnumLayout::Plain(tag) => tag.clone(),
                EnumLayout::Tagged { name, .. } => IrType::Named(name.clone()),
            },
            Type::Pointer(_)
            | Type::Optional(_)
            | Type::Reference(_)
            | Type::Iterator(_)
            | Type::Function { .. } => IrType::Ptr,
            Type::Array {
                element,
                size: Some(size),
            } => IrType::Array(*size, Box::new(self.ir_type(element))),
            Type::Array { size: None, .. } => IrType::Ptr,
            // Only ever behind a pointer
            Type::Any | Type::Void | Type::Never | Type::Unknown => IrType::Void,
        }
    }

    // -------------------------------------------------------------------------
    // Module
    // -------------------------------------------------------------------------

    fn name_functions(&mut self, ast: &Ast) {
        let program = self.program;
        for (id, function) in program.functions.iter().enumerate() {
            let imported = function.module.is_some();
            if !imported {
                self.function_ids.insert(function.declaration, id);
            }
            let is_main = function.name == "main" && function.path.is_empty();
            let top_level = !imported
                && program
                    .active_items(ast)
                    .iter()
                    .any(|item| item.id == function.declaration);
            let name = if let Some(c_name) = &function.c_name {
                c_name.clone()
            } else if is_main && top_level {
                "main".to_owned()
            } else {
                mangle::function(
                    self.module_of(&function.module),
                    &function.path,
                    &function.name,
                    &function.params,
                    program,
                )
            };
            self.function_names.push(name);
        }
    }

    fn lower_module(&mut self, ast: &'a Ast) {
        self.declare_imports();
        self.lower_items(ast);

        // In the order found: top-level functions in source order, then the
        // functions nested in each
        let mut next = 0;
        while let Some(&function) = self.pending.get(next) {
            next += 1;
            self.lower_function(function);
        }

        self.lower_global_initializer();
    }

    /// Lowers the globals among `items`, the top level's or a namespace's, and
    /// queues their functions.
    fn lower_items(&mut self, items: &'a [Expression]) {
        for item in items {
            match &item.kind {
                ExpressionKind::FunctionDeclarationExpression { .. } => self.pending.push(item),
                ExpressionKind::LetExpression {
                    typeinfo, value, ..
                } => self.lower_global(item, typeinfo.as_ref(), value.as_deref()),
                ExpressionKind::NamespaceExpression { items, .. } => self.lower_items(items),
                // The chosen block's declarations
                ExpressionKind::CompileIfExpression {
                    branches,
                    otherwise,
                } => {
                    if let Some(block) =
                        self.program
                            .chosen_block(item.id, branches, otherwise.as_ref())
                    {
                        self.lower_items(&block.body);
                        if let Some(result) = &block.result {
                            self.lower_items(std::slice::from_ref(result));
                        }
                    }
                }
                _ => {}
            }
        }
    }

    /// Declares the imported globals, which other modules define. Functions
    /// defined elsewhere are declared when called, since every file sees all
    /// of the standard library's.
    fn declare_imports(&mut self) {
        let program = self.program;
        for (variable, info) in program.variables.iter().enumerate() {
            if info.module.is_some() {
                self.declare_global(variable);
            }
        }
    }

    /// Declares variable `id` as defined elsewhere: by another module, or by
    /// C for an `extern "C" let`. A C global may be declared by more than
    /// one file, but is declared once.
    fn declare_global(&mut self, variable: usize) {
        let name = self.global_name(variable);
        if self
            .module
            .external_globals
            .iter()
            .any(|global| global.name == name)
        {
            return;
        }
        let ty = self.ir_type(&self.program.variables[variable].ty);
        self.module
            .external_globals
            .push(ExternalGlobal { name, ty });
    }

    fn declare(&mut self, name: &str, return_type: IrType, params: Vec<IrType>, variadic: bool) {
        if self.declared.insert(name.to_owned()) {
            self.module.declarations.push(Declaration {
                name: name.to_owned(),
                return_type,
                params,
                variadic,
            });
        }
    }

    /// The global holding a string literal's bytes and terminating zero.
    fn string_global(&mut self, value: &str) -> Value {
        let mut bytes = value.as_bytes().to_vec();
        bytes.push(0);

        if let Some(name) = self.strings.get(&bytes) {
            return Value::Global(name.clone());
        }

        let name = format!(".str.{}", self.strings.len());
        self.module.globals.push(Global {
            name: name.clone(),
            linkage: Linkage::Private,
            constant: true,
            unnamed_addr: true,
            init: Typed::new(
                IrType::Array(bytes.len() as u64, Box::new(IrType::I8)),
                Value::Bytes(bytes.clone()),
            ),
        });
        self.strings.insert(bytes, name.clone());
        Value::Global(name)
    }

    fn global_name(&self, variable: usize) -> String {
        let info = &self.program.variables[variable];
        if let Some(c_name) = &info.c_name {
            return c_name.clone();
        }
        mangle::global(self.module_of(&info.module), &info.path, &info.name)
    }

    fn lower_global(
        &mut self,
        item: &'a Expression,
        typeinfo: Option<&'a TypeInfo>,
        value: Option<&'a Expression>,
    ) {
        let Some(&variable) = self.program.declarations.get(&item.id) else {
            return;
        };
        // C defines it
        if self.program.variables[variable].c_name.is_some() {
            self.declare_global(variable);
            return;
        }
        let ty = self.program.variables[variable].ty.clone();
        let ir_type = self.ir_type(&ty);

        let fill = array_initializer(typeinfo);
        let constant = match (value, fill) {
            (Some(value), _) => self.constant(value, &ty),
            (None, Some(fill)) => self.constant_fill(fill, &ty),
            // Zeroed, but reflected values still say what they are
            (None, None) => Some(self.zero_value(&ty)),
        };

        let init = match constant {
            Some(constant) => constant,
            None => {
                self.deferred_globals.push((variable, value, typeinfo));
                Value::ZeroInitializer
            }
        };

        let name = self.global_name(variable);
        self.module.globals.push(Global {
            name,
            linkage: if self.program.variables[variable].public {
                Linkage::External
            } else {
                Linkage::Internal
            },
            constant: false,
            unnamed_addr: false,
            init: Typed::new(ir_type, init),
        });
    }

    /// Sets globals whose values aren't constants, in a function LLVM runs
    /// before `main`.
    fn lower_global_initializer(&mut self) {
        if self.deferred_globals.is_empty() {
            return;
        }

        self.function = FunctionState::new(None, false);
        let first = self.deferred_globals[0].0;
        let mut location = self.program.variables[first].position.start;
        // From the top of the file, as globals' values are set in order
        location.col = 0;
        self.set_location(location);
        for (variable, value, typeinfo) in std::mem::take(&mut self.deferred_globals) {
            let ptr = Value::Global(self.global_name(variable));
            let ty = self.program.variables[variable].ty.clone();
            self.initialize(&ptr, &ty, value, array_initializer(typeinfo));
        }
        self.terminate(Terminator::Ret(None));

        let name = mangle::initializer(&self.module_name);
        let mut function = self.finish_function(name.clone(), IrType::Void, Vec::new(), Vec::new());
        function.debug = Some(FunctionDebug {
            name: format!("{}::$init", self.module_name),
            line: location.line as u32 + 1,
            artificial: true,
            signature: vec![DebugType::Void],
        });
        self.module.functions.push(function);

        let entry = IrType::Struct(vec![IrType::I32, IrType::Ptr, IrType::Ptr]);
        self.module.globals.push(Global {
            name: "llvm.global_ctors".to_owned(),
            linkage: Linkage::Appending,
            constant: false,
            unnamed_addr: false,
            init: Typed::new(
                IrType::Array(1, Box::new(entry.clone())),
                Value::Aggregate(vec![Typed::new(
                    entry,
                    Value::Aggregate(vec![
                        Typed::int(IrType::I32, 65535),
                        Typed::ptr(Value::Global(name)),
                        Typed::ptr(Value::Null),
                    ]),
                )]),
            ),
        });
    }

    fn lower_function(&mut self, declaration: &'a Expression) {
        let ExpressionKind::FunctionDeclarationExpression { body, .. } = &declaration.kind else {
            return;
        };
        let Some(&id) = self.function_ids.get(&declaration.id) else {
            return;
        };
        let program = self.program;
        let function = &program.functions[id];
        let name = self.function_names[id].clone();
        let is_main = name == "main";

        // Storing the parameters has no location, as with clang, so
        // debuggers see the prologue as ending after it
        self.function = FunctionState::new(function.return_type.clone(), is_main);

        let mut params = Vec::new();
        for (index, (ty, &variable)) in function
            .params
            .iter()
            .zip(&function.param_variables)
            .enumerate()
        {
            let ir_type = self.ir_type(ty);
            let param = format!("arg{index}");
            let slot = self.alloca(ir_type.clone());
            self.store(
                Typed::new(ir_type.clone(), Value::Local(param.clone())),
                &slot,
            );
            self.bind_variable(variable, slot, Some(index as u32 + 1));
            params.push((ir_type, param));
        }

        let mut attributes = Vec::new();
        let return_type = if let Some(item) = function.yield_type() {
            attributes.push("presplitcoroutine".to_owned());
            self.begin_generator(item.clone());
            IrType::Ptr
        } else if is_main {
            IrType::I32
        } else {
            function
                .return_type
                .as_ref()
                .map_or(IrType::Void, |ty| self.ir_type(ty))
        };

        let result = self.block_as(body, function.return_type.as_ref());

        if !self.is_terminated() {
            if self.function.generator.is_some() {
                self.finish_generator();
            } else {
                let ret = match (&function.return_type, result) {
                    (Some(_), Some(value)) if return_type != IrType::Void => Some(value),
                    _ if is_main => Some(Typed::int(IrType::I32, 0)),
                    _ => None,
                };
                self.terminate(Terminator::Ret(ret));
            }
        }

        if self.function.generator.is_some() {
            self.end_generator();
        }

        let linkage = if is_main || function.public {
            Linkage::External
        } else {
            Linkage::Internal
        };
        let mut function = self.finish_function(name, return_type, params, attributes);
        function.linkage = linkage;
        function.debug = Some(self.function_debug(id));
        self.module.functions.push(function);
    }

    /// Takes the built function, gathering the allocas into its entry block.
    fn finish_function(
        &mut self,
        name: String,
        return_type: IrType,
        params: Vec<(IrType, String)>,
        attributes: Vec<String>,
    ) -> Function {
        let mut state = std::mem::replace(&mut self.function, FunctionState::new(None, false));
        let mut entry = std::mem::take(&mut state.allocas);
        entry.append(&mut state.blocks[0].instructions);
        state.blocks[0].instructions = entry;

        Function {
            name,
            linkage: Linkage::Internal,
            return_type,
            params,
            attributes,
            blocks: state.blocks,
            debug: None,
        }
    }

    // -------------------------------------------------------------------------
    // Building instructions
    // -------------------------------------------------------------------------

    fn temp(&mut self) -> String {
        let name = format!("t{}", self.function.next_temp);
        self.function.next_temp += 1;
        name
    }

    fn label(&mut self, prefix: &str) -> String {
        let name = format!("{prefix}{}", self.function.next_label);
        self.function.next_label += 1;
        name
    }

    fn current_label(&self) -> String {
        self.function.blocks[self.function.current].label.clone()
    }

    fn is_terminated(&self) -> bool {
        self.function.blocks[self.function.current]
            .terminator
            .is_some()
    }

    /// Starts block `label`, falling through into it from the current block
    /// if that hasn't ended.
    fn start_block(&mut self, label: String) {
        if !self.is_terminated() {
            self.terminate(Terminator::Br(label.clone()));
        }
        self.function.blocks.push(Block {
            label,
            instructions: Vec::new(),
            terminator: None,
        });
        self.function.current = self.function.blocks.len() - 1;
        self.push_location();
    }

    /// Code after a `return` or `break` can't run; it goes into a block
    /// nothing jumps to.
    fn ensure_open(&mut self) {
        if self.is_terminated() {
            let label = self.label("dead");
            self.start_block(label);
        }
    }

    fn push(&mut self, instruction: Instruction) {
        self.ensure_open();
        self.function.blocks[self.function.current]
            .instructions
            .push(instruction);
    }

    fn terminate(&mut self, terminator: Terminator) {
        self.ensure_open();
        self.function.blocks[self.function.current].terminator = Some(terminator);
    }

    fn branch(&mut self, label: &str) {
        self.terminate(Terminator::Br(label.to_owned()));
    }

    fn branch_if(&mut self, condition: Value, then: &str, otherwise: &str) {
        self.terminate(Terminator::CondBr {
            condition,
            then: then.to_owned(),
            otherwise: otherwise.to_owned(),
        });
    }

    fn alloca(&mut self, ty: IrType) -> Value {
        let result = self.temp();
        self.function.allocas.push(Instruction::Alloca {
            result: result.clone(),
            ty,
        });
        Value::Local(result)
    }

    fn load(&mut self, ty: IrType, ptr: &Value) -> Typed {
        let result = self.temp();
        self.push(Instruction::Load {
            result: result.clone(),
            ty: ty.clone(),
            ptr: ptr.clone(),
        });
        Typed::new(ty, Value::Local(result))
    }

    fn store(&mut self, value: Typed, ptr: &Value) {
        self.push(Instruction::Store {
            value,
            ptr: ptr.clone(),
        });
    }

    fn gep(&mut self, base: IrType, ptr: &Value, indices: Vec<Typed>) -> Value {
        let result = self.temp();
        self.push(Instruction::GetElementPtr {
            result: result.clone(),
            base,
            ptr: ptr.clone(),
            indices,
        });
        Value::Local(result)
    }

    /// The address of field `index` of a struct of type `base` at `ptr`.
    fn field_ptr(&mut self, base: IrType, ptr: &Value, index: u32) -> Value {
        self.gep(
            base,
            ptr,
            vec![
                Typed::int(IrType::I32, 0),
                Typed::int(IrType::I32, i128::from(index)),
            ],
        )
    }

    fn call(
        &mut self,
        return_type: IrType,
        callee: Value,
        args: Vec<Typed>,
        variadic_params: Option<Vec<IrType>>,
    ) -> Option<Typed> {
        let result = (return_type != IrType::Void).then(|| self.temp());
        self.push(Instruction::Call {
            result: result.clone(),
            return_type: return_type.clone(),
            variadic_params,
            callee,
            args,
        });
        result.map(|result| Typed::new(return_type, Value::Local(result)))
    }

    /// Calls an LLVM intrinsic or C function, declaring it on first use.
    fn call_extern(&mut self, name: &str, return_type: IrType, args: Vec<Typed>) -> Option<Typed> {
        let params = args.iter().map(|arg| arg.ty.clone()).collect();
        self.declare(name, return_type.clone(), params, false);
        self.call(return_type, Value::Global(name.to_owned()), args, None)
    }
}

pub(super) fn int_bits(int: IntType) -> u8 {
    if int.pointer_sized { 64 } else { int.bits }
}

/// `value` wrapped to a `bits`-wide two's complement integer.
pub(super) fn wrap_int(value: &BigInt, bits: u32) -> i128 {
    let modulus = BigInt::from(1) << bits;
    let mut wrapped = ((value % &modulus) + &modulus) % &modulus;
    if wrapped >= &modulus >> 1u32 && bits > 1 {
        wrapped -= &modulus;
    }
    i128::try_from(wrapped).unwrap_or(0)
}

/// The array initializer of a `let`'s type, like the `0` in `u8[4]{0}`.
fn array_initializer(typeinfo: Option<&TypeInfo>) -> Option<&Expression> {
    match typeinfo {
        Some(TypeInfo::ArrayType {
            initializer: Some(initializer),
            ..
        }) => Some(initializer),
        _ => None,
    }
}

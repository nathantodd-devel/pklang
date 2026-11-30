//! The text backend: writes a module as LLVM assembly (`.ll`).

use std::collections::HashMap;
use std::fmt::Write;

use super::debug;
use super::ir::{
    BinaryOp, Block, CastOp, DebugComposite, DebugCompositeKind, DebugEncoding, DebugType,
    Declaration, FloatPredicate, Function, Global, Instruction, IntPredicate, IrType, Linkage,
    Module, Terminator, Typed, Value,
};
use super::{Backend, CodegenError};

pub struct TextBackend;

impl Backend for TextBackend {
    type Output = String;

    fn emit(&self, module: &Module) -> Result<String, CodegenError> {
        Ok(module_text(module))
    }
}

/// Writes `@name`/`%name`, quoting names that aren't plain LLVM identifiers.
fn name(sigil: char, name: &str) -> String {
    let plain = !name.is_empty()
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '$' | '-'));
    if plain {
        format!("{sigil}{name}")
    } else {
        format!("{sigil}\"{name}\"")
    }
}

fn type_text(ty: &IrType) -> String {
    match ty {
        IrType::Void => "void".to_owned(),
        IrType::Int(bits) => format!("i{bits}"),
        IrType::Float => "float".to_owned(),
        IrType::Double => "double".to_owned(),
        IrType::Ptr => "ptr".to_owned(),
        IrType::Array(size, element) => format!("[{size} x {}]", type_text(element)),
        IrType::Struct(fields) if fields.is_empty() => "{}".to_owned(),
        IrType::Struct(fields) => {
            let fields: Vec<_> = fields.iter().map(type_text).collect();
            format!("{{ {} }}", fields.join(", "))
        }
        IrType::Named(type_name) => name('%', type_name),
        IrType::Token => "token".to_owned(),
    }
}

fn value_text(value: &Value, ty: &IrType) -> String {
    match value {
        Value::Local(local) => name('%', local),
        Value::Global(global) => name('@', global),
        Value::Int(int) => match ty {
            IrType::Int(1) => if *int == 0 { "false" } else { "true" }.to_owned(),
            _ => int.to_string(),
        },
        // LLVM wants floats as the hex bits of the equivalent double
        Value::Float(float) => {
            let float = if *ty == IrType::Float {
                f64::from(*float as f32)
            } else {
                *float
            };
            format!("0x{:016X}", float.to_bits())
        }
        Value::Null => "null".to_owned(),
        Value::Poison => "poison".to_owned(),
        Value::ZeroInitializer => "zeroinitializer".to_owned(),
        Value::Bytes(bytes) => {
            let mut text = String::from("c\"");
            for &byte in bytes {
                if byte.is_ascii_graphic() && byte != b'"' && byte != b'\\' || byte == b' ' {
                    text.push(byte as char);
                } else {
                    let _ = write!(text, "\\{byte:02X}");
                }
            }
            text.push('"');
            text
        }
        Value::Aggregate(elements) => {
            let elements: Vec<_> = elements.iter().map(typed_text).collect();
            match ty {
                IrType::Array(..) => format!("[{}]", elements.join(", ")),
                _ => format!("{{ {} }}", elements.join(", ")),
            }
        }
        Value::NoneToken => "none".to_owned(),
    }
}

fn typed_text(typed: &Typed) -> String {
    format!(
        "{} {}",
        type_text(&typed.ty),
        value_text(&typed.value, &typed.ty)
    )
}

fn linkage_text(linkage: Linkage) -> &'static str {
    match linkage {
        Linkage::External => "",
        Linkage::Internal => "internal ",
        Linkage::Private => "private ",
        Linkage::Appending => "appending ",
        Linkage::LinkOnceOdr => "linkonce_odr ",
    }
}

fn binary_op_text(op: BinaryOp) -> &'static str {
    match op {
        BinaryOp::Add => "add",
        BinaryOp::Sub => "sub",
        BinaryOp::Mul => "mul",
        BinaryOp::SDiv => "sdiv",
        BinaryOp::UDiv => "udiv",
        BinaryOp::SRem => "srem",
        BinaryOp::URem => "urem",
        BinaryOp::Shl => "shl",
        BinaryOp::LShr => "lshr",
        BinaryOp::AShr => "ashr",
        BinaryOp::And => "and",
        BinaryOp::Or => "or",
        BinaryOp::Xor => "xor",
        BinaryOp::FAdd => "fadd",
        BinaryOp::FSub => "fsub",
        BinaryOp::FMul => "fmul",
        BinaryOp::FDiv => "fdiv",
        BinaryOp::FRem => "frem",
    }
}

fn int_predicate_text(predicate: IntPredicate) -> &'static str {
    match predicate {
        IntPredicate::Eq => "eq",
        IntPredicate::Ne => "ne",
        IntPredicate::Slt => "slt",
        IntPredicate::Sgt => "sgt",
        IntPredicate::Sle => "sle",
        IntPredicate::Sge => "sge",
        IntPredicate::Ult => "ult",
        IntPredicate::Ugt => "ugt",
        IntPredicate::Ule => "ule",
        IntPredicate::Uge => "uge",
    }
}

fn float_predicate_text(predicate: FloatPredicate) -> &'static str {
    match predicate {
        FloatPredicate::Oeq => "oeq",
        FloatPredicate::Une => "une",
        FloatPredicate::Olt => "olt",
        FloatPredicate::Ogt => "ogt",
        FloatPredicate::Ole => "ole",
        FloatPredicate::Oge => "oge",
    }
}

fn cast_op_text(op: CastOp) -> &'static str {
    match op {
        CastOp::Trunc => "trunc",
        CastOp::ZExt => "zext",
        CastOp::SExt => "sext",
        CastOp::FPTrunc => "fptrunc",
        CastOp::FPExt => "fpext",
        CastOp::UIToFP => "uitofp",
        CastOp::SIToFP => "sitofp",
        CastOp::PtrToInt => "ptrtoint",
        CastOp::IntToPtr => "inttoptr",
    }
}

fn instruction_text(instruction: &Instruction) -> String {
    let local = |result: &str| name('%', result);

    match instruction {
        Instruction::Alloca { result, ty } => {
            format!("{} = alloca {}", local(result), type_text(ty))
        }
        Instruction::Load { result, ty, ptr } => format!(
            "{} = load {}, ptr {}",
            local(result),
            type_text(ty),
            value_text(ptr, &IrType::Ptr)
        ),
        Instruction::Store { value, ptr } => format!(
            "store {}, ptr {}",
            typed_text(value),
            value_text(ptr, &IrType::Ptr)
        ),
        Instruction::Binary {
            result,
            op,
            ty,
            lhs,
            rhs,
        } => format!(
            "{} = {} {} {}, {}",
            local(result),
            binary_op_text(*op),
            type_text(ty),
            value_text(lhs, ty),
            value_text(rhs, ty)
        ),
        Instruction::ICmp {
            result,
            predicate,
            ty,
            lhs,
            rhs,
        } => format!(
            "{} = icmp {} {} {}, {}",
            local(result),
            int_predicate_text(*predicate),
            type_text(ty),
            value_text(lhs, ty),
            value_text(rhs, ty)
        ),
        Instruction::FCmp {
            result,
            predicate,
            ty,
            lhs,
            rhs,
        } => format!(
            "{} = fcmp {} {} {}, {}",
            local(result),
            float_predicate_text(*predicate),
            type_text(ty),
            value_text(lhs, ty),
            value_text(rhs, ty)
        ),
        Instruction::Cast {
            result,
            op,
            value,
            to,
        } => format!(
            "{} = {} {} to {}",
            local(result),
            cast_op_text(*op),
            typed_text(value),
            type_text(to)
        ),
        Instruction::GetElementPtr {
            result,
            base,
            ptr,
            indices,
        } => {
            let mut text = format!(
                "{} = getelementptr inbounds {}, ptr {}",
                local(result),
                type_text(base),
                value_text(ptr, &IrType::Ptr)
            );
            for index in indices {
                text.push_str(", ");
                text.push_str(&typed_text(index));
            }
            text
        }
        Instruction::InsertValue {
            result,
            aggregate,
            value,
            index,
        } => format!(
            "{} = insertvalue {}, {}, {index}",
            local(result),
            typed_text(aggregate),
            typed_text(value)
        ),
        Instruction::ExtractValue {
            result,
            aggregate,
            index,
        } => format!(
            "{} = extractvalue {}, {index}",
            local(result),
            typed_text(aggregate)
        ),
        Instruction::Call {
            result,
            return_type,
            variadic_params,
            callee,
            args,
        } => {
            let mut text = String::new();
            if let Some(result) = result {
                text.push_str(&local(result));
                text.push_str(" = ");
            }
            text.push_str("call ");
            text.push_str(&type_text(return_type));
            if let Some(params) = variadic_params {
                let mut params: Vec<_> = params.iter().map(type_text).collect();
                params.push("...".to_owned());
                let _ = write!(text, " ({})", params.join(", "));
            }
            let args: Vec<_> = args.iter().map(typed_text).collect();
            let _ = write!(
                text,
                " {}({})",
                value_text(callee, &IrType::Ptr),
                args.join(", ")
            );
            text
        }
        // Written by `block_text`, with debug info
        Instruction::Location { .. } | Instruction::DeclareVariable { .. } => String::new(),
        Instruction::Phi {
            result,
            ty,
            incoming,
        } => {
            let incoming: Vec<_> = incoming
                .iter()
                .map(|(value, label)| {
                    format!("[ {}, {} ]", value_text(value, ty), name('%', label))
                })
                .collect();
            format!(
                "{} = phi {} {}",
                local(result),
                type_text(ty),
                incoming.join(", ")
            )
        }
    }
}

fn terminator_text(terminator: &Terminator) -> String {
    match terminator {
        Terminator::Ret(None) => "ret void".to_owned(),
        Terminator::Ret(Some(value)) => format!("ret {}", typed_text(value)),
        Terminator::Br(label) => format!("br label {}", name('%', label)),
        Terminator::CondBr {
            condition,
            then,
            otherwise,
        } => format!(
            "br i1 {}, label {}, label {}",
            value_text(condition, &IrType::BOOL),
            name('%', then),
            name('%', otherwise)
        ),
        Terminator::Switch {
            value,
            default,
            cases,
        } => {
            let mut text = format!(
                "switch {}, label {} [",
                typed_text(value),
                name('%', default)
            );
            for (case, label) in cases {
                let _ = write!(
                    text,
                    "\n    {}, label {}",
                    typed_text(case),
                    name('%', label)
                );
            }
            text.push_str("\n  ]");
            text
        }
        Terminator::Unreachable => "unreachable".to_owned(),
    }
}

fn block_text(block: &Block, text: &mut String, mut scope: Option<&mut Scope>) {
    let _ = writeln!(text, "{}:", name('%', &block.label).trim_start_matches('%'));
    for instruction in &block.instructions {
        match (instruction, scope.as_deref_mut()) {
            (Instruction::Location { line, column }, Some(scope)) => {
                scope.location = Some(scope.metadata.location(*line, *column, scope.subprogram));
            }
            (Instruction::Location { .. } | Instruction::DeclareVariable { .. }, None) => {}
            (
                Instruction::DeclareVariable {
                    slot,
                    name: variable,
                    ty,
                    line,
                    argument,
                },
                Some(scope),
            ) => {
                let ty = scope.metadata.ty(ty);
                let argument = argument.map(|argument| format!("arg: {argument}, "));
                let variable = scope.metadata.add(format!(
                    "!DILocalVariable(name: {}, {}scope: !{}, file: !{}, line: {line}, type: {ty})",
                    string(variable),
                    argument.unwrap_or_default(),
                    scope.subprogram,
                    scope.metadata.file,
                ));
                let _ = writeln!(
                    text,
                    "    #dbg_declare(ptr {}, !{variable}, !DIExpression(), !{})",
                    value_text(slot, &IrType::Ptr),
                    scope.location.unwrap_or(scope.start)
                );
            }
            (instruction, scope) => {
                let _ = write!(text, "  {}", instruction_text(instruction));
                if let Some(location) = scope.and_then(|scope| scope.location) {
                    let _ = write!(text, ", !dbg !{location}");
                }
                text.push('\n');
            }
        }
    }
    let terminator = block
        .terminator
        .as_ref()
        .unwrap_or(&Terminator::Unreachable);
    let _ = write!(text, "  {}", terminator_text(terminator));
    if let Some(location) = scope.and_then(|scope| scope.location) {
        let _ = write!(text, ", !dbg !{location}");
    }
    text.push('\n');
}

/// The function being written's debug info.
struct Scope<'m, 'a> {
    metadata: &'m mut Metadata<'a>,
    subprogram: usize,
    /// The `DILocation` of the instructions being written: none until the
    /// body starts.
    location: Option<usize>,
    /// The function's own location, for variables declared before then.
    start: usize,
}

fn function_text(function: &Function, text: &mut String, metadata: Option<&mut Metadata>) {
    let params: Vec<_> = function
        .params
        .iter()
        .map(|(ty, param)| format!("{} {}", type_text(ty), name('%', param)))
        .collect();
    let attributes = if function.attributes.is_empty() {
        String::new()
    } else {
        format!(" {}", function.attributes.join(" "))
    };
    let mut scope = match (metadata, &function.debug) {
        (Some(metadata), Some(debug)) => {
            let subprogram = metadata.subprogram(function, debug);
            let start = metadata.location(debug.line, 0, subprogram);
            Some(Scope {
                metadata,
                subprogram,
                location: None,
                start,
            })
        }
        _ => None,
    };
    let dbg = scope
        .as_ref()
        .map(|scope| format!(" !dbg !{}", scope.subprogram))
        .unwrap_or_default();
    let _ = writeln!(
        text,
        "define {}{} {}({}){attributes}{dbg} {{",
        linkage_text(function.linkage),
        type_text(&function.return_type),
        name('@', &function.name),
        params.join(", ")
    );
    for (index, block) in function.blocks.iter().enumerate() {
        if index > 0 {
            text.push('\n');
        }
        block_text(block, text, scope.as_mut());
    }
    text.push_str("}\n");
}

fn declaration_text(declaration: &Declaration) -> String {
    let mut params: Vec<_> = declaration.params.iter().map(type_text).collect();
    if declaration.variadic {
        params.push("...".to_owned());
    }
    format!(
        "declare {} {}({})",
        type_text(&declaration.return_type),
        name('@', &declaration.name),
        params.join(", ")
    )
}

fn global_text(global: &Global) -> String {
    format!(
        "{} = {}{}{} {}",
        name('@', &global.name),
        linkage_text(global.linkage),
        if global.unnamed_addr {
            "unnamed_addr "
        } else {
            ""
        },
        if global.constant {
            "constant"
        } else {
            "global"
        },
        typed_text(&global.init)
    )
}

pub fn module_text(module: &Module) -> String {
    let mut text = format!("; ModuleID = '{}'\n", module.name);

    if !module.types.is_empty() {
        text.push('\n');
        for definition in &module.types {
            let fields: Vec<_> = definition.fields.iter().map(type_text).collect();
            let _ = writeln!(
                text,
                "{} = type {{ {} }}",
                name('%', &definition.name),
                fields.join(", ")
            );
        }
    }

    if !module.globals.is_empty() || !module.external_globals.is_empty() {
        text.push('\n');
        for global in &module.globals {
            let _ = writeln!(text, "{}", global_text(global));
        }
        for global in &module.external_globals {
            let _ = writeln!(
                text,
                "{} = external global {}",
                name('@', &global.name),
                type_text(&global.ty)
            );
        }
    }

    let mut metadata = module.debug.then(|| Metadata::new(module));
    for function in &module.functions {
        text.push('\n');
        function_text(function, &mut text, metadata.as_mut());
    }

    if !module.declarations.is_empty() {
        text.push('\n');
        for declaration in &module.declarations {
            let _ = writeln!(text, "{}", declaration_text(declaration));
        }
    }

    // The compiler's name, in the object file's `.comment` section
    let ident = format!("!{{!{}}}", string(crate::COMPILER_STRING));
    let mut named = Vec::new();
    let mut nodes = vec![ident.clone()];
    if let Some(mut metadata) = metadata {
        let ident = metadata.add(ident);
        named.push(format!("!llvm.ident = !{{!{ident}}}"));
        let dwarf = metadata.add(format!(
            "!{{i32 7, !\"Dwarf Version\", i32 {}}}",
            debug::DWARF_VERSION
        ));
        let version = metadata.add("!{i32 2, !\"Debug Info Version\", i32 3}".to_owned());
        named.push(format!("!llvm.dbg.cu = !{{!{}}}", metadata.unit));
        named.push(format!("!llvm.module.flags = !{{!{dwarf}, !{version}}}"));
        nodes = metadata.nodes;
    } else {
        named.push("!llvm.ident = !{!0}".to_owned());
    }
    text.push('\n');
    for line in named {
        let _ = writeln!(text, "{line}");
    }
    if !nodes.is_empty() {
        text.push('\n');
        for (id, node) in nodes.iter().enumerate() {
            let _ = writeln!(text, "!{id} = {node}");
        }
    }

    text
}

/// A metadata string: `"..."`, with `"`, `\` and unprintable bytes escaped.
fn string(text: &str) -> String {
    let mut quoted = String::from("\"");
    for byte in text.bytes() {
        if byte == b'"' || byte == b'\\' || !(0x20..0x7f).contains(&byte) {
            let _ = write!(quoted, "\\{byte:02X}");
        } else {
            quoted.push(byte as char);
        }
    }
    quoted.push('"');
    quoted
}

/// A module's numbered metadata nodes, for debug info.
struct Metadata<'a> {
    nodes: Vec<String>,
    /// Nodes that aren't `distinct`, so equal ones are shared.
    unique: HashMap<String, usize>,
    composites: debug::CompositeSizes,
    /// Each composite's node, numbered before any is written, since they can
    /// refer to each other.
    composite_nodes: HashMap<&'a str, usize>,
    file: usize,
    unit: usize,
}

impl<'a> Metadata<'a> {
    fn new(module: &'a Module) -> Self {
        let mut metadata = Self {
            nodes: Vec::new(),
            unique: HashMap::new(),
            composites: debug::composite_sizes(module),
            composite_nodes: HashMap::new(),
            file: 0,
            unit: 0,
        };
        let (file, directory) = debug::source_file(module);
        metadata.file = metadata.add(format!(
            "!DIFile(filename: {}, directory: {})",
            string(&file),
            string(&directory)
        ));
        metadata.unit = metadata.distinct(format!(
            "distinct !DICompileUnit(language: DW_LANG_C11, file: !{}, producer: {}, \
             isOptimized: false, runtimeVersion: 0, emissionKind: FullDebug, \
             splitDebugInlining: false, nameTableKind: None)",
            metadata.file,
            string(crate::COMPILER_STRING)
        ));

        for composite in &module.debug_types {
            let id = metadata.distinct(String::new());
            metadata.composite_nodes.insert(&composite.key, id);
        }
        for composite in &module.debug_types {
            let node = metadata.composite(composite);
            let id = metadata.composite_nodes[composite.key.as_str()];
            metadata.nodes[id] = node;
        }
        metadata
    }

    /// Adds a node, or finds an equal one.
    fn add(&mut self, node: String) -> usize {
        if let Some(&id) = self.unique.get(&node) {
            return id;
        }
        let id = self.distinct(node.clone());
        self.unique.insert(node, id);
        id
    }

    /// Adds a node that's never shared.
    fn distinct(&mut self, node: String) -> usize {
        self.nodes.push(node);
        self.nodes.len() - 1
    }

    fn location(&mut self, line: u32, column: u32, scope: usize) -> usize {
        self.add(format!(
            "!DILocation(line: {line}, column: {column}, scope: !{scope})"
        ))
    }

    fn subprogram(&mut self, function: &Function, debug: &super::ir::FunctionDebug) -> usize {
        let mut flags = vec!["DIFlagPrototyped"];
        if debug.artificial {
            flags.push("DIFlagArtificial");
        }
        let mut sp_flags = vec!["DISPFlagDefinition"];
        if function.linkage != Linkage::External {
            sp_flags.push("DISPFlagLocalToUnit");
        }
        // No `linkageName`: for C, gdb finds functions by it rather than
        // their name, and wouldn't know `_P…` names
        let types: Vec<_> = debug.signature.iter().map(|ty| self.ty(ty)).collect();
        let types = self.add(format!("!{{{}}}", types.join(", ")));
        let subroutine = self.add(format!("!DISubroutineType(types: !{types})"));
        self.distinct(format!(
            "distinct !DISubprogram(name: {}, scope: !{file}, file: !{file}, \
             line: {line}, type: !{subroutine}, scopeLine: {line}, flags: {}, spFlags: {}, \
             unit: !{})",
            string(&debug.name),
            flags.join(" | "),
            sp_flags.join(" | "),
            self.unit,
            file = self.file,
            line = debug.line,
        ))
    }

    /// A type as an operand: `null` for void, otherwise `!N`.
    fn ty(&mut self, ty: &DebugType) -> String {
        match ty {
            DebugType::Void => "null".to_owned(),
            DebugType::Named(key) => match self.composite_nodes.get(key.as_str()) {
                Some(id) => format!("!{id}"),
                None => "null".to_owned(),
            },
            DebugType::Basic {
                name,
                bits,
                encoding,
            } => {
                let encoding = match encoding {
                    DebugEncoding::Signed => "DW_ATE_signed",
                    DebugEncoding::Unsigned => "DW_ATE_unsigned",
                    DebugEncoding::UnsignedChar => "DW_ATE_unsigned_char",
                    DebugEncoding::Float => "DW_ATE_float",
                    DebugEncoding::Boolean => "DW_ATE_boolean",
                };
                let id = self.add(format!(
                    "!DIBasicType(name: {}, size: {bits}, encoding: {encoding})",
                    string(name)
                ));
                format!("!{id}")
            }
            DebugType::Pointer(pointee) => {
                let pointee = self.ty(pointee);
                let id = self.add(format!(
                    "!DIDerivedType(tag: DW_TAG_pointer_type, baseType: {pointee}, size: 64)"
                ));
                format!("!{id}")
            }
            DebugType::Array { element, count } => {
                let (size, _) = debug::size_align(ty, &self.composites);
                let element = self.ty(element);
                let range = self.add(format!("!DISubrange(count: {count})"));
                let elements = self.add(format!("!{{!{range}}}"));
                let id = self.add(format!(
                    "!DICompositeType(tag: DW_TAG_array_type, baseType: {element}, \
                     size: {size}, elements: !{elements})"
                ));
                format!("!{id}")
            }
        }
    }

    fn composite(&mut self, composite: &DebugComposite) -> String {
        let id = self.composite_nodes[composite.key.as_str()];
        let (tag, base, elements) = match &composite.kind {
            DebugCompositeKind::Struct(members) | DebugCompositeKind::Union(members) => {
                let elements: Vec<_> = members
                    .iter()
                    .map(|member| {
                        let ty = self.ty(&member.ty);
                        let node = self.add(format!(
                            "!DIDerivedType(tag: DW_TAG_member, name: {}, scope: !{id}, \
                             file: !{}, line: {}, baseType: {ty}, size: {}, align: {}, \
                             offset: {})",
                            string(&member.name),
                            self.file,
                            composite.line,
                            member.size * 8,
                            member.align * 8,
                            member.offset * 8
                        ));
                        format!("!{node}")
                    })
                    .collect();
                let tag = if matches!(composite.kind, DebugCompositeKind::Union(_)) {
                    "DW_TAG_union_type"
                } else {
                    "DW_TAG_structure_type"
                };
                (tag, String::new(), elements)
            }
            DebugCompositeKind::Enumeration { base, values } => {
                let unsigned = matches!(
                    **base,
                    DebugType::Basic {
                        encoding: DebugEncoding::Unsigned | DebugEncoding::UnsignedChar,
                        ..
                    }
                );
                let elements = values
                    .iter()
                    .map(|(name, value)| {
                        let flag = if unsigned { ", isUnsigned: true" } else { "" };
                        let value = if unsigned {
                            (*value as u64).to_string()
                        } else {
                            (*value as i64).to_string()
                        };
                        let node = self.add(format!(
                            "!DIEnumerator(name: {}, value: {value}{flag})",
                            string(name)
                        ));
                        format!("!{node}")
                    })
                    .collect();
                let base = format!("baseType: {}, ", self.ty(base));
                ("DW_TAG_enumeration_type", base, elements)
            }
        };
        let elements = self.add(format!("!{{{}}}", elements.join(", ")));
        // A C type like `FILE`, whose fields are private
        let declaration = if composite.size == 0 {
            ", flags: DIFlagFwdDecl"
        } else {
            ""
        };
        format!(
            "distinct !DICompositeType(tag: {tag}, name: {}, file: !{}, line: {}, {base}\
             size: {}, align: {}, elements: !{elements}, identifier: {}{declaration})",
            string(&composite.name),
            self.file,
            composite.line,
            composite.size * 8,
            composite.align * 8,
            string(&composite.key),
        )
    }
}

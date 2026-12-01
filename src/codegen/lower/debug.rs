//! Debug info: where instructions came from, which allocas hold which
//! variables, and how a debugger should show their types. Lowering always
//! records it; backends only emit it for a module built with `debug` set.

use super::{EnumLayout, Lowerer, int_bits};
use crate::checker::{Type, VariantShape};
use crate::codegen::ir::{
    DebugComposite, DebugCompositeKind, DebugEncoding, DebugMember, DebugType, FunctionDebug,
    Instruction, IrType, Value,
};
use crate::codegen::layout;
use crate::codegen::mangle;
use crate::parser::Position;

impl<'a> Lowerer<'a> {
    /// Marks the instructions that follow as coming from `position`.
    pub(super) fn set_location(&mut self, position: Position) {
        let location = (line(position.line), column(position.col));
        if self.function.location == Some(location) {
            return;
        }
        self.function.location = Some(location);
        self.push_location();
    }

    /// Repeats the current location at the start of a new block, so each
    /// block has one however blocks end up ordered.
    pub(super) fn push_location(&mut self) {
        if let Some((line, column)) = self.function.location {
            self.function.blocks[self.function.current]
                .instructions
                .push(Instruction::Location { line, column });
        }
    }

    /// Goes back to an earlier location, after a subexpression moved it.
    pub(super) fn restore_location(&mut self, location: Option<(u32, u32)>) {
        if let Some((line, column)) = location
            && self.function.location != Some((line, column))
        {
            self.function.location = Some((line, column));
            self.push_location();
        }
    }

    /// Stores variable `variable` at `slot` and tells the debugger so.
    /// `argument` is a parameter's position, from 1.
    pub(super) fn bind_variable(&mut self, variable: usize, slot: Value, argument: Option<u32>) {
        let info = &self.program.variables[variable];
        let (name, declared, ty) = (info.name.clone(), info.position.start, info.ty.clone());
        let ty = self.debug_type(&ty);
        self.push(Instruction::DeclareVariable {
            slot: slot.clone(),
            name,
            ty,
            line: line(declared.line),
            argument,
        });
        self.function.variables.insert(variable, slot);
    }

    /// Function `id`'s source, for its debug info.
    pub(super) fn function_debug(&mut self, id: usize) -> FunctionDebug {
        let program = self.program;
        let function = &program.functions[id];
        let mut signature = vec![match (&function.return_type, function.yield_type()) {
            // A generator returns its frame
            (_, Some(_)) => DebugType::Pointer(Box::new(DebugType::Void)),
            (Some(ty), None) => self.debug_type(ty),
            (None, None) => DebugType::Void,
        }];
        for param in &function.params {
            signature.push(self.debug_type(param));
        }
        let mut name = function.path.join("::");
        if !name.is_empty() {
            name.push_str("::");
        }
        name.push_str(&function.name);
        FunctionDebug {
            name,
            line: line(function.position.start.line),
            artificial: false,
            signature,
        }
    }

    pub(super) fn debug_type(&mut self, ty: &Type) -> DebugType {
        match ty {
            Type::Int(int) => DebugType::Basic {
                name: self.program.type_name(ty),
                bits: u64::from(int_bits(*int)),
                encoding: match (int.signed, int.bits) {
                    (true, _) => DebugEncoding::Signed,
                    // Shown as characters, so a `u8[?]` shows as a string
                    (false, 8) if !int.pointer_sized => DebugEncoding::UnsignedChar,
                    (false, _) => DebugEncoding::Unsigned,
                },
            },
            Type::UntypedInt(_) => basic("s32", 32, DebugEncoding::Signed),
            Type::Float(32) => basic("f32", 32, DebugEncoding::Float),
            Type::Float(_) | Type::UntypedFloat => basic("f64", 64, DebugEncoding::Float),
            Type::Bool => basic("bool", 8, DebugEncoding::Boolean),
            Type::Struct(id) => DebugType::Named(self.debug_struct(*id)),
            Type::Enum(id) => DebugType::Named(self.debug_enum(*id)),
            // `?*T` holds the `*T` it narrows to
            Type::Optional(inner) => self.debug_type(inner),
            Type::Pointer(pointee) | Type::Reference(pointee) => {
                DebugType::Pointer(Box::new(self.debug_type(pointee)))
            }
            Type::Array {
                element,
                size: Some(count),
            } => DebugType::Array {
                element: Box::new(self.debug_type(element)),
                count: *count,
            },
            Type::Array {
                element,
                size: None,
            } => DebugType::Pointer(Box::new(self.debug_type(element))),
            Type::Iterator(_) | Type::Function { .. } => {
                DebugType::Pointer(Box::new(DebugType::Void))
            }
            Type::Any | Type::Void | Type::Never | Type::Unknown => DebugType::Void,
        }
    }

    /// Whether `key` is described already, or being described: a struct
    /// that points at itself names itself, rather than recursing.
    fn described(&mut self, key: &str) -> bool {
        !self.debug_keys.insert(key.to_owned())
    }

    /// Members laid out as the struct of `fields` lays them out.
    fn members(&mut self, fields: Vec<(String, Type)>) -> Vec<DebugMember> {
        let ir_fields: Vec<IrType> = fields.iter().map(|(_, ty)| self.ir_type(ty)).collect();
        fields
            .into_iter()
            .enumerate()
            .map(|(index, (name, ty))| {
                let (size, align) = layout::size_align(&ir_fields[index], &self.named);
                DebugMember {
                    name,
                    ty: self.debug_type(&ty),
                    offset: layout::field_offset(&ir_fields, index, &self.named),
                    size,
                    align,
                }
            })
            .collect()
    }

    fn debug_struct(&mut self, id: usize) -> String {
        let key = self.struct_types[id].clone();
        if self.described(&key) {
            return key;
        }
        let program = self.program;
        let definition = &program.structs[id];
        let members = self.members(definition.fields.clone());
        let (size, align) = if definition.opaque {
            (0, 1)
        } else {
            layout::size_align(&IrType::Named(key.clone()), &self.named)
        };
        self.module.debug_types.push(DebugComposite {
            key: key.clone(),
            name: program.type_name(&Type::Struct(id)),
            line: line(definition.position.start.line),
            size,
            align,
            kind: DebugCompositeKind::Struct(members),
        });
        key
    }

    /// An enum is its tag, an enumeration of its variants, or if it's a
    /// struct (it carries data or is `reflect`), a struct of `_typeinfo`,
    /// that tag, and a union of the variants' fields.
    fn debug_enum(&mut self, id: usize) -> String {
        let program = self.program;
        let definition = &program.enums[id];
        let key = mangle::type_name(
            self.module_of(&definition.module),
            &definition.path,
            &definition.name,
        );
        if self.described(&key) {
            return key;
        }
        let name = program.type_name(&Type::Enum(id));
        let declared = line(definition.position.start.line);
        let (tag, payloads, header) = match &self.enum_layouts[id] {
            EnumLayout::Plain(tag) => (tag.clone(), Vec::new(), false),
            EnumLayout::Tagged {
                tag,
                payloads,
                header,
                ..
            } => (tag.clone(), payloads.clone(), *header),
        };

        // The tag
        let base = match &definition.backing_type {
            Some(ty @ Type::Int(_)) => self.debug_type(ty),
            _ => basic("s32", 32, DebugEncoding::Signed),
        };
        let values = definition
            .variants
            .iter()
            .zip(&self.discriminants[id])
            .map(|((variant, _), value)| (variant.clone(), *value))
            .collect();
        let (tag_size, tag_align) = layout::size_align(&tag, &self.named);
        let enumeration = DebugComposite {
            key: key.clone(),
            name: name.clone(),
            line: declared,
            size: tag_size,
            align: tag_align,
            kind: DebugCompositeKind::Enumeration {
                base: Box::new(base),
                values,
            },
        };
        let EnumLayout::Tagged { .. } = &self.enum_layouts[id] else {
            self.module.debug_types.push(enumeration);
            return key;
        };
        let tag_key = format!("{key}$tag");
        self.module.debug_types.push(DebugComposite {
            key: tag_key.clone(),
            ..enumeration
        });

        // The struct around it
        let ir_fields = self.named.get(&key).cloned().unwrap_or_default();
        let member = |lowerer: &Self, name: &str, index: usize, ty: DebugType| {
            let (size, align) = layout::size_align(&ir_fields[index], &lowerer.named);
            DebugMember {
                name: name.to_owned(),
                ty,
                offset: layout::field_offset(&ir_fields, index, &lowerer.named),
                size,
                align,
            }
        };
        let mut members = Vec::new();
        let mut index = 0;
        if header {
            let type_info = match program.reflection.as_ref() {
                Some(reflection) => self.debug_type(&Type::Struct(reflection.type_info)),
                None => DebugType::Void,
            };
            members.push(member(
                self,
                "_typeinfo",
                0,
                DebugType::Pointer(Box::new(type_info)),
            ));
            index += 1;
        }
        members.push(member(self, "tag", index, DebugType::Named(tag_key)));
        index += 1;

        if definition.has_data() {
            let mut variants = Vec::new();
            for ((variant, shape), payload) in definition.variants.iter().zip(&payloads) {
                let Some(payload) = payload else {
                    continue;
                };
                let fields: Vec<(String, Type)> = match shape {
                    VariantShape::Unit => continue,
                    VariantShape::Tuple(types) => types
                        .iter()
                        .enumerate()
                        .map(|(position, ty)| (format!("_{position}"), ty.clone()))
                        .collect(),
                    VariantShape::Struct(fields) => fields.clone(),
                };
                let variant_key = format!("{key}${variant}");
                self.described(&variant_key);
                let members = self.members(fields);
                let (size, align) = layout::size_align(payload, &self.named);
                self.module.debug_types.push(DebugComposite {
                    key: variant_key.clone(),
                    name: format!("{name}::{variant}"),
                    line: declared,
                    size,
                    align,
                    kind: DebugCompositeKind::Struct(members),
                });
                variants.push(DebugMember {
                    name: variant.clone(),
                    ty: DebugType::Named(variant_key),
                    offset: 0,
                    size,
                    align,
                });
            }
            let union_key = format!("{key}$payload");
            let (size, align) = layout::size_align(&ir_fields[index], &self.named);
            self.module.debug_types.push(DebugComposite {
                key: union_key.clone(),
                name: format!("{name}::payload"),
                line: declared,
                size,
                align,
                kind: DebugCompositeKind::Union(variants),
            });
            members.push(member(self, "payload", index, DebugType::Named(union_key)));
        }

        let (size, align) = layout::size_align(&IrType::Named(key.clone()), &self.named);
        self.module.debug_types.push(DebugComposite {
            key: key.clone(),
            name,
            line: declared,
            size,
            align,
            kind: DebugCompositeKind::Struct(members),
        });
        key
    }
}

fn basic(name: &str, bits: u64, encoding: DebugEncoding) -> DebugType {
    DebugType::Basic {
        name: name.to_owned(),
        bits,
        encoding,
    }
}

/// Debuggers count lines and columns from 1; the parser, from 0.
fn line(line: usize) -> u32 {
    u32::try_from(line + 1).unwrap_or(u32::MAX)
}

fn column(column: usize) -> u32 {
    u32::try_from(column + 1).unwrap_or(u32::MAX)
}

//! Run-time type information: the `std::reflection::TypeInfo` globals that
//! `reflect` values point to and `typeinfo(T)` returns.
//!
//! Each type's is a constant named `_PT<type>` (see `mangle::type_info`),
//! with its struct, enum and field descriptions beside it. Every module that
//! uses one defines it with `linkonce_odr` linkage, so the linker keeps one
//! copy and a type has a single address across a program.

use super::{EnumLayout, Lowerer, wrap_int};
use crate::checker::{IntType, ReflectionTypes, Resolution, Type, VariantShape};
use crate::codegen::ir::{Global, Instruction, IntPredicate, IrType, Linkage, Typed, Value};
use crate::codegen::{layout, mangle};
use crate::parser::Expression;

impl Lowerer<'_> {
    /// The `_typeinfo` of the struct built by struct literal `e`, if it's a
    /// `reflect` struct.
    pub(super) fn struct_header(&mut self, e: &Expression) -> Option<Value> {
        let &Resolution::Struct(id) = self.program.resolutions.get(&e.id)? else {
            return None;
        };
        if !self.program.structs[id].reflected {
            return None;
        }
        Some(self.type_info(&Type::Struct(id)))
    }

    /// The variant tag of a value of enum `enum_id`, for comparing and
    /// casting. A field-less enum is its tag; a `reflect` one is a struct
    /// holding it after `_typeinfo`.
    pub(super) fn enum_tag(&mut self, value: Typed, enum_id: usize) -> Typed {
        let layout = &self.enum_layouts[enum_id];
        let EnumLayout::Tagged { tag, .. } = layout else {
            return value;
        };
        if !matches!(value.ty, IrType::Named(_)) {
            return value;
        }
        let (tag, index) = (tag.clone(), layout.tag_index());
        let result = self.temp();
        self.push(Instruction::ExtractValue {
            result: result.clone(),
            aggregate: value,
            index,
        });
        Typed::new(tag, Value::Local(result))
    }

    /// A zeroed value of `ty`, except that reflected values in it have their
    /// `_typeinfo` set, for globals declared without a value.
    pub(super) fn zero_value(&mut self, ty: &Type) -> Value {
        if !self.holds_reflected(ty) {
            return Value::ZeroInitializer;
        }
        match ty {
            Type::Struct(id) => {
                let definition = &self.program.structs[*id];
                let reflected = definition.reflected;
                let fields = definition.fields.clone();
                let values = fields
                    .iter()
                    .enumerate()
                    .map(|(index, (_, field))| {
                        if reflected && index == 0 {
                            Typed::ptr(self.type_info(ty))
                        } else {
                            Typed::new(self.ir_type(field), self.zero_value(field))
                        }
                    })
                    .collect();
                Value::Aggregate(values)
            }
            Type::Enum(enum_id) => {
                let EnumLayout::Tagged { name, .. } = self.enum_layouts[*enum_id].clone() else {
                    return Value::ZeroInitializer;
                };
                let mut values = vec![Typed::ptr(self.type_info(ty))];
                values.extend(
                    self.named[&name]
                        .iter()
                        .skip(1)
                        .map(|field| Typed::new(field.clone(), Value::ZeroInitializer)),
                );
                Value::Aggregate(values)
            }
            Type::Array {
                element,
                size: Some(size),
            } => {
                let value = Typed::new(self.ir_type(element), self.zero_value(element));
                Value::Aggregate(vec![value; *size as usize])
            }
            _ => Value::ZeroInitializer,
        }
    }

    /// Whether a value of `ty` has a reflected value in it, not behind a
    /// pointer.
    fn holds_reflected(&self, ty: &Type) -> bool {
        match ty {
            Type::Struct(id) => {
                let definition = &self.program.structs[*id];
                definition.reflected
                    || definition
                        .fields
                        .iter()
                        .any(|(_, field)| self.holds_reflected(field))
            }
            Type::Enum(id) => self.program.enums[*id].reflected,
            Type::Array {
                element,
                size: Some(_),
            } => self.holds_reflected(element),
            _ => false,
        }
    }

    // -------------------------------------------------------------------------
    // Type information
    // -------------------------------------------------------------------------

    /// Sets the `_typeinfo` of what `pointer` points at, unless it's NULL, if
    /// `e` converts a `*void` to a pointer to a reflected type, like
    /// `let p: ?*Point = malloc(sizeof(Point));`.
    pub(super) fn stamp_type_info(&mut self, e: &Expression, pointer: &Typed) {
        let Some(ty) = self.program.type_stamps.get(&e.id).cloned() else {
            return;
        };
        if matches!(pointer.value, Value::Null | Value::Poison) {
            return;
        }
        let stamp = self.label("typeinfo.set");
        let end = self.label("typeinfo.end");
        let null = self.temp();
        self.push(Instruction::ICmp {
            result: null.clone(),
            predicate: IntPredicate::Eq,
            ty: IrType::Ptr,
            lhs: pointer.value.clone(),
            rhs: Value::Null,
        });
        self.branch_if(Value::Local(null), &end, &stamp);
        self.start_block(stamp);
        // `_typeinfo` comes first
        let info = self.type_info(&ty);
        self.store(Typed::ptr(info), &pointer.value);
        self.start_block(end);
    }

    /// The address of the `TypeInfo` describing `ty`, defining it (and what
    /// it refers to) in this module if it isn't yet.
    pub(super) fn type_info(&mut self, ty: &Type) -> Value {
        let Some(types) = self.program.reflection else {
            return Value::Null;
        };
        let ty = match ty {
            Type::Never | Type::Unknown => Type::Void,
            other => other.clone().concrete(),
        };
        let name = mangle::type_info(&ty, &self.module_name, self.program);
        // Inserted first, so a type that refers to itself finds its own name
        if self.type_infos.insert(name.clone()) {
            let value = self.type_info_value(&ty, &name, types);
            let ir_type = IrType::Named(self.struct_types[types.type_info].clone());
            self.define_meta(name.clone(), Typed::new(ir_type, value));
        }
        Value::Global(name)
    }

    fn type_info_value(&mut self, ty: &Type, name: &str, types: ReflectionTypes) -> Value {
        let (kind, builtin) = match ty {
            Type::Void | Type::Any => ("Void", "Void"),
            Type::Bool => ("Bool", "Bool"),
            Type::Int(int) => ("Int", int_builtin(*int)),
            Type::Float(32) => ("Float", "F32"),
            Type::Float(_) => ("Float", "F64"),
            Type::Struct(_) => ("Struct", "Void"),
            Type::Enum(id) => ("Enum", self.enum_builtin(*id)),
            Type::Pointer(_) => ("Pointer", "Void"),
            Type::Reference(_) => ("Reference", "Void"),
            Type::Optional(_) => ("Optional", "Void"),
            Type::Array { size: Some(_), .. } => ("Array", "Void"),
            Type::Array { size: None, .. } => ("UnsizedArray", "Void"),
            Type::Iterator(_) => ("Iterator", "Void"),
            Type::Function { .. } => ("Function", "Void"),
            Type::UntypedInt(_) | Type::UntypedFloat | Type::Never | Type::Unknown => {
                ("Void", "Void")
            }
        };

        let (size, alignment) = layout::size_align(&self.ir_type(ty), &self.named);
        let element = match ty {
            Type::Pointer(inner)
            | Type::Reference(inner)
            | Type::Optional(inner)
            | Type::Iterator(inner)
            | Type::Array { element: inner, .. } => self.type_info(inner),
            _ => Value::Null,
        };
        let length = match ty {
            Type::Array {
                size: Some(size), ..
            } => *size,
            _ => 0,
        };
        let structure = match ty {
            Type::Struct(id) => self.struct_info(*id, name, types),
            _ => Value::Null,
        };
        let enumeration = match ty {
            Type::Enum(id) => self.enum_info(*id, name, types),
            _ => Value::Null,
        };
        let type_name = self.string_global(&self.program.type_name(ty));
        let reflected = self.program.reflected(ty);

        self.meta(
            types.type_info,
            vec![
                ("kind", self.variant(types.type_kind, kind)),
                ("name", type_name),
                ("size", Value::Int(i128::from(size))),
                ("alignment", Value::Int(i128::from(alignment))),
                ("reflected", Value::Int(i128::from(reflected))),
                ("builtin", self.variant(types.builtin_type, builtin)),
                ("structure", structure),
                ("enumeration", enumeration),
                ("element", element),
                ("length", Value::Int(i128::from(length))),
            ],
        )
    }

    /// The `StructInfo` of struct `id`, whose `TypeInfo` is `name`.
    fn struct_info(&mut self, id: usize, name: &str, types: ReflectionTypes) -> Value {
        let definition = self.program.structs[id].clone();
        let ir_fields: Vec<_> = definition
            .fields
            .iter()
            .map(|(_, ty)| self.ir_type(ty))
            .collect();
        // `_typeinfo` isn't one of the declared fields
        let skip = usize::from(definition.reflected);
        let fields = definition
            .fields
            .iter()
            .enumerate()
            .skip(skip)
            .map(|(index, (field, ty))| {
                let offset = layout::field_offset(&ir_fields, index, &self.named);
                (field.clone(), ty.clone(), offset)
            })
            .collect::<Vec<_>>();
        let count = fields.len();
        let fields = self.field_infos(format!("{name}.fields"), fields, types);

        let info_name = format!("{name}.struct");
        let struct_name = self.string_global(&definition.name);
        let value = self.meta(
            types.struct_info,
            vec![
                ("name", struct_name),
                ("field_count", Value::Int(count as i128)),
                ("fields", fields),
            ],
        );
        let ir_type = IrType::Named(self.struct_types[types.struct_info].clone());
        self.define_meta(info_name.clone(), Typed::new(ir_type, value));
        Value::Global(info_name)
    }

    /// The `EnumInfo` of enum `id`, whose `TypeInfo` is `name`.
    fn enum_info(&mut self, id: usize, name: &str, types: ReflectionTypes) -> Value {
        let definition = self.program.enums[id].clone();
        let layout = self.enum_layouts[id].clone();
        let (tag_offset, payload_offset) = match &layout {
            EnumLayout::Plain(_) => (0, 0),
            EnumLayout::Tagged { name, .. } => {
                let fields = self.named[name].clone();
                let tag = layout::field_offset(&fields, layout.tag_index() as usize, &self.named);
                let payload =
                    layout::field_offset(&fields, layout.payload_index() as usize, &self.named);
                (tag, payload)
            }
        };

        let mut entries = Vec::new();
        for (index, (variant, shape)) in definition.variants.iter().enumerate() {
            let fields: Vec<(String, Type)> = match shape {
                VariantShape::Unit => Vec::new(),
                VariantShape::Tuple(types) => types
                    .iter()
                    .enumerate()
                    .map(|(position, ty)| (position.to_string(), ty.clone()))
                    .collect(),
                VariantShape::Struct(fields) => fields.clone(),
            };
            let ir_fields: Vec<_> = fields.iter().map(|(_, ty)| self.ir_type(ty)).collect();
            let fields: Vec<_> = fields
                .into_iter()
                .enumerate()
                .map(|(position, (field, ty))| {
                    let offset =
                        payload_offset + layout::field_offset(&ir_fields, position, &self.named);
                    (field, ty, offset)
                })
                .collect();
            let count = fields.len();
            let fields = self.field_infos(format!("{name}.{index}.fields"), fields, types);
            let variant_name = self.string_global(variant);
            let raw_value = wrap_int(&definition.discriminants[index], 64);
            entries.push(self.meta(
                types.entry_info,
                vec![
                    ("name", variant_name),
                    ("raw_value", Value::Int(raw_value)),
                    ("field_count", Value::Int(count as i128)),
                    ("fields", fields),
                ],
            ));
        }
        let entry_count = entries.len();
        let entries = self.meta_array(format!("{name}.entries"), types.entry_info, entries);

        let info_name = format!("{name}.enum");
        let enum_name = self.string_global(&definition.name);
        let underlying = self.enum_builtin(id);
        let value = self.meta(
            types.enum_info,
            vec![
                ("name", enum_name),
                (
                    "underlying_type",
                    self.variant(types.builtin_type, underlying),
                ),
                ("tag_offset", Value::Int(i128::from(tag_offset))),
                ("entry_count", Value::Int(entry_count as i128)),
                ("entries", entries),
            ],
        );
        let ir_type = IrType::Named(self.struct_types[types.enum_info].clone());
        self.define_meta(info_name.clone(), Typed::new(ir_type, value));
        Value::Global(info_name)
    }

    /// An array of `FieldInfo`s named `name`, one per `(name, type, offset)`.
    fn field_infos(
        &mut self,
        name: String,
        fields: Vec<(String, Type, u64)>,
        types: ReflectionTypes,
    ) -> Value {
        let mut values = Vec::new();
        for (field, ty, offset) in fields {
            let field_name = self.string_global(&field);
            let field_type = self.type_info(&ty);
            values.push(self.meta(
                types.field_info,
                vec![
                    ("name", field_name),
                    ("type", field_type),
                    ("offset", Value::Int(i128::from(offset))),
                ],
            ));
        }
        self.meta_array(name, types.field_info, values)
    }

    /// The `BuiltinType` an enum's tag is stored as.
    fn enum_builtin(&self, id: usize) -> &'static str {
        match &self.program.enums[id].backing_type {
            Some(Type::Int(int)) => int_builtin(*int),
            _ => "S32",
        }
    }

    /// The value of the variant named `name` of enum `enum_id`.
    fn variant(&self, enum_id: usize, name: &str) -> Value {
        let index = self.program.enums[enum_id]
            .variants
            .iter()
            .position(|(variant, _)| variant == name)
            .unwrap_or(0);
        Value::Int(self.discriminants[enum_id][index])
    }

    /// A value of struct `id` from the values of its fields by name, in the
    /// order they're declared. Fields left out are zero.
    fn meta(&self, id: usize, values: Vec<(&str, Value)>) -> Value {
        let fields = self.program.structs[id]
            .fields
            .iter()
            .map(|(field, ty)| {
                let value = values
                    .iter()
                    .find(|(name, _)| name == field)
                    .map_or(Value::ZeroInitializer, |(_, value)| value.clone());
                Typed::new(self.ir_type(ty), value)
            })
            .collect();
        Value::Aggregate(fields)
    }

    /// A constant array named `name` of values of struct `id`.
    fn meta_array(&mut self, name: String, id: usize, values: Vec<Value>) -> Value {
        let element = IrType::Named(self.struct_types[id].clone());
        let ty = IrType::Array(values.len() as u64, Box::new(element.clone()));
        let value = if values.is_empty() {
            Value::ZeroInitializer
        } else {
            Value::Aggregate(
                values
                    .into_iter()
                    .map(|value| Typed::new(element.clone(), value))
                    .collect(),
            )
        };
        self.define_meta(name.clone(), Typed::new(ty, value));
        Value::Global(name)
    }

    fn define_meta(&mut self, name: String, init: Typed) {
        self.module.globals.push(Global {
            name,
            linkage: Linkage::LinkOnceOdr,
            constant: true,
            unnamed_addr: false,
            init,
        });
    }
}

/// The `BuiltinType` variant for an integer type.
fn int_builtin(int: IntType) -> &'static str {
    if int.pointer_sized {
        return "Usize";
    }
    match (int.signed, int.bits) {
        (false, 8) => "U8",
        (false, 16) => "U16",
        (false, 32) => "U32",
        (false, _) => "U64",
        (true, 8) => "S8",
        (true, 16) => "S16",
        (true, 32) => "S32",
        (true, _) => "S64",
    }
}

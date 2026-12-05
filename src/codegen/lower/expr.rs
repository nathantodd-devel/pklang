//! Expressions: values, places (things with an address), conversions,
//! operators, casts and calls.

use num_bigint::{BigInt, BigUint};

use super::layout;
use super::{EnumLayout, Lowerer, array_initializer, int_bits, wrap_int};
use crate::checker::{ConstValue, IntType, PointerArithmetic, Resolution, Type};
use crate::codegen::ir::{
    BinaryOp, CastOp, FloatPredicate, Instruction, IntPredicate, IrType, Typed, Value,
};
use crate::parser::{BinaryOperator, Expression, ExpressionKind, LayoutQuery, UnaryOperator};

/// `ty`, with an untyped literal type replaced by the type it takes: `hint`
/// if that's a compatible number type, otherwise `s32` or `f64`.
pub(super) fn resolve(ty: &Type, hint: Option<&Type>) -> Type {
    match ty {
        Type::UntypedInt(_) => match hint {
            Some(hint @ (Type::Int(_) | Type::Float(_))) => hint.clone(),
            _ => Type::Int(IntType::S32),
        },
        Type::UntypedFloat => match hint {
            Some(hint @ Type::Float(_)) => hint.clone(),
            _ => Type::Float(64),
        },
        other => other.clone(),
    }
}

impl<'a> Lowerer<'a> {
    /// The type of `e`, with untyped literals resolved using `hint`.
    pub(super) fn natural(&self, e: &Expression, hint: Option<&Type>) -> Type {
        let ty = self.program.types.get(&e.id).unwrap_or(&Type::Unknown);
        resolve(ty, hint)
    }

    /// The type of something assigned to. Identifiers being assigned aren't
    /// read, so their type comes from the variable.
    pub(super) fn target_type(&self, target: &Expression) -> Type {
        match self.program.resolutions.get(&target.id) {
            Some(Resolution::Variable(variable))
                if matches!(target.kind, ExpressionKind::IdentifierExpression { .. }) =>
            {
                self.program.variables[*variable].ty.clone()
            }
            _ => self.natural(target, None),
        }
    }

    /// Where a variable is stored. Locals of top-level initializers count as
    /// globals to the checker, but live in the function setting them.
    pub(super) fn variable_ptr(&self, variable: usize) -> Value {
        match self.function.variables.get(&variable) {
            Some(slot) => slot.clone(),
            None if self.program.variables[variable].global => {
                Value::Global(self.global_name(variable))
            }
            None => Value::Poison,
        }
    }

    /// Lowers `e` and converts it to `want`.
    pub(super) fn expr_as(&mut self, e: &'a Expression, want: &Type) -> Typed {
        // A `?T` is stored as a `T`, so a value that isn't optional itself
        // converts as it would to `T`
        if let Some(inner) = want.non_null()
            && !matches!(self.natural(e, None), Type::Optional(_))
        {
            return self.expr_as(e, &inner);
        }
        let from = self.natural(e, Some(want));

        // An array passed where its size is unknown is a pointer to it
        if let (Type::Array { size: None, .. }, Type::Array { size: Some(_), .. }) = (want, &from) {
            return Typed::ptr(self.place(e));
        }
        if want.is_void_pointer() || want.is_optional_void_pointer() {
            if let Type::Array { size: Some(_), .. } = from {
                return Typed::ptr(self.place(e));
            }
            if self.natural(e, None).is_integer() {
                return Typed::ptr(Value::Null);
            }
        }

        match self.expr(e, Some(want)) {
            Some(value) => {
                let value = self.convert(value, &from, want);
                // A cast sets it itself
                if !matches!(e.kind, ExpressionKind::CastExpression { .. }) {
                    self.stamp_type_info(e, &value);
                }
                value
            }
            None => Typed::new(self.ir_type(want), Value::Poison),
        }
    }

    /// The implicit conversions the checker allows.
    pub(super) fn convert(&mut self, value: Typed, from: &Type, to: &Type) -> Typed {
        match (from, to) {
            _ if from == to => value,
            (Type::Int(from), Type::Int(to)) => self.resize_int(value, *from, int_bits(*to)),
            (Type::Float(32), Type::Float(64)) => self.cast(CastOp::FPExt, value, IrType::Double),
            (Type::Array { size: Some(_), .. }, Type::Array { size: None, .. }) => {
                let slot = self.alloca(value.ty.clone());
                self.store(value, &slot);
                Typed::ptr(slot)
            }
            _ => Typed::new(self.ir_type(to), value.value),
        }
    }

    pub(super) fn cast(&mut self, op: CastOp, value: Typed, to: IrType) -> Typed {
        let result = self.temp();
        self.push(Instruction::Cast {
            result: result.clone(),
            op,
            value,
            to: to.clone(),
        });
        Typed::new(to, Value::Local(result))
    }

    /// Truncates or extends an integer of type `from` to `bits` wide.
    pub(super) fn resize_int(&mut self, value: Typed, from: IntType, bits: u8) -> Typed {
        let from_bits = int_bits(from);
        let to = IrType::Int(u32::from(bits));
        match from_bits.cmp(&bits) {
            std::cmp::Ordering::Equal => Typed::new(to, value.value),
            std::cmp::Ordering::Greater => self.cast(CastOp::Trunc, value, to),
            std::cmp::Ordering::Less if from.signed => self.cast(CastOp::SExt, value, to),
            std::cmp::Ordering::Less => self.cast(CastOp::ZExt, value, to),
        }
    }

    /// Lowers `e`, returning its value, or `None` if it has none (it's a
    /// statement, or never finishes).
    pub(super) fn expr(&mut self, e: &'a Expression, hint: Option<&Type>) -> Option<Typed> {
        let outer = self.function.location;
        self.set_location(e.position.start);
        let value = self.expr_at(e, hint);
        self.restore_location(outer);
        value
    }

    fn expr_at(&mut self, e: &'a Expression, hint: Option<&Type>) -> Option<Typed> {
        // Worked out by the checker, like `defined(DEBUG)` or a `const`'s
        // `LIMIT * 2`
        if let Some(value) = self.program.constant_values.get(&e.id) {
            let ty = self.natural(e, hint);
            if let Some(constant) = self.typed_constant(value, &ty) {
                return Some(constant);
            }
        }
        match &e.kind {
            ExpressionKind::ImportExpression { .. }
            | ExpressionKind::StructDeclarationExpression { .. }
            | ExpressionKind::EnumDeclarationExpression { .. }
            | ExpressionKind::NamespaceExpression { .. }
            | ExpressionKind::ExternFunctionDeclarationExpression { .. }
            | ExpressionKind::StaticAssertExpression { .. }
            | ExpressionKind::TypeExpression { .. } => None,
            ExpressionKind::FunctionDeclarationExpression { .. } => {
                self.pending.push(e);
                None
            }
            ExpressionKind::StringLiteralExpression { value } => {
                let global = self.string_global(value);
                let ty = self.natural(e, None);
                let ir_type = self.ir_type(&ty);
                Some(self.load(ir_type, &global))
            }
            ExpressionKind::IntegerLiteralExpression { value, .. } => {
                let ty = self.natural(e, hint);
                Some(self.int_constant(value, &ty))
            }
            ExpressionKind::FloatLiteralExpression { value, .. } => {
                let ty = self.natural(e, hint);
                Some(Typed::new(self.ir_type(&ty), Value::Float(*value)))
            }
            ExpressionKind::BooleanLiteralExpression { value } => Some(Typed::bool(*value)),
            ExpressionKind::NullLiteralExpression => Some(Typed::new(IrType::Ptr, Value::Null)),
            ExpressionKind::LayoutExpression { .. } | ExpressionKind::OffsetOfExpression { .. } => {
                Some(Typed::int(IrType::I64, self.layout_value(e)))
            }
            ExpressionKind::TypeInfoExpression { .. } => {
                let ty = self.program.type_infos.get(&e.id)?.clone();
                Some(Typed::ptr(self.type_info(&ty)))
            }
            ExpressionKind::IdentifierExpression { .. } => {
                match self.program.resolutions.get(&e.id) {
                    Some(&Resolution::Variant { enum_id, index }) => {
                        Some(self.variant_value(enum_id, index, None))
                    }
                    Some(&Resolution::Function(id)) => Some(Typed::ptr(self.function_value(id))),
                    // A `const` with a constant value is that value, which
                    // the built-in ones like `os` have no storage for
                    Some(&Resolution::Variable(id))
                        if let Some(value) = &self.program.variables[id].value =>
                    {
                        let ty = self.natural(e, hint);
                        self.typed_constant(value, &ty)
                    }
                    _ => {
                        let ptr = self.place(e);
                        let ty = self.natural(e, None);
                        let ir_type = self.ir_type(&ty);
                        Some(self.load(ir_type, &ptr))
                    }
                }
            }
            ExpressionKind::AtExpression
            | ExpressionKind::IndexExpression { .. }
            | ExpressionKind::MemberExpression { .. } => {
                let ptr = self.place(e);
                let ty = self.natural(e, None);
                let ir_type = self.ir_type(&ty);
                Some(self.load(ir_type, &ptr))
            }
            ExpressionKind::LetExpression {
                typeinfo, value, ..
            } => {
                self.lower_let(e, array_initializer(typeinfo.as_ref()), value.as_deref());
                None
            }
            ExpressionKind::StructLiteralExpression { fields, .. } => {
                let given: Vec<_> = fields
                    .iter()
                    .map(|field| (field.name.as_str(), &field.value))
                    .collect();
                self.struct_literal(e, &given)
            }
            ExpressionKind::BlockExpression { block } => {
                let ty = self.natural(e, hint);
                self.lower_block(block, Some(&ty))
            }
            ExpressionKind::CompileIfExpression {
                branches,
                otherwise,
            } => {
                let block = self
                    .program
                    .chosen_block(e.id, branches, otherwise.as_ref())?;
                let ty = self.natural(e, hint);
                self.lower_block(block, Some(&ty))
            }
            ExpressionKind::AssignmentExpression {
                operator,
                target,
                value,
            } => {
                self.assign(e, *operator, target, value);
                None
            }
            ExpressionKind::IncrementExpression { target, decrement } => {
                self.increment(target, *decrement);
                None
            }
            ExpressionKind::CastExpression { value, .. } => {
                let to = self.natural(e, None);
                let from = self.natural(value, Some(&to));
                let lowered = self.expr(value, Some(&to))?;
                let cast = self.cast_value(lowered, &from, &to);
                self.stamp_type_info(e, &cast);
                Some(cast)
            }
            ExpressionKind::BinaryExpression {
                operator,
                left,
                right,
            } => Some(self.binary(e, *operator, left, right, hint)),
            ExpressionKind::UnaryExpression { operator, operand } => {
                self.unary(e, *operator, operand, hint)
            }
            ExpressionKind::CallExpression { callee, args } => self.call_expression(callee, args),
            ExpressionKind::IfExpression { .. }
            | ExpressionKind::SwitchExpression { .. }
            | ExpressionKind::WhileExpression { .. }
            | ExpressionKind::LoopExpression { .. }
            | ExpressionKind::DoExpression { .. }
            | ExpressionKind::ForExpression { .. }
            | ExpressionKind::ForClauseExpression { .. }
            | ExpressionKind::ReturnExpression { .. }
            | ExpressionKind::YieldExpression { .. }
            | ExpressionKind::BreakExpression
            | ExpressionKind::ContinueExpression => self.control(e, hint),
        }
    }

    pub(super) fn int_constant(&self, value: &BigUint, ty: &Type) -> Typed {
        match ty {
            Type::Float(_) => {
                let float = value.to_string().parse().unwrap_or(0.0);
                Typed::new(self.ir_type(ty), Value::Float(float))
            }
            _ => {
                let ir_type = self.ir_type(ty);
                let bits = match ir_type {
                    IrType::Int(bits) => bits,
                    _ => 32,
                };
                Typed::int(ir_type, wrap_int(&BigInt::from(value.clone()), bits))
            }
        }
    }

    // -------------------------------------------------------------------------
    // Places
    // -------------------------------------------------------------------------

    /// The address of `e`. Expressions that aren't stored anywhere are copied
    /// into a temporary.
    pub(super) fn place(&mut self, e: &'a Expression) -> Value {
        match &e.kind {
            ExpressionKind::IdentifierExpression { .. } => {
                if let Some(&Resolution::Variable(variable)) = self.program.resolutions.get(&e.id) {
                    return self.variable_ptr(variable);
                }
            }
            ExpressionKind::AtExpression => {
                if let Some(&variable) = self.program.at_targets.get(&e.id) {
                    return self.variable_ptr(variable);
                }
            }
            ExpressionKind::StringLiteralExpression { value } => {
                return self.string_global(value);
            }
            ExpressionKind::UnaryExpression {
                operator: UnaryOperator::Deref,
                operand,
            } => {
                if let Some(pointer) = self.expr(operand, None) {
                    return pointer.value;
                }
            }
            ExpressionKind::IndexExpression { target, index } => {
                let (base, base_type) = self.deref_place(target);
                let index = self.index_value(index);
                match base_type {
                    Type::Array {
                        element,
                        size: Some(size),
                    } => {
                        let array = IrType::Array(size, Box::new(self.ir_type(&element)));
                        return self.gep(array, &base, vec![Typed::int(IrType::I64, 0), index]);
                    }
                    Type::Array {
                        element,
                        size: None,
                    } => {
                        let pointer = self.load(IrType::Ptr, &base).value;
                        let element = self.ir_type(&element);
                        return self.gep(element, &pointer, vec![index]);
                    }
                    _ => {}
                }
            }
            ExpressionKind::MemberExpression { target, member } => {
                let (base, base_type) = self.deref_place(target);
                match base_type {
                    Type::Struct(id) => {
                        let index = self.program.structs[id]
                            .fields
                            .iter()
                            .position(|(name, _)| name == member)
                            .unwrap_or(0);
                        let ty = IrType::Named(self.struct_types[id].clone());
                        return self.field_ptr(ty, &base, index as u32);
                    }
                    // `_typeinfo`, which every reflected value starts with
                    Type::Enum(_) | Type::Any => return base,
                    _ => {}
                }
            }
            _ => {}
        }

        // A value with no address of its own
        let ty = self.natural(e, None);
        let ir_type = self.ir_type(&ty);
        let slot = self.alloca(ir_type);
        if let Some(value) = self.expr(e, None) {
            self.store(value, &slot);
        }
        slot
    }

    /// The address of the object `e` refers to, looking through `&T` and `*T`
    /// as `.field` and indexing do, and that object's type.
    fn deref_place(&mut self, e: &'a Expression) -> (Value, Type) {
        let mut ty = self.natural(e, None);
        let mut ptr = self.place(e);
        while let Type::Reference(inner) | Type::Pointer(inner) = ty {
            ptr = self.load(IrType::Ptr, &ptr).value;
            ty = *inner;
        }
        (ptr, ty)
    }

    /// An index as an `i64`, extended according to its signedness.
    fn index_value(&mut self, index: &'a Expression) -> Typed {
        let ty = self.natural(index, Some(&Type::Int(IntType::USIZE)));
        let value = self.expr_as(index, &ty);
        match ty {
            Type::Int(int) => self.resize_int(value, int, 64),
            _ => value,
        }
    }

    // -------------------------------------------------------------------------
    // Aggregates
    // -------------------------------------------------------------------------

    /// A struct (or variant payload) value built from its fields.
    pub(super) fn aggregate(&mut self, ty: IrType, fields: Vec<Typed>) -> Typed {
        if fields.is_empty() {
            return Typed::new(ty, Value::ZeroInitializer);
        }
        let mut value = Typed::new(ty.clone(), Value::Poison);
        for (index, field) in fields.into_iter().enumerate() {
            let result = self.temp();
            self.push(Instruction::InsertValue {
                result: result.clone(),
                aggregate: value,
                value: field,
                index: index as u32,
            });
            value = Typed::new(ty.clone(), Value::Local(result));
        }
        value
    }

    /// A value of enum `enum_id` holding variant `index`, with its fields'
    /// payload struct if it has any.
    pub(super) fn variant_value(
        &mut self,
        enum_id: usize,
        index: usize,
        payload: Option<Typed>,
    ) -> Typed {
        let discriminant = self.discriminants[enum_id][index];
        let layout = self.enum_layouts[enum_id].clone();
        match &layout {
            EnumLayout::Plain(tag) => Typed::int(tag.clone(), discriminant),
            EnumLayout::Tagged {
                name, tag, header, ..
            } => {
                let ty = IrType::Named(name.clone());
                let slot = self.alloca(ty.clone());
                if *header {
                    let info = self.type_info(&Type::Enum(enum_id));
                    let header_ptr = self.field_ptr(ty.clone(), &slot, 0);
                    self.store(Typed::ptr(info), &header_ptr);
                }
                let tag_ptr = self.field_ptr(ty.clone(), &slot, layout.tag_index());
                self.store(Typed::int(tag.clone(), discriminant), &tag_ptr);
                if let Some(payload) = payload {
                    let payload_ptr = self.field_ptr(ty.clone(), &slot, layout.payload_index());
                    self.store(payload, &payload_ptr);
                }
                self.load(ty, &slot)
            }
        }
    }

    /// A struct literal, or a variant with named fields. Fields are evaluated
    /// in the order written, then assembled in declaration order.
    fn struct_literal(
        &mut self,
        e: &'a Expression,
        given: &[(&str, &'a Expression)],
    ) -> Option<Typed> {
        let (fields, struct_type, variant) = match self.program.resolutions.get(&e.id)? {
            Resolution::Struct(id) => (
                self.program.structs[*id].fields.clone(),
                IrType::Named(self.struct_types[*id].clone()),
                None,
            ),
            &Resolution::Variant { enum_id, index } => {
                let crate::checker::VariantShape::Struct(fields) =
                    self.program.enums[enum_id].variants[index].1.clone()
                else {
                    return None;
                };
                let EnumLayout::Tagged { payloads, .. } = &self.enum_layouts[enum_id] else {
                    return None;
                };
                let payload = payloads[index].clone()?;
                (fields, payload, Some((enum_id, index)))
            }
            _ => return None,
        };

        let mut values = Vec::new();
        for (name, value) in given {
            let ty = fields
                .iter()
                .find(|(field, _)| field == name)
                .map_or(Type::Unknown, |(_, ty)| ty.clone());
            values.push((*name, self.expr_as(value, &ty)));
        }

        let header = match variant {
            None => self.struct_header(e),
            Some(_) => None,
        };
        let ordered = fields
            .iter()
            .enumerate()
            .map(|(index, (name, ty))| match &header {
                Some(header) if index == 0 => Typed::ptr(header.clone()),
                _ => values.iter().find(|(given, _)| given == name).map_or_else(
                    || Typed::new(self.ir_type(ty), Value::Poison),
                    |(_, value)| value.clone(),
                ),
            })
            .collect();
        let value = self.aggregate(struct_type, ordered);

        Some(match variant {
            Some((enum_id, index)) => self.variant_value(enum_id, index, Some(value)),
            None => value,
        })
    }

    // -------------------------------------------------------------------------
    // Assignment
    // -------------------------------------------------------------------------

    fn assign(
        &mut self,
        e: &'a Expression,
        operator: Option<BinaryOperator>,
        target: &'a Expression,
        value: &'a Expression,
    ) {
        let target_type = self.target_type(target);
        let ptr = self.place(target);

        let result = match operator {
            None => self.expr_as(value, &target_type),
            // `p += n` and `p -= n`
            Some(operator) if self.program.pointer_arithmetic.contains_key(&e.id) => {
                let old = self.load(IrType::Ptr, &ptr);
                let index_type = self.natural(value, None);
                let index = self.expr_as(value, &index_type);
                let subtract = operator == BinaryOperator::Sub;
                self.offset_pointer(old, &target_type, index, &index_type, subtract)
            }
            Some(operator) => {
                let ir_type = self.ir_type(&target_type);
                let old = self.load(ir_type, &ptr);
                let operands = resolve(
                    self.program
                        .operand_types
                        .get(&e.id)
                        .unwrap_or(&target_type),
                    Some(&target_type),
                );
                let left = self.convert(old, &target_type, &operands);
                let right = self.operand(operator, value, &operands);
                let result = self.arithmetic(operator, &operands, left, right);
                self.convert(result, &operands, &target_type)
            }
        };

        if !self.is_terminated() {
            self.store(result, &ptr);
        }
    }

    fn increment(&mut self, target: &'a Expression, decrement: bool) {
        let ty = self.target_type(target);
        let ptr = self.place(target);
        let ir_type = self.ir_type(&ty);
        let old = self.load(ir_type.clone(), &ptr);
        if ty.element().is_some() {
            let one = Typed::int(IrType::I64, 1);
            let next =
                self.offset_pointer(old, &ty, one, &Type::Int(IntType::new(true, 64)), decrement);
            self.store(next, &ptr);
            return;
        }
        let result = self.temp();
        self.push(Instruction::Binary {
            result: result.clone(),
            op: if decrement {
                BinaryOp::Sub
            } else {
                BinaryOp::Add
            },
            ty: ir_type.clone(),
            lhs: old.value,
            rhs: Value::Int(1),
        });
        self.store(Typed::new(ir_type, Value::Local(result)), &ptr);
    }

    // -------------------------------------------------------------------------
    // Operators
    // -------------------------------------------------------------------------

    /// The right operand, converted to `operands`; shift amounts keep their
    /// own type, so are resized instead.
    fn operand(
        &mut self,
        operator: BinaryOperator,
        right: &'a Expression,
        operands: &Type,
    ) -> Typed {
        if !matches!(operator, BinaryOperator::Shl | BinaryOperator::Shr) {
            return self.expr_as(right, operands);
        }
        let ty = self.natural(right, None);
        let value = self.expr_as(right, &ty);
        match (ty, operands) {
            (Type::Int(from), Type::Int(to)) => self.resize_int(value, from, int_bits(*to)),
            _ => value,
        }
    }

    fn binary(
        &mut self,
        e: &'a Expression,
        operator: BinaryOperator,
        left: &'a Expression,
        right: &'a Expression,
        hint: Option<&Type>,
    ) -> Typed {
        use BinaryOperator as B;

        if matches!(operator, B::LogicalAnd | B::LogicalOr) {
            return self.short_circuit(operator == B::LogicalAnd, left, right);
        }
        if let Some(&arithmetic) = self.program.pointer_arithmetic.get(&e.id) {
            return self.pointer_arithmetic(arithmetic, operator, left, right);
        }

        let comparison = matches!(operator, B::Eq | B::Neq | B::Lt | B::Gt | B::Le | B::Ge);
        let operands = resolve(
            self.program
                .operand_types
                .get(&e.id)
                .unwrap_or(&Type::Unknown),
            if comparison { None } else { hint },
        );

        let mut left = self.expr_as(left, &operands);
        let mut right = self.operand(operator, right, &operands);
        // Reflected enums are compared by variant, not `_typeinfo`
        if let Type::Enum(enum_id) = &operands {
            left = self.enum_tag(left, *enum_id);
            right = self.enum_tag(right, *enum_id);
        }

        if comparison {
            self.compare(operator, &operands, left, right)
        } else {
            self.arithmetic(operator, &operands, left, right)
        }
    }

    fn arithmetic(
        &mut self,
        operator: BinaryOperator,
        ty: &Type,
        left: Typed,
        right: Typed,
    ) -> Typed {
        use BinaryOperator as B;

        let float = matches!(ty, Type::Float(_));
        let signed = matches!(ty, Type::Int(int) if int.signed);
        let op = match operator {
            B::Add if float => BinaryOp::FAdd,
            B::Sub if float => BinaryOp::FSub,
            B::Mul if float => BinaryOp::FMul,
            B::Div if float => BinaryOp::FDiv,
            B::Mod if float => BinaryOp::FRem,
            B::Add => BinaryOp::Add,
            B::Sub => BinaryOp::Sub,
            B::Mul => BinaryOp::Mul,
            B::Div if signed => BinaryOp::SDiv,
            B::Div => BinaryOp::UDiv,
            B::Mod if signed => BinaryOp::SRem,
            B::Mod => BinaryOp::URem,
            B::Shl => BinaryOp::Shl,
            B::Shr if signed => BinaryOp::AShr,
            B::Shr => BinaryOp::LShr,
            B::And => BinaryOp::And,
            B::Or => BinaryOp::Or,
            _ => BinaryOp::Xor,
        };

        let result = self.temp();
        self.push(Instruction::Binary {
            result: result.clone(),
            op,
            ty: left.ty.clone(),
            lhs: left.value,
            rhs: right.value,
        });
        Typed::new(left.ty, Value::Local(result))
    }

    pub(super) fn compare(
        &mut self,
        operator: BinaryOperator,
        ty: &Type,
        left: Typed,
        right: Typed,
    ) -> Typed {
        use BinaryOperator as B;

        let result = self.temp();
        if matches!(ty, Type::Float(_)) {
            let predicate = match operator {
                B::Eq => FloatPredicate::Oeq,
                B::Neq => FloatPredicate::Une,
                B::Lt => FloatPredicate::Olt,
                B::Gt => FloatPredicate::Ogt,
                B::Le => FloatPredicate::Ole,
                _ => FloatPredicate::Oge,
            };
            self.push(Instruction::FCmp {
                result: result.clone(),
                predicate,
                ty: left.ty,
                lhs: left.value,
                rhs: right.value,
            });
        } else {
            let signed = matches!(ty, Type::Int(int) if int.signed);
            let predicate = match (operator, signed) {
                (B::Eq, _) => IntPredicate::Eq,
                (B::Neq, _) => IntPredicate::Ne,
                (B::Lt, true) => IntPredicate::Slt,
                (B::Gt, true) => IntPredicate::Sgt,
                (B::Le, true) => IntPredicate::Sle,
                (B::Lt, false) => IntPredicate::Ult,
                (B::Gt, false) => IntPredicate::Ugt,
                (B::Le, false) => IntPredicate::Ule,
                (_, true) => IntPredicate::Sge,
                (_, false) => IntPredicate::Uge,
            };
            self.push(Instruction::ICmp {
                result: result.clone(),
                predicate,
                ty: left.ty,
                lhs: left.value,
                rhs: right.value,
            });
        }
        Typed::new(IrType::BOOL, Value::Local(result))
    }

    /// `&&` and `||`, which only evaluate the right side if they must.
    fn short_circuit(&mut self, and: bool, left: &'a Expression, right: &'a Expression) -> Typed {
        let left = self.expr_as(left, &Type::Bool);
        let left_label = self.current_label();
        let right_label = self.label("rhs");
        let end_label = self.label("logic.end");

        if and {
            self.branch_if(left.value, &right_label, &end_label);
        } else {
            self.branch_if(left.value, &end_label, &right_label);
        }

        self.start_block(right_label);
        let right = self.expr_as(right, &Type::Bool);
        let right_end = self.current_label();
        self.branch(&end_label);

        self.start_block(end_label);
        let result = self.temp();
        self.push(Instruction::Phi {
            result: result.clone(),
            ty: IrType::BOOL,
            incoming: vec![
                (Value::Int(i128::from(!and)), left_label),
                (right.value, right_end),
            ],
        });
        Typed::new(IrType::BOOL, Value::Local(result))
    }

    fn unary(
        &mut self,
        e: &'a Expression,
        operator: UnaryOperator,
        operand: &'a Expression,
        hint: Option<&Type>,
    ) -> Option<Typed> {
        match operator {
            UnaryOperator::Neg => {
                let ty = self.natural(e, hint);
                let value = self.expr_as(operand, &ty);
                let float = matches!(ty, Type::Float(_));
                let result = self.temp();
                self.push(Instruction::Binary {
                    result: result.clone(),
                    op: if float { BinaryOp::FSub } else { BinaryOp::Sub },
                    ty: value.ty.clone(),
                    lhs: if float {
                        Value::Float(-0.0)
                    } else {
                        Value::Int(0)
                    },
                    rhs: value.value,
                });
                Some(Typed::new(value.ty, Value::Local(result)))
            }
            UnaryOperator::Not => {
                let value = self.expr_as(operand, &Type::Bool);
                let result = self.temp();
                self.push(Instruction::Binary {
                    result: result.clone(),
                    op: BinaryOp::Xor,
                    ty: IrType::BOOL,
                    lhs: value.value,
                    rhs: Value::Int(1),
                });
                Some(Typed::new(IrType::BOOL, Value::Local(result)))
            }
            UnaryOperator::Deref => {
                let pointer = self.expr(operand, None)?;
                let ty = self.natural(e, None);
                let ir_type = self.ir_type(&ty);
                Some(self.load(ir_type, &pointer.value))
            }
            UnaryOperator::AddressOf => Some(Typed::ptr(self.place(operand))),
        }
    }

    // -------------------------------------------------------------------------
    // Casts
    // -------------------------------------------------------------------------

    /// `value as to`. Float to integer saturates, as in Rust.
    fn cast_value(&mut self, value: Typed, from: &Type, to: &Type) -> Typed {
        let to_ir = self.ir_type(to);
        match (from, to) {
            _ if from == to => value,
            (Type::Int(from), Type::Int(to)) => self.resize_int(value, *from, int_bits(*to)),
            (Type::Int(int), Type::Float(_)) => {
                let op = if int.signed {
                    CastOp::SIToFP
                } else {
                    CastOp::UIToFP
                };
                self.cast(op, value, to_ir)
            }
            (Type::Float(bits), Type::Int(int)) => {
                let name = format!(
                    "llvm.fpto{}i.sat.i{}.f{bits}",
                    if int.signed { 's' } else { 'u' },
                    int_bits(*int)
                );
                self.call_extern(&name, to_ir.clone(), vec![value])
                    .unwrap_or(Typed::new(to_ir, Value::Poison))
            }
            (Type::Float(32), Type::Float(_)) => self.cast(CastOp::FPExt, value, to_ir),
            (Type::Float(_), Type::Float(_)) => self.cast(CastOp::FPTrunc, value, to_ir),
            (Type::Bool, Type::Int(_)) => self.cast(CastOp::ZExt, value, to_ir),
            (Type::Enum(enum_id), Type::Int(to)) => {
                let value = self.enum_tag(value, *enum_id);
                let IrType::Int(bits) = value.ty else {
                    return value;
                };
                let from = IntType::new(true, bits as u8);
                self.resize_int(value, from, int_bits(*to))
            }
            (Type::Pointer(_) | Type::Optional(_) | Type::Function { .. }, Type::Int(_)) => {
                self.cast(CastOp::PtrToInt, value, to_ir)
            }
            (Type::Int(_), Type::Pointer(_) | Type::Optional(_) | Type::Function { .. }) => {
                self.cast(CastOp::IntToPtr, value, to_ir)
            }
            _ => self.convert(value, from, to),
        }
    }

    /// `p + n`, `n + p`, `p - n` or `p - q`, stepping by elements.
    fn pointer_arithmetic(
        &mut self,
        arithmetic: PointerArithmetic,
        operator: BinaryOperator,
        left: &'a Expression,
        right: &'a Expression,
    ) -> Typed {
        let left_type = self.natural(left, None);
        let right_type = self.natural(right, None);
        match arithmetic {
            PointerArithmetic::Offset => {
                let (pointer, pointer_type, index, index_type) = if left_type.element().is_some() {
                    (left, left_type, right, right_type)
                } else {
                    (right, right_type, left, left_type)
                };
                let base = self.expr_as(pointer, &pointer_type);
                let index = self.expr_as(index, &index_type);
                let subtract = operator == BinaryOperator::Sub;
                self.offset_pointer(base, &pointer_type, index, &index_type, subtract)
            }
            PointerArithmetic::Difference => {
                let element = left_type.element().unwrap_or(Type::Unknown);
                let left = self.expr_as(left, &left_type);
                let right = self.expr_as(right, &right_type);
                let left = self.cast(CastOp::PtrToInt, left, IrType::I64);
                let right = self.cast(CastOp::PtrToInt, right, IrType::I64);
                let bytes = self.temp();
                self.push(Instruction::Binary {
                    result: bytes.clone(),
                    op: BinaryOp::Sub,
                    ty: IrType::I64,
                    lhs: left.value,
                    rhs: right.value,
                });
                let (size, _) = layout::size_align(&self.ir_type(&element), &self.named);
                if size <= 1 {
                    return Typed::new(IrType::I64, Value::Local(bytes));
                }
                let elements = self.temp();
                self.push(Instruction::Binary {
                    result: elements.clone(),
                    op: BinaryOp::SDiv,
                    ty: IrType::I64,
                    lhs: Value::Local(bytes),
                    rhs: Value::Int(i128::from(size)),
                });
                Typed::new(IrType::I64, Value::Local(elements))
            }
        }
    }

    /// `pointer` (of type `pointer_type`) moved `index` elements on, or back
    /// if `subtract`.
    fn offset_pointer(
        &mut self,
        pointer: Typed,
        pointer_type: &Type,
        index: Typed,
        index_type: &Type,
        subtract: bool,
    ) -> Typed {
        let element = pointer_type.element().unwrap_or(Type::Unknown);
        let mut index = match index_type {
            Type::Int(int) => self.resize_int(index, *int, 64),
            _ => index,
        };
        if subtract {
            let negated = self.temp();
            self.push(Instruction::Binary {
                result: negated.clone(),
                op: BinaryOp::Sub,
                ty: IrType::I64,
                lhs: Value::Int(0),
                rhs: index.value,
            });
            index = Typed::new(IrType::I64, Value::Local(negated));
        }
        let result = self.temp();
        let base = self.ir_type(&element);
        self.push(Instruction::GetElementPtr {
            result: result.clone(),
            base,
            ptr: pointer.value,
            indices: vec![index],
        });
        Typed::new(IrType::Ptr, Value::Local(result))
    }

    /// The value of a `sizeof`, `alignof`, `countof` or `offsetof`, measured
    /// with the same layout as the generated code.
    fn layout_value(&self, e: &Expression) -> i128 {
        let Some(ty) = self.program.layouts.get(&e.id) else {
            return 0;
        };
        let value = match &e.kind {
            ExpressionKind::LayoutExpression {
                query: LayoutQuery::CountOf,
                ..
            } => match ty {
                Type::Array {
                    size: Some(size), ..
                } => *size,
                _ => 0,
            },
            ExpressionKind::LayoutExpression { query, .. } => {
                let (size, align) = layout::size_align(&self.ir_type(ty), &self.named);
                if *query == LayoutQuery::SizeOf {
                    size
                } else {
                    align
                }
            }
            ExpressionKind::OffsetOfExpression { field, .. } => {
                let Type::Struct(id) = ty else {
                    return 0;
                };
                let definition = &self.program.structs[*id];
                let Some(index) = definition.fields.iter().position(|(name, _)| name == field)
                else {
                    return 0;
                };
                let fields: Vec<_> = definition
                    .fields
                    .iter()
                    .map(|(_, ty)| self.ir_type(ty))
                    .collect();
                layout::field_offset(&fields, index, &self.named)
            }
            _ => 0,
        };
        i128::from(value)
    }

    // -------------------------------------------------------------------------
    // Calls
    // -------------------------------------------------------------------------

    fn call_expression(&mut self, callee: &'a Expression, args: &'a [Expression]) -> Option<Typed> {
        match self.program.resolutions.get(&callee.id).cloned() {
            Some(Resolution::Function(id)) => {
                let function = &self.program.functions[id];
                let ir_params: Vec<_> = function.params.iter().map(|ty| self.ir_type(ty)).collect();
                let return_type = match &function.return_type {
                    Some(ty) => self.ir_type(ty),
                    None => IrType::Void,
                };
                let params = function.params.clone();
                let mut lowered = Vec::new();
                for (index, arg) in args.iter().enumerate() {
                    lowered.push(match params.get(index) {
                        Some(param) => self.expr_as(arg, param),
                        None => self.c_argument(arg),
                    });
                }
                let variadic = function.variadic.then_some(ir_params);
                let callee = self.function_value(id);
                self.call(return_type, callee, lowered, variadic)
            }
            Some(Resolution::Variant { enum_id, index }) => {
                let crate::checker::VariantShape::Tuple(types) =
                    self.program.enums[enum_id].variants[index].1.clone()
                else {
                    return None;
                };
                let EnumLayout::Tagged { payloads, .. } = self.enum_layouts[enum_id].clone() else {
                    return None;
                };
                let fields = args
                    .iter()
                    .zip(&types)
                    .map(|(arg, ty)| self.expr_as(arg, ty))
                    .collect();
                let payload = self.aggregate(payloads[index].clone()?, fields);
                Some(self.variant_value(enum_id, index, Some(payload)))
            }
            _ => {
                let Type::Function { params, result } = self.natural(callee, None) else {
                    return None;
                };
                let pointer = self.expr(callee, None)?;
                let args = args
                    .iter()
                    .zip(&params)
                    .map(|(arg, ty)| self.expr_as(arg, ty))
                    .collect();
                let return_type = self.ir_type(&result);
                self.call(return_type, pointer.value, args, None)
            }
        }
    }

    /// The address of function `id`, declaring it if it's defined elsewhere:
    /// imported and `extern` functions are.
    fn function_value(&mut self, id: usize) -> Value {
        let function = &self.program.functions[id];
        let name = self.function_names[id].clone();
        if function.module.is_some() || function.c_name.is_some() {
            let params = function.params.iter().map(|ty| self.ir_type(ty)).collect();
            let return_type = match &function.return_type {
                Some(ty) => self.ir_type(ty),
                None => IrType::Void,
            };
            self.declare(&name, return_type, params, function.variadic);
        }
        Value::Global(name)
    }

    /// An extra argument to a variadic C function, promoted as C does:
    /// integers narrower than 32 bits and `bool`s to `i32`, `f32` to `double`,
    /// and arrays to a pointer to their first element.
    fn c_argument(&mut self, arg: &'a Expression) -> Typed {
        let ty = self.natural(arg, None);
        match &ty {
            Type::Int(int) if int_bits(*int) < 32 => {
                let value = self.expr_as(arg, &ty);
                self.resize_int(value, *int, 32)
            }
            Type::Bool => {
                let value = self.expr_as(arg, &ty);
                self.cast(CastOp::ZExt, value, IrType::I32)
            }
            Type::Float(32) => {
                let value = self.expr_as(arg, &ty);
                self.cast(CastOp::FPExt, value, IrType::Double)
            }
            Type::Array { size: Some(_), .. } => Typed::ptr(self.place(arg)),
            Type::Enum(enum_id) => {
                let value = self.expr_as(arg, &ty);
                let value = self.enum_tag(value, *enum_id);
                match value.ty {
                    IrType::Int(bits) if bits < 32 => {
                        self.resize_int(value, IntType::new(true, bits as u8), 32)
                    }
                    _ => value,
                }
            }
            _ => self.expr_as(arg, &ty),
        }
    }

    // -------------------------------------------------------------------------
    // Constants
    // -------------------------------------------------------------------------

    /// A value the checker worked out, as a constant of type `ty`.
    fn typed_constant(&self, value: &ConstValue, ty: &Type) -> Option<Typed> {
        match (value, self.ir_type(ty)) {
            (ConstValue::Bool(value), _) if *ty == Type::Bool => Some(Typed::bool(*value)),
            (ConstValue::Int(value), IrType::Int(bits)) => {
                Some(Typed::int(IrType::Int(bits), wrap_int(value, bits)))
            }
            _ => None,
        }
    }

    /// `e` as a constant of type `ty`, if it is one: literals, negated
    /// literals, strings, functions, field-less variants, and struct literals of
    /// constants.
    pub(super) fn constant(&mut self, e: &'a Expression, ty: &Type) -> Option<Value> {
        // The checker worked out its value, like a `const`'s `LIMIT * 2`
        match (self.program.constant_values.get(&e.id), self.ir_type(ty)) {
            (Some(ConstValue::Int(value)), IrType::Int(bits)) => {
                return Some(Value::Int(wrap_int(value, bits)));
            }
            (Some(ConstValue::Bool(value)), IrType::Int(_)) => {
                return Some(Value::Int(i128::from(*value)));
            }
            _ => {}
        }
        match &e.kind {
            ExpressionKind::IntegerLiteralExpression { value, .. } => {
                let natural = self.natural(e, Some(ty));
                Some(self.int_constant(value, &natural).value)
            }
            ExpressionKind::FloatLiteralExpression { value, .. } => Some(Value::Float(*value)),
            ExpressionKind::BooleanLiteralExpression { value } => {
                Some(Value::Int(i128::from(*value)))
            }
            ExpressionKind::NullLiteralExpression => Some(Value::Null),
            ExpressionKind::LayoutExpression { .. } | ExpressionKind::OffsetOfExpression { .. } => {
                Some(Value::Int(self.layout_value(e)))
            }
            ExpressionKind::TypeInfoExpression { .. } => {
                let ty = self.program.type_infos.get(&e.id)?.clone();
                Some(self.type_info(&ty))
            }
            ExpressionKind::UnaryExpression {
                operator: UnaryOperator::Neg,
                operand,
            } => match self.constant(operand, ty)? {
                Value::Int(value) => {
                    let IrType::Int(bits) = self.ir_type(ty) else {
                        return None;
                    };
                    Some(Value::Int(wrap_int(&BigInt::from(-value), bits)))
                }
                Value::Float(value) => Some(Value::Float(-value)),
                _ => None,
            },
            ExpressionKind::StringLiteralExpression { value } => match ty {
                Type::Array { size: Some(_), .. } => {
                    let mut bytes = value.as_bytes().to_vec();
                    bytes.push(0);
                    Some(Value::Bytes(bytes))
                }
                _ => Some(self.string_global(value)),
            },
            ExpressionKind::IdentifierExpression { .. } => {
                let (enum_id, index) = match *self.program.resolutions.get(&e.id)? {
                    Resolution::Variant { enum_id, index } => (enum_id, index),
                    Resolution::Function(id) => return Some(self.function_value(id)),
                    _ => return None,
                };
                let discriminant = self.discriminants[enum_id][index];
                match self.enum_layouts[enum_id].clone() {
                    EnumLayout::Plain(_) => Some(Value::Int(discriminant)),
                    EnumLayout::Tagged {
                        name, tag, header, ..
                    } => {
                        let mut fields = Vec::new();
                        if header {
                            fields.push(Typed::ptr(self.type_info(&Type::Enum(enum_id))));
                        }
                        fields.push(Typed::int(tag, discriminant));
                        // The payload, if variants carry data
                        let fields_types = self.named[&name].clone();
                        if let Some(payload) = fields_types.get(fields.len()) {
                            fields.push(Typed::new(payload.clone(), Value::ZeroInitializer));
                        }
                        Some(Value::Aggregate(fields))
                    }
                }
            }
            ExpressionKind::StructLiteralExpression { fields, .. } => {
                let Some(&Resolution::Struct(id)) = self.program.resolutions.get(&e.id) else {
                    return None;
                };
                let mut values = Vec::new();
                if let Some(header) = self.struct_header(e) {
                    values.push(Typed::ptr(header));
                }
                let skip = values.len();
                for (name, field_type) in self.program.structs[id]
                    .fields
                    .clone()
                    .into_iter()
                    .skip(skip)
                {
                    let value = &fields.iter().find(|field| field.name == name)?.value;
                    let constant = self.constant(value, &field_type)?;
                    values.push(Typed::new(self.ir_type(&field_type), constant));
                }
                Some(Value::Aggregate(values))
            }
            _ => None,
        }
    }

    /// The constant value of an array of type `ty` with every element `fill`.
    pub(super) fn constant_fill(&mut self, fill: &'a Expression, ty: &Type) -> Option<Value> {
        let element = ty.base_element().clone();
        let value = self.constant(fill, &element)?;
        if matches!(value, Value::Int(0)) || matches!(value, Value::Float(f) if f == 0.0) {
            return Some(Value::ZeroInitializer);
        }

        fn repeat(lowerer: &Lowerer, ty: &Type, value: &Value) -> Value {
            match ty {
                Type::Array {
                    element,
                    size: Some(size),
                } => {
                    let element_type = lowerer.ir_type(element);
                    let inner = repeat(lowerer, element, value);
                    Value::Aggregate(vec![Typed::new(element_type, inner); *size as usize])
                }
                _ => value.clone(),
            }
        }
        Some(repeat(self, ty, &value))
    }
}

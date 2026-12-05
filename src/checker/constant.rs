//! Constant expressions: what the checker works out while checking, for
//! array sizes, enum values, `const`s and the rest that need a value before
//! the program runs.
//!
//! Like C's integer constant expressions, they're made of integer, `bool`
//! and character literals, `const`s with constant values, field-less enum
//! variants, `sizeof` and its relatives, and operators and casts on those.
//! Arithmetic wraps at the width of its type, as it does at run time, so a
//! constant has the value the same expression would have in a function.

use num_bigint::BigInt;

use std::collections::HashMap;

use super::{CheckErrorKind, Checker, IntType, Resolution, Type, VariantShape};
use crate::codegen::ir::IrType;
use crate::codegen::layout;
use crate::parser::visit::{Node, walk};
use crate::parser::{
    BinaryOperator, Block, Expression, ExpressionKind, LayoutQuery, Location, UnaryOperator,
};

/// How many statements and calls one constant expression may run, so a
/// `const fn` that loops forever is an error rather than a hang.
const MAX_STEPS: usize = 10_000_000;

/// How deep `const fn` calls may nest.
const MAX_CALL_DEPTH: usize = 512;

/// How much of the stack running `const fn`s may use, in bytes. Each call
/// nests several frames of the evaluator, so this, not `MAX_CALL_DEPTH`,
/// usually limits recursion; it's well under the smallest stack the
/// checker runs on, a spawned thread's 2 MiB.
const STACK_BUDGET: usize = 1 << 20;

/// Roughly where the stack is now, to measure how much is in use.
fn stack_position() -> usize {
    let marker = 0u8;
    std::ptr::addr_of!(marker) as usize
}

/// How a statement run at compile time finished.
enum Control {
    /// Normally, with its value if it has one
    Value(Option<ConstValue>),
    Return(Option<ConstValue>),
    Break,
    Continue,
}

/// The value of a constant expression.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConstValue {
    Int(BigInt),
    Bool(bool),
}

impl ConstValue {
    pub fn as_int(&self) -> Option<&BigInt> {
        match self {
            ConstValue::Int(value) => Some(value),
            ConstValue::Bool(_) => None,
        }
    }
}

/// Why an expression isn't constant, and where.
pub(super) struct NotConstant {
    pub reason: String,
    pub position: Location,
}

impl NotConstant {
    fn new(reason: impl Into<String>, position: Location) -> Self {
        Self {
            reason: reason.into(),
            position,
        }
    }
}

type Evaluated = Result<ConstValue, NotConstant>;

impl Checker {
    /// Runs `check` as part of a constant expression: items it names that
    /// haven't been resolved yet, like a `const` declared further down, are
    /// resolved first, so their values are known.
    pub(super) fn in_constant<T>(&mut self, check: impl FnOnce(&mut Self) -> T) -> T {
        self.constant_depth += 1;
        let result = check(self);
        self.constant_depth -= 1;
        result
    }

    /// Checks `e` where a constant is required, reporting an error if it
    /// isn't one, and records its value for code generation.
    pub(super) fn constant_expression(&mut self, e: &Expression) -> Option<ConstValue> {
        self.in_constant(|checker| checker.check_expression(e));
        self.const_steps = 0;
        match self.evaluate(e) {
            Ok(value) => {
                self.program.constant_values.insert(e.id, value.clone());
                Some(value)
            }
            Err(not_constant) => {
                if !self.has_errors_within(e.position) {
                    self.error(
                        CheckErrorKind::NotConstantExpression(not_constant.reason),
                        not_constant.position,
                    );
                }
                None
            }
        }
    }

    /// `static_assert(condition, message)`: an error unless `condition` is a
    /// constant that's true.
    pub(super) fn check_static_assert(
        &mut self,
        condition: &Expression,
        message: Option<&str>,
        text: &str,
    ) {
        match self.constant_expression(condition) {
            Some(ConstValue::Bool(true)) | None => {}
            Some(ConstValue::Bool(false)) => {
                let message = message.map_or_else(|| format!("'{text}' is false"), str::to_owned);
                self.error(
                    CheckErrorKind::StaticAssertFailed(message),
                    condition.position,
                );
            }
            Some(ConstValue::Int(_)) => {
                let found = self
                    .program
                    .types
                    .get(&condition.id)
                    .cloned()
                    .unwrap_or(Type::Unknown);
                self.mismatch("bool", &found, condition.position);
            }
        }
    }

    /// The size of an array type written as `T[size]`, which must be a
    /// constant integer that isn't negative.
    pub(super) fn array_size(&mut self, size: &Expression) -> Option<u64> {
        let value = self.constant_expression(size)?;
        let ty = self.program.types.get(&size.id).cloned();
        match value {
            ConstValue::Int(value) => match u64::try_from(&value) {
                Ok(size) => Some(size),
                Err(_) => {
                    self.error(
                        CheckErrorKind::InvalidArraySize(value.to_string()),
                        size.position,
                    );
                    None
                }
            },
            ConstValue::Bool(_) => {
                self.mismatch("integer", &ty.unwrap_or(Type::Bool), size.position);
                None
            }
        }
    }

    /// Whether an error has been reported inside `position` already, so a
    /// broken expression isn't also reported as not constant.
    fn has_errors_within(&self, position: Location) -> bool {
        let start = (position.start.line, position.start.col);
        let end = (position.end.line, position.end.col);
        self.errors.iter().any(|error| {
            let at = (error.line, error.column);
            start <= at && at <= end
        })
    }

    /// The value of `e`, which has been checked, if it's a constant.
    pub(super) fn evaluate(&mut self, e: &Expression) -> Evaluated {
        let value = self.evaluate_unwrapped(e)?;
        // Arithmetic wraps at the width of its type, as at run time
        Ok(match (value, self.program.types.get(&e.id)) {
            (ConstValue::Int(value), Some(Type::Int(int))) => ConstValue::Int(wrap(&value, *int)),
            (value, _) => value,
        })
    }

    fn evaluate_unwrapped(&mut self, e: &Expression) -> Evaluated {
        // Worked out while checking, like `defined(DEBUG)`
        if let Some(value) = self.program.constant_values.get(&e.id) {
            return Ok(value.clone());
        }
        let not_constant = |reason: &str| Err(NotConstant::new(reason, e.position));
        match &e.kind {
            ExpressionKind::IntegerLiteralExpression { value, .. } => {
                Ok(ConstValue::Int(BigInt::from(value.clone())))
            }
            ExpressionKind::BooleanLiteralExpression { value } => Ok(ConstValue::Bool(*value)),
            ExpressionKind::FloatLiteralExpression { .. } => {
                not_constant("Floats aren't constant expressions; only integers and bools are")
            }
            ExpressionKind::IdentifierExpression { name } => self.evaluate_name(e, name),
            ExpressionKind::LayoutExpression { query, .. } => {
                let Some(ty) = self.program.layouts.get(&e.id).cloned() else {
                    return not_constant("This can't be measured");
                };
                if *query == LayoutQuery::CountOf {
                    return match ty {
                        Type::Array {
                            size: Some(size), ..
                        } => Ok(ConstValue::Int(BigInt::from(size))),
                        _ => not_constant("Only arrays of known size have a count"),
                    };
                }
                let Some((size, align)) = self.size_align(&ty) else {
                    let name = self.type_name(&ty);
                    return not_constant(&format!("The size of '{name}' isn't known"));
                };
                let value = if *query == LayoutQuery::SizeOf {
                    size
                } else {
                    align
                };
                Ok(ConstValue::Int(BigInt::from(value)))
            }
            ExpressionKind::OffsetOfExpression { field, .. } => {
                let Some(Type::Struct(id)) = self.program.layouts.get(&e.id).cloned() else {
                    return not_constant("This can't be measured");
                };
                let fields = self.program.structs[id].fields.clone();
                let Some(index) = fields.iter().position(|(name, _)| name == field) else {
                    return not_constant("No such field");
                };
                let mut types = Vec::new();
                for (_, ty) in &fields {
                    let Some(ir) = self.layout_type(ty) else {
                        return not_constant("The struct's layout isn't known");
                    };
                    types.push(ir);
                }
                let offset = layout::field_offset(&types, index, &Default::default());
                Ok(ConstValue::Int(BigInt::from(offset)))
            }
            ExpressionKind::UnaryExpression { operator, operand } => {
                let value = self.evaluate(operand)?;
                match (operator, value) {
                    (UnaryOperator::Neg, ConstValue::Int(value)) => Ok(ConstValue::Int(-value)),
                    (UnaryOperator::Not, ConstValue::Bool(value)) => Ok(ConstValue::Bool(!value)),
                    (UnaryOperator::Deref | UnaryOperator::AddressOf, _) => {
                        not_constant("Pointers aren't constant expressions")
                    }
                    _ => not_constant("This operator doesn't apply here"),
                }
            }
            ExpressionKind::BinaryExpression {
                operator,
                left,
                right,
            } => self.evaluate_binary(e, *operator, left, right),
            ExpressionKind::CastExpression { value, .. } => {
                let inner = self.evaluate(value)?;
                match (inner, self.program.types.get(&e.id).cloned()) {
                    (ConstValue::Int(value), Some(Type::Int(int))) => {
                        Ok(ConstValue::Int(wrap(&value, int)))
                    }
                    (ConstValue::Bool(value), Some(Type::Int(_))) => {
                        Ok(ConstValue::Int(BigInt::from(u8::from(value))))
                    }
                    (value @ ConstValue::Int(_), Some(Type::Enum(_))) => Ok(value),
                    (value, Some(Type::Bool)) => Ok(value),
                    _ => not_constant("Only casts to integer types are constant"),
                }
            }
            ExpressionKind::BlockExpression { block } if block.body.is_empty() => {
                match &block.result {
                    Some(result) => self.evaluate(result),
                    None => not_constant("An empty block has no value"),
                }
            }
            ExpressionKind::CallExpression { callee, args } => {
                match self.program.resolutions.get(&callee.id) {
                    Some(&Resolution::Function(id)) => self.call_const(e, id, args),
                    _ => not_constant("Calls aren't constant expressions, except to const fns"),
                }
            }
            // Statements, inside a `const fn` being run
            ExpressionKind::IfExpression { .. }
            | ExpressionKind::BlockExpression { .. }
            | ExpressionKind::LoopExpression { .. }
                if !self.const_frames.is_empty() =>
            {
                match self.run(e)? {
                    Control::Value(Some(value)) => Ok(value),
                    Control::Value(None) => not_constant("This has no value"),
                    _ => not_constant(
                        "'return', 'break' and 'continue' inside an expression can't run at \
                         compile time",
                    ),
                }
            }
            ExpressionKind::StringLiteralExpression { .. } => {
                not_constant("Strings aren't constant expressions; only integers and bools are")
            }
            _ => not_constant("This isn't a constant expression"),
        }
    }

    /// A name in a constant expression: a `const` with a constant value, or
    /// a field-less enum variant.
    fn evaluate_name(&mut self, e: &Expression, name: &str) -> Evaluated {
        match self.program.resolutions.get(&e.id) {
            // A parameter or local of the `const fn` being run
            Some(&Resolution::Variable(id))
                if let Some(value) = self.const_frames.last().and_then(|frame| frame.get(&id)) =>
            {
                Ok(value.clone())
            }
            Some(&Resolution::Variable(id)) => {
                let variable = &self.program.variables[id];
                match &variable.value {
                    Some(value) => Ok(value.clone()),
                    None if variable.constant => Err(NotConstant::new(
                        format!("'{name}' isn't set to a constant expression"),
                        e.position,
                    )),
                    None => Err(NotConstant::new(
                        format!("'{name}' isn't a constant; only 'const's can be used here"),
                        e.position,
                    )),
                }
            }
            Some(&Resolution::Variant { enum_id, index }) => {
                let definition = &self.program.enums[enum_id];
                let unit = matches!(
                    definition.variants.get(index),
                    Some((_, VariantShape::Unit))
                );
                match definition.discriminants.get(index) {
                    Some(value) if unit && !definition.has_data() && !definition.reflected => {
                        Ok(ConstValue::Int(value.clone()))
                    }
                    _ => Err(NotConstant::new(
                        format!("'{name}' isn't constant: its enum has data or is reflected"),
                        e.position,
                    )),
                }
            }
            Some(Resolution::Function(_)) => Err(NotConstant::new(
                format!("'{name}' is a function, not a constant"),
                e.position,
            )),
            _ => Err(NotConstant::new(
                format!("'{name}' isn't a constant"),
                e.position,
            )),
        }
    }

    fn evaluate_binary(
        &mut self,
        e: &Expression,
        operator: BinaryOperator,
        left: &Expression,
        right: &Expression,
    ) -> Evaluated {
        use BinaryOperator as B;

        // `&&` and `||` only evaluate the right side when they need it
        if matches!(operator, B::LogicalAnd | B::LogicalOr) {
            let ConstValue::Bool(left_value) = self.evaluate(left)? else {
                return Err(NotConstant::new("Expected a bool", left.position));
            };
            if (operator == B::LogicalAnd) != left_value {
                return Ok(ConstValue::Bool(left_value));
            }
            return match self.evaluate(right)? {
                value @ ConstValue::Bool(_) => Ok(value),
                ConstValue::Int(_) => Err(NotConstant::new("Expected a bool", right.position)),
            };
        }

        let left_value = self.evaluate(left)?;
        let right_value = self.evaluate(right)?;
        // Operands are converted to a common type first, as at run time
        let operand_type = self.program.operand_types.get(&e.id).cloned();
        apply_binary(
            operator,
            left_value,
            right_value,
            operand_type,
            e.position,
            right.position,
        )
    }

    /// Runs a call to `const fn` `id` at compile time.
    fn call_const(&mut self, e: &Expression, id: usize, args: &[Expression]) -> Evaluated {
        let function = &self.program.functions[id];
        let name = function.name.clone();
        if !function.constant {
            return Err(NotConstant::new(
                format!("'{name}' isn't a const fn, so it can't be called here"),
                e.position,
            ));
        }
        if !self.check_const_function(id) {
            return Err(NotConstant::new(
                format!("'{name}' is another file's const fn, which can't run at compile time yet"),
                e.position,
            ));
        }
        let base = *self.const_stack_base.get_or_insert_with(stack_position);
        if self.const_frames.len() >= MAX_CALL_DEPTH
            || base.abs_diff(stack_position()) > STACK_BUDGET
        {
            return Err(NotConstant::new(
                format!("Calls to '{name}' nest too deeply to run at compile time"),
                e.position,
            ));
        }

        let function = self.program.functions[id].clone();
        let mut frame = HashMap::new();
        for ((arg, ty), variable) in args
            .iter()
            .zip(&function.params)
            .zip(&function.param_variables)
        {
            let value = self.evaluate(arg)?;
            frame.insert(*variable, convert(value, ty));
        }
        let Some(declaration) = self.const_functions.get(&id).map(|(_, item)| item.clone()) else {
            return Err(NotConstant::new("No body", e.position));
        };
        let ExpressionKind::FunctionDeclarationExpression { body, .. } = &declaration.kind else {
            return Err(NotConstant::new("No body", e.position));
        };

        self.const_frames.push(frame);
        let result = self.run_block(body);
        self.const_frames.pop();
        // Reported at the outermost call, saying where in the function
        let result = match result {
            Err(error) if self.const_frames.is_empty() => {
                self.const_stack_base = None;
                let line = error.position.start.line + 1;
                Err(NotConstant::new(
                    format!("{}, in '{name}' on line {line}", error.reason),
                    e.position,
                ))
            }
            result => result,
        };
        if self.const_frames.is_empty() {
            self.const_stack_base = None;
        }
        let value = match result? {
            Control::Value(value) | Control::Return(value) => value,
            Control::Break | Control::Continue => None,
        };
        match (value, &function.return_type) {
            (Some(value), Some(ty)) => Ok(convert(value, ty)),
            _ => Err(NotConstant::new(
                format!("'{name}' returns no value"),
                e.position,
            )),
        }
    }

    /// Counts a step of the constant expression being worked out.
    fn step(&mut self, position: Location) -> Result<(), NotConstant> {
        self.const_steps += 1;
        if self.const_steps > MAX_STEPS {
            return Err(NotConstant::new(
                format!("It took more than {MAX_STEPS} steps to work out"),
                position,
            ));
        }
        Ok(())
    }

    fn run_block(&mut self, block: &Block) -> Result<Control, NotConstant> {
        for statement in &block.body {
            match self.run(statement)? {
                Control::Value(_) => {}
                other => return Ok(other),
            }
        }
        match &block.result {
            Some(result) if self.program.implicit_returns.contains(&result.id) => {
                Ok(Control::Return(Some(self.evaluate(result)?)))
            }
            Some(result) => self.run(result),
            None => Ok(Control::Value(None)),
        }
    }

    /// Runs a statement of a `const fn` at compile time.
    fn run(&mut self, e: &Expression) -> Result<Control, NotConstant> {
        self.step(e.position)?;
        let truth =
            |checker: &mut Self, condition: &Expression| match checker.evaluate(condition)? {
                ConstValue::Bool(value) => Ok(value),
                ConstValue::Int(_) => Err(NotConstant::new("Expected a bool", condition.position)),
            };
        Ok(match &e.kind {
            ExpressionKind::LetExpression { value, .. } => {
                let Some(&variable) = self.program.declarations.get(&e.id) else {
                    return Err(NotConstant::new("Unknown variable", e.position));
                };
                let ty = self.program.variables[variable].ty.clone();
                let value = match value {
                    Some(value) => convert(self.evaluate(value)?, &ty),
                    None if ty == Type::Bool => ConstValue::Bool(false),
                    None => ConstValue::Int(BigInt::from(0)),
                };
                self.set_local(variable, value);
                Control::Value(None)
            }
            ExpressionKind::AssignmentExpression {
                operator,
                target,
                value,
            } => {
                let variable = self.local(target)?;
                let mut new = self.evaluate(value)?;
                if let Some(operator) = operator {
                    let old = self
                        .const_frames
                        .last()
                        .and_then(|frame| frame.get(&variable))
                        .cloned();
                    let old =
                        old.ok_or_else(|| NotConstant::new("Unknown variable", target.position))?;
                    let operand_type = self.program.operand_types.get(&e.id).cloned();
                    new = apply_binary(
                        *operator,
                        old,
                        new,
                        operand_type,
                        e.position,
                        value.position,
                    )?;
                }
                let ty = self.program.variables[variable].ty.clone();
                self.set_local(variable, convert(new, &ty));
                Control::Value(None)
            }
            ExpressionKind::IncrementExpression { target, decrement } => {
                let variable = self.local(target)?;
                let ty = self.program.variables[variable].ty.clone();
                let old = self
                    .const_frames
                    .last()
                    .and_then(|frame| frame.get(&variable))
                    .cloned();
                let Some(ConstValue::Int(old)) = old else {
                    return Err(NotConstant::new("Expected an integer", target.position));
                };
                let new = if *decrement { old - 1 } else { old + 1 };
                self.set_local(variable, convert(ConstValue::Int(new), &ty));
                Control::Value(None)
            }
            ExpressionKind::IfExpression {
                condition,
                then,
                otherwise,
            } => {
                if truth(self, condition)? {
                    self.run_block(then)?
                } else if let Some(otherwise) = otherwise {
                    self.run(otherwise)?
                } else {
                    Control::Value(None)
                }
            }
            ExpressionKind::WhileExpression { condition, body } => {
                while truth(self, condition)? {
                    match self.run_block(body)? {
                        Control::Break => break,
                        result @ Control::Return(_) => return Ok(result),
                        Control::Value(_) | Control::Continue => self.step(e.position)?,
                    }
                }
                Control::Value(None)
            }
            ExpressionKind::LoopExpression { body } => loop {
                match self.run_block(body)? {
                    Control::Break => break Control::Value(None),
                    result @ Control::Return(_) => return Ok(result),
                    Control::Value(_) | Control::Continue => self.step(e.position)?,
                }
            },
            ExpressionKind::DoExpression { body, condition } => loop {
                match self.run_block(body)? {
                    Control::Break => break Control::Value(None),
                    result @ Control::Return(_) => return Ok(result),
                    Control::Value(_) | Control::Continue => {}
                }
                match condition {
                    Some(condition) if truth(self, condition)? => self.step(e.position)?,
                    _ => break Control::Value(None),
                }
            },
            ExpressionKind::ForClauseExpression {
                init,
                condition,
                step,
                each,
                body,
            } => {
                if let Some(init) = init {
                    self.run(init)?;
                }
                loop {
                    if let Some(condition) = condition
                        && !truth(self, condition)?
                    {
                        break;
                    }
                    if let Some(each) = each {
                        self.run(each)?;
                    }
                    match self.run_block(body)? {
                        Control::Break => break,
                        result @ Control::Return(_) => return Ok(result),
                        Control::Value(_) | Control::Continue => {}
                    }
                    if let Some(step) = step {
                        self.run(step)?;
                    }
                    self.step(e.position)?;
                }
                Control::Value(None)
            }
            ExpressionKind::BlockExpression { block } => self.run_block(block)?,
            ExpressionKind::ReturnExpression { value } => Control::Return(match value {
                Some(value) => Some(self.evaluate(value)?),
                None => None,
            }),
            ExpressionKind::BreakExpression => Control::Break,
            ExpressionKind::ContinueExpression => Control::Continue,
            ExpressionKind::StaticAssertExpression { .. } => Control::Value(None),
            ExpressionKind::SwitchExpression { .. } | ExpressionKind::ForExpression { .. } => {
                return Err(NotConstant::new(
                    "'switch' and 'for ... in' can't run at compile time yet",
                    e.position,
                ));
            }
            _ => Control::Value(Some(self.evaluate(e)?)),
        })
    }

    /// The variable of the `const fn` being run that `target` names.
    fn local(&self, target: &Expression) -> Result<usize, NotConstant> {
        match self.program.resolutions.get(&target.id) {
            Some(&Resolution::Variable(id))
                if self
                    .const_frames
                    .last()
                    .is_some_and(|frame| frame.contains_key(&id)) =>
            {
                Ok(id)
            }
            _ => Err(NotConstant::new(
                "Only the function's own variables can be assigned at compile time",
                target.position,
            )),
        }
    }

    fn set_local(&mut self, variable: usize, value: ConstValue) {
        if let Some(frame) = self.const_frames.last_mut() {
            frame.insert(variable, value);
        }
    }

    /// Reports a `const fn` parameter or result that compile time can't work
    /// with: only integers, `bool`s and field-less enums are allowed.
    pub(super) fn check_const_function_type(
        &mut self,
        function: &str,
        ty: &Type,
        position: Location,
    ) {
        let allowed = match ty {
            Type::Int(_) | Type::Bool | Type::Unknown => true,
            Type::Enum(id) => {
                let definition = &self.program.enums[*id];
                !definition.reflected
                    && definition
                        .variants
                        .iter()
                        .all(|(_, shape)| *shape == VariantShape::Unit)
            }
            _ => false,
        };
        if !allowed {
            self.error(
                CheckErrorKind::ConstFunctionType {
                    function: function.to_owned(),
                    ty: self.type_name(ty),
                },
                position,
            );
        }
    }

    /// Reports calls in a `const fn`'s body to functions that aren't
    /// `const`, which couldn't run at compile time.
    pub(super) fn check_const_body(&mut self, function: &str, body: &Block) {
        let mut calls = Vec::new();
        let expressions = body.body.iter().chain(body.result.as_deref());
        for expression in expressions {
            walk(std::slice::from_ref(expression), &mut |node| {
                if let Node::Expression(Expression {
                    kind: ExpressionKind::CallExpression { callee, .. },
                    ..
                }) = node
                {
                    calls.push((callee.id, callee.position));
                }
            });
        }
        for (callee, position) in calls {
            if let Some(&Resolution::Function(id)) = self.program.resolutions.get(&callee)
                && !self.program.functions[id].constant
            {
                let callee = self.program.functions[id].name.clone();
                self.error(
                    CheckErrorKind::ConstFunctionCall {
                        function: function.to_owned(),
                        callee,
                    },
                    position,
                );
            }
        }
    }

    /// The size and alignment of `ty`, laid out as code generation lays it
    /// out, if it's known.
    pub(super) fn size_align(&self, ty: &Type) -> Option<(u64, u64)> {
        let ir = self.layout_type(ty)?;
        Some(layout::size_align(&ir, &Default::default()))
    }

    /// `ty` as the IR type it's generated as, with structs written out
    /// rather than named, for measuring it.
    fn layout_type(&self, ty: &Type) -> Option<IrType> {
        Some(match ty {
            Type::Int(int) => IrType::Int(u32::from(int_bits(*int))),
            Type::UntypedInt(_) => IrType::I32,
            Type::Float(32) => IrType::Float,
            Type::Float(_) | Type::UntypedFloat => IrType::Double,
            Type::Bool => IrType::BOOL,
            Type::Pointer(_)
            | Type::Optional(_)
            | Type::Reference(_)
            | Type::Iterator(_)
            | Type::Function { .. }
            | Type::Array { size: None, .. } => IrType::Ptr,
            Type::Array {
                element,
                size: Some(size),
            } => IrType::Array(*size, Box::new(self.layout_type(element)?)),
            Type::Struct(id) => {
                let definition = &self.program.structs[*id];
                if definition.opaque {
                    return None;
                }
                let fields = definition
                    .fields
                    .iter()
                    .map(|(_, ty)| self.layout_type(ty))
                    .collect::<Option<_>>()?;
                IrType::Struct(fields)
            }
            Type::Enum(id) => {
                let definition = &self.program.enums[*id];
                let tag = match &definition.backing_type {
                    Some(Type::Int(int)) => IrType::Int(u32::from(int_bits(*int))),
                    _ => IrType::I32,
                };
                if !definition.has_data() && !definition.reflected {
                    return Some(tag);
                }
                let mut fields = Vec::new();
                if definition.reflected {
                    fields.push(IrType::Ptr);
                }
                fields.push(tag);
                if definition.has_data() {
                    let mut payloads = Vec::new();
                    for (_, shape) in &definition.variants {
                        let types: Vec<&Type> = match shape {
                            VariantShape::Unit => continue,
                            VariantShape::Tuple(types) => types.iter().collect(),
                            VariantShape::Struct(fields) => {
                                fields.iter().map(|(_, ty)| ty).collect()
                            }
                        };
                        let types = types
                            .into_iter()
                            .map(|ty| self.layout_type(ty))
                            .collect::<Option<_>>()?;
                        payloads.push(IrType::Struct(types));
                    }
                    fields.push(layout::payload_type(&payloads, &Default::default()));
                }
                IrType::Struct(fields)
            }
            Type::Any | Type::Void | Type::Never | Type::Unknown => return None,
        })
    }
}

/// `value` as a variable of type `ty` holds it.
fn convert(value: ConstValue, ty: &Type) -> ConstValue {
    match (value, ty) {
        (ConstValue::Int(value), Type::Int(int)) => ConstValue::Int(wrap(&value, *int)),
        (value, _) => value,
    }
}

/// How many bits an integer type holds; `usize` has 64, as on x86-64.
fn int_bits(int: IntType) -> u8 {
    if int.pointer_sized { 64 } else { int.bits }
}

/// `value` as an `int` holds it: wrapped to its width, as two's complement
/// if it's signed.
fn wrap(value: &BigInt, int: IntType) -> BigInt {
    let bits = int_bits(int);
    let modulus = BigInt::from(1) << bits;
    let mut wrapped = ((value % &modulus) + &modulus) % &modulus;
    if int.signed && wrapped >= &modulus >> 1u32 {
        wrapped -= &modulus;
    }
    wrapped
}

/// `left operator right` on values, converted to `operand_type` first.
fn apply_binary(
    operator: BinaryOperator,
    left: ConstValue,
    right: ConstValue,
    operand_type: Option<Type>,
    position: Location,
    right_position: Location,
) -> Evaluated {
    use BinaryOperator as B;

    let convert = |value: ConstValue| match (value, &operand_type) {
        (ConstValue::Int(value), Some(Type::Int(int))) => ConstValue::Int(wrap(&value, *int)),
        (value, _) => value,
    };
    match (convert(left), convert(right)) {
        (ConstValue::Bool(a), ConstValue::Bool(b)) => match operator {
            B::Eq => Ok(ConstValue::Bool(a == b)),
            B::Neq => Ok(ConstValue::Bool(a != b)),
            B::And | B::LogicalAnd => Ok(ConstValue::Bool(a & b)),
            B::Or | B::LogicalOr => Ok(ConstValue::Bool(a | b)),
            B::Xor => Ok(ConstValue::Bool(a ^ b)),
            _ => Err(NotConstant::new(
                "This operator doesn't apply to bools",
                position,
            )),
        },
        (ConstValue::Int(a), ConstValue::Int(b)) => {
            let zero = BigInt::from(0);
            let width = match operand_type {
                Some(Type::Int(int)) => u32::from(int_bits(int)),
                _ => 128,
            };
            let shift = || {
                u32::try_from(&b)
                    .ok()
                    .filter(|&shift| shift < width)
                    .ok_or_else(|| {
                        NotConstant::new(
                            format!("Shifting by {b} is more than the type's {width} bits"),
                            right_position,
                        )
                    })
            };
            let divide = |what: &str| {
                if b == zero {
                    Err(NotConstant::new(format!("{what} by zero"), right_position))
                } else {
                    Ok(())
                }
            };
            Ok(match operator {
                B::Add => ConstValue::Int(a + b),
                B::Sub => ConstValue::Int(a - b),
                B::Mul => ConstValue::Int(a * b),
                B::Div => {
                    divide("Division")?;
                    ConstValue::Int(a / b)
                }
                B::Mod => {
                    divide("Remainder")?;
                    ConstValue::Int(a % b)
                }
                B::Shl => ConstValue::Int(a << shift()?),
                B::Shr => ConstValue::Int(a >> shift()?),
                B::And => ConstValue::Int(a & b),
                B::Or => ConstValue::Int(a | b),
                B::Xor => ConstValue::Int(a ^ b),
                B::Eq => ConstValue::Bool(a == b),
                B::Neq => ConstValue::Bool(a != b),
                B::Lt => ConstValue::Bool(a < b),
                B::Gt => ConstValue::Bool(a > b),
                B::Le => ConstValue::Bool(a <= b),
                B::Ge => ConstValue::Bool(a >= b),
                B::LogicalAnd | B::LogicalOr => {
                    return Err(NotConstant::new("Expected bools", position));
                }
            })
        }
        _ => Err(NotConstant::new(
            "Can't combine an integer and a bool",
            position,
        )),
    }
}

//! Conditional compilation: `#if` blocks, the built-in `os` and `arch`
//! constants they usually test, and `-D` defines.

use std::sync::RwLock;

use num_bigint::BigInt;

use super::{
    CheckErrorKind, CheckedProgram, Checker, ConstValue, IntType, Symbol, Type, Variable,
    VariableInfo,
};
use crate::parser::{Block, CompileIfBranch, Expression, ExpressionKind, Location, Position};

/// The defines given with `-D`, which every file sees as constants.
static DEFINES: RwLock<Vec<(String, ConstValue)>> = RwLock::new(Vec::new());

/// Sets the defines every file checked from now on sees: `-D NAME` is
/// `true`, and `-D NAME=value` an integer or `bool`.
pub fn set_defines(defines: Vec<(String, ConstValue)>) {
    *DEFINES.write().expect("the defines aren't poisoned") = defines;
}

/// Reads `-D`'s `NAME` or `NAME=value`.
pub fn parse_define(define: &str) -> Result<(String, ConstValue), String> {
    let (name, value) = match define.split_once('=') {
        Some((name, value)) => (name, Some(value.trim())),
        None => (define, None),
    };
    let name = name.trim();
    let valid_name = name
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    if !valid_name {
        return Err(format!("`{name}` isn't a name that can be defined"));
    }
    let value = match value {
        None | Some("true") => ConstValue::Bool(true),
        Some("false") => ConstValue::Bool(false),
        Some(text) => {
            let (digits, radix) = match text.strip_prefix("0x").or(text.strip_prefix("0X")) {
                Some(hex) => (hex, 16),
                None => (text, 10),
            };
            let (negative, digits) = match digits.strip_prefix('-') {
                Some(digits) if radix == 10 => (true, digits),
                _ => (false, digits),
            };
            let value = BigInt::parse_bytes(digits.as_bytes(), radix)
                .filter(|_| !digits.is_empty())
                .ok_or_else(|| {
                    format!("`{name}` must be an integer, `true` or `false`, not `{text}`")
                })?;
            ConstValue::Int(if negative { -value } else { value })
        }
    };
    Ok((name.to_owned(), value))
}

/// The variant of `std::target::Os` this compiler builds for.
fn target_os() -> &'static str {
    if cfg!(target_os = "linux") {
        "Linux"
    } else if cfg!(target_os = "macos") {
        "MacOs"
    } else if cfg!(target_os = "windows") {
        "Windows"
    } else if cfg!(target_os = "freebsd") {
        "FreeBsd"
    } else {
        "Other"
    }
}

/// The variant of `std::target::Arch` this compiler builds for.
fn target_arch() -> &'static str {
    if cfg!(target_arch = "x86_64") {
        "X86_64"
    } else if cfg!(target_arch = "aarch64") {
        "Aarch64"
    } else {
        "Other"
    }
}

impl CheckedProgram {
    /// The block of a `#if` that's compiled, if any.
    pub fn chosen_block<'a>(
        &self,
        id: usize,
        branches: &'a [CompileIfBranch],
        otherwise: Option<&'a Block>,
    ) -> Option<&'a Block> {
        match self.chosen_branches.get(&id) {
            Some(&index) if index < branches.len() => Some(&branches[index].block),
            Some(&index) if index == branches.len() => otherwise,
            _ => None,
        }
    }

    /// `items` with each `#if` among them replaced by the declarations in
    /// its chosen block: what's compiled at the top level or in a namespace.
    pub fn active_items<'a>(&self, items: &'a [Expression]) -> Vec<&'a Expression> {
        let mut active = Vec::new();
        for item in items {
            match &item.kind {
                ExpressionKind::CompileIfExpression {
                    branches,
                    otherwise,
                } => {
                    if let Some(block) = self.chosen_block(item.id, branches, otherwise.as_ref()) {
                        active.extend(self.active_items(&block.body));
                        if let Some(result) = &block.result {
                            active.extend(self.active_items(std::slice::from_ref(result)));
                        }
                    }
                }
                _ => active.push(item),
            }
        }
        active
    }
}

impl Checker {
    /// Declares the built-in constants: `os` and `arch`, with the `Os` and
    /// `Arch` enums of `std::target` they're values of, and the defines.
    /// They're in the outermost scope, so the file's own names hide them.
    pub(super) fn declare_builtin_constants(&mut self) {
        let target = ["std".to_owned(), "target".to_owned()];
        let mut constants = Vec::new();
        for (enum_name, constant, variant) in
            [("Os", "os", target_os()), ("Arch", "arch", target_arch())]
        {
            let Some(Symbol::Enum(id)) = self
                .namespaces
                .get(&target[..])
                .and_then(|names| names.get(enum_name))
                .cloned()
            else {
                continue;
            };
            self.scopes[0].insert(enum_name.to_owned(), Symbol::Enum(id));
            let definition = &self.program.enums[id];
            let Some(index) = definition
                .variants
                .iter()
                .position(|(name, _)| name == variant)
            else {
                continue;
            };
            let value = ConstValue::Int(definition.discriminants[index].clone());
            constants.push((constant.to_owned(), Type::Enum(id), value));
        }
        let defines = DEFINES.read().expect("the defines aren't poisoned").clone();
        for (name, value) in defines {
            let ty = match &value {
                ConstValue::Bool(_) => Type::Bool,
                ConstValue::Int(value) => Type::Int(smallest_int(value)),
            };
            self.defines.insert(name.clone());
            constants.push((name, ty, value));
        }
        for (name, ty, value) in constants {
            let id = self.program.variables.len();
            self.program.variables.push(VariableInfo {
                name: name.clone(),
                path: Vec::new(),
                value: Some(value),
                position: Location {
                    start: Position { line: 0, col: 0 },
                    end: Position { line: 0, col: 0 },
                },
                ty: ty.clone(),
                constant: true,
                global: true,
                module: None,
                public: false,
                c_name: None,
            });
            let variable = Variable {
                id,
                ty,
                constant: true,
                depth: 0,
            };
            self.scopes[0].insert(name, Symbol::Variable(variable));
        }
    }

    /// The block of a `#if` that's compiled: the first branch whose
    /// condition is true, or the `#else` block. Conditions after the true
    /// one aren't checked. Decided once, the first time it's asked.
    pub(super) fn choose_block<'a>(
        &mut self,
        id: usize,
        branches: &'a [CompileIfBranch],
        otherwise: Option<&'a Block>,
    ) -> Option<&'a Block> {
        if !self.program.chosen_branches.contains_key(&id) {
            let mut chosen = branches.len();
            for (index, branch) in branches.iter().enumerate() {
                match self.constant_expression(&branch.condition) {
                    Some(ConstValue::Bool(true)) => {
                        chosen = index;
                        break;
                    }
                    Some(ConstValue::Bool(false)) => {}
                    Some(ConstValue::Int(_)) => {
                        let found = self
                            .program
                            .types
                            .get(&branch.condition.id)
                            .cloned()
                            .unwrap_or(Type::Unknown);
                        self.mismatch("bool", &found, branch.condition.position);
                        chosen = usize::MAX;
                        break;
                    }
                    // Not constant: reported, and nothing is compiled
                    None => {
                        chosen = usize::MAX;
                        break;
                    }
                }
            }
            self.program.chosen_branches.insert(id, chosen);
        }
        self.program.chosen_block(id, branches, otherwise)
    }

    /// `#if` inside a function: its chosen block, checked as a block.
    pub(super) fn check_compile_if(
        &mut self,
        id: usize,
        branches: &[CompileIfBranch],
        otherwise: Option<&Block>,
    ) -> Type {
        match self.choose_block(id, branches, otherwise) {
            Some(block) => self.check_block(block),
            None => Type::Void,
        }
    }

    /// `defined(NAME)`: whether `NAME` was given with `-D`. Returns `None`
    /// if the call isn't one, since `defined` is an ordinary name otherwise.
    pub(super) fn check_defined(
        &mut self,
        e: &Expression,
        callee: &Expression,
        args: &[Expression],
    ) -> Option<Type> {
        let ExpressionKind::IdentifierExpression { name } = &callee.kind else {
            return None;
        };
        if name != "defined" || self.lookup("defined").is_some() {
            return None;
        }
        let [argument] = args else {
            self.error(
                CheckErrorKind::NotConstantExpression("'defined' takes one name".to_owned()),
                e.position,
            );
            return Some(Type::Unknown);
        };
        let ExpressionKind::IdentifierExpression { name } = &argument.kind else {
            self.error(
                CheckErrorKind::NotConstantExpression("'defined' takes a name".to_owned()),
                argument.position,
            );
            return Some(Type::Unknown);
        };
        let defined = self.defines.contains(name);
        self.program
            .constant_values
            .insert(e.id, ConstValue::Bool(defined));
        Some(Type::Bool)
    }
}

/// The smallest of `s32`, `s64` and `u64` that holds `value`, for a define.
fn smallest_int(value: &BigInt) -> IntType {
    if i32::try_from(value).is_ok() {
        IntType::S32
    } else if i64::try_from(value).is_ok() {
        IntType::new(true, 64)
    } else {
        IntType::new(false, 64)
    }
}

use std::fmt;

use crate::error::GenericError;

pub type CheckError = GenericError<CheckErrorKind>;

/// How an enum variant carries its data, for explaining how to use it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VariantStyle {
    Unit,
    Tuple,
    Struct,
}

/// A construct that is only valid in certain places.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Construct {
    Return,
    Yield,
    Break,
    Continue,
    At,
}

#[derive(Debug, Clone, PartialEq)]
pub enum CheckErrorKind {
    UndefinedName(String),
    UnknownModule(String),
    /// The file of an imported module couldn't be loaded.
    ImportFailed {
        module: String,
        message: String,
    },
    /// An imported module failed to check, so what it exports may be
    /// incomplete.
    ModuleHasErrors(String),
    /// `import geo::helper` where `helper` isn't `pub`.
    NotPublic {
        module: String,
        name: String,
    },
    /// `pub` on something other than a top-level declaration.
    MisplacedPub,
    /// A `namespace` inside a function or block.
    MisplacedNamespace,
    /// An `import` inside a `namespace`.
    ImportInNamespace,
    /// `import std::io;`, where `std::io` is a namespace rather than an item.
    NamespaceImport(String),
    /// `extern "X"` for anything but `"C"`.
    UnknownAbi(String),
    /// `void` other than as `*void`.
    BareVoid,
    /// `countof` of something other than a `T[N]`.
    CountOfNeedsArray(String),
    /// `sizeof` or `alignof` of something without a size, like a call
    /// returning nothing.
    NoSize(String),
    /// `container` has no variant or member called `member`.
    UnknownMember {
        container: String,
        member: String,
    },
    /// `name::x` where `name` is neither an enum nor a module.
    NoMembers(String),
    NotAType(String),
    NotAValue(String),
    NotAStruct(String),
    NotAVariant(String),
    Redeclared(String),
    Duplicate {
        what: &'static str,
        name: String,
    },
    UnknownField {
        container: String,
        field: String,
    },
    MissingFields {
        container: String,
        fields: Vec<String>,
    },
    ArgumentCount {
        name: String,
        expected: usize,
        found: usize,
    },
    /// A tuple variant pattern with the wrong number of elements.
    FieldCount {
        name: String,
        expected: usize,
        found: usize,
    },
    /// A variant used in a way its fields don't allow, like calling a unit
    /// variant.
    VariantStyle {
        path: String,
        style: VariantStyle,
    },
    InvalidBackingType(String),
    Misplaced(Construct),
    TopLevelStatement,
    ConstantWithoutValue(String),
    AssignToConstant(String),
    InvalidAssignmentTarget,
    GeneratorReturnValue,
    MissingReturnValue {
        function: String,
        return_type: String,
    },
    UnexpectedReturnValue(String),
    FallthroughIntoBindings,
    TypeMismatch {
        expected: String,
        found: String,
        /// Both are numbers, so an `as` cast could convert between them.
        cast_hint: bool,
    },
    LiteralOutOfRange {
        value: String,
        expected: String,
    },
    /// A `?T` used where a `T` is wanted, without being checked against
    /// NULL first.
    MaybeNull {
        expected: String,
        found: String,
    },
    /// `NULL` where a `*T` or `T[?]` is wanted, which can't be NULL.
    NullForNonNull(String),
    /// `?T` where `T` isn't a pointer or `T[?]`.
    CannotBeOptional(String),
    /// A field of an `extern "C"` struct, or a parameter or result of an
    /// `extern "C"` function, of a type C can't use there.
    NotCCompatible {
        what: String,
        ty: String,
        reason: String,
    },
    /// An opaque `extern "C" struct` used other than through a pointer.
    OpaqueByValue(String),
    /// `reflect extern "C" struct Name;`: there's no value to put
    /// `_typeinfo` in.
    ReflectOpaque(String),
    /// A field named `_typeinfo` in a `reflect` struct, which has one already.
    TypeInfoField,
    /// Setting `_typeinfo`, which is set when a value is built.
    AssignTypeInfo,
    /// Reflection used without `std::reflection` in the standard library.
    NoReflection,
    /// `extern "C" let` inside a function.
    MisplacedExternGlobal,
    /// `extern "C" let x = ...`: C defines it, so it can't have a value.
    ExternWithValue(String),
    /// Dereferencing, indexing or stepping a `?T`, as in `*p` or `p.x`.
    MaybeNullUse {
        action: &'static str,
        found: String,
    },
    InvalidOperands {
        operator: &'static str,
        left: String,
        right: String,
    },
    InvalidOperand {
        operator: &'static str,
        operand: String,
    },
    InvalidCast {
        from: String,
        to: String,
    },
    NotCallable(String),
    NotIndexable(String),
    NotIterable(String),
    VariadicAsValue(String),
    CannotInfer(String),
    NoValue(String),
    MaybeUnassigned(String),
    /// A global without a value, so zeroed, whose type can't be NULL.
    GlobalNeedsValue {
        name: String,
        ty: String,
        /// Whether `?ty` could be written instead
        optional: bool,
    },
    /// A `for` loop over a generator variable inside a loop over the same
    /// one, which would free it while the outer loop still uses it.
    LoopedTwice {
        name: String,
        line: usize,
    },
    /// A generator variable read after a `for` loop over it freed it.
    UsedAfterLoop {
        name: String,
        line: usize,
    },
    Captured(String),
    AtNeedsType,
    MissingReturn {
        function: String,
        return_type: String,
    },
    PatternMismatch {
        path: String,
        subject: String,
    },
    InvalidVariadicArgument(String),
    NotConstant,
    /// Something that must be a constant expression isn't; the reason says
    /// which part.
    NotConstantExpression(String),
    /// An array size that's negative or too big.
    InvalidArraySize(String),
    /// A constant, or a type measured in one, whose value needs itself.
    DependsOnItself(String),
    /// A `const fn` taking or returning something that isn't an integer,
    /// `bool` or field-less enum.
    ConstFunctionType {
        function: String,
        ty: String,
    },
    /// A `const fn` calling a function that isn't one.
    ConstFunctionCall {
        function: String,
        callee: String,
    },
    /// A `static_assert` whose condition is false, with its message or the
    /// condition as written.
    StaticAssertFailed(String),
    /// A constant pattern matched against a value that can't be compared,
    /// like an array.
    UnmatchableValue(String),
}

fn plural(count: usize, word: &str) -> String {
    if count == 1 {
        format!("{count} {word}")
    } else {
        format!("{count} {word}s")
    }
}

impl fmt::Display for CheckErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UndefinedName(name) => write!(f, "Undefined name '{name}'"),
            Self::UnknownModule(name) => write!(
                f,
                "Unknown module '{name}': there's no file '{}.pk' next to this one",
                name.replace("::", "/")
            ),
            Self::ImportFailed { module, message } => {
                write!(f, "Could not import '{module}': {message}")
            }
            Self::ModuleHasErrors(module) => write!(f, "Module '{module}' has errors"),
            Self::NotPublic { module, name } => write!(
                f,
                "'{name}' in '{module}' isn't public; declare it with 'pub' to import it"
            ),
            Self::MisplacedPub => f.write_str("'pub' is only allowed on top-level declarations"),
            Self::MisplacedNamespace => f.write_str(
                "'namespace' is only allowed at the top level or inside another namespace",
            ),
            Self::ImportInNamespace => {
                f.write_str("'import' is only allowed outside of namespaces")
            }
            Self::NamespaceImport(namespace) => write!(
                f,
                "'{namespace}' is a namespace; use its items as '{namespace}::name', or import them with 'import {namespace}::*'"
            ),
            Self::UnknownAbi(abi) => {
                write!(f, "Unknown ABI \"{abi}\"; only extern \"C\" is supported")
            }
            Self::BareVoid => f.write_str("'void' can only be pointed to, as '*void'"),
            Self::CountOfNeedsArray(ty) => write!(
                f,
                "'countof' needs an array of known size like 'u8[64]', but this is '{ty}'"
            ),
            Self::NoSize(ty) => write!(f, "'{ty}' has no size"),
            Self::UnknownMember { container, member } => {
                write!(f, "'{container}' has no member '{member}'")
            }
            Self::NoMembers(name) => write!(f, "'{name}' is not an enum or module"),
            Self::NotAType(name) => write!(f, "'{name}' is not a type"),
            Self::NotAValue(name) => write!(f, "'{name}' is a type, not a value"),
            Self::NotAStruct(name) => write!(f, "'{name}' is not a struct"),
            Self::NotAVariant(name) => write!(f, "'{name}' is not an enum variant"),
            Self::Redeclared(name) => write!(f, "'{name}' is already declared in this scope"),
            Self::Duplicate { what, name } => write!(f, "Duplicate {what} '{name}'"),
            Self::UnknownField { container, field } => {
                write!(f, "'{container}' has no field '{field}'")
            }
            Self::MissingFields { container, fields } => {
                write!(f, "Missing fields in '{container}': {}", fields.join(", "))
            }
            Self::ArgumentCount {
                name,
                expected,
                found,
            } => write!(
                f,
                "'{name}' takes {}, but {} given",
                plural(*expected, "argument"),
                if *found == 1 {
                    "1 was".to_owned()
                } else {
                    format!("{found} were")
                }
            ),
            Self::FieldCount {
                name,
                expected,
                found,
            } => write!(
                f,
                "'{name}' has {}, but the pattern has {found}",
                plural(*expected, "field")
            ),
            Self::VariantStyle { path, style } => match style {
                VariantStyle::Unit => write!(f, "'{path}' has no fields: write '{path}'"),
                VariantStyle::Tuple => {
                    write!(f, "'{path}' has positional fields: write '{path}(...)'")
                }
                VariantStyle::Struct => {
                    write!(f, "'{path}' has named fields: write '{path} {{ ... }}'")
                }
            },
            Self::InvalidBackingType(name) => write!(
                f,
                "Enum backing type must be an integer type, not '{name}'"
            ),
            Self::Misplaced(construct) => f.write_str(match construct {
                Construct::Return => "'return' outside of a function",
                Construct::Yield => "'yield' outside of a generator (a function returning 'iter T')",
                Construct::Break => "'break' outside of a loop, 'do' or 'switch'",
                Construct::Continue => "'continue' outside of a loop",
                Construct::At => "'@' outside of a 'let' initializer",
            }),
            Self::TopLevelStatement => f.write_str(
                "Only declarations (import, namespace, fn, struct, enum, let, const) are allowed at the top level",
            ),
            Self::ConstantWithoutValue(name) => write!(f, "Constant '{name}' needs a value"),
            Self::AssignToConstant(name) => write!(f, "Cannot assign to constant '{name}'"),
            Self::InvalidAssignmentTarget => f.write_str("Invalid assignment target"),
            Self::GeneratorReturnValue => f.write_str(
                "Generators finish with a bare 'return'; use 'yield' to produce values",
            ),
            Self::MissingReturnValue {
                function,
                return_type,
            } => write!(
                f,
                "Missing return value: '{function}' returns '{return_type}'"
            ),
            Self::UnexpectedReturnValue(function) => write!(
                f,
                "'{function}' has no return type, so 'return' cannot take a value"
            ),
            Self::FallthroughIntoBindings => f.write_str(
                "The previous case falls through into this one, but this case binds names; end the previous case with 'break' or 'return'",
            ),
            Self::TypeMismatch {
                expected,
                found,
                cast_hint,
            } => {
                write!(f, "Expected '{expected}', found '{found}'")?;
                if *cast_hint {
                    write!(f, "; use 'as {expected}' to convert")?;
                }
                Ok(())
            }
            Self::LiteralOutOfRange { value, expected } => {
                write!(f, "{value} does not fit in '{expected}'")
            }
            Self::MaybeNull { expected, found } => write!(
                f,
                "Expected '{expected}', found '{found}', which may be NULL; check it with '!= NULL' first, or use 'as {expected}' if it can't be"
            ),
            Self::NullForNonNull(expected) => write!(
                f,
                "'{expected}' cannot be NULL; write '?{expected}' for one that may be"
            ),
            Self::NotCCompatible { what, ty, reason } => {
                write!(f, "{what} can't be '{ty}' in C: {reason}")
            }
            Self::MisplacedExternGlobal => f.write_str(
                "'extern \"C\" let' declares a global that C defines, so it must be outside any function",
            ),
            Self::ExternWithValue(name) => write!(
                f,
                "'{name}' is defined by C, so it can't be given a value here"
            ),
            Self::ReflectOpaque(name) => write!(
                f,
                "'{name}' is opaque, so it can't be 'reflect': it has no values to hold '_typeinfo'"
            ),
            Self::TypeInfoField => f.write_str(
                "A 'reflect' struct starts with a '_typeinfo' field of its own, so no other field can be named that",
            ),
            Self::AssignTypeInfo => f.write_str(
                "'_typeinfo' is set when a value is built, and can't be assigned or given",
            ),
            Self::NoReflection => f.write_str(
                "Reflection needs 'std::reflection', which the standard library doesn't have",
            ),
            Self::OpaqueByValue(name) => write!(
                f,
                "'{name}' is opaque, so its size isn't known; use it through a pointer like '*{name}'"
            ),
            Self::CannotBeOptional(found) => write!(
                f,
                "'{found}' cannot be optional; only pointers and 'T[?]' can be NULL"
            ),
            Self::MaybeNullUse { action, found } => write!(
                f,
                "Cannot {action} '{found}', which may be NULL; check it with '!= NULL' first"
            ),
            Self::InvalidOperands {
                operator,
                left,
                right,
            } => write!(f, "Cannot apply '{operator}' to '{left}' and '{right}'"),
            Self::InvalidOperand { operator, operand } => {
                write!(f, "Cannot apply '{operator}' to '{operand}'")
            }
            Self::InvalidCast { from, to } => write!(f, "Cannot cast '{from}' to '{to}'"),
            Self::NotCallable(found) => write!(f, "Cannot call a value of type '{found}'"),
            Self::NotIndexable(found) => write!(f, "Cannot index into '{found}'"),
            Self::NotIterable(found) => write!(
                f,
                "Cannot loop over '{found}'; 'for' needs an iterator ('iter T')"
            ),
            Self::VariadicAsValue(name) => write!(
                f,
                "Function '{name}' takes extra arguments ('...'), so it cannot be used as a value; call it instead"
            ),
            Self::CannotInfer(name) => write!(
                f,
                "Cannot infer a type for '{name}'; give it a type or a value"
            ),
            Self::NoValue(name) => write!(f, "The value given to '{name}' has no type"),
            Self::MaybeUnassigned(name) => {
                write!(f, "'{name}' may be used before it has been assigned")
            }
            Self::GlobalNeedsValue { name, ty, optional: true } => write!(
                f,
                "Global '{name}' needs a value: globals without one start out zeroed, and a \
                 '{ty}' can't be NULL; give it one, or make it a '?{ty}'"
            ),
            Self::GlobalNeedsValue { name, ty, optional: false } => write!(
                f,
                "Global '{name}' needs a value: globals without one start out zeroed, and a \
                 '{ty}' holds a pointer that can't be NULL"
            ),
            Self::LoopedTwice { name, line } => write!(
                f,
                "'{name}' is already being looped over by the 'for' loop on line {line}; this \
                 loop would free it while that one still uses it"
            ),
            Self::UsedAfterLoop { name, line } => write!(
                f,
                "'{name}' may have been freed by the 'for' loop over it on line {line}, which \
                 frees the generator when it ends; assign '{name}' a new one before using it again"
            ),
            Self::Captured(name) => write!(
                f,
                "'{name}' belongs to an enclosing function; functions cannot capture variables"
            ),
            Self::AtNeedsType => f.write_str("'@' needs its 'let' to declare a type"),
            Self::MissingReturn {
                function,
                return_type,
            } => write!(
                f,
                "'{function}' must return '{return_type}' on every path"
            ),
            Self::NotConstant => f.write_str("Enum values must be constant integers"),
            Self::NotConstantExpression(reason) => {
                write!(f, "Expected a constant expression: {reason}")
            }
            Self::InvalidArraySize(size) => write!(f, "Invalid array size {size}"),
            Self::DependsOnItself(name) => write!(f, "'{name}' depends on its own value"),
            Self::StaticAssertFailed(message) => write!(f, "Static assertion failed: {message}"),
            Self::ConstFunctionType { function, ty } => write!(
                f,
                "'{function}' is a const fn, so it can only take and return integers, bools \
                 and enums without data, not '{ty}'"
            ),
            Self::ConstFunctionCall { function, callee } => write!(
                f,
                "'{function}' is a const fn, so it can't call '{callee}', which isn't one"
            ),
            Self::InvalidVariadicArgument(found) => {
                write!(f, "Cannot pass a '{found}' as an extra argument to a C function")
            }
            Self::UnmatchableValue(found) => {
                write!(f, "Values of type '{found}' cannot be matched against constants")
            }
            Self::PatternMismatch { path, subject } => write!(
                f,
                "'{path}' cannot match a value of type '{subject}'"
            ),
        }
    }
}

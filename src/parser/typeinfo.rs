use std::fmt;

use serde::Serialize;

use super::expression::Expression;

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind")]
pub enum TypeInfo {
    /// `s32`, `types::Foo`
    NamedType { name: String },
    /// `*T`
    PointerType { pointee: Box<TypeInfo> },
    /// `?T`: a `*T` or `T[?]` that may be NULL. Like `iter`, it takes the
    /// whole type to its right, so `?u8[?]` is an optional `u8[?]`.
    OptionalType { inner: Box<TypeInfo> },
    /// `&T`
    ReferenceType { referent: Box<TypeInfo> },
    /// `iter T`: what a generator returns. It takes the whole type to its
    /// right, so `iter u8[4]` yields arrays.
    IteratorType { item: Box<TypeInfo> },
    /// `fn(A, B) -> R`: a pointer to a function. Like `iter`, its result is
    /// the whole type to the right of `->`.
    FunctionType {
        params: Vec<TypeInfo>,
        result: Option<Box<TypeInfo>>,
    },
    /// `T[N]`, `T[?]`, optionally followed by an initializer: `u8[0x40]{0}`.
    /// A size that isn't a number, like `u8[LIMIT * 2]`, is a constant
    /// expression in `size_expression`, and `size` is what the checker
    /// finds it to be.
    ArrayType {
        element: Box<TypeInfo>,
        size: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        size_expression: Option<SizeExpression>,
        initializer: Option<Box<Expression>>,
    },
}

/// An array size written as a constant expression, like `LIMIT * 2`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SizeExpression {
    pub value: Box<Expression>,
    /// As written, for showing the type
    pub text: String,
}

impl fmt::Display for TypeInfo {
    /// Formats the type as written in source, without any array initializer.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NamedType { name } => f.write_str(name),
            Self::PointerType { pointee } => write!(f, "*{pointee}"),
            Self::OptionalType { inner } => write!(f, "?{inner}"),
            Self::ReferenceType { referent } => write!(f, "&{referent}"),
            Self::IteratorType { item } => write!(f, "iter {item}"),
            Self::FunctionType { params, result } => {
                let params: Vec<_> = params.iter().map(Self::to_string).collect();
                write!(f, "fn({})", params.join(", "))?;
                match result {
                    Some(result) => write!(f, " -> {result}"),
                    None => Ok(()),
                }
            }
            Self::ArrayType { .. } => {
                // Dimensions are written outermost first: `u8[4][8]`
                let mut dimensions = String::new();
                let mut element = self;
                while let Self::ArrayType {
                    element: inner,
                    size,
                    size_expression,
                    ..
                } = element
                {
                    match (size_expression, size) {
                        (Some(expression), _) => {
                            dimensions.push_str(&format!("[{}]", expression.text));
                        }
                        (None, Some(size)) => dimensions.push_str(&format!("[{size}]")),
                        (None, None) => dimensions.push_str("[?]"),
                    }
                    element = inner;
                }
                // `(?*u8)[4]` is an array of optional pointers
                match element {
                    Self::OptionalType { .. }
                    | Self::IteratorType { .. }
                    | Self::FunctionType { .. } => {
                        write!(f, "({element}){dimensions}")
                    }
                    _ => write!(f, "{element}{dimensions}"),
                }
            }
        }
    }
}

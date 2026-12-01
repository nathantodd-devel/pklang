//! Symbol names, in pklang's own scheme. Every symbol starts with `_P`:
//!
//! | Symbol | Form | Example |
//! |---|---|---|
//! | global | `_P<path>` | `_P3geo5count` is `geo::count` |
//! | function | `_P<path>F<parameter types>` | `_P3geo3addFL5PointES_` is `geo::add(geo::Point, geo::Point)` |
//! | type information | `_PT<type>` | `_PTN3geo5PointE` is `typeinfo(geo::Point)` |
//! | startup function | `_PI<module>` | `_PI3geo` sets `geo`'s globals |
//!
//! A path is its segments, each its length then its text: the module (the
//! file's name), the enclosing namespaces and functions, then the name. It
//! ends at the first character that isn't a digit. A segment like `$2` tells
//! apart same-named items in sibling blocks; `$` can't appear in identifiers,
//! so it can't collide with a user's name.
//!
//! Types are written prefix-first:
//!
//! - `h` `t` `j` `y` `m` are `u8` `u16` `u32` `u64` `usize`; `a` `s` `i` `x`
//!   are `s8` `s16` `s32` `s64`; `f` `d` `b` `v` `z` are `f32` `f64` `bool`
//!   `void` `any`
//! - `P` is `*T`, `R` is `&T`, `O` is `?T`, `U` is `T[?]`, `A<N>_` is
//!   `T[N]` and `I` is `iter T`
//! - `L<segments>E` is a struct or enum declared in the symbol's own module,
//!   which is left out; `N<segments>E` is one with its module
//! - `S_`, `S0_`, `S1_`… repeat the first, second, third… struct or enum
//!   already written in the same symbol
//!
//! [`demangle`] turns a symbol back into how it reads in source, and
//! `pkfilt` does it on the command line.

use crate::checker::{CheckedProgram, IntType, Type};

/// `<length><text>`.
fn segment(text: &str) -> String {
    format!("{}{text}", text.len())
}

/// The module name used as the first segment: the file stem, with anything
/// that can't appear in an identifier replaced by `_`.
pub fn module_name(file: Option<&str>) -> String {
    let stem = file
        .and_then(|file| std::path::Path::new(file).file_stem())
        .and_then(|stem| stem.to_str())
        .unwrap_or("main");
    let name: String = stem
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if name.is_empty() {
        "main".to_owned()
    } else {
        name
    }
}

/// The segments of an item at `path` in `module`.
fn path_code(module: &str, path: &[String], name: &str) -> String {
    let mut text = segment(module);
    for part in path {
        text.push_str(&segment(part));
    }
    text.push_str(&segment(name));
    text
}

fn int_code(int: IntType) -> char {
    if int.pointer_sized {
        return 'm';
    }
    match (int.signed, int.bits) {
        (false, 8) => 'h',
        (true, 8) => 'a',
        (false, 16) => 't',
        (true, 16) => 's',
        (false, 32) => 'j',
        (true, 32) => 'i',
        (false, _) => 'y',
        (true, _) => 'x',
    }
}

/// Writes the types of one symbol, remembering the structs and enums written
/// so later mentions can refer back to them.
struct TypeWriter<'a> {
    /// The symbol's module, whose structs and enums are written without it.
    /// `None` writes every module out, for names that must read the same in
    /// any module.
    module: Option<&'a str>,
    /// Structs and enums declared in this file are in `here`.
    here: &'a str,
    program: &'a CheckedProgram,
    named: Vec<(String, Vec<String>)>,
}

impl<'a> TypeWriter<'a> {
    fn new(module: Option<&'a str>, here: &'a str, program: &'a CheckedProgram) -> Self {
        Self {
            module,
            here,
            program,
            named: Vec::new(),
        }
    }

    fn code(&mut self, ty: &Type) -> String {
        match ty {
            Type::Int(int) => int_code(*int).to_string(),
            Type::UntypedInt(_) => "i".to_owned(),
            Type::Float(32) => "f".to_owned(),
            Type::Float(_) | Type::UntypedFloat => "d".to_owned(),
            Type::Bool => "b".to_owned(),
            Type::Any => "z".to_owned(),
            Type::Void | Type::Never | Type::Unknown => "v".to_owned(),
            Type::Pointer(inner) => format!("P{}", self.code(inner)),
            Type::Reference(inner) => format!("R{}", self.code(inner)),
            Type::Optional(inner) => format!("O{}", self.code(inner)),
            Type::Iterator(item) => format!("I{}", self.code(item)),
            Type::Function { params, result } => {
                let mut text = String::from("F");
                for param in params {
                    text.push_str(&self.code(param));
                }
                text.push('E');
                text.push_str(&self.code(result));
                text
            }
            Type::Array {
                element,
                size: None,
            } => format!("U{}", self.code(element)),
            Type::Array {
                element,
                size: Some(size),
            } => format!("A{size}_{}", self.code(element)),
            Type::Struct(id) => {
                let definition = &self.program.structs[*id];
                self.named_code(&definition.module, &definition.path, &definition.name)
            }
            Type::Enum(id) => {
                let definition = &self.program.enums[*id];
                self.named_code(&definition.module, &definition.path, &definition.name)
            }
        }
    }

    fn named_code(&mut self, module: &Option<String>, path: &[String], name: &str) -> String {
        let module = module.as_deref().unwrap_or(self.here).to_owned();
        let mut segments = path.to_vec();
        segments.push(name.to_owned());

        if let Some(index) = self
            .named
            .iter()
            .position(|(other_module, other)| *other_module == module && *other == segments)
        {
            return substitution(index);
        }

        let local = self.module == Some(module.as_str());
        let mut text = String::from(if local { "L" } else { "N" });
        if !local {
            text.push_str(&segment(&module));
        }
        for part in &segments {
            text.push_str(&segment(part));
        }
        text.push('E');
        self.named.push((module, segments));
        text
    }
}

/// `S_` for the first struct or enum written, then `S0_`, `S1_`…
fn substitution(index: usize) -> String {
    match index {
        0 => "S_".to_owned(),
        index => format!("S{}_", index - 1),
    }
}

/// The name of a function. `module` is the module it's declared in, and
/// structs and enums without a module of their own are in it.
pub fn function(
    module: &str,
    path: &[String],
    name: &str,
    params: &[Type],
    program: &CheckedProgram,
) -> String {
    let mut text = format!("_P{}F", path_code(module, path, name));
    let mut writer = TypeWriter::new(Some(module), module, program);
    for param in params {
        text.push_str(&writer.code(param));
    }
    text
}

pub fn global(module: &str, path: &[String], name: &str) -> String {
    format!("_P{}", path_code(module, path, name))
}

/// The function run before `main` to set globals whose values aren't
/// constants.
pub fn initializer(module: &str) -> String {
    format!("_PI{}", segment(module))
}

/// The global holding the `std::reflection::TypeInfo` of `ty`. Every module
/// names a type the same, so the linker can merge their copies. Structs and
/// enums without a module of their own are in `module`.
pub fn type_info(ty: &Type, module: &str, program: &CheckedProgram) -> String {
    format!("_PT{}", TypeWriter::new(None, module, program).code(ty))
}

/// The readable name of a struct or enum's LLVM type, like `geo::Point`.
/// Types aren't linker symbols, so they needn't be mangled.
pub fn type_name(module: &str, path: &[String], name: &str) -> String {
    let mut segments = vec![module];
    segments.extend(path.iter().map(String::as_str));
    segments.push(name);
    segments.join("::")
}

// -----------------------------------------------------------------------------
// Demangling
// -----------------------------------------------------------------------------

/// A type read back from a symbol.
enum Demangled {
    Name(String),
    Pointer(Box<Demangled>),
    Reference(Box<Demangled>),
    Optional(Box<Demangled>),
    Iterator(Box<Demangled>),
    /// `fn(A, B) -> R`, or `fn(A, B)` if it returns `void`.
    Function(Vec<Demangled>, Box<Demangled>),
    /// `T[N]`, or `T[?]` without a size.
    Array(Box<Demangled>, Option<u64>),
}

impl Demangled {
    /// As written in source: `*(u8[4])` is a pointer to an array, `*u8[4]`
    /// an array of pointers.
    fn source(&self) -> String {
        match self {
            Self::Name(name) => name.clone(),
            Self::Pointer(inner) => format!("*{}", inner.operand()),
            Self::Reference(inner) => format!("&{}", inner.operand()),
            // These take the whole type to their right
            Self::Optional(inner) => format!("?{}", inner.source()),
            Self::Iterator(inner) => format!("iter {}", inner.source()),
            Self::Function(params, result) => {
                let params: Vec<_> = params.iter().map(Self::source).collect();
                let params = params.join(", ");
                match result.source().as_str() {
                    "void" => format!("fn({params})"),
                    result => format!("fn({params}) -> {result}"),
                }
            }
            Self::Array(..) => {
                let mut dimensions = String::new();
                let mut element = self;
                while let Self::Array(inner, size) = element {
                    match size {
                        Some(size) => dimensions.push_str(&format!("[{size}]")),
                        None => dimensions.push_str("[?]"),
                    }
                    element = inner;
                }
                match element {
                    Self::Optional(_) | Self::Iterator(_) | Self::Function(..) => {
                        format!("({}){dimensions}", element.source())
                    }
                    _ => format!("{}{dimensions}", element.source()),
                }
            }
        }
    }

    fn operand(&self) -> String {
        match self {
            Self::Array(..) => format!("({})", self.source()),
            _ => self.source(),
        }
    }
}

struct Reader<'a> {
    text: &'a [u8],
    position: usize,
    /// The module of the symbol, for `L` types.
    module: Option<String>,
    named: Vec<String>,
}

impl Reader<'_> {
    fn peek(&self) -> Option<u8> {
        self.text.get(self.position).copied()
    }

    fn eat(&mut self, byte: u8) -> bool {
        let found = self.peek() == Some(byte);
        if found {
            self.position += 1;
        }
        found
    }

    fn number(&mut self) -> Option<u64> {
        let start = self.position;
        while self.peek().is_some_and(|byte| byte.is_ascii_digit()) {
            self.position += 1;
        }
        std::str::from_utf8(&self.text[start..self.position])
            .ok()?
            .parse()
            .ok()
    }

    fn segment(&mut self) -> Option<String> {
        let length = usize::try_from(self.number()?).ok()?;
        let end = self.position.checked_add(length)?;
        let text = std::str::from_utf8(self.text.get(self.position..end)?).ok()?;
        self.position = end;
        Some(text.to_owned())
    }

    /// Segments until the first character that isn't a digit.
    fn segments(&mut self) -> Option<Vec<String>> {
        let mut segments = Vec::new();
        while self.peek().is_some_and(|byte| byte.is_ascii_digit()) {
            segments.push(self.segment()?);
        }
        (!segments.is_empty()).then_some(segments)
    }

    fn named(&mut self, local: bool) -> Option<Demangled> {
        let mut segments = Vec::new();
        if local {
            segments.extend(self.module.clone());
        }
        segments.extend(self.segments()?);
        if !self.eat(b'E') {
            return None;
        }
        let name = segments.join("::");
        self.named.push(name.clone());
        Some(Demangled::Name(name))
    }

    fn ty(&mut self) -> Option<Demangled> {
        let code = self.peek()?;
        self.position += 1;
        let name = |name: &str| Some(Demangled::Name(name.to_owned()));
        match code {
            b'h' => name("u8"),
            b't' => name("u16"),
            b'j' => name("u32"),
            b'y' => name("u64"),
            b'm' => name("usize"),
            b'a' => name("s8"),
            b's' => name("s16"),
            b'i' => name("s32"),
            b'x' => name("s64"),
            b'f' => name("f32"),
            b'd' => name("f64"),
            b'b' => name("bool"),
            b'v' => name("void"),
            b'z' => name("any"),
            b'P' => Some(Demangled::Pointer(Box::new(self.ty()?))),
            b'R' => Some(Demangled::Reference(Box::new(self.ty()?))),
            b'O' => Some(Demangled::Optional(Box::new(self.ty()?))),
            b'I' => Some(Demangled::Iterator(Box::new(self.ty()?))),
            b'F' => {
                let mut params = Vec::new();
                while !self.eat(b'E') {
                    params.push(self.ty()?);
                }
                Some(Demangled::Function(params, Box::new(self.ty()?)))
            }
            b'U' => Some(Demangled::Array(Box::new(self.ty()?), None)),
            b'A' => {
                let size = self.number()?;
                if !self.eat(b'_') {
                    return None;
                }
                Some(Demangled::Array(Box::new(self.ty()?), Some(size)))
            }
            b'L' => self.named(true),
            b'N' => self.named(false),
            b'S' => {
                let index = if self.eat(b'_') {
                    0
                } else {
                    let index = usize::try_from(self.number()?).ok()? + 1;
                    if !self.eat(b'_') {
                        return None;
                    }
                    index
                };
                self.named.get(index).cloned().map(Demangled::Name)
            }
            _ => None,
        }
    }
}

/// How symbol `symbol` reads in source, like `geo::add(geo::Point, s32)`, or
/// `None` if it isn't one of pklang's. A suffix LLVM adds, like a
/// generator's `.resume`, is kept in brackets.
pub fn demangle(symbol: &str) -> Option<String> {
    let rest = symbol.strip_prefix("_P")?;
    let (body, suffix) = match rest.find('.') {
        Some(dot) => (&rest[..dot], Some(&rest[dot..])),
        None => (rest, None),
    };
    let mut reader = Reader {
        text: body.as_bytes(),
        position: 0,
        module: None,
        named: Vec::new(),
    };

    let mut text = if reader.eat(b'T') {
        format!("typeinfo({})", reader.ty()?.source())
    } else if reader.eat(b'I') {
        format!("{}::$init()", reader.segment()?)
    } else {
        let path = reader.segments()?;
        reader.module = path.first().cloned();
        let name = path.join("::");
        if reader.eat(b'F') {
            let mut params = Vec::new();
            while reader.peek().is_some() {
                params.push(reader.ty()?.source());
            }
            format!("{name}({})", params.join(", "))
        } else {
            name
        }
    };
    if reader.position != body.len() {
        return None;
    }
    if let Some(suffix) = suffix {
        text.push_str(&format!(" [{suffix}]"));
    }
    Some(text)
}

/// `text` with every pklang symbol in it demangled, as `c++filt` does for
/// C++: the words starting with `_P` that are symbols.
pub fn demangle_text(text: &str) -> String {
    let symbol_char = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '$' | '.');
    let mut result = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("_P") {
        // Only at the start of a word
        let at_word_start = rest[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !symbol_char(c));
        let end = rest[start..]
            .find(|c: char| !symbol_char(c))
            .map_or(rest.len(), |end| start + end);
        result.push_str(&rest[..start]);
        let word = &rest[start..end];
        match demangle(word).filter(|_| at_word_start) {
            Some(demangled) => result.push_str(&demangled),
            None => result.push_str(word),
        }
        rest = &rest[end..];
    }
    result.push_str(rest);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checker::{EnumDef, StructDef};

    fn program() -> CheckedProgram {
        let mut program = CheckedProgram::default();
        let start = crate::parser::Position { line: 0, col: 0 };
        let position = crate::parser::Location { start, end: start };
        // `geo::outer::Point`, declared in the file being compiled
        program.structs.push(StructDef {
            name: "Point".to_owned(),
            path: vec!["outer".to_owned()],
            module: None,
            position,
            fields: Vec::new(),
            extern_c: false,
            opaque: false,
            reflected: false,
        });
        // `shapes::Shape`, imported
        program.enums.push(EnumDef {
            name: "Shape".to_owned(),
            path: Vec::new(),
            module: Some("shapes".to_owned()),
            position,
            backing_type: None,
            variants: Vec::new(),
            discriminants: Vec::new(),
            reflected: false,
        });
        program
    }

    fn int(signed: bool, bits: u8) -> Type {
        Type::Int(IntType::new(signed, bits))
    }

    fn byte() -> Box<Type> {
        Box::new(int(false, 8))
    }

    fn params(types: &[Type]) -> String {
        function("geo", &[], "f", types, &program())
    }

    #[test]
    fn scalar_codes() {
        let types = [
            int(false, 8),
            int(true, 8),
            int(false, 16),
            int(true, 16),
            int(false, 32),
            int(true, 32),
            int(false, 64),
            int(true, 64),
            Type::Int(IntType::USIZE),
            Type::Bool,
            Type::Float(32),
            Type::Float(64),
        ];
        assert_eq!(params(&types), "_P3geo1fFhatsjiyxmbfd");
        assert_eq!(params(&[]), "_P3geo1fF");
    }

    #[test]
    fn compound_codes() {
        let types = [
            Type::Pointer(byte()),
            Type::Reference(byte()),
            Type::Optional(Box::new(Type::Pointer(byte()))),
            Type::Array {
                element: byte(),
                size: None,
            },
            Type::Array {
                element: byte(),
                size: Some(4),
            },
            Type::Iterator(byte()),
            Type::Pointer(Box::new(Type::Any)),
        ];
        assert_eq!(params(&types), "_P3geo1fFPhRhOPhUhA4_hIhPz");
    }

    #[test]
    fn named_types_are_local_or_repeated() {
        let point = Type::Struct(0);
        let shape = Type::Enum(0);
        assert_eq!(
            params(&[
                point.clone(),
                Type::Pointer(Box::new(point.clone())),
                shape.clone(),
                shape.clone()
            ]),
            "_P3geo1fFL5outer5PointEPS_N6shapes5ShapeES0_"
        );
        // Type information names every module, to read the same anywhere
        assert_eq!(
            type_info(&point, "geo", &program()),
            "_PTN3geo5outer5PointE"
        );
        assert_eq!(
            type_info(
                &Type::Optional(Box::new(Type::Pointer(Box::new(shape)))),
                "geo",
                &program()
            ),
            "_PTOPN6shapes5ShapeE"
        );
    }

    #[test]
    fn item_names() {
        let program = CheckedProgram::default();
        assert_eq!(
            function("geo", &[], "origin", &[], &program),
            "_P3geo6originF"
        );
        assert_eq!(
            function(
                "geo",
                &["f".to_owned(), "$2".to_owned()],
                "g",
                &[Type::Bool],
                &program
            ),
            "_P3geo1f2$21gFb"
        );
        assert_eq!(global("geo", &[], "counter"), "_P3geo7counter");
        assert_eq!(
            global("geo", &["std".to_owned()], "counter"),
            "_P3geo3std7counter"
        );
        assert_eq!(initializer("geo"), "_PI3geo");
        assert_eq!(
            type_name("geo", &["f".to_owned()], "Point"),
            "geo::f::Point"
        );
        assert_eq!(module_name(Some("dir/my-prog.pk")), "my_prog");
        assert_eq!(module_name(None), "main");
    }

    #[test]
    fn symbols_demangle() {
        let cases = [
            ("_P3geo7counter", "geo::counter"),
            ("_P3geo6originF", "geo::origin()"),
            ("_P3geo1f2$21gFb", "geo::f::$2::g(bool)"),
            (
                "_P3geo1fFL5outer5PointEPS_N6shapes5ShapeES0_",
                "geo::f(geo::outer::Point, *geo::outer::Point, shapes::Shape, shapes::Shape)",
            ),
            (
                "_P3geo1fFPhRhOPhUhA4_hIhPz",
                "geo::f(*u8, &u8, ?*u8, u8[?], u8[4], iter u8, *any)",
            ),
            ("_P3geo1fFPA4_hUOPh", "geo::f(*(u8[4]), (?*u8)[?])"),
            ("_PTN3geo5PointE", "typeinfo(geo::Point)"),
            ("_PTN3geo5PointE.struct", "typeinfo(geo::Point) [.struct]"),
            (
                "_P9iterators5rangeFii.resume",
                "iterators::range(s32, s32) [.resume]",
            ),
            ("_PI3geo", "geo::$init()"),
        ];
        for (symbol, expected) in cases {
            assert_eq!(demangle(symbol).as_deref(), Some(expected), "{symbol}");
        }
        for not_ours in ["main", "_ZN3geo1fEv", "_P", "_P3ge", "_P3geo1fFQ", "_PTL"] {
            assert_eq!(demangle(not_ours), None, "{not_ours}");
        }
    }

    #[test]
    fn text_is_demangled_in_place() {
        assert_eq!(
            demangle_text("call @_P3geo6originF() and _P3geo1fFi, not x_P3geo1fFi or _Pfoo"),
            "call @geo::origin()() and geo::f(s32), not x_P3geo1fFi or _Pfoo"
        );
    }
}

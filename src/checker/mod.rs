//! Semantic checks after parsing: every name refers to something that exists,
//! every expression has a valid type, variables are assigned before they're
//! read, and constructs like `break` and `yield` only appear where they make
//! sense.

mod builtins;
mod conditional;
mod constant;
mod errors;
mod imports;
mod types;

/// The members of a built-in module, like `std`, for editor completion.
pub fn module_members(name: &str) -> Option<Vec<&'static str>> {
    builtins::module(name).map(builtins::Module::members)
}

/// Whether `name` is a built-in type, like `u8`.
pub fn is_primitive(name: &str) -> bool {
    builtins::PRIMITIVES.contains(&name)
}
pub use conditional::{parse_define, set_defines};
pub use constant::ConstValue;
pub use errors::*;
pub use imports::{Imports, Interface};
pub use types::{IntType, Type};

use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;

use num_bigint::BigInt;

use builtins::PRIMITIVES;
use types::{array_compatible, common_numeric};

use crate::parser::visit::{Node, walk};
use crate::parser::{
    Ast, BinaryOperator, Block, Expression, ExpressionKind, LayoutQuery, Location, Param, Pattern,
    PatternKind, TypeInfo, UnaryOperator, VariantFields,
};

/// Where an item was declared, for naming it in generated code: the names of
/// its enclosing functions, then a `$N` segment if an item of the same name
/// was already declared in the same function.
pub type ItemPath = Vec<String>;

#[derive(Debug, Clone)]
pub struct StructDef {
    pub name: String,
    pub path: ItemPath,
    /// The module it was imported from, or `None` if it's declared in this
    /// file.
    pub module: Option<String>,
    /// Where it's declared, in its module's file.
    pub position: Location,
    pub fields: Vec<(String, Type)>,
    /// Declared `extern "C"`: guaranteed to be laid out as C would, with
    /// fields that C can lay out too.
    pub extern_c: bool,
    /// Declared `extern "C" struct Name;`, without fields: a C type like
    /// `FILE` whose layout is private, only used through pointers.
    pub opaque: bool,
    /// Declared `reflect`: its first field is `_typeinfo`, a pointer to its
    /// `std::reflection::TypeInfo`, set whenever a value is built.
    pub reflected: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum VariantShape {
    Unit,
    Tuple(Vec<Type>),
    Struct(Vec<(String, Type)>),
}

impl VariantShape {
    fn style(&self) -> VariantStyle {
        match self {
            Self::Unit => VariantStyle::Unit,
            Self::Tuple(_) => VariantStyle::Tuple,
            Self::Struct(_) => VariantStyle::Struct,
        }
    }
}

#[derive(Debug, Clone)]
pub struct EnumDef {
    pub name: String,
    pub path: ItemPath,
    /// The module it was imported from, or `None` if it's declared in this
    /// file.
    pub module: Option<String>,
    pub position: Location,
    pub backing_type: Option<Type>,
    pub variants: Vec<(String, VariantShape)>,
    /// Each variant's value: its `= value`, or one more than the previous
    /// variant's (starting at 0), as in C.
    pub discriminants: Vec<BigInt>,
    /// Declared `reflect`: its values start with `_typeinfo`, a pointer to
    /// its `std::reflection::TypeInfo`, followed by the variant.
    pub reflected: bool,
}

impl EnumDef {
    /// Whether any variant carries fields. If none do, the enum is just its
    /// backing integer.
    pub fn has_data(&self) -> bool {
        self.variants
            .iter()
            .any(|(_, shape)| *shape != VariantShape::Unit)
    }
}

#[derive(Debug, Clone)]
pub struct FunctionDef {
    pub name: String,
    pub path: ItemPath,
    /// `const fn`: constant expressions can call it, running it at compile
    /// time.
    pub constant: bool,
    /// The module it was imported from, or `None` if it's declared in this
    /// file.
    pub module: Option<String>,
    /// Declared `pub`, so other files can call it.
    pub public: bool,
    pub position: Location,
    /// The `///` comment above it.
    pub doc: Option<String>,
    pub params: Vec<Type>,
    pub param_names: Vec<String>,
    /// For an `extern "C"` function, its symbol: its name, unmangled. It has
    /// no body; the C library or another object file defines it.
    pub c_name: Option<String>,
    /// Whether more arguments may follow `params`, like `printf`'s.
    pub variadic: bool,
    /// The variables holding the parameters inside the body. Empty for
    /// imported functions.
    pub param_variables: Vec<usize>,
    pub return_type: Option<Type>,
    /// The id of the declaring expression. Imported functions were declared
    /// in another file, so theirs is meaningless.
    pub declaration: usize,
}

impl FunctionDef {
    /// The item type, if this is a generator.
    pub fn yield_type(&self) -> Option<&Type> {
        match &self.return_type {
            Some(Type::Iterator(item)) => Some(item),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct VariableInfo {
    pub name: String,
    /// For a global, the namespace it's declared in; otherwise empty.
    pub path: ItemPath,
    /// For a `const` set to a constant expression, its value.
    pub value: Option<ConstValue>,
    /// Where it's declared: its `let`, parameter list, loop or pattern.
    pub position: Location,
    pub ty: Type,
    pub constant: bool,
    /// Declared at the top level, outside any function.
    pub global: bool,
    /// The module it was imported from, or `None` if it's declared in this
    /// file.
    pub module: Option<String>,
    /// Declared `pub`, so other files can use it.
    pub public: bool,
    /// For an `extern "C" let`, its symbol: its name, unmangled. C code
    /// defines it, like `stdout`.
    pub c_name: Option<String>,
}

/// A `pub` item that other files can import.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Export {
    Variable(usize),
    Function(usize),
    Struct(usize),
    Enum(usize),
}

/// An addition or subtraction involving a pointer (`*T` or `T[?]`), which
/// steps by elements as in C.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointerArithmetic {
    /// `p + n`, `n + p`, `p - n`, and `p += n` and `p -= n`: a pointer.
    Offset,
    /// `p - q`: how many elements apart they are, an `s64`.
    Difference,
}

/// What a name in an expression or pattern refers to.
#[derive(Debug, Clone, PartialEq)]
pub enum Resolution {
    Variable(usize),
    Function(usize),
    Variant { enum_id: usize, index: usize },
    Struct(usize),
}

/// The field at the start of every value of a `reflect` struct or enum,
/// pointing at its `std::reflection::TypeInfo`.
pub const TYPEINFO_FIELD: &str = "_typeinfo";

/// The local ids of the types in `std::reflection` that describe types, for
/// generating them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReflectionTypes {
    pub type_info: usize,
    pub field_info: usize,
    pub struct_info: usize,
    pub enum_info: usize,
    pub entry_info: usize,
    /// Enums
    pub type_kind: usize,
    pub builtin_type: usize,
}

/// What the checker learned about a program that passed, keyed by the ids
/// of expressions and patterns, for code generation.
#[derive(Debug, Clone, Default)]
pub struct CheckedProgram {
    /// The type of every expression. Untyped literals stay untyped here; the
    /// type they take comes from where they're used.
    pub types: HashMap<usize, Type>,
    /// For binary operators and compound assignments, the type both operands
    /// are converted to before the operation.
    pub operand_types: HashMap<usize, Type>,
    /// For identifiers, callees, struct literals, assignment targets and
    /// variant patterns.
    pub resolutions: HashMap<usize, Resolution>,
    /// The variable declared by a `let`, a `for x in` loop or a binding
    /// pattern.
    pub declarations: HashMap<usize, usize>,
    /// The variable each `@` refers to.
    pub at_targets: HashMap<usize, usize>,
    /// For `sizeof`, `alignof`, `countof` and `offsetof`, the type measured.
    pub layouts: HashMap<usize, Type>,
    /// For binary operators and compound assignments on pointers.
    pub pointer_arithmetic: HashMap<usize, PointerArithmetic>,
    /// For `typeinfo(T)`, the type described.
    pub type_infos: HashMap<usize, Type>,
    /// The types describing types, if the program uses reflection.
    pub reflection: Option<ReflectionTypes>,
    pub variables: Vec<VariableInfo>,
    pub structs: Vec<StructDef>,
    pub enums: Vec<EnumDef>,
    pub functions: Vec<FunctionDef>,
    /// The `pub` items, by name, in the order they're declared. Items in a
    /// namespace are named with its path, like `std::mem::copy`.
    pub exports: Vec<(String, Export)>,
    /// The names in each namespace, including the standard library's and
    /// nested namespaces', by its path, for editor completion.
    pub namespaces: BTreeMap<String, Vec<String>>,
    /// The values of constant expressions, by expression id: array sizes,
    /// enum values, and the values of `const`s, which are generated as
    /// those values rather than computed at run time.
    pub constant_values: HashMap<usize, ConstValue>,
    /// For each `#if` decided, the index of its compiled branch: one past
    /// the last for `#else`, and `usize::MAX` if nothing is compiled.
    pub chosen_branches: HashMap<usize, usize>,
    /// The final values of blocks whose value would be thrown away, which
    /// return from their function instead: the `1` in
    /// `if (p == NULL) { 1 }`.
    pub implicit_returns: HashSet<usize>,
    /// Expressions converting a `*void` to a pointer to a reflected struct
    /// or enum, with that type: the `_typeinfo` of what it points at is set
    /// then, as `malloc`'s memory has none.
    pub type_stamps: HashMap<usize, Type>,
}

#[derive(Debug, Clone)]
struct Variable {
    id: usize,
    ty: Type,
    constant: bool,
    /// How many functions deep it was declared; 0 for globals.
    depth: usize,
}

#[derive(Debug, Clone)]
enum Symbol {
    Variable(Variable),
    Function(usize),
    Struct(usize),
    Enum(usize),
    Primitive(Type),
}

/// What a name or `a::b` path refers to.
enum Resolved {
    Symbol(Symbol),
    Variant {
        path: String,
        enum_id: usize,
        index: usize,
        shape: VariantShape,
    },
}

/// What's known about the variables at some point in the code.
#[derive(Debug, Clone, Default)]
struct Facts {
    /// The variables definitely assigned.
    assigned: HashSet<usize>,
    /// The `?T` variables known not to be NULL, because they were checked or
    /// assigned a `*T`. They're read as `*T`.
    non_null: HashSet<usize>,
    /// The generator variables a `for` loop over them may have freed, with
    /// where that loop is.
    freed: HashMap<usize, Location>,
}

/// What's known at some point in the code, or `None` if that point can't be
/// reached (it's after a `return`, `break` and so on).
type Flow = Option<Facts>;

/// What's known on both of two paths that join.
fn meet(a: Flow, b: Flow) -> Flow {
    match (a, b) {
        (None, other) | (other, None) => other,
        (Some(a), Some(b)) => Some(Facts {
            assigned: a.assigned.intersection(&b.assigned).copied().collect(),
            non_null: a.non_null.intersection(&b.non_null).copied().collect(),
            // Freed on either path may be freed
            freed: {
                let mut freed = b.freed;
                freed.extend(a.freed);
                freed
            },
        }),
    }
}

/// Records that `variables` aren't NULL, if the code is reachable.
fn assume_non_null(flow: &mut Flow, variables: &[usize]) {
    if let Some(facts) = flow {
        facts.non_null.extend(variables);
    }
}

/// Whether a value of `ty` is a pointer that can't be NULL, so a `?T`
/// variable assigned it isn't either.
fn is_non_null(ty: &Type) -> bool {
    matches!(
        ty,
        Type::Pointer(_) | Type::Reference(_) | Type::Function { .. } | Type::Array { .. }
    )
}

/// The expressions of a block, for walking.
fn block_expressions(block: &Block) -> impl Iterator<Item = &Expression> {
    block.body.iter().chain(block.result.as_deref())
}

/// A function, struct or enum found by `declare_items`, whose signature is
/// resolved once every name is declared.
enum Item<'a> {
    Struct(&'a Expression, usize),
    Enum(&'a Expression, usize),
    Function(&'a Expression, usize),
}

impl Item<'_> {
    fn pending(&self) -> Pending {
        match *self {
            Item::Struct(_, id) => Pending::Struct(id),
            Item::Enum(_, id) => Pending::Enum(id),
            Item::Function(_, id) => Pending::Function(id),
        }
    }

    /// The declaration, without a function's body, which resolving it
    /// doesn't need.
    fn signature(&self) -> Expression {
        match *self {
            Item::Struct(item, _) | Item::Enum(item, _) => item.clone(),
            Item::Function(item, _) => {
                let kind = match &item.kind {
                    ExpressionKind::FunctionDeclarationExpression {
                        public,
                        constant,
                        name,
                        params,
                        return_type,
                        ..
                    } => ExpressionKind::FunctionDeclarationExpression {
                        public: *public,
                        constant: *constant,
                        doc: None,
                        name: name.clone(),
                        params: params.clone(),
                        return_type: return_type.clone(),
                        body: Block {
                            body: Vec::new(),
                            result: None,
                        },
                    },
                    other => other.clone(),
                };
                Expression {
                    kind,
                    id: item.id,
                    position: item.position,
                    tokens: item.tokens.clone(),
                }
            }
        }
    }
}

/// Something `break` can leave: a loop, `do` or `switch`.
#[derive(Debug, Clone, Default)]
struct Frame {
    /// Whether `continue` can target it.
    repeats: bool,
    /// What's known at the `break`s that leave it.
    breaks: Flow,
    /// What's known at the `continue`s that target it.
    continues: Flow,
}

#[derive(Debug, Clone)]
struct FunctionContext {
    name: String,
    return_type: Option<Type>,
    /// The item type, if this is a generator.
    yield_type: Option<Type>,
    depth: usize,
    /// The names of variables whose address is taken with `&` somewhere in
    /// the body. Writes through the reference can't be followed, so they're
    /// never known not to be NULL.
    address_taken: HashSet<String>,
}

/// Where the checker currently is, for constructs only valid in some places.
#[derive(Debug, Clone, Default)]
struct Context {
    function: Option<FunctionContext>,
    frames: Vec<Frame>,
    /// The declared types and variables of the enclosing `let`s being
    /// initialized, for `@`.
    initializers: Vec<(Option<Type>, usize)>,
    /// The generator variables the enclosing `for` loops loop over, with
    /// where each loop is.
    looped: Vec<(usize, Location)>,
}

/// Cloned to check a loop's body as a trial and undo it (see `settle_loop`).
#[derive(Clone)]
pub struct Checker {
    filename: Option<String>,
    /// What the file sees in place of the whole standard library: for its
    /// own files, the part they can use.
    prelude: Option<Vec<Rc<Interface>>>,
    /// The files this one may import.
    imports: Imports,
    /// Imported file modules, usable as `name::member`.
    modules: HashMap<String, Rc<Interface>>,
    /// The local ids of items already imported, so an item reached through
    /// two imports is one item.
    imported: HashMap<imports::ItemKey, usize>,
    scopes: Vec<HashMap<String, Symbol>>,
    /// What each namespace holds, by its full path, including the namespaces
    /// merged from imported files. Every prefix of a namespace is one too.
    namespaces: HashMap<ItemPath, HashMap<String, Symbol>>,
    /// The full path of the namespace being declared or checked. Each of its
    /// segments has a scope after the file's, holding that namespace's names.
    namespace: ItemPath,
    /// The imported files whose namespaces have been merged.
    merged: HashSet<String>,
    context: Context,
    flow: Flow,
    program: CheckedProgram,
    /// Function ids by the id of their declaring expression.
    function_ids: HashMap<usize, usize>,
    /// The path of the function being checked, including its own name.
    function_path: ItemPath,
    /// How many items of each name have been declared at each path.
    item_counts: HashMap<ItemPath, usize>,
    errors: Vec<CheckError>,
    /// How many constant expressions deep checking is. Inside one, items
    /// that haven't been resolved yet are resolved when they're named.
    constant_depth: usize,
    /// Items declared but not resolved yet, with their namespace, so a
    /// constant expression can resolve one early. Functions are kept
    /// without their bodies.
    pending: HashMap<Pending, (ItemPath, Expression)>,
    /// The items being resolved, innermost last, to catch one that needs
    /// itself.
    resolving: Vec<Pending>,
    /// The variables of the top-level `const`s, declared before anything is
    /// checked, by the id of their `let`, in the order they're written.
    hoisted: Vec<(usize, usize)>,
    /// The ids of the hoisted `const`s that have been checked.
    checked_constants: HashSet<usize>,
    /// The names given with `-D`, for `defined(NAME)`.
    defines: HashSet<String>,
    /// The declarations of this file's `const fn`s, with their namespaces,
    /// so a constant expression can check one and run it.
    const_functions: HashMap<usize, (ItemPath, Expression)>,
    /// The ids of the function declarations that have been checked.
    checked_functions: HashSet<usize>,
    /// The values of the variables of the `const fn` calls being run at
    /// compile time, innermost last.
    const_frames: Vec<HashMap<usize, ConstValue>>,
    /// How many steps the constant expression being worked out has taken,
    /// to stop one that runs too long.
    const_steps: usize,
    /// Where the stack was when the outermost `const fn` call being run
    /// started, to stop deep recursion before the stack runs out.
    const_stack_base: Option<usize>,
}

/// An item that's declared but may not be resolved yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Pending {
    Struct(usize),
    Enum(usize),
    Function(usize),
    /// A top-level `const`, by its variable
    Constant(usize),
}

impl Checker {
    pub fn new(filename: Option<&str>) -> Self {
        let prelude = PRIMITIVES
            .iter()
            .map(|&name| {
                let ty = builtins::primitive(name).expect("primitives have types");
                (name.to_owned(), Symbol::Primitive(ty))
            })
            .collect();

        Self {
            filename: filename.map(str::to_owned),
            prelude: None,
            imports: Imports::new(),
            modules: HashMap::new(),
            imported: HashMap::new(),
            scopes: vec![prelude],
            namespaces: HashMap::new(),
            namespace: Vec::new(),
            merged: HashSet::new(),
            context: Context::default(),
            flow: Some(Facts::default()),
            program: CheckedProgram::default(),
            function_ids: HashMap::new(),
            function_path: Vec::new(),
            item_counts: HashMap::new(),
            errors: Vec::new(),
            constant_depth: 0,
            pending: HashMap::new(),
            resolving: Vec::new(),
            hoisted: Vec::new(),
            checked_constants: HashSet::new(),
            defines: HashSet::new(),
            const_functions: HashMap::new(),
            checked_functions: HashSet::new(),
            const_frames: Vec::new(),
            const_steps: 0,
            const_stack_base: None,
        }
    }

    /// Lets the checked file import the file modules in `imports`.
    pub fn with_imports(mut self, imports: Imports) -> Self {
        self.imports = imports;
        self
    }

    /// Uses `prelude` instead of the standard library, for checking its own
    /// files.
    pub fn with_prelude(mut self, prelude: Vec<Rc<Interface>>) -> Self {
        self.prelude = Some(prelude);
        self
    }

    pub fn check(&mut self, ast: &Ast) -> Result<CheckedProgram, Vec<CheckError>> {
        let (program, errors) = self.check_partial(ast);
        if errors.is_empty() {
            Ok(program)
        } else {
            Err(errors)
        }
    }

    /// Checks `ast`, returning what was learned even if there were errors,
    /// for editor tooling.
    pub fn check_partial(&mut self, ast: &Ast) -> (CheckedProgram, Vec<CheckError>) {
        let filename = self.filename.take();
        let imports = std::mem::take(&mut self.imports);
        let prelude = self.prelude.take();
        *self = Self::new(filename.as_deref()).with_imports(imports);
        self.prelude = prelude;

        self.scopes.push(HashMap::new());
        let interfaces = match &self.prelude {
            Some(prelude) => prelude.clone(),
            None => crate::modules::prelude().interfaces.clone(),
        };
        let start = crate::parser::Position { line: 0, col: 0 };
        for interface in &interfaces {
            self.merge_namespaces(interface, Location { start, end: start });
        }
        self.declare_builtin_constants();
        self.declare_items(ast);
        self.check_hoisted_constants();
        self.check_items(ast);

        self.program.namespaces = self
            .namespaces
            .iter()
            .map(|(path, names)| {
                let mut members: Vec<String> = names.keys().cloned().collect();
                // Nested namespaces are members too
                members.extend(
                    self.namespaces
                        .keys()
                        .filter(|other| other.len() == path.len() + 1 && other.starts_with(path))
                        .map(|other| other[path.len()].clone()),
                );
                members.sort();
                (path.join("::"), members)
            })
            .collect();

        (
            std::mem::take(&mut self.program),
            std::mem::take(&mut self.errors),
        )
    }

    /// Checks the declarations at the top level or in a namespace.
    fn check_items(&mut self, items: &[Expression]) {
        let program = std::mem::take(&mut self.program);
        let items = program.active_items(items);
        self.program = program;
        for item in items {
            if is_declaration(&item.kind) {
                self.check_expression(item);
            } else {
                self.error(CheckErrorKind::TopLevelStatement, item.position);
            }
        }
    }

    // -------------------------------------------------------------------------
    // Scopes
    // -------------------------------------------------------------------------

    fn error(&mut self, kind: CheckErrorKind, position: Location) {
        self.errors.push(CheckError::new(
            kind,
            position.start.line,
            position.start.col,
            self.filename.as_deref(),
        ));
    }

    /// Declares `name` in the current scope, and in the current namespace if
    /// that's where the declaration is.
    fn declare(&mut self, name: &str, symbol: Symbol, position: Location) {
        if !self.namespace.is_empty() && self.at_top_level() {
            let namespace = self.namespace.clone();
            if !self.declare_in_namespace(&namespace, name, symbol.clone(), position) {
                return;
            }
        } else if self
            .scopes
            .last()
            .expect("a scope is always open")
            .contains_key(name)
        {
            self.error(CheckErrorKind::Redeclared(name.to_owned()), position);
            return;
        }
        self.scopes
            .last_mut()
            .expect("a scope is always open")
            .insert(name.to_owned(), symbol);
    }

    /// Adds `name` to the namespace at `path`, creating it and its prefixes
    /// if need be. Returns `false` after reporting an error if it's taken.
    fn declare_in_namespace(
        &mut self,
        path: &[String],
        name: &str,
        symbol: Symbol,
        position: Location,
    ) -> bool {
        for length in 1..path.len() {
            self.namespaces.entry(path[..length].to_vec()).or_default();
        }
        let namespace = self.namespaces.entry(path.to_vec()).or_default();
        if namespace.contains_key(name) {
            let name = format!("{}::{name}", path.join("::"));
            self.error(CheckErrorKind::Redeclared(name), position);
            return false;
        }
        namespace.insert(name.to_owned(), symbol);
        true
    }

    /// Runs `check` inside the namespace at the full `path`, with the scopes
    /// of each namespace from the outermost in, so its names and those of the
    /// namespaces around it are visible. Only valid at the top level.
    fn with_namespace<T>(&mut self, path: &[String], check: impl FnOnce(&mut Self) -> T) -> T {
        let base = self.scopes.len() - self.namespace.len();
        let outer_scopes = self.scopes.split_off(base);
        for length in 1..=path.len() {
            let scope = self.namespaces.entry(path[..length].to_vec()).or_default();
            self.scopes.push(scope.clone());
        }
        let outer_namespace = std::mem::replace(&mut self.namespace, path.to_vec());
        // Items in the namespace are named after it in generated code
        let outer_path = std::mem::replace(&mut self.function_path, path.to_vec());

        let result = check(self);

        self.scopes.truncate(base);
        self.scopes.extend(outer_scopes);
        self.namespace = outer_namespace;
        self.function_path = outer_path;
        result
    }

    fn lookup(&self, name: &str) -> Option<Symbol> {
        self.scopes
            .iter()
            .rev()
            .find_map(|scope| scope.get(name))
            .cloned()
    }

    fn with_scope<T>(&mut self, check: impl FnOnce(&mut Self) -> T) -> T {
        self.scopes.push(HashMap::new());
        let result = check(self);
        self.scopes.pop();
        result
    }

    fn function_depth(&self) -> usize {
        self.context
            .function
            .as_ref()
            .map_or(0, |function| function.depth)
    }

    /// The path for an item called `name` declared in the current function.
    fn item_path(&mut self, name: &str) -> ItemPath {
        let mut key = self.function_path.clone();
        key.push(name.to_owned());
        let count = self.item_counts.entry(key).or_insert(0);
        *count += 1;

        let mut path = self.function_path.clone();
        if *count > 1 {
            path.push(format!("${count}"));
        }
        path
    }

    /// Declares the functions, structs, enums and imports among `items` up
    /// front, so they can be used before the point where they're declared,
    /// including those in namespaces. Names are declared first, so
    /// declarations can refer to each other.
    fn declare_items<'a>(&mut self, items: impl IntoIterator<Item = &'a Expression>) {
        // A top-level `#if` is decided as it's declared, so its condition
        // can use what's declared above it
        let items: Vec<&Expression> = items.into_iter().collect();

        // Imports first, so a declaration clashing with one is what's
        // reported, except those naming a namespace declared here, which wait
        // for its names
        let mut local = HashSet::new();
        local_namespaces(&items, &mut Vec::new(), &mut local);
        let mut waiting = Vec::new();
        for item in &items {
            if let ExpressionKind::ImportExpression { module, imports } = &item.kind {
                if local.contains(module) {
                    waiting.push(*item);
                } else {
                    self.declare_import(module, imports, item.position);
                }
            }
        }

        let mut declared = Vec::new();
        self.declare_names(items, &mut declared);
        for item in waiting {
            if let ExpressionKind::ImportExpression { module, imports } = &item.kind {
                self.declare_import(module, imports, item.position);
            }
        }

        // Field types may name any struct or enum, and signatures any type
        declared.sort_by_key(|(_, item)| match item {
            Item::Struct(..) => 0,
            Item::Enum(..) => 1,
            Item::Function(..) => 2,
        });
        let c_items: Vec<Item> = declared
            .iter()
            .filter_map(|(_, item)| match *item {
                Item::Struct(item, id) => Some(Item::Struct(item, id)),
                Item::Function(item, id) => Some(Item::Function(item, id)),
                Item::Enum(..) => None,
            })
            .collect();
        for (namespace, item) in declared {
            // Already resolved if a constant expression needed it
            if self.pending.remove(&item.pending()).is_some() {
                self.resolve_in(&namespace, item);
            }
        }

        // Once every enum's variants are known, so it's known which carry data
        for item in c_items {
            self.check_c_item(item);
        }
    }

    /// Checks that C can use the fields of an `extern "C"` struct, or the
    /// parameters and result of an `extern "C"` function.
    fn check_c_item(&mut self, item: Item) {
        match item {
            Item::Struct(item, id) if self.program.structs[id].extern_c => {
                let definition = &self.program.structs[id];
                let container = definition.name.clone();
                for (field, ty) in definition.fields.clone() {
                    let what = format!("Field '{field}' of '{container}'");
                    self.require_c(&what, &ty, true, item.position);
                }
            }
            Item::Function(item, id) if self.program.functions[id].c_name.is_some() => {
                let function = self.program.functions[id].clone();
                for (param, ty) in function.param_names.iter().zip(&function.params) {
                    let what = format!("Parameter '{param}' of '{}'", function.name);
                    self.require_c(&what, ty, false, item.position);
                }
                if let Some(ty) = &function.return_type {
                    let what = format!("The result of '{}'", function.name);
                    self.require_c(&what, ty, false, item.position);
                }
            }
            _ => {}
        }
    }

    /// Declares the names of the items among `items` and in the namespaces
    /// among them, adding each item to `declared` with its namespace.
    fn declare_names<'a>(
        &mut self,
        items: impl IntoIterator<Item = &'a Expression>,
        declared: &mut Vec<(ItemPath, Item<'a>)>,
    ) {
        for item in items {
            let position = item.position;
            match &item.kind {
                ExpressionKind::FunctionDeclarationExpression {
                    public,
                    doc,
                    constant,
                    name,
                    ..
                } => {
                    let id = self.declare_function(item, *public, name, doc, None, false);
                    if *constant {
                        self.program.functions[id].constant = true;
                        self.const_functions
                            .insert(id, (self.namespace.clone(), item.clone()));
                    }
                    self.push_declared(declared, Item::Function(item, id));
                }
                ExpressionKind::ExternFunctionDeclarationExpression {
                    public,
                    doc,
                    abi,
                    name,
                    variadic,
                    ..
                } => {
                    if abi != "C" {
                        self.error(CheckErrorKind::UnknownAbi(abi.clone()), position);
                    }
                    let c_name = Some(name.clone());
                    let id = self.declare_function(item, *public, name, doc, c_name, *variadic);
                    self.push_declared(declared, Item::Function(item, id));
                }
                ExpressionKind::StructDeclarationExpression {
                    public,
                    abi,
                    name,
                    opaque,
                    reflected,
                    ..
                } => {
                    if let Some(abi) = abi
                        && abi != "C"
                    {
                        self.error(CheckErrorKind::UnknownAbi(abi.clone()), position);
                    }
                    let id = self.program.structs.len();
                    let path = self.item_path(name);
                    self.program.structs.push(StructDef {
                        name: name.clone(),
                        path,
                        module: None,
                        position,
                        fields: Vec::new(),
                        extern_c: abi.is_some(),
                        opaque: *opaque,
                        reflected: *reflected,
                    });
                    self.declare(name, Symbol::Struct(id), position);
                    self.export(*public, name, Export::Struct(id), position);
                    self.push_declared(declared, Item::Struct(item, id));
                }
                ExpressionKind::EnumDeclarationExpression {
                    public,
                    name,
                    reflected,
                    ..
                } => {
                    let id = self.program.enums.len();
                    let path = self.item_path(name);
                    self.program.enums.push(EnumDef {
                        name: name.clone(),
                        path,
                        module: None,
                        position,
                        backing_type: None,
                        variants: Vec::new(),
                        discriminants: Vec::new(),
                        reflected: *reflected,
                    });
                    self.declare(name, Symbol::Enum(id), position);
                    self.export(*public, name, Export::Enum(id), position);
                    self.push_declared(declared, Item::Enum(item, id));
                }
                // Declared by `declare_items`
                ExpressionKind::ImportExpression { .. } => {
                    if !self.namespace.is_empty() && self.at_top_level() {
                        self.error(CheckErrorKind::ImportInNamespace, position);
                    }
                }
                // A top-level `const` is declared now, so constant expressions
                // anywhere in the file can use it; it's checked when one
                // first does, or before the functions are
                ExpressionKind::LetExpression {
                    constant: true,
                    abi: None,
                    name,
                    value: Some(_),
                    ..
                } if self.at_top_level() => {
                    let variable = self.new_variable(name, Type::Unknown, true, position);
                    self.bind_variable(variable, position);
                    self.hoisted.push((item.id, variable));
                    self.pending.insert(
                        Pending::Constant(variable),
                        (self.namespace.clone(), item.clone()),
                    );
                }
                // The chosen block's declarations are the file's
                ExpressionKind::CompileIfExpression {
                    branches,
                    otherwise,
                } if self.at_top_level() => {
                    let Some(block) = self.choose_block(item.id, branches, otherwise.as_ref())
                    else {
                        continue;
                    };
                    let inner: Vec<&Expression> =
                        block.body.iter().chain(block.result.as_deref()).collect();
                    for import in &inner {
                        if let ExpressionKind::ImportExpression { module, imports } = &import.kind {
                            self.declare_import(module, imports, import.position);
                        }
                    }
                    self.declare_names(inner, declared);
                }
                ExpressionKind::NamespaceExpression { path, items, .. } => {
                    if !self.at_top_level() {
                        self.error(CheckErrorKind::MisplacedNamespace, position);
                        continue;
                    }
                    let mut full = self.namespace.clone();
                    full.extend(path.iter().cloned());
                    self.with_namespace(&full, |checker| checker.declare_names(items, declared));
                }
                _ => {}
            }
        }
    }

    /// Adds `item` to `declared`, with the current namespace, and notes it
    /// as pending, so a constant expression can resolve it early.
    fn push_declared<'a>(&mut self, declared: &mut Vec<(ItemPath, Item<'a>)>, item: Item<'a>) {
        self.pending
            .insert(item.pending(), (self.namespace.clone(), item.signature()));
        declared.push((self.namespace.clone(), item));
    }

    /// Declares a function, or with `c_name` an `extern "C"` one, whose
    /// signature is resolved later.
    fn declare_function(
        &mut self,
        item: &Expression,
        public: bool,
        name: &str,
        doc: &Option<String>,
        c_name: Option<String>,
        variadic: bool,
    ) -> usize {
        let id = self.program.functions.len();
        let path = self.item_path(name);
        self.program.functions.push(FunctionDef {
            name: name.to_owned(),
            path,
            constant: false,
            module: None,
            public: public && self.at_top_level(),
            position: item.position,
            doc: doc.clone(),
            params: Vec::new(),
            param_names: Vec::new(),
            c_name,
            variadic,
            param_variables: Vec::new(),
            return_type: None,
            declaration: item.id,
        });
        self.function_ids.insert(item.id, id);
        self.declare(name, Symbol::Function(id), item.position);
        self.export(public, name, Export::Function(id), item.position);
        id
    }

    /// Resolves the field types of a struct, the variants of an enum or the
    /// signature of a function.
    fn resolve_item(&mut self, item: Item) {
        match item {
            Item::Struct(item, id) => {
                if let ExpressionKind::StructDeclarationExpression { fields, .. } = &item.kind {
                    let mut resolved = self.resolve_fields(fields, item.position);
                    let definition = &self.program.structs[id];
                    if definition.reflected {
                        if definition.opaque {
                            let name = definition.name.clone();
                            self.error(CheckErrorKind::ReflectOpaque(name), item.position);
                        }
                        if resolved.iter().any(|(name, _)| name == TYPEINFO_FIELD) {
                            self.error(CheckErrorKind::TypeInfoField, item.position);
                        }
                        let header = self.type_info_pointer(item.position);
                        resolved.insert(0, (TYPEINFO_FIELD.to_owned(), header));
                    }
                    self.program.structs[id].fields = resolved;
                }
            }
            Item::Enum(item, id) => {
                if let ExpressionKind::EnumDeclarationExpression {
                    backing_type,
                    variants,
                    ..
                } = &item.kind
                {
                    self.declare_enum(id, backing_type.as_ref(), variants, item.position);
                    if self.program.enums[id].reflected {
                        self.type_info_pointer(item.position);
                    }
                }
            }
            Item::Function(item, id) => {
                let (ExpressionKind::FunctionDeclarationExpression {
                    params,
                    return_type,
                    ..
                }
                | ExpressionKind::ExternFunctionDeclarationExpression {
                    params,
                    return_type,
                    ..
                }) = &item.kind
                else {
                    return;
                };
                let types: Vec<Type> = params
                    .iter()
                    .map(|param| self.resolve_type(&param.r#type, item.position))
                    .collect();
                let return_type = return_type
                    .as_ref()
                    .map(|return_type| self.resolve_type(return_type, item.position));
                if self.program.functions[id].constant {
                    let name = self.program.functions[id].name.clone();
                    for ty in types.iter().chain(&return_type) {
                        self.check_const_function_type(&name, ty, item.position);
                    }
                }
                let function = &mut self.program.functions[id];
                function.params = types;
                function.param_names = params.iter().map(|param| param.name.clone()).collect();
                function.return_type = return_type;
            }
        }
    }

    /// Resolves `item` in `namespace`, noting that it's being resolved.
    fn resolve_in(&mut self, namespace: &[String], item: Item) {
        self.resolving.push(item.pending());
        if namespace == self.namespace.as_slice() {
            self.resolve_item(item);
        } else {
            self.with_namespace(namespace, |checker| checker.resolve_item(item));
        }
        self.resolving.pop();
    }

    /// Resolves an item a constant expression needs, if it isn't yet: a
    /// `const` whose value it uses, or a struct, enum or function signature
    /// it measures, builds or calls.
    fn resolve_pending(&mut self, pending: Pending, name: &str, position: Location) {
        let Some((namespace, item)) = self.pending.remove(&pending) else {
            if self.resolving.contains(&pending) {
                self.error(CheckErrorKind::DependsOnItself(name.to_owned()), position);
            }
            return;
        };
        match pending {
            Pending::Constant(variable) => {
                self.resolving.push(pending);
                self.at_top_level_of(&namespace, |checker| checker.check_expression(&item));
                self.resolving.pop();
                // The scopes set aside meanwhile hold it too
                self.refresh_variable(variable);
            }
            Pending::Struct(id) => self.resolve_in(&namespace, Item::Struct(&item, id)),
            Pending::Enum(id) => self.resolve_in(&namespace, Item::Enum(&item, id)),
            Pending::Function(id) => self.resolve_in(&namespace, Item::Function(&item, id)),
        }
    }

    /// Resolves what `resolved` names if it's pending and a constant
    /// expression is being checked. Returns whether it was pending.
    fn resolve_named(&mut self, resolved: &Resolved, name: &str, position: Location) -> bool {
        let pending = match resolved {
            Resolved::Symbol(Symbol::Variable(variable)) => Pending::Constant(variable.id),
            _ if self.constant_depth == 0 => return false,
            Resolved::Symbol(Symbol::Struct(id)) => Pending::Struct(*id),
            Resolved::Symbol(Symbol::Enum(id)) | Resolved::Variant { enum_id: id, .. } => {
                Pending::Enum(*id)
            }
            Resolved::Symbol(Symbol::Function(id)) => Pending::Function(*id),
            _ => return false,
        };
        if !self.pending.contains_key(&pending) && !self.resolving.contains(&pending) {
            return false;
        }
        self.resolve_pending(pending, name, position);
        true
    }

    /// Runs `check` as if at the top level of `namespace`, wherever the
    /// checker is: for a declaration a constant expression needs checked
    /// before its turn, like a `const` further down or a `const fn`.
    fn at_top_level_of<T>(
        &mut self,
        namespace: &[String],
        check: impl FnOnce(&mut Self) -> T,
    ) -> T {
        let context = std::mem::take(&mut self.context);
        let flow = self.flow.replace(Facts::default());
        let constant_depth = std::mem::take(&mut self.constant_depth);
        // Only the built-in names' scope and the file's stay
        let inner_scopes = self.scopes.split_off(2);
        let outer_namespace = std::mem::take(&mut self.namespace);
        let outer_path = std::mem::take(&mut self.function_path);
        let result = self.with_namespace(namespace, check);
        self.scopes.truncate(2);
        self.scopes.extend(inner_scopes);
        self.function_path = outer_path;
        self.namespace = outer_namespace;
        self.constant_depth = constant_depth;
        self.flow = flow;
        self.context = context;
        result
    }

    /// Checks the body of `const fn` `id` now if it hasn't been, so a
    /// constant expression can run it. Only this file's can be run.
    fn check_const_function(&mut self, id: usize) -> bool {
        let Some((namespace, item)) = self.const_functions.get(&id).cloned() else {
            return false;
        };
        let name = self.program.functions[id].name.clone();
        self.resolve_pending(Pending::Function(id), &name, item.position);
        if !self.checked_functions.contains(&item.id) {
            self.at_top_level_of(&namespace, |checker| checker.check_expression(&item));
        }
        true
    }

    /// Checks the top-level `const`s no constant expression has needed yet,
    /// before the functions, which may use them.
    fn check_hoisted_constants(&mut self) {
        for (_, variable) in self.hoisted.clone() {
            let name = self.program.variables[variable].name.clone();
            let position = self.program.variables[variable].position;
            if self.pending.contains_key(&Pending::Constant(variable)) {
                self.resolve_pending(Pending::Constant(variable), &name, position);
            }
        }
    }

    /// Updates what the scopes and namespaces hold for variable `id`, once
    /// a hoisted `const`'s type is known.
    fn refresh_variable(&mut self, id: usize) {
        let ty = self.program.variables[id].ty.clone();
        let scopes = self.scopes.iter_mut().chain(self.namespaces.values_mut());
        for scope in scopes {
            for symbol in scope.values_mut() {
                if let Symbol::Variable(variable) = symbol
                    && variable.id == id
                {
                    variable.ty = ty.clone();
                }
            }
        }
    }

    /// Whether declarations here are at the top level of the file, outside
    /// any function or block.
    fn at_top_level(&self) -> bool {
        // The built-in names, the file's, then one per namespace segment
        self.scopes.len() == 2 + self.namespace.len()
    }

    /// Lets other files import the item if it's `pub`, which is only allowed
    /// at the top level.
    fn export(&mut self, public: bool, name: &str, export: Export, position: Location) {
        if !public {
            return;
        }
        if self.at_top_level() {
            let mut path = self.namespace.clone();
            path.push(name.to_owned());
            self.program.exports.push((path.join("::"), export));
        } else {
            self.error(CheckErrorKind::MisplacedPub, position);
        }
    }

    fn declare_enum(
        &mut self,
        id: usize,
        backing_type: Option<&TypeInfo>,
        variants: &[crate::parser::EnumVariant],
        position: Location,
    ) {
        let backing = backing_type.map(|backing_type| {
            let ty = self.resolve_type(backing_type, position);
            if !matches!(ty, Type::Int(_) | Type::Unknown) {
                let name = self.type_name(&ty);
                self.error(CheckErrorKind::InvalidBackingType(name), position);
            }
            ty
        });

        let mut seen = HashSet::new();
        let mut shapes = Vec::new();
        let mut discriminants = Vec::new();
        let mut next = BigInt::from(0);
        // As in C, a value can use the variants before it by name:
        // `enum Flags { Read = 1, Write = Read << 1 }`
        let mut earlier: HashMap<String, Symbol> = HashMap::new();

        for variant in variants {
            if !seen.insert(variant.name.as_str()) {
                self.duplicate("variant", &variant.name, position);
            }

            let shape = match &variant.fields {
                VariantFields::Unit => VariantShape::Unit,
                VariantFields::Tuple { types } => VariantShape::Tuple(
                    types
                        .iter()
                        .map(|typeinfo| self.resolve_type(typeinfo, position))
                        .collect(),
                ),
                VariantFields::Struct { fields } => {
                    VariantShape::Struct(self.resolve_fields(fields, position))
                }
            };
            shapes.push((variant.name.clone(), shape));

            if let Some(value) = &variant.value {
                self.scopes.push(earlier.clone());
                let found = self.in_constant(|checker| checker.check_expression(value));
                match &backing {
                    Some(backing) => self.coerce(&found, backing, value.position),
                    None if !found.is_integer() && found != Type::Unknown => {
                        self.mismatch("integer", &found, value.position);
                    }
                    None => {}
                }

                match self.evaluate(value) {
                    Ok(ConstValue::Int(constant)) => {
                        self.program
                            .constant_values
                            .insert(value.id, ConstValue::Int(constant.clone()));
                        next = constant;
                    }
                    Err(not_constant) if found.is_integer() => {
                        self.error(
                            CheckErrorKind::NotConstantExpression(not_constant.reason),
                            not_constant.position,
                        );
                    }
                    _ => {}
                }
                self.scopes.pop();
            }
            if matches!(variant.fields, VariantFields::Unit) {
                let ty = Type::UntypedInt(Some(next.clone()));
                let variable = self.new_variable(&variant.name, ty.clone(), true, position);
                let info = &mut self.program.variables[variable];
                info.value = Some(ConstValue::Int(next.clone()));
                // Seen only by the values after it, not as a global
                info.global = false;
                info.path = Vec::new();
                let symbol = Symbol::Variable(Variable {
                    id: variable,
                    ty,
                    constant: true,
                    depth: 0,
                });
                earlier.insert(variant.name.clone(), symbol);
            }
            discriminants.push(next.clone());
            next += 1;
        }

        self.program.enums[id].discriminants = discriminants;

        self.program.enums[id].backing_type = backing;
        self.program.enums[id].variants = shapes;
    }

    fn declare_import(&mut self, module: &[String], imports: &[String], position: Location) {
        // `import types;` or `import std;` name what's always visible anyway
        let visible = |checker: &Self, name: &String| {
            builtins::module(name).is_some()
                || (checker.namespaces.contains_key(std::slice::from_ref(name))
                    && !checker.imports.contains_key(name))
        };
        if module.is_empty() && imports.iter().all(|name| visible(self, name)) {
            return;
        }

        let module_name = module.join("::");
        if self.namespaces.contains_key(module) && !self.imports.contains_key(&module_name) {
            self.declare_namespace_import(module, imports, position);
            return;
        }
        let Some(builtin) = builtins::module(&module_name) else {
            self.declare_file_import(module, imports, position);
            return;
        };

        for name in imports {
            let names = if name == "*" {
                builtin.members()
            } else {
                vec![name.as_str()]
            };

            for name in names {
                match builtin.member(name) {
                    Some(ty) => self.declare(name, Symbol::Primitive(ty), position),
                    None => self.unknown_member(&module_name, name, position),
                }
            }
        }
    }

    /// `import std::io::printf;`, `import std::io::{printf, puts}` or
    /// `import std::io::*`: makes items of a namespace visible by their names.
    fn declare_namespace_import(
        &mut self,
        namespace: &[String],
        imports: &[String],
        position: Location,
    ) {
        let path = namespace.join("::");
        let names = self.namespaces[namespace].clone();
        for name in imports {
            if name == "*" {
                let mut members: Vec<_> = names.iter().collect();
                members.sort_by_key(|(name, _)| name.as_str());
                for (name, symbol) in members {
                    self.declare(name, symbol.clone(), position);
                }
                continue;
            }
            match names.get(name) {
                Some(symbol) => self.declare(name, symbol.clone(), position),
                None => {
                    let mut nested = namespace.to_vec();
                    nested.push(name.clone());
                    if self.namespaces.contains_key(&nested) {
                        let namespace = nested.join("::");
                        self.error(CheckErrorKind::NamespaceImport(namespace), position);
                    } else {
                        self.unknown_member(&path, name, position);
                    }
                }
            }
        }
    }

    /// Resolves `name`, `Enum::Variant` or `module::member`, reporting an
    /// error and returning `None` if it doesn't exist.
    fn resolve_path(&mut self, path: &str, position: Location) -> Option<Resolved> {
        let resolved = self.resolve_path_now(path, position)?;
        // Inside a constant expression, what it names must be resolved,
        // and a `const` must be checked to have its type
        if self.resolve_named(&resolved, path, position) {
            return self.resolve_path_now(path, position);
        }
        Some(resolved)
    }

    fn resolve_path_now(&mut self, path: &str, position: Location) -> Option<Resolved> {
        let segments: Vec<&str> = path.split("::").collect();

        if segments.len() > 1
            && self.lookup(segments[0]).is_none()
            && let Ok(resolved) = self.resolve_namespaced(&segments, position)
        {
            return resolved;
        }

        match segments.as_slice() {
            [name] => match self.lookup(name) {
                Some(symbol) => Some(Resolved::Symbol(symbol)),
                None => {
                    self.error(CheckErrorKind::UndefinedName(path.to_owned()), position);
                    None
                }
            },
            [container, member] => match self.lookup(container) {
                Some(Symbol::Enum(enum_id)) => {
                    self.resolve_variant(container, enum_id, member, position)
                }
                Some(_) => {
                    self.error(CheckErrorKind::NoMembers((*container).to_owned()), position);
                    None
                }
                None => self.resolve_module_member(container, member, position),
            },
            // `geo::Shape::Circle`, a variant of an enum in an imported module
            [module, container, member]
                if self.lookup(module).is_none() && self.modules.contains_key(*module) =>
            {
                let path = format!("{module}::{container}");
                match self.resolve_module_member(module, container, position)? {
                    Resolved::Symbol(Symbol::Enum(enum_id)) => {
                        self.resolve_variant(&path, enum_id, member, position)
                    }
                    _ => {
                        self.error(CheckErrorKind::NoMembers(path), position);
                        None
                    }
                }
            }
            _ => {
                self.error(CheckErrorKind::UndefinedName(path.to_owned()), position);
                None
            }
        }
    }

    /// Resolves `ns::name` or `ns::Enum::Variant`, where `ns` is a namespace
    /// path relative to the current namespace or one around it, innermost
    /// first. `Err` means no namespace matched and the path may be a module's.
    fn resolve_namespaced(
        &mut self,
        segments: &[&str],
        position: Location,
    ) -> Result<Option<Resolved>, ()> {
        let mut found = None;
        for base in (0..=self.namespace.len()).rev() {
            // The longest namespace first, so `a::b::f` prefers namespace `a::b`
            for length in (1..segments.len()).rev() {
                let mut namespace = self.namespace[..base].to_vec();
                namespace.extend(segments[..length].iter().map(|&segment| segment.to_owned()));
                let Some(names) = self.namespaces.get(&namespace) else {
                    continue;
                };
                let container = segments[..length].join("::");
                match &segments[length..] {
                    [name] => {
                        if let Some(symbol) = names.get(*name) {
                            return Ok(Some(Resolved::Symbol(symbol.clone())));
                        }
                    }
                    [enum_name, variant] => {
                        if let Some(&Symbol::Enum(enum_id)) = names.get(*enum_name) {
                            let path = format!("{container}::{enum_name}");
                            return Ok(self.resolve_variant(&path, enum_id, variant, position));
                        }
                    }
                    _ => {}
                }
                found.get_or_insert((container, segments[length]));
            }
        }

        let Some((container, member)) = found else {
            return Err(());
        };
        // `types::u8` or `geo::area` is the module's even with a namespace of
        // that name
        let module = segments[0];
        let is_module = builtins::module(module).is_some() || self.modules.contains_key(module);
        if is_module && !container.contains("::") {
            return Err(());
        }
        self.unknown_member(&container, member, position);
        Ok(None)
    }

    /// Resolves `member` of the enum `container`.
    fn resolve_variant(
        &mut self,
        container: &str,
        enum_id: usize,
        member: &str,
        position: Location,
    ) -> Option<Resolved> {
        let variant = self.program.enums[enum_id]
            .variants
            .iter()
            .position(|(name, _)| name == member);
        match variant {
            Some(index) => Some(Resolved::Variant {
                path: format!("{container}::{member}"),
                enum_id,
                index,
                shape: self.program.enums[enum_id].variants[index].1.clone(),
            }),
            None => {
                self.unknown_member(container, member, position);
                None
            }
        }
    }

    fn unknown_member(&mut self, container: &str, member: &str, position: Location) {
        self.error(
            CheckErrorKind::UnknownMember {
                container: container.to_owned(),
                member: member.to_owned(),
            },
            position,
        );
    }

    fn duplicate(&mut self, what: &'static str, name: &str, position: Location) {
        let name = name.to_owned();
        self.error(CheckErrorKind::Duplicate { what, name }, position);
    }

    // -------------------------------------------------------------------------
    // Types
    // -------------------------------------------------------------------------

    /// Types carry no position of their own, so errors point at `position`,
    /// the declaration the type appears in.
    fn resolve_type(&mut self, typeinfo: &TypeInfo, position: Location) -> Type {
        let ty = self.resolve_type_inner(typeinfo, position);
        if let Some(name) = self.opaque_value(&ty) {
            self.error(CheckErrorKind::OpaqueByValue(name), position);
            return Type::Unknown;
        }
        ty
    }

    /// The name of the opaque type that a value of `ty` holds directly, not
    /// through a pointer, if there is one: an opaque struct or `any`, whose
    /// size isn't known.
    fn opaque_value(&self, ty: &Type) -> Option<String> {
        match ty {
            Type::Struct(id) if self.program.structs[*id].opaque => {
                Some(self.program.structs[*id].name.clone())
            }
            Type::Any => Some("any".to_owned()),
            Type::Array { element: inner, .. } | Type::Iterator(inner) => self.opaque_value(inner),
            _ => None,
        }
    }

    /// Reports an error unless C can use a value of `ty` as `what` (a struct
    /// field if `in_struct`, otherwise a C function's parameter or result):
    /// numbers, `bool`, pointers, field-less enums, and `extern "C"` structs
    /// and fixed-size arrays inside structs or behind pointers.
    fn require_c(&mut self, what: &str, ty: &Type, in_struct: bool, position: Location) {
        if let Some(reason) = self.c_problem(ty, in_struct) {
            self.error(
                CheckErrorKind::NotCCompatible {
                    what: what.to_owned(),
                    ty: self.type_name(ty),
                    reason,
                },
                position,
            );
        }
    }

    /// Why C can't use `ty`, if it can't (see `require_c`).
    fn c_problem(&self, ty: &Type, in_struct: bool) -> Option<String> {
        match ty {
            Type::Pointer(inner) | Type::Reference(inner) | Type::Optional(inner)
                if **inner == Type::Void =>
            {
                None
            }
            // What's pointed to must be laid out as C expects, but isn't
            // passed by value
            Type::Pointer(inner) | Type::Reference(inner) => self.c_problem(inner, true),
            Type::Optional(inner) => self.c_problem(inner, in_struct),
            Type::Array {
                element,
                size: None,
            } => self.c_problem(element, true),
            Type::Array { .. } if !in_struct => {
                Some("C passes arrays as pointers; take a 'T[?]' or a pointer instead".to_owned())
            }
            Type::Array { element, .. } => self.c_problem(element, true),
            Type::Struct(id) => {
                let definition = &self.program.structs[*id];
                if !definition.extern_c {
                    Some(format!(
                        "'{}' isn't declared 'extern \"C\"', so its layout isn't guaranteed to match C's",
                        definition.name
                    ))
                } else if !in_struct {
                    Some(format!(
                        "structs aren't passed to or returned from C functions by value; use a pointer like '*{}'",
                        definition.name
                    ))
                } else {
                    None
                }
            }
            Type::Enum(id) => {
                let definition = &self.program.enums[*id];
                if definition.has_data() {
                    Some(format!(
                        "'{}' has variants with data, which C has no layout for",
                        definition.name
                    ))
                } else if definition.reflected && !in_struct {
                    Some(format!(
                        "'{}' is 'reflect', so it's a struct of its '_typeinfo' and value; pass a pointer like '*{}', or the value 'as' an integer",
                        definition.name, definition.name
                    ))
                } else {
                    None
                }
            }
            Type::Iterator(_) => Some("C has no iterators".to_owned()),
            // What C calls it with and gets back
            Type::Function { params, result } => {
                if **result == Type::Bool {
                    return Some(
                        "C reads more of a function's result than a 'bool' sets; return an 's32'"
                            .to_owned(),
                    );
                }
                params
                    .iter()
                    .chain([&**result])
                    .find_map(|ty| self.c_problem(ty, false))
            }
            _ => None,
        }
    }

    fn resolve_type_inner(&mut self, typeinfo: &TypeInfo, position: Location) -> Type {
        match typeinfo {
            // `*void` points at anything, like C's `void *`
            TypeInfo::PointerType { pointee } if is_void(pointee) => Type::void_pointer(),
            TypeInfo::NamedType { name } if name == "void" => {
                self.error(CheckErrorKind::BareVoid, position);
                Type::Unknown
            }
            TypeInfo::NamedType { name } => match self.resolve_path(name, position) {
                Some(Resolved::Symbol(Symbol::Primitive(ty))) => ty,
                Some(Resolved::Symbol(Symbol::Struct(id))) => Type::Struct(id),
                Some(Resolved::Symbol(Symbol::Enum(id))) => Type::Enum(id),
                None => Type::Unknown,
                Some(_) => {
                    self.error(CheckErrorKind::NotAType(name.clone()), position);
                    Type::Unknown
                }
            },
            TypeInfo::PointerType { pointee } => {
                Type::Pointer(Box::new(self.resolve_type_inner(pointee, position)))
            }
            TypeInfo::OptionalType { inner } => match self.resolve_type_inner(inner, position) {
                Type::Unknown => Type::Unknown,
                inner if inner.can_be_optional() => Type::Optional(Box::new(inner)),
                inner => {
                    let name = self.type_name(&inner);
                    self.error(CheckErrorKind::CannotBeOptional(name), position);
                    Type::Unknown
                }
            },
            TypeInfo::ReferenceType { referent } => {
                Type::Reference(Box::new(self.resolve_type_inner(referent, position)))
            }
            TypeInfo::IteratorType { item } => {
                Type::Iterator(Box::new(self.resolve_type_inner(item, position)))
            }
            TypeInfo::FunctionType { params, result } => Type::Function {
                params: params
                    .iter()
                    .map(|param| self.resolve_type(param, position))
                    .collect(),
                result: Box::new(match result {
                    Some(result) => self.resolve_type(result, position),
                    None => Type::Void,
                }),
            },
            TypeInfo::ArrayType {
                element,
                size,
                size_expression,
                initializer,
            } => {
                let size = match size_expression {
                    // `u8[LIMIT * 2]`
                    Some(expression) => match self.array_size(&expression.value) {
                        Some(size) => Some(size),
                        None => return Type::Unknown,
                    },
                    None => *size,
                };
                let ty = Type::Array {
                    element: Box::new(self.resolve_type_inner(element, position)),
                    size,
                };
                // `u8[4]{0}` fills every element with 0
                if let Some(initializer) = initializer {
                    let element = ty.base_element().clone();
                    self.check_coerced(initializer, &element);
                }
                ty
            }
        }
    }

    /// Resolves struct or variant fields, checking for duplicates.
    fn resolve_fields(&mut self, fields: &[Param], position: Location) -> Vec<(String, Type)> {
        let mut seen = HashSet::new();
        let mut resolved = Vec::new();
        for field in fields {
            if !seen.insert(field.name.as_str()) {
                self.duplicate("field", &field.name, position);
            }
            let ty = self.resolve_type(&field.r#type, position);
            resolved.push((field.name.clone(), ty));
        }
        resolved
    }

    fn type_name(&self, ty: &Type) -> String {
        self.program.type_name(ty)
    }
}

impl CheckedProgram {
    /// Whether values of `ty` start with `_typeinfo`: it's a `reflect` struct
    /// or enum, or `any`.
    pub fn reflected(&self, ty: &Type) -> bool {
        match ty {
            Type::Struct(id) => self.structs[*id].reflected,
            Type::Enum(id) => self.enums[*id].reflected,
            Type::Any => true,
            _ => false,
        }
    }

    /// A type as it's written in source, like `u8[4]` or `&geo::Point`.
    pub fn type_name(&self, ty: &Type) -> String {
        match ty {
            Type::Int(int) => int.name(),
            Type::Float(bits) => format!("f{bits}"),
            Type::Bool => "bool".to_owned(),
            Type::UntypedInt(_) => "integer".to_owned(),
            Type::UntypedFloat => "float".to_owned(),
            Type::Struct(id) => self.structs[*id].name.clone(),
            Type::Enum(id) => self.enums[*id].name.clone(),
            Type::Pointer(pointee) => format!("*{}", self.type_name(pointee)),
            Type::Optional(inner) => format!("?{}", self.type_name(inner)),
            Type::Reference(referent) => format!("&{}", self.type_name(referent)),
            Type::Iterator(item) => format!("iter {}", self.type_name(item)),
            Type::Function { params, result } => {
                let params: Vec<_> = params.iter().map(|ty| self.type_name(ty)).collect();
                let params = params.join(", ");
                match **result {
                    Type::Void => format!("fn({params})"),
                    _ => format!("fn({params}) -> {}", self.type_name(result)),
                }
            }
            Type::Array { .. } => {
                // Dimensions are written outermost first: `u8[4][8]`
                let mut dimensions = String::new();
                let mut element = ty;
                while let Type::Array {
                    element: inner,
                    size,
                } = element
                {
                    match size {
                        Some(size) => dimensions.push_str(&format!("[{size}]")),
                        None => dimensions.push_str("[?]"),
                    }
                    element = inner;
                }
                // `(?*u8)[4]` is an array of optional pointers
                match element {
                    Type::Optional(_) | Type::Iterator(_) | Type::Function { .. } => {
                        format!("({}){dimensions}", self.type_name(element))
                    }
                    _ => format!("{}{dimensions}", self.type_name(element)),
                }
            }
            Type::Any => "any".to_owned(),
            Type::Void => "void".to_owned(),
            Type::Never => "never".to_owned(),
            Type::Unknown => "unknown".to_owned(),
        }
    }
}

impl Checker {
    /// Whether a value of type `found` can be used where `expected` is wanted
    /// without a cast: the same type, a lossless widening, an untyped literal
    /// that fits, an array passed where its size is unknown, `&T` where `*T`
    /// is wanted, a conversion to or from C's `void *`, or anything that
    /// converts to `T` where a `?T` is wanted. A `?T` is never a `T`.
    fn assignable(&self, found: &Type, expected: &Type) -> bool {
        match (found, expected) {
            (Type::Unknown, _) | (_, Type::Unknown) | (Type::Never, _) => true,
            (Type::Int(from), Type::Int(to)) => from.widens_to(*to),
            (Type::Float(from), Type::Float(to)) => from <= to,
            (Type::UntypedInt(value), Type::Int(to)) => {
                value.as_ref().is_none_or(|value| to.contains(value))
            }
            (Type::UntypedInt(_) | Type::UntypedFloat, Type::Float(_)) => true,
            (Type::Array { .. }, Type::Array { .. }) => array_compatible(found, expected),
            (Type::Pointer(_) | Type::Reference(_) | Type::Array { .. }, to)
                if to.is_void_pointer() =>
            {
                true
            }
            // `0` is C's null pointer, as in `time(0)`
            (Type::UntypedInt(Some(value)), to) if to.is_optional_void_pointer() => {
                *value == 0.into()
            }
            // `NULL`, which is a `?*void`
            (Type::Optional(from), Type::Optional(to))
                if from.is_void_pointer() && matches!(**to, Type::Function { .. }) =>
            {
                true
            }
            (Type::Optional(from), Type::Optional(to)) => self.assignable(from, to),
            (_, Type::Optional(to)) => self.assignable(found, to),
            (from, Type::Pointer(_) | Type::Array { size: None, .. }) if from.is_void_pointer() => {
                true
            }
            // A pointer to anything reflected points at its `_typeinfo`
            (Type::Pointer(from) | Type::Reference(from), Type::Pointer(to))
            | (Type::Reference(from), Type::Reference(to))
                if **to == Type::Any && self.reflected(from) =>
            {
                true
            }
            (Type::Reference(from), Type::Pointer(to)) => from == to,
            _ => found == expected,
        }
    }

    /// Whether values of `ty` start with `_typeinfo`: it's a `reflect` struct
    /// or enum, or `any`.
    pub(crate) fn reflected(&self, ty: &Type) -> bool {
        self.program.reflected(ty)
    }

    /// `*std::reflection::TypeInfo`, the type of `_typeinfo` and `typeinfo(T)`,
    /// finding the reflection types first if they haven't been.
    fn type_info_pointer(&mut self, position: Location) -> Type {
        match self.reflection(position) {
            Some(types) => Type::Pointer(Box::new(Type::Struct(types.type_info))),
            None => Type::Unknown,
        }
    }

    /// The types in `std::reflection` that describe types, reporting an error
    /// if the standard library doesn't have them.
    fn reflection(&mut self, position: Location) -> Option<ReflectionTypes> {
        if let Some(types) = self.program.reflection {
            return Some(types);
        }
        let namespace = self
            .namespaces
            .get(&["std".to_owned(), "reflection".to_owned()][..])?
            .clone();
        let structure = |name: &str| match namespace.get(name) {
            Some(Symbol::Struct(id)) => Some(*id),
            _ => None,
        };
        let enumeration = |name: &str| match namespace.get(name) {
            Some(Symbol::Enum(id)) => Some(*id),
            _ => None,
        };
        let types = (|| {
            Some(ReflectionTypes {
                type_info: structure("TypeInfo")?,
                field_info: structure("FieldInfo")?,
                struct_info: structure("StructInfo")?,
                enum_info: structure("EnumInfo")?,
                entry_info: structure("EnumEntryInfo")?,
                type_kind: enumeration("TypeKind")?,
                builtin_type: enumeration("BuiltinType")?,
            })
        })();
        match types {
            Some(types) => {
                self.program.reflection = Some(types);
                Some(types)
            }
            None => {
                self.error(CheckErrorKind::NoReflection, position);
                None
            }
        }
    }

    /// Reports an error unless `found` can be used where `expected` is wanted.
    fn coerce(&mut self, found: &Type, expected: &Type, position: Location) {
        if let (Type::UntypedInt(Some(value)), Type::Int(int)) = (found, expected)
            && !int.contains(value)
        {
            self.error(
                CheckErrorKind::LiteralOutOfRange {
                    value: value.to_string(),
                    expected: int.name(),
                },
                position,
            );
            return;
        }

        if !self.assignable(found, expected)
            && let Some(checked) = found.non_null()
            && self.assignable(&checked, expected)
        {
            self.error(
                CheckErrorKind::MaybeNull {
                    expected: self.type_name(expected),
                    found: self.type_name(found),
                },
                position,
            );
            return;
        }

        if !self.assignable(found, expected) {
            self.error(
                CheckErrorKind::TypeMismatch {
                    expected: self.type_name(expected),
                    found: self.type_name(found),
                    cast_hint: found.is_numeric() && expected.is_numeric(),
                },
                position,
            );
        }
    }

    fn mismatch(&mut self, expected: &str, found: &Type, position: Location) {
        self.error(
            CheckErrorKind::TypeMismatch {
                expected: expected.to_owned(),
                found: self.type_name(found),
                cast_hint: false,
            },
            position,
        );
    }

    fn maybe_null_use(&mut self, action: &'static str, found: &Type, position: Location) {
        self.error(
            CheckErrorKind::MaybeNullUse {
                action,
                found: self.type_name(found),
            },
            position,
        );
    }

    fn check_coerced(&mut self, expression: &Expression, expected: &Type) {
        let found = self.check_expression(expression);
        self.coerce_expression(expression, &found, expected);
    }

    /// `coerce` for an already checked `expression`, explaining that `NULL`
    /// can't be a `*T` or `T[?]`.
    fn coerce_expression(&mut self, expression: &Expression, found: &Type, expected: &Type) {
        if let ExpressionKind::NullLiteralExpression = expression.kind
            && expected.can_be_optional()
        {
            let name = self.type_name(expected);
            self.error(CheckErrorKind::NullForNonNull(name), expression.position);
            return;
        }
        self.coerce(found, expected, expression.position);
        if !matches!(expression.kind, ExpressionKind::NullLiteralExpression) {
            self.note_type_stamp(expression.id, found, expected);
        }
    }

    /// Notes expression `id` as stamping the `_typeinfo` of what it points
    /// at if it converts a `*void` to a pointer to a reflected type.
    fn note_type_stamp(&mut self, id: usize, from: &Type, to: &Type) {
        if !(from.is_void_pointer() || from.is_optional_void_pointer()) {
            return;
        }
        let to = to.non_null().unwrap_or_else(|| to.clone());
        let Type::Pointer(pointee) = to else {
            return;
        };
        let reflected = match *pointee {
            Type::Struct(id) => self.program.structs[id].reflected,
            Type::Enum(id) => self.program.enums[id].reflected,
            _ => false,
        };
        if reflected {
            self.program.type_stamps.insert(id, *pointee);
        }
    }

    fn check_condition(&mut self, condition: &Expression) {
        self.check_coerced(condition, &Type::Bool);
    }

    /// Whether `value as to` is allowed: any implicit conversion, plus
    /// conversions between numbers, from `bool` or a field-less enum to an
    /// integer, between pointers, and between pointers and `usize`. A `?T`
    /// casts to whatever a `T` does, which asserts that it isn't NULL.
    fn castable(&self, from: &Type, to: &Type) -> bool {
        if self.assignable(from, to) || (from.is_numeric() && to.is_numeric()) {
            return true;
        }
        if let Some(checked) = from.non_null()
            && self.castable(&checked, to)
        {
            return true;
        }
        match (from, to) {
            (Type::Bool, Type::Int(_)) => true,
            (Type::Enum(id), Type::Int(_)) => !self.program.enums[*id].has_data(),
            (Type::Pointer(_) | Type::Reference(_), Type::Pointer(_) | Type::Optional(_)) => true,
            // Functions aren't data, so only `*void` stands for either
            (Type::Function { .. }, Type::Function { .. }) => true,
            (Type::Function { .. }, to) => {
                to.is_void_pointer()
                    || to.is_optional_void_pointer()
                    || matches!(to, Type::Int(int) if int.pointer_sized)
                    || to
                        .non_null()
                        .is_some_and(|to| matches!(to, Type::Function { .. }))
            }
            (from, Type::Function { .. }) => {
                from.is_void_pointer() || matches!(from, Type::Int(int) if int.pointer_sized)
            }
            (from, Type::Optional(to)) if matches!(**to, Type::Function { .. }) => {
                from.is_void_pointer() || matches!(from, Type::Int(int) if int.pointer_sized)
            }
            (Type::Pointer(_), Type::Int(int))
            | (Type::Int(int), Type::Pointer(_) | Type::Optional(_)) => int.pointer_sized,
            _ => false,
        }
    }

    /// The type both operands of an arithmetic or comparison operator are
    /// converted to, reporting untyped literals that don't fit it.
    fn unify_numeric(
        &mut self,
        left: &Type,
        right: &Type,
        left_position: Location,
        right_position: Location,
    ) -> Option<Type> {
        let common = common_numeric(left, right)?;
        if !common.is_untyped() {
            if left.is_untyped() {
                self.coerce(left, &common, left_position);
            }
            if right.is_untyped() {
                self.coerce(right, &common, right_position);
            }
        }
        Some(common)
    }

    // -------------------------------------------------------------------------
    // Variables and flow
    // -------------------------------------------------------------------------

    /// Creates a variable without making its name visible yet.
    fn new_variable(&mut self, name: &str, ty: Type, constant: bool, position: Location) -> usize {
        let id = self.program.variables.len();
        self.program.variables.push(VariableInfo {
            name: name.to_owned(),
            position,
            ty,
            constant,
            global: self.function_depth() == 0,
            path: if self.function_depth() == 0 {
                self.namespace.clone()
            } else {
                Vec::new()
            },
            module: None,
            public: false,
            c_name: None,
            value: None,
        });
        id
    }

    /// Makes variable `id` visible in the current scope.
    fn bind_variable(&mut self, id: usize, position: Location) {
        let info = &self.program.variables[id];
        let name = info.name.clone();
        let variable = Variable {
            id,
            ty: info.ty.clone(),
            constant: info.constant,
            depth: self.function_depth(),
        };
        self.declare(&name, Symbol::Variable(variable), position);
    }

    fn declare_variable(
        &mut self,
        name: &str,
        ty: Type,
        constant: bool,
        assigned: bool,
        position: Location,
    ) -> usize {
        let id = self.new_variable(name, ty, constant, position);
        self.bind_variable(id, position);
        if assigned {
            self.mark_assigned(id);
        }
        id
    }

    fn mark_assigned(&mut self, id: usize) {
        if let Some(facts) = &mut self.flow {
            facts.assigned.insert(id);
            facts.freed.remove(&id);
        }
    }

    /// Reports an error if `variable` belongs to an enclosing function.
    fn check_capture(&mut self, name: &str, variable: &Variable, position: Location) -> bool {
        let captured = variable.depth != 0 && variable.depth != self.function_depth();
        if captured {
            self.error(CheckErrorKind::Captured(name.to_owned()), position);
        }
        !captured
    }

    fn read_variable(&mut self, name: &str, variable: &Variable, position: Location) -> Type {
        if !self.check_capture(name, variable, position) {
            return variable.ty.clone();
        }

        // Globals start out zeroed, so only locals are tracked
        let unassigned = variable.depth != 0
            && self
                .flow
                .as_ref()
                .is_some_and(|facts| !facts.assigned.contains(&variable.id));
        if unassigned {
            self.error(CheckErrorKind::MaybeUnassigned(name.to_owned()), position);
            // Report it once, not at every later read
            self.mark_assigned(variable.id);
        }

        let freed = self
            .flow
            .as_ref()
            .and_then(|facts| facts.freed.get(&variable.id).copied());
        if let Some(freed) = freed {
            self.error(
                CheckErrorKind::UsedAfterLoop {
                    name: name.to_owned(),
                    line: freed.start.line + 1,
                },
                position,
            );
            // Report it once, not at every later read
            if let Some(facts) = &mut self.flow {
                facts.freed.remove(&variable.id);
            }
        }

        // A `?T` checked against NULL is a `T`
        let checked = self
            .flow
            .as_ref()
            .is_some_and(|facts| facts.non_null.contains(&variable.id));
        if checked && let Some(non_null) = variable.ty.non_null() {
            return non_null;
        }
        variable.ty.clone()
    }

    /// Whether a zeroed `ty` would break its promise not to be NULL: it is
    /// or holds, not behind a pointer, a pointer, reference, `T[?]`,
    /// function or generator. `seen` stops at structs already looked at.
    fn holds_non_null(&self, ty: &Type, seen: &mut HashSet<usize>) -> bool {
        match ty {
            Type::Pointer(_)
            | Type::Reference(_)
            | Type::Function { .. }
            | Type::Iterator(_)
            | Type::Array { size: None, .. } => true,
            Type::Array { element, .. } => self.holds_non_null(element, seen),
            // A zeroed reflected value still has its `_typeinfo` set
            Type::Struct(id) if seen.insert(*id) => self.program.structs[*id]
                .fields
                .iter()
                .any(|(name, field)| name != TYPEINFO_FIELD && self.holds_non_null(field, seen)),
            // Zeroed, it's the first variant, with its data zeroed
            Type::Enum(id) => match self.program.enums[*id].variants.first() {
                Some((_, VariantShape::Tuple(types))) => {
                    types.iter().any(|ty| self.holds_non_null(ty, seen))
                }
                Some((_, VariantShape::Struct(fields))) => {
                    fields.iter().any(|(_, ty)| self.holds_non_null(ty, seen))
                }
                _ => false,
            },
            _ => false,
        }
    }

    /// Whether variable `id` is a `?T` that checking against NULL narrows to
    /// a `T`: a local whose address isn't taken. Globals could be changed
    /// by any call.
    fn narrowable(&self, id: usize) -> bool {
        let info = &self.program.variables[id];
        let address_taken = self
            .context
            .function
            .as_ref()
            .is_some_and(|function| function.address_taken.contains(&info.name));
        !info.global && matches!(info.ty, Type::Optional(_)) && !address_taken
    }

    /// Records whether variable `id`, just assigned a value of type `ty`,
    /// may be NULL.
    fn track_null(&mut self, id: usize, ty: &Type) {
        let narrowable = self.narrowable(id);
        if let Some(facts) = &mut self.flow {
            if narrowable && is_non_null(ty) {
                facts.non_null.insert(id);
            } else {
                facts.non_null.remove(&id);
            }
        }
    }

    /// The variables that `condition` shows aren't NULL when it's true, and
    /// those it shows aren't when it's false: `p != NULL`, `p == NULL`, and
    /// combinations of them with `&&`, `||` and `!`.
    fn null_checks(&self, condition: &Expression) -> (Vec<usize>, Vec<usize>) {
        match &condition.kind {
            ExpressionKind::BinaryExpression {
                operator: operator @ (BinaryOperator::Eq | BinaryOperator::Neq),
                left,
                right,
            } => {
                let is_null =
                    |e: &Expression| matches!(e.kind, ExpressionKind::NullLiteralExpression);
                let checked = match (is_null(left), is_null(right)) {
                    (false, true) => self.checked_variable(left),
                    (true, false) => self.checked_variable(right),
                    _ => None,
                };
                match (checked, operator) {
                    (Some(id), BinaryOperator::Neq) => (vec![id], Vec::new()),
                    (Some(id), _) => (Vec::new(), vec![id]),
                    (None, _) => Default::default(),
                }
            }
            ExpressionKind::BinaryExpression {
                operator: BinaryOperator::LogicalAnd,
                left,
                right,
            } => {
                let (mut when_true, _) = self.null_checks(left);
                when_true.extend(self.null_checks(right).0);
                (when_true, Vec::new())
            }
            ExpressionKind::BinaryExpression {
                operator: BinaryOperator::LogicalOr,
                left,
                right,
            } => {
                let (_, mut when_false) = self.null_checks(left);
                when_false.extend(self.null_checks(right).1);
                (Vec::new(), when_false)
            }
            ExpressionKind::UnaryExpression {
                operator: UnaryOperator::Not,
                operand,
            } => {
                let (when_true, when_false) = self.null_checks(operand);
                (when_false, when_true)
            }
            _ => Default::default(),
        }
    }

    /// The variable `e` names, if it's one a NULL check narrows.
    fn checked_variable(&self, e: &Expression) -> Option<usize> {
        let ExpressionKind::IdentifierExpression { .. } = e.kind else {
            return None;
        };
        match self.program.resolutions.get(&e.id) {
            Some(Resolution::Variable(id)) if self.narrowable(*id) => Some(*id),
            _ => None,
        }
    }

    /// Before checking a loop, drops what's known not to be NULL about the
    /// variables it assigns, unless that still holds when the loop comes
    /// back around: `a = b` keeps `a` not NULL if `b` isn't, but `a = NULL`
    /// doesn't, and a use earlier in the body would see it on the next
    /// iteration. `iteration` checks one pass through the loop from the
    /// current state and returns the state where the next one starts. It's
    /// run as a trial and undone, dropping what didn't hold, until all that's
    /// assumed does. Loops that assign no checked variable skip the trial.
    fn settle_loop<'a>(
        &mut self,
        parts: impl IntoIterator<Item = &'a Expression>,
        iteration: impl Fn(&mut Self) -> Flow,
    ) {
        let parts: Vec<&Expression> = parts.into_iter().collect();
        self.settle_non_null(parts.iter().copied(), &iteration);
        self.settle_freed(parts, &iteration);
    }

    /// Before checking a loop that loops over generator variables, marks as
    /// freed at its start those a previous pass may have freed, until that
    /// holds when the loop comes back around.
    fn settle_freed<'a>(
        &mut self,
        parts: impl IntoIterator<Item = &'a Expression>,
        iteration: &impl Fn(&mut Self) -> Flow,
    ) {
        if !loops_over_variables(parts) {
            return;
        }
        loop {
            if self.flow.is_none() {
                return;
            }
            let saved = self.clone();
            let next = iteration(self);
            *self = saved;
            let Some(next) = next else {
                return;
            };
            let Some(facts) = &mut self.flow else {
                return;
            };
            let before = facts.freed.len();
            for (variable, position) in next.freed {
                facts.freed.entry(variable).or_insert(position);
            }
            if facts.freed.len() == before {
                return;
            }
        }
    }

    fn settle_non_null<'a>(
        &mut self,
        parts: impl IntoIterator<Item = &'a Expression>,
        iteration: &impl Fn(&mut Self) -> Flow,
    ) {
        let names = assigned_names(parts);
        let Some(facts) = &self.flow else {
            return;
        };
        let mut assumed: Vec<usize> = facts
            .non_null
            .iter()
            .copied()
            .filter(|id| names.contains(&self.program.variables[*id].name))
            .collect();

        while !assumed.is_empty() {
            let saved = self.clone();
            let next = iteration(self);
            *self = saved;

            // No way back around means nothing has to hold
            let Some(next) = next else {
                return;
            };
            let lost: Vec<usize> = assumed
                .iter()
                .copied()
                .filter(|id| !next.non_null.contains(id))
                .collect();
            if lost.is_empty() {
                return;
            }
            assumed.retain(|id| !lost.contains(id));
            if let Some(facts) = &mut self.flow {
                for id in &lost {
                    facts.non_null.remove(id);
                }
            }
        }
    }

    fn push_frame(&mut self, repeats: bool) {
        self.context.frames.push(Frame {
            repeats,
            ..Frame::default()
        });
    }

    fn pop_frame(&mut self) -> Frame {
        self.context.frames.pop().expect("frames are balanced")
    }

    // -------------------------------------------------------------------------
    // Expressions
    // -------------------------------------------------------------------------

    fn check_block(&mut self, block: &Block) -> Type {
        self.with_scope(|checker| checker.check_block_contents(block))
    }

    /// Checks a block's statements in the current scope, for blocks that share
    /// a scope with something declared just outside them, like a function's
    /// parameters.
    fn check_block_contents(&mut self, block: &Block) -> Type {
        self.declare_items(block.body.iter().chain(block.result.as_deref()));
        for expression in &block.body {
            self.check_expression(expression);
        }
        match &block.result {
            Some(result) if self.program.implicit_returns.contains(&result.id) => {
                self.check_implicit_return(result)
            }
            Some(result) => self.check_expression(result),
            None if self.flow.is_none() => Type::Never,
            None => Type::Void,
        }
    }

    /// Checks `expression` and records its type.
    fn check_expression(&mut self, expression: &Expression) -> Type {
        let ty = self.check_expression_kind(expression);
        self.program.types.insert(expression.id, ty.clone());
        ty
    }

    fn check_expression_kind(&mut self, expression: &Expression) -> Type {
        let position = expression.position;
        let id = expression.id;

        match &expression.kind {
            // Declared up front by `declare_items`, and has no body
            ExpressionKind::ExternFunctionDeclarationExpression { .. } => Type::Void,
            ExpressionKind::CompileIfExpression {
                branches,
                otherwise,
            } => self.check_compile_if(id, branches, otherwise.as_ref()),
            ExpressionKind::StaticAssertExpression {
                condition,
                message,
                text,
            } => {
                self.check_static_assert(condition, message.as_deref(), text);
                Type::Void
            }
            ExpressionKind::NamespaceExpression { path, items, .. } => {
                // Misplaced ones were reported by `declare_items`
                if self.at_top_level() {
                    let mut full = self.namespace.clone();
                    full.extend(path.iter().cloned());
                    self.with_namespace(&full, |checker| checker.check_items(items));
                }
                Type::Void
            }
            // Declared up front by `declare_items`
            ExpressionKind::ImportExpression { .. }
            | ExpressionKind::StructDeclarationExpression { .. }
            | ExpressionKind::EnumDeclarationExpression { .. } => Type::Void,
            ExpressionKind::TypeExpression { typeinfo } => {
                self.resolve_type(typeinfo, position);
                Type::Unknown
            }
            ExpressionKind::StringLiteralExpression { value } => Type::Array {
                // Null-terminated
                element: Box::new(Type::Int(IntType::new(false, 8))),
                size: Some(value.len() as u64 + 1),
            },
            ExpressionKind::IntegerLiteralExpression {
                size,
                signed,
                value,
                suffixed,
                ..
            } => {
                let value = BigInt::from(value.clone());
                if !suffixed {
                    return Type::UntypedInt(Some(value));
                }
                let int = IntType::new(*signed, *size);
                if !int.contains(&value) {
                    self.error(
                        CheckErrorKind::LiteralOutOfRange {
                            value: value.to_string(),
                            expected: int.name(),
                        },
                        position,
                    );
                }
                Type::Int(int)
            }
            ExpressionKind::FloatLiteralExpression { size, suffixed, .. } => {
                if *suffixed {
                    Type::Float(*size)
                } else {
                    Type::UntypedFloat
                }
            }
            ExpressionKind::BooleanLiteralExpression { .. } => Type::Bool,
            ExpressionKind::NullLiteralExpression => Type::optional_void_pointer(),
            ExpressionKind::LayoutExpression {
                query,
                typeinfo,
                value,
            } => {
                let as_type = typeinfo
                    .as_ref()
                    .filter(|typeinfo| value.is_none() || self.names_type(typeinfo, position));
                let ty = match (as_type, value) {
                    (Some(typeinfo), _) => self.resolve_type(typeinfo, position),
                    (None, Some(value)) => match self.check_expression(value) {
                        // Measured as it would be stored without context
                        Type::UntypedInt(_) => Type::Int(IntType::S32),
                        Type::UntypedFloat => Type::Float(64),
                        ty => ty,
                    },
                    (None, None) => Type::Unknown,
                };
                match (query, &ty) {
                    (_, Type::Unknown)
                    | (LayoutQuery::CountOf, Type::Array { size: Some(_), .. }) => {}
                    (LayoutQuery::CountOf, _) => {
                        let name = self.type_name(&ty);
                        self.error(CheckErrorKind::CountOfNeedsArray(name), position);
                    }
                    (_, Type::Void | Type::Never) => {
                        let name = self.type_name(&ty);
                        self.error(CheckErrorKind::NoSize(name), position);
                    }
                    _ => {}
                }
                self.program.layouts.insert(id, ty);
                Type::Int(IntType::USIZE)
            }
            ExpressionKind::OffsetOfExpression { typeinfo, field } => {
                let ty = self.resolve_type(typeinfo, position);
                match &ty {
                    Type::Struct(struct_id) => {
                        let definition = &self.program.structs[*struct_id];
                        if !definition.fields.iter().any(|(name, _)| name == field) {
                            let container = definition.name.clone();
                            let field = field.clone();
                            self.error(CheckErrorKind::UnknownField { container, field }, position);
                        }
                    }
                    Type::Unknown => {}
                    _ => {
                        let name = self.type_name(&ty);
                        self.error(CheckErrorKind::NotAStruct(name), position);
                    }
                }
                self.program.layouts.insert(id, ty);
                Type::Int(IntType::USIZE)
            }
            ExpressionKind::TypeInfoExpression { typeinfo } => {
                let ty = match typeinfo {
                    // `typeinfo(void)` describes nothing, as `*void` points at it
                    TypeInfo::NamedType { name } if name == "void" => Type::Void,
                    _ => self.resolve_type(typeinfo, position),
                };
                self.program.type_infos.insert(id, ty);
                self.type_info_pointer(position)
            }
            ExpressionKind::IdentifierExpression { name } => {
                self.check_value_path(name, id, position)
            }
            ExpressionKind::AtExpression => match self.context.initializers.last().cloned() {
                None => {
                    self.misplaced(Construct::At, position);
                    Type::Unknown
                }
                Some((None, _)) => {
                    self.error(CheckErrorKind::AtNeedsType, position);
                    Type::Unknown
                }
                Some((Some(ty), variable)) => {
                    self.program.at_targets.insert(id, variable);
                    ty
                }
            },
            ExpressionKind::FunctionDeclarationExpression {
                name, params, body, ..
            } => {
                // A `const fn` may have been checked for a constant
                // expression that calls it
                if let Some(&function) = self.function_ids.get(&id)
                    && self.checked_functions.insert(id)
                {
                    self.check_function(function, name, params, body, position);
                    if self.program.functions[function].constant {
                        self.check_const_body(name, body);
                    }
                }
                Type::Void
            }
            ExpressionKind::LetExpression { .. } if self.checked_constants.contains(&id) => {
                Type::Void
            }
            ExpressionKind::LetExpression {
                public,
                abi,
                constant,
                name,
                typeinfo,
                value,
                ..
            } => {
                self.check_let(
                    *public,
                    abi.as_deref(),
                    *constant,
                    name,
                    typeinfo.as_ref(),
                    value.as_deref(),
                    id,
                    position,
                );
                Type::Void
            }
            ExpressionKind::StructLiteralExpression { name, fields } => {
                let (expected, ty) = match self.resolve_path(name, position) {
                    Some(Resolved::Symbol(Symbol::Struct(struct_id)))
                        if self.program.structs[struct_id].opaque =>
                    {
                        let name = self.program.structs[struct_id].name.clone();
                        self.error(CheckErrorKind::OpaqueByValue(name), position);
                        (None, Type::Unknown)
                    }
                    Some(Resolved::Symbol(Symbol::Struct(struct_id))) => {
                        self.program
                            .resolutions
                            .insert(id, Resolution::Struct(struct_id));
                        let fields = self.program.structs[struct_id].fields.clone();
                        (Some(fields), Type::Struct(struct_id))
                    }
                    Some(Resolved::Variant {
                        enum_id,
                        index,
                        shape: VariantShape::Struct(fields),
                        ..
                    }) => {
                        self.program
                            .resolutions
                            .insert(id, Resolution::Variant { enum_id, index });
                        (Some(fields), Type::Enum(enum_id))
                    }
                    Some(Resolved::Variant { path, shape, .. }) => {
                        let style = shape.style();
                        self.error(CheckErrorKind::VariantStyle { path, style }, position);
                        (None, Type::Unknown)
                    }
                    Some(Resolved::Symbol(_)) => {
                        self.error(CheckErrorKind::NotAStruct(name.clone()), position);
                        (None, Type::Unknown)
                    }
                    None => (None, Type::Unknown),
                };

                let given: Vec<_> = fields
                    .iter()
                    .map(|field| (field.name.as_str(), field.value.position))
                    .collect();
                // `_typeinfo` is set by the literal itself
                let header = matches!(ty, Type::Struct(struct_id) if self.program.structs[struct_id].reflected);
                if header
                    && let Some(field) = fields.iter().find(|field| field.name == TYPEINFO_FIELD)
                {
                    self.error(CheckErrorKind::AssignTypeInfo, field.value.position);
                }
                let names: Option<Vec<String>> = expected.as_ref().map(|fields| {
                    fields
                        .iter()
                        .skip(usize::from(header))
                        .map(|(name, _)| name.clone())
                        .collect()
                });
                let given: Vec<_> = given
                    .into_iter()
                    .filter(|(field, _)| !header || *field != TYPEINFO_FIELD)
                    .collect();
                self.check_field_names(name, &given, names.as_deref(), true, position);

                for field in fields {
                    let field_type = expected.as_ref().and_then(|expected| {
                        expected
                            .iter()
                            .find(|(name, _)| *name == field.name)
                            .map(|(_, ty)| ty.clone())
                    });
                    match field_type {
                        Some(field_type) => self.check_coerced(&field.value, &field_type),
                        None => {
                            self.check_expression(&field.value);
                        }
                    }
                }

                ty
            }
            ExpressionKind::BlockExpression { block } => self.check_block(block),
            ExpressionKind::AssignmentExpression {
                operator,
                target,
                value,
            } => {
                // A plain `x = ...` writes `x` without reading it
                let (target_type, variable) = self.check_place(target, operator.is_some());
                let value_type = self.check_expression(value);

                let stored = match operator {
                    None => {
                        self.coerce_expression(value, &value_type, &target_type);
                        value_type
                    }
                    Some(operator) => {
                        let result = self.binary_result(
                            *operator,
                            &target_type,
                            &value_type,
                            id,
                            (target.position, value.position),
                            position,
                        );
                        self.coerce(&result, &target_type, value.position);
                        result
                    }
                };

                if let Some(id) = variable {
                    self.mark_assigned(id);
                    self.track_null(id, &stored);
                }
                Type::Void
            }
            ExpressionKind::CastExpression { value, typeinfo } => {
                let from = self.check_expression(value);
                let to = self.resolve_type(typeinfo, position);
                if !self.castable(&from, &to) {
                    self.error(
                        CheckErrorKind::InvalidCast {
                            from: self.type_name(&from),
                            to: self.type_name(&to),
                        },
                        position,
                    );
                } else if !matches!(value.kind, ExpressionKind::NullLiteralExpression) {
                    self.note_type_stamp(id, &from, &to);
                }
                to
            }
            ExpressionKind::BinaryExpression {
                operator: operator @ (BinaryOperator::LogicalAnd | BinaryOperator::LogicalOr),
                left,
                ..
            } if self.constant_depth > 0
                && {
                    // In a constant expression, a left side that decides the
                    // result means the right isn't checked, so
                    // `defined(DEBUG) && DEBUG` works without `-D DEBUG`
                    let left_type = self.check_expression(left);
                    left_type == Type::Bool
                        && matches!(
                            self.evaluate(left),
                            Ok(ConstValue::Bool(value)) if value == (*operator == BinaryOperator::LogicalOr)
                        )
                } =>
            {
                Type::Bool
            }
            ExpressionKind::BinaryExpression {
                operator,
                left,
                right,
            } => {
                let left_type = match self.program.types.get(&left.id) {
                    // Checked by the guard above
                    Some(ty) if self.constant_depth > 0 => ty.clone(),
                    _ => self.check_expression(left),
                };
                let right_type = match operator {
                    // The right side only runs if the left is true (or false,
                    // for `||`), so `p != NULL && *p == 0` is fine
                    BinaryOperator::LogicalAnd | BinaryOperator::LogicalOr => {
                        let (when_true, when_false) = self.null_checks(left);
                        let skipped = self.flow.clone();
                        let checked = match operator {
                            BinaryOperator::LogicalAnd => when_true,
                            _ => when_false,
                        };
                        assume_non_null(&mut self.flow, &checked);
                        let ty = self.check_expression(right);
                        self.flow = meet(skipped, self.flow.take());
                        ty
                    }
                    _ => self.check_expression(right),
                };
                self.binary_result(
                    *operator,
                    &left_type,
                    &right_type,
                    id,
                    (left.position, right.position),
                    position,
                )
            }
            ExpressionKind::UnaryExpression { operator, operand } => {
                let ty = self.check_expression(operand);
                let function_name =
                    matches!(
                        self.program.resolutions.get(&operand.id),
                        Some(Resolution::Function(_))
                    ) && matches!(operand.kind, ExpressionKind::IdentifierExpression { .. });
                self.unary_result(*operator, ty, function_name, position)
            }
            ExpressionKind::CallExpression { callee, args } => {
                match self.check_defined(expression, callee, args) {
                    Some(ty) => ty,
                    None => self.check_call(callee, args, position),
                }
            }
            ExpressionKind::IndexExpression { target, index } => {
                let target_type = self.check_expression(target);
                let index_type = self.check_expression(index);
                if !index_type.is_integer() && index_type != Type::Unknown {
                    self.mismatch("integer", &index_type, index.position);
                }

                match strip_references(target_type) {
                    Type::Array { element, .. } | Type::Pointer(element) => *element,
                    Type::Unknown => Type::Unknown,
                    other @ Type::Optional(_) => {
                        self.maybe_null_use("index into", &other, position);
                        Type::Unknown
                    }
                    other => {
                        let name = self.type_name(&other);
                        self.error(CheckErrorKind::NotIndexable(name), position);
                        Type::Unknown
                    }
                }
            }
            ExpressionKind::MemberExpression { target, member } => {
                let target_type = strip_references(self.check_expression(target));
                let field = match &target_type {
                    Type::Struct(struct_id) => self.program.structs[*struct_id]
                        .fields
                        .iter()
                        .find(|(name, _)| name == member)
                        .map(|(_, ty)| ty.clone()),
                    // Every reflected value starts with `_typeinfo`
                    Type::Enum(_) | Type::Any
                        if member == TYPEINFO_FIELD && self.reflected(&target_type) =>
                    {
                        Some(self.type_info_pointer(position))
                    }
                    Type::Unknown => return Type::Unknown,
                    Type::Optional(_) => {
                        self.maybe_null_use("access fields of", &target_type, position);
                        return Type::Unknown;
                    }
                    _ => None,
                };

                field.unwrap_or_else(|| {
                    self.error(
                        CheckErrorKind::UnknownField {
                            container: self.type_name(&target_type),
                            field: member.clone(),
                        },
                        position,
                    );
                    Type::Unknown
                })
            }
            ExpressionKind::IfExpression {
                condition,
                then,
                otherwise,
            } => {
                self.check_condition(condition);
                let (when_true, when_false) = self.null_checks(condition);

                let before = self.flow.clone();
                assume_non_null(&mut self.flow, &when_true);
                let then_type = self.check_block(then);
                let after_then = std::mem::replace(&mut self.flow, before);
                assume_non_null(&mut self.flow, &when_false);

                match otherwise {
                    Some(otherwise) => {
                        let otherwise_type = self.check_expression(otherwise);
                        self.flow = meet(after_then, self.flow.take());
                        self.join_branches(then_type, otherwise_type)
                    }
                    None => {
                        self.flow = meet(after_then, self.flow.take());
                        Type::Void
                    }
                }
            }
            ExpressionKind::SwitchExpression {
                subject,
                cases,
                default,
            } => {
                self.check_switch(subject, cases, default.as_ref());
                Type::Void
            }
            ExpressionKind::WhileExpression { condition, body } => {
                let check_condition = |checker: &mut Self| {
                    checker.check_condition(condition);
                    checker.null_checks(condition)
                };
                self.settle_loop(
                    std::iter::once(&**condition).chain(block_expressions(body)),
                    |checker| {
                        let (when_true, _) = check_condition(checker);
                        assume_non_null(&mut checker.flow, &when_true);
                        checker.push_frame(true);
                        checker.check_block(body);
                        let frame = checker.pop_frame();
                        meet(checker.flow.take(), frame.continues)
                    },
                );
                self.check_condition(condition);
                let (when_true, when_false) = self.null_checks(condition);

                // The body may not run at all
                let before = self.flow.clone();
                assume_non_null(&mut self.flow, &when_true);
                self.push_frame(true);
                self.check_block(body);
                let frame = self.pop_frame();
                self.flow = before;
                assume_non_null(&mut self.flow, &when_false);
                self.flow = meet(self.flow.take(), frame.breaks);
                Type::Void
            }
            ExpressionKind::LoopExpression { body } => {
                self.settle_loop(block_expressions(body), |checker| {
                    checker.push_frame(true);
                    checker.check_block(body);
                    let frame = checker.pop_frame();
                    meet(checker.flow.take(), frame.continues)
                });
                self.push_frame(true);
                self.check_block(body);
                let frame = self.pop_frame();

                // The only way out is a `break`
                self.flow = frame.breaks;
                if self.flow.is_none() {
                    Type::Never
                } else {
                    Type::Void
                }
            }
            ExpressionKind::DoExpression { body, condition } => {
                // Only `do ... while` repeats, so a bare `do` can be left with
                // `break` but not continued
                if let Some(condition) = condition {
                    self.settle_loop(
                        block_expressions(body).chain(std::iter::once(&**condition)),
                        |checker| {
                            checker.push_frame(true);
                            checker.check_block(body);
                            let frame = checker.pop_frame();
                            checker.flow = meet(checker.flow.take(), frame.continues);
                            checker.check_condition(condition);
                            let (when_true, _) = checker.null_checks(condition);
                            assume_non_null(&mut checker.flow, &when_true);
                            checker.flow.take()
                        },
                    );
                }
                self.push_frame(condition.is_some());
                self.check_block(body);
                let frame = self.pop_frame();

                if let Some(condition) = condition {
                    self.flow = meet(self.flow.take(), frame.continues);
                    self.check_condition(condition);
                    let (_, when_false) = self.null_checks(condition);
                    assume_non_null(&mut self.flow, &when_false);
                }
                self.flow = meet(self.flow.take(), frame.breaks);
                Type::Void
            }
            ExpressionKind::ForExpression {
                binding,
                iterable,
                body,
            } => {
                let item = match self.check_expression(iterable) {
                    Type::Iterator(item) => *item,
                    Type::Unknown => Type::Unknown,
                    other => {
                        let name = self.type_name(&other);
                        self.error(CheckErrorKind::NotIterable(name), iterable.position);
                        Type::Unknown
                    }
                };

                // The local variable holding the generator, if it's one
                let looped = match (&iterable.kind, self.program.resolutions.get(&iterable.id)) {
                    (
                        ExpressionKind::IdentifierExpression { name },
                        Some(&Resolution::Variable(variable)),
                    ) if !self.program.variables[variable].global => Some((variable, name.clone())),
                    _ => None,
                };
                if let Some((variable, name)) = &looped
                    && let Some(&(_, outer)) = self
                        .context
                        .looped
                        .iter()
                        .find(|(looped, _)| looped == variable)
                {
                    self.error(
                        CheckErrorKind::LoopedTwice {
                            name: name.clone(),
                            line: outer.start.line + 1,
                        },
                        iterable.position,
                    );
                }

                let iterate = |checker: &mut Self| {
                    if let Some((variable, _)) = &looped {
                        checker.context.looped.push((*variable, iterable.position));
                    }
                    let frame = checker.with_scope(|checker| {
                        let variable =
                            checker.declare_variable(binding, item.clone(), false, true, position);
                        checker.program.declarations.insert(id, variable);
                        checker.push_frame(true);
                        checker.check_block_contents(body);
                        checker.pop_frame()
                    });
                    if looped.is_some() {
                        checker.context.looped.pop();
                    }
                    frame
                };
                self.settle_loop(block_expressions(body), |checker| {
                    let frame = iterate(checker);
                    meet(checker.flow.take(), frame.continues)
                });

                // The body may not run at all
                let before = self.flow.clone();
                let frame = iterate(self);
                self.flow = meet(before, frame.breaks);

                // The loop frees the generator when it ends, so a variable
                // holding it can't be used again until it's reassigned
                if let Some((variable, _)) = looped
                    && let Some(facts) = &mut self.flow
                {
                    facts.freed.insert(variable, iterable.position);
                }
                Type::Void
            }
            ExpressionKind::ForClauseExpression {
                init,
                condition,
                step,
                each,
                body,
            } => self.with_scope(|checker| {
                if let Some(init) = init {
                    checker.check_expression(init);
                }
                let check_condition = |checker: &mut Self| match condition {
                    Some(condition) => {
                        checker.check_condition(condition);
                        checker.null_checks(condition)
                    }
                    None => Default::default(),
                };
                // The body and then the step, starting after the condition
                let check_body = |checker: &mut Self| {
                    checker.push_frame(true);
                    checker.with_scope(|checker| {
                        if let Some(each) = each {
                            checker.check_expression(each);
                        }
                        checker.check_block_contents(body);
                    });
                    let mut frame = checker.pop_frame();
                    checker.flow = meet(checker.flow.take(), frame.continues.take());
                    if let Some(step) = step {
                        checker.check_expression(step);
                    }
                    frame
                };
                checker.settle_loop(
                    [condition, step, each]
                        .into_iter()
                        .filter_map(Option::as_deref)
                        .chain(block_expressions(body)),
                    |checker| {
                        let (when_true, _) = check_condition(checker);
                        assume_non_null(&mut checker.flow, &when_true);
                        check_body(checker);
                        checker.flow.take()
                    },
                );
                let (when_true, when_false) = check_condition(checker);

                // Leaving the loop happens when the condition fails, which may
                // be before the body ever runs
                let mut after_condition = checker.flow.clone();
                assume_non_null(&mut after_condition, &when_false);
                assume_non_null(&mut checker.flow, &when_true);
                let frame = check_body(checker);

                // Without a condition, only `break` leaves the loop
                checker.flow = match condition {
                    Some(_) => meet(after_condition, frame.breaks),
                    None => frame.breaks,
                };
                if checker.flow.is_none() {
                    Type::Never
                } else {
                    Type::Void
                }
            }),
            ExpressionKind::IncrementExpression { target, decrement } => {
                let (ty, _) = self.check_place(target, true);
                if let Type::Optional(_) = ty {
                    self.maybe_null_use("step", &ty, position);
                } else if !ty.is_integer()
                    && ty
                        .element()
                        .is_none_or(|element| self.opaque_value(&element).is_some())
                    && ty != Type::Unknown
                {
                    self.error(
                        CheckErrorKind::InvalidOperand {
                            operator: if *decrement { "--" } else { "++" },
                            operand: self.type_name(&ty),
                        },
                        position,
                    );
                }
                Type::Void
            }
            ExpressionKind::ReturnExpression { value } => {
                self.check_return(value.as_deref(), position);
                self.flow = None;
                Type::Never
            }
            ExpressionKind::YieldExpression { value } => {
                let yield_type = self
                    .context
                    .function
                    .as_ref()
                    .and_then(|function| function.yield_type.clone());
                match yield_type {
                    Some(yield_type) => self.check_coerced(value, &yield_type),
                    None => {
                        self.misplaced(Construct::Yield, position);
                        self.check_expression(value);
                    }
                }
                Type::Void
            }
            ExpressionKind::BreakExpression => {
                let assigned = self.flow.take();
                match self.context.frames.last_mut() {
                    Some(frame) => frame.breaks = meet(frame.breaks.take(), assigned),
                    None => self.misplaced(Construct::Break, position),
                }
                Type::Never
            }
            ExpressionKind::ContinueExpression => {
                let assigned = self.flow.take();
                match self
                    .context
                    .frames
                    .iter_mut()
                    .rev()
                    .find(|frame| frame.repeats)
                {
                    Some(frame) => frame.continues = meet(frame.continues.take(), assigned),
                    None => self.misplaced(Construct::Continue, position),
                }
                Type::Never
            }
        }
    }

    fn misplaced(&mut self, construct: Construct, position: Location) {
        self.error(CheckErrorKind::Misplaced(construct), position);
    }

    /// The type of an `if` with an `else`: the branches' common type, or void
    /// if they have none (which is fine when the `if` is used as a statement).
    fn join_branches(&self, a: Type, b: Type) -> Type {
        match (&a, &b) {
            (Type::Never, _) => b,
            (_, Type::Never) => a,
            // `if (c) { p } else { NULL }` may be NULL, but still points to
            // what `p` does
            (ty, null) | (null, ty)
                if null.is_optional_void_pointer()
                    && !ty.is_optional_void_pointer()
                    && (ty.can_be_optional() || matches!(ty, Type::Optional(_))) =>
            {
                let inner = ty.non_null().unwrap_or_else(|| ty.clone());
                Type::Optional(Box::new(inner))
            }
            _ if a.is_numeric() && b.is_numeric() => common_numeric(&a, &b).unwrap_or(Type::Void),
            _ if self.assignable(&a, &b) => b,
            _ if self.assignable(&b, &a) => a,
            _ => Type::Void,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn check_let(
        &mut self,
        public: bool,
        abi: Option<&str>,
        constant: bool,
        name: &str,
        typeinfo: Option<&TypeInfo>,
        value: Option<&Expression>,
        id: usize,
        position: Location,
    ) {
        // `extern "C" let`: a global that C defines, so it has no value here
        if let Some(abi) = abi {
            if abi != "C" {
                self.error(CheckErrorKind::UnknownAbi(abi.to_owned()), position);
            }
            if self.function_depth() != 0 {
                self.error(CheckErrorKind::MisplacedExternGlobal, position);
            }
            if let Some(value) = value {
                self.error(
                    CheckErrorKind::ExternWithValue(name.to_owned()),
                    value.position,
                );
            }
        }
        let declared = typeinfo.map(|typeinfo| self.resolve_type(typeinfo, position));
        // Created before the value is checked so `@` can refer to it, but only
        // visible by name afterwards, unless it's a top-level `const`, which
        // was declared before anything was checked
        let hoisted = self
            .hoisted
            .iter()
            .find(|(let_id, _)| *let_id == id)
            .map(|&(_, variable)| variable);
        let variable =
            hoisted.unwrap_or_else(|| self.new_variable(name, Type::Unknown, constant, position));
        self.program.declarations.insert(id, variable);
        // `let a: u8[4]{0};` is filled by its type's initializer
        let initialized = matches!(
            typeinfo,
            Some(TypeInfo::ArrayType {
                initializer: Some(_),
                ..
            })
        );

        let ty = match value {
            Some(value) => {
                self.context.initializers.push((declared.clone(), variable));
                let found = self.check_expression(value);
                self.context.initializers.pop();

                match declared {
                    Some(declared) => {
                        self.coerce_expression(value, &found, &declared);
                        declared
                    }
                    None => match found {
                        Type::Void => {
                            self.error(CheckErrorKind::NoValue(name.to_owned()), value.position);
                            Type::Unknown
                        }
                        Type::Never => Type::Unknown,
                        // A `const` set to a constant integer stays untyped,
                        // like a literal, so it fits wherever it's used:
                        // `u8[SIZE]`, `index < SIZE` with a `usize`
                        Type::UntypedInt(_)
                            if constant
                                && let Ok(ConstValue::Int(value)) = self.evaluate(value) =>
                        {
                            Type::UntypedInt(Some(value))
                        }
                        found => found.concrete(),
                    },
                }
            }
            None => {
                if constant && abi.is_none() {
                    self.error(
                        CheckErrorKind::ConstantWithoutValue(name.to_owned()),
                        position,
                    );
                }
                declared.unwrap_or_else(|| {
                    self.error(CheckErrorKind::CannotInfer(name.to_owned()), position);
                    Type::Unknown
                })
            }
        };

        // Zeroed, so NULL, which a `*T` can't be
        if value.is_none()
            && abi.is_none()
            && !initialized
            && self.function_depth() == 0
            && self.holds_non_null(&ty, &mut HashSet::new())
        {
            self.error(
                CheckErrorKind::GlobalNeedsValue {
                    name: name.to_owned(),
                    ty: self.type_name(&ty),
                    optional: ty.can_be_optional(),
                },
                position,
            );
        }

        if abi.is_some() {
            self.require_c(&format!("Global '{name}'"), &ty, true, position);
            self.program.variables[variable].c_name = Some(name.to_owned());
        }
        self.program.variables[variable].ty = ty;
        self.program.variables[variable].public = public && self.at_top_level();
        // A `const` set to a constant expression has that value, which other
        // constant expressions can use
        if constant
            && let Some(value) = value
            && let Ok(constant) = self.evaluate(value)
        {
            self.program
                .constant_values
                .insert(value.id, constant.clone());
            self.program.variables[variable].value = Some(constant);
        }
        self.export(public, name, Export::Variable(variable), position);
        if hoisted.is_some() {
            self.checked_constants.insert(id);
            self.refresh_variable(variable);
        } else {
            self.bind_variable(variable, position);
        }
        if value.is_some() || initialized || abi.is_some() {
            self.mark_assigned(variable);
        }
        if let Some(found) = value
            .and_then(|value| self.program.types.get(&value.id))
            .cloned()
        {
            self.track_null(variable, &found);
        }
    }

    /// A name used as a value: it must be a variable, a constant or a field-less
    /// enum variant.
    fn check_value_path(&mut self, name: &str, id: usize, position: Location) -> Type {
        match self.resolve_path(name, position) {
            Some(Resolved::Symbol(Symbol::Variable(variable))) => {
                self.program
                    .resolutions
                    .insert(id, Resolution::Variable(variable.id));
                self.read_variable(name, &variable, position)
            }
            Some(Resolved::Symbol(Symbol::Function(function_id))) => {
                let function = &self.program.functions[function_id];
                // Types don't say that a function takes more arguments
                if function.variadic {
                    self.error(CheckErrorKind::VariadicAsValue(name.to_owned()), position);
                    return Type::Unknown;
                }
                let ty = Type::Function {
                    params: function.params.clone(),
                    result: Box::new(function.return_type.clone().unwrap_or(Type::Void)),
                };
                self.program
                    .resolutions
                    .insert(id, Resolution::Function(function_id));
                ty
            }
            Some(Resolved::Symbol(Symbol::Struct(_) | Symbol::Enum(_) | Symbol::Primitive(_))) => {
                self.error(CheckErrorKind::NotAValue(name.to_owned()), position);
                Type::Unknown
            }
            Some(Resolved::Variant {
                enum_id,
                index,
                shape: VariantShape::Unit,
                ..
            }) => {
                self.program
                    .resolutions
                    .insert(id, Resolution::Variant { enum_id, index });
                Type::Enum(enum_id)
            }
            Some(Resolved::Variant { path, shape, .. }) => {
                let style = shape.style();
                self.error(CheckErrorKind::VariantStyle { path, style }, position);
                Type::Unknown
            }
            None => Type::Unknown,
        }
    }

    /// Checks something being assigned to, returning its type and, if it's a
    /// variable, the variable's id. `read` is set for compound assignments,
    /// which read the old value.
    fn check_place(&mut self, target: &Expression, read: bool) -> (Type, Option<usize>) {
        match &target.kind {
            ExpressionKind::IdentifierExpression { name } => {
                match self.resolve_path(name, target.position) {
                    Some(Resolved::Symbol(Symbol::Variable(variable))) => {
                        self.program
                            .resolutions
                            .insert(target.id, Resolution::Variable(variable.id));
                        if variable.constant {
                            self.error(
                                CheckErrorKind::AssignToConstant(name.clone()),
                                target.position,
                            );
                            // Already an error, so the value isn't checked
                            // against its type too
                            return (Type::Unknown, None);
                        }
                        // `p += 1` reads `p`, which may have been checked
                        // against NULL
                        if read {
                            let ty = self.read_variable(name, &variable, target.position);
                            return (ty, Some(variable.id));
                        }
                        if !self.check_capture(name, &variable, target.position) {
                            return (variable.ty, None);
                        }
                        (variable.ty, Some(variable.id))
                    }
                    None => (Type::Unknown, None),
                    Some(_) => {
                        self.error(CheckErrorKind::InvalidAssignmentTarget, target.position);
                        (Type::Unknown, None)
                    }
                }
            }
            ExpressionKind::MemberExpression { member, .. } if member == TYPEINFO_FIELD => {
                let ty = self.check_expression(target);
                if ty != Type::Unknown {
                    self.error(CheckErrorKind::AssignTypeInfo, target.position);
                }
                (ty, None)
            }
            ExpressionKind::IndexExpression { .. }
            | ExpressionKind::MemberExpression { .. }
            | ExpressionKind::UnaryExpression {
                operator: UnaryOperator::Deref,
                ..
            } => (self.check_expression(target), None),
            _ => {
                self.error(CheckErrorKind::InvalidAssignmentTarget, target.position);
                self.check_expression(target);
                (Type::Unknown, None)
            }
        }
    }

    fn binary_result(
        &mut self,
        operator: BinaryOperator,
        left: &Type,
        right: &Type,
        id: usize,
        (left_position, right_position): (Location, Location),
        position: Location,
    ) -> Type {
        use BinaryOperator as B;

        let comparison = matches!(
            operator,
            B::Eq | B::Neq | B::Lt | B::Gt | B::Le | B::Ge | B::LogicalAnd | B::LogicalOr
        );
        if *left == Type::Unknown || *right == Type::Unknown {
            return if comparison {
                Type::Bool
            } else {
                Type::Unknown
            };
        }

        if matches!(operator, B::Add | B::Sub)
            && let Some(result) = self.pointer_arithmetic(operator, left, right, id)
        {
            return result;
        }
        // `p + 1` on a `?*T`
        if matches!(operator, B::Add | B::Sub) {
            let checked = |ty: &Type| ty.non_null().unwrap_or_else(|| ty.clone());
            let nullable = [left, right]
                .into_iter()
                .find(|ty| matches!(ty, Type::Optional(_)));
            if let Some(nullable) = nullable
                && self
                    .pointer_arithmetic(operator, &checked(left), &checked(right), id)
                    .is_some()
            {
                self.program.pointer_arithmetic.remove(&id);
                self.maybe_null_use("step", nullable, position);
                return Type::Unknown;
            }
        }

        // The type both operands are converted to
        let operands = match operator {
            B::LogicalAnd | B::LogicalOr => {
                (*left == Type::Bool && *right == Type::Bool).then_some(Type::Bool)
            }
            B::Eq | B::Neq => {
                if left.is_numeric() && right.is_numeric() {
                    self.unify_numeric(left, right, left_position, right_position)
                } else if let Some(pointer) = pointer_comparison(left, right) {
                    Some(pointer)
                } else {
                    // Enums with data would need their fields compared too
                    let comparable = match left {
                        Type::Bool
                        | Type::Pointer(_)
                        | Type::Reference(_)
                        | Type::Function { .. } => true,
                        Type::Enum(enum_id) => !self.program.enums[*enum_id].has_data(),
                        _ => false,
                    };
                    (comparable && left == right).then(|| left.clone())
                }
            }
            B::Lt | B::Gt | B::Le | B::Ge | B::Add | B::Sub | B::Mul | B::Div | B::Mod => {
                self.unify_numeric(left, right, left_position, right_position)
            }
            // The shift amount keeps its own type; the result has the left
            // side's
            B::Shl | B::Shr => (left.is_integer() && right.is_integer()).then(|| left.clone()),
            B::And | B::Or | B::Xor => {
                if left.is_integer() && right.is_integer() {
                    self.unify_numeric(left, right, left_position, right_position)
                } else {
                    None
                }
            }
        };

        let valid = operands.map(|operands| {
            self.program.operand_types.insert(id, operands.clone());
            if comparison { Type::Bool } else { operands }
        });

        valid.unwrap_or_else(|| {
            self.error(
                CheckErrorKind::InvalidOperands {
                    operator: binary_symbol(operator),
                    left: self.type_name(left),
                    right: self.type_name(right),
                },
                position,
            );
            if comparison {
                Type::Bool
            } else {
                Type::Unknown
            }
        })
    }

    /// The result of `+` or `-` with a pointer, if it's pointer arithmetic:
    /// a pointer plus or minus an integer, or two pointers of a type
    /// subtracted.
    fn pointer_arithmetic(
        &mut self,
        operator: BinaryOperator,
        left: &Type,
        right: &Type,
        id: usize,
    ) -> Option<Type> {
        // An opaque struct's size isn't known, so it can't be stepped over
        let element = |ty: &Type| {
            ty.element()
                .filter(|element| self.opaque_value(element).is_none())
        };
        let (arithmetic, result) = match (element(left), element(right)) {
            (Some(_), None) if right.is_integer() => (PointerArithmetic::Offset, left.clone()),
            (None, Some(_)) if operator == BinaryOperator::Add && left.is_integer() => {
                (PointerArithmetic::Offset, right.clone())
            }
            (Some(_), Some(_)) if operator == BinaryOperator::Sub && left == right => (
                PointerArithmetic::Difference,
                Type::Int(IntType::new(true, 64)),
            ),
            _ => return None,
        };
        self.program.pointer_arithmetic.insert(id, arithmetic);
        Some(result)
    }

    /// Whether `typeinfo` names a type rather than a value, as in
    /// `sizeof(x)`: its innermost name must resolve to a type.
    fn names_type(&mut self, typeinfo: &TypeInfo, position: Location) -> bool {
        let mut inner = typeinfo;
        let name = loop {
            match inner {
                TypeInfo::FunctionType { .. } => return true,
                TypeInfo::NamedType { name } => break name,
                TypeInfo::PointerType { pointee: next }
                | TypeInfo::OptionalType { inner: next }
                | TypeInfo::ReferenceType { referent: next }
                | TypeInfo::IteratorType { item: next }
                | TypeInfo::ArrayType { element: next, .. } => inner = next,
            }
        };
        if name == "void" {
            return true;
        }
        // Asking mustn't report anything
        let errors = self.errors.len();
        let resolved = self.resolve_path(name, position);
        self.errors.truncate(errors);
        matches!(
            resolved,
            Some(Resolved::Symbol(
                Symbol::Primitive(_) | Symbol::Struct(_) | Symbol::Enum(_)
            ))
        )
    }

    /// `function_name` is whether the operand is a function's name, rather
    /// than something holding a function pointer.
    fn unary_result(
        &mut self,
        operator: UnaryOperator,
        operand: Type,
        function_name: bool,
        position: Location,
    ) -> Type {
        let result = match (operator, operand.clone()) {
            (_, Type::Unknown) => Some(Type::Unknown),
            (UnaryOperator::Neg, Type::UntypedInt(value)) => {
                Some(Type::UntypedInt(value.map(|value| -value)))
            }
            (UnaryOperator::Neg, ty @ (Type::Float(_) | Type::UntypedFloat)) => Some(ty),
            (UnaryOperator::Neg, Type::Int(int)) if int.signed => Some(Type::Int(int)),
            (UnaryOperator::Not, Type::Bool) => Some(Type::Bool),
            (UnaryOperator::Deref, Type::Pointer(inner) | Type::Reference(inner)) => {
                if let Some(name) = self.opaque_value(&inner) {
                    self.error(CheckErrorKind::OpaqueByValue(name), position);
                    return Type::Unknown;
                }
                Some(*inner)
            }
            (UnaryOperator::Deref, Type::Optional(_)) => {
                self.maybe_null_use("dereference", &operand, position);
                Some(Type::Unknown)
            }
            // A function's name is already its address
            (UnaryOperator::AddressOf, Type::Function { .. }) if function_name => None,
            (UnaryOperator::AddressOf, ty) => Some(Type::Reference(Box::new(ty.concrete()))),
            _ => None,
        };

        result.unwrap_or_else(|| {
            let symbol = match operator {
                UnaryOperator::Neg => "-",
                UnaryOperator::Not => "!",
                UnaryOperator::Deref => "*",
                UnaryOperator::AddressOf => "&",
            };
            self.error(
                CheckErrorKind::InvalidOperand {
                    operator: symbol,
                    operand: self.type_name(&operand),
                },
                position,
            );
            Type::Unknown
        })
    }

    fn check_call(&mut self, callee: &Expression, args: &[Expression], position: Location) -> Type {
        // What's called decides the parameter types (if known), whether more
        // arguments may follow them, and the result
        let (params, variadic, result) = match &callee.kind {
            ExpressionKind::IdentifierExpression { name } => {
                match self.resolve_path(name, callee.position) {
                    Some(Resolved::Symbol(Symbol::Function(function_id))) => {
                        self.program
                            .resolutions
                            .insert(callee.id, Resolution::Function(function_id));
                        let function = self.program.functions[function_id].clone();
                        let result = function.return_type.unwrap_or(Type::Void);
                        (
                            Some((name.clone(), function.params)),
                            function.variadic,
                            result,
                        )
                    }
                    Some(Resolved::Variant {
                        enum_id,
                        index,
                        shape: VariantShape::Tuple(types),
                        ..
                    }) => {
                        self.program
                            .resolutions
                            .insert(callee.id, Resolution::Variant { enum_id, index });
                        (Some((name.clone(), types)), false, Type::Enum(enum_id))
                    }
                    Some(Resolved::Variant { path, shape, .. }) => {
                        let style = shape.style();
                        self.error(
                            CheckErrorKind::VariantStyle { path, style },
                            callee.position,
                        );
                        (None, false, Type::Unknown)
                    }
                    Some(Resolved::Symbol(
                        Symbol::Struct(_) | Symbol::Enum(_) | Symbol::Primitive(_),
                    )) => {
                        self.error(CheckErrorKind::NotAValue(name.clone()), callee.position);
                        (None, false, Type::Unknown)
                    }
                    Some(Resolved::Symbol(Symbol::Variable(_))) => {
                        self.check_function_pointer(callee, name)
                    }
                    None => (None, false, Type::Unknown),
                }
            }
            ExpressionKind::MemberExpression { member, .. } => {
                self.check_function_pointer(callee, member)
            }
            _ => self.check_function_pointer(callee, "function pointer"),
        };

        let Some((name, params)) = params else {
            for arg in args {
                self.check_expression(arg);
            }
            return result;
        };

        let count_ok = if variadic {
            args.len() >= params.len()
        } else {
            args.len() == params.len()
        };
        if !count_ok {
            self.error(
                CheckErrorKind::ArgumentCount {
                    name,
                    expected: params.len(),
                    found: args.len(),
                },
                position,
            );
        }

        for (index, arg) in args.iter().enumerate() {
            match params.get(index) {
                Some(param) => self.check_coerced(arg, param),
                None => {
                    let ty = self.check_expression(arg);
                    if variadic && !self.passable_to_c(&ty) {
                        let name = self.type_name(&ty);
                        self.error(CheckErrorKind::InvalidVariadicArgument(name), arg.position);
                    }
                }
            }
        }

        result
    }

    /// Whether a value of `ty` can be passed as one of a C function's extra
    /// arguments: numbers, `bool`s and field-less enums (all promoted as in
    /// C), pointers, and arrays (passed as a pointer to their first element).
    fn passable_to_c(&self, ty: &Type) -> bool {
        match ty {
            Type::Int(_)
            | Type::Float(_)
            | Type::Bool
            | Type::UntypedInt(_)
            | Type::UntypedFloat
            | Type::Pointer(_)
            | Type::Optional(_)
            | Type::Reference(_)
            | Type::Array { .. }
            | Type::Unknown => true,
            Type::Function { .. } => self.c_problem(ty, false).is_none(),
            Type::Enum(enum_id) => !self.program.enums[*enum_id].has_data(),
            Type::Struct(_) | Type::Iterator(_) | Type::Any | Type::Void | Type::Never => false,
        }
    }

    /// What calling the value of `callee` takes and returns, as `check_call`
    /// wants it: it must be a function pointer.
    fn check_function_pointer(
        &mut self,
        callee: &Expression,
        name: &str,
    ) -> (Option<(String, Vec<Type>)>, bool, Type) {
        match self.check_expression(callee) {
            Type::Function { params, result } => (Some((name.to_owned(), params)), false, *result),
            ty @ Type::Optional(_) if matches!(ty.non_null(), Some(Type::Function { .. })) => {
                self.maybe_null_use("call", &ty, callee.position);
                (None, false, Type::Unknown)
            }
            ty => {
                self.not_callable(&ty, callee.position);
                (None, false, Type::Unknown)
            }
        }
    }

    fn not_callable(&mut self, ty: &Type, position: Location) {
        if *ty != Type::Unknown {
            let name = self.type_name(ty);
            self.error(CheckErrorKind::NotCallable(name), position);
        }
    }

    /// Checks named fields given for `container` against the `expected` ones
    /// (if known): no duplicates, no unknown names and, if `complete`, none
    /// missing.
    fn check_field_names(
        &mut self,
        container: &str,
        given: &[(&str, Location)],
        expected: Option<&[String]>,
        complete: bool,
        position: Location,
    ) {
        let mut seen = HashSet::new();
        for &(name, field_position) in given {
            if !seen.insert(name) {
                self.duplicate("field", name, field_position);
            }
        }

        let Some(expected) = expected else {
            return;
        };

        for &(name, field_position) in given {
            if !expected.iter().any(|field| field == name) {
                self.error(
                    CheckErrorKind::UnknownField {
                        container: container.to_owned(),
                        field: name.to_owned(),
                    },
                    field_position,
                );
            }
        }

        let missing: Vec<_> = expected
            .iter()
            .filter(|field| !seen.contains(field.as_str()))
            .cloned()
            .collect();
        if complete && !missing.is_empty() {
            self.error(
                CheckErrorKind::MissingFields {
                    container: container.to_owned(),
                    fields: missing,
                },
                position,
            );
        }
    }

    fn check_function(
        &mut self,
        id: usize,
        name: &str,
        params: &[Param],
        body: &Block,
        position: Location,
    ) {
        let function = self.program.functions[id].clone();
        let yield_type = function.yield_type().cloned();
        let generator = yield_type.is_some();

        // A nested function can't `break` out of, `yield` for, or use the
        // variables of the code around it
        let context = Context {
            function: Some(FunctionContext {
                name: name.to_owned(),
                return_type: function.return_type.clone(),
                yield_type,
                depth: self.function_depth() + 1,
                address_taken: address_taken(body),
            }),
            ..Context::default()
        };
        let outer_context = std::mem::replace(&mut self.context, context);
        let outer_flow = self.flow.replace(Facts::default());
        let mut path = function.path.clone();
        path.push(name.to_owned());
        let outer_path = std::mem::replace(&mut self.function_path, path);

        // Parameters share the body's scope, so the body can't redeclare them
        self.with_scope(|checker| {
            let variables = params
                .iter()
                .zip(&function.params)
                .map(|(param, ty)| {
                    checker.declare_variable(&param.name, ty.clone(), false, true, position)
                })
                .collect();
            checker.program.functions[id].param_variables = variables;

            // In a function with a result, a value nothing uses returns it
            if function.return_type.is_some() && !generator {
                for statement in &body.body {
                    discarded_values(statement, &mut checker.program.implicit_returns);
                }
            }
            let result = checker.check_block_contents(body);
            let reachable_end = checker.flow.is_some();

            match (&function.return_type, &body.result) {
                _ if generator => {}
                (Some(return_type), Some(value)) if result != Type::Void => {
                    checker.coerce(&result, return_type, value.position);
                    checker.note_type_stamp(value.id, &result, return_type);
                }
                (Some(return_type), _) if reachable_end => {
                    checker.error(
                        CheckErrorKind::MissingReturn {
                            function: name.to_owned(),
                            return_type: checker.type_name(return_type),
                        },
                        position,
                    );
                }
                _ => {}
            }
        });

        self.context = outer_context;
        self.flow = outer_flow;
        self.function_path = outer_path;
    }

    /// Checks the final value of a block whose value would be thrown away,
    /// which returns it from the function. Something without a value, like
    /// a call to a function returning nothing, stays a statement.
    fn check_implicit_return(&mut self, result: &Expression) -> Type {
        let found = self.check_expression(result);
        let return_type = self
            .context
            .function
            .as_ref()
            .and_then(|function| function.return_type.clone());
        match (found, return_type) {
            (found @ (Type::Void | Type::Never), _) | (found, None) => {
                self.program.implicit_returns.remove(&result.id);
                found
            }
            (found, Some(return_type)) => {
                self.coerce_expression(result, &found, &return_type);
                self.flow = None;
                Type::Never
            }
        }
    }

    fn check_return(&mut self, value: Option<&Expression>, position: Location) {
        let Some(function) = self.context.function.clone() else {
            self.misplaced(Construct::Return, position);
            if let Some(value) = value {
                self.check_expression(value);
            }
            return;
        };

        if function.yield_type.is_some() {
            if let Some(value) = value {
                self.error(CheckErrorKind::GeneratorReturnValue, position);
                self.check_expression(value);
            }
            return;
        }

        match (&function.return_type, value) {
            (Some(return_type), Some(value)) => self.check_coerced(value, return_type),
            (Some(return_type), None) => self.error(
                CheckErrorKind::MissingReturnValue {
                    function: function.name.clone(),
                    return_type: self.type_name(return_type),
                },
                position,
            ),
            (None, Some(value)) => {
                self.error(
                    CheckErrorKind::UnexpectedReturnValue(function.name),
                    position,
                );
                self.check_expression(value);
            }
            (None, None) => {}
        }
    }

    fn check_switch(
        &mut self,
        subject: &Expression,
        cases: &[crate::parser::Case],
        default: Option<&Block>,
    ) {
        let subject_type = self.check_expression(subject).concrete();

        // Which case runs isn't known, so each starts from the state before
        // the switch. That ignores what a case falling through has assigned,
        // which can only make the result more cautious.
        let before = self.flow.clone();
        let mut after: Flow = None;
        self.push_frame(false);

        for (index, case) in cases.iter().enumerate() {
            self.flow = before.clone();

            self.with_scope(|checker| {
                let mut bindings = Vec::new();
                checker.check_pattern(&case.pattern, &subject_type, &mut bindings);

                let falls_into = index > 0 && !ends_with_jump(&cases[index - 1].body);
                if falls_into && !bindings.is_empty() {
                    checker.error(
                        CheckErrorKind::FallthroughIntoBindings,
                        case.pattern.position,
                    );
                }

                for (name, ty, position, pattern) in bindings {
                    let variable = checker.declare_variable(&name, ty, false, true, position);
                    checker.program.declarations.insert(pattern, variable);
                }
                checker.check_block_contents(&case.body);
            });

            after = meet(after, self.flow.take());
        }

        match default {
            Some(default) => {
                self.flow = before;
                self.check_block(default);
                after = meet(after, self.flow.take());
            }
            // No case may match at all
            None => after = meet(after, before),
        }

        let frame = self.pop_frame();
        self.flow = meet(after, frame.breaks);
    }

    // -------------------------------------------------------------------------
    // Patterns
    // -------------------------------------------------------------------------

    /// Checks `pattern` against a value of type `expected`, collecting the
    /// names it binds and their types into `bindings`.
    fn check_pattern(
        &mut self,
        pattern: &Pattern,
        expected: &Type,
        bindings: &mut Vec<(String, Type, Location, usize)>,
    ) {
        let position = pattern.position;

        match &pattern.kind {
            PatternKind::WildcardPattern => {}
            PatternKind::BindingPattern { name } => {
                bindings.push((name.clone(), expected.clone(), position, pattern.id));
            }
            PatternKind::ValuePattern { value } => {
                let found = self.check_expression(value);
                self.coerce(&found, expected, value.position);
                if found == Type::Unknown {
                    return;
                }

                // Matching compares with `==`, so only values that can be
                // compared that way, or an enum's field-less variants
                let unit_variant = matches!(
                    self.program.resolutions.get(&value.id),
                    Some(Resolution::Variant { .. })
                );
                let comparable = match expected {
                    Type::Int(_)
                    | Type::Float(_)
                    | Type::Bool
                    | Type::Pointer(_)
                    | Type::Reference(_)
                    | Type::Unknown => true,
                    Type::Enum(enum_id) => unit_variant || !self.program.enums[*enum_id].has_data(),
                    _ => false,
                };
                if !comparable {
                    let name = self.type_name(expected);
                    self.error(CheckErrorKind::UnmatchableValue(name), position);
                }
            }
            PatternKind::TupleVariantPattern { path, elements } => {
                let types = match self.resolve_variant_pattern(path, expected, pattern.id, position)
                {
                    Some(VariantShape::Tuple(types)) => {
                        if types.len() != elements.len() {
                            self.error(
                                CheckErrorKind::FieldCount {
                                    name: path.clone(),
                                    expected: types.len(),
                                    found: elements.len(),
                                },
                                position,
                            );
                        }
                        types
                    }
                    Some(shape) => {
                        let style = shape.style();
                        let path = path.clone();
                        self.error(CheckErrorKind::VariantStyle { path, style }, position);
                        Vec::new()
                    }
                    None => Vec::new(),
                };

                for (index, element) in elements.iter().enumerate() {
                    let ty = types.get(index).cloned().unwrap_or(Type::Unknown);
                    self.check_pattern(element, &ty, bindings);
                }
            }
            PatternKind::StructVariantPattern { path, fields } => {
                let expected_fields =
                    match self.resolve_variant_pattern(path, expected, pattern.id, position) {
                        Some(VariantShape::Struct(fields)) => Some(fields),
                        Some(shape) => {
                            let style = shape.style();
                            let path = path.clone();
                            self.error(CheckErrorKind::VariantStyle { path, style }, position);
                            None
                        }
                        None => None,
                    };

                // A pattern may leave fields out; those parts aren't matched
                let given: Vec<_> = fields
                    .iter()
                    .map(|field| (field.name.as_str(), field.pattern.position))
                    .collect();
                let names: Option<Vec<String>> = expected_fields
                    .as_ref()
                    .map(|fields| fields.iter().map(|(name, _)| name.clone()).collect());
                self.check_field_names(path, &given, names.as_deref(), false, position);

                for field in fields {
                    let ty = expected_fields
                        .as_ref()
                        .and_then(|expected| {
                            expected
                                .iter()
                                .find(|(name, _)| *name == field.name)
                                .map(|(_, ty)| ty.clone())
                        })
                        .unwrap_or(Type::Unknown);
                    self.check_pattern(&field.pattern, &ty, bindings);
                }
            }
        }
    }

    /// Resolves the variant a pattern names and checks it belongs to the enum
    /// being matched, returning its shape.
    fn resolve_variant_pattern(
        &mut self,
        path: &str,
        expected: &Type,
        id: usize,
        position: Location,
    ) -> Option<VariantShape> {
        match self.resolve_path(path, position)? {
            Resolved::Variant {
                enum_id,
                index,
                shape,
                ..
            } => {
                self.program
                    .resolutions
                    .insert(id, Resolution::Variant { enum_id, index });
                let matches = match expected {
                    Type::Enum(id) => *id == enum_id,
                    Type::Unknown => true,
                    _ => false,
                };
                if !matches {
                    self.error(
                        CheckErrorKind::PatternMismatch {
                            path: path.to_owned(),
                            subject: self.type_name(expected),
                        },
                        position,
                    );
                }
                Some(shape)
            }
            Resolved::Symbol(_) => {
                self.error(CheckErrorKind::NotAVariant(path.to_owned()), position);
                None
            }
        }
    }
}

/// `&T` and `*T` are looked through for indexing and member access.
fn strip_references(ty: Type) -> Type {
    match ty {
        Type::Reference(inner) | Type::Pointer(inner) => strip_references(*inner),
        other => other,
    }
}

fn binary_symbol(operator: BinaryOperator) -> &'static str {
    use BinaryOperator as B;
    match operator {
        B::LogicalOr => "||",
        B::LogicalAnd => "&&",
        B::Or => "|",
        B::Xor => "^",
        B::And => "&",
        B::Eq => "==",
        B::Neq => "!=",
        B::Lt => "<",
        B::Gt => ">",
        B::Le => "<=",
        B::Ge => ">=",
        B::Shl => "<<",
        B::Shr => ">>",
        B::Add => "+",
        B::Sub => "-",
        B::Mul => "*",
        B::Div => "/",
        B::Mod => "%",
    }
}

/// Adds the full paths of the namespaces among `items`, nested ones too, to
/// `found`.
fn local_namespaces(items: &[&Expression], path: &mut Vec<String>, found: &mut HashSet<ItemPath>) {
    for item in items {
        if let ExpressionKind::NamespaceExpression {
            path: segments,
            items,
            ..
        } = &item.kind
        {
            let length = path.len();
            for segment in segments {
                path.push(segment.clone());
                found.insert(path.clone());
            }
            local_namespaces(&items.iter().collect::<Vec<_>>(), path, found);
            path.truncate(length);
        }
    }
}

/// The type two pointers are compared as, if they can be: `*T` or `T[?]`
/// of the same type, or either with a `*void`, like `p == NULL`. Whether
/// either may be NULL doesn't matter.
fn pointer_comparison(left: &Type, right: &Type) -> Option<Type> {
    let checked = |ty: &Type| ty.non_null().unwrap_or_else(|| ty.clone());
    let (left, right) = (&checked(left), &checked(right));
    let pointer = |ty: &Type| ty.can_be_optional();
    if !pointer(left) || !pointer(right) {
        return None;
    }
    if left.is_void_pointer() {
        Some(right.clone())
    } else if right.is_void_pointer() || left == right {
        Some(left.clone())
    } else {
        None
    }
}

/// Whether `parts` have a `for` loop over a variable, which frees it.
fn loops_over_variables<'a>(parts: impl IntoIterator<Item = &'a Expression>) -> bool {
    let mut found = false;
    walk(parts, &mut |node| {
        if let Node::Expression(Expression {
            kind: ExpressionKind::ForExpression { iterable, .. },
            ..
        }) = node
            && let ExpressionKind::IdentifierExpression { .. } = iterable.kind
        {
            found = true;
        }
    });
    found
}

/// The names of the variables assigned with `name = ...` (or `+=` and so on)
/// anywhere in `parts`.
fn assigned_names<'a>(parts: impl IntoIterator<Item = &'a Expression>) -> HashSet<String> {
    let mut names = HashSet::new();
    walk(parts, &mut |node| {
        if let Node::Expression(Expression {
            kind: ExpressionKind::AssignmentExpression { target, .. },
            ..
        }) = node
            && let ExpressionKind::IdentifierExpression { name } = &target.kind
        {
            names.insert(name.clone());
        }
    });
    names
}

/// The names of the variables whose address is taken with `&name` in
/// `body`.
fn address_taken(body: &Block) -> HashSet<String> {
    let mut names = HashSet::new();
    walk(block_expressions(body), &mut |node| {
        if let Node::Expression(Expression {
            kind:
                ExpressionKind::UnaryExpression {
                    operator: UnaryOperator::AddressOf,
                    operand,
                },
            ..
        }) = node
            && let ExpressionKind::IdentifierExpression { name } = &operand.kind
        {
            names.insert(name.clone());
        }
    });
    names
}

fn is_void(typeinfo: &TypeInfo) -> bool {
    matches!(typeinfo, TypeInfo::NamedType { name } if name == "void")
}

fn is_declaration(kind: &ExpressionKind) -> bool {
    matches!(
        kind,
        ExpressionKind::ImportExpression { .. }
            | ExpressionKind::StaticAssertExpression { .. }
            | ExpressionKind::CompileIfExpression { .. }
            | ExpressionKind::NamespaceExpression { .. }
            | ExpressionKind::FunctionDeclarationExpression { .. }
            | ExpressionKind::ExternFunctionDeclarationExpression { .. }
            | ExpressionKind::StructDeclarationExpression { .. }
            | ExpressionKind::EnumDeclarationExpression { .. }
            | ExpressionKind::LetExpression { .. }
    )
}

/// Whether a `case` body ends by jumping away, so it can't fall through into
/// the next case. Only the last statement is looked at, so a body ending in
/// an `if` whose branches all return still counts as falling through.
fn ends_with_jump(body: &Block) -> bool {
    body.result
        .as_deref()
        .or(body.body.last())
        .is_some_and(|last| {
            matches!(
                last.kind,
                ExpressionKind::BreakExpression
                    | ExpressionKind::ReturnExpression { .. }
                    | ExpressionKind::ContinueExpression
            )
        })
}

/// Notes in `returns` the final values of the blocks in `statement` whose
/// value is thrown away, because `statement` is: the branches of an `if` used
/// as a statement, a plain block, a `switch`'s cases, and loop bodies.
fn discarded_values(statement: &Expression, returns: &mut HashSet<usize>) {
    match &statement.kind {
        ExpressionKind::IfExpression {
            then, otherwise, ..
        } => {
            discarded_block(then, returns);
            if let Some(otherwise) = otherwise {
                discarded_values(otherwise, returns);
            }
        }
        ExpressionKind::BlockExpression { block: inner } => discarded_block(inner, returns),
        ExpressionKind::SwitchExpression { cases, default, .. } => {
            for case in cases {
                discarded_block(&case.body, returns);
            }
            if let Some(default) = default {
                discarded_block(default, returns);
            }
        }
        ExpressionKind::WhileExpression { body, .. }
        | ExpressionKind::LoopExpression { body }
        | ExpressionKind::DoExpression { body, .. }
        | ExpressionKind::ForExpression { body, .. }
        | ExpressionKind::ForClauseExpression { body, .. } => discarded_block(body, returns),
        ExpressionKind::CompileIfExpression {
            branches,
            otherwise,
        } => {
            for branch in branches {
                discarded_block(&branch.block, returns);
            }
            if let Some(otherwise) = otherwise {
                discarded_block(otherwise, returns);
            }
        }
        _ => {}
    }
}

fn discarded_block(block: &Block, returns: &mut HashSet<usize>) {
    for statement in &block.body {
        discarded_values(statement, returns);
    }
    let Some(result) = block.result.as_deref() else {
        return;
    };
    match result.kind {
        _ if result.kind.is_block_like() => discarded_values(result, returns),
        // Already leave the block
        ExpressionKind::ReturnExpression { .. }
        | ExpressionKind::BreakExpression
        | ExpressionKind::ContinueExpression
        | ExpressionKind::YieldExpression { .. } => {}
        _ => {
            returns.insert(result.id);
        }
    }
}

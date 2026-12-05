use pklang::{CheckError, Checker, Parser, Tokenizer};

/// Tokenizes, parses and checks `source`, returning the formatted check errors.
fn check(source: &str) -> Vec<String> {
    let tokens = Tokenizer::new(source, None)
        .tokenize()
        .unwrap_or_else(|errors| panic!("tokenizer failed: {errors:?}"));
    let mut parser = Parser::new(tokens, None);
    let ast = parser
        .parse()
        .unwrap_or_else(|errors| panic!("parser failed: {errors:?}"))
        .clone();

    match Checker::new(None).check(&ast) {
        Ok(_) => Vec::new(),
        Err(errors) => errors.iter().map(CheckError::format).collect(),
    }
}

fn ok(source: &str) {
    let errors = check(source);
    assert!(
        errors.is_empty(),
        "expected {source:?} to check, got {errors:#?}"
    );
}

/// Checks `body` inside a function, returning just the messages.
/// Checks `body` inside a function with some typed parameters to work with,
/// returning just the messages.
fn check_body(body: &str) -> Vec<String> {
    check(&format!(
        "struct Point {{ x: s32, y: s32 }}\nfn f(p: s32, flag: bool, point: *Point, numbers: iter s32) {{\n{body}\n}}"
    ))
        .into_iter()
        .map(|error| error.split(": ").skip(1).collect::<Vec<_>>().join(": "))
        .collect()
}

fn ok_body(body: &str) {
    let errors = check_body(body);
    assert!(
        errors.is_empty(),
        "expected {body:?} to check, got {errors:#?}"
    );
}

#[test]
fn examples_check() {
    for file in [
        "examples/basic.pk",
        "examples/hello.pk",
        "examples/structs.pk",
        "examples/iterators.pk",
    ] {
        let source = std::fs::read_to_string(file).unwrap();
        let errors = check(&source);
        assert!(errors.is_empty(), "{file}: {errors:#?}");
    }
}

// -----------------------------------------------------------------------------
// Names and scopes
// -----------------------------------------------------------------------------

#[test]
fn undefined_names() {
    assert_eq!(check_body("x;"), ["Undefined name 'x'"]);
    assert_eq!(check_body("let a = b + 1;"), ["Undefined name 'b'"]);
}

#[test]
fn error_positions_count_from_one() {
    assert_eq!(
        check("fn f() {\n    let a = b;\n}"),
        ["stdin:2:13: Undefined name 'b'"]
    );
}

#[test]
fn variables_are_visible_after_declaration() {
    ok_body("let a = 1; let b = a + p;");
    assert_eq!(check_body("a; let a = 1;"), ["Undefined name 'a'"]);
    // The value is checked before the name exists
    assert_eq!(check_body("let a = a;"), ["Undefined name 'a'"]);
}

#[test]
fn block_scopes() {
    assert_eq!(check_body("{ let a = 1; } a;"), ["Undefined name 'a'"]);
    assert_eq!(
        check_body("if (flag) { let a = 1; } a;"),
        ["Undefined name 'a'"]
    );
    // Shadowing in an inner scope is allowed
    ok_body("let a = 1; { let a = 2; a; }");
}

#[test]
fn redeclaration_in_one_scope() {
    assert_eq!(
        check_body("let a = 1; let a = 2;"),
        ["'a' is already declared in this scope"]
    );
    // Parameters share the body's scope
    assert_eq!(
        check_body("let p = 1;"),
        ["'p' is already declared in this scope"]
    );
    assert_eq!(
        check("fn f(a: s32, a: s32) {}"),
        ["stdin:1:1: 'a' is already declared in this scope"]
    );
    assert_eq!(
        check("struct A {} fn A() {}"),
        ["stdin:1:13: 'A' is already declared in this scope"]
    );
}

#[test]
fn declarations_can_be_used_before_they_appear() {
    ok(
        "fn a() { b(); let p: Point = Point { x: 1 }; c::X; } fn b() {} struct Point { x: s32 } enum c { X }",
    );
    // Also inside blocks
    ok_body("inner(); fn inner() {}");
}

#[test]
fn nested_functions_cannot_see_outer_loops() {
    assert_eq!(
        check_body("loop { fn g() { break; } break; }"),
        ["'break' outside of a loop, 'do' or 'switch'"]
    );
}

#[test]
fn only_declarations_at_top_level() {
    assert_eq!(
        check("fn f() {} f();"),
        [
            "stdin:1:11: Only declarations (import, namespace, fn, struct, enum, let, const) are allowed at the top level"
        ]
    );
    ok("let a = 1; const B = 2;");
}

// -----------------------------------------------------------------------------
// Imports
// -----------------------------------------------------------------------------

#[test]
fn imports() {
    ok("import std::io::printf; fn f() { printf(\"hi\"); }");
    ok(
        "import std::io::printf; import std::str::strcat; fn f() { let b: u8[8]{0}; strcat(b, \"x\"); printf(\"y\"); }",
    );
    ok("import std::str::*; fn f() { let b: u8[8]{0}; strcat(b, \"x\"); }");
    // `import std;` and `import std::io;` name what's always visible
    ok("import std; fn f() { std::io::puts(\"hi\"); }");
    ok("import types::*; fn f(a: u8) {}");
}

#[test]
fn qualified_names_need_no_import() {
    ok("fn f() { std::io::printf(\"hi\"); }");
    ok("fn f(a: types::u8) {}");
}

#[test]
fn imported_names_need_an_import() {
    assert_eq!(
        check("fn f() { printf(\"hi\"); }"),
        ["stdin:1:10: Undefined name 'printf'"]
    );
}

#[test]
fn import_errors() {
    assert_eq!(
        check("import nope::x;"),
        ["stdin:1:1: Unknown module 'nope': there's no file 'nope.pk' next to this one"]
    );
    assert_eq!(
        check("import std::io::{printf, nope};"),
        ["stdin:1:1: 'std::io' has no member 'nope'"]
    );
    assert_eq!(
        check("import std::printf;"),
        ["stdin:1:1: 'std' has no member 'printf'"]
    );
    assert_eq!(
        check("import std::io;"),
        [
            "stdin:1:1: 'std::io' is a namespace; use its items as 'std::io::name', or import them with 'import std::io::*'"
        ]
    );
    assert_eq!(check_body("std::nope();"), ["'std' has no member 'nope'"]);
    assert_eq!(
        check("import std::io::printf; fn printf() {}"),
        ["stdin:1:25: 'printf' is already declared in this scope"]
    );
}

// -----------------------------------------------------------------------------
// Types
// -----------------------------------------------------------------------------

#[test]
fn primitive_types_need_no_import() {
    ok("fn f(a: u8, b: s64, c: f32, d: bool, e: usize) -> u16 { 0 }");
}

#[test]
fn type_errors() {
    assert_eq!(check_body("let a: Nope;"), ["Undefined name 'Nope'"]);
    assert_eq!(check_body("let a: p;"), ["'p' is not a type"]);
    assert_eq!(
        check_body("let a: *u8[4][?] = 1 as Nope;"),
        ["Undefined name 'Nope'"]
    );
    assert_eq!(
        check("fn f(a: iter Nope) {}"),
        ["stdin:1:1: Undefined name 'Nope'"]
    );
    assert_eq!(check_body("let a: u8[4]{nope};"), ["Undefined name 'nope'"]);
}

#[test]
fn function_pointers() {
    let check_main = |body: &str| {
        check(&format!(
            "fn add(a: s32) -> s32 {{ a }} fn show(a: u8) {{}} fn main() {{ {body} }}"
        ))
        .into_iter()
        .map(|error| error.splitn(4, ':').nth(3).unwrap().trim().to_owned())
        .collect::<Vec<_>>()
    };
    let none: [&str; 0] = [];
    assert_eq!(
        check_main(
            "let a: fn(s32) -> s32 = add; a(1); let b: ?fn(s32) -> s32 = NULL; b = a; if (b != NULL) { b(2); } let c = show; c(1); let d = a as *void; let e = d as fn(u8); e(1);"
        ),
        none
    );
    assert_eq!(
        check_main("let a: fn(s32) -> s64 = add;"),
        ["Expected 'fn(s32) -> s64', found 'fn(s32) -> s32'"]
    );
    assert_eq!(
        check_main("let a = add; a(); a(true);"),
        [
            "'a' takes 1 argument, but 0 were given",
            "Expected 's32', found 'bool'"
        ]
    );
    assert_eq!(
        check_main("let a: ?fn(u8) = show; a = NULL; a(1);"),
        ["Cannot call '?fn(u8)', which may be NULL; check it with '!= NULL' first"]
    );
    assert_eq!(
        check_main("let a: (fn(u8))[2] = add;"),
        ["Expected '(fn(u8))[2]', found 'fn(s32) -> s32'"]
    );
    assert_eq!(
        check_main("let a = &add;"),
        ["Cannot apply '&' to 'fn(s32) -> s32'"]
    );
    assert_eq!(
        check_main("let a = std::io::printf;"),
        [
            "Function 'std::io::printf' takes extra arguments ('...'), so it cannot be used as a value; call it instead"
        ]
    );
    assert_eq!(
        check("extern \"C\" fn f(g: fn() -> bool);"),
        [
            "stdin:1:1: Parameter 'g' of 'f' can't be 'fn() -> bool' in C: C reads more of a function's result than a 'bool' sets; return an 's32'"
        ]
    );
}

#[test]
fn types_are_not_values() {
    assert_eq!(check_body("let a = u8;"), ["'u8' is a type, not a value"]);
    assert_eq!(
        check("struct P {} fn f() { let a = P; P(); }"),
        [
            "stdin:1:30: 'P' is a type, not a value",
            "stdin:1:33: 'P' is a type, not a value"
        ]
    );
}

#[test]
fn pub_only_at_the_top_level() {
    ok("pub fn f() {} pub struct P {} pub enum E { A } pub let a = 1; pub const b = 2;");
    assert_eq!(
        check_body("pub let x = 1; pub fn g() {} pub struct Q {}"),
        [
            "'pub' is only allowed on top-level declarations",
            "'pub' is only allowed on top-level declarations",
            "'pub' is only allowed on top-level declarations"
        ]
    );
    assert_eq!(
        check("let a = { pub const b = 1; b };"),
        ["stdin:1:11: 'pub' is only allowed on top-level declarations"]
    );
}

#[test]
fn members_of_non_namespaces() {
    assert_eq!(check_body("p::x;"), ["'p' is not an enum or module"]);
    assert_eq!(check_body("a::b::c;"), ["Undefined name 'a::b::c'"]);
}

// -----------------------------------------------------------------------------
// Functions and calls
// -----------------------------------------------------------------------------

#[test]
fn argument_counts() {
    ok("fn add(a: s32, b: s32) -> s32 { add(a, b) }");
    assert_eq!(
        check("fn add(a: s32, b: s32) -> s32 { add(a) }"),
        ["stdin:1:33: 'add' takes 2 arguments, but 1 was given"]
    );
    assert_eq!(
        check("fn one(a: s32) { one(1, 2, 3); }"),
        ["stdin:1:18: 'one' takes 1 argument, but 3 were given"]
    );
}

#[test]
fn calling_non_functions() {
    assert_eq!(
        check_body("p(1, 2);"),
        ["Cannot call a value of type 's32'"]
    );
}

#[test]
fn return_values() {
    ok("fn f() -> s32 { return 1; }");
    ok("fn f() { return; }");
    assert_eq!(
        check("fn f() -> u8[4] { return; }"),
        ["stdin:1:19: Missing return value: 'f' returns 'u8[4]'"]
    );
    assert_eq!(
        check("fn f() { return 1; }"),
        ["stdin:1:10: 'f' has no return type, so 'return' cannot take a value"]
    );
    assert_eq!(
        check("let a = { return; };"),
        ["stdin:1:11: 'return' outside of a function"]
    );
}

// -----------------------------------------------------------------------------
// Generators
// -----------------------------------------------------------------------------

#[test]
fn generators() {
    ok("fn g() -> iter s32 { yield 1; return; }");
    assert_eq!(
        check("fn f() -> s32 { yield 1; 0 }"),
        ["stdin:1:17: 'yield' outside of a generator (a function returning 'iter T')"]
    );
    assert_eq!(
        check("fn g() -> iter s32 { return 1; }"),
        ["stdin:1:22: Generators finish with a bare 'return'; use 'yield' to produce values"]
    );
}

#[test]
fn nested_functions_have_their_own_generator_context() {
    assert_eq!(
        check("fn g() -> iter s32 { fn inner() { yield 1; } yield 2; }"),
        ["stdin:1:35: 'yield' outside of a generator (a function returning 'iter T')"]
    );
}

// -----------------------------------------------------------------------------
// Loops and jumps
// -----------------------------------------------------------------------------

#[test]
fn break_and_continue() {
    ok_body("loop { break; continue; }");
    ok_body("while (flag) { break; continue; }");
    ok_body("for x in numbers { break; continue; x; }");
    ok_body("do { break; continue; } while (flag);");
    // `break` leaves a bare `do` or a `switch`, but neither can be continued
    ok_body("do { break; }");
    ok_body("switch p { case 1 { break; } }");
    assert_eq!(
        check_body("break; continue;"),
        [
            "'break' outside of a loop, 'do' or 'switch'",
            "'continue' outside of a loop"
        ]
    );
    assert_eq!(
        check_body("do { continue; }"),
        ["'continue' outside of a loop"]
    );
    assert_eq!(
        check_body("switch p { case 1 { continue; } }"),
        ["'continue' outside of a loop"]
    );
    ok_body("loop { switch p { case 1 { continue; } } }");
}

#[test]
fn for_binding_is_scoped_to_the_body() {
    assert_eq!(
        check_body("for x in numbers { x; } x;"),
        ["Undefined name 'x'"]
    );
}

#[test]
fn do_while_condition_cannot_see_body_variables() {
    assert_eq!(
        check_body("do { let again = true; } while (again);"),
        ["Undefined name 'again'"]
    );
}

// -----------------------------------------------------------------------------
// Variables and assignment
// -----------------------------------------------------------------------------

#[test]
fn assignment_targets() {
    ok_body(
        "let a = 1; a = 2; a += 3; let b: s32[4]{0}; b[0] = 1; *point = Point { x: 1, y: 2 }; point.x = 1;",
    );
    assert_eq!(
        check_body("const A = 1; A = 2; A += 1;"),
        [
            "Cannot assign to constant 'A'",
            "Cannot assign to constant 'A'"
        ]
    );
    assert_eq!(
        check_body("1 = 2; f = 3; p + 1 = 2;"),
        [
            "Invalid assignment target",
            "Invalid assignment target",
            "Invalid assignment target"
        ]
    );
}

#[test]
fn constants_need_a_value() {
    assert_eq!(check_body("const A: s32;"), ["Constant 'A' needs a value"]);
    ok_body("let a: s32;");
}

#[test]
fn at_only_in_initializers() {
    ok_body("let a: u8[4]{0} = { @ };");
    assert_eq!(check_body("@;"), ["'@' outside of a 'let' initializer"]);
    assert_eq!(
        check_body("let a = 1; a = @;"),
        ["'@' outside of a 'let' initializer"]
    );
}

// -----------------------------------------------------------------------------
// Structs
// -----------------------------------------------------------------------------

const POINT: &str = "struct Point { x: f32, y: f32 }";

#[test]
fn struct_literals() {
    ok(&format!(
        "{POINT} fn f() {{ let a = Point {{ x: 1.0, y: 2.0 }}; }}"
    ));
    assert_eq!(
        check(&format!(
            "{POINT} fn f() {{ Point {{ x: 1.0, z: 2.0, x: 3.0 }}; }}"
        )),
        [
            "stdin:1:69: Duplicate field 'x'",
            "stdin:1:61: 'Point' has no field 'z'",
            "stdin:1:42: Missing fields in 'Point': y"
        ]
    );
    assert_eq!(check_body("p { x: 1 };"), ["'p' is not a struct"]);
    assert_eq!(check_body("Nope { x: 1 };"), ["Undefined name 'Nope'"]);
}

#[test]
fn struct_declarations() {
    assert_eq!(
        check("struct A { x: s32, x: f32, y: Nope }"),
        [
            "stdin:1:1: Duplicate field 'x'",
            "stdin:1:1: Undefined name 'Nope'"
        ]
    );
    ok("struct Node { value: s32, next: *Node }");
}

// -----------------------------------------------------------------------------
// Enums
// -----------------------------------------------------------------------------

const SHAPE: &str = "enum Shape { Circle(f32), Rect { w: f32, h: f32 }, Empty }";

#[test]
fn enum_declarations() {
    ok("enum Flag: u8 { Read = 1, Write = 2 }");
    assert_eq!(
        check("enum A { X, Y, X }"),
        ["stdin:1:1: Duplicate variant 'X'"]
    );
    assert_eq!(
        check("enum A: f32 { X }"),
        ["stdin:1:1: Enum backing type must be an integer type, not 'f32'"]
    );
    assert_eq!(
        check("enum A { X(Nope), Y { a: s32, a: s32 } }"),
        [
            "stdin:1:1: Undefined name 'Nope'",
            "stdin:1:1: Duplicate field 'a'"
        ]
    );
}

#[test]
fn variant_construction() {
    ok(&format!(
        "{SHAPE} fn f() {{ Shape::Circle(1.0); Shape::Rect {{ w: 1.0, h: 2.0 }}; Shape::Empty; }}"
    ));
}

#[test]
fn variant_construction_errors() {
    let errors = |body: &str| check(&format!("{SHAPE}\nfn f() {{ {body} }}"));

    assert_eq!(
        errors("Shape::Square;"),
        ["stdin:2:10: 'Shape' has no member 'Square'"]
    );
    assert_eq!(
        errors("Shape::Circle(1.0, 2.0);"),
        ["stdin:2:10: 'Shape::Circle' takes 1 argument, but 2 were given"]
    );
    assert_eq!(
        errors("Shape::Circle;"),
        ["stdin:2:10: 'Shape::Circle' has positional fields: write 'Shape::Circle(...)'"]
    );
    assert_eq!(
        errors("Shape::Empty();"),
        ["stdin:2:10: 'Shape::Empty' has no fields: write 'Shape::Empty'"]
    );
    assert_eq!(
        errors("Shape::Rect(1.0, 2.0);"),
        ["stdin:2:10: 'Shape::Rect' has named fields: write 'Shape::Rect { ... }'"]
    );
    assert_eq!(
        errors("Shape::Circle { r: 1.0 };"),
        ["stdin:2:10: 'Shape::Circle' has positional fields: write 'Shape::Circle(...)'"]
    );
    assert_eq!(
        errors("Shape::Rect { w: 1.0 };"),
        ["stdin:2:10: Missing fields in 'Shape::Rect': h"]
    );
}

// -----------------------------------------------------------------------------
// Switch and patterns
// -----------------------------------------------------------------------------

/// Checks `cases` in a switch over a `Shape`, returning just the messages.
fn check_cases(cases: &str) -> Vec<String> {
    check(&format!(
        "{SHAPE}\nfn f(s: Shape) {{ switch s {{ {cases} }} }}"
    ))
    .into_iter()
    .map(|error| error.split(": ").skip(1).collect::<Vec<_>>().join(": "))
    .collect()
}

#[test]
fn pattern_bindings_are_scoped_to_their_case() {
    let errors = check_cases(
        "case Shape::Circle(r) { r; break; }
         case Shape::Rect { w, h: height } { w * height; r; break; }
         default { w; }",
    );
    assert_eq!(errors, ["Undefined name 'r'", "Undefined name 'w'"]);
}

#[test]
fn value_patterns_are_checked() {
    assert_eq!(
        check_cases("case Shape::Empty {} case LIMIT {}"),
        ["Undefined name 'LIMIT'"]
    );
    assert_eq!(
        check_cases("case Shape::Circle {}"),
        ["'Shape::Circle' has positional fields: write 'Shape::Circle(...)'"]
    );
}

#[test]
fn variant_pattern_errors() {
    assert_eq!(
        check_cases("case Shape::Circle(a, b) { break; }"),
        ["'Shape::Circle' has 1 field, but the pattern has 2"]
    );
    assert_eq!(
        check_cases("case Shape::Rect(a, b) { break; }"),
        ["'Shape::Rect' has named fields: write 'Shape::Rect { ... }'"]
    );
    assert_eq!(
        check_cases("case Shape::Circle { r } { break; }"),
        ["'Shape::Circle' has positional fields: write 'Shape::Circle(...)'"]
    );
    assert_eq!(
        check_cases("case Shape::Rect { w, d } { break; }"),
        ["'Shape::Rect' has no field 'd'"]
    );
    assert_eq!(
        check_cases("case Shape::Square(a) { break; }"),
        ["'Shape' has no member 'Square'"]
    );
    assert_eq!(
        check(&format!(
            "{SHAPE} struct P {{ x: s32 }} fn f(s: Shape) {{ switch s {{ case P {{ x }} {{}} }} }}"
        ))
        .len(),
        1
    );
}

#[test]
fn struct_patterns_may_leave_fields_out() {
    assert_eq!(
        check_cases("case Shape::Rect { w } { w; break; }"),
        Vec::<String>::new()
    );
}

#[test]
fn duplicate_bindings() {
    let errors = check(&format!(
        "{SHAPE}\nenum Pair {{ Of(s32, s32) }}\nfn f(p: Pair) {{ switch p {{ case Pair::Of(a, a) {{ break; }} }} }}"
    ));
    assert_eq!(
        errors,
        ["stdin:3:45: 'a' is already declared in this scope"]
    );
}

#[test]
fn fallthrough_into_bindings() {
    assert_eq!(
        check_cases("case Shape::Empty { } case Shape::Circle(r) { r; }"),
        [
            "The previous case falls through into this one, but this case binds names; end the previous case with 'break' or 'return'"
        ]
    );
    // Ending the previous case with a jump avoids it
    assert_eq!(
        check_cases("case Shape::Empty { break; } case Shape::Circle(r) { r; }"),
        Vec::<String>::new()
    );
    // Falling through into cases that bind nothing is fine
    assert_eq!(
        check_cases("case Shape::Empty {} case Shape::Circle(_) {} default {}"),
        Vec::<String>::new()
    );
}

#[test]
fn errors_are_all_reported() {
    assert_eq!(
        check_body("a; b; break;"),
        [
            "Undefined name 'a'",
            "Undefined name 'b'",
            "'break' outside of a loop, 'do' or 'switch'"
        ]
    );
}

// -----------------------------------------------------------------------------
// Types: literals and conversions
// -----------------------------------------------------------------------------

/// Checks `source`, returning just the messages.
fn messages(source: &str) -> Vec<String> {
    check(source)
        .into_iter()
        .map(|error| error.split(": ").skip(1).collect::<Vec<_>>().join(": "))
        .collect()
}

#[test]
fn literals_take_the_expected_type() {
    ok_body(
        "let a: u8 = 255; let b: s8 = -128; let c: f32 = 1.5; let d: f32 = 2;
         let e: u64 = 0xFFFFFFFFFFFFFFFF;",
    );
}

#[test]
fn character_literals_are_integers() {
    ok_body(
        "let a: u8 = 'a'; let b: s8 = '0'; let c = 'z' - 'a'; let d: s64 = c; let e: u8 = a - '0';",
    );
    assert_eq!(
        check_body("let a: u8[?] = 'a'; let b: f32 = '\\n';"),
        ["Expected 'u8[?]', found 'integer'"]
    );
}

#[test]
fn literals_must_fit() {
    assert_eq!(check_body("let a: u8 = 256;"), ["256 does not fit in 'u8'"]);
    assert_eq!(check_body("let a: u8 = -1;"), ["-1 does not fit in 'u8'"]);
    assert_eq!(check_body("let a = 300u8;"), ["300 does not fit in 'u8'"]);
    assert_eq!(
        check_body("let a: s32 = 0xFFFFFFFF;"),
        ["4294967295 does not fit in 's32'"]
    );
    assert_eq!(
        check_body("let a: u32 = 1.5;"),
        ["Expected 'u32', found 'float'; use 'as u32' to convert"]
    );
}

#[test]
fn literals_default_to_s32_and_f64() {
    ok_body("let a = 2; let b: s64 = a; let c = 1.5; let d: f64 = c;");
    assert_eq!(
        check_body("let a = 2; let b: u32 = a; let c = 1.5; let d: f32 = c;"),
        [
            "Expected 'u32', found 's32'; use 'as u32' to convert",
            "Expected 'f32', found 'f64'; use 'as f32' to convert"
        ]
    );
}

#[test]
fn lossless_widening_is_implicit() {
    ok_body(
        "let a: u8 = 1; let b: u16 = a; let c: s16 = a; let d: u64 = a; let e: usize = a;
         let f: s8 = 1; let g: s64 = f; let h: f32 = 1.0; let i: f64 = h;
         let j: usize = 1; let k: u64 = j;",
    );
}

#[test]
fn narrowing_needs_a_cast() {
    assert_eq!(
        check_body(
            "let a: s8 = 1; let b: u16 = a; let c: u32 = 1; let d: u8 = c; let e: s32 = c;
             let f: u64 = 1; let g: usize = f; let h: f64 = 1.0; let i: f32 = h;"
        ),
        [
            "Expected 'u16', found 's8'; use 'as u16' to convert",
            "Expected 'u8', found 'u32'; use 'as u8' to convert",
            "Expected 's32', found 'u32'; use 'as s32' to convert",
            "Expected 'usize', found 'u64'; use 'as usize' to convert",
            "Expected 'f32', found 'f64'; use 'as f32' to convert"
        ]
    );
}

#[test]
fn casts() {
    ok_body(
        "let x: u32 = 300; let y: u8 = x as u8; let f = 1.5 as s32; let t = true as u8;
         let n = -1 as u64; let fl = p as f64;
         let r = &p as *u8; let address = point as usize; let back = address as *Point;",
    );
    assert_eq!(
        check_body("1 as bool; Point { x: 1, y: 2 } as s32; flag as f32;"),
        [
            "Cannot cast 'integer' to 'bool'",
            "Cannot cast 'Point' to 's32'",
            "Cannot cast 'bool' to 'f32'"
        ]
    );
}

#[test]
fn pointers_and_references() {
    ok_body("let r: *s32 = &p; let s: &s32 = &p; let v: s32 = *s; let w: s32 = *r;");
    assert_eq!(
        check_body("let r: *s32 = &p; let s: &s32 = r;"),
        ["Expected '&s32', found '*s32'"]
    );
}

// -----------------------------------------------------------------------------
// Types: operators
// -----------------------------------------------------------------------------

#[test]
fn binary_operators() {
    ok_body(
        "let a: u8 = 1; let b: u32 = 2; let c: u32 = a + b; let d = 1 + 2.5; let e: f64 = d;
         let s = b << 2; let t: u32 = s; let lt: bool = a < b && flag || p == 3;",
    );
}

#[test]
fn binary_operator_errors() {
    assert_eq!(
        check_body("let s: s8 = 1; let b: u32 = 2; s + b;"),
        ["Cannot apply '+' to 's8' and 'u32'"]
    );
    assert_eq!(
        check_body("let a: u8 = 1; let e: u8 = a + 300;"),
        ["300 does not fit in 'u8'"]
    );
    assert_eq!(
        check_body("p && true; 1.5 & 2; flag + 1;"),
        [
            "Cannot apply '&&' to 's32' and 'bool'",
            "Cannot apply '&' to 'float' and 'integer'",
            "Cannot apply '+' to 'bool' and 'integer'"
        ]
    );
    assert_eq!(
        check_body("Point { x: 1, y: 2 } == Point { x: 1, y: 2 };"),
        ["Cannot apply '==' to 'Point' and 'Point'"]
    );
    assert_eq!(
        check_body("let x: s32 = flag == true;"),
        ["Expected 's32', found 'bool'"]
    );
}

#[test]
fn compound_assignment_types() {
    ok_body("let a: u32 = 1; a += 2; a <<= 1; let b: u8 = 1; a += b;");
    assert_eq!(
        check_body("let a: u8 = 1; let b: u32 = 2; a += b;"),
        ["Expected 'u8', found 'u32'; use 'as u8' to convert"]
    );
}

#[test]
fn unary_operators() {
    ok_body("let w: s32 = -p; let n: bool = !flag; let f = -1.5;");
    assert_eq!(
        check_body("let u: u32 = 1; -u; !1; *p;"),
        [
            "Cannot apply '-' to 'u32'",
            "Cannot apply '!' to 'integer'",
            "Cannot apply '*' to 's32'"
        ]
    );
}

#[test]
fn conditions_must_be_bool() {
    assert_eq!(
        check_body("if (p) {} while (1) {} do {} while (point);"),
        [
            "Expected 'bool', found 's32'",
            "Expected 'bool', found 'integer'",
            "Expected 'bool', found '*Point'"
        ]
    );
}

#[test]
fn if_expressions_have_the_branches_type() {
    ok_body(
        "let x: s32 = if (flag) { 1 } else { 2 }; let y: u8 = if (flag) { 1 } else { return; };",
    );
    assert_eq!(
        check_body("let x = if (flag) { 1 } else { true };"),
        ["The value given to 'x' has no type"]
    );
}

// -----------------------------------------------------------------------------
// Types: functions
// -----------------------------------------------------------------------------

#[test]
fn argument_types() {
    assert_eq!(
        check_body(
            "fn g(a: u8) {} fn h() -> u8 { 1 }
             g(300); g(flag); g(p); let x: s32 = g(1); let y: s32 = h();"
        ),
        [
            "300 does not fit in 'u8'",
            "Expected 'u8', found 'bool'",
            "Expected 'u8', found 's32'; use 'as u8' to convert",
            "Expected 's32', found 'void'"
        ]
    );
}

#[test]
fn builtin_function_signatures() {
    ok("import std::io::printf; import std::str::strcat;
        fn f() { let x: s32 = printf(\"hi %d %f %s\", 1, 2.5, \"there\");
                 let buffer: u8[16]{0}; strcat(buffer, \"ab\"); }");
    assert_eq!(
        messages(
            "import std::io::printf; import std::str::strcat; fn f() { printf(); strcat(\"a\"); printf(1); }"
        ),
        [
            "'printf' takes 1 argument, but 0 were given",
            "'strcat' takes 2 arguments, but 1 was given",
            "Expected 'u8[?]', found 'integer'"
        ]
    );
    assert_eq!(
        messages(
            "import std::io::printf; struct P { x: s32 } fn g() -> iter s32 { yield 1; }
             fn f() { printf(\"%d\", P { x: 1 }); printf(\"%d\", g()); }"
        ),
        [
            "Cannot pass a 'P' as an extra argument to a C function",
            "Cannot pass a 'iter s32' as an extra argument to a C function"
        ]
    );
}

#[test]
fn void_pointers() {
    ok(
        "import std::mem::{malloc, free, memcpy}; import std::time::time;
        fn f(p: &s32) { let a: ?*s32 = malloc(4); let b = malloc(8);
                        if (a == NULL || b == NULL) { return; }
                        let c: u8[?] = b;
                        let buffer: u8[4]{0}; memcpy(buffer, p, 4); memcpy(a, c, 4);
                        free(a); free(b); let t: s64 = time(0); }",
    );
    ok(
        "import std::mem::malloc; fn f() { let p = malloc(4) as *s32; let n = malloc(4) as usize; }",
    );
    assert_eq!(
        messages(
            "import std::mem::{malloc, free}; fn f() { let x: s32 = malloc(4); free(1); free(2.0); }"
        ),
        [
            "Expected 's32', found '?*void'",
            "Expected '?*void', found 'integer'",
            "Expected '?*void', found 'float'"
        ]
    );
}

#[test]
fn only_the_outer_array_size_can_be_unknown() {
    ok_body("let grid: u8[4][8]{0}; let rows: u8[?][8] = grid; let flat: u8[?] = grid[0];");
    assert_eq!(
        check_body("let grid: u8[4][8]{0}; let rows: u8[?][?] = grid;"),
        ["Expected 'u8[?][?]', found 'u8[4][8]'"]
    );
}

#[test]
fn constant_patterns_need_comparable_values() {
    assert_eq!(
        check_body("let s: u8[3]{0}; switch s { case \"ab\" {} }"),
        ["Values of type 'u8[3]' cannot be matched against constants"]
    );
    ok(&format!(
        "{SHAPE} fn f(s: Shape) {{ switch s {{ case Shape::Empty {{}} }} }}"
    ));
    assert_eq!(
        messages(&format!(
            "{SHAPE} fn f(a: Shape, b: Shape) -> bool {{ a == b }}"
        )),
        ["Cannot apply '==' to 'Shape' and 'Shape'"]
    );
}

#[test]
fn return_types() {
    assert_eq!(
        check("fn f() -> u8 { 300 }"),
        ["stdin:1:16: 300 does not fit in 'u8'"]
    );
    assert_eq!(
        check("fn f() -> u8 { return 1.5; }"),
        ["stdin:1:23: Expected 'u8', found 'float'; use 'as u8' to convert"]
    );
    assert_eq!(
        check("fn f() -> s32 { true }"),
        ["stdin:1:17: Expected 's32', found 'bool'"]
    );
    ok("fn f() -> s32 { let x = 1; x }");
}

#[test]
fn every_path_must_return() {
    assert_eq!(
        check("fn f() -> s32 { if (true) { return 1; } }"),
        ["stdin:1:1: 'f' must return 's32' on every path"]
    );
    // The loop body may never run
    assert_eq!(
        check("fn f() -> s32 { while (true) { return 1; } }"),
        ["stdin:1:1: 'f' must return 's32' on every path"]
    );
    ok("fn f() -> s32 { if (true) { return 1; } else { return 2; } }");
    ok("fn f() -> s32 { loop { return 1; } }");
    ok("fn f(x: s32) -> s32 { switch x { case 1 { return 1; } default { return 2; } } }");
}

#[test]
fn generator_types() {
    ok(
        "fn g() -> iter u8 { yield 1; }
         fn f() { for x in g() { let y: u8 = x; let z: u16 = x; } let it: iter u8 = g(); for x in it {} }",
    );
    assert_eq!(
        check("fn g() -> iter u8 { yield 300; }"),
        ["stdin:1:27: 300 does not fit in 'u8'"]
    );
    assert_eq!(
        messages("fn g() -> iter u8 { yield 1; } fn f() { for x in g() { let y: s8 = x; } }"),
        ["Expected 's8', found 'u8'; use 'as s8' to convert"]
    );
    assert_eq!(
        check_body("for x in 5 {}"),
        ["Cannot loop over 'integer'; 'for' needs an iterator ('iter T')"]
    );
}

// -----------------------------------------------------------------------------
// Types: structs, arrays and strings
// -----------------------------------------------------------------------------

#[test]
fn field_types() {
    ok_body(
        "let x: s32 = point.x; let q = Point { x: 1, y: 2 }; let y: s32 = q.y; let r = &q; r.x;",
    );
    assert_eq!(
        check_body("point.z; p.x; Point { x: 1.5, y: flag };"),
        [
            "'Point' has no field 'z'",
            "'s32' has no field 'x'",
            "Expected 's32', found 'float'; use 'as s32' to convert",
            "Expected 's32', found 'bool'"
        ]
    );
}

#[test]
fn arrays_and_indexing() {
    ok_body(
        "let arr: u8[4]{0}; let v: u8 = arr[1]; let w: u8 = arr[p];
         let grid: u8[4][8]{0}; let row: u8[8] = grid[0]; let cell: u8 = grid[3][7];",
    );
    assert_eq!(
        check_body("let arr: u8[4]{0}; arr[1.5]; p[0]; let a: u16[4] = arr;"),
        [
            "Expected 'integer', found 'float'",
            "Cannot index into 's32'",
            "Expected 'u16[4]', found 'u8[4]'"
        ]
    );
}

#[test]
fn array_initializers_are_typed() {
    assert_eq!(
        check_body("let arr: u8[4]{300};"),
        ["300 does not fit in 'u8'"]
    );
}

#[test]
fn strings_are_null_terminated_arrays() {
    ok_body("let s: u8[6] = \"hello\"; let t: u8[?] = \"hello\"; let c: u8 = \"hi\"[0];");
    ok("fn show(s: u8[?]) {} fn f() { show(\"hi\"); }");
    assert_eq!(
        check_body("let s: u8[5] = \"hello\";"),
        ["Expected 'u8[5]', found 'u8[6]'"]
    );
}

#[test]
fn at_has_the_let_type() {
    ok_body("let a: u8[4]{0} = { @ }; let b: s32 = { let c = 1; @ };");
    assert_eq!(
        check_body("let a = { @ };"),
        ["'@' needs its 'let' to declare a type"]
    );
    // `@` is the innermost `let` being initialized: here `b`, not `a`
    ok_body("let a: s16 = { let b: u8 = @; b };");
    assert_eq!(
        check_body("let a: u8 = { let b: s32 = @; b };"),
        ["Expected 'u8', found 's32'; use 'as u8' to convert"]
    );
}

#[test]
fn let_needs_a_type() {
    assert_eq!(
        check_body("let a;"),
        ["Cannot infer a type for 'a'; give it a type or a value"]
    );
    assert_eq!(
        check_body("fn g() {} let a = g();"),
        ["The value given to 'a' has no type"]
    );
}

// -----------------------------------------------------------------------------
// Types: enums and patterns
// -----------------------------------------------------------------------------

#[test]
fn enum_types() {
    ok(&format!(
        "enum Color {{ Red, Green }}
         {SHAPE}
         fn f(s: Shape, c: Color) -> f32 {{
             let same: bool = c == Color::Red;
             let n: u8 = Color::Green as u8;
             switch s {{
                 case Shape::Circle(r) {{ return r; }}
                 case Shape::Rect {{ w, h }} {{ return w * h; }}
                 default {{ return 0.0f32; }}
             }}
         }}"
    ));
}

#[test]
fn pattern_types() {
    assert_eq!(
        messages(&format!(
            "{SHAPE} fn f(s: Shape) {{ switch s {{ case Shape::Circle(r) {{ let y: s32 = r; }} }} }}"
        )),
        ["Expected 's32', found 'f32'; use 'as s32' to convert"]
    );
    assert_eq!(
        messages(&format!(
            "enum Color {{ Red }} {SHAPE} fn f(c: Color) {{ switch c {{ case Shape::Circle(r) {{}} }} }}"
        )),
        ["'Shape::Circle' cannot match a value of type 'Color'"]
    );
    assert_eq!(
        check_body("switch p { case 1.5 {} }"),
        ["Expected 's32', found 'float'; use 'as s32' to convert"]
    );
}

#[test]
fn variant_field_types() {
    assert_eq!(
        messages(&format!(
            "{SHAPE} fn f() {{ Shape::Circle(true); Shape::Rect {{ w: 1, h: true }}; }}"
        )),
        [
            "Expected 'f32', found 'bool'",
            "Expected 'f32', found 'bool'"
        ]
    );
}

#[test]
fn only_fieldless_enums_cast_to_integers() {
    assert_eq!(
        messages(&format!("{SHAPE} fn f(s: Shape) {{ s as u8; }}")),
        ["Cannot cast 'Shape' to 'u8'"]
    );
}

#[test]
fn enum_values_are_typed() {
    assert_eq!(
        check("enum A: u8 { X = 256 }"),
        ["stdin:1:18: 256 does not fit in 'u8'"]
    );
    assert_eq!(
        check("enum A { X = 1.5 }"),
        ["stdin:1:14: Expected 'integer', found 'float'"]
    );
}

// -----------------------------------------------------------------------------
// Definite assignment
// -----------------------------------------------------------------------------

const UNASSIGNED: &str = "'a' may be used before it has been assigned";

#[test]
fn reading_before_assignment() {
    assert_eq!(check_body("let a: s32; a;"), [UNASSIGNED]);
    assert_eq!(check_body("let a: s32; a += 1;"), [UNASSIGNED]);
    ok_body("let a: s32; a = 1; a;");
    // Reported once, not at every read
    assert_eq!(check_body("let a: s32; a; a;"), [UNASSIGNED]);
}

#[test]
fn assignment_through_branches() {
    assert_eq!(
        check_body("let a: s32; if (flag) { a = 1; } a;"),
        [UNASSIGNED]
    );
    ok_body("let a: s32; if (flag) { a = 1; } else { a = 2; } a;");
    ok_body("let a: s32; if (flag) { a = 1; } else { return; } a;");
    ok_body("let n: usize; if (flag) { n = 1; } else if (p > 0) { n = 2; } else { return; } n;");
}

#[test]
fn assignment_through_loops() {
    // The body may not run
    assert_eq!(
        check_body("let a: s32; while (flag) { a = 1; } a;"),
        [UNASSIGNED]
    );
    assert_eq!(
        check_body("let a: s32; for x in numbers { a = 1; } a;"),
        [UNASSIGNED]
    );
    // `loop` is only left by `break`
    ok_body("let a: s32; loop { a = 1; break; } a;");
    assert_eq!(
        check_body("let a: s32; loop { if (flag) { break; } a = 1; } a;"),
        [UNASSIGNED]
    );
    // `do` runs at least once, but `continue` skips the rest of the body
    ok_body("let a: s32; do { a = 1; } while (flag); a;");
    assert_eq!(
        check_body("let a: s32; do { if (flag) { continue; } a = 1; } while (flag); a;"),
        [UNASSIGNED]
    );
}

#[test]
fn assignment_through_switch() {
    ok_body("let a: s32; switch p { case 1 { a = 1; break; } default { a = 2; } } a;");
    // Without a default, no case may run
    assert_eq!(
        check_body("let a: s32; switch p { case 1 { a = 1; break; } } a;"),
        [UNASSIGNED]
    );
}

#[test]
fn globals_start_zeroed() {
    ok("let g: s32; fn f() -> s32 { g }");
}

#[test]
fn functions_cannot_capture_variables() {
    let captured = "'x' belongs to an enclosing function; functions cannot capture variables";
    assert_eq!(
        messages("fn outer() { let x = 1; fn inner() { x; } }"),
        [captured]
    );
    assert_eq!(
        messages("fn outer() { let x = 1; fn inner() { x = 2; } }"),
        [captured]
    );
    ok("let g = 1; fn f() -> s32 { g }");
}

// -----------------------------------------------------------------------------
// C-style for and increments
// -----------------------------------------------------------------------------

#[test]
fn increment_types() {
    ok_body("let i: u8 = 0; i++; i--; let arr: s32[4]{0}; arr[1]++; point.x--;");
    assert_eq!(
        check_body("let f = 1.5; f++; flag--;"),
        ["Cannot apply '++' to 'f64'", "Cannot apply '--' to 'bool'"]
    );
    assert_eq!(
        check_body("const C = 1; C++;"),
        ["Cannot assign to constant 'C'"]
    );
    assert_eq!(check_body("let a: s32; a++;"), [UNASSIGNED]);
}

#[test]
fn for_clause_types_and_scopes() {
    ok_body(
        "let arr: u8[4]{0};
         for (let i: usize = 0; i < 4; i++; let item = arr[i]) { let x: u8 = item; i; }",
    );
    assert_eq!(
        check_body("for (let i = 0; i < 4; i++) {} i;"),
        ["Undefined name 'i'"]
    );
    // `each` is only visible in the body, not the step
    assert_eq!(
        check_body("for (let i = 0; i < 4; item++; let item = i) {}"),
        ["Undefined name 'item'"]
    );
    assert_eq!(
        check_body("for (let i = 0; i; i++) {}"),
        ["Expected 'bool', found 's32'"]
    );
}

#[test]
fn for_clause_with_user_functions() {
    ok("struct Bytes { data: u8[16], len: usize }
        fn bytes_len(b: &Bytes) -> usize { b.len }
        fn bytes_get(b: &Bytes, i: usize) -> u8 { b.data[i] }
        fn sum(b: &Bytes) -> u32 {
            let total: u32 = 0;
            for (let i: usize = 0; i < bytes_len(b); i++; let byte = bytes_get(b, i)) {
                total += byte;
            }
            total
        }");
}

#[test]
fn for_clause_flow() {
    // The condition may fail straight away
    assert_eq!(
        check_body("let a: s32; for (let i = 0; i < 4; i++) { a = 1; } a;"),
        [UNASSIGNED]
    );
    // Without a condition, only `break` leaves
    ok_body("let a: s32; for (;;) { a = 1; break; } a;");
    ok("fn f() -> s32 { for (;;) { return 1; } }");
    ok_body("for (let i = 0; i < 4; i++) { if (flag) { continue; } break; }");
}

#[test]
fn namespaces() {
    ok("namespace a::b {
            const N = 2;
            struct P { x: s32 }
            enum E { X }
            fn f(p: P) -> s32 { p.x * N + g() }
        }
        namespace a {
            fn g() -> s32 { b::N }
            namespace b { fn g() -> s32 { 0 } }
        }
        fn main() -> s32 {
            let e: a::b::E = a::b::E::X;
            a::b::f(a::b::P { x: 1 }) + a::g()
        }");
    // The standard library's namespaces take more names
    ok("namespace std::io { fn own() {} } fn f() { std::io::own(); std::io::puts(\"\"); }");
}

#[test]
fn namespace_errors() {
    assert_eq!(
        check("namespace a { fn f() {} } namespace a { fn f() {} }"),
        ["stdin:1:41: 'a::f' is already declared in this scope"]
    );
    assert_eq!(
        check("namespace a { fn f() {} } fn g() { a::h(); a::b::f(); }"),
        [
            "stdin:1:36: 'a' has no member 'h'",
            "stdin:1:44: 'a' has no member 'b'"
        ]
    );
    assert_eq!(
        check("namespace a { const N = 1; } fn g() -> s32 { N }"),
        ["stdin:1:46: Undefined name 'N'"]
    );
    assert_eq!(
        check_body("namespace a {}"),
        ["'namespace' is only allowed at the top level or inside another namespace"]
    );
    assert_eq!(
        check("namespace a { import std::io::printf; }"),
        ["stdin:1:15: 'import' is only allowed outside of namespaces"]
    );
}

#[test]
fn extern_functions() {
    ok(
        "extern \"C\" fn abs(n: s32) -> s32; extern \"C\" fn printf(format: u8[?], ...) -> s32;
        fn f() -> s32 { printf(\"%d %f\", 1, 2.5); abs(-1) }",
    );
    assert_eq!(
        check("extern \"Rust\" fn f();"),
        ["stdin:1:1: Unknown ABI \"Rust\"; only extern \"C\" is supported"]
    );
    assert_eq!(
        messages("extern \"C\" fn abs(n: s32) -> s32; fn f() { abs(); abs(1, 2); }"),
        [
            "'abs' takes 1 argument, but 0 were given",
            "'abs' takes 1 argument, but 2 were given"
        ]
    );
    assert_eq!(
        check("fn f(p: void) {}"),
        ["stdin:1:1: 'void' can only be pointed to, as '*void'"]
    );
}

#[test]
fn the_standard_library_is_always_loaded() {
    ok("fn f() -> s32 { std::io::puts(\"hi\"); std::mem::free(std::mem::malloc(4)); 0 }");
    ok(
        "import std::io::{printf, puts}; import std::math::*; fn f() { printf(\"%f\", sqrt(2.0)); puts(\"\"); }",
    );
    assert_eq!(
        check_body("std::io::nope();"),
        ["'std::io' has no member 'nope'"]
    );
}

#[test]
fn null() {
    ok("let global: ?*s32 = NULL;
        fn f(p: *s32, text: u8[?], any: *void) -> bool {
            let q: ?*u8 = NULL; let r: ?u8[?] = NULL;
            p == NULL && NULL != text && any == NULL && q == NULL && r != NULL && p == global
        }");
    assert_eq!(
        messages(
            "fn f(p: *s32, q: *u8, r: &s32) { let a: s32 = NULL; let b: &s32 = NULL; p == q; r == NULL; }"
        ),
        [
            "Expected 's32', found '?*void'",
            "Expected '&s32', found '?*void'",
            "Cannot apply '==' to '*s32' and '*u8'",
            "Cannot apply '==' to '&s32' and '?*void'"
        ]
    );
}

#[test]
fn optional_pointers() {
    // A `*T` (or anything that converts to one) is a `?*T`, and casting
    // asserts that a `?*T` isn't NULL
    ok("struct Node { value: s32, next: ?*Node }
        fn f(p: *s32, r: &s32, any: ?*void) {
            let a: ?*s32 = p; let b: ?*s32 = r; let c: ?*s32 = any; let d: ?*void = a;
            let e: *s32 = any as *s32; let n = a as usize; let g: ?*s32 = n as ?*s32;
            let node = Node { value: 1, next: NULL };
            let h: ?*s32 = if (true) { p } else { NULL };
        }");

    assert_eq!(
        messages(
            "struct Node { value: s32, next: ?*Node }
            fn take(p: *s32) {}
            fn f(p: ?*s32, node: ?*Node) {
                let a: *s32 = NULL; take(NULL); let b: *s32 = p; take(p);
                *p; node.value; p + 1; p++; let c: ?*u8 = p; let z: *s32 = 0;
            }"
        ),
        [
            "'*s32' cannot be NULL; write '?*s32' for one that may be",
            "'*s32' cannot be NULL; write '?*s32' for one that may be",
            "Expected '*s32', found '?*s32', which may be NULL; check it with '!= NULL' first, or use 'as *s32' if it can't be",
            "Expected '*s32', found '?*s32', which may be NULL; check it with '!= NULL' first, or use 'as *s32' if it can't be",
            "Cannot dereference '?*s32', which may be NULL; check it with '!= NULL' first",
            "Cannot access fields of '?*Node', which may be NULL; check it with '!= NULL' first",
            "Cannot step '?*s32', which may be NULL; check it with '!= NULL' first",
            "Cannot step '?*s32', which may be NULL; check it with '!= NULL' first",
            "Expected '?*u8', found '?*s32'",
            "Expected '*s32', found 'integer'",
        ]
    );
}

#[test]
fn optional_arrays() {
    ok("import std::str::{strchr, strtok, strlen};
        fn f(text: u8[?]) -> usize {
            let found = strchr(text, 'a');
            if (found == NULL) { return 0; }
            found[0] = 'b';
            let rest: u8[?] = found + 1;
            strtok(NULL, \",\");
            let n: ?u8[?] = text; let m: ?u8[?] = \"literal\";
            strlen(found)
        }");

    assert_eq!(
        messages(
            "fn f(text: ?u8[?]) {
                text[0]; text + 1; let a: u8[?] = text; let b: u8[?] = NULL;
                let c: ?s32; let d: ?u8[4]; let e: ?&s32; let g: ??*u8;
            }"
        ),
        [
            "Cannot index into '?u8[?]', which may be NULL; check it with '!= NULL' first",
            "Cannot step '?u8[?]', which may be NULL; check it with '!= NULL' first",
            "Expected 'u8[?]', found '?u8[?]', which may be NULL; check it with '!= NULL' first, or use 'as u8[?]' if it can't be",
            "'u8[?]' cannot be NULL; write '?u8[?]' for one that may be",
            "'s32' cannot be optional; only pointers and 'T[?]' can be NULL",
            "'u8[4]' cannot be optional; only pointers and 'T[?]' can be NULL",
            "'&s32' cannot be optional; only pointers and 'T[?]' can be NULL",
            "'?*u8' cannot be optional; only pointers and 'T[?]' can be NULL",
        ]
    );
}

#[test]
fn loops_keep_checks_that_hold_every_iteration() {
    // Assigning something not NULL keeps the check
    ok("fn take(p: *s32) {}
        fn make() -> ?*s32 { NULL }
        fn f(a: ?*s32, b: ?*s32, n: s32) {
            if (a == NULL || b == NULL) { return; }
            for (let i = 0; i < n; i++) {
                take(a); take(b);
                let next = make();
                if (next == NULL) { return; }
                a = b; b = next;
            }
            while (n > 0) { take(a); a = b; }
            loop { take(a); if (n > 0) { break; } a = b; }
            do { take(a); a = b; } while (n > 0);
            take(a); take(b);
        }");

    // `b` may be NULL after the first iteration, and so `a` after the second
    assert_eq!(
        messages(
            "fn take(p: *s32) {}
            fn f(a: ?*s32, b: ?*s32, maybe: ?*s32, n: s32) {
                if (a == NULL || b == NULL) { return; }
                while (n > 0) { take(a); take(b); a = b; b = maybe; }
            }"
        ),
        [
            "Expected '*s32', found '?*s32', which may be NULL; check it with '!= NULL' first, or use 'as *s32' if it can't be",
            "Expected '*s32', found '?*s32', which may be NULL; check it with '!= NULL' first, or use 'as *s32' if it can't be",
        ]
    );
}

#[test]
fn null_checks_narrow() {
    ok("import std::mem::{malloc, free};
        struct Node { value: s32, next: ?*Node }
        fn take(p: *s32) -> s32 { *p }
        fn sum(list: ?*Node) -> s32 {
            let total = 0;
            let node = list;
            while (node != NULL) { total += node.value; node = node.next; }
            total
        }
        fn f(q: ?*s32, r: ?*s32) -> s32 {
            if (q != NULL) { take(q); *q = 1; }
            if (q == NULL) { } else { take(q); }
            if (!(q == NULL)) { take(q); }
            if (q != NULL && r != NULL) { take(q); take(r); }
            if (q == NULL || r == NULL) { } else { take(q); take(r); }
            q != NULL && take(q) == 0;
            q == NULL || take(q) == 0;
            let p: ?*s32 = malloc(4);
            if (p == NULL) { return 1; }
            *p = 2;
            let s: ?*s32 = p;
            take(s);
            let t: ?*s32 = NULL;
            while (t == NULL) { t = malloc(4); }
            take(t);
            let u = malloc(4);
            if (u == NULL) { return 1; }
            let w: *s32 = u;
            for (let v: ?*s32 = q; v != NULL; v = NULL) { take(v); }
            take(p)
        }");

    // Narrowing ends when the variable may have changed: after assigning it,
    // after a branch where it wasn't checked, on a loop's next iteration,
    // or whenever its address is taken. Globals aren't narrowed.
    assert_eq!(
        messages(
            "let global: ?*s32 = NULL;
            fn take(p: *s32) {}
            fn f(q: ?*s32, r: ?*s32, flag: bool) {
                if (q != NULL) { q = r; take(q); }
                if (flag && q != NULL) { } else { take(q); }
                if (q != NULL || flag) { take(q); }
                if (q != NULL) { while (flag) { take(q); q = r; } }
                if (r != NULL) { let a = &r; take(r); }
                if (global != NULL) { take(global); }
                if (q == NULL) { take(q); }
            }"
        )
        .len(),
        7
    );
}

#[test]
fn layout_queries() {
    ok("struct P { x: s32 }
        fn f(p: P, numbers: s32[8]) -> usize {
            let x: s32 = 1;
            sizeof(P) + alignof(*void) + offsetof(P, x) + countof(numbers) + sizeof(x) + sizeof(p.x)
        }");
    assert_eq!(
        messages("struct P { x: s32 } fn none() {}
                  fn f(text: u8[?]) { countof(text); offsetof(P, y); offsetof(s32, x); sizeof(none()); let n: u32 = sizeof(P); }"),
        [
            "'countof' needs an array of known size like 'u8[64]', but this is 'u8[?]'",
            "'P' has no field 'y'",
            "'s32' is not a struct",
            "'void' has no size",
            "Expected 'u32', found 'usize'; use 'as u32' to convert"
        ]
    );
}

#[test]
fn pointer_arithmetic() {
    ok("fn f(p: *s32, q: *s32, text: u8[?], any: *void, n: usize) {
            let a: *s32 = p + 1; let b: *s32 = 2 + p; let c: *s32 = p - n;
            let d: s64 = q - p; let e: u8[?] = text + 1; let g: *void = any + 3;
            p += 2; p -= 1; p++; text--;
        }");
    assert_eq!(
        messages("fn f(p: *s32, q: *u8, r: &s32) { p - q; p + 1.5; 2 - p; r + 1; p * 2; }"),
        [
            "Cannot apply '-' to '*s32' and '*u8'",
            "Cannot apply '+' to '*s32' and 'float'",
            "Cannot apply '-' to 'integer' and '*s32'",
            "Cannot apply '+' to '&s32' and 'integer'",
            "Cannot apply '*' to '*s32' and 'integer'"
        ]
    );
}

#[test]
fn extern_c_structs() {
    ok("enum Color: u8 { Red, Green }
        extern \"C\" struct Handle;
        extern \"C\" struct Point { x: f64, y: f64 }
        extern \"C\" struct Shape {
            origin: Point, color: Color, flags: u8[4], name: ?u8[?], next: ?*Shape, ok: bool,
            handle: *Handle, any: *void,
        }
        extern \"C\" fn open(name: u8[?]) -> ?*Handle;
        extern \"C\" fn close(handle: *Handle, at: ?*Point, shape: &Shape) -> s32;
        fn f(h: *Handle, p: Point) -> usize { close(h, &p, &Shape {
            origin: p, color: Color::Red, flags: \"abc\", name: NULL, next: NULL, ok: true,
            handle: h, any: h,
        }); sizeof(*Handle) + sizeof(Point) }");

    assert_eq!(
        messages(
            "struct Plain { x: s32 }
            enum Shape { Circle(f32), Empty }
            extern \"C\" struct Handle;
            extern \"C\" struct Point { x: f64 }
            extern \"C\" struct Bad { p: Plain, s: Shape, items: iter s32, h: Handle }
            extern \"C\" fn by_value(p: Point) -> Point;
            extern \"C\" fn arrays(a: u8[16]);
            extern \"C\" fn plain(p: *Plain);
            extern \"Rust\" struct Weird { x: s32 }
            fn f(h: *Handle) {
                let a: Handle; let b = *h; let c = Handle {}; sizeof(Handle); h + 1; h++;
            }"
        ),
        [
            "Unknown ABI \"Rust\"; only extern \"C\" is supported",
            "'Handle' is opaque, so its size isn't known; use it through a pointer like '*Handle'",
            "Field 'p' of 'Bad' can't be 'Plain' in C: 'Plain' isn't declared 'extern \"C\"', so its layout isn't guaranteed to match C's",
            "Field 's' of 'Bad' can't be 'Shape' in C: 'Shape' has variants with data, which C has no layout for",
            "Field 'items' of 'Bad' can't be 'iter s32' in C: C has no iterators",
            "Parameter 'p' of 'by_value' can't be 'Point' in C: structs aren't passed to or returned from C functions by value; use a pointer like '*Point'",
            "The result of 'by_value' can't be 'Point' in C: structs aren't passed to or returned from C functions by value; use a pointer like '*Point'",
            "Parameter 'a' of 'arrays' can't be 'u8[16]' in C: C passes arrays as pointers; take a 'T[?]' or a pointer instead",
            "Parameter 'p' of 'plain' can't be '*Plain' in C: 'Plain' isn't declared 'extern \"C\"', so its layout isn't guaranteed to match C's",
            "'Handle' is opaque, so its size isn't known; use it through a pointer like '*Handle'",
            "'Handle' is opaque, so its size isn't known; use it through a pointer like '*Handle'",
            "'Handle' is opaque, so its size isn't known; use it through a pointer like '*Handle'",
            "'Handle' is opaque, so its size isn't known; use it through a pointer like '*Handle'",
            "Cannot apply '+' to '*Handle' and 'integer'",
            "Cannot apply '++' to '*Handle'",
        ]
    );
}

#[test]
fn streams_are_files() {
    ok("import std::io::{FILE, fopen, fprintf, fclose};
        fn f() -> s32 {
            let stream: ?*FILE = fopen(\"out.txt\", \"w\");
            if (stream == NULL) { return 1; }
            fprintf(stream, \"%d\\n\", 1);
            fclose(stream)
        }");
    assert_eq!(
        messages("import std::io::fclose; fn f(p: *s32) { fclose(p); }"),
        ["Expected '*FILE', found '*s32'"]
    );
}

#[test]
fn extern_c_globals() {
    ok("import std::io::{stdout, stderr, fputs};
        extern \"C\" let counter: s32;
        extern \"C\" const limit: u64;
        fn f() -> s32 { fputs(\"hi\", stdout); counter += 1; counter + limit as s32 }");

    assert_eq!(
        messages(
            "struct Plain { x: s32 }
            extern \"C\" let a: s32 = 1;
            extern \"C\" let b: Plain;
            extern \"C\" let c;
            extern \"C\" const d: s32;
            fn f() { extern \"C\" let e: s32; d = 2; }"
        ),
        [
            "'a' is defined by C, so it can't be given a value here",
            "Global 'b' can't be 'Plain' in C: 'Plain' isn't declared 'extern \"C\"', so its layout isn't guaranteed to match C's",
            "Cannot infer a type for 'c'; give it a type or a value",
            "'extern \"C\" let' declares a global that C defines, so it must be outside any function",
            "Cannot assign to constant 'd'",
        ]
    );
}

// -----------------------------------------------------------------------------
// Reflection
// -----------------------------------------------------------------------------

const REFLECTED: &str = "reflect struct Point { x: s32, y: s32 }\nreflect enum Color { Red, Green }\nstruct Plain { x: s32 }\n";

fn check_reflected(body: &str) -> Vec<String> {
    check(&format!(
        "{REFLECTED}fn f(p: Point, c: Color, plain: Plain) {{\n{body}\n}}"
    ))
    .into_iter()
    .map(|error| error.split(": ").skip(1).collect::<Vec<_>>().join(": "))
    .collect()
}

fn ok_reflected(body: &str) {
    let errors = check_reflected(body);
    assert!(
        errors.is_empty(),
        "expected {body:?} to check, got {errors:#?}"
    );
}

#[test]
fn reflected_values_convert_to_any() {
    ok_reflected("let a: *any = &p; let b: &any = &c; let o: ?*any = &p;");
    ok_reflected("let info: *std::reflection::TypeInfo = p._typeinfo; c._typeinfo;");
    ok_reflected("let a: *any = &p; a._typeinfo; let back = a as *Point; back.x;");
    ok_reflected("let point = Point { x: 1, y: 2 }; point.y;");
    ok_reflected("let same = p._typeinfo == typeinfo(Point); typeinfo(s32); typeinfo(void);");
    ok_reflected("c == Color::Red; c as s32;");
    ok("reflect extern \"C\" struct Pair { a: s32, b: s32 }");
}

#[test]
fn only_reflected_values_convert_to_any() {
    let errors = check_reflected("let a: *any = &plain;");
    assert!(errors[0].contains("Expected '*any'"), "{errors:?}");
    let errors = check_reflected("let n = 1; let a: *any = &n;");
    assert!(errors[0].contains("Expected '*any'"), "{errors:?}");
    // A pointer isn't a reference
    let errors = check_reflected("let pointer: *Point = &p; let a: &any = pointer;");
    assert!(errors[0].contains("Expected '&any'"), "{errors:?}");
}

#[test]
fn any_is_only_used_through_pointers() {
    let errors = check_reflected("let a: any;");
    assert!(errors[0].contains("'any' is opaque"), "{errors:?}");
    let errors = check_reflected("let a: *any = &p; *a;");
    assert!(errors[0].contains("'any' is opaque"), "{errors:?}");
    let errors = check_reflected("let a: *any = &p; a.x;");
    assert!(
        errors[0].contains("no field 'x'") || errors[0].contains("'x'"),
        "{errors:?}"
    );
}

#[test]
fn typeinfo_field_is_set_automatically() {
    let errors = check_reflected("p._typeinfo = typeinfo(Point);");
    assert!(errors[0].contains("can't be assigned"), "{errors:?}");
    let errors = check_reflected("let q = Point { _typeinfo: typeinfo(Point), x: 1, y: 2 };");
    assert!(errors[0].contains("can't be assigned"), "{errors:?}");
    let errors = check_reflected("plain._typeinfo;");
    assert!(errors[0].contains("_typeinfo"), "{errors:?}");

    let errors = check("reflect struct Bad { _typeinfo: s32 }");
    assert!(
        errors[0].contains("'_typeinfo' field of its own"),
        "{errors:?}"
    );
    let errors = check("reflect extern \"C\" struct Hidden;");
    assert!(errors[0].contains("can't be 'reflect'"), "{errors:?}");
}

#[test]
fn reflected_enums_are_not_c_integers() {
    let errors = check(&format!("{REFLECTED}extern \"C\" fn take(c: Color);"));
    assert!(errors[0].contains("is 'reflect'"), "{errors:?}");
    ok(&format!("{REFLECTED}extern \"C\" fn take(c: *Color);"));
}

#[test]
fn constant_expressions() {
    ok(
        "struct S { a: u8[N * 2], b: u8[sizeof(u64)] }\nconst N = 4;\nstatic_assert(sizeof(S) == 16);",
    );
    ok("enum E { A = 1 << 3, B = A + 1, C }\nstatic_assert(E::C as s32 == 10);");
    ok(
        "enum Flags: u8 { Read = 1, Write = Read << 1, All = Read | Write }\nfn f() -> Flags { Flags::All }",
    );
    ok("const SMALL: u8 = 200u8 + 100u8;\nstatic_assert(SMALL == 44u8);");
    ok(
        "namespace limits { pub const LINES = 3 * 4; }\nconst ALL = limits::LINES + 1;\nstatic_assert(ALL == 13);",
    );
    assert_eq!(
        messages("fn f(n: usize) { let a: u8[n]{0}; }"),
        ["Expected a constant expression: 'n' isn't a constant; only 'const's can be used here"]
    );
    assert_eq!(
        messages("const A = B;\nconst B = A;"),
        ["'A' depends on its own value"]
    );
    assert_eq!(messages("let a: u8[1 - 2]{0};"), ["Invalid array size -1"]);
    assert_eq!(
        messages("let a: u8[1 / 0]{0};"),
        ["Expected a constant expression: Division by zero"]
    );
}

#[test]
fn static_asserts() {
    ok("static_assert(true);\nfn f() { static_assert(sizeof(u32) == 4, \"u32\"); }");
    assert_eq!(
        messages("const LIMIT = 4;\nstatic_assert(LIMIT < 3);"),
        ["Static assertion failed: 'LIMIT < 3' is false"]
    );
    assert_eq!(
        messages("static_assert(sizeof(u16) == 4, \"u16 is 4 bytes\");"),
        ["Static assertion failed: u16 is 4 bytes"]
    );
    assert_eq!(
        messages("static_assert(1);"),
        ["Expected 'bool', found 'integer'"]
    );
}

#[test]
fn compile_if() {
    // Only the chosen block is checked
    ok(
        "#if (true) { fn f() -> s32 { 1 } } #else { fn f() -> s32 { undefined() } }\nfn g() -> s32 { f() }",
    );
    ok(
        "#if (false) { const A = 1; } #elif (1 + 1 == 2) { const A = 2; } #else { const A = 3; }\nstatic_assert(A == 2);",
    );
    ok("fn f() -> s32 { #if (os == Os::Other) { missing() } #else { 1 } }");
    // `defined` decides without the name, and `&&` doesn't look further
    ok("#if (defined(DEBUG) && DEBUG) { fn f() { undefined(); } }");
    assert_eq!(
        messages("#if (1) { }"),
        ["Expected 'bool', found 'integer'"]
    );
    assert_eq!(
        messages("fn f(flag: bool) { #if (flag) { } }"),
        ["Expected a constant expression: 'flag' isn't a constant; only 'const's can be used here"]
    );
}

#[test]
fn const_functions() {
    ok(
        "const fn kib(n: usize) -> usize { n * 1024 }\nlet buffer: u8[kib(2)]{0};\nstatic_assert(sizeof(buffer) == 2048);",
    );
    ok(
        "const fn fact(n: u64) -> u64 { if (n < 2) { 1 } else { n * fact(n - 1) } }\nstatic_assert(fact(20) == 2432902008176640000);",
    );
    ok(
        "const fn sum(n: u32) -> u32 { let total: u32 = 0; for (let i: u32 = 1; i <= n; i++) { if (i % 2 == 0) { continue; } total += i; } return total; }\nstatic_assert(sum(9) == 25);",
    );
    ok("const fn w() -> u8 { let x: u8 = 250; x += 10; x }\nstatic_assert(w() == 4u8);");
    // Used before it's declared, and at run time
    ok(
        "struct S { a: u8[double(4)] }\nconst fn double(n: usize) -> usize { n * 2 }\nfn f(n: usize) -> usize { double(n) }",
    );
    assert_eq!(
        messages("const fn p(x: *u8) -> s32 { 1 }"),
        [
            "'p' is a const fn, so it can only take and return integers, bools and enums without data, not '*u8'"
        ]
    );
    assert_eq!(
        messages("fn g() -> s32 { 1 }\nconst fn h() -> s32 { g() }"),
        ["'h' is a const fn, so it can't call 'g', which isn't one"]
    );
    assert_eq!(
        messages("fn g() -> usize { 1 }\nlet a: u8[g()]{0};"),
        ["Expected a constant expression: 'g' isn't a const fn, so it can't be called here"]
    );
    assert_eq!(
        messages("const fn forever() -> s32 { loop {} 0 }\nstatic_assert(forever() == 0);"),
        [
            "Expected a constant expression: It took more than 10000000 steps to work out, in 'forever' on line 1"
        ]
    );
}

#[test]
fn unused_block_values_return() {
    // The `1` returns, so `p` isn't NULL after the `if`
    ok("fn f(p: ?*s32) -> s32 {\nif (p == NULL) { 1 }\n*p\n}");
    ok(
        "fn f(n: s32) -> s32 {\nswitch (n) { case (0) { 5 } default { } }\nwhile (n > 0) { if (n == 3) { n } }\n0\n}",
    );
    // Nothing to return: a void function, or a call returning nothing
    ok(
        "fn g() {}\nfn f(flag: bool) {\nif (flag) { 5 }\n}\nfn h(flag: bool) -> s32 {\nif (flag) { g() }\n0\n}",
    );
    // A value used isn't a return
    ok("fn f(flag: bool) -> s32 {\nlet a = if (flag) { 1 } else { 2 };\na\n}");
    assert_eq!(
        messages("fn f(flag: bool) -> *u8 {\nif (flag) { 5 }\nNULL as *u8\n}"),
        ["Expected '*u8', found 'integer'"]
    );
    assert_eq!(
        messages("fn f(p: ?*s32) -> s32 {\nif (p == NULL) { p; }\n*p\n}"),
        ["Cannot dereference '?*s32', which may be NULL; check it with '!= NULL' first"]
    );
}

#[test]
fn generators_are_freed_by_looping_over_them() {
    let generator = "fn numbers() -> iter s32 { yield 1; }\nfn take(it: iter s32) {}\n";
    let error = |line: usize| {
        format!(
            "'items' may have been freed by the 'for' loop over it on line {line}, which frees \
             the generator when it ends; assign 'items' a new one before using it again"
        )
    };
    assert_eq!(
        messages(&format!(
            "{generator}fn f() {{\nlet items = numbers();\nfor x in items {{}}\nfor x in items {{}}\n}}"
        )),
        [error(5)]
    );
    // On one path, after a `break`, and on the loop's next pass
    assert_eq!(
        messages(&format!(
            "{generator}fn f(flag: bool) {{\nlet items = numbers();\nif (flag) {{ for x in items {{ break; }} }}\ntake(items);\n}}"
        )),
        [error(5)]
    );
    assert_eq!(
        messages(&format!(
            "{generator}fn f(n: s32) {{\nlet items = numbers();\nwhile (n > 0) {{ for x in items {{}} }}\n}}"
        )),
        [error(5)]
    );
    // Inside a loop over the same one
    assert_eq!(
        messages(&format!(
            "{generator}fn f() {{\nlet items = numbers();\nfor x in items {{\nfor y in items {{}}\nbreak;\n}}\n}}"
        )),
        [
            "'items' is already being looped over by the 'for' loop on line 5; this loop would free it while that one still uses it"
        ]
    );
    // Reassigned, or a new one each pass
    ok(&format!(
        "{generator}fn f(n: s32) {{\nlet items = numbers();\nfor x in items {{}}\nitems = numbers();\nfor x in items {{}}\nwhile (n > 0) {{ items = numbers(); for x in items {{}} let fresh = numbers(); for y in fresh {{}} }}\n}}"
    ));
}

#[test]
fn globals_that_cannot_be_null_need_a_value() {
    assert_eq!(
        messages("let ptr: *s32;"),
        [
            "Global 'ptr' needs a value: globals without one start out zeroed, and a '*s32' can't be NULL; give it one, or make it a '?*s32'"
        ]
    );
    assert_eq!(
        messages("struct Node { name: u8[?] }\nlet node: Node;"),
        [
            "Global 'node' needs a value: globals without one start out zeroed, and a 'Node' holds a pointer that can't be NULL"
        ]
    );
    ok(
        "let a: ?*s32;\nstruct Counts { a: s32 }\nlet b: Counts;\nenum Maybe { Empty, Text(*u8) }\nlet c: Maybe;\nlet x: s32 = 1;\nlet p: *s32 = &x;\nlet buffer: u8[4]{0};\nextern \"C\" let stdout: *void;",
    );
}

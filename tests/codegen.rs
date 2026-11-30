//! End-to-end tests: compile programs to executables with clang, run them,
//! and compare their output. Skipped (with a message) if clang is missing.

use std::path::{Path, PathBuf};
use std::process::Command;

use minlang::codegen::{self, Backend, TextBackend};
use minlang::{Checker, Parser, Tokenizer};

fn have(tool: &str) -> bool {
    Command::new(tool)
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success())
}

fn scratch(name: &str) -> PathBuf {
    let directory = std::env::temp_dir().join(format!("minlang-test-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    directory.join(name)
}

fn compile_ir(path: &Path) -> String {
    TextBackend.emit(&compile_module(path)).unwrap()
}

/// Lowers `path`, a program without imports, to an IR module.
fn compile_module(path: &Path) -> codegen::ir::Module {
    let file = path.to_str().unwrap();
    let source = std::fs::read_to_string(path).unwrap();
    let tokens = Tokenizer::new(source, Some(file))
        .tokenize()
        .unwrap_or_else(|errors| panic!("{file}: tokenizer failed: {errors:?}"));
    let mut parser = Parser::new(tokens, Some(file));
    let ast = parser
        .parse()
        .unwrap_or_else(|errors| panic!("{file}: parser failed: {errors:?}"))
        .clone();
    let program = Checker::new(Some(file))
        .check(&ast)
        .unwrap_or_else(|errors| panic!("{file}: checker failed: {errors:?}"));
    codegen::lower(&ast, &program, Some(file)).unwrap()
}

/// Checks the IR with LLVM's verifier, if `opt` is installed.
fn verify(ir: &str, name: &str) {
    if !have("opt") {
        return;
    }
    let path = scratch(&format!("{name}.ll"));
    std::fs::write(&path, ir).unwrap();
    let output = Command::new("opt")
        .args(["-passes=verify", "-disable-output"])
        .arg(&path)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{name}: invalid IR:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Compiles and runs `path`, returning its output and exit code.
fn run(path: &Path, optimization: u8) -> (String, i32) {
    let name = path.file_stem().unwrap().to_str().unwrap();
    let module = compile_module(path);
    verify(&TextBackend.emit(&module).unwrap(), name);

    let executable = scratch(&format!("{name}-O{optimization}"));
    let standard = codegen::standard_modules().unwrap();
    let mut modules = vec![&module];
    modules.extend(&standard);
    codegen::driver::link_executable(&modules, &executable, optimization)
        .unwrap_or_else(|error| panic!("{name}: {error}"));
    let output = Command::new(&executable).output().unwrap();
    (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        output.status.code().unwrap_or(-1),
    )
}

/// The exit code a program expects, from a `// exit: N` first line.
fn expected_exit(path: &Path) -> i32 {
    let source = std::fs::read_to_string(path).unwrap();
    source
        .lines()
        .next()
        .and_then(|line| line.strip_prefix("// exit: "))
        .map_or(0, |code| code.trim().parse().unwrap())
}

fn check_outputs(paths: &[PathBuf], optimization: u8) {
    if !have("clang") {
        eprintln!("skipping: clang not found");
        return;
    }
    for path in paths {
        let expected = std::fs::read_to_string(path.with_extension("out"))
            .unwrap_or_else(|_| panic!("{}: missing .out file", path.display()));
        let (output, code) = run(path, optimization);
        assert_eq!(output, expected, "{} at -O{optimization}", path.display());
        assert_eq!(code, expected_exit(path), "{} exit code", path.display());
    }
}

fn programs() -> Vec<PathBuf> {
    let mut paths: Vec<_> = std::fs::read_dir("tests/programs")
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "pk"))
        .collect();
    paths.sort();
    paths
}

#[test]
fn programs_produce_expected_output() {
    check_outputs(&programs(), 0);
}

#[test]
fn programs_behave_the_same_optimized() {
    check_outputs(&programs(), 2);
}

#[test]
fn examples_produce_expected_output() {
    let examples: Vec<_> = ["basic", "hello", "structs", "iterators", "reflect"]
        .iter()
        .map(|name| PathBuf::from(format!("examples/{name}.pk")))
        .collect();
    check_outputs(&examples, 0);
}

#[test]
fn symbols_are_mangled() {
    let ir = compile_ir(Path::new("tests/programs/functions.pk"));
    for symbol in [
        "@main(",
        "@_P9functions9factorialFy(",
        "@_P9functions5outerFi(",
        "@_P9functions5outer6helperFi(",
        "@_P9functions5outer5twiceFi(",
        "@_P9functions5outer2$25twiceFi(",
    ] {
        assert!(ir.contains(symbol), "missing {symbol} in:\n{ir}");
    }
    // Everything but `main` is internal
    assert!(ir.contains("define i32 @main("));
    assert!(ir.contains("define internal i64 @_P9functions9factorialFy("));
}

#[test]
fn mangled_names_demangle() {
    let names = [
        (
            "_P9functions5outer2$25twiceFi",
            "functions::outer::$2::twice(s32)",
        ),
        (
            "_P9iterators9bytes_getFRL5BytesEm",
            "iterators::bytes_get(&iterators::Bytes, usize)",
        ),
        (
            "_P9iterators7first_nFIyi",
            "iterators::first_n(iter u64, s32)",
        ),
        (
            "_P9iterators5rangeFii.resume",
            "iterators::range(s32, s32) [.resume]",
        ),
    ];
    for (mangled, expected) in names {
        assert_eq!(
            minlang::codegen::mangle::demangle(mangled).as_deref(),
            Some(expected)
        );
    }
}

#[test]
fn iterator_example_uses_expected_symbols() {
    let ir = compile_ir(Path::new("examples/iterators.pk"));
    for symbol in [
        "_P9iterators9bytes_getFRL5BytesEm",
        "_P9iterators7first_nFIyi",
        "_P9iterators5rangeFii",
    ] {
        assert!(ir.contains(symbol), "missing {symbol}");
    }
}

/// `std::reflection::demangle`, written in minlang, reads every symbol the
/// compiler makes for the test programs and examples exactly as the
/// compiler's own demangler does, and rejects the same broken ones.
#[test]
fn standard_demangle_matches_the_compiler() {
    if !have("clang") {
        eprintln!("skipping: clang not found");
        return;
    }
    let mut symbols = std::collections::BTreeSet::new();
    let mut paths = programs();
    for example in ["basic", "hello", "structs", "iterators", "reflect"] {
        paths.push(PathBuf::from(format!("examples/{example}.pk")));
    }
    for path in &paths {
        let ir = compile_ir(path);
        for (start, _) in ir.match_indices("@_P") {
            let symbol: String = ir[start + 1..]
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '$' | '.'))
                .collect();
            symbols.insert(symbol);
        }
    }
    assert!(symbols.len() > 50, "only found {symbols:?}");
    // Broken and foreign ones too: every prefix of a few, and others
    for symbol in ["_P3geo3addFL5PointES_", "_P3geo1fFPA4_hUOPhIA2_y"] {
        for end in 0..symbol.len() {
            symbols.insert(symbol[..end].to_owned());
        }
    }
    for other in [
        "main",
        "_ZN3geo6originEv",
        "_P3geo1fFS_",
        "_P3geo1fFQ",
        "_P0",
        "_PT",
    ] {
        symbols.insert(other.to_owned());
    }

    let source = scratch("demangle_all.pk");
    std::fs::write(
        &source,
        "import std::io::printf;
import std::reflection::demangle;
fn main(argc: s32, argv: u8[?][?]) -> s32 {
    let buffer: u8[512]{0};
    for (let i: s32 = 1; i < argc; i++) {
        let length = demangle(argv[i], buffer, sizeof(buffer));
        printf(\"%lld %s\\n\", length, buffer);
    }
    0
}
",
    )
    .unwrap();
    let module = compile_module(&source);
    let standard = codegen::standard_modules().unwrap();
    let mut modules = vec![&module];
    modules.extend(&standard);
    let executable = scratch("demangle_all");
    codegen::driver::link_executable(&modules, &executable, 0).unwrap();

    let symbols: Vec<_> = symbols.into_iter().collect();
    let output = Command::new(&executable).args(&symbols).output().unwrap();
    assert!(output.status.success());
    let output = String::from_utf8_lossy(&output.stdout);
    let lines: Vec<_> = output.lines().collect();
    assert_eq!(lines.len(), symbols.len());
    for (symbol, line) in symbols.iter().zip(lines) {
        let expected = match codegen::mangle::demangle(symbol) {
            Some(demangled) => format!("{} {demangled}", demangled.len()),
            None => "-1 ".to_owned(),
        };
        assert_eq!(line, expected, "{symbol}");
    }
}

#[test]
fn every_module_names_the_compiler() {
    let ir = compile_ir(Path::new("examples/hello.pk"));
    assert!(ir.contains("!llvm.ident = !{!0}"), "{ir}");
    assert!(ir.contains(minlang::COMPILER_STRING), "{ir}");
    // Without debug info, no locations
    assert!(!ir.contains("!dbg"), "{ir}");
}

#[test]
fn debug_info_describes_functions_variables_and_types() {
    let mut programs = programs();
    programs.extend(
        ["basic", "hello", "structs", "iterators", "reflect", "fib"]
            .iter()
            .map(|name| PathBuf::from(format!("examples/{name}.pk"))),
    );
    for path in programs {
        let mut module = compile_module(&path);
        module.debug = true;
        let ir = TextBackend.emit(&module).unwrap();
        verify(
            &ir,
            &format!("{}-debug", path.file_stem().unwrap().to_str().unwrap()),
        );
    }

    let mut module = compile_module(Path::new("examples/reflect.pk"));
    module.debug = true;
    let ir = TextBackend.emit(&module).unwrap();
    for expected in [
        "!DICompileUnit(language: DW_LANG_C11",
        "producer: \"minlang ",
        "!DIFile(filename: \"reflect.pk\"",
        "!DISubprogram(name: \"main\"",
        // Reflected structs start with `_typeinfo`
        "!DICompositeType(tag: DW_TAG_structure_type, name: \"Point\"",
        "!DIDerivedType(tag: DW_TAG_member, name: \"_typeinfo\"",
        // Enums with data are a tag and a union of the variants
        "!DICompositeType(tag: DW_TAG_enumeration_type, name: \"Color\"",
        "!DIEnumerator(name: \"Green\"",
        "!DICompositeType(tag: DW_TAG_union_type, name: \"Shape::payload\"",
        "!DILocalVariable(name: \"shape\"",
        "#dbg_declare(ptr",
        ", !dbg !",
    ] {
        assert!(ir.contains(expected), "no `{expected}` in:\n{ir}");
    }
}

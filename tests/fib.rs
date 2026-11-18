//! Checks `examples/fib.pk`, a Fibonacci calculator with its own big
//! integers, against `num-bigint`. Skipped (with a message) if clang is
//! missing.

use std::path::{Path, PathBuf};
use std::process::Command;

use minlang::codegen;
use minlang::{Checker, Parser, Tokenizer};
use num_bigint::BigUint;

const PROGRAM: &str = "examples/fib.pk";

fn have(tool: &str) -> bool {
    Command::new(tool)
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success())
}

/// Compiles `PROGRAM` to an executable at `optimization`.
fn build(optimization: u8) -> PathBuf {
    let source = std::fs::read_to_string(PROGRAM).unwrap();
    let tokens = Tokenizer::new(source, Some(PROGRAM))
        .tokenize()
        .unwrap_or_else(|errors| panic!("tokenizer failed: {errors:?}"));
    let ast = Parser::new(tokens, Some(PROGRAM))
        .parse()
        .unwrap_or_else(|errors| panic!("parser failed: {errors:?}"))
        .clone();
    let program = Checker::new(Some(PROGRAM))
        .check(&ast)
        .unwrap_or_else(|errors| panic!("checker failed: {errors:?}"));
    let module = codegen::lower(&ast, &program, Some(PROGRAM)).unwrap();

    let directory = std::env::temp_dir().join(format!("minlang-fib-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let executable = directory.join(format!("fib-O{optimization}"));
    let standard = codegen::standard_modules().unwrap();
    let mut modules = vec![&module];
    modules.extend(&standard);
    codegen::driver::link_executable(&modules, &executable, optimization)
        .unwrap_or_else(|error| panic!("{error}"));
    executable
}

/// What the program prints for `n`, without surrounding whitespace.
fn run(executable: &Path, n: u64) -> String {
    let output = Command::new(executable)
        .arg(n.to_string())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "fib {n} exited with {:?}: {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

/// The `n`th Fibonacci number, counting `fib(1) = fib(2) = 1`.
fn fibonacci(n: u64) -> BigUint {
    let (mut a, mut b) = (BigUint::from(0u8), BigUint::from(1u8));
    for _ in 1..n {
        let next = &a + &b;
        a = b;
        b = next;
    }
    b
}

/// Every `n` up to 100 covers one 64-bit limb and the step to two (at 94);
/// the larger ones need several.
fn inputs() -> Vec<u64> {
    (1..=100).chain([128, 186, 187, 200, 500, 1000]).collect()
}

fn check_against_reference(optimization: u8) {
    if !have("clang") {
        eprintln!("skipping: clang not found");
        return;
    }
    let executable = build(optimization);
    let wrong: Vec<String> = inputs()
        .into_iter()
        .filter_map(|n| {
            let found = run(&executable, n);
            let expected = fibonacci(n).to_string();
            (found != expected).then(|| format!("fib({n}): expected {expected}, found {found}"))
        })
        .collect();
    assert!(
        wrong.is_empty(),
        "{} of {} inputs wrong at -O{optimization}:\n{}",
        wrong.len(),
        inputs().len(),
        wrong.join("\n")
    );
}

#[test]
fn fib_matches_num_bigint() {
    check_against_reference(0);
}

#[test]
fn fib_matches_num_bigint_optimized() {
    check_against_reference(2);
}

#[test]
fn reference_is_right() {
    // Known values, so a mistake here can't hide one in the program
    assert_eq!(fibonacci(1).to_string(), "1");
    assert_eq!(fibonacci(2).to_string(), "1");
    assert_eq!(fibonacci(10).to_string(), "55");
    assert_eq!(fibonacci(93).to_string(), "12200160415121876738");
    assert_eq!(fibonacci(94).to_string(), "19740274219868223167");
    assert_eq!(fibonacci(100).to_string(), "354224848179261915075");
}

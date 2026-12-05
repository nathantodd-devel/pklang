//! Tests of the command-line tools: `pkcc`, `pkld` and the rest.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// Every tool, and where it was built.
const TOOLS: &[(&str, &str)] = &[
    ("pkcc", env!("CARGO_BIN_EXE_pkcc")),
    ("pkld", env!("CARGO_BIN_EXE_pkld")),
    ("pkrun", env!("CARGO_BIN_EXE_pkrun")),
    ("pklint", env!("CARGO_BIN_EXE_pklint")),
    ("pkemit", env!("CARGO_BIN_EXE_pkemit")),
    ("pkfilt", env!("CARGO_BIN_EXE_pkfilt")),
    ("pklsp", env!("CARGO_BIN_EXE_pklsp")),
];

fn run_tool(path: &str, args: &[&str]) -> Output {
    Command::new(path).args(args).output().unwrap()
}

fn pkcc(args: &[&str]) -> Output {
    run_tool(env!("CARGO_BIN_EXE_pkcc"), args)
}

fn pkld(args: &[&str]) -> Output {
    run_tool(env!("CARGO_BIN_EXE_pkld"), args)
}

fn pkrun(args: &[&str]) -> Output {
    run_tool(env!("CARGO_BIN_EXE_pkrun"), args)
}

fn pklint(args: &[&str]) -> Output {
    run_tool(env!("CARGO_BIN_EXE_pklint"), args)
}

fn pkemit(args: &[&str]) -> Output {
    run_tool(env!("CARGO_BIN_EXE_pkemit"), args)
}

fn pkfilt(args: &[&str]) -> Output {
    run_tool(env!("CARGO_BIN_EXE_pkfilt"), args)
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn have_clang() -> bool {
    let found = Command::new("clang").arg("--version").output().is_ok();
    if !found {
        eprintln!("skipping: clang not found");
    }
    found
}

fn scratch(name: &str) -> PathBuf {
    let directory = std::env::temp_dir().join(format!("pklang-cli-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    directory.join(name)
}

fn write_program(name: &str, source: &str) -> String {
    let path = scratch(name);
    std::fs::write(&path, source).unwrap();
    path.to_str().unwrap().to_owned()
}

#[test]
fn every_tool_describes_itself() {
    for (name, path) in TOOLS {
        let run = |flag: &str| Command::new(path).arg(flag).output().unwrap();
        let version = run("--version");
        assert!(stdout(&version).starts_with(&format!("{name} ")), "{name}");
        let help = run("--help");
        assert!(help.status.success());
        assert!(stdout(&help).contains(&format!("Usage: {name}")), "{name}");
    }
}

#[test]
fn missing_arguments_are_usage_errors() {
    let output = pkrun(&[]);
    assert_eq!(output.status.code(), Some(2));
    assert!(stderr(&output).contains("Usage: pkrun"));
}

#[test]
fn check_is_silent_on_success() {
    let output = pklint(&["examples/hello.pk"]);
    assert!(output.status.success());
    assert_eq!(stdout(&output), "");
    assert_eq!(stderr(&output), "");
}

#[test]
fn errors_show_the_source_line() {
    let file = write_program(
        "bad.pk",
        "fn f() -> s32 {\n    let a = count + 1;\n    a\n}\n",
    );
    let output = pklint(&[&file]);
    assert_eq!(output.status.code(), Some(1));
    let expected = format!(
        "error: Undefined name 'count'\n \
         --> {file}:2:13\n  \
         |\n\
         2 |     let a = count + 1;\n  \
         |             ^^^^^\n\n\
         error: could not compile `{file}` due to an error\n"
    );
    assert_eq!(stderr(&output), expected);
}

#[test]
fn errors_from_every_stage_are_rendered() {
    let lexer = write_program("lex.pk", "let a = $;\n");
    assert!(stderr(&pklint(&[&lexer])).contains("Unexpected character '$'"));

    let parser = write_program("parse.pk", "let a = ;\nlet b = ;\n");
    let output = stderr(&pklint(&[&parser]));
    assert!(output.contains("2 | let b = ;"), "{output}");
    assert!(output.ends_with("due to 2 errors\n"), "{output}");
}

#[test]
fn colors_only_when_asked() {
    let file = write_program("color.pk", "let a = b;\n");
    assert!(!stderr(&pklint(&[&file])).contains('\x1b'));
    assert!(stderr(&pklint(&["--color", "always", &file])).contains("\x1b[1;31merror"));
}

#[test]
fn missing_files_are_reported() {
    let output = pklint(&["does-not-exist.pk"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).starts_with("error: could not read `does-not-exist.pk`"));
}

#[test]
fn emit_prints_each_stage() {
    let tokens = pkemit(&["tokens", "examples/basic.pk"]);
    assert!(stdout(&tokens).contains("\"type\": \"Keyword\""));

    let ast = pkemit(&["ast", "examples/basic.pk"]);
    assert!(stdout(&ast).contains("\"type\": \"FunctionDeclarationExpression\""));

    let llvm = pkemit(&["llvm", "examples/basic.pk"]);
    assert!(stdout(&llvm).contains("define i32 @main("));

    let path = scratch("basic.ll");
    let output = pkemit(&["llvm", "examples/basic.pk", "-o", path.to_str().unwrap()]);
    assert_eq!(stdout(&output), "");
    assert!(
        std::fs::read_to_string(path)
            .unwrap()
            .contains("define i32 @main(")
    );
}

#[test]
fn emit_asm_matches_what_pkcc_compiles() {
    if !have_clang() {
        return;
    }
    let directory = write_project("asm", &[("shapes/geo.pk", GEO), ("main.pk", MAIN)]);
    let path = |name: &str| directory.join(name).to_str().unwrap().to_owned();

    let assembly = pkemit(&["asm", &path("shapes/geo.pk")]);
    assert!(assembly.status.success(), "{}", stderr(&assembly));
    assert!(stdout(&assembly).contains("_P3geo3addF"));
    assert!(!stdout(&assembly).contains('\0'));
    assert!(!stdout(&assembly).contains(".debug_line"));
    let debug = pkemit(&["asm", "-g", &path("shapes/geo.pk")]);
    assert!(stdout(&debug).contains(".debug_line"));
    let optimized = pkemit(&["asm", "-O2", &path("shapes/geo.pk")]);
    assert_ne!(stdout(&assembly), stdout(&optimized));

    // Assembling it gives the code `pkcc -c` writes
    for level in ["-O0", "-O2"] {
        for (file, name) in [("main.pk", "main"), ("shapes/geo.pk", "geo")] {
            let source = path(&format!("{name}.s"));
            let output = pkemit(&["asm", level, &path(file), "-o", &source]);
            assert!(output.status.success(), "{}", stderr(&output));
            assert_eq!(stdout(&output), "");
            let object = path(&format!("{name}.o"));
            let assembled = Command::new("clang")
                .args(["-c", &source, "-o", &object])
                .output()
                .unwrap();
            assert!(assembled.status.success(), "{}", stderr(&assembled));

            let compiled = path(&format!("{name}-pkcc.o"));
            let output = pkcc(&["-c", level, &path(file), "-o", &compiled]);
            assert!(output.status.success(), "{}", stderr(&output));
            // Every function is in a `.text.<name>` section of its own
            let text = |object: &str| {
                let output = Command::new("objdump")
                    .args(["-d", object])
                    .output()
                    .unwrap();
                assert!(output.status.success(), "{}", stderr(&output));
                // Past the line naming the file
                stdout(&output)
                    .split_once("Disassembly")
                    .unwrap()
                    .1
                    .to_owned()
            };
            assert_eq!(text(&object), text(&compiled), "{file} {level}");
        }
        let program = path("linked");
        let linked = pkld(&[&path("main.o"), &path("geo.o"), "-o", &program]);
        assert!(linked.status.success(), "{}", stderr(&linked));
        let output = Command::new(&program).output().unwrap();
        assert_eq!(stdout(&output), "4 6\n");
    }
}

/// The linker drops functions and globals nothing reaches from `main`, even
/// public ones, and the standard library's.
#[test]
#[cfg(target_os = "linux")]
fn executables_leave_out_unused_code() {
    let source = write_program(
        "shake.pk",
        "import std::io::printf;\n\
         pub let spare: u32 = 5;\n\
         pub fn unused() -> s32 { 7 }\n\
         pub fn used() -> s32 { 6 }\n\
         fn main() -> s32 {\n    printf(\"%d\\n\", used());\n    0\n}\n",
    );
    for level in ["-O0", "-O2"] {
        let program = scratch("shake");
        let program = program.to_str().unwrap();
        let output = pkcc(&[level, &source, "-o", program]);
        assert!(output.status.success(), "{}", stderr(&output));
        assert_eq!(stdout(&Command::new(program).output().unwrap()), "6\n");

        let symbols = stdout(&Command::new("nm").arg(program).output().unwrap());
        let has = |name: &str| symbols.lines().any(|line| line.contains(name));
        assert!(!has("6unusedF"), "{level}: {symbols}");
        assert!(!has("5spare"), "{level}: {symbols}");
        assert!(!has("demangle"), "{level}: {symbols}");
        if level == "-O0" {
            // At -O2 it's inlined
            assert!(has("4usedF"), "{level}: {symbols}");
        }
    }
}

/// Writing past a local array is caught when the function returns, unless
/// stack protection is off.
#[test]
#[cfg(target_os = "linux")]
fn stack_canaries_catch_overflows() {
    if !have_clang() {
        return;
    }
    let source = write_program(
        "smash.pk",
        "import std::mem::memset;\n\
         fn fill(count: usize) -> s32 {\n    let buffer: u8[16]{0};\n    memset(buffer, 65, count);\n    \
         buffer[15] as s32\n}\n\
         fn add(a: s32, b: s32) -> s32 { a + b }\n\
         fn main(argc: s32) -> s32 {\n    add(fill(16), fill(64 * argc as usize))\n}\n",
    );
    for level in ["-O0", "-O2"] {
        let output = pkrun(&[level, &source]);
        assert!(
            stderr(&output).contains("stack smashing detected"),
            "{level}: {}",
            stderr(&output)
        );
        assert!(!output.status.success());
    }

    // `strong` protects functions with arrays, `all` every one, and `off`
    // none. Every function has the attribute; code generation decides.
    let protected = |level: &str| {
        let output = pkemit(&["asm", "--stack-protector", level, &source]);
        assert!(output.status.success(), "{}", stderr(&output));
        let text = stdout(&output);
        ["4fill", "3add"].map(|name| {
            // From the function's label, like `_P5smash4fillFm:`, to the
            // end of its body
            let mut lines = text.lines().skip_while(|line| {
                !line
                    .split_once(':')
                    .is_some_and(|(label, _)| label.starts_with("_P") && label.contains(name))
            });
            assert!(lines.next().is_some(), "no {name} in {text}");
            lines
                .take_while(|line| !line.starts_with(".Lfunc_end"))
                .any(|line| line.contains("__stack_chk_fail"))
        })
    };
    assert_eq!(protected("strong"), [true, false]);
    assert_eq!(protected("all"), [true, true]);
    assert_eq!(protected("off"), [false, false]);
}

#[test]
fn timings_only_with_time() {
    assert_eq!(stderr(&pkemit(&["tokens", "examples/basic.pk"])), "");
    let output = stderr(&pkemit(&["--time", "llvm", "examples/basic.pk"]));
    for stage in ["Tokenizing", "Parsing", "Checking", "Generating code"] {
        assert!(output.contains(stage), "{output}");
    }
}

#[test]
fn run_passes_arguments_and_exit_code() {
    if !have_clang() {
        return;
    }
    let output = pkrun(&["examples/hello.pk", "--", "a", "b"]);
    assert!(output.status.success());
    assert!(stdout(&output).contains("2 arguments\n"));

    let output = pkrun(&["-O2", "tests/programs/functions.pk"]);
    assert_eq!(output.status.code(), Some(7));
    assert_eq!(stdout(&output), "2432902008176640000\n24\n");
}

#[test]
fn build_names_the_output_after_the_file() {
    if !have_clang() {
        return;
    }
    let directory = scratch("build");
    std::fs::create_dir_all(&directory).unwrap();
    let source = std::fs::canonicalize("examples/structs.pk").unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_pkcc"))
        .args([source.to_str().unwrap()])
        .current_dir(&directory)
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", stderr(&output));

    let built = Command::new(directory.join("structs")).output().unwrap();
    assert!(stdout(&built).starts_with("area: 10.000000\n"));
}

/// Writes `files`, as (relative path, source), into a scratch directory.
fn write_project(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let directory = scratch(name);
    let _ = std::fs::remove_dir_all(&directory);
    for (path, source) in files {
        let path = directory.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, source).unwrap();
    }
    directory
}

const GEO: &str = "pub struct Point { x: s32, y: s32 }
pub fn add(a: Point, b: Point) -> Point { Point { x: a.x + b.x, y: a.y + b.y } }
";

const MAIN: &str = "import std::io::printf;
import shapes::geo;

fn main() -> s32 {
    let p: geo::Point = geo::add(geo::Point { x: 1, y: 2 }, geo::Point { x: 3, y: 4 });
    printf(\"%d %d\\n\", p.x, p.y);
    0
}
";

#[test]
fn a_missing_standard_library_is_reported() {
    let output = Command::new(env!("CARGO_BIN_EXE_pklint"))
        .args(["examples/basic.pk"])
        .env("PKLANG_STD", "/nonexistent/std")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("could not find the standard library"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn run_links_imported_files() {
    if !have_clang() {
        return;
    }
    let directory = write_project("imports", &[("shapes/geo.pk", GEO), ("main.pk", MAIN)]);
    let output = pkrun(&[directory.join("main.pk").to_str().unwrap()]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stdout(&output), "4 6\n");
}

#[test]
fn build_c_compiles_one_file_to_an_object() {
    if !have_clang() {
        return;
    }
    let directory = write_project("objects", &[("shapes/geo.pk", GEO), ("main.pk", MAIN)]);
    let build = |args: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_pkcc"))
            .args(args)
            .current_dir(&directory)
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", stderr(&output));
    };
    // Named after the file, with `.o`, unless `-o` says otherwise
    build(&["-c", "main.pk"]);
    build(&["-c", "shapes/geo.pk", "-o", "geo-object.o"]);
    assert!(directory.join("main.o").is_file());

    let link = Command::new("clang")
        .args(["main.o", "geo-object.o", "-o", "linked"])
        .current_dir(&directory)
        .output()
        .unwrap();
    assert!(link.status.success(), "{}", stderr(&link));
    let output = Command::new(directory.join("linked")).output().unwrap();
    assert_eq!(stdout(&output), "4 6\n");
}

const REFLECT_GEO: &str = "pub reflect struct Point { x: s32, y: s32 }
pub fn make() -> Point { Point { x: 1, y: 2 } }
pub fn info() -> *std::reflection::TypeInfo { typeinfo(Point) }
";

const REFLECT_MAIN: &str = "import std::io::printf;
import geo::{Point, make, info};

fn name(value: *any) -> u8[?] { value._typeinfo.name }

fn main() -> s32 {
    let p = make();
    let q = Point { x: 5, y: 6 };
    printf(\"%d %d %s\\n\", (p._typeinfo == q._typeinfo) as s32, (info() == typeinfo(Point)) as s32, name(&q));
    0
}
";

/// A type has one `TypeInfo` in a program, though every file that uses it
/// defines one, even when they're compiled separately.
#[test]
fn type_info_is_shared_between_object_files() {
    if !have_clang() {
        return;
    }
    let directory = write_project(
        "reflect",
        &[("geo.pk", REFLECT_GEO), ("main.pk", REFLECT_MAIN)],
    );
    let output = pkrun(&[directory.join("main.pk").to_str().unwrap()]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stdout(&output), "1 1 Point\n");

    for file in ["geo.pk", "main.pk"] {
        let output = Command::new(env!("CARGO_BIN_EXE_pkcc"))
            .args(["-c", file])
            .current_dir(&directory)
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", stderr(&output));
    }
    let link = Command::new("clang")
        .args(["main.o", "geo.o", "-o", "linked"])
        .current_dir(&directory)
        .output()
        .unwrap();
    assert!(link.status.success(), "{}", stderr(&link));
    let output = Command::new(directory.join("linked")).output().unwrap();
    assert_eq!(stdout(&output), "1 1 Point\n");
}

#[test]
fn demangle_reads_symbols_and_filters_input() {
    let output = pkfilt(&["_P3geo6originF", "printf"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stdout(&output), "geo::origin()\nprintf\n");

    let mut child = Command::new(env!("CARGO_BIN_EXE_pkfilt"))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    {
        use std::io::Write;
        let mut stdin = child.stdin.take().unwrap();
        stdin
            .write_all(b"0000 t _P3geo3addFL5PointES_\n0000 T main\n")
            .unwrap();
    }
    let output = child.wait_with_output().unwrap();
    assert_eq!(
        stdout(&output),
        "0000 t geo::add(geo::Point, geo::Point)\n0000 T main\n"
    );
}

#[test]
fn errors_in_imported_files_show_their_source() {
    let directory = write_project(
        "import-errors",
        &[
            ("geo.pk", "pub fn f() -> s32 {\n    count\n}\n"),
            ("main.pk", "import geo::f;\n"),
        ],
    );
    let output = pklint(&[directory.join("main.pk").to_str().unwrap()]);
    assert_eq!(output.status.code(), Some(1));
    let geo = directory.join("geo.pk");
    let geo = geo.display();
    let expected = format!(
        "error: Undefined name 'count'\n \
         --> {geo}:2:5\n  \
         |\n\
         2 |     count\n  \
         |     ^^^^^\n\n\
         error: could not compile `{geo}` due to an error\n"
    );
    assert_eq!(stderr(&output), expected);
}

#[test]
fn modules_with_the_same_name_are_rejected() {
    let directory = write_project(
        "clash",
        &[
            ("a/geo.pk", "pub fn f() {}"),
            (
                "geo.pk",
                "import a::geo; pub fn main() -> s32 { geo::f(); 0 }",
            ),
        ],
    );
    let output = pkcc(&[directory.join("geo.pk").to_str().unwrap()]);
    assert_eq!(output.status.code(), Some(1));
    assert!(
        stderr(&output).contains("have the same module name"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn modules_example_produces_expected_output() {
    if !have_clang() {
        return;
    }
    let output = pkrun(&["examples/modules/main.pk"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let expected = std::fs::read_to_string("examples/modules/main.out").unwrap();
    assert_eq!(stdout(&output), expected);
}

/// Three files sharing reflected types, compiled together by `pkrun`, and each
/// on its own by `pkcc -c` and linked by clang, at -O0 and -O2. Each file
/// must name what it imports exactly as the file defining it does, or linking
/// fails, and must name type information the same, so the linker merges it
/// into one `TypeInfo` per type.
#[test]
fn reflection_and_symbols_agree_across_files() {
    if !have_clang() {
        return;
    }
    let directory = Path::new("tests/modules/reflection");
    let expected = std::fs::read_to_string(directory.join("main.out")).unwrap();
    let output = pkrun(&[directory.join("main.pk").to_str().unwrap()]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stdout(&output), expected);

    let scratch = scratch("reflection-objects");
    std::fs::create_dir_all(&scratch).unwrap();
    for optimization in ["-O0", "-O2"] {
        let mut objects = Vec::new();
        for file in ["shapes/base.pk", "geo.pk", "main.pk"] {
            let object = scratch.join(Path::new(file).with_extension("o").file_name().unwrap());
            let output = pkcc(&[
                "-c",
                optimization,
                directory.join(file).to_str().unwrap(),
                "-o",
                object.to_str().unwrap(),
            ]);
            assert!(output.status.success(), "{file}: {}", stderr(&output));
            objects.push(object);
        }
        let program = scratch.join("linked");
        let link = Command::new("clang")
            .args(&objects)
            .arg("-o")
            .arg(&program)
            .output()
            .unwrap();
        assert!(link.status.success(), "{}", stderr(&link));
        let output = Command::new(&program).output().unwrap();
        assert_eq!(stdout(&output), expected, "{optimization}");
    }
}

fn contains(haystack: &[u8], needle: &str) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle.as_bytes())
}

#[test]
fn executables_name_the_compiler_and_g_adds_debug_info() {
    if !have_clang() {
        return;
    }
    let plain = scratch("tagged");
    let debug = scratch("debuggable");
    let build = |output: &Path, debug: bool| {
        let mut args = vec!["examples/fib.pk", "-o", output.to_str().unwrap()];
        if debug {
            args.push("-g");
        }
        let built = pkcc(&args);
        assert!(built.status.success(), "{}", stderr(&built));
        std::fs::read(output).unwrap()
    };

    // The compiler's name is in `.comment` either way
    let plain = build(&plain, false);
    assert!(contains(&plain, pklang::COMPILER_STRING));
    assert!(!contains(&plain, ".debug_info"));

    let debug = build(&debug, true);
    assert!(contains(&debug, ".debug_info"));
    assert!(contains(&debug, ".debug_line"));
    // Functions and variables by their source names, and types by theirs
    for name in ["add_assign_BigInt", "carry", "BigInt", "parts", "fib.pk"] {
        assert!(contains(&debug, name), "no `{name}` in the debug info");
    }
}

#[test]
fn g_debug_info_works_in_gdb() {
    let found = Command::new("gdb").arg("--version").output().is_ok();
    if !found || !have_clang() {
        eprintln!("skipping: gdb not found");
        return;
    }
    let executable = scratch("fib-gdb");
    let built = pkcc(&["-g", "examples/fib.pk", "-o", executable.to_str().unwrap()]);
    assert!(built.status.success(), "{}", stderr(&built));
    let output = Command::new("gdb")
        .args(["-q", "-batch", "-nx"])
        .args(["-ex", "set debuginfod enabled off"])
        .args(["-ex", "break add_assign_BigInt"])
        .args(["-ex", "run 5"])
        .args(["-ex", "print *self"])
        .args(["-ex", "next"])
        .args(["-ex", "info locals"])
        .arg(&executable)
        .output()
        .unwrap();
    let text = stdout(&output);
    // Stopped on the body's first line, after the parameters are stored
    assert!(
        text.contains("add_assign_BigInt (self=0x") && text.contains("at fib.pk:81"),
        "{text}"
    );
    assert!(text.contains("{parts = 0x"), "{text}");
    assert!(text.contains("len = 1"), "{text}");
}

/// `std::reflection::demangle` is written in pklang, so a program calling it
/// needs the standard library's code, which `pkcc -c` leaves out.
const DEMANGLES: &str = "import std::io::printf;
import std::reflection::demangle;
import shapes::geo;

fn main() -> s32 {
    let name: u8[64]{0};
    demangle(\"_P3geo6originF\", name, sizeof(name));
    let p: geo::Point = geo::add(geo::Point { x: 1, y: 2 }, geo::Point { x: 3, y: 4 });
    printf(\"%s %d\\n\", name, p.x);
    0
}
";

#[test]
fn pkld_links_objects_with_the_standard_library() {
    if !have_clang() {
        return;
    }
    let directory = write_project("pkld", &[("shapes/geo.pk", GEO), ("main.pk", DEMANGLES)]);
    let run_in = |tool: &str, args: &[&str]| {
        let output = Command::new(tool)
            .args(args)
            .current_dir(&directory)
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", stderr(&output));
    };
    for file in ["main.pk", "shapes/geo.pk"] {
        run_in(env!("CARGO_BIN_EXE_pkcc"), &["-c", file]);
    }
    for (args, program) in [
        (&["main.o", "geo.o"][..], "a.out"),
        (
            &["-O2", "-L.", "-lc", "main.o", "geo.o", "-o", "linked"],
            "linked",
        ),
    ] {
        run_in(env!("CARGO_BIN_EXE_pkld"), args);
        let output = Command::new(directory.join(program)).output().unwrap();
        assert_eq!(stdout(&output), "geo::origin() 4\n");
    }

    // Archives work as objects do
    run_in("ar", &["rcs", "libgeo.a", "geo.o"]);
    for (archive, program) in [("libgeo.a", "archive"), ("-lgeo", "library")] {
        run_in(
            env!("CARGO_BIN_EXE_pkld"),
            &["main.o", "-L.", archive, "-o", program],
        );
        let output = Command::new(directory.join(program)).output().unwrap();
        assert_eq!(stdout(&output), "geo::origin() 4\n");
    }
}

#[test]
fn pkld_reports_what_it_cannot_link() {
    assert_eq!(pkld(&[]).status.code(), Some(2));

    let missing = pkld(&["does-not-exist.o"]);
    assert_eq!(missing.status.code(), Some(1));
    assert!(stderr(&missing).starts_with("error: could not read `does-not-exist.o`"));

    if !have_clang() {
        return;
    }
    // Without the file defining what it imports
    let directory = write_project("unlinked", &[("shapes/geo.pk", GEO), ("main.pk", MAIN)]);
    let object = directory.join("main.o");
    let object = object.to_str().unwrap();
    let main = directory.join("main.pk");
    let compiled = pkcc(&["-c", main.to_str().unwrap(), "-o", object]);
    assert!(compiled.status.success(), "{}", stderr(&compiled));
    let program = directory.join("linked");
    let output = pkld(&[object, "-o", program.to_str().unwrap()]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("undefined"), "{}", stderr(&output));
}

#[test]
fn defines_choose_what_is_compiled() {
    let directory = scratch("defines");
    std::fs::create_dir_all(&directory).unwrap();
    let source = directory.join("defines.pk");
    std::fs::write(
        &source,
        "#if (defined(DEBUG) && DEBUG) { const LEVEL = 2; } #else { const LEVEL = 1; }\n\
         static_assert(LEVEL == EXPECTED);\n\
         fn main() -> s32 { 0 }\n",
    )
    .unwrap();
    let source = source.to_str().unwrap();
    assert!(
        pklint(&["-D", "EXPECTED=2", "-D", "DEBUG", source])
            .status
            .success()
    );
    assert!(
        pklint(&["-D", "EXPECTED=1", "-D", "DEBUG=false", source])
            .status
            .success()
    );
    assert!(pklint(&["-D", "EXPECTED=0x1", source]).status.success());
    assert!(!pklint(&["-D", "EXPECTED=2", source]).status.success());

    let output = pklint(&["-D", "EXPECTED=two", source]);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("must be an integer"),
        "{}",
        stderr(&output)
    );
}

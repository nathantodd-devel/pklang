# pklang

A small, C-like systems language with explicitly sized integer/float types —
and the Rust compiler that turns it into native executables through LLVM.
It aims to stay close to C, so it will never have generics (see
[Roadmap](#roadmap)).

> **Status: early work-in-progress.** The whole pipeline works: lexing,
> parsing, type checking and LLVM IR generation, and every example compiles
> and runs. Expect breaking changes.

## What it looks like

`.pk` source files look roughly like this ([`examples/hello.pk`](examples/hello.pk)):

```rust
import std::io::printf;
import std::str::strcat;
import types::{*};

fn main(argc: s32, argv: u8[?][?], envp: u8[?][?]) -> s32 {
    let message: u8[0x40]{0} = {
        strcat(@, "Hello, ");
        strcat(@, "World!\n");
        @
    };

    let xor: u32 = 100u32 ^ 44u32;
    let float: f32 = 1.5f32;

    switch (float) {
        case (1.5) {
            printf("good\n");
            break;
        }
        default {
            printf("WHAT\n");
        }
    }

    printf("%s", message);
    0
}
```

A `case` pattern can be a constant (`1.5`, `-1`, `Color::Red`, `LIMIT + 1`), `_`
to match anything, or a variant pattern. Inside a variant pattern a bare name
binds that part of the value: `case Shape::Circle(radius)` makes `radius`
available in the case body.

Numeric literals carry explicit size/base information: `2u32`, `0x44`,
`0b110110`, `0673` (octal), `2.5f32`, `2e10`, etc. See
[`examples/basic.pk`](examples/basic.pk),
[`examples/structs.pk`](examples/structs.pk),
[`examples/iterators.pk`](examples/iterators.pk),
[`examples/reflect.pk`](examples/reflect.pk),
[`examples/fib.pk`](examples/fib.pk),
[`examples/modules`](examples/modules) (a program split across files) and
[`examples/errors.pk`](examples/errors.pk) (a catalog of intentionally
invalid literals, used to exercise the tokenizer's error reporting).

## Getting started

Requires a Rust toolchain (edition 2024) and LLVM 21's development files
(`llvm-devel` on Fedora, `llvm-21-dev` from [apt.llvm.org](https://apt.llvm.org)
on Debian and Ubuntu), found through `llvm-config`; set
`LLVM_SYS_211_PREFIX` if it's somewhere else. Executables are linked with the
system's C compiler: `cc`, or `$CC`. Install the tools with
`cargo install --path .`, or use `cargo run --bin pkcc --` (or another tool's
name) in place of `pkcc` below.

Without LLVM's development files, `cargo build --no-default-features` builds
tools that write `.ll` text and have `clang` compile it instead.

```bash
pkrun examples/hello.pk              # compile and run
pkrun examples/hello.pk -- a b       # pass arguments to the program
pkcc examples/hello.pk               # writes ./hello
pkcc -O2 -o hi examples/hello.pk     # optimized (-O0 to -O3), named hi
pkcc -c examples/hello.pk            # just an object file: ./hello.o
pkcc -g examples/fib.pk              # with debug info, for gdb or lldb
pkcc --stack-protector all examples/hello.pk   # canaries in every function (default: strong)
pkld -o hello hello.o                # link object files, with the standard library
pkrun --use http examples/http.pk -- https://example.com   # with an optional library
pklint examples/hello.pk             # report errors without compiling
pkcc -D DEBUG -D LEVEL=2 app.pk      # defines for #if (see Compile time)
pkfilt _P3geo6originF                # geo::origin(); with no symbols, filters stdin
pkemit llvm examples/hello.pk        # print the LLVM IR
pkemit llvm -O2 examples/hello.pk    # optimized
pkemit asm -O2 examples/hello.pk     # or the assembly it compiles to
pkemit ast examples/hello.pk         # or the syntax tree, or `tokens`
```

`pkcc` and `pkrun` also compile and link the files the program imports (see
[Modules](#modules)). `pkrun` exits with the program's exit code. `--time` prints how long each
compiler stage takes, and each tool's `--help` describes its options.

Errors show the line they're on, and the parser and checker recover after an
error, so every problem is reported in one run:

```text
error: 'count' may be used before it has been assigned
  --> demo.pk:15:14
   |
15 |         i += count;
   |              ^^^^^

error: could not compile `demo.pk` due to an error
```

They're colored when written to a terminal; `--color always|never` overrides
that, and so does setting `NO_COLOR`.

Run the tests and lints with:

```bash
cargo test
cargo clippy --all-targets --all-features
```

`cargo test` also builds and runs the programs in `tests/programs` and the
examples, comparing their output with the `.out` file next to each. Those
tests are skipped if clang isn't installed. They build through LLVM's API,
or through clang with `--no-default-features`; run both to test both.

## Editor support

`pklsp` is a language server. It reports errors as you type, and
provides hover (types and signatures), go to definition, find references,
highlight of matching names, rename, the document outline, and completion of
keywords, types, names in scope, enum variants after `Enum::` and fields
after `value.`. The standard library's functions and globals are offered
too: choosing `malloc` when it isn't imported adds `import std::mem::malloc;`
after the file's imports. Its semantic tokens color names by what they are, using the
checker: parameters, enum variants, struct fields, built-ins and so on.
It also warns about format strings that don't fit their arguments (see
[`@CFormat`](#standard-library)).

For instant coloring before the server answers, there's a tree-sitter grammar
(`editors/tree-sitter-pklang`, used by Zed, Neovim and Helix) and a TextMate
grammar (used by VS Code).

All of them need `pklsp` on the `PATH`:

```bash
cargo install --path .
```

**Zed:** run *zed: install dev extension* and pick `editors/zed`. Zed builds
the grammar from the commit named in `editors/zed/extension.toml`, so that
commit must contain `editors/tree-sitter-pklang`. For a local checkout, point
`repository` at `file:///path/to/pklang` and `rev` at a local commit.

**VS Code:** in `editors/vscode`, run `npm install`, then either open the
folder and press F5 to try it, or package it with
`npx @vscode/vsce package` and install the `.vsix`. The `pklang.server.path`
setting picks a different executable.

**Neovim (0.11+):** build the parser, then add the directory to the runtime
path. No plugins are needed:

```bash
editors/neovim/build-parser.sh
```

```lua
-- init.lua
vim.opt.rtp:prepend('/path/to/pklang/editors/neovim')
```

**Helix:** follow the comments in `editors/helix/languages.toml`.

The highlight queries are shared: Zed and Neovim link to
`editors/tree-sitter-pklang/queries`, and Helix's copy differs only in capture
names. `cargo test` checks that every keyword and built-in type is in each
grammar, and that the copies agree. When `tree-sitter` is installed it also
runs the grammar's tests and parses every example. After changing
`grammar.js`, run `tree-sitter generate` and `tree-sitter test` in
`editors/tree-sitter-pklang`.

## Syntax overview

Everything is an expression, including declarations and control flow. A
block's last expression, if it has no trailing `;`, is the block's value.

| Construct | Example |
|---|---|
| Import | `import std::io::printf;` `import std::io::{printf, puts};` `import std::math::*;` `import geo;` (see [Modules](#modules)) |
| Namespace | `namespace std::mem { fn copy() {} }`, used as `std::mem::copy()` (see [Namespaces](#namespaces)) |
| Doc comment | `/// Adds two numbers.` on the lines above a declaration, field or variant |
| Public | `pub fn` `pub struct` `pub enum` `pub let` `pub const`: other files can import it |
| Function | `fn add(a: s32, b: s32) -> s32 { a + b }` (return type optional) |
| C function | `extern "C" fn printf(format: u8[?], ...) -> s32;`: defined elsewhere, called by its unmangled name; `...` takes any further arguments |
| Variable | `let x: u32 = 1;` `const y = 2.5;` (type and value optional) |
| Struct | `struct Point { x: f32, y: f32 }`, built with `Point { x: 1.0, y: 2.0 }` |
| C global | `extern "C" let stdout: *FILE;`: a global C defines, used by its unmangled name; no value, outside any function (see [C structs](#c-structs)) |
| C struct | `extern "C" struct Point { x: f64, y: f64 }`: guaranteed to be laid out as C would; `extern "C" struct FILE;` is opaque, used only through pointers (see [C structs](#c-structs)) |
| Enum | `enum Color { Red, Green }` or `enum Flag: u8 { Read = 1, Write = 2 }`, used as `Color::Red` |
| Enum with data | `enum Shape { Circle(f32), Rect { w: f32, h: f32 }, Empty }`, built as `Shape::Circle(1.0)` or `Shape::Rect { w: 1.0, h: 2.0 }` |
| Reflected | `reflect struct Point { ... }` `reflect enum Color { ... }`: values start with `_typeinfo`, and a `*Point` converts to a `*any` (see [Reflection](#reflection)) |
| Generator | `fn evens(n: s32) -> iter s32 { ...; yield i; }`, looped over with `for x in evens(10) { ... }` |
| If | `if (a) { ... } else if (b) { ... } else { ... }` |
| Switch | `switch (x) { case (1) { ...; break; } default { ... } }` (cases fall through without `break`, as in C) |
| Patterns | `case Shape::Circle(r) { ... }` `case Shape::Rect { w, h: height } { ... }` `case _ { ... }` |
| For | `for x in xs { ... }` or `for (x in xs) { ... }` |
| C-style for | `for (let i: usize = 0; i < n; i++) { ... }`, with any clause optional: `for (;;)` |
| For with item | `for (let i: usize = 0; i < len(c); i++; let item = get(c, i)) { ... }` |
| Increment | `i++;` `i--;` (statements only, not expressions) |
| While | `while (cond) { ... }` |
| Loop | `loop { ... }` (repeats until `break`) |
| Do / do-while | `do { ... }` (runs once) or `do { ... } while (cond);` |
| Jumps | `return;` `return x;` `break;` `continue;` |
| Implicit return | `if (p == NULL) { 1 }`: a block's final value that nothing uses returns it from the function (see [below](#implicit-returns)) |
| Assignment | `x = 1;` and compound forms `+=` `-=` `*=` `/=` `%=` `&=` `\|=` `^=` `<<=` `>>=` |
| Cast | `x as u8` |
| Sizes | `sizeof(Point)` `sizeof(buffer)` `alignof(f64)` `countof(buffer)` (elements of a `T[N]`) `offsetof(Point, y)`: `usize` constants, laid out as C does on x86-64. They take a type or a value, whose type is measured without evaluating it; a name that's both is the value |
| Static assertion | `static_assert(sizeof(Header) == 8, "a header is 8 bytes");`: checked while compiling, anywhere a statement or declaration can go (see [Compile time](#compile-time)) |
| Conditional compilation | `#if (os == Os::Linux) { ... } #elif (defined(DEBUG)) { ... } #else { ... }`: only the chosen block is compiled (see [Compile time](#compile-time)) |
| Const fn | `const fn kib(n: usize) -> usize { n * 1024 }`: can also run while compiling, as in `u8[kib(4)]` (see [Compile time](#compile-time)) |
| Type information | `typeinfo(Point)` `typeinfo(*u8)`: the `*std::reflection::TypeInfo` describing a type (see [Reflection](#reflection)) |
| Pointer arithmetic | `p + n` `p - n` `p += n` `p++` step by elements of `*T` or `T[?]` (bytes for `*void`, as in GCC); `p - q` is how many elements apart they are, an `s64` |
| Block | `{ strcat(@, "hi"); @ }`, where `@` is the value being initialized |
| Literals | `42` `0xffu8` `2.5f32` `'a'` `'\n'` `"text"` `true` `false` `NULL` |
| Optional | `?*T` or `?T[?]` may be NULL; `*T` and `T[?]` can't. `if (p != NULL) { *p }` (see [Optional pointers](#optional-pointers)) |
| Null check | `if (p == NULL) { ... }`: `NULL` is a `?*void`, so it compares with any pointer and converts to any `?*T` or `?T[?]`, but not to a `*T` or `T[?]` (references can't be null either) |

The built-in types are `u8` `u16` `u32` `u64` `usize` `s8` `s16` `s32` `s64`
`f32` `f64` and `bool`, plus `any`, which only appears behind a pointer (see
[Reflection](#reflection)); they need no import. Types are named (`s32`, `types::Foo`), pointers (`*T`, or `*void` for any pointer), optional pointers (`?*T` or `?T[?]`, which may be NULL), references (`&T`),
iterators (`iter T`, returned by generators) or arrays (`T[N]`, or `T[?]` for
unknown size). `iter` takes the whole type to its right, so `iter u8[4]` yields
arrays; write `(iter u8)[4]` for an array of iterators. In a `let`, an array type may
carry an initializer: `u8[0x40]{0}`. An array's size can be any
[constant expression](#compile-time): `u8[HEADER + 4]`, `u8[kib(4)]`. Dimensions read as in C, so `u8[4][8]`
is a 4×8 array: 4 elements, each a `u8[8]`. `*u8[4]` is an array of four
pointers; write `*(u8[4])` for a pointer to an array.

### Optional pointers

A `*T` or `T[?]` always points at something; putting `?` in front, as in
`?*T` or `?u8[?]`, makes one that may be `NULL`. Functions that can fail to
allocate or find something say so: `malloc` returns a `?*void`, `strchr` and
`getenv` return a `?u8[?]`, and `free` takes a `?*void`. A `*T` converts to a
`?*T`, but not back: an optional can't be dereferenced, indexed, used for
`.field`, stepped with `+`/`++`, or passed where the plain type is wanted
until it's checked:

```rust
fn sum(list: ?*Node) -> s32 {
    let total = 0;
    let node = list;
    while (node != NULL) {
        total += node.value; // `node` is a `*Node` here
        node = node.next;    // and may be NULL again
    }
    total
}

fn main() -> s32 {
    let values: ?*s32 = malloc(4 * sizeof(s32));
    if (values == NULL) {
        return 1;
    }
    *values = 7; // a `*s32` from here on

    let comma = strchr("a,b", ',');
    if (comma != NULL) {
        printf("%s\n", comma + 1); // a `u8[?]` here
    }
    ...
}
```

Like `iter`, `?` takes the whole type to its right: `?*u8[?]` is an optional
`*u8[?]`, and an array of optional pointers is written `(?*u8)[4]`. Only
pointers and `T[?]` can be optional.

Checking a local variable with `!= NULL` or `== NULL` narrows it to `*T` or `T[?]`
wherever the check holds: in an `if`'s branches, after an `if` whose branch
returns (or `break`s or `continue`s), inside a `while` or `for` loop, and on
the right of `&&` and `||`. Combinations with `&&`, `||` and `!` work too.
Narrowing lasts until the variable is assigned something that may be NULL,
and a loop that assigns it forgets the check on every iteration. Only local
variables and parameters are narrowed: not globals or fields (copy one into a
`let` first), and not variables whose address is taken with `&`. When you
know better than the checker, `p as *T` (or `as T[?]`) asserts that `p`
isn't NULL, without checking.

Operator precedence, lowest to highest:

| Operators | Associativity |
|---|---|
| `=` | right |
| `\|\|` | left |
| `&&` | left |
| `\|` | left |
| `^` | left |
| `&` | left |
| `==` `!=` | left |
| `<` `>` `<=` `>=` | left |
| `<<` `>>` | left |
| `+` `-` | left |
| `*` `/` `%` | left |
| `as` | left |
| unary `-` `!` `*` `&` | prefix |
| call `f(x)`, index `a[i]`, member `a.b` | postfix |

A bare `do { ... }` directly followed by a `while` loop needs a `;` after its
block, or the `while` is read as the `do`'s condition.

In a C-style `for`, each pass runs the condition, then the optional fourth
clause, then the body, then the step; `continue` jumps to the step. The fourth
clause must be a `let`, and its variable is visible in the body only. It's
meant for containers with their own length and accessor functions, without
needing a generator.

### Implicit returns

A block's final value, written without a `;`, is the block's value. When
nothing uses it, because the block belongs to an `if` used as a statement, a
`switch` case, a loop body or a plain `{ ... }`, it returns from the function
instead:

```
fn main() -> s32 {
    let s = String_new(text, strlen(text));
    if (s == NULL) {
        fprintf(stderr, "out of memory\n");
        1                        // return 1;
    }
    String_print(s);             // s isn't NULL here
    0
}
```

This applies to every value, calls included: in a function returning `s32`,
`if (verbose) { printf("hi\n") }` returns `printf`'s result, so end it with
a `;` to carry on. A value that's used isn't returned (`let a = if (c) { 1 }
else { 2 };`), and neither is a call to a function returning nothing. In a
function returning nothing, and in generators, a final value that nothing
uses is thrown away.

### Function pointers

`fn(A, B) -> R` is the type of a pointer to a function, and `fn(A)` of one that
returns nothing. A function's name, used without calling it, is one. They can
be stored, passed, returned, compared and called like functions:

```rust
extern "C" fn qsort(base: *void, count: usize, size: usize,
    compare: fn(*void, *void) -> s32);

fn ascending(a: *void, b: *void) -> s32 {
    let x: *s32 = a;
    let y: *s32 = b;
    *x - *y
}

struct Op { name: u8[?], apply: fn(s32, s32) -> s32 }

qsort(numbers, countof(numbers), sizeof(s32), ascending);
let op = Op { name: "add", apply: add };
printf("%d\n", op.apply(1, 2));
```

- Like `iter`, the result is the whole type to the right of `->`. An array of
  them is written `(fn(s32) -> s32)[4]`.
- An `fn` always points at a function. `?fn(s32)` may be `NULL`, and must be
  checked before it's called, like any [optional](#optional-pointers).
- The types must match exactly: an `fn(s32) -> s32` isn't an
  `fn(s64) -> s64`. `as` converts between them, and to and from `*void` and
  `usize`, without checking.
- Functions can't use the variables of the function around them, so pass a
  `*void` along for context, as in C. Functions that take `...` can't be
  values.
- C can call one if it could declare it: the parameters and result must be
  [types C has](#c-structs), and the result can't be `bool`.

### C structs

`extern "C" struct` declares a struct that C code shares, and guarantees it's
laid out exactly as C lays out the same fields: in order, each at its natural
alignment, as on x86-64. The checker holds it to that. Every field has to be
something C has a layout for: a number, `bool`, a pointer (`*T`, `?*T`,
`T[?]`), a field-less enum, a fixed-size array of those, or another
`extern "C"` struct. A plain struct, an enum whose variants carry data, an
iterator, or a struct C can't see the inside of is an error:

```rust
extern "C" struct tm {
    tm_sec: s32,
    ...
    tm_gmtoff: s64,
    tm_zone: ?u8[?],
}

extern "C" fn gmtime_r(time: *s64, result: *tm) -> ?*tm;
```

The same goes for what an `extern "C" fn` takes and returns, with two more
rules. Any struct it points to must be `extern "C"`, so a C function can't be
handed a struct whose layout isn't guaranteed. Structs and fixed-size arrays
can't be passed or returned by value: C passes structs in registers by rules
pklang doesn't follow yet, and arrays as pointers, so take a `*T` or `T[?]`.

Without a body, `extern "C" struct FILE;` is **opaque**: a C type whose
contents are private to the C library. Its size isn't known, so it can only
be used through a pointer. A `*FILE` can be passed around and compared, but
not dereferenced, built, measured with `sizeof`, or stepped with `+`.
`std::io` declares `FILE` this way, so streams are `*FILE` and `fopen`
returns a `?*FILE`:

```rust
import std::io::{FILE, fopen, fprintf, fclose, stderr};

let file: ?*FILE = fopen("out.txt", "w");
if (file == NULL) {
    fprintf(stderr, "can't open out.txt\n");
    return 1;
}
fprintf(file, "%d\n", 42);
fclose(file);
```

`extern "C" let` declares a global that C defines, like `stdout`. It's
referred to by its C name, has a type but no value, and must be outside any
function; its type follows the same rules as a struct field's.
`extern "C" const` is the same, but can't be assigned. `std::io` declares
`stdin`, `stdout` and `stderr` this way, and `std::process` declares
`environ`. Writing to `stdout` with `fprintf` keeps its order with `printf`,
since they're the same stream:

```rust
extern "C" let optind: s32; // getopt's

fprintf(stdout, "%d\n", optind);
```

## Compile time

Some code runs while compiling, as constant expressions do in C, but further.

**Constant expressions.** Array sizes, enum values, `static_assert`
conditions and `#if` conditions must be constant. A constant expression can
use literals, `const`s set to constant expressions, enum variants, `sizeof`,
`alignof`, `countof` and `offsetof`, casts, arithmetic, comparisons, `!`,
`&&`, `||`, bitwise operators and shifts, and calls to `const fn`s:

```
struct Packet {
    header: u8[HEADER],      // declared below, which is fine
    body: u8[HEADER * 4],
}
const HEADER = 8;
const TOTAL = sizeof(Packet);   // 40
enum Flags: u8 { Read = 1, Write = Read << 1, All = Read | Write }
```

Arithmetic wraps at the width of its type, as at run time: `200u8 + 100u8`
is `44`. A `const` set to an integer without a type stays untyped, like a
literal, so `HEADER` fits a `u8`, an `s64` or a `usize` alike. As in C, an
enum's values can use the variants before it by name. Top-level `const`s
can be used above where they're declared, and a cycle (`const A = B; const B
= A;`) is an error. A `const` can still hold a value only known at run time
(`const start = clock();`); it just can't be used where a constant is needed.
Floats aren't constant expressions.

**`static_assert(condition, "message")`** fails the build with the message
if the condition is false. Without a message it shows the condition:
`Static assertion failed: 'sizeof(Header) == 8' is false`.

**`#if`** compiles one block and skips the rest, which aren't checked at
all, so they can call functions that only exist on another system:

```
#if (os == Os::Windows) {
    extern "C" fn _getpid() -> s32;
    fn pid() -> s32 { _getpid() }
} #else {
    import std::process::getpid;
    fn pid() -> s32 { getpid() }
}
```

`#elif` and `#else` are optional. At the top level or in a namespace the
blocks hold declarations, which become the file's. Inside a function a `#if`
is a block like any other, and has a value: `let level = #if (defined(DEBUG))
{ 2 } #else { 0 };`. Conditions can use:

- `os`, a `std::target::Os` (`Linux`, `MacOs`, `Windows`, `FreeBsd` or
  `Other`), and `arch`, a `std::target::Arch` (`X86_64`, `Aarch64` or
  `Other`). `Os` and `Arch` need no import.
- Defines given on the command line: `-D DEBUG` defines `DEBUG` as `true`,
  and `-D LEVEL=2`, `-D BUFFER=0x400` or `-D TRACE=false` as an integer or
  `bool`. Every tool that reads programs takes `-D`.
- `defined(NAME)`, whether `NAME` was given with `-D`. `&&` and `||` don't
  look at their right side if the left decides, so `defined(DEBUG) &&
  DEBUG` works without `-D DEBUG`.
- Any other constant expression, including `const`s and `const fn` calls.

A top-level `#if` is decided where it is, so its condition can only use the
`const`s and `const fn`s declared above it (and those in other `#if`s
above it), unlike other constant expressions.

**`const fn`** marks a function that can also run while compiling, when it's
called in a constant expression. It's an ordinary function at run time.

```
const fn next_power_of_two(n: usize) -> usize {
    let power: usize = 1;
    while (power < n) {
        power <<= 1;
    }
    power
}

let table: u8[next_power_of_two(100)]{0};   // 128 bytes
```

Its parameters and result must be integers, `bool`s or enums without data,
and it can only call other `const fn`s. While compiling it can use `let`,
assignment, `++`, `if`, `while`, `loop`, `do`, C-style `for`, `break`,
`continue`, `return` and recursion; `switch` and `for ... in` only work at
run time. A call that takes more than ten million steps, or recurses more
than about a hundred deep, is an error rather than a hang, and so is
dividing by zero, with the line it happened on. Only the `const fn`s of the
file being compiled, and of its `#if` blocks, can run while compiling, not
those imported from other files.

## Reflection

`reflect` in front of a `struct`, `enum` or `extern "C" struct` makes its
values carry their type. Every value starts with a hidden first field,
`_typeinfo`, pointing at the `std::reflection::TypeInfo` that describes the
type. It's set whenever a value is built, by a struct literal or a variant,
and whenever a `*void` becomes a pointer to a reflected type, implicitly or
with `as`: `let p: ?*Point = malloc(sizeof(Point));` sets `p._typeinfo`
(unless `malloc` returned NULL), so memory from C has one too. It can be
read but not assigned. The declared fields follow it, so
`offsetof(Point, x)` is 8:

```rust
reflect struct Point { x: s32, y: s32 }   // { _typeinfo, x, y }
reflect enum Color { Red, Green, Blue }   // { _typeinfo, the variant }
reflect enum Shape { Circle(f32), Empty } // { _typeinfo, the variant, its data }
```

A reflected enum still works as a value: `==`, `switch`, `as s32` and
passing it to `printf` all use its variant. C sees it as a struct, so an
`extern "C" fn` takes a `*Color`, or `c as s32`.

**`any`** is the built-in type of "some reflected value". It's only used behind
a pointer: a `*T` or `&T` converts to a `*any` (and a `&T` to a `&any`)
whenever `T` is reflected, so one function can take any of them. It can't be
dereferenced; read its `_typeinfo` to find out what it is, then cast it back:

```rust
import std::reflection::TypeInfo;

fn describe(value: *any) {
    let info: *TypeInfo = value._typeinfo;
    printf("a %s of %zu bytes\n", info.name, info.size);
    if (value._typeinfo == typeinfo(Point)) {
        let point = value as *Point;
        printf("at %d, %d\n", point.x, point.y);
    }
}

describe(&Point { x: 1, y: 2 });
describe(&Color::Green);
```

**`typeinfo(T)`** is the `*TypeInfo` of any type, reflected or not:
`typeinfo(s32)`, `typeinfo(?*Point)`, `typeinfo(u8[4])`. There's one
`TypeInfo` per type in a program, so two types are the same exactly when
their `*TypeInfo`s are equal. That holds across files, including ones
compiled separately with `pkcc -c`.

**`std::reflection`** (in [`std/reflection.pk`](std/reflection.pk)) declares
the descriptions, as `extern "C"` structs so C code can read them too:

| Type | Holds |
|---|---|
| `TypeInfo` | `kind`, `name` ("`*geo::Point`"), `size`, `alignment`, `reflected`, `builtin`, and depending on `kind`: `structure`, `enumeration`, or `element` and `length` |
| `TypeKind` | `Void` `Bool` `Int` `Float` `Struct` `Enum` `Pointer` `Reference` `Optional` `Array` `UnsizedArray` `Iterator` `Function` |
| `BuiltinType` | `U8` … `U64` `Usize` `S8` … `S64` `F32` `F64` `Bool` `Void` |
| `StructInfo` | `name`, `field_count` and `fields`, without `_typeinfo` |
| `FieldInfo` | `name`, `type` (a `*TypeInfo`) and `offset` in bytes |
| `EnumInfo` | `name`, `underlying_type`, `tag_offset` (where the variant is stored), `entry_count` and `entries` |
| `EnumEntryInfo` | `name`, `raw_value`, and the `fields` of a variant with data, at offsets from the start of the enum value; a tuple variant's are named `0`, `1`… |

pklang has no unions, so where C would put the per-kind details in one,
`TypeInfo` has a field for each, set for the kinds that use it and `NULL`
otherwise. [`examples/reflect.pk`](examples/reflect.pk) prints any reflected
value by walking these.

## Modules

Every `.pk` file is a module, named after the file. A file imports another by
its path relative to the importing file, with `::` between directories:

```rust
// main.pk
import std::io::printf;
import shapes::geometry;                  // the module in shapes/geometry.pk
import shapes::geometry::{Point, area};   // or items from it
// import shapes::geometry::*;            // or all of its public items

fn main() -> s32 {
    let p: Point = Point { x: 1.0, y: 2.0 };
    printf("%f\n", area(geometry::Shape::Circle(p.x)));
    0
}
```

Only top-level declarations marked `pub` can be imported; everything else is
private to its file. `import shapes::geometry;` makes the module usable by
name, as `geometry::area` or `geometry::Shape::Circle`. Without it, only the
items named in an `import` are visible. `import a::b;` imports the item `b`
from `a.pk` if that file exists, and otherwise the module in `a/b.pk`. An item
reached through two imports is the same item, so a `Point` from `geometry`
passed through another module is still a `geometry::Point`. The built-in
`types` takes precedence over a file with that name.

**Compiling.** Each file is checked once, after the files it imports, and the
files importing it see only what its `pub` items look like. Each one compiles
to its own LLVM module: `pub` functions and globals get external linkage,
and the importing module declares them. `pkcc main.pk` compiles
every imported file and links them all; `pkcc -c` compiles just the
one file to an object file, so a program can be built piece by piece and
linked with `pkld`:

```bash
pkcc -c shapes/geometry.pk     # writes geometry.o
pkcc -c main.pk                # writes main.o
pkld main.o geometry.o -o main
```

`pkemit llvm` and `pkemit asm` print the named file's module only. The language
server reads imported files from disk, so it sees their last saved contents.

**Limits:**

- Imports can't form a cycle, directly or not.
- Symbols are named after the file, not its directory, so two imported files
  can't have the same name (`a/geo.pk` and `b/geo.pk`). The build reports
  this rather than failing to link.
- A global set by code at startup (not to a constant) may not be set yet when
  another module's startup code reads it, since modules start up in link
  order.

## Namespaces

`namespace a::b { ... }` holds declarations that are reached from outside as
`a::b::name`, as in C++. Inside it, its own names and those of the namespaces
around it need no prefix, and a path may be relative to them: in `namespace
a`, `b::name` means `a::b::name`.

```rust
namespace geo {
    struct Point { x: s32, y: s32 }
    namespace detail {
        fn origin() -> Point { Point { x: 0, y: 0 } }
    }
}

namespace geo {                       // reopened: the names merge
    fn is_origin(p: Point) -> bool { p.x == detail::origin().x }
}

fn main() -> s32 { geo::is_origin(geo::detail::origin()) as s32 }
```

- Namespaces are global, as in C++: importing a file in any form
  (`import lib;`, `import lib::{x}`) merges the `pub` items in its namespaces
  into the namespaces of the same names, so `std::mem::copy` from `lib.pk` is
  just `std::mem::copy`. A name declared twice, in one file or across files,
  is an error.
- `import std::io::printf;`, `import std::io::{printf, puts}` and
  `import std::io::*` make a namespace's items usable by their bare names.
- Namespaces can only appear at the top level or inside other namespaces, and
  can't contain `import`s.
- A namespaced item's symbol includes the namespace after the file's module:
  `std::mem::copy` in `lib.pk` is `lib::std::mem::copy()`.

## Checking

`pklint`, and every tool that compiles, runs the checker after
parsing. Besides undefined names and misplaced constructs, it checks the type
of every expression.

**Types of literals.** A number without a suffix takes the type expected where
it's used: `let a: u8 = 255;`, or `yield 0xFFFD;` in a generator of `u32`. It
must fit that type (`let a: u8 = 256;` is an error). Where nothing is
expected it defaults to `s32` or `f64`. A suffix fixes the type: `2u8`. A
string literal is a null-terminated `u8[N]`, where `N` counts the terminator,
so `"hello"` is a `u8[6]`. Any `u8[N]` can be passed where `u8[?]` is expected.
A character literal is one ASCII character or escape in single quotes, and is
a number without a suffix holding its code: `'0'` is `48`, so `c - '0'` and
`c == '\n'` work for a `u8` `c`, and `toupper('a')` passes an `s32`. Strings
and characters share the escapes `\n` `\r` `\t` `\\` `\0` `\"` and `\'`.

**Conversions.** Only conversions that can't lose information happen
implicitly: `u8` to `u32`, `u8` to `s16`, `s8` to `s64`, `u32` to `usize`,
`usize` to `u64`, `f32` to `f64`, `&T` to `*T`, and `T` to `?T`. Everything else needs
`as`, which converts between any numbers, from `bool` or a field-less enum to
an integer, between pointers, and between pointers and `usize`. Operators
convert the narrower side to the wider (`u8 + u32` is a `u32`); if neither
side widens to the other (`s8 + u32`), it's an error.

**NULL.** A `?*T` or `?T[?]` must be checked against `NULL` before it's used
as a `*T` or `T[?]` (see [Optional pointers](#optional-pointers)). The same flow analysis as
below follows the checks through branches and loops.

**Assignment before use.** A variable declared without a value must be
assigned on every path before it's read. Paths through `if`, loops, `switch`,
`break`, `continue` and `return` are all followed:

```rust
let count: usize;
if (a < 0x80) { count = 1; } else if (a < 0xE0) { count = 2; } else { continue; }
i += count; // fine: every path that gets here assigned `count`
```

Global variables start out zeroed, so they're always considered assigned.
That's why a global without a value can't have a type that can't be NULL:
`let ptr: *s32;` is an error (make it a `?*s32`, or give it a value), and so
is a global struct, array or enum whose zeroed value would hold one.

**Other type rules:**

- Conditions of `if`, `while` and `do ... while` must be `bool`.
- A function with a return type must return a value of that type on every
  path. A generator (`-> iter T`) yields `T` values and ends with a bare
  `return`.
- `for` loops over an `iter T`, binding each item as a `T`.
- `@` has the type declared by its `let`, so that `let` needs a type. It
  refers to the innermost `let` being initialized.
- `.field` and indexing look through `&T` and `*T`.
- `case` patterns must match the type being switched on, and the names they
  bind get the variant's field types.
- Functions can't use the local variables of the function around them (there
  are no closures), but they can use globals.

**Names and context** (checked as before):

- Undefined names, including enum variants and members of namespaces and
  `types`.
  Functions, structs, enums and imports can be used before they're declared;
  `let` and `const` cannot.
- Clashing declarations in one scope (shadowing in an inner block is fine),
  and duplicate fields, variants, parameters and pattern bindings.
- Wrong argument or field counts, a variant built or matched in the wrong
  style (`Shape::Empty()`), and missing or unknown fields. Struct patterns may
  leave fields out.
- `break` outside a loop, `do` or `switch`; `continue` outside a loop;
  `yield` outside a generator; `@` outside a `let` initializer; anything other
  than declarations at the top level; assignments to constants.
- A `case` that binds names can't be reached by falling through from the case
  before it.

`types` contains the built-in types.

## Standard library

The standard library is written in pklang: the `.pk` files in
[`std/`](std). Most of it is namespaces of `pub extern "C"` declarations of C
library functions, and some of it, like `std::reflection::demangle`, is
written in pklang. It's documented with `///` comments that editors show on
hover:

```rust
namespace std::mem {
    /// Allocates memory, uninitialized.
    /// @arg {size} allocation size
    /// @returns a pointer to the allocated memory, or NULL on error
    pub extern "C" fn malloc(size: usize) -> ?*void;
}
```

| Namespace | What's in it |
|---|---|
| `std::io` | `printf` and the rest of `stdio.h`'s streams, and `read`/`write`/`open` on file descriptors |
| `std::fs` | files and directories: `rename`, `unlink`, `mkdir`, `getcwd`… |
| `std::mem` | `malloc`, `free`, `memcpy`, `memset`… |
| `std::str` | `strlen`, `strcmp`, `strcat`…, and parsing numbers: `atoi`, `strtol`… |
| `std::char` | `ctype.h`: `isdigit`, `toupper`… |
| `std::math` | `math.h`, each with an `f32` version ending in `f`, and `abs`, `rand` |
| `std::process` | `exit`, `abort`, `system`, `getenv`, `getpid`, `fork`… |
| `std::time` | `time`, `clock`, `sleep`, `usleep` |
| `std::target` | `Os` and `Arch`, the types of the `os` and `arch` [constants](#compile-time) |
| `std::reflection` | `TypeInfo` and the rest of the [type descriptions](#reflection), and `demangle`, which reads [symbol names](#code-generation) |

**Every file sees all of it**, as a prelude: `std::mem::malloc(16)` needs no
import, and `import std::mem::{malloc, free};` gives the bare names. A
program's own `namespace std::mem { ... }` adds to it. Executables link libm.

**Format strings:** a doc comment tag `@CFormat {format}` marks a function's
parameter `format` as a printf-style format string (without `{format}`, it's
the last one before `...`). The printf family has it, so the language server
checks a literal format against the arguments after C's promotions, and warns
with a fix: `printf("%d", n)` with a `u64` `n` says to use `%llu`, and
`usize` takes `%zu`. Conversions without an argument, and arguments without a
conversion, are flagged too.

**C types:** `int` is `s32`, `long` is `s64`, `size_t` is `usize`, `double`
is `f64` and `char *` is `u8[?]`. `FILE *` is `*FILE`, and C structs are
declared with [`extern "C" struct`](#c-structs). Other pointers (`void *`,
`char **`) are `*void`, which accepts any pointer, reference or array and
converts to any `*T` or `T[?]`. A pointer C may return or take as NULL is
optional, a `?*void` or `?u8[?]`, which must be checked before it converts:
`let memory = malloc(32); if (memory == NULL) { return 1; } let numbers: s32[?] = memory;`.
`NULL` is the null pointer, as is a literal `0` passed as a `?*void`:
`time(NULL)`, `time(0)`, `strtok(NULL, ",")`. The extra arguments of
a variadic function are promoted as in C. A function pointer is an
[`fn(A) -> R`](#function-pointers), or `?fn(A) -> R` if it may be NULL.
Functions that take a `va_list` can't be declared yet.

### Optional libraries

Libraries that need more than the C library are left out unless a program is
built with `--use` and their name. They're the files in
[`std/extra`](std/extra); there's one so far:

| Library | Namespace | What's in it | Needs |
|---|---|---|---|
| `http` | `std::http` | HTTP and HTTPS requests | libcurl |

```rust
import std::io::printf;

fn main() -> s32 {
    let response = std::http::get("https://example.com");
    let error = response.error;
    if (error != NULL) {
        printf("%s\n", error);
        return 1;
    }
    printf("%d: %s\n", response.status, response.body);
    std::http::release(&response);
    0
}
```

```bash
pkrun --use http fetch.pk
pkcc --use http -c fetch.pk && pkld --use http fetch.o -o fetch
```

`get`, `head`, `post`, `put`, `patch` and `delete` send a request in one call.
For headers, binary bodies, timeouts or redirects, build one with `request`,
`add_header` and `set_body`, set its fields, and `send` it. With an `on_data`
function it streams the body instead of keeping it:

```rust
fn save(data: u8[?], length: usize, context: ?*void) -> bool {
    std::io::fwrite(data, 1, length, std::io::stdout) == length
}

let request = std::http::request("GET", url);
std::http::add_header(&request, "Accept", "application/json");
request.timeout_ms = 5000;
request.on_data = save;
let response = std::http::send(&request);
```

Only `http://` and `https://` URLs are fetched, certificates are checked, and
headers with line breaks are refused. A status like 404 isn't an error: check
`response.status`.

`--use` is an option of every tool that reads or links programs, and can be
repeated. Without it the library is neither visible nor linked. The language
server sees them all. A library names the C library it needs in a comment at
its top, `//! @Link curl libcurl.so.4`: what `-l` takes, and the file to link
on Linux if only that's installed. Optional libraries see the rest of the
standard library, but not each other.

**Where it's found**, like a rustup toolchain's library: `$PKLANG_STD` if
set, else `lib/pklang/std` beside the `bin` directory holding the tools (so
install `bin/pkcc` and the rest, and `lib/pklang/std/*.pk` under one prefix), else a
`std` directory beside the tools, else this repository's `std/` for
development builds. The library's files are compiled into a program only if
they define functions or globals; `extern` declarations need nothing linked.
Those that do (only `std/demangle.pk` so far) are linked into every
executable `pkcc`, `pkrun` and `pkld` make. An object file from `pkcc -c`
doesn't include them, so link a program that calls them with `pkld` rather
than directly with a C compiler.

## Code generation

The compiler lowers the checked program to a backend-neutral, LLVM-shaped IR
(`src/codegen/ir.rs`), which a backend turns into machine code:

- The **inkwell** backend (`src/codegen/inkwell.rs`, the default) builds each
  module through LLVM's API with [inkwell](https://github.com/TheDan64/inkwell),
  checks it with LLVM's verifier, optimizes it with LLVM's `default<O0>` to
  `default<O3>` pass pipeline (which also splits generators' coroutines), and
  writes an object file for the host, position independent as clang's are.
  The C compiler then only links. inkwell has no type for LLVM's `token`,
  which coroutine intrinsics pass between them, so calls are built through
  `llvm-sys` with the same builder.
- Stack canaries are on by default, at clang's `-fstack-protector-strong`
  level: a function with a local array, or a local whose address is taken,
  puts a random value between its locals and its return address and checks
  it before returning. Overwriting it aborts with `*** stack smashing
  detected ***` instead of returning somewhere an attacker chose.
  `--stack-protector basic|all|off` picks clang's `-fstack-protector`,
  `-fstack-protector-all` or none. The standard library's own code is
  built at the default level.
- Each function and global gets a section of its own, and executables are
  linked with `--gc-sections`, so code nothing reaches from `main` is left
  out, including public functions of imported modules and the standard
  library's (`-dead_strip` on macOS).
- The **text** backend (`src/codegen/text.rs`) writes `.ll`. With
  `--no-default-features`, clang compiles it instead. `pkemit llvm`
  prints the IR after LLVM's passes at its `-O` level (0 by default), from
  inkwell, or from clang without it.

Every object file names the compiler that built it in its `.comment` section
(`readelf -p .comment hello` shows `pklang 0.1.0 (...)`, from
`pklang::COMPILER_STRING`).

**Debug info.** With `-g` (on `pkcc`, `pkrun`, `pkemit llvm` and `pkemit asm`), modules carry
DWARF 4 debug info, so gdb and lldb can set breakpoints by function name or
line, step through source, and print variables:

```text
$ pkcc -g examples/fib.pk && gdb -q ./fib
(gdb) break add_assign_BigInt
(gdb) run 12
Breakpoint 1, add_assign_BigInt (self=0x4062a0, other=0x406350) at fib.pk:81
81          let len = if (self.len > other.len) { self.len } else { other.len };
(gdb) print *self
$1 = {parts = 0x4062c0, len = 1, cap = 16}
```

- Every instruction has its source line and column, and each function its
  name as written (`geo::math::add`, not its `_P` symbol, since debuggers
  look functions up by the name in the debug info), its signature, and its
  parameters and local variables.
- Types are described as C would declare them: integers and floats by their
  pklang names, `u8` as a character so `u8[?]` prints as a string, `T[?]`
  as a pointer to `T`, `?*T` as `*T`. A plain enum is a C enum; an enum with
  data, or a `reflect` one, is a struct of `_typeinfo` (if reflected), `tag`
  (a C enum of the variants) and `payload`, a union of each variant's fields
  (`_0`, `_1`… for a tuple variant's).
- The compile unit says it's C11, so gdb's C expressions work on it:
  `print self->parts[0]`, `print *p._typeinfo`.
- There's one scope per function, so a variable a nested block shadows shows
  in `info locals` as shadowed.

**How values are represented:**

| pklang | LLVM |
|---|---|
| `u8`…`u64`, `s8`…`s64`, `usize` | `i8`…`i64` (`usize` is 64-bit) |
| `f32`, `f64`, `bool` | `float`, `double`, `i1` |
| `T[N]` | `[N x T]`, a value that is copied on assignment |
| `T[?]`, `*T`, `&T` | `ptr`; `T[?]` points at the first element, like C |
| `"text"` | a private constant `[N x i8]` with a terminating zero |
| `struct` | a named struct type, e.g. `%"structs::Point"` |
| `enum` without data | its backing integer (`i32` by default) |
| `enum` with data | `{ tag, payload }`, the payload sized for the largest variant |
| `reflect` struct or enum | the same with a `ptr` to its `TypeInfo` first: `{ ptr, x, y }`, `{ ptr, tag }`, `{ ptr, tag, payload }` |
| `TypeInfo` of a type | a `linkonce_odr` constant `@_PT<type>`, defined by every module using it and merged by the linker |
| `fn(A) -> R` | `ptr` |
| `iter T` | a coroutine handle (`ptr`) |

**Generators** are LLVM coroutines. Calling one allocates its frame with
`malloc` and runs nothing until it's first looped over. Each `yield` stores
the value in the coroutine's promise and suspends. A `for x in` loop resumes
it until it finishes, then destroys it, which frees the frame. That also
happens when the loop is left with `break`.

**Globals** with constant values (literals, strings, struct literals of
constants, array initializers) are stored directly in the binary. Others
start zeroed and are set by a function LLVM runs before `main`, in source
order.

**Other rules:** integer arithmetic wraps; float-to-integer `as` casts
saturate, as in Rust; the extra arguments of variadic C functions like
`printf` get C's promotions (`f32` to `double`, narrow integers and `bool` to
`int`, arrays to pointers).

**Symbol names** use pklang's own scheme, starting with `_P`. A function's
name includes its module (the file name), any enclosing namespaces and
functions, and its parameter types: `_P9iterators9bytes_getFRL5BytesEm` is
`iterators::bytes_get(&iterators::Bytes, usize)`. Same-named functions in
sibling blocks get a `$2` segment (`f::$2::g()`). Everything except `main`
and `pub` items has internal linkage, so nothing else can clash with C
libraries at link time.

| Symbol | Form | Example |
|---|---|---|
| global | `_P<path>` | `_P3geo5count` is `geo::count` |
| function | `_P<path>F<parameter types>` | `_P3geo3addFL5PointES_` is `geo::add(geo::Point, geo::Point)` |
| type information | `_PT<type>` | `_PTN3geo5PointE` is `typeinfo(geo::Point)` |
| startup function | `_PI<module>` | `_PI3geo` sets `geo`'s globals |

A path is its segments, each its length and then its text, ending at the
first character that isn't a digit. Types are one letter each where they
can be: `h` `t` `j` `y` `m` are `u8` `u16` `u32` `u64` `usize`, `a` `s` `i`
`x` are `s8`…`s64`, `f` `d` `b` `v` `z` are `f32` `f64` `bool` `void` `any`.
`P` is `*T`, `R` `&T`, `O` `?T`, `U` `T[?]`, `A4_` `T[4]`, `I` `iter T` and
`F<params>E<result>` `fn(...) -> R`, so
unlike C++'s names, `?*T`, `T[?]` and `*T` stay apart. A struct or enum from
the symbol's own module is `L<segments>E`, without the module, one from
elsewhere is `N<module><segments>E`, and `S_`, `S0_`, `S1_`… repeat ones
already written in the symbol.

Programs can demangle at run time with `std::reflection::demangle`, written
in pklang in [`std/demangle.pk`](std/demangle.pk). It works like `snprintf`:
it writes as much as fits, always ends with a zero, and returns the whole
length, so passing `NULL, 0` measures it. It returns -1 for something that
isn't a pklang symbol:

```rust
import std::reflection::demangle;

let name: u8[128]{0};
if (demangle("_P3geo3addFL5PointES_", name, sizeof(name)) >= 0) {
    printf("%s\n", name); // geo::add(geo::Point, geo::Point)
}
```

`c++filt`, gdb and perf don't know this scheme, so `pkfilt` reads
it: `pkfilt _P3geo6originF` prints `geo::origin()`, and with no
arguments it demangles every symbol in its input, so
`nm prog | pkfilt` or `perf report | pkfilt` work.

**Known limitations:**

- A generator that isn't looped over to the end leaks its frame. This
  happens when it's never looped over at all, or when a `return` leaves the
  loop over it.
- A `for` loop frees the generator it loops over when it ends, including by
  `break`. Using a variable holding it afterwards, on any path or on the
  loop's next pass, is an error until it's assigned a new one, and so is
  looping over it again inside the loop over it. Copies aren't tracked: a
  copy made before the loop (`let other = items;`), or a generator passed to
  a function that loops over it, is freed all the same, and using it again
  is a use after free.
- There are no bounds checks. Shifting by the type's width or more, and
  dividing by zero, are undefined.
- Layout assumes x86-64. Structs and arrays are passed by value between
  pklang functions, which isn't the C ABI.

## Project layout

```
src/
  tokenizer/   Lexer: tokens.rs (token/keyword/punctuation types),
               mod.rs (Tokenizer), errors.rs (lexer error kinds), utils.rs
  parser/      Parser: mod.rs (recursive-descent Parser),
               expression.rs (AST node types),
               typeinfo.rs, errors.rs
  checker/     Checker: mod.rs (names, types and assignment checks),
               types.rs (types and conversion rules),
               imports.rs (copying in what other files export),
               constant.rs (constant expressions and running const fns),
               conditional.rs (#if, -D defines, os and arch),
               builtins.rs (built-in types and modules), errors.rs
  codegen/     Code generation: ir.rs (backend-neutral IR), lower/ (lowering:
               expressions, control flow, switch patterns, generators,
               reflect.rs for type information, debug.rs for -g),
               text.rs (.ll backend), inkwell.rs (LLVM API backend),
               debug.rs and dwarf.rs (debug info),
               mangle.rs (symbol names), layout.rs (sizes and alignment),
               driver.rs (builds objects, runs the linker)
  lsp/         Language server: mod.rs (protocol), analysis.rs (diagnostics,
               semantic tokens, hover, definitions, completion), format.rs
               (checking @CFormat format strings)
  modules.rs   Finds, parses and checks the files a program imports
  diagnostic.rs  Renders errors with their source line
  error.rs     Shared GenericError<K> positioned error type
  lib.rs       Library root
  cli.rs       What the command-line tools share
  bin/         The tools: pkcc, pkld, pkrun, pklint, pkemit, pkfilt, pklsp
std/           The standard library, in pklang; extra/ holds the optional
               libraries chosen with --use
editors/       Editor support: tree-sitter-pklang/ (grammar and queries),
               zed/, vscode/, neovim/, helix/
examples/      Sample .pk source files, with expected output in .out files
tests/         Integration tests (tokenizer.rs, parser.rs, checker.rs,
               modules.rs, codegen.rs, cli.rs, lsp.rs, editors.rs) and end-to-end
               programs/ with expected output
```

## Roadmap

- [x] Tokenizer with structured, position-aware errors
- [x] Parser / AST with error recovery
- [x] Type checking
- [x] Code generation (LLVM IR)
- [x] Language server and editor support
- [x] Modules: importing other files, separate compilation
- [x] Reflection, generators and function pointers
- [x] Debug info
- [x] Compile time: constant expressions, `static_assert`, `#if` and `const fn`
- [ ] `defer`: run a statement when the enclosing block exits, by any path
  (`let f = fopen(path, "r"); defer fclose(f);`)
- [ ] Shadowing in the same block: `let x = parse(text); let x = x * 2;`
  declares a new `x`, which may have another type, hiding the old one. A
  `let` in an inner block can already hide an outer variable, as in C

**Not planned: generics.** pklang will not get generics, templates or any
other form of type parameters. It stays C-like: code that works on many types
takes a `*void` and a size, as C's `memcpy` and `qsort` do, or a `*any` and
checks its [type information](#reflection), with function pointers for the
operations that differ.

## License

No license has been chosen yet.

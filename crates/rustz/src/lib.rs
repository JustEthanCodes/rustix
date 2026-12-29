#![no_std]

//! Rustz: a from-scratch compiler for a documented Rust subset that emits
//! static x86-64 ELF executables for Rustix.
//!
//! The pipeline is hand-written end to end: [`lexer`] tokenizes, [`parser`]
//! builds a syntax tree, [`check`] validates types and control flow, and
//! [`codegen`] encodes x86-64 machine code directly (through the instruction
//! encoder in [`asm`]) into an ELF image written by [`elf`]. There is no
//! dependency on an existing compiler, assembler, or linker.
//!
//! The compiler core is `no_std` (plus `alloc`) so it can eventually run on
//! Rustix itself and become self-hosting; the `hosted` feature adds the
//! std-based command-line driver in [`driver`]. See
//! `docs/architecture/rustz.md` for the language subset, the output
//! contract, and the self-hosting plan.

extern crate alloc;

#[cfg(feature = "hosted")]
extern crate std;

mod asm;
mod ast;
mod check;
pub mod cli;
mod codegen;
mod const_eval;
mod diag;
mod elf;
mod format;
mod lexer;
mod parser;
mod types;

#[cfg(feature = "hosted")]
pub mod driver;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

pub use diag::{Diagnostic, Span};
pub use elf::USER_BASE;

/// Prelude definitions compiled into every program.
///
/// `Option` and `Result` are concrete, non-generic stand-ins over `i64`; they
/// give programs the familiar `Option::Some`/`Option::None` and
/// `Result::Ok`/`Result::Err` shapes for `match`. The `write_*` helpers render
/// values to a descriptor without heap allocation using `__write` and
/// `__write_byte`; they are the runtime targets of the `__format` intrinsic.
const PRELUDE: &str = "\
enum Option {
    None,
    Some(i64),
}

enum Result {
    Ok(i64),
    Err(i64),
}

fn print(s: str) {
    __write(1, s);
}

fn eprint(s: str) {
    __write(2, s);
}

fn write_str(fd: i64, s: str) {
    __write(fd, s);
}

fn write_bool(fd: i64, value: bool) {
    if value {
        __write(fd, \"true\");
    } else {
        __write(fd, \"false\");
    }
}

fn write_u64_base(fd: i64, value: u64, base: u64, uppercase: bool) {
    if value == 0 {
        __write_byte(fd, 48);
        return;
    }
    let mut power: u64 = 1;
    while power <= value / base {
        power = power * base;
    }
    while power > 0 {
        let digit: u64 = (value / power) % base;
        if digit < 10 {
            __write_byte(fd, 48 + digit as i64);
        } else {
            if uppercase {
                __write_byte(fd, 55 + digit as i64);
            } else {
                __write_byte(fd, 87 + digit as i64);
            }
        }
        power = power / base;
    }
}

fn write_u64(fd: i64, value: u64) {
    write_u64_base(fd, value, 10, false);
}

fn write_i64(fd: i64, value: i64) {
    if value < 0 {
        __write_byte(fd, 45);
    }
    let mut magnitude: u64 = 0;
    if value < 0 {
        magnitude = (0 - value) as u64;
    } else {
        magnitude = value as u64;
    }
    write_u64_base(fd, magnitude, 10, false);
}

fn write_hex_lower(fd: i64, value: u64) {
    write_u64_base(fd, value, 16, false);
}

fn write_hex_upper(fd: i64, value: u64) {
    write_u64_base(fd, value, 16, true);
}

fn write_binary(fd: i64, value: u64) {
    write_u64_base(fd, value, 2, false);
}

fn write_octal(fd: i64, value: u64) {
    write_u64_base(fd, value, 8, false);
}

fn print_i64(value: i64) {
    write_i64(1, value);
    __write_byte(1, 10);
}
";

/// Source provider for external module files (`mod name;`).
///
/// Implementations receive the full path requested by the compiler (for
/// example `/rustz/helpers.rs`) and append the file bytes to `out`. The
/// blanket implementation lets closures of type
/// `FnMut(&str, &mut Vec<u8>) -> Result<(), String>` be used as loaders.
pub trait SourceLoader {
    fn load(&mut self, path: &str, out: &mut Vec<u8>) -> Result<(), String>;
}

impl<F> SourceLoader for F
where
    F: FnMut(&str, &mut Vec<u8>) -> Result<(), String>,
{
    fn load(&mut self, path: &str, out: &mut Vec<u8>) -> Result<(), String> {
        self(path, out)
    }
}

/// Compiles one source file into a static Rustix ELF executable.
///
/// The returned bytes are a complete `ET_EXEC` ELF64 image whose entry point
/// is a synthesized `_start` stub: it calls `main` and exits through the
/// Rustix `int 0x80` syscall gate with `main`'s return value (0 for `()`).
///
/// This entry point has no external source loader, so `mod name;` declarations
/// are rejected; use [`compile_with_loader`] to compile multi-file module
/// trees.
pub fn compile(source: &str) -> Result<Vec<u8>, Diagnostic> {
    compile_with_loader(source, "", &mut |_path: &str, _out: &mut Vec<u8>| {
        Err(String::from("no external module loader configured"))
    })
}

/// Compiles one source file and any external module files (`mod name;`).
///
/// `base_directory` is the directory containing the root source. For an
/// external module at module path `a::b`, the loader is asked for
/// `<base_directory>/a/b.rs` (or `a/b.rs` when `base_directory` is empty).
/// Files are assigned file ids starting at 1 in load order, so `Span::file`
/// identifies which loaded file a diagnostic refers to.
pub fn compile_with_loader(
    source: &str,
    base_directory: &str,
    loader: &mut dyn SourceLoader,
) -> Result<Vec<u8>, Diagnostic> {
    let prelude = parser::parse_source(PRELUDE)
        .map_err(|error| error.with_message_prefix("internal prelude error: "))?;
    let user = parser::parse_source(source)?;
    let prelude_types: Vec<String> = prelude
        .structs
        .iter()
        .map(|definition| definition.name.clone())
        .chain(
            prelude
                .enums
                .iter()
                .map(|definition| definition.name.clone()),
        )
        .collect();
    let prelude_values: Vec<String> = prelude
        .functions
        .iter()
        .map(|function| function.name.clone())
        .chain(prelude.items.iter().map(|item| item.name.clone()))
        .collect();
    let mut structs = prelude.structs;
    structs.extend(user.structs);
    let mut enums = prelude.enums;
    enums.extend(user.enums);
    let mut traits = prelude.traits;
    traits.extend(user.traits);
    let mut impls = prelude.impls;
    impls.extend(user.impls);
    let mut items = prelude.items;
    items.extend(user.items);
    let mut functions = prelude.functions;
    functions.extend(user.functions);
    let mut modules = prelude.modules;
    modules.extend(user.modules);
    let mut uses = prelude.uses;
    uses.extend(user.uses);
    let mut program = ast::Program {
        structs,
        enums,
        traits,
        impls,
        items,
        functions,
        modules,
        uses,
        prelude_types,
        prelude_values,
    };

    // Load external module files (`mod name;`) breadth-first; loaded files may
    // themselves declare further external modules.
    let mut loaded_modules: Vec<String> = Vec::new();
    let mut next_file_id: u32 = 1;
    let mut position = 0usize;
    while position < program.modules.len() {
        let declaration = program.modules[position].clone();
        position += 1;
        if !declaration.external {
            continue;
        }
        if loaded_modules
            .iter()
            .any(|loaded| loaded == &declaration.path)
        {
            return Err(Diagnostic::new(
                format!("module `{}` is defined more than once", declaration.path),
                declaration.span,
            ));
        }
        let file_path = module_file_path(base_directory, &declaration.path);
        let mut bytes = Vec::new();
        if let Err(message) = loader.load(&file_path, &mut bytes) {
            return Err(Diagnostic::new(
                format!(
                    "cannot load module `{}` from `{file_path}`: {message}",
                    declaration.path
                ),
                declaration.span,
            ));
        }
        let file_id = next_file_id;
        next_file_id += 1;
        let text = core::str::from_utf8(&bytes).map_err(|_| {
            Diagnostic::new(
                format!("module file `{file_path}` is not valid UTF-8"),
                declaration.span,
            )
        })?;
        let loaded = parser::parse_module_source(&declaration.path, text, file_id)?;
        loaded_modules.push(declaration.path);
        program.structs.extend(loaded.structs);
        program.enums.extend(loaded.enums);
        program.items.extend(loaded.items);
        program.functions.extend(loaded.functions);
        program.modules.extend(loaded.modules);
        program.uses.extend(loaded.uses);
    }

    let analysis = check::analyze(&mut program)?;
    codegen::generate(&program, &analysis)
}

/// Path of an external module file relative to the root source directory:
/// module `a::b` lives at `<base>/a/b.rs`.
fn module_file_path(base_directory: &str, module_path: &str) -> String {
    let mut path = String::new();
    if !base_directory.is_empty() {
        path.push_str(base_directory);
        if !path.ends_with('/') {
            path.push('/');
        }
    }
    let mut first = true;
    for segment in module_path.split("::") {
        if !first {
            path.push('/');
        }
        first = false;
        path.push_str(segment);
    }
    path.push_str(".rs");
    path
}

#[cfg(test)]
mod tests {
    use super::*;

    fn compile_ok(source: &str) -> Vec<u8> {
        compile(source).expect("program compiles")
    }

    fn compile_error(source: &str) -> Diagnostic {
        compile(source).expect_err("program is rejected")
    }

    fn entry_and_text_segment(image: &[u8]) -> (u64, u64, u64) {
        let entry = u64::from_le_bytes(image[24..32].try_into().unwrap());
        let phdr_offset = u64::from_le_bytes(image[32..40].try_into().unwrap()) as usize;
        let vaddr = u64::from_le_bytes(
            image[phdr_offset + 16..phdr_offset + 24]
                .try_into()
                .unwrap(),
        );
        let filesz = u64::from_le_bytes(
            image[phdr_offset + 32..phdr_offset + 40]
                .try_into()
                .unwrap(),
        );
        (entry, vaddr, filesz)
    }

    fn program_header(image: &[u8], index: usize) -> (u32, u32, u64, u64, u64) {
        let offset = 64 + index * 56;
        let flags = u32::from_le_bytes(image[offset + 4..offset + 8].try_into().unwrap());
        let vaddr = u64::from_le_bytes(image[offset + 16..offset + 24].try_into().unwrap());
        let filesz = u64::from_le_bytes(image[offset + 32..offset + 40].try_into().unwrap());
        let align = u64::from_le_bytes(image[offset + 48..offset + 56].try_into().unwrap());
        let kind = u32::from_le_bytes(image[offset..offset + 4].try_into().unwrap());
        (kind, flags, vaddr, filesz, align)
    }

    #[test]
    fn compiles_hello_world() {
        let image = compile_ok("fn main() { print(\"hello, rustz\\n\"); }");
        assert_eq!(&image[0..4], b"\x7fELF");
        let needle = b"hello, rustz";
        assert!(image.windows(needle.len()).any(|window| window == needle));
    }

    #[test]
    fn output_is_deterministic() {
        let source = "fn fib(n: i64) -> i64 { if n < 2 { return n; } return fib(n - 1) + fib(n - 2); } fn main() -> i64 { return fib(10); }";
        assert_eq!(compile_ok(source), compile_ok(source));
    }

    #[test]
    fn entry_point_lies_in_the_text_segment() {
        let image = compile_ok("fn main() -> i64 { return 7; }");
        let (entry, vaddr, filesz) = entry_and_text_segment(&image);
        assert_eq!(vaddr, USER_BASE);
        assert!(entry >= vaddr && entry < vaddr + filesz);
    }

    #[test]
    fn mutable_static_emits_a_read_write_data_segment() {
        let image = compile_ok(
            "static mut COUNTER: u64 = 0x1122_3344_5566_7788; fn main() { COUNTER = COUNTER + 1; }",
        );
        assert_eq!(u16::from_le_bytes(image[56..58].try_into().unwrap()), 2);
        let (kind, flags, _vaddr, _filesz, align) = program_header(&image, 0);
        assert_eq!(kind, 1);
        assert_eq!(flags, 4 | 1); // R+X
        assert_eq!(align, 4096);
        let (kind, flags, vaddr, filesz, align) = program_header(&image, 1);
        assert_eq!(kind, 1);
        assert_eq!(flags, 4 | 2); // R+W
        assert_eq!(vaddr % 4096, 0);
        assert!(vaddr > USER_BASE);
        assert_eq!(align, 4096);
        assert!(filesz >= 8);
        let initial = 0x1122_3344_5566_7788u64.to_le_bytes();
        assert!(
            image.windows(initial.len()).any(|window| window == initial),
            "data segment must contain the initial static value"
        );
    }

    #[test]
    fn const_and_immutable_static_emit_only_a_text_segment() {
        let image = compile_ok(
            "const A: u8 = 1; static B: i64 = 2; static mut S: str = \"mutable\"; fn main() -> i64 { return A as i64 + B; }",
        );
        // The one mutable static forces a data segment; the immutable items
        // must not add further program headers.
        assert_eq!(u16::from_le_bytes(image[56..58].try_into().unwrap()), 2);
        let text_only = compile_ok(
            "const A: u8 = 1; static B: i64 = 2; fn main() -> i64 { return A as i64 + B; }",
        );
        assert_eq!(u16::from_le_bytes(text_only[56..58].try_into().unwrap()), 1);
    }

    #[test]
    fn compiles_the_whole_subset() {
        let image = compile_ok(
            "\
fn write_twice(fd: i64, s: str) -> i64 {
    let first = __write(fd, s);
    return first + __write(fd, s);
}

fn countdown(n: i64) -> i64 {
    let mut n = n;
    let mut total = 0;
    while n > 0 {
        total = total + n;
        n = n - 1;
    }
    return total;
}

fn classify(value: i64) -> str {
    if value == 0 { return \"zero\"; }
    if value < 0 { return \"negative\"; }
    return \"positive\";
}

fn main() -> i64 {
    let mut value = countdown(4);
    value = value + write_twice(1, classify(value));
    if value > 0 && !(value == 0) { value = value | 1; }
    return value;
}",
        );
        assert!(!image.is_empty());
    }

    #[test]
    fn rejects_missing_entry() {
        let error = compile_error("fn helper() {}");
        assert!(error.message.contains("no entry point"));
    }

    #[test]
    fn rejects_type_error() {
        let error = compile_error("fn main() { let x = 1 + true; }");
        assert!(error.message.contains("expected `i64`, found `bool`"));
    }

    #[test]
    fn rejects_redefined_prelude_function() {
        let error = compile_error("fn print(s: str) {} fn main() {}");
        assert!(error.message.contains("defined more than once"));
    }

    #[test]
    fn renders_diagnostics_against_the_source() {
        let source = "fn main() {\n    let x = 1 + true;\n}\n";
        let error = compile_error(source);
        let rendered = error.render("demo.rs", source);
        assert!(rendered.contains("demo.rs:2:17"));
    }

    #[test]
    fn compiles_structs_end_to_end() {
        let image = compile_ok(
            "\
struct Rect { width: u32, height: u32 }

fn main() -> i64 {
    let mut rect = Rect { width: 3, height: 4 };
    rect.width = 5;
    let area: u32 = rect.width * rect.height;
    return area as i64;
}",
        );
        assert_eq!(&image[0..4], b"\x7fELF");
    }

    #[test]
    fn rejects_structs_in_unsupported_positions() {
        assert!(compile_error(
            "struct P { x: i64 } fn main() { let p = P { x: 1 }; p = P { x: 2 }; }"
        )
        .message
        .contains("cannot assign to immutable variable `p`"));
        assert!(
            compile_error("struct P { x: i64 } fn main() { let p = P { x: 1 }; p.x = 2; }")
                .message
                .contains("immutable variable")
        );
    }

    #[test]
    fn struct_only_programs_have_no_data_segment() {
        let image = compile_ok(
            "struct P { x: i64, y: i64 } fn main() -> i64 { let p = P { x: 1, y: 2 }; return p.x + p.y; }",
        );
        assert_eq!(u16::from_le_bytes(image[56..58].try_into().unwrap()), 1);
    }

    #[test]
    fn compiles_enums_and_match_with_prelude_option_and_result() {
        let image = compile_ok(
            "\
fn checked_div(value: i64, divisor: i64) -> Result {
    if divisor == 0 {
        return Result::Err(-1);
    }
    return Result::Ok(value / divisor);
}

fn first_even(limit: i64) -> Option {
    let mut i = 0;
    while i <= limit {
        if i % 2 == 0 {
            return Option::Some(i);
        }
        i = i + 1;
    }
    return Option::None;
}

fn main() -> i64 {
    let result = checked_div(10, 2);
    let value = match result {
        Result::Ok(v) => v,
        Result::Err(code) => code,
    };
    let option = first_even(3);
    return match option {
        Option::Some(even) => value + even,
        Option::None => value,
    };
}",
        );
        assert_eq!(&image[0..4], b"\x7fELF");
    }

    #[test]
    fn compiles_user_defined_enums_with_payloads() {
        let image = compile_ok(
            "\
struct Point { x: i64, y: i64 }
enum Shape { Empty, Dot(i64), Rect(Point) }

fn describe(shape: Shape) -> i64 {
    return match shape {
        Shape::Empty => 0,
        Shape::Dot(size) => size,
        Shape::Rect(rect) => rect.x + rect.y,
    };
}

fn main() -> i64 {
    let mut shape = Shape::Rect(Point { x: 2, y: 3 });
    let first = describe(shape);
    shape = Shape::Dot(first);
    return describe(shape);
}",
        );
        assert_eq!(&image[0..4], b"\x7fELF");
        assert_eq!(u16::from_le_bytes(image[56..58].try_into().unwrap()), 1);
    }

    #[test]
    fn enum_programs_are_deterministic() {
        let source = "fn main() -> i64 { return match Option::Some(5) { Option::Some(v) => v, Option::None => 0 }; }";
        assert_eq!(compile_ok(source), compile_ok(source));
    }

    #[test]
    fn compiles_struct_parameters_and_returns_end_to_end() {
        let image = compile_ok(
            "\
struct Point { x: i64, y: i64 }

fn make(x: i64, y: i64) -> Point {
    return Point { x, y };
}

fn add(a: Point, b: Point) -> Point {
    return Point { x: a.x + b.x, y: a.y + b.y };
}

fn main() -> i64 {
    let point = add(make(1, 2), make(3, 4));
    return point.x * 10 + point.y;
}",
        );
        assert_eq!(&image[0..4], b"\x7fELF");
    }

    #[test]
    fn compiles_nested_patterns_and_if_let_end_to_end() {
        let image = compile_ok(
            "\
struct Point { x: i64, y: i64 }
enum Inner { Value(i64), Empty }
enum Outer { Wrap(Inner), Nothing }

fn score(outer: Outer) -> i64 {
    return match outer {
        Outer::Wrap(Inner::Value(value)) => value,
        Outer::Wrap(Inner::Empty) => 0,
        Outer::Nothing => -1,
    };
}

fn main() -> i64 {
    let point = Point { x: 2, y: 3 };
    if let Point { x, y } = point {
        if let Outer::Wrap(Inner::Value(v)) = Outer::Wrap(Inner::Value(x + y)) {
            return score(Outer::Wrap(Inner::Value(v)));
        }
    }
    return 0;
}",
        );
        assert_eq!(&image[0..4], b"\x7fELF");
    }

    #[test]
    fn compiles_struct_match_results() {
        let image = compile_ok(
            "struct P { x: i64, y: i64 } fn make(flag: bool) -> P { return match flag { true => P { x: 1, y: 2 }, false => P { x: 3, y: 4 } }; } fn main() -> i64 { let p = make(true); return match p { P { x, y } => x + y }; }",
        );
        assert_eq!(&image[0..4], b"\x7fELF");
    }

    #[test]
    fn compiles_arrays_end_to_end() {
        let image = compile_ok(
            "\
struct Image { pixels: [u8; 4], width: usize }
fn sum(values: [i64; 4]) -> i64 {
    let mut total = 0;
    let mut index: usize = 0;
    while index < 4 {
        total = total + values[index];
        index = index + 1;
    }
    return total;
}
fn make() -> [i64; 4] {
    return [1, 2, 3, 4];
}
fn main() -> i64 {
    let mut values = make();
    values[2] = 9;
    let mut image = Image { pixels: [0; 4], width: 2 };
    image.pixels[1] = 7;
    return sum(values) + image.pixels[1] as i64;
}",
        );
        assert_eq!(&image[0..4], b"\x7fELF");
    }

    #[test]
    fn array_programs_are_deterministic() {
        let source = "fn main() -> i64 { let a = [1, 2, 3]; return a[1]; }";
        assert_eq!(compile_ok(source), compile_ok(source));
    }

    #[test]
    fn compiles_the_on_rustix_sample() {
        let source = include_str!("../samples/on_rustix.rs");
        let helpers = include_str!("../samples/helpers.rs");
        let image = compile_with_files(source, &[("helpers.rs", helpers)])
            .expect("on-Rustix sample compiles with its external module");
        assert_eq!(&image[0..4], b"\x7fELF");
        let needle = b"rustz on rustix: compiled on rustix";
        assert!(image.windows(needle.len()).any(|window| window == needle));
    }

    #[test]
    fn compiles_references_and_slices_end_to_end() {
        let image = compile_ok(
            "\
struct Point { x: i64, y: i64 }

fn increment(value: &mut i64) {
    *value = *value + 1;
}

fn sum(values: &[i64]) -> i64 {
    let mut total = 0;
    let mut index: usize = 0;
    while index < values.len() {
        total = total + values[index];
        index = index + 1;
    }
    return total;
}

fn fill(values: &mut [i64], value: i64) {
    let mut index: usize = 0;
    while index < values.len() {
        values[index] = value;
        index = index + 1;
    }
}

fn main() -> i64 {
    let mut counter = 41;
    increment(&mut counter);
    let mut values = [1, 2, 3];
    fill(&mut values, 4);
    let reference = &counter;
    let mut point = Point { x: 1, y: 2 };
    let point_ref: &mut Point = &mut point;
    (*point_ref).x = 5;
    return *reference + sum(&values) + point.x;
}",
        );
        assert_eq!(&image[0..4], b"\x7fELF");
    }

    #[test]
    fn compiles_returned_references_end_to_end() {
        let image = compile_ok(
            "\
fn pick<'a>(flag: bool, a: &'a i64, b: &'a i64) -> &'a i64 {
    if flag {
        return a;
    }
    return b;
}

fn bump(value: &mut i64) -> &mut i64 {
    *value = *value + 1;
    return value;
}

fn main() -> i64 {
    let mut x = 1;
    let mut y = 2;
    let chosen = pick(true, &x, &y);
    let c = *chosen;
    let r = bump(&mut x);
    *r = *r + c;
    return x + y;
}",
        );
        assert_eq!(&image[0..4], b"\x7fELF");
    }

    #[test]
    fn compiles_static_borrow_aggregates_end_to_end() {
        let image = compile_ok(
            "\
struct Holder { r: &'static i64, n: i64 }
static X: i64 = 7;
enum E { V(&'static i64), N }
fn main() -> i64 {
    let h = Holder { r: &X, n: 1 };
    let e = E::V(&X);
    let v = match e { E::V(r) => *r, E::N => 0 };
    return *h.r + h.n + v;
}",
        );
        assert_eq!(&image[0..4], b"\x7fELF");
    }

    #[test]
    fn compiles_while_let_for_loops_and_integer_formatting() {
        let image = compile_ok(
            "\
fn main() -> i64 {
    let mut next = Option::Some(3);
    let mut total = 0;
    while let Option::Some(value) = next {
        if value == 0 {
            next = Option::None;
        } else {
            next = Option::Some(value - 1);
        }
        total = total + value;
    }
    for index in 0..4 {
        total = total + index;
    }
    for index in 0..=2 {
        total = total + index;
    }
    write_i64(1, -123);
    print_i64(total);
    return total;
}",
        );
        assert_eq!(&image[0..4], b"\x7fELF");
    }

    #[test]
    fn compiles_modules_end_to_end_with_prelude() {
        let image = compile_ok(
            "\
mod tools {
    pub fn maybe_double(value: i64) -> Option {
        if value > 0 {
            return Option::Some(value * 2);
        }
        return Option::None;
    }
    pub fn report(value: i64) {
        print_i64(value);
    }
}
mod caller {
    use crate::tools;
    pub fn run() -> i64 {
        let maybe = tools::maybe_double(21);
        return match maybe {
            Option::Some(value) => value,
            Option::None => -1,
        };
    }
}
fn main() -> i64 {
    let value = caller::run();
    tools::report(value);
    return value;
}",
        );
        assert_eq!(&image[0..4], b"\x7fELF");
    }

    #[test]
    fn module_programs_are_deterministic() {
        let source =
            "mod a { pub fn f() -> i64 { return 1; } } fn main() -> i64 { return a::f(); }";
        assert_eq!(compile_ok(source), compile_ok(source));
    }

    #[test]
    fn compiles_generics_end_to_end() {
        let image = compile_ok(
            "\
struct Pair<T, U> { first: T, second: U }
enum Maybe<T> { Nothing, Just(T) }
fn identity<T>(value: T) -> T { return value; }
fn pair<A, B>(first: A, second: B) -> Pair<A, B> { return Pair { first, second }; }
fn maybe<T>(value: T, enabled: bool) -> Maybe<T> {
    if enabled { return Maybe::Just(value); }
    return Maybe::Nothing;
}
fn first<T>(values: &[T]) -> T { return values[0]; }
fn main() -> i64 {
    let p = pair(identity(1), identity(true));
    let m = maybe(5, true);
    let v = match m { Maybe::Just(value) => value, Maybe::Nothing => 0 };
    let n: Maybe<i64> = Maybe::Nothing;
    let w = match n { Maybe::Just(value) => value, Maybe::Nothing => -1 };
    let values = [2, 3];
    return p.first + v + w + first(&values);
}",
        );
        assert_eq!(&image[0..4], b"\x7fELF");
    }

    #[test]
    fn generic_programs_are_deterministic() {
        let source = "fn identity<T>(value: T) -> T { return value; } fn main() -> i64 { return identity(7); }";
        assert_eq!(compile_ok(source), compile_ok(source));
    }

    #[test]
    fn compiles_traits_end_to_end() {
        let image = compile_ok(
            "\
trait Score {
    fn score(self) -> i64;
    fn bump(&mut self);
}
struct Point { x: i64, y: i64 }
impl Score for Point {
    fn score(self) -> i64 { return self.x + self.y; }
    fn bump(&mut self) { self.y = self.y + 1; }
}
impl Point {
    fn product(self) -> i64 { return self.x * self.y; }
}
fn total<T: Score>(value: T) -> i64 { return value.score(); }
fn bump_all<T: Score>(value: &mut T) { value.bump(); }
fn main() -> i64 {
    let mut point = Point { x: 2, y: 3 };
    let a = total(point);
    bump_all(&mut point);
    let b = point.product();
    return a + b;
}",
        );
        assert_eq!(&image[0..4], b"\x7fELF");
    }

    #[test]
    fn trait_programs_are_deterministic() {
        let source = "trait T { fn f(self) -> i64; } struct S { x: i64 } impl T for S { fn f(self) -> i64 { return self.x; } } fn main() -> i64 { let s = S { x: 3 }; return s.f(); }";
        assert_eq!(compile_ok(source), compile_ok(source));
    }

    #[test]
    fn compiles_aggregate_constants_and_array_patterns_end_to_end() {
        let image = compile_ok(
            "\
struct Point { x: i64, y: i64 }
enum Maybe { Nothing, Some([i64; 2]) }
const ORIGIN: Point = Point { x: 1, y: 2 };
const PAIR: [i64; 2] = [3, 4];
static mut STATE: Point = Point { x: 0, y: 0 };
fn main() -> i64 {
    STATE.x = ORIGIN.x + PAIR[1];
    let from_pattern = match PAIR {
        [a, b] => a * b,
    };
    let maybe = Maybe::Some([5, 6]);
    let payload = match maybe {
        Maybe::Some([a, b]) => a + b,
        Maybe::Nothing => 0,
    };
    let state_sum = match STATE {
        Point { x, y } => x + y,
    };
    return state_sum + from_pattern + payload;
}",
        );
        assert_eq!(&image[0..4], b"\x7fELF");
    }

    fn compile_with_files(root: &str, files: &[(&str, &str)]) -> Result<Vec<u8>, Diagnostic> {
        let mut table: alloc::collections::BTreeMap<String, String> =
            alloc::collections::BTreeMap::new();
        for (path, contents) in files {
            table.insert(String::from(*path), String::from(*contents));
        }
        compile_with_loader(
            root,
            "",
            &mut |path: &str, out: &mut Vec<u8>| match table.get(path) {
                Some(contents) => {
                    out.extend_from_slice(contents.as_bytes());
                    Ok(())
                }
                None => Err(String::from("not found")),
            },
        )
    }

    #[test]
    fn compiles_external_modules_with_loader() {
        let image = compile_with_files(
            "mod util;\nmod outer;\nfn main() -> i64 {\n    let p: util::Point = util::make(2, 3);\n    return p.x + p.y + outer::value();\n}\n",
            &[
                (
                    "util.rs",
                    "pub struct Point { pub x: i64, pub y: i64 }\npub fn make(x: i64, y: i64) -> Point { return Point { x, y }; }\n",
                ),
                (
                    "outer.rs",
                    "mod inner;\npub fn value() -> i64 { return inner::value(); }\n",
                ),
                ("outer/inner.rs", "pub fn value() -> i64 { return 7; }\n"),
            ],
        )
        .expect("multi-file modules compile");
        assert_eq!(&image[0..4], b"\x7fELF");
    }

    #[test]
    fn external_module_spans_identify_the_loaded_file() {
        let broken = "pub fn value() -> i64 {\n    return true;\n}\n";
        let diagnostic =
            compile_with_files("mod broken;\nfn main() {}\n", &[("broken.rs", broken)])
                .expect_err("type error in module");
        assert!(diagnostic.message.contains("expected `i64`, found `bool`"));
        assert_eq!(diagnostic.span.expect("span").file, 1);
        let rendered = diagnostic.render("broken.rs", broken);
        assert!(rendered.contains("broken.rs:2:12"));
        assert!(rendered.contains("return true;"));
    }

    #[test]
    fn missing_external_module_is_a_diagnostic_at_the_declaration() {
        let diagnostic =
            compile_with_files("mod missing;\nfn main() {}\n", &[]).expect_err("missing module");
        assert!(diagnostic
            .message
            .contains("cannot load module `missing` from `missing.rs`"));
        assert_eq!(diagnostic.span.expect("span").file, 0);
    }

    #[test]
    fn external_module_parse_errors_carry_the_module_file_id() {
        let diagnostic = compile_with_files(
            "mod broken;\nfn main() {}\n",
            &[("broken.rs", "fn value( {\n}\n")],
        )
        .expect_err("parse error");
        assert_eq!(diagnostic.span.expect("span").file, 1);
    }

    #[test]
    fn prelude_is_visible_in_external_modules() {
        let image = compile_with_files(
            "mod util;\nfn main() -> i64 { return util::run(); }\n",
            &[(
                "util.rs",
                "pub fn run() -> i64 {\n    let maybe = Option::Some(5);\n    print_i64(5);\n    return match maybe { Option::Some(v) => v, Option::None => 0 };\n}\n",
            )],
        )
        .expect("prelude visible in external module");
        assert_eq!(&image[0..4], b"\x7fELF");
    }

    #[test]
    fn module_file_paths_follow_module_path() {
        assert_eq!(module_file_path("", "a"), "a.rs");
        assert_eq!(module_file_path("project", "a"), "project/a.rs");
        assert_eq!(module_file_path("project", "a::b"), "project/a/b.rs");
        assert_eq!(module_file_path("/", "a"), "/a.rs");
        assert_eq!(module_file_path("/rustz", "helpers"), "/rustz/helpers.rs");
    }

    #[test]
    fn compiles_format_intrinsic_end_to_end() {
        let image = compile_ok(
            "\
fn main() -> i64 {
    let value: u8 = 200;
    let signed: i16 = -300;
    __format(1, \"value={} hex={:x} signed={} bin={:b} oct={:o} bool={} text={}\\n\", value, value, signed, 5, 8, false, \"ok\");
    print_i64(12345);
    return 0;
}",
        );
        assert_eq!(&image[0..4], b"\x7fELF");
        let needle = b"value=";
        assert!(image.windows(needle.len()).any(|window| window == needle));
    }

    #[test]
    fn format_programs_are_deterministic() {
        let source = "fn main() { __format(1, \"value={} hex={:x}\\n\", 42, 255); }";
        assert_eq!(compile_ok(source), compile_ok(source));
    }

    #[test]
    fn compiles_self_defaults_and_associated_functions_end_to_end() {
        let image = compile_ok(
            "\
trait Build {
    fn make(value: i64) -> Self;
    fn value(&self) -> i64;
    fn doubled(&self) -> i64 { return self.value() * 2; }
}
struct S { x: i64 }
impl Build for S {
    fn make(value: i64) -> Self { return Self { x: value }; }
    fn value(&self) -> i64 { return self.x; }
}
fn make_generic<T: Build>(value: i64) -> T { return T::make(value); }
fn main() -> i64 {
    let s: S = make_generic(21);
    return s.doubled();
}",
        );
        assert_eq!(&image[0..4], b"\x7fELF");
    }

    #[test]
    fn trait_completion_programs_are_deterministic() {
        let source = "trait T { fn make() -> Self; fn get(&self) -> i64 { return 1; } } struct S { x: i64 } impl T for S { fn make() -> Self { return Self { x: 2 }; } } fn main() -> i64 { let s = S::make(); return s.get(); }";
        assert_eq!(compile_ok(source), compile_ok(source));
    }

    #[test]
    fn compiles_generic_impls_end_to_end() {
        let image = compile_ok(
            "\
struct Pair<T, U> { pub first: T, pub second: U }
impl<T, U> Pair<T, U> {
    fn make(first: T, second: U) -> Self { return Self { first, second }; }
    fn swap(self) -> Pair<U, T> { return Pair { first: self.second, second: self.first }; }
}
trait Score { fn score(self) -> i64; }
struct N { pub value: i64 }
impl Score for N { fn score(self) -> i64 { return self.value; } }
impl<T: Score> Score for Pair<T, T> {
    fn score(self) -> i64 { return self.first.score() + self.second.score(); }
}
fn total<T: Score>(value: T) -> i64 { return value.score(); }
fn main() -> i64 {
    let pair: Pair<N, N> = Pair::make(N { value: 1 }, N { value: 2 });
    let swapped = pair.swap();
    return total(pair) + swapped.first.value;
}",
        );
        assert_eq!(&image[0..4], b"\x7fELF");
    }

    #[test]
    fn generic_impl_programs_are_deterministic() {
        let source = "struct Holder<T> { value: T } impl<T> Holder<T> { fn get(self) -> T { return self.value; } } fn main() -> i64 { let h = Holder { value: 3 }; return h.get(); }";
        assert_eq!(compile_ok(source), compile_ok(source));
    }

    #[test]
    fn compiles_trait_objects_end_to_end() {
        let image = compile_ok(
            "\
trait Value {
    fn value(&self) -> i64;
    fn scaled(&self, factor: i64) -> i64;
}
struct Point { pub x: i64, pub y: i64 }
impl Value for Point {
    fn value(&self) -> i64 { return self.x + self.y; }
    fn scaled(&self, factor: i64) -> i64 { return (self.x + self.y) * factor; }
}
struct Other { pub n: i64 }
impl Value for Other {
    fn value(&self) -> i64 { return self.n * 10; }
    fn scaled(&self, factor: i64) -> i64 { return self.n * factor; }
}
trait Counter {
    fn bump(&mut self);
    fn current(&self) -> i64;
}
struct Count { pub value: i64 }
impl Counter for Count {
    fn bump(&mut self) { self.value = self.value + 1; }
    fn current(&self) -> i64 { return self.value; }
}
fn read(value: &dyn Value) -> i64 { return value.value(); }
fn scale(value: &dyn Value, factor: i64) -> i64 { return value.scaled(factor); }
fn bump(counter: &mut dyn Counter) { counter.bump(); }
fn main() -> i64 {
    let point = Point { x: 1, y: 2 };
    let other = Other { n: 4 };
    let mut object: &dyn Value = &point;
    let a = read(object);
    let b = read(&other);
    let c = scale(&point, 3);
    object = &other;
    let d = object.value();
    let mut count = Count { value: 10 };
    let counter: &mut dyn Counter = &mut count;
    bump(counter);
    counter.bump();
    let e = counter.current();
    return a + b + c + d + e;
}",
        );
        assert_eq!(&image[0..4], b"\x7fELF");
    }

    #[test]
    fn trait_object_programs_are_deterministic() {
        let source = "trait T { fn get(&self) -> i64; } struct S { x: i64 } impl T for S { fn get(&self) -> i64 { return self.x; } } fn f(v: &dyn T) -> i64 { return v.get(); } fn main() -> i64 { let s = S { x: 3 }; return f(&s); }";
        assert_eq!(compile_ok(source), compile_ok(source));
    }
}

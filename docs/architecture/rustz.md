# Rustz: the from-scratch Rustix compiler

**Status: milestone 17 implemented and locally validated on 2026-12-25**
(milestone 16 — generic `impl` blocks —, milestone 15 — `Self`, default trait
methods, and associated functions —, milestone 14 — general formatting
intrinsic —, milestone 13 — traits, methods, and trait bounds —, milestone 12
— aggregate constants/statics and array patterns —, milestone 11 — multi-file
modules —, milestone 10 — generics and monomorphization —, milestone 9 —
modules —, milestone 8 — `while let`, `for`, integer formatting —, milestone 7
— references and slices —, milestone 6 — no_std Rustix-facing driver —,
milestone 5 — fixed-size arrays —, milestone 4 — struct ABI, nested patterns,
`if let` —, milestone 3 — enums and `match` —, milestone 2 — structs —, and
milestone 1 — typed integers, loops, statics — were validated on 2026-12-25;
milestone 0 — the bootstrap compiler — on 2026-12-22).
`crates/rustz` is a from-scratch compiler for a documented subset of Rust
targeting Rustix user programs. It has no dependency on rustc, LLVM, an
assembler, or a linker for the target: it lexes and parses source, checks
types, encodes x86-64 machine code directly, and writes a static `ET_EXEC`
ELF64 image in the exact shape `src/elf.rs` validates. The compiler core is
`no_std` (plus `alloc`) so it can eventually run on Rustix and compile itself;
milestone 6 adds a no_std Rustix-facing binary that runs on Rustix and compiles
programs there using the versioned `int 0x80` syscall ABI.

## Layout

- `crates/rustz/src/diag.rs` — source spans (carrying a file id) and rendered
  diagnostics.
- `crates/rustz/src/types.rs` — value types (`i8`–`i64`, `isize`, `u8`–`u64`,
  `usize`, `bool`, `str`, `()`, `!`, structs, enums, arrays, references,
  slices), canonical integer representation, signatures, constant values,
  struct/enum layouts, and builtin signatures.
- `crates/rustz/src/ast.rs` — syntax tree (structs, enums, traits, impls,
  modules, `use` declarations, items, functions, statements, expressions,
  patterns, resolved expression types).
- `crates/rustz/src/lexer.rs` — hand-written tokenizer.
- `crates/rustz/src/parser.rs` — recursive-descent parser and grammar notes.
- `crates/rustz/src/const_eval.rs` — compile-time evaluation of `const` and
  `static` initializers with the same wrapping semantics as generated code.
- `crates/rustz/src/check.rs` — module/name tables, imports and visibility,
  type checking, literal inference, scopes, trait/impl/method tables, generic
  inference and monomorphization, item evaluation, loop/flow validation,
  pattern checking, and exhaustiveness.
- `crates/rustz/src/asm.rs` — minimal x86-64 instruction encoder with labels
  and `rel32` fixups.
- `crates/rustz/src/codegen.rs` — x86-64 code generation for checked programs,
  including static data layout and the writable data segment.
- `crates/rustz/src/elf.rs` — static ELF64 executable writer (text-only or
  text + read/write data).
- `crates/rustz/src/format.rs` — compile-time parser for `__format` format
  strings (`{}`, `{:x}`, `{:X}`, `{:b}`, `{:o}`, escaped braces, literal
  segments) shared by the checker and code generator.
- `crates/rustz/src/lib.rs` — `compile(source)` /
  `compile_with_loader(source, base_directory, loader)`,
  the prelude, external `mod name;` file loading, and the pipeline.
- `crates/rustz/src/cli.rs` — the `no_std` command-line driver (`DriverIo`
  trait, argument parsing, default output naming, compile/write flow). Shared
  by the hosted and Rustix-targeted binaries.
- `crates/rustz/src/driver.rs` — the std-based CLI shim (`std::fs` and
  standard streams as a `DriverIo`), behind the optional `hosted` feature.
- `crates/rustz/src/rustix_main.rs` — the `no_std` Rustix-targeted `rustz`
  binary: `_start`, argv parsing from the initial stack, and a `DriverIo`
  implementation over the versioned `int 0x80` syscall ABI (`open` 12,
  `read` 13, `write` 2, `close` 6) through `rustix_user`.
- `crates/rustz/src/rustix_allocator.rs` — global bump allocator for the
  Rustix-targeted binary, backed by `rustix_user::mmap_region` (the SDK's
  `UserAllocator` serves only blocks up to 2048 bytes, too small for source
  text, token/AST vectors, and ELF output).
- `crates/rustz/linker.ld` — static Ring 3 linker script for the Rustix
  binary (same layout as `crates/rustix-hello/linker.ld`).
- `crates/rustz/samples/ring3.rs` — sample compiled by the kernel build and
  spawned in Ring 3 by the opt-in `just rustz-smoke`; declares `mod external;`.
- `crates/rustz/samples/external.rs` — external module body for `mod external;`
  in `ring3.rs` (public constants, functions, a struct, and a mutable static).
- `crates/rustz/samples/bounds.rs` — sample that exercises the runtime array
  bounds check (expected `#UD` / exit status 134).
- `crates/rustz/samples/on_rustix.rs` — source written to RWFS and compiled
  by rustz *running on Rustix* during `just rustz-smoke`; the produced ELF is
  then executed on Rustix and must exit 42. It declares `mod helpers;`.
- `crates/rustz/samples/helpers.rs` — external module body written to
  `/rustz/helpers.rs` for the on-Rustix compile; contains a nested `pub mod
  nested` and `pub fn twice`.

## Using rustz

Build the host compiler binary (the only std-dependent part is the `hosted`
shim):

```sh
cargo build -p rustz --features hosted
./target/debug/rustz hello.rs -o hello
```

Usage is `rustz <input.rs> [-o <output>]`. The default output is the input
path without its extension (or `<input>.out` when it has none). Exit status is
`0` on success, `1` for a read/compile/write error, and `2` for usage errors.
Diagnostics include `file:line:column` and a caret line, for example:

```text
error: expected `i64`, found `bool`
 --> demo.rs:2:17
  |
2 |     let x = 1 + true;
  |                 ^^^^
```

The `hosted` feature only adds `driver.rs`, which adapts `std::fs` and the
standard streams to [`cli::DriverIo`](the no_std driver core). The same
command-line interface runs on Rustix: the kernel build script compiles
`crates/rustz/src/rustix_main.rs` for `x86_64-unknown-none` against the
target-built `rustz` and `rustix-user` rlibs, producing `rustz.elf` (501,008
bytes; size-optimized with `-Copt-level=s` and `--strip-all` so the probe init
fits the kernel's 512-page image and mapping caps). That binary:

- parses argv from the kernel's initial stack layout
  (`rustix_user::initial_stack_args_at`);
- reads the input file with `open` (read-only) + a loop of `read` calls of at
  most 4096 bytes + `close`;
- runs the exact same `rustz::compile` pipeline and `rustz::cli` driver;
- writes the output ELF with `open` (`WRITE | CREATE | TRUNCATE`) +
  `write_all` (chunked to the kernel's 4096-byte request limit) + `close`;
- reports success and diagnostics on descriptors 1 and 2 through `write`.

Its allocator (`rustix_allocator.rs`) requests zeroed `mmap_region` chunks
(64 KiB default, up to the 1 MiB per-call ABI limit) from the kernel as
needed and retains them until the process exits; `dealloc` is a no-op for this
short-lived compiler process, with a 256 MiB total cap that turns unbounded
growth into an allocation failure. The probe init spawns the compiler with
the maximum allowed 32-page (128 KiB) stack: the recursive-descent pipeline
needs well over 32 KiB for the generic-heavy on-Rustix sample, and 128 KiB is
the spawn ABI's `MAX_SPAWN_STACK_PAGES` bound.

The compiler core never uses `std`; `cargo check -p rustz --target
x86_64-unknown-none` verifies that boundary, and the Rustix binary links only
`core`/`alloc` plus `rustix_user`.

## Language subset (version 0.1)

The subset is intentionally small, explicit, and documented; unsupported Rust
is rejected with a diagnostic rather than silently approximated.

### Types

- `i8`, `i16`, `i32`, `i64`, `isize`, `u8`, `u16`, `u32`, `u64`, `usize` —
  fixed-width integers (`isize`/`usize` are 64-bit on x86-64). Arithmetic
  wraps at the declared width (two's-complement; no overflow checks).
  Unsigned values are zero-extended and signed values sign-extended to a
  canonical 64-bit representation. Unsigned division/remainder use `div`;
  signed ones use `idiv`. Shifts mask the count to the operand width
  (`bits - 1`), matching Rust's release wrapping shifts; `>>` is arithmetic
  for signed types and logical for unsigned types. Dividing by zero (and
  `i64::MIN / -1`, `i64::MIN % -1`) raises `#DE` and terminates the process as
  a normal CPL3 fault; there is no panic path.
- `bool` — `true` / `false` (one word, 0 or 1).
- `str` — read-only byte string passed as two words (pointer, length). Only
  string literals exist; there are no string operations, indexing, or
  comparisons yet.
- `()` — the empty/unit type (zero words). `!` — the never type, allowed only
  as a function return type.
- **Structs** — `struct Name { field: TYPE, ... }` at top level, with at
  least one field. Fields may be scalar types (`bool`, `str`, any integer),
  other structs, or enums (nested aggregates are laid out inline). Recursive
  types (direct or through enums) are rejected. Struct values are aggregates
  of 64-bit words: field order is declaration order, each scalar field
  occupies one word (`str` occupies two, pointer then length), and a nested
  aggregate occupies the sum of its fields. A struct is bounded to at most 6
  words (`MAX_RETURN_WORDS`), the same bound as enums, so it fits the return
  register set. Structs are supported as local values (`let` / `let mut`),
  struct literals (`Point { x: 1, y: 2 }` and field shorthand
  `Point { x, y }`), whole-struct copies (`let q = p;`), nested field reads
  (`segment.start.x`), field assignment (`p.x = 5;`, `p.inner.y = 5;`),
  struct-typed field assignment (`segment.start = Point { ... };`), function
  parameters and return values within the 6-word limit, match results, and
  destructuring with struct patterns. Struct values cannot be stored in
  `const`/`static` items, compared, or discarded. A struct literal on the left
  of a field access is allowed (`(Point { x: 1, y: 2 }).x`).
- **Enums** — `enum Name { Variant, Variant(Type, ...), ... }` at top level,
  with at least one variant. Variants are either unit-like (`None`) or tuple
  payloads (`Some(i64)`, `Pair(i64, u8)`) whose fields may be scalar types,
  structs, or other enums. Word 0 of an enum value is the variant tag (its
  declaration index) and payload fields follow from word 1 in declaration
  order. An enum occupies `1 + largest payload` words and is bounded to at
  most 6 words (`MAX_RETURN_WORDS`) so it fits the return register set.
  Construction is `Name::Variant` or `Name::Variant(arg, ...)`; values can be
  locals, fields, parameters, returns, and match results. The prelude defines
  concrete, non-generic `Option { None, Some(i64) }` and
  `Result { Ok(i64), Err(i64) }` as standard `Option`/`Result`-style shapes.
- **Generics** — functions, structs, and enums may declare type parameters:
  `fn identity<T>(value: T) -> T`, `struct Pair<T, U> { first: T, second: U }`,
  `enum Maybe<T> { Nothing, Just(T) }`. Type arguments appear in type positions
  as `Pair<i64, bool>` or nested `Maybe<Maybe<i64>>` (the parser splits `>>`
  when closing nested argument lists). The prelude's `Option` and `Result`
  remain concrete non-generic enums; users can define their own generic enums.
  Type parameters on functions may carry trait bounds (`<T: Trait>`); within a
  generic body, operations on a value of type `T` are checked at each concrete
  instantiation, so generic bodies can pass, store, return, destructure, and
  call methods on values of type `T` as permitted by their concrete type.
  Type arguments are inferred, not written at call sites: generic function
  calls infer type parameters from non-integer-literal arguments, then the
  expected result type, then integer-literal arguments; generic struct literals
  infer from an expected struct type or field initializers; generic enum
  constructors infer from an expected enum type or payload arguments (unit
  variants require a type annotation). Explicit turbofish syntax (`::<T>`) is not
  supported. Each concrete function/type is monomorphized on demand and cached
  under names such as `identity<i64>` and `Pair<i64, bool>` (at most 256
  concrete function signatures and 32 nested type instantiations per compile). `impl` blocks can
  themselves be generic (`impl<T, U> Pair<T, U> { ... }`, including bounded
  trait impls such as `impl<T: Score> Score for Pair<T, T> { ... }`); their
  methods and associated functions are matched against concrete receiver/target
  types and instantiated on demand.
- Type annotations are optional on `let` (inferred from the initializer) and
  required on parameters. There are no tuples or type aliases yet.
- **Traits and methods** — `trait Name { fn m(self) -> T; fn m(&self, ...) ->
  T; fn m(&mut self); fn make() -> Self; }` declares trait methods with
  `self`, `&self`, or `&mut self` receivers, associated functions without a
  receiver, and optional default bodies (`fn m(&self) -> i64 { ... }`).
  Default methods may be omitted by impls, in which case the trait body is
  materialized for the concrete type; impls may override them. Traits are
  non-generic and have no associated types or constants. `Self` refers to the
  implementing type in trait/impl signatures and bodies, including
  `Self { ... }` struct literals and `Self::function()` / `Self::Variant`
  paths. Implement a trait with `impl TraitName for Type { ... }` or define
  inherent methods/associated functions with `impl Type { ... }`; targets may
  be primitives, structs, enums, concrete generic instances, or patterns
  declared by a generic impl's type parameters (`impl<T, U> Pair<T, U>`).
  Generic traits and generic methods (`fn method<U>`) are rejected. Trait
  impls must provide every non-default method and match receiver kind,
  parameter types, and return type (with `Self` resolved), and may not add
  extra methods; duplicate impls/methods are rejected. Receiver methods are
  called as `receiver.method(args...)` and associated functions as
  `Type::function(args...)` (or `Self::function(...)` inside impls); inherent
  methods/functions take precedence over trait ones, and ambiguous providers
  across multiple trait impls are rejected. Method
  receivers auto-borrow a value (`value.method()` passes `&T`/`&mut T` as
  needed, with `&mut self` requiring a mutable place) and auto-dereference
  references (`value.bump()` works when `value: &mut T`). Field access also
  auto-dereferences references (`self.x` works in `&self`/`&mut self` methods;
  `(*r).x` remains valid). Trait bounds on type parameters are written
  `fn f<T: Trait>(value: T)` (multiple bounds with `+`); they are checked when
  the generic function is instantiated (`type X does not implement trait Y`).
  Bounds do not restrict method lookup inside generic bodies beyond the
  concrete instantiated type.
- **Trait objects** — `&dyn Trait` and `&mut dyn Trait` are two-word fat
  pointers `(data pointer, vtable pointer)`. A trait is object-safe when every
  method has an `&self` or `&mut self` receiver and no method uses `Self` in its
  parameters or return type; `self`-by-value methods, receiver-less functions,
  and `Self`-mentioning parameters/returns produce object-safety diagnostics.
  Coercion from `&Concrete` to `&dyn Trait` (or `&mut Concrete` to
  `&mut dyn Trait`) happens whenever the expected type is the trait object
  (a `let` annotation, a function argument, assignment to a `dyn` local, or a
  match arm) and the concrete type implements the trait; there is no
  `as &dyn` cast syntax. Trait objects may be locals and function parameters
  only: they cannot be returned, stored in structs/enums/arrays/statics,
  matched on, dereferenced, or referenced again. Method calls dispatch through
  the vtable at runtime: shared methods work through `&dyn` and `&mut dyn`,
  while `&mut self` methods require `&mut dyn`. Inherent methods are not
  available on trait objects, and `Box<dyn Trait>`/by-value `dyn Trait` do not
  exist.
- **References** — `&T` (shared) and `&mut T` (mutable) are one-word pointers
  to a place in the same process. `&expr` takes the address of a local, field,
  array element, slice element, static item, dereference, or an rvalue
  materialized into a temporary frame slot; `&mut expr` requires a mutable
  place (a `let mut` local or `static mut`, or a field/element rooted at one,
  or a dereference of an existing `&mut` reference). `*expr` dereferences a
  reference to read or write the pointee; field access on a struct behind a
  reference is written `(*r).field`. Assigning through `*r` or `(*r).field`
  requires the reference to be `&mut`, but does not require the reference
  binding itself to be `mut`. References can appear as locals and function
  parameters. rustz tracks mutability and performs lexical borrow checking:
  loans are recorded on place roots — locals by binding id, items by canonical
  name — with Rust's shared/mutable conflict rules. Borrows that cannot be
  stored (call arguments and other statement temporaries) expire at the end of
  their statement; when a `let` initializer or assignment produces a
  borrow-typed result, the surviving loans are promoted to scope-region loans
  held by the binding, expiring after the holder's last use — approximated by
  a per-function scan of variable reads keyed by name — or when the binding's
  scope ends. This is deliberately weaker than NLL: loans are tracked per
  place root rather than per place, `let r2 = r1` propagates loans by name,
  uses of shadowed bindings share one last-use entry, and writes through `*r`
  or `r.field` check the reference variable's root rather than the pointee's
  loans.
  References may be returned from functions under lifetime checking. Every
  reference and slice type carries a `Region`: `'static`, `Local` (a borrow
  of the current frame's storage), `Temp` (a borrow of a temporary),
  `Infer` (an elided region that adopts the other side), or `Named(id)` (a
  bound lifetime — a declared `'a` or an elided input region interned to a
  unique id). Functions declare lifetime parameters as `fn f<'a, 'b>(...)`,
  annotate types as `&'a T`/`&'a mut T`/`&'a [T]`/`&'a dyn Trait`, and use
  `'static`; lifetime parameters are allowed on functions, trait/impl
  methods, structs, and enums (traits and impls themselves reject them, as
  do type parameters on methods). Structs and enums may mix lifetime and
  type parameters (`struct S<'a, T> { r: &'a T }`) and store borrows of any
  region in fields and payloads: each concrete instance is a separate
  monomorphized entry keyed by its region arguments (`S<'?local>`,
  `S<'static>`, …), field `TypeExpr`s re-resolve per instance under the
  instance's regions, and literals infer regions from their initializers
  (`S { r: &x }` binds `'a` to `x`'s region; `let s: S<'a> = …`
  annotations pin them; unconstrained parameters like a unit variant's
  become `Infer`). Elision follows Rust's rules: each elided
  input region becomes a fresh named region, an elided return region takes
  the `&self`/`&mut self` receiver's region or the single distinct input
  region, and an undeterminable return region is a "missing lifetime
  specifier" error. Declared lifetimes that are never used and uses of
  undeclared lifetimes are rejected. At call sites the checker binds each
  named parameter region to the corresponding argument's region — repeated
  bindings take the meet under `Temp < Local < Named < Static`, so mixed
  concrete regions resolve to the shorter one while two different named
  regions still conflict — and substitutes the bindings into the return
  type, so `fn first<'a,'b>(a:&'a i64,b:&'b i64)->&'a i64` composes
  transitively through calls and methods. Region binding is structural and
  deep: `bind_regions_deep` walks parameter/argument type pairs —
  top-level borrow regions, aggregate region arguments, and nested type
  arguments — taking the meet per named region, and
  `substitute_regions_deep` rebuilds parameter and return types with the
  bindings, re-instantiating aggregate instances as needed. Parameters
  whose regions appear inside aggregates defer their expected-type check
  until after binding. `expect_type`/`coerce_checked_value` accept types
  equal modulo regions via `tys_compatible_modulo_regions`: shared
  positions compare regions covariantly under `Temp < Local < Named <
  Static` (`Infer` is compatible with everything, `'static` outlives all,
  named signature regions outlive `Local`/`Temp`), while mutable-borrow
  interiors require exact regions; `return` reports dedicated diagnostics
  for references to locals and temporaries.
  Trait/impl signature matching resolves both sides under their own
  lifetime parameters, elides, and compares types with top-level regions
  normalized to first-appearance indices, so alpha-equivalent lifetimes
  match while different region structure (including `'static`) does not.
  `&dyn Trait` values carry a region, dyn receivers bind it at the call so
  elided `&self` returns adopt it, and `&T`→`&dyn Trait` plus `&array`→`&[T]`
  unsizing coercion works at every expected-type position — `&expr` syntax,
  call arguments, struct fields, `let` annotations, `return`, and
  assignments — preserving the borrow's region. This replaces the earlier
  provenance approximation: region ids are unique across all signatures,
  generic instantiations normalize call-site `Local`/`Temp` regions inside
  inferred type arguments to fresh named regions, and slice (`&[T]`/`&mut
  [T]`) and trait-object returns are region-checked like references.
  Mutable borrows are the only non-`Copy` types in rustz's subset, so the
  checker tracks moves: reading a `&mut`/`&mut [T]`/`&mut dyn` binding in
  value position (`let r2 = r`, `r2 = r`, `return r`, array elements, match
  tails) moves it and later reads report "use of moved value"; place-context
  reads — dereference operands, field/index bases, reference operands,
  `.len()` receivers, method receivers, and `&mut` call arguments — borrow or
  reborrow instead. `f(r)` into a `&mut` parameter is an implicit reborrow
  (`&mut *r`) that conflicts with other live borrows of the place for the
  call, matching Rust; moved bindings keep their pointee loans alive through
  the new holder via the same loan-propagation `let r2 = r1` already used,
  and a `&mut` moved into an aggregate field or another binding transfers
  its held loans to the destination. Move tracking is place-level: each
  moved place is a root binding plus a path of field/index/dereference
  steps, so `let r = p.a` moves only `p.a` (sibling `p.b` stays live),
  `let r = *p` moves the whole pointee, and reinitializing a moved
  `let mut` place (`p.a = ...`, `a[0] = ...`) revives it. Aggregates may
  store borrows of any region — `struct` fields and enum payloads accept
  `&'a T`, `&'a mut T`, `&'a [T]`, `&'a mut [T]`, `&'a dyn Trait`, and
  `'static` forms — resolved per instance without leaking signature
  lifetimes into field types; aggregates containing mutable borrows are
  non-`Copy`, so storing one cannot alias. Loans created inside an
  aggregate initializer are promoted to the binding like borrow-typed
  initializers, so a stored borrow keeps its pointee borrowed until the
  aggregate's last use. Remaining limits: no higher-ranked or lifetime
  bounds on generic parameters, lifetime parameters on traits and impls
  (inherent/trait methods therefore only exist for concrete instances such
  as `impl S<'static>`), regions inside `const`/`static` initializers stay
  rejected (constant evaluation rejects `&` expressions), and two
  different named regions still never unify — the meet resolves
  `Local`/`Temp`/`'static` mixtures but `f(&'x a, &'y b)` into one `'a`
  is rejected where Rust infers the intersection.
  `&str` as a type is the same two-word value as `str` (rustz's `str` is
  already a fat pointer, like Rust's `&str`); taking `&` of a `str` value is
  rejected, as is `&mut str`. `&[T; N]` and `&mut [T; N]` name a reference to
  a fixed-size array (a thin pointer, distinct from the `&[T]`/`&mut [T]`
  slice fat pointer); dereference it to index or pass it where an array
  reference is expected.
- **Slices** — `&[T]` (read-only) and `&mut [T]` (mutable) are two-word fat
  pointers `(data pointer, length)` to a contiguous sequence. Elements may be
  scalars, structs, enums, or arrays of those (not references or slices). A
  slice is created from an array by borrowing it (`&array` / `&mut array`) in
  a slice-typed context: a `let` annotation (`let s: &[i64] = &values;`) or a
  function argument (`sum(&values)`). Indexing `s[i]` requires a `usize`
  index, checks the runtime length with the same `#UD` trap on failure, and
  composes with field and nested indexing; `s[i] = value` requires `&mut [T]`
  (independent of the slice binding's `mut`ness). `s.len()` returns the
  runtime length as `usize`; `.len()` also works on arrays (compile-time
  length) and `str` (byte length). Slices are locals, parameters,
  region-checked returns, and aggregate storage through region-checked
  lifetime parameters (no array elements or statics).
  `&mut array` requires a mutable place.
- **Arrays** — fixed-size arrays `[T; N]` where `N` is a positive integer
  literal and the total size `N * words(T)` is at most 6 words
  (`MAX_RETURN_WORDS`). Element types may be any scalar, struct, enum, or
  nested array whose total fits. Arrays are first-class values: locals,
  struct fields, enum payloads, function parameters and returns, and match
  results. Array literals are `[e1, e2, ...]` (trailing comma allowed) and
  repeat literals `[value; N]` (the value is evaluated once and stored into
  every element). Elements are read and written with `a[i]` where `i` must
  have type `usize` (array indices are `usize`, as in Rust); `a[i] = value;`
  and nested forms (`a[i][j] = value;`, `points[i].x = value;`,
  `buffer.cells[i] = value;`) are supported. Arrays cannot be compared or
  cast. Arrays can be `const`/`static`/`static mut` items and can be matched
  element-wise with array patterns (`[a, b]`); match/`if let` can also
  bind a whole array (`if let copy = a { ... }`).
  Bounds behavior is defined: a constant out-of-range index is a compile-time
  error, and every dynamic index is checked at runtime before any memory
  access; an out-of-range dynamic index executes `ud2` (#UD), and the Rustix
  kernel terminates the process with exit status 134 (128 + 6).

### Top-level items

- Inline modules: `mod name { ... }` and `pub mod name { ... }`, nestable
  (`mod a { pub mod b { ... } }`). Structures, enums, functions, constants,
  statics, `use` declarations, and further modules may appear inside a module.
- External file modules: `mod name;` and `pub mod name;` load the module body
  from `<base>/<module segments>.rs`, where `<base>` is the directory of the
  root input file. For example, `mod math;` in `/rustz/input.rs` loads
  `/rustz/math.rs`, and `mod inner;` inside module `math` loads
  `/rustz/math/inner.rs`. Loaded files may declare further external modules and
  are parsed as the body of the named module (so their declarations get that
  module path and their `use` declarations are local to it). There is no
  `foo/mod.rs` fallback and no `#[path = "..."]` attribute. `compile(source)`
  has no loader and rejects external modules; `compile_with_loader(source,
  base_directory, loader)` performs the file loads, and the hosted and Rustix
  CLIs implement the loader through their `DriverIo` (`std::fs` or `open`/
  `read` through `int 0x80`). Every loaded file gets a file id (1, 2, ...) and
  spans carry that id so diagnostics render against the right source file.
  Duplicate external module paths are rejected.
- Imports: `use path;`, `use path as alias;`, with `crate::`, `self::`,
  `super::` (repeatable) prefixes, e.g. `use crate::outer as o;`,
  `use super::Point;`, `use self::inner::value as v;`. A `use` may import a
  module, struct, enum, trait, function, or item; imports are private to the
  module containing the `use`. `pub use` (re-exports), glob imports (`use a::*;`),
  grouped imports (`use a::{b, c};`), and importing enum variants directly are
  rejected.
- Traits and impls: `trait Name { fn method(self | &self | &mut self, ...)
  -> Type; }` (no method bodies), `impl TraitName for Type { ... }`, and
  inherent `impl Type { ... }`. Traits and impl blocks may appear in modules;
  trait names use the type namespace and may be `pub`, imported with `use`, or
  referenced by path.
- Visibility: `pub` may prefix modules, structs, enums, functions, constants,
  statics, and struct fields. Without `pub`, a declaration is visible only in
  its declaring module and that module's descendants (Rust's privacy rule);
  the crate root is an ancestor of every module. Struct fields inherit no
  implicit publicness: `pub struct Point { pub x: i64, hidden: i64 }` exposes
  `x` but keeps `hidden` private. Enum variants are as visible as their enum.
- Paths: any declaration can be reached through `a::b::Name` from a module
  where `a` is in scope (or from the root); types, functions, constants,
  statics, structs, enums, and enum variants all use `::` paths. `crate::`
  starts at the root, `self::` at the current module, and `super::` at the
  parent (repeating `super::` climbs further).
- Struct and enum definitions: `struct Name { field: TYPE, ... }` and
  `enum Name { Variant, Variant(Type, ...), ... }` (trailing commas allowed).
  Struct/enum names share the type namespace with primitives and modules and
  cannot collide with built-in type names or each other; duplicate names are
  rejected.
- Functions: `fn name<T: Bound, ...>(params) -> type { ... }`. Parameters are
  immutable. Structs, enums, arrays, references, and slices may be parameters
  within the 6-word register bounds (at most 6 argument words in total per
  function); `&str` is a `str` parameter. References and slices cannot be
  return types. `str`, scalars, structs, enums, and arrays can be returned.
  Type parameters may carry trait bounds checked at instantiation; generic
  functions are monomorphized per concrete type argument set.
- `const NAME: TYPE = expr;`, `static NAME: TYPE = expr;`, and
  `static mut NAME: TYPE = expr;` for value types (`bool`, `str`, any
  integer, struct, enum, or array; references and slices are rejected).
  Initializers are constant expressions evaluated at compile time:
  literals, references to `const`/immutable `static` items, unary
  `-`/`!`, binary operators with short-circuit `&&`/`||`, casts, struct
  literals, enum constructors, array and repeat literals, field access,
  array indexing, and `.len()`. Function calls, `match`, `&`/`*`, and
  references to `static mut` are rejected in initializers. Items may
  reference items declared before or after them; initializers are evaluated
  in dependency order and cyclic dependencies are rejected.
  - `const` and immutable `static` values live in the read-only tail of the
    text segment and are loaded from their read-only slot;
  - `static mut` values live in a separate read/write ELF data segment and
    are the only assignable globals (including their fields and elements).
- One value namespace: functions, items, builtins, and the prelude (`print`,
  `eprint`) collide by name; locals may shadow items.

### Statements

- `let name [: type] = expr;` and `let mut name [: type] = expr;` (shadowing
  allowed in nested scopes, rejected in the same scope).
- Assignment (`place = expr;`) to a `let mut` local, a `static mut` item, a
  field chain rooted at a mutable local struct (`p.x = 1;`, `p.inner.y = 1;`),
  an element place rooted at a mutable local (`a[i] = 1;`, `a[i][j] = 1;`,
  `points[i].x = 1;`, `buffer.cells[i] = 1;`), a dereference of a `&mut`
  reference (`*r = 1;`, `(*r).x = 1;`), or an element of a `&mut [T]` slice
  (`s[i] = 1;`).
- `if cond { ... } else if ... { ... } else { ... }` (`else if` is sugar for
  `else { if ... }`), `if let Pattern = expr { ... } else if let ... { ... }
  else { ... }` (pattern bindings are in scope only in the `then` block),
  `while cond { ... }`, `while let Pattern = expr { ... }` (the scrutinee is
  re-evaluated at the top of every iteration; bindings are in scope in the
  body; `break`/`continue` work), `loop { ... }`, `for name in start..end {
  ... }` / `for name in start..=end { ... }` (integer ranges: both endpoints
  are evaluated once before the loop, `name` is an immutable per-iteration
  binding of the unified endpoint integer type, `_` discards it,
  `break`/`continue` work and `continue` advances to the next value),
  `break;`, `continue;`, `return expr?;`, and expression statements (`expr;`).
  Blocks do not produce values; every non-`()` function must `return` or
  diverge on all paths. `match` is an expression, so a standalone match
  statement ends with `;` like any other expression statement.
- Note: the `in` keyword is reserved for `for` loops.
- `main` takes no parameters and returns `()`, `i64`, or `!`. rustz synthesizes
  `_start`, which calls `main` and exits through syscall 1 with `main`'s
  `i64` result (or `0` for `()`).

### Expressions

- Literals: decimal and `0x` hex integers with `_` separators (lexed up to
  `u64::MAX`, then checked against the inferred type), `true`/`false`, and
  string literals with `\n`, `\r`, `\t`, `\0`, `\\`, `\"`, and ASCII `\xNN`
  escapes.
- Names may be module-qualified paths (`alpha::beta::f(1)`, `model::Point
  { x: 1, y: 2 }`, `model::Status::Busy(1)`); unqualified names resolve in the
  current module, then its `use` imports, then the compiler prelude
  (`Option`, `Result`, `print`, `eprint`, `write_i64`, `print_i64`). Local
  variables and parameters shadow module-level names. Calls and paths are
  resolved by the checker and rewritten to canonical `module::name` keys for
  code generation.
- Variables, function calls, parentheses, unary `-` (signed integers), `!`
  (logical on `bool`, bitwise complement on integers), `&`/`&mut` (borrow a
  place), and `*` (dereference a reference), casts `expr as TYPE` (between
  integer types, and `bool as integer`), field access `base.field`, indexing
  `base[index]` on arrays and slices, and the built-in `.len()` postfix on
  arrays, slices, and `str` (all postfix forms bind tighter than unary), struct
  literals `Name { field: expr, ... }` (field shorthand `Name { x, y }`
  expands to `x: x, y: y`), array literals `[e1, e2, ...]` and repeat
  literals `[value; N]`, enum values `Name::Variant` /
  `Name::Variant(args...)`, and binary operators with Rust precedence: `||`,
  `&&`, `== != < <= > >=`, `|`, `^`, `&`, `<< >>`, `+ -`, `* / %`.
- Struct literals are disabled directly inside `if`/`while` conditions and
  `match` scrutinees (where `{` opens a block) and re-enabled inside
  parentheses and call arguments, matching Rust. Field access and struct
  literals bind tighter than unary operators (`-p.x` is `-(p.x)`). Method
  calls `receiver.method(args...)` resolve to inherent or trait impl methods;
  `.len()` is the built-in fallback on arrays, slices, and `str` when no
  `len` method is defined. Field access and method lookup auto-dereference
  references, so `self.x` and `value.bump()` work through `&T`/`&mut T`
  receivers; explicit `(*r).field` and `(*r).method()` also work.
- `match scrutinee { pattern => body, ... }` is an expression. Supported
  scrutinee types are enums, structs, arrays, `bool`, and integers. Patterns
  nest recursively:
  - `_` matches any value;
  - a bare identifier binds the matched value to an immutable variable;
  - `EnumName::Variant` matches a unit variant;
  - `EnumName::Variant(pattern, ...)` matches a payload variant and matches
    each payload value with its nested pattern (bindings, `_`, literals,
    another enum pattern, a struct pattern, or an array pattern);
  - `StructName { field, field: pattern, ... }` destructures a struct;
    shorthand `field` binds a variable of the same name, explicit
    `field: pattern` matches the field against any nested pattern, and
    omitted fields are ignored;
  - `[pattern, ...]` matches a fixed-size array element-wise; the number of
    subpatterns must equal the array length, and each subpattern may itself
    be nested (literals, bindings, `_`, enums, structs, or another array
    pattern). Array patterns apply only to fixed-size arrays, not slices;
    there is no `..` rest pattern yet;
  - integer literals (optionally negative) and `true`/`false`.
  Arm bodies are either an expression (optionally followed by a comma) or a
  `{ ... }` block (always `()`; the trailing comma is optional). Matches must
  be exhaustive; the checker verifies coverage recursively over nested
  patterns (for example `Outer::Wrap(Inner::Value(v))` plus
  `Outer::Wrap(Inner::Empty)` plus `Outer::Nothing`), requires both booleans
  or a wildcard for `bool`, and requires a wildcard/binding arm for integers.
  Arm types unify; the expected type from context propagates into all arms.
  Bindings are immutable and must be unique within one pattern.
- `if let pattern = expr { ... } else { ... }` uses the same patterns and
  bindings as `match`, without requiring exhaustiveness. `else if let` chains
  work through the ordinary `else if` sugar.
- Integer literals take the expected integer type from context, defaulting to
  `i64`; a literal that does not fit its type is an error. `&&`/`||`
  short-circuit. Arithmetic/bitwise/shift operators require integers of the
  same type (the shift amount may be any integer type); comparisons require
  the same integer type (unsigned or signed comparison selected by that type);
  `==`/`!=` also work on `bool` but not `str`. Function arguments are
  evaluated left to right.
- At most six argument words per function (one word per integer/`bool`/struct
  word, two per `str`, or an enum's total words); the calling convention passes
  them in `RDI`, `RSI`, `RDX`, `RCX`, `R8`, `R9`.

### Builtins and prelude

Five compiler builtins are always in scope and cannot be redefined:

- `__write(fd: i64, s: str) -> i64` — Rustix syscall 2 (`write`).
- `__write_byte(fd: i64, byte: i64) -> i64` — writes the low 8 bits of `byte`
  as one byte with Rustix syscall 2 (`write`).
- `__exit(status: i64) -> !` — Rustix syscall 1 (`exit`).
- `__syscall6(number: i64, a1: i64, ..., a6: i64) -> i64` — raw `int 0x80`
  ABI: number in `RAX`, arguments in `RDI`, `RSI`, `RDX`, `R10`, `R8`, `R9`,
  result in `RAX`.
- `__format(fd: i64, format: str, args...) -> ()` — general formatting
  intrinsic. The format string must be a string literal. Supported syntax:
  literal text with `{{`/`}}` escapes; `{}` display (integers, `bool`, `str`);
  `{:x}` / `{:X}` hexadecimal, `{:b}` binary, and `{:o}` octal (integers only;
  signed values print the two's-complement bit pattern of their declared width,
  so `-1i8` prints `ff` and `-1i64` prints `ffffffffffffffff`). Format strings
  are parsed and validated at compile time: malformed braces or specifiers,
  placeholder/argument count mismatches, non-integer radix arguments, and
  unformattable types are diagnostics. All arguments are evaluated left to
  right before any output is written.

The standard prelude defines the concrete, non-generic enums
`Option { None, Some(i64) }` and `Result { Ok(i64), Err(i64) }`, plus:

- `print(s: str)` / `eprint(s: str)` — write to fd 1 / fd 2 in terms of
  `__write`;
- `write_str(fd: i64, s: str)`, `write_bool(fd: i64, value: bool)`,
  `write_u64_base(fd: i64, value: u64, base: u64, uppercase: bool)`,
  `write_u64(fd: i64, value: u64)`, `write_i64(fd: i64, value: i64)`,
  `write_hex_lower(fd: i64, value: u64)`,
  `write_hex_upper(fd: i64, value: u64)`, `write_binary(fd: i64, value: u64)`,
  and `write_octal(fd: i64, value: u64)` — allocation-free decimal/radix
  rendering in terms of `__write` and `__write_byte`; these are the runtime
  targets that `__format` calls.
- `print_i64(value: i64)` — `write_i64(1, value)` followed by a newline.

### Explicitly unsupported in 0.1

Most of Rust, including boxed or by-value trait objects (`Box<dyn Trait>`,
standalone `dyn Trait`), trait objects stored in structs/enums/arrays/statics
or returned from functions, generic traits, generic methods, associated types
or constants,
operator overloading through traits, closures, formatting beyond
`__format`'s `{}`/`{:x}`/`{:X}`/`{:b}`/`{:o}` specs (no width, alignment,
precision, sign flags, named arguments, struct/enum/array formatting, heap
`String`, or buffer-formatting intrinsic), panics, macros, `extern crate`,
standalone range values (ranges only exist inside `for`), and loop labels.
Explicit type arguments at expression call sites (turbofish `::<T>`) are
unsupported; generic type arguments are inferred. Generic `const`/`static`
items are rejected. `pub use` re-exports, grouped `use a::{b, c};` imports, glob
`use a::*;` imports, and importing enum variants directly (`use E::V;`) are
rejected. External modules use only the `<base>/<module segments>.rs` path
convention: `foo/mod.rs` files and `#[path = "..."]` attributes are unsupported.
Struct fields do not support `pub(crate)`/`pub(super)` qualifiers, only bare
`pub`. Match is limited to variants, binding/wildcard patterns, and
bool/integer literals: `match` guards, `...`/`..` rest patterns, or-patterns
(`A | B`), range patterns, tuple patterns, slice patterns, and matching on
`str`, `()`, references, or slices are unsupported (array patterns work only on
fixed-size arrays and there is no `..` rest pattern yet). Borrow checking is
lexical with last-use expiry (see the reference section above) and lifetime
parameters cover `'a`/`'static` on functions and methods; references, slices,
and trait objects are confined to locals, function parameters, and checked
returns (no aggregate or item storage), and can only point to live places in
the current call. Recursive
struct/enum types, arrays larger than six words, non-literal array lengths,
array comparisons/casts, `&mut` references to temporaries, `&` of `str`, and
`&mut str` are also unsupported. `rustz` is a subset compiler, not a
Rust-compatible compiler.

## Runtime and machine-code contract

- x86-64 Ring 3 only, matching the sole current kernel target.
- Every function uses an `RBP` frame with a 16-byte-aligned frame size
  (`push rbp; mov rbp, rsp; sub rsp, frame` / `leave; ret`). Registers other
  than `RBP`/`RSP` are caller-saved; the internal calling convention passes
  argument words in `RDI, RSI, RDX, RCX, R8, R9` and returns in `RAX, RDX,
  RCX, RSI, R8, R9` (word 0..5; `str` and enums use as many words as needed up
  to six).
- Expression evaluation leaves word 0 in `RAX`, word 1 in `RDX`, and further
  words (for enums and `str`-containing aggregates) in `RCX`, `RSI`, `R8`,
  `R9`. Spilled values and arguments live on the stack, so nested calls
  cannot clobber live operands. Unit-typed arguments occupy zero words.
- Integer results are kept canonical (zero-extended unsigned, sign-extended
  signed) after every operation that can change the high bits: add, subtract,
  multiply, divide, remainder, shifts, unary `-`/`!`, and casts.
- `int 0x80` is the only system call mechanism, matching
  `docs/architecture/syscall-abi.md`. `__exit` emits `ud2` after the syscall
  as a guard; the kernel terminates the process on `exit`, so that point is
  unreachable on success.
- The entry stub aligns the stack with `and rsp, -16`, calls `main`, places
  the exit status in `RDI`, issues syscall 1, then `ud2`.
- String literals are emitted in the read-only tail of the text segment,
  deduplicated byte-for-byte.
- Output is deterministic: identical source produces identical bytes.

### Struct representation

Struct values are plain aggregates of 64-bit words (at most six). A
`StructLayout` assigns each field a word offset in declaration order: scalar
fields take one word (`str` takes two: pointer then length), and nested
aggregates (structs, enums, arrays) take the sum of their fields. There is no
padding between fields and no tag; all access is resolved statically by the
checker.

- Struct literals materialize into a temporary frame slot (fields evaluated
  left to right in source order), then load all words into the return
  registers. `emit_struct_into` is the slot-writing helper used for struct
  literals and field bases.
- Field reads (`p.x`, `p.inner.y`) resolve to `RBP - offset + field_word * 8`
  and load 1–6 words into the return register set, exactly like scalar locals.
  Any struct-valued rvalue used as a field base (a literal, a call result, a
  match result) is materialized into a fresh temporary frame slot first.
- Whole-struct assignment (`p = Point { ... };`) evaluates the complete
  right-hand side into the return registers before storing any word, so
  expressions that read the old fields (for example a coordinate swap) are well
  defined. Struct-typed field assignment (`segment.start = Point { ... };`)
  follows the same path.
- Structs are passed in the argument registers and returned in the return
  registers like enums, bounded by the 6-word aggregate limit: parameters
  occupy their word count in `RDI`, `RSI`, `RDX`, `RCX`, `R8`, `R9`, and
  returns use `RAX`, `RDX`, `RCX`, `RSI`, `R8`, `R9`. The callee prologue
  spills parameter words into its frame; the callee gets a by-value copy.
- Struct literals support field shorthand (`Point { x, y }`).

### Enum representation and pattern-matching lowering

- An enum value occupies `1 + max payload words` consecutive 64-bit words:
  word 0 is the variant tag (declaration index) and payload fields start at
  word 1. Construction materializes the tag and payload into a temporary frame
  slot and then loads all words into the return registers.
- Both `match` and `if let` evaluate the scrutinee into a temporary frame slot
  and compile patterns recursively through `emit_pattern_test`: enum patterns
  compare the tag word, literal patterns compare the word with an immediate,
  and struct patterns descend into field word offsets. Each binding is copied
  from the matched sub-slot into a fresh local slot (nested aggregate payloads
  included) before the arm/block body runs. `match` arms are tested in order
  with linear comparisons (no jump tables yet); `if let` jumps to the `else`
  branch when any nested test fails.
- `match` exhaustiveness is checked with a recursive pattern matrix in the
  checker (specializing on `bool`, enums, and structs and requiring
  irrefutable/wildcard rows for integers and `str`), so partially covered
  nested combinations are rejected. A trailing `ud2` in codegen guards against
  internal inconsistencies.
- Struct and enum payloads may nest arbitrarily; struct fields may be enums;
  whole-struct and enum copies move all words.

### Array representation and bounds checks

- A `[T; N]` value is `N` consecutive element values of `words(T)` words each.
  `Ty::Array { element, length, words }` carries the element type's index into
  the checker's array element table plus the length and total word count; the
  code generator only needs the length and word count. Array values are
  materialized into a frame slot and loaded into the return registers (at most
  six words).
- Array literals evaluate elements left to right and store each into its
  position; repeat literals `[value; N]` evaluate the value once and store it
  into every position. Element expressions are type-checked against the
  array's element type (literal inference propagates through expected array
  types and adopts a non-literal element's type when unannotated).
- Indexing resolves the base place, evaluates the index expression (`usize`),
  checks `index < length` with an unsigned comparison (`cmp`/`jb`) and traps
  with `ud2` on failure before any memory access, then computes
  `base_address + index * element_words * 8`. The address is stored in a
  temporary frame slot (`Place::Dynamic`), so it survives evaluation of the
  right-hand side of an assignment; nested indexing and field access on
  elements compose by adding word offsets to the dynamic place.
- Struct and enum field layout and static data placement are unchanged;
  arrays may appear in fields, payloads, parameters, and returns.

### Reference and slice representation

- `Ty::Ref { inner, inner_words, mutable }` is one 64-bit word: the byte
  address of the pointee's word 0. `Ty::Slice { element, element_words,
  mutable }` is two words: the data pointer followed by the runtime element
  count. Both carry an index into the checker's type table for their inner or
  element type; codegen needs only the word counts and the slice length.
- `&place` resolves the place to a static offset, static label, or computed
  address (`Place::Dynamic`), materializes rvalues into a temporary frame slot
  when necessary, and takes its address. `&mut place` additionally requires the
  checker's place-mutability check to succeed (mutable local, `static mut`, or
  an element/field/deref rooted at one).
- `*r` is a place whose address is the pointer value in `r`: codegen evaluates
  `r`, stores the pointer into a temporary address slot, and returns a
  `Place::Dynamic` for that slot. Reads, writes, and field/element projections
  through it then use the ordinary indirect place path (`mov [r11 + disp]`),
  so `*r = value`, `(*r).field = value`, and borrowing through a reference all
  compose.
- A slice is created from an array in a slice-typed context with `&array` or
  `&mut array`: the data pointer is the array's word-0 address and the length
  is the array's compile-time length. Indexing a slice first materializes the
  two-word slice value into a temporary slot, evaluates the `usize` index,
  checks the index against the runtime length word with the same
  `cmp`/`jb`/`ud2` trap, and computes `data_pointer + index * element_words *
  8`. Reads and writes use the resulting dynamic place. `.len()` reads word 1
  for slices and `str`, and returns the compile-time length constant for
  arrays.
- References, slices, and trait objects are limited to locals, function
  parameters, and region-checked returns (no aggregate members or statics).
  References of `&str` type resolve to the existing two-word `str` value
  instead of a pointer to a `str` slot.

### Loop and formatting lowering

- `while let pattern = expr { body }` evaluates `expr` into a temporary slot
  at a loop-start label, runs `emit_pattern_test` (jumping to the loop end on
  mismatch), copies bindings into fresh locals, emits the body, and jumps back.
  `break` targets the end label and `continue` targets the loop-start label (so
  the scrutinee is re-evaluated).
- `for name in start..end` / `start..=end` evaluates both endpoints once into
  frame slots (the endpoint type drives signed or unsigned comparisons and is
  shared with literals), binds `name` from the counter slot at the top of each
  iteration, and compares the counter at the top of the loop: `>=` for `..`, or
  `>` for `..=`, using signed or unsigned condition codes according to the
  endpoint type. Before incrementing for `..=`, the loop checks
  `counter == end` and exits, so an inclusive range ending at the type's
  maximum cannot overflow. `continue` jumps to the increment label and `break`
  to the end label; the counter is incremented with `add` followed by width
  normalization.
- `__write_byte(fd, byte)` lowers to `push RSI; mov RSI, RSP; mov RDX, 1; mov
  RAX, 2; int 0x80; pop RCX`: the byte lives in the low byte of a temporary
  stack word and syscall 2 writes one byte from it. `write_i64` in the prelude
  computes decimal digits with ordinary integer arithmetic and calls
  `__write_byte` once per digit (handling negative values and `i64::MIN`
  through unsigned magnitude division).

### Modules and name resolution

- `compile_with_loader(source, base_directory, loader)` handles external
  modules (`mod name;`) breadth-first: for module path `a::b` it requests
  `<base_directory>/a/b.rs` through the loader, parses the file as the body of
  that module with a fresh file id (`1, 2, ...`), and appends its
  declarations, `use` declarations, and nested module declarations to the
  program. `compile(source)` uses a loader that always fails, so external
  modules require the loader entry point. The hosted CLI implements the loader
  with `std::fs`; the Rustix binary implements it with `open`/`read` through
  its `DriverIo`.
- `Span` carries a `file` id (0 = root input, 1+ = loaded modules); the CLI
  keeps the loaded sources in load order so `Diagnostic::render` is called with
  the file the span belongs to.
- The parser flattens the module tree while tagging every declaration with its
  canonical module path (`""` for the root, `"a"`, `"a::b"`, ...) and
  recording `use` declarations with the module that contains them.
- The checker's `NameTables` builds:
  - the module table (`module_public`),
  - canonical type paths (`struct_paths`/`enum_paths`) and enum variant lists,
  - canonical value paths (`function_paths`/`item_paths`),
  - each module's import aliases (`ImportedName` with separate type-namespace and
    value-namespace targets).
- `use` declarations are resolved to a fixed point so they can reference
  declarations and other imports regardless of source order; unresolved imports
  and duplicate aliases are diagnostics.
- Path resolution handles `crate::`, `self::`, repeated `super::`, direct child
  modules, types, values, enum variants, and imported aliases, and enforces
  privacy (`pub` or declaring module/descendant) for modules, types, functions,
  items, and struct fields.
- After checking, every expression name is canonical:
  - function calls store the canonical `module::name` key in `Call.callee`;
  - references to `const`/`static` items store the canonical key in
    `ExprKind::Var`;
  - unit enum variants become `ExprKind::EnumValue`, and constructor calls
    `Enum::Variant(args)` become `ExprKind::EnumValue` too;
  - all types resolve to `Ty` indices/counts, so codegen never resolves names.
- Codegen keys `function_labels` and `item_labels` by canonical names, so two
  modules may define private functions with the same name without label
  collisions. Root `main` remains the entry point.

### Generics and monomorphization

- Generic declarations are kept as templates in `TypeEnv.templates` (structs,
  enums, functions keyed by canonical module path). They are not assigned a
  layout or checked body until instantiated.
- Type paths resolve through `NameTables::resolve_type_path` to either a
  concrete `TypeRef` or a generic template. Concrete structs/enums and
  instantiated generic types both occupy entries in `TypeEnv.structs`/
  `TypeEnv.enums`; instances are cached by concrete name (`Pair<i64, bool>`,
  `Maybe<i64>`) and compute layouts on demand with their type arguments
  substituted for the template's type parameters.
- Recursive instantiation is detected by an in-progress stack keyed by
  concrete name (plus a depth limit) and reported as `recursive type ... is not
  supported`.
- Generic function calls infer type arguments through `unify_type`, which
  binds and checks template parameters against concrete argument types (and
  against the expected result type when arguments are not enough). Each new
  concrete function key (`identity<i64>`) is inserted into `signatures`,
  given its own label in codegen, and queued for body checking with its type
  parameter substitution. Recursive calls reuse the existing signature and do
  not queue duplicates. At most 256 function instances are allowed.
- The checked `Call.callee` is rewritten to the concrete function key; enum
  constructor paths are converted to `ExprKind::EnumValue` carrying the
  concrete enum type; all types on expressions and layouts are concrete by the
  time code generation runs.
- Generic struct literals and enum constructors infer type arguments from the
  expected type and/or field/payload initializers using the same unification.
  A generic body is only type-checked once a concrete instantiation exists.
- Generic `impl` blocks are stored as `GenericImplTemplate { module,
  type_params, target, trait_info, methods }` in `Checker.generic_impls`.
  Method and associated-function lookup tries concrete `method_entries` first
  and then each template: `match_template_type` unifies the impl target
  pattern (including generic struct/enum instances, arrays, references, and
  slices) against the concrete receiver/target type, `template_bounds_hold`
  verifies the impl's type-parameter bounds through `type_implements_trait`,
  and `instantiate_impl_method` registers the concrete synthetic function
  (validating trait method signatures with `Self` and the inferred impl
  substitutions) and returns the resolved `MethodEntry`. Trait bound checking
  for generic functions consults generic trait impls through the same
  `type_implements_trait` path.
- Associated function calls through a generic type template (for example
  `let p: Pair<u8, i64> = Pair::make(250, -5);`) infer impl type arguments from
  the expected type when the prefix resolves to a generic type template rather
  than a concrete `TypeRef`.

### Traits, impls, and method lowering

- Trait names are registered in `NameTables.trait_paths` (canonical
  `module::Trait` keys, private by default, importable with `use`) and trait
  definitions are kept in `TypeEnv.templates.traits`. Trait signatures are
  validated before impls; types that mention `Self` are resolved per
  implementation against the concrete target type.
- Each `impl` block is resolved against a concrete target type. For trait
  impls, provided methods are matched against the trait (with `Self` replaced
  by the target type); trait methods with default bodies that the impl omits
  are materialized as synthetic impl methods using the trait's module for name
  resolution. Extra methods, missing non-default methods, and receiver/
  parameter/return mismatches are diagnostics.
- Every method or associated function is lowered into a synthetic top-level
  function named `<Target as Trait>::name` (trait impls) or `Target::name`
  (inherent impls). Receiver methods get the receiver as parameter 0 (`self`,
  `&self`, or `&mut self`, resolved to `T`, `&T`, or `&mut T`); associated
  functions have no implicit receiver. These synthetic functions enter the
  normal signature/checking/codegen pipeline and receive canonical codegen
  labels.
- `Self` is bound in the type-parameter substitution map of each impl method
  (and in trait signature matching/default materialization), so it resolves in
  signatures, local annotations, `Self { ... }` struct literals, and
  `Self::function()` / `Self::Variant` paths.
- `Checker.method_entries` records `(target, trait_key, method, function_key,
  receiver: Option<Receiver>)`.
  - A method call `receiver.method(args...)` uses only entries with a receiver,
    peels reference layers for auto-deref, validates arguments, auto-borrows the
    receiver for `&self`/`&mut self` (requiring a mutable place for `&mut self`
    and allowing `&mut T` to reborrow as `&T`), and rewrites the expression to a
    `Call` with the receiver prepended.
  - An associated call `Type::name(args...)` resolves the prefix through
    `resolve_type_prefix` (concrete type path, `Self`, or an in-scope generic
    type parameter), finds an entry with no receiver, validates arguments, and
    rewrites to a `Call` with no implicit receiver.
  - Inherent entries take precedence over trait entries in both forms; multiple
    matching trait implementations are an ambiguity error. When no method named
    `len` exists, `.len()` falls back to the built-in lowering for arrays,
    slices, and `str`.
- Field access auto-dereferences references in both the checker and codegen:
  `self.x` inside `&self`/`&mut self` methods resolves to the pointee's field
  offset through `Place::Dynamic` (the local reference slot holds the pointer).
- Trait bounds on generic functions are checked in `instantiate_function`
  against the complete `trait_impls` table after the concrete type arguments
  are known; missing implementations produce
  `type \`X\` does not implement trait \`T\``.
- Ordinary method calls have no dynamic dispatch: dispatch is resolved statically
  during checking. Dynamic dispatch exists only through `&dyn Trait` /
  `&mut dyn Trait` trait objects (see below). A generic body is checked once per
  concrete instantiation, so method calls on a type-parameter value resolve
  using the concrete instantiated type.

### Trait objects and vtable dispatch

- `&dyn Trait` / `&mut dyn Trait` resolve to `Ty::Dyn { trait_index, mutable }`
  (two words). `trait_index` indexes `TypeEnv.trait_keys`, an interned table of
  canonical trait names. Trait-object type resolution (`TypeExprKind::DynRef`)
  requires an existing trait and checks object safety: every method must have an
  `&self` or `&mut self` receiver and no parameter/return type may mention
  `Self`.
- Coercion happens while checking a `&value` / `&mut value` expression whose
  expected type is `Ty::Dyn` (let annotation, call argument, assignment, match
  arm): the checker verifies the concrete type implements the trait (including
  generic trait impls), computes the vtable's concrete method function keys in
  trait declaration order via `resolve_trait_method_function`, and records them
  in `Analysis.dyn_vtables[(trait_index, concrete_ty)]`.
- Codegen assigns one label per vtable key. In `emit_static_data`, after all
  function labels are defined, each vtable is emitted in the read-only tail of
  the text segment with absolute function addresses (`USER_BASE +
  offset_of(function_label)`). A `&value` coerced to `&dyn Trait` produces the
  two-word pair `(address_of_value, lea rdx, [rip + vtable_label])`.
- A method call on a dyn receiver is resolved by `check_dyn_method_call`: it
  finds the trait method by name, enforces `&mut self` mutability for
  `&mut dyn`, checks argument types, and rewrites the call to
  `ExprKind::DynCall { receiver, method_index, args }`. Codegen evaluates the
  receiver (data + vtable pointers) and all arguments into frame slots, places
  the data pointer in `RDI` and explicit argument words in the remaining
  argument registers, loads the vtable pointer into `R11`, loads the entry from
  `[R11 + method_index * 8]` into `R10`, and executes `call r10` (`call_reg`).
- Vtable dispatch works for concrete trait impls, generic trait impls, and
  trait default methods. There is no dynamic allocation: trait objects are
  references to existing values and cannot outlive the call frame.

### Format intrinsic lowering

- `format.rs` parses the literal format string into `FormatSegment::Literal` and
  `FormatSegment::Placeholder(FormatSpec)` values. The checker validates the
  format literal, placeholder count, and placeholder argument types in
  `check_format_call`; `__format` is a reserved builtin name.
- Codegen evaluates the descriptor and all placeholder arguments left to right
  and stores them in temporary frame slots before writing anything. Literal
  segments become direct syscall-2 writes from the string pool.
  Placeholders load the descriptor and argument slot(s) and call the prelude
  helper matching the spec and argument type (`write_i64`/`write_u64` for
  display integers, `write_str`, `write_bool`, `write_hex_lower`,
  `write_hex_upper`, `write_binary`, `write_octal`). Before radix formatting,
  signed and narrow integer values are masked/zero-extended to their declared
  bit width.
- All helpers are ordinary rustz prelude functions with no heap allocation;
  they emit bytes through `__write`/`__write_byte` or `write_u64_base`.

### Static data layout

The assembler buffer mirrors the virtual layout of the image:

1. function code and the entry stub;
2. string literals (aligned to 8 bytes);
3. `const` and immutable `static` slots in declaration order: scalar items use
   one word (`bool`/integer) or two (`str`: absolute pointer, length); struct,
   enum, and array items use their full word layout (a `str` field/array
   element stores a pointer into the string pool plus its length; enum slots
   store the tag word followed by the active variant payload, zero-padded to
   `max_payload_words`);
4. if any `static mut` exists: zero padding to a page boundary, then mutable
   `static` slots in declaration order using the same flattened word layout.

`const` and immutable `static` values and strings are read-only in the text
segment and are loaded through RIP-relative `mov` instructions (there is no
constant-inlining optimizer yet). Mutable statics live in the read/write ELF
data segment; RIP-relative displacements resolve to `USER_BASE + offset` because
the data segment starts exactly at the page-aligned split recorded by the
assembler. Every slot is fully initialized from its constant value (there is no
BSS yet). Field and element assignments on `static mut` aggregates use the
ordinary place-mutability and RIP-relative store paths.

Aggregate constant evaluation produces a typed `ConstValue` tree (`Struct`,
`Enum`, `Array` plus scalar variants) and codegen flattens it to exact words
with `flatten_const_words`.

## Output ELF contract

`crates/rustz/src/elf.rs` writes a static, non-interpreted ELF64 image:

- `e_ident`: `\x7fELF`, `ELFCLASS64`, `ELFDATA2LSB`, `EV_CURRENT`,
  `ELFOSABI_NONE`; `e_type = ET_EXEC`, `e_machine = EM_X86_64`,
  `e_ehsize = 64`, `e_phentsize = 56`, no section headers;
- one `PT_LOAD` (text only) or two `PT_LOAD`s (text + data), `p_align = 0x1000`;
- text segment at file offset `0x1000`, virtual address `0x4000_0000`
  (`USER_BASE`, matching `crates/rustix-hello/linker.ld`), flags
  `PF_R | PF_X`; the entry point lies inside it;
- data segment (only when `static mut` exists) at the next page-aligned file
  offset and virtual address, flags `PF_R | PF_W`;
- no `PT_INTERP`, `PT_DYNAMIC`, `PT_TLS`, or writable-executable segment.

This is exactly the shape enforced by `Elf64Image::parse` in `src/elf.rs`
(page-aligned segments, readable, never W+X, non-overlapping, entry in an
executable segment, at most `MAX_ELF_LOAD_PAGES` total pages). The sample
compiled by rustz is accepted and executed by the real kernel in
`just rustz-smoke`.

## Validation

- `cargo test -p rustz --lib` (and the workspace `just test`) runs the host
  tests: lexer, parser, types, constant evaluation, struct/enum/array layout,
  module/import/visibility resolution, trait/impl/method resolution and bounds,
  generic inference and monomorphization, format-string parsing and `__format`
  validation, checker (including nested-pattern exhaustiveness, reference
  mutability, and array/slice bounds diagnostics), encoder, codegen, ELF
  writer, end-to-end compile tests, and no_std CLI driver tests through a mock
  `DriverIo` (323 without the `hosted` feature, 329 with it).
- `cargo clippy -p rustz --all-targets --all-features -- -D warnings` and
  `cargo check -p rustz --target x86_64-unknown-none` pass.
- `just rustz-smoke` provisions a disposable 8192-sector RWFS image (one boot
  with `probe-storage-rwfs-format`), then boots with `qemu-storage` and
  `probe-rustz`. The kernel build script compiles `crates/rustz/samples/ring3.rs`
  and `crates/rustz/samples/bounds.rs` with the rustz crate as a build
  dependency (not with rustc), and also compiles `crates/rustz/src/rustix_main.rs`
  into `rustz.elf` (501,008 bytes), which init installs as `/usr/bin/rustz`.
  The `ring3.rs` sample exercises functions, recursion, loops
  (`while`/`loop`/`break`/`continue`), `else if`, every integer width's
  wrapping arithmetic (`i8`/`i16`/`i32`/`i64`/`isize`/`u8`/`u16`/`u32`/`u64`/
  `usize`), unsigned comparisons/division/shifts, arithmetic right shift,
  casts, bitwise operations, `str` parameters/returns, `const` expressions
  (including references to earlier constants), immutable `static` (`str` and
  `i64`), `static mut` (`u64` counter and `str` label, both in the data
  segment), struct definitions, construction, field reads/writes, struct
  copies, nested structs, multi-word struct values (4- and 6-word),
  self-referential struct reassignment, `str` fields, struct parameters/returns
  and field shorthand, enum definitions and construction, `match` with payload
  bindings, wildcard and literal patterns, nested enum/struct patterns, struct
  patterns, block arms, prelude `Option`/`Result`, enum parameters/returns,
  enum values produced by match, 5-word enums, struct payloads, `str` payloads,
  `if let` (including nested patterns, `else if let`, struct patterns, and
  arrays), fixed-size arrays (literals, repeat literals, reads/writes, nested
  arrays, array of structs, array fields, array parameters/returns, dynamic
  in-bounds index, array of `str`), modules (inline `mod` blocks, `pub`/private
  visibility including private struct fields, `use` aliases, `use crate::`/
  `use super::`, qualified function/item/type/variant/pattern paths, duplicate
  private function names in different modules, module `static mut` state,
  prelude names inside modules), `print`/`eprint`, references and slices
  (`&`/`&mut`/`*` references to locals, statics, struct fields, and array
  elements; `&str` parameters; `&[T]` and `&mut [T]` slices; `.len()` on
  arrays, slices, and `str`; slice of `str`), `while let` (including nested
  patterns), `for` over exclusive and inclusive integer ranges (including
  `.len()` bounds, `break`, `continue`, and `_`), `write_i64`/`print_i64`
  decimal output (positive, negative, zero, and `i64::MIN`), aggregate
  `const`/`static`/`static mut` items (structs, enums, arrays, `str` fields,
  aggregate field/element assignment), array patterns (literal, binding,
  nested arrays, struct fields, enum payloads, non-exhaustive rejection), trait
  definitions, trait impls, inherent impls, `self`/`&self`/`&mut self`
  receivers, auto-deref through `&T`/`&mut T`, generic functions with trait
  bounds, associated functions on traits and types (`Point::from_parts`,
  `Self::zero`), default trait method bodies, `Self` in signatures/bodies/
  struct literals, generic inherent and trait impls, trait objects (`&dyn`/
  `&mut dyn` coercions, vtables over two concrete types, `&self` and
  `&mut self` dynamic dispatch, dyn local reassignment),
  `__format` with `{}`/`{:x}`/`{:X}`/`{:b}`/`{:o}`, escaped
  braces, signed/unsigned/narrow/wide values and `str`/`bool` display, and
  `__syscall6`, exiting 42 only when its self-checks pass. The
  on-Rustix sample also declares a module and an external module, imports from
  them with `use`, calls a generic `identity<T>`, defines and bounds a trait
  with a default method and associated function, uses an aggregate `const`
  struct and `const` array with an array pattern, and dispatches a
  `&dyn Measured` trait object. The smoke also compiles
  `crates/rustz/samples/bounds.rs`, which performs a dynamically indexed
  out-of-bounds array access; init spawns it and requires wait status 134
  (128 + 6, `#UD` from the runtime bounds check), and the workflow asserts the
  sample's success marker never appears. Finally, init writes
  `crates/rustz/samples/on_rustix.rs` to `/rustz/input.rs`, runs the
  Rustix-targeted `rustz` binary on Rustix to compile it to `/rustz/output`,
  makes the output executable, and spawns it; the produced program prints
  `rustz on rustix: compiled on rustix` and exits 42. Init then runs the same
  compiler on an invalid source and requires exit status 1 with the rendered
  diagnostic on stderr.
  The smoke requires the serial markers `rustz: hello from ring 3`,
  `rustz: static mut str ok`, `rustz: structs ok`, `rustz: match ok`,
  `rustz: enum str ok`, `rustz: struct abi ok`,
  `rustz: nested patterns and if let ok`, `rustz: array str ok`,
  `rustz: arrays ok`, `rustz: refs and slices ok`, `rustz: number=12345`,
  `rustz: negative=-42`, `rustz: min=-9223372036854775808`, `rustz: zero=0`,
  `rustz: loops and formatting ok`, `rustz: modules ok`,
  `rustz: generics ok`, `rustz: external module ok`,
  `rustz: aggregate consts and array patterns ok`,
  `rustz: traits and methods ok`,
  `rustz: Self, defaults, and associated functions ok`,
  `rustz: format=-42 hex=ff upper=FF bin=101 oct=10 bool=true text=ok`,
  `rustz: narrow=ff wide=ffffffffffffffff braces={} ok`,
  `rustz: format intrinsic ok`, `rustz: generic impls ok`,
  `rustz: trait objects ok`, `rustz: subset checks passed`,
  `rustix-init: rustz-compiled sample spawned, waited, and exited 42`,
  `rustix-init: rustz bounds-check sample trapped with status 134`,
  `/rustz/input.rs -> /rustz/output`,
  `rustz on rustix: compiled on rustix`,
  `rustz on rustix: format=42 hex=ff`,
  `rustix-init: rustz compiled and ran a program on rustix (exit 42)`,
  `error: expected \`i64\`, found \`bool\``, ` --> /rustz/bad.rs:2:17`,
  `rustix-init: rustz rejected an invalid program on rustix (exit 1)`, and the
  Ring 3 init marker. Observed passing on 2026-12-22 (milestone 0) and
  2026-12-25 (milestones 1–17).

Measured on 2026-12-25 on the development x86_64 macOS host with the debug
build of the `hosted` driver: compiling `samples/ring3.rs` averages ~16.4 ms per
run and produces a 41,016-byte ELF. For reference (not an apples-to-apples
comparison: different feature sets), the rustc-built `rustix-hello.elf` payload
is 42,256 bytes.

## Self-hosting direction

The compiler core is `no_std` + `alloc` and uses only `core`/`alloc`
(`BTreeMap`, `String`, `Vec`) so it can run on Rustix once the subset and
runtime support exist. Progress and remaining steps:

- **Milestone 0 (done 2026-12-22):** lexer/parser/checker/x86-64 codegen/ELF
  writer compile a `i64`-only subset to a Rustix ELF that runs in QEMU.
- **Milestone 1 (done 2026-12-25):** full fixed-width integer family with
  literal inference and casts, `loop`/`break`/`continue`, `else if`,
  `const`/`static`/`static mut` with compile-time evaluation, and a real
  read/write ELF data segment.
- **Milestone 2 (done 2026-12-25):** struct definitions, struct literals,
  field access and assignment (including nested structs), whole-struct copies,
  struct frame-slot layout, and duplicate/unknown/missing-field and recursive-
  type validation.
- **Milestone 3 (done 2026-12-25):** enum definitions with unit and payload
  variants, `Enum::Variant(...)` construction, `match` expressions with
  enum/bool/integer literal patterns, payload bindings, wildcards and block
  arms, exhaustiveness checking, enum parameters/returns up to six words, and
  the concrete prelude `Option`/`Result` enums.
- **Milestone 4 (done 2026-12-25):** struct parameters and returns using the
  six-word register convention (all structs bounded to six words), nested
  patterns (including literal patterns inside enum payloads), struct patterns,
  bare binding patterns, `if let`/`else if let`, recursive matrix
  exhaustiveness checking, struct-valued match results, and field shorthand in
  struct literals.
- **Milestone 5 (done 2026-12-25):** fixed-size arrays `[T; N]` bounded to six
  words, array and repeat literals, `usize` indexing reads/writes with
  field/nested composition, runtime bounds checks that trap with `#UD` (kernel
  exit status 134), array parameters/returns, arrays in structs/enums, and
  array binding in `match`/`if let`.
- **Milestone 6 (done 2026-12-25):** the command-line driver moved into the
  no_std compiler core (`cli.rs` over a `DriverIo` trait); the hosted `driver.rs`
  is a thin `std::fs` shim; `rustix_main.rs` + `rustix_allocator.rs` +
  `linker.ld` build a no_std `rustz.elf` using the versioned `int 0x80` ABI
  (`open`/`read`/`write`/`close` through `rustix_user`). The kernel build
  compiles it, init installs it as `/usr/bin/rustz`, and `just rustz-smoke`
  proves rustz running on Rustix compiles a source file from RWFS into a
  working ELF that runs on Rustix (exit 42), and rejects an invalid program
  with exit 1 and a rendered diagnostic.
- **Milestone 7 (done 2026-12-25):** shared and mutable references (`&T`,
  `&mut T`, `&`/`&mut`/`*`), `&str`-as-`str` typing, references to locals,
  statics, struct fields, and array elements; slices (`&[T]`, `&mut [T]`) with
  runtime length, slicing from arrays, indexing with runtime bounds checks,
  `.len()` on arrays/slices/`str`, and restrictions confining references and
  slices to locals and parameters.
- **Milestone 8 (done 2026-12-25):** `while let` with nested patterns, `for`
  loops over exclusive/inclusive integer ranges with type inference, `break`/
  `continue`, and `_` discard; `__write_byte` builtin; prelude `write_i64` and
  `print_i64` decimal formatting (positive, negative, zero, `i64::MIN`).
- **Milestone 9 (done 2026-12-25):** inline modules (`mod name { ... }`),
  `pub` visibility for modules/types/functions/items/struct fields, private
  defaults with ancestor/descendant access rules, `use` imports with `as`
  aliases and `crate::`/`self::`/`super::` prefixes, qualified paths in types,
  expressions, struct literals, enum constructors, and patterns, per-module
  function/item canonical keys and codegen labels, module-scoped
  constants/statics, and prelude visibility inside modules.
- **Milestone 10 (done 2026-12-25):** generic functions, structs, and enums
  with type parameter lists (`<T, U>`), generic type arguments in type
  positions (including nested `>>`), type-parameter inference from arguments
  and expected result types, generic struct literal/enum constructor
  inference, on-demand monomorphization with cached concrete instances
  (`identity<i64>`, `Pair<i64, bool>`), per-instance signatures and codegen
  labels, recursive-instantiation detection, and a 256-instance limit.
- **Milestone 11 (done 2026-12-25):** multi-file modules (`mod name;` and
  `pub mod name;`) resolved as `<base>/<module segments>.rs`, recursive
  loading of nested external modules, `compile_with_loader`, file-tagged spans
  and per-file diagnostic rendering in both hosted and Rustix drivers, and
  external module samples in both the host-compiled `ring3.rs` and the
  on-Rustix compile (`helpers.rs` with a nested inline module).
- **Milestone 12 (done 2026-12-25):** aggregate `const`/`static`/`static mut`
  items for structs, enums, and arrays (including embedded `str` values and
  nested aggregates), extended constant evaluation (struct/enum/array literals,
  repeat literals, field access, indexing, `.len()`), rodata/data emission of
  flattened constant words with enum padding, read/write place support for
  aggregate statics, and array patterns `[p1, p2]` with nested patterns
  and recursive exhaustiveness checking.
- **Milestone 13 (done 2026-12-25):** traits (`trait` definitions with
  `self`/`&self`/`&mut self` receivers), trait and inherent `impl` blocks,
  method call syntax with static dispatch, auto-borrow and auto-deref of
  receivers, auto-deref field access through references, trait bounds on
  generic functions (`<T: Trait>`, multiple bounds), `use`/path resolution for
  traits, and `Trait::method` synthetic function lowering.
- **Milestone 14 (done 2026-12-25):** the `__format` general formatting
  intrinsic with compile-time format-string parsing (`format.rs`), validation
  of placeholder count/specifiers/argument types, runtime rendering through
  allocation-free prelude helpers (`write_str`, `write_bool`, `write_u64_base`,
  `write_u64`, `write_i64`, radix wrappers), width-correct signed radix
  formatting, escaped braces, and left-to-right argument evaluation before
  output.
- **Milestone 15 (done 2026-12-25):** `Self` type resolution in trait/impl
  signatures, default method bodies, local annotations, `Self { ... }` struct
  literals, and `Self::function()`/`Self::Variant` paths; default trait method
  bodies materialized per impl when not overridden; associated functions
  (receiver-less trait/impl methods) with `Type::function(...)` call resolution
  and generic-bound dispatch; plus validation of trait method signatures with
  `Self` deferred to concrete impls.
- **Milestone 16 (done 2026-12-25):** generic `impl` blocks for inherent and
  trait implementations (`impl<T, U> Pair<T, U>`, `impl<T: Score> Score for
  Pair<T, T>`), on-demand monomorphization of generic impl methods and
  associated functions keyed by concrete target, template target matching,
  trait-bound checking through generic trait impls, and expected-type inference
  for associated functions on generic type templates.
- **Milestone 17 (done 2026-12-27):** trait objects and dynamic dispatch —
  `&dyn Trait`/`&mut dyn Trait` two-word fat pointers with interned trait keys,
  object-safety validation, expected-type coercions from concrete references
  (including through generic trait impls), per-`(trait, concrete type)`
  read-only vtables emitted in the text segment's rodata tail, and
  `ExprKind::DynCall` indirect dispatch through the vtable.
- Still open: lifetime parameters on structs/enums/traits/impls and
  aggregate reference storage, full variance/subtyping (distinct named
  regions never unify), generic traits, associated
  types/constants, struct/enum type-parameter bounds, turbofish,
  `pub use`/grouped/glob imports, slice/rest patterns, `str` matching, heap
  allocation/`String`, trait objects in aggregates, and buffer formatting.
- Reach a self-compile milestone: rustz running on Rustix compiles
  `crates/rustz` into a working Rustix binary that runs in QEMU and reproduces
  its own output.

Beyond self-hosting, the project's stated long-term goal is for rustz to
become a drop-in, full replacement for `rustc`: fast builds of arbitrary Rust
projects on Rustix and on macOS, Windows, and Linux hosts. The staged
milestones for that program (borrow checking, heap/owned types, the remaining
trait system, macros, unsafe/FFI, self-host, the Rustix tree, a
rustc-compatible driver surface, `core`/`alloc`/`std` coverage, non-x86_64 and
non-Rustix targets, performance, and an ecosystem gate) live in
[docs/roadmap/README.md](../roadmap/README.md) under "Rustc-replacement
track"; RC-1 has four increments so far — lexical borrow checking,
provenance-based reference returns, lifetime parameters with elision and
call-site region binding, and method lifetimes plus slice/dyn returns with
meet-based region binding — covered by host tests and
`just rustz-smoke` on 2026-12-28 — the rest is unvalidated.

Current status is milestone 17: rustz runs natively on Rustix, reads source
and external module files and writes ELF output through the versioned syscall
ABI, and compiles a strongly typed, module-organized, generic subset program
with structs, enums, traits (including default methods, `Self`, associated
functions, and `&dyn`/`&mut dyn` trait objects with vtable dispatch), generic
impl blocks, `match`, array patterns, `if let`/
`while let`, `for`, fixed-size arrays, aggregate constants and statics,
references and slices, integer formatting through `__format`, and raw syscalls
into a Rustix ELF that the kernel loads and runs in Ring 3. It is not yet
self-hosting, has no optimizer, and cannot compile `crates/rustz` itself.

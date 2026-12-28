# Rustix agent instructions

These instructions apply to every coding agent working in this repository. Read this file before changing code. For the architecture and detailed subsystem contracts, use the linked documents under `docs/`; this file summarizes the rules agents must preserve.

## Project mission

Rustix is an experimental 64-bit, Unix-like operating system with its own Rust kernel. Limine is the external boot protocol/loader only. Do not describe Limine, a host shell, or a userspace project as the Rustix kernel.

The kernel is `no_std` and targets `x86_64-unknown-none`. Rust is the implementation language for kernel and OS components. The repository currently uses a Python standard-library script only to assemble and smoke-test the boot image; it does not replace kernel or OS functionality.

Unix-like behavior is a long-term design goal, not a claim of POSIX compatibility. Make unsupported behavior explicit rather than approximating it silently.

## Current project status — read before planning

The source contains:

- A Limine-based x86_64 kernel entry, linker layout, serial diagnostics, and boot-memory reporting.
- Separate allocation-free `no_std` `crabshell` parser and `rustix-user` early runtime crates, plus a kernel-mode COM1 shell frontend. `rustix-user` wraps ABI-version, write, wait, exit, descriptor, and bounded anonymous-map calls; it is not yet a general userspace runtime.
- A volatile, fixed-capacity RAM filesystem used by the shell.
- A validated, fixed-capacity boot memory-map snapshot, CPUID/address-width reporting, read-only CR0 caching-mode reporting, and gated read-only EFER.NXE/IA32_PAT/MTRR reporting.
- A fixed-capacity physical frame allocator retained in `BootInfo`; Crabshell's `meminfo` command reports counts. `src/paging.rs` provides a bounded candidate-root builder with transactional owned-page mappings, and the default path clones and activates the inherited hierarchy while hardening kernel-image HHDM aliases and retaining page-table tokens. The global heap starts with a 256 KiB BSS arena and has a bounded frame-backed extension of up to 1 MiB in a reserved virtual range.
- Pure 4 KiB mapping-range validation, leaf-PTE bit encoding, PAT layout parsing, and host-tested MTRR/PAT policy in `src/paging.rs`; these helpers check alignment, address widths, canonical virtual ranges, W^X, NXE input, PAT indices, captured-register validity, MTRR overlap rules, and Intel SDM Table 11-7 effective types under normal caching. Discontinuous variable-MTRR masks are explicitly unsupported. A pure selector chooses a PAT index only when its effective type remains uniform across all MTRR boundaries in an aligned physical range, and range-bound selected attributes can encode 4 KiB leaves. The bounded candidate builder stores its unique mutable table-memory backend borrow, uses allocator-issued `Frame` tokens for table pages and leaf mappings, restricts walks to owned tables, and rolls back failures. Active candidates reject mutation and release. Boot captures CR0 caching mode, EFER.NXE, `IA32_PAT`, and a bounded MTRR snapshot read-only when supported, validates the captured state, and reports a diagnostic PA 0 resolution. QEMU checks the requested 256 KiB stack, active CR3 clone, kernel-image HHDM alias permissions/cache preservation, and heap allocation behavior; the old root and its leaf frames are not reclaimed.
- Bootstrap GDT/TSS/IDT setup, fatal kernel exception handlers for vectors 0–31, and a validated single-vCPU xAPIC/I/O APIC path with masked-first IRQ routes, EOI, spurious/unexpected-vector policy, and PIT-driven preemption. The scheduler supports cooperative waits/yields and timer preemption; `src/sync.rs` provides IRQ-save locks, and timer context switches preserve x87/SSE state with FXSAVE/FXRSTOR while AVX/XSAVE remains disabled. Double faults use an IST stack and page faults report CR2. OVMF validation covers timer/preemption, UART, and PS/2 IRQ delivery; opt-in QEMU tests cover fatal CPL0 #PF/#GP/#UD/#DE exceptions and Ring 3 #PF/#GP/#UD/#DE process exits. NMI, double fault, machine check, and all kernel-origin exceptions remain fatal; other user-exception vectors, SMP, and physical-hardware validation remain pending.

Important incomplete work:

- Milestone 0's local exit criteria were met on 2026-10-16: `just verify` passed from both the working tree and a clean detached worktree in WSL2 Ubuntu 24.04. The detached worktree had an empty `target` directory, so the run exercised fresh Limine download/host-tool compilation, formatting, 19 host tests, target check, optimized build, image creation, and the 20-second QEMU prompt smoke test. GitHub Actions run [#5](https://github.com/JustEthanCodes/rustix/actions/runs/42288095710) also passed `just verify` on the published `dev` commit `770f9c742dd07a00f6b53274ea05a1eca010d146` on 2026-11-06; it does not cover current uncommitted work.
- A separate interactive `just run` session exercised directory navigation and create/write/append/read/copy/move/list/remove operations; `cp` replaced an existing destination, `rmdir` rejected a nonempty directory and succeeded after its child was removed, and unsupported `memtest` was rejected as expected. Boot snapshot tests and QEMU boot-metadata reporting were exercised. Structural checks still cannot prove that a Limine-provided non-null pointer is mapped or readable; that remains a loader trust boundary.
- Milestone 2's local exit criteria were met on 2026-10-24 after final review and successful `just verify`, `just frame-smoke`, and `just fault-smoke` runs. The frame allocator specifies token ownership and preserves the token on failed deallocation; unique allocator-instance use is still caller-enforced. The active root is an allocator-owned clone of Limine's reachable hierarchy, with critical translations checked, kernel-image HHDM aliases set R/NX or RW/NX while PAT bits are preserved, and CR3 transitions flushing the current translations and global entries when PGE is enabled. QEMU exercised the PGE-clear CR3 reload path; the PGE-toggle path is statically reviewed but not exercised by this configuration. QEMU also exercised the 256 KiB requested stack, fixed BSS heap alignment/reuse/exhaustion, frame probes, and fatal page-fault/invalid-opcode paths. Host tests cover clone/table ownership, huge-page splitting, active-state guards, frame rollback, and heap behavior. Hosted CI passed on the published `dev` state on 2026-11-06; physical-hardware validation remains unobserved. The old root and inherited leaf frames are retained; there is no clean-room address-space policy, broad mapping policy, or frame reclamation. IRQ-safe locking exists, but allocation remains prohibited in interrupt context.
- Milestone 3's single-vCPU exit criteria were met locally on 2026-11-13: `just verify` passed with 130 host tests, target check/build, BIOS/OVMF boot, active mapping/TLB, IRQ-save lock state, non-yielding timer-preemption/FPU-preservation, cooperative wait, and UART/PS/2 input smokes. The kernel scheduler is single-vCPU and preemptive; SMP, persistent filesystem, and physical-hardware validation remain pending.
- Milestone 4's bounded single-vCPU scope is implemented and locally validated. `process::prepare_user_program` provides reusable static-ELF/root/guard/stack preparation, bounded to 16 initial stack pages, with retryable ownership cleanup; default-boot init and syscall-spawned/replaced processes use it. The kernel supports generation-safe process slots, reusable TSS entry stacks, nested child-originated spawn, append-only `exec` (syscall 11), and controlled userspace launch during normal boot. The runtime remains cooperative, IF-disabled, single-vCPU, and limited to four concurrent processes; general scheduling, curated kernel mappings, SMP, and physical-hardware validation remain future work. The malformed syscall-return regression is covered by `just user-fault-smoke` (status 141, wait/reap, root teardown, kernel survival). `just verify` passed on 2026-11-24 with 195 kernel host tests, target check/build, boot and scheduler/input smokes, process lifecycle coverage, and CPL3/CPL0 fault coverage. Mid-PTE-write injection is unsupported by the current infallible backend write contract.
- Milestones 5a/5b's bounded storage scope met their local QEMU exit criteria (2026-12-01/2026-12-04): MCFG/ECAM PCI discovery, a QEMU-only transitional virtio-blk path with bounded DMA, deterministic read-only ROFS v1, and a persistent RWFS exposed only through shell `pfs` commands on the dedicated QEMU disk. RWFS persistence is validated across cold QEMU process restarts/remounts only — not in-guest ACPI reboot, physical-media power loss, or syscall/VFS integration; inode/extent reclamation remains future work. Hosted CI runs the same smoke set as `just verify` plus `frame-smoke`. See `docs/index.md` for the current dated status; when this summary and `docs/index.md` disagree, `docs/index.md` plus the roadmap are newer.
- Milestone 6a met its local exit criteria on 2026-12-09: the separate `librustix` SDK crate and standalone `rustix-hello` sample build outside the kernel (`just sdk-build`) and run in QEMU through spawn-from-memory, spawn-by-path with argv/environment, executable search, and exec-by-path (`just process-smoke`, `just sdk-fs-smoke`, `just fd0-smoke`). ABI was then 1.3 at the M6a point (`chdir`/`getcwd`/`mkdir`, argv launch); accounts/login, userspace shell, tools, configurable `PATH`, and blocking TTY reads were M6b work. M6b's bounded scope is implemented locally through step 13 on 2026-12-14 (steps 1–13 in `docs/roadmap/README.md`) and validated by `just verify-parallel` (fmt, host tests, target check, all 18 QEMU smokes) plus `just image-budget` on that date: accounts/PBKDF2/login/`sudo`/`userctl`, RWFS-default shell flip, userspace shell + ~40 utilities through ABI 1.11, root-only `power_control`, audit/ramfs/login-delay integration tests, quoting/history, bounded pipes/`kill`/`try_wait`, process groups, spawn-time fd remapping, shell pipelines/redirection, and foreground Ctrl+C routing; execute-bit launch checks, `/home/Public` sticky provisioning, and `/etc`/`/usr` write restrictions are in. TTY/PTY plus blocking TTY reads, signal handlers/masks, a dedicated QEMU smoke for pipelines/Ctrl+C, recovery media (M11), `.app` installation (M12), and physical-hardware validation remain deferred or open. Storage-default decision for M6 (2026-12-09): persistent RWFS becomes the default root filesystem for shell/syscall paths; volatile RamFs is retained as an optional backend behind an explicit planned `ramfs` command (plus volatile `/tmp`/`/run` mounts later and a banner-labelled no-volume fallback), not deleted and not the silent default; the transitional kernel-shell `pfs` namespace is removed in that same M6 flip, not kept as an alias.

Never advance status or check off a roadmap item merely because source code or an interface exists. Update `docs/roadmap/README.md` only to reflect implementation and validation actually achieved.
- **Rustz (milestones 0–17 locally validated 2026-12-22, 2026-12-25, and 2026-12-27):** `crates/rustz` is a from-scratch compiler for a documented Rust subset. It lexes/parses/type-checks source, encodes x86-64 machine code with its own encoder, and writes static Rustix ELF64 executables with its own ELF writer (no rustc/LLVM/assembler/linker for the target). The core is `no_std` + `alloc`; the command-line driver (`cli.rs`) is no_std too, the `hosted` feature only adds a `std::fs` shim (`driver.rs`), and `rustix_main.rs` + `rustix_allocator.rs` build a no_std `rustz.elf` that runs on Rustix through the versioned `int 0x80` syscall ABI (`open`/`read`/`write`/`close` via `rustix-user`). Milestones 1–5 add typed integers, loops, `const`/`static`/`static mut`, structs, enums/`match`, `if let`, nested patterns, fixed-size arrays with bounds checks, and a read/write ELF data segment. Milestone 6 runs rustz on Rustix in QEMU: init installs `/usr/bin/rustz`, writes a sample source to RWFS, runs rustz to compile it, executes the produced ELF (exit 42), and verifies a compile error exits 1 with a diagnostic. Milestone 7 adds references (`&T`/`&mut T`, `&`/`&mut`/`*`) and slices (`&[T]`/`&mut [T]`, `.len()`, slice indexing with runtime bounds checks), confined to locals and function parameters. Milestone 8 adds `while let`, `for` over integer ranges (`..`, `..=`) with `break`/`continue`, `__write_byte`, and prelude `write_i64`/`print_i64` decimal formatting. Milestone 9 adds inline `mod` blocks, `pub` visibility (modules/types/functions/items/struct fields), `use` imports with `as` aliases and `crate::`/`self::`/`super::` prefixes, qualified paths everywhere, private-by-default access rules, and per-module canonical labels in codegen. Milestone 10 adds generic functions, structs, and enums with type parameter lists, generic type arguments in type positions, argument/expected-type inference, and on-demand monomorphization with cached concrete instances. Milestone 11 adds multi-file `mod name;`/`pub mod name;` modules resolved as `<base>/<module segments>.rs`, recursive loading of nested external modules, `compile_with_loader`, and file-tagged spans so diagnostics render against the correct source file. Milestone 12 adds aggregate `const`/`static`/`static mut` items (structs, enums, arrays, embedded `str`), aggregate constant evaluation (literals, field access, indexing, `.len()`), and array patterns (`[a, b]`) with nested patterns and recursive exhaustiveness checking. Milestone 13 adds traits (`trait` definitions with `self`/`&self`/`&mut self` receivers), trait and inherent `impl` blocks, statically dispatched method calls with auto-borrow/auto-deref receivers and field auto-deref, trait bounds on generic functions, and `use`/path resolution for traits. Milestone 14 adds the `__format(fd, "fmt", args...)` intrinsic with compile-time format-string parsing/validation (`{}`, `{:x}`, `{:X}`, `{:b}`, `{:o}`, escaped braces) and allocation-free prelude rendering helpers called from codegen. Milestone 15 adds `Self` type resolution (signatures, bodies, `Self { ... }`, `Self::function()`/`Self::Variant`), default trait method bodies materialized per impl, and associated functions (receiver-less trait/impl methods) with `Type::function(...)` resolution. Milestone 16 adds generic `impl` blocks for inherent and trait implementations (`impl<T, U> Pair<T, U>`, `impl<T: Score> Score for Pair<T, T>`), on-demand method/associated-function instantiation, trait-bound checking through generic trait impls, and expected-type inference for associated functions on generic type templates. Milestone 17 adds trait objects and dynamic dispatch: `&dyn Trait`/`&mut dyn Trait` two-word fat pointers with object-safety validation, expected-type coercions from concrete references (including through generic trait impls), per-`(trait, concrete type)` read-only vtables, and indirect `ExprKind::DynCall` dispatch. `just rustz-smoke` passed on 2026-12-27 (and previously 2026-12-25) including the bounds-trap sample (status 134) and the `rustz: trait objects ok` marker. It is a subset compiler, not Rust-compatible, and not yet self-hosting; see `docs/architecture/rustz.md`.

## Source-of-truth documents

Consult the relevant documentation before modifying a subsystem:

- [`docs/index.md`](docs/index.md) — documentation entry point and current status.
- [`docs/roadmap/README.md`](docs/roadmap/README.md) — milestone sequencing and exit criteria.
- [`docs/architecture/overview.md`](docs/architecture/overview.md) — current architecture and intended layers.
- [`docs/architecture/boot.md`](docs/architecture/boot.md) — Limine requests, boot snapshot, and trust boundary.
- [`docs/architecture/memory.md`](docs/architecture/memory.md) — memory ownership, frame allocator, and paging direction.
- [`docs/architecture/crabshell.md`](docs/architecture/crabshell.md) — parser/kernel boundary and shell/VFS contract.
- [`docs/architecture/drivers.md`](docs/architecture/drivers.md) — current driver scope and limitations.
- [`docs/security.md`](docs/security.md) — unsafe boundaries and security policy.
- [`docs/development/building.md`](docs/development/building.md) and [`docs/development/testing.md`](docs/development/testing.md) — supported commands and validation expectations.

When code and documentation disagree, inspect the implementation, resolve the discrepancy deliberately, and update the relevant documentation in the same change.

## Repository map

- `src/main.rs` — freestanding entry, boot snapshot acquisition, panic path, and shell handoff.
- `src/boot.rs` — mutable Limine requests, structural response/range validation, owned `BootInfo`, and boot diagnostics.
- `src/memory.rs` — allocation-free memory-map, address-width, canonical-address, Limine HHDM-range, and linker-defined kernel segment validation.
- `src/frame.rs` — bounded physical-frame allocator core; it only uses validated `Usable` ranges, reserves the first MiB, and has fixed range metadata.
- `src/paging.rs` — checked mapping/cache policy, inherited page-table walking, and a bounded candidate-root builder. The default boot path activates a cloned hierarchy and retains its owned table tokens; the HHDM backend accesses only complete allocator-owned `Usable` frames after checked address derivation.
- `src/shell.rs` — kernel-side Crabshell executor using UART IRQ input and cooperative event waits when the runtime is available; polling remains fallback. Ordinary shell paths run on persistent RWFS when mounted (RamFs behind the explicit `ramfs` namespace and as labelled fallback; transitional `pfs` removed).
- `src/vfs.rs` — fixed-capacity volatile RAM filesystem and host-side tests.
- `src/acpi.rs`, `src/pci.rs` — bounded ACPI RSDP/SDT/MADT/MCFG/FADT parsing and static PCI header inventory from validated ECAM reads. PCI discovery is not device authorization.
- `src/block.rs`, `src/dma.rs`, `src/rofs.rs`, `src/rwfs.rs` — block geometry/request contracts, identity-DMA ownership, the read-only ROFS v1 image format, and the bounded persistent RWFS checkpoint filesystem (not integrated with the generic VFS; exposed through validated syscalls).
- `src/storage.rs` — bounded `DiskManager` owning up to `MAX_MANAGED_DISKS` QEMU transitional virtio-blk devices (whole-disk only, no partitions), their RWFS volumes, mount table, and PCI-ordered `diskN` reporting; process-lifetime instance lives in the `PERSISTENT_FILESYSTEM` static, not the boot stack.
- `src/elf.rs`, `src/syscall.rs`, `src/process.rs` — static ELF validation/loading, v1 syscall ABI decoding and bounded user copies, and transactional process address-space/program preparation.
- `src/permissions.rs`, `src/random.rs`, `src/power.rs`, `src/irq.rs` — shared credential/mode policy for RWFS, the fail-closed ChaCha20 CSPRNG, flush-before-power ordering, and the IRQ vector allocator.
- `src/arch/x86_64/virtio_blk.rs`, `rtc.rs`, `random.rs`, `power.rs`, `context.rs` — QEMU transitional virtio-blk driver, CMOS RTC reads, RDSEED entropy input, ACPI power writes, and thread context/FX state.
- `crates/crabshell/` — separate `no_std` parser crate. It has no terminal, filesystem, or kernel dependencies.
- `crates/rustix-user/` — separate `no_std` v1 syscall-wrapper crate for x86_64; it does not depend on kernel internals and is not yet a complete application runtime.
- `crates/librustix/` — separate `no_std` Milestone 6 SDK crate layered on `rustix-user` with a curated application-facing surface (checked entry, console print macros, exit/spawn/exec/wait, panic, allocator). It exposes only implemented kernel services; filesystem launch/open/read (ABI v1.2 onward, including `account_info` at ABI 1.9 and the ABI 1.10 utility set: rename/chmod/getpid/get_credentials/metadata/clock_time/list_processes/sleep/list_directory_from, plus SDK `time`/`parse`/`hash`/`mem` modules and a paged tree walker) are implemented — see `docs/architecture/syscall-abi.md`.
- `crates/rustix-hello/` — standalone `librustix` sample application with its own linker script; builds outside the kernel via `just sdk-build` (explicit `RUSTFLAGS` overriding the kernel-only root cargo config) and is also compiled by `build.rs` as the QEMU process-smoke SDK payload.
- `crates/rustix-init/` — shared static Ring 3 init/child/spawner/exec-probe payload source, compiled directly by `build.rs` (no Cargo manifest of its own).
- `crates/rustix-login/`, `crates/rustix-userctl/`, `crates/rustix-shell/` — M6b system programs (kernel-mediated login, account administration, userspace shell with only `cd`/`pwd`/`write`/`append`/`help`/`clear`/`exit` builtins), built as payloads by `build.rs` and installed by init into `/usr/bin`.
- `crates/rustix-{cat,ls,mkdir,touch,cp,mv,rm,rmdir,echo,shutdown,reboot,sudo}/` — standalone M6b command utilities (one small `librustix` app crate each, own linker script copy), built by the `build.rs` payload loop, embedded in init, and installed idempotently (byte-compare skip) into `/usr/bin` for shell `PATH` launch. `shutdown`/`reboot` front the root-only `power_control` syscall (32); `sudo` fronts password-verified `sudo_exec`.
- `crates/rustix-{editt,head,tail,wc,grep,find,du,stat,chmod,cksum,sha256sum,base64,env,printenv,whoami,id,date,uname,ps,kill,test,sleep,true,false,pwd}/` — standalone ABI 1.10 command utilities (same one-crate-per-tool pattern; `test` also installs as `/usr/bin/[`). `editt` is the nano-style full-screen editor. Embedding growth raised the image budgets (`MAX_ELF_LOAD_PAGES` 512, `MAX_PROCESS_MAPPINGS` 512, `RWFS_MAX_INODES` 128); init's install table lives in an `#[inline(never)]` helper because the boot init stack is only a few pages.
- `crates/rustix-diskutil/` — standalone ABI 1.12 disk utility (`list`/`info`/`mount`/`format <disk> rwfs --yes`) over the `librustix::disk` wrappers, built by the `build.rs` payload loop and installed by init into `/usr/bin`; kernel authorization and mounted-disk rejection remain authoritative over its CLI checks.
- `crates/rustz/` — from-scratch compiler for a documented Rust subset (`no_std` core + optional `hosted` CLI): lexer, parser, checker, x86-64 instruction encoder, code generator, and static ELF64 writer. Its compiled sample (`samples/ring3.rs`) is embedded in the opt-in `probe-rustz` init and run in Ring 3 by `just rustz-smoke`; see `docs/architecture/rustz.md`.
- `src/arch/x86_64/serial.rs` — COM1 output/polling plus bounded IRQ RX queue.
- `src/arch/x86_64/interrupts.rs` — bootstrap GDT/TSS/IDT, exception and device IRQ stubs/dispatch, fatal kernel diagnostics, and the opt-in CPL3 process-exit path.
- `src/arch/x86_64/cpu.rs` — CPUID identification and selected feature reporting.
- `src/arch/x86_64/keyboard.rs` — bounded IRQ and polling access to raw PS/2 scancodes.
- `src/arch/x86_64/apic.rs` — validated single-vCPU xAPIC/I/O APIC setup and PIT timer routing.
- `src/input.rs` — bounded SPSC UART/keyboard queues and IRQ-to-scheduler pending-event state.
- `src/kernel_threads.rs`, `src/scheduler.rs`, and `src/time.rs` — single-vCPU context runtime with PIT preemption, host-testable scheduling policy, and monotonic tick arithmetic.
- `src/sync.rs` — IRQ-save spin locks that restore the prior local interrupt state; SMP policy remains separate.
- `src/arch/x86_64/io.rs` — narrow port-I/O wrappers.
- `linker.ld`, `.cargo/config.toml`, `rust-toolchain.toml` — target, linker, and toolchain configuration.
- `limine.conf`, `scripts/boot.py` — boot configuration and pinned image/emulator workflow.
- `justfile`, `Makefile` — supported development commands (`just` is canonical; the Makefile mirrors it and must stay in parity).
- `.github/workflows/ci.yml`, `.github/workflows/codeql.yml`, `.rwx/ci.yml` — CI validation workflows (GitHub Actions plus the RWX mirror and CodeQL).

## Engineering rules

### Keep changes incremental and coherent

1. Inspect the relevant source, tests, docs, and call sites before editing.
2. State assumptions, invariants, and failure behavior for new kernel interfaces.
3. Prefer small vertical slices that compile and can be tested over broad scaffolding or placeholder APIs.
4. Update tests and documentation alongside behavior changes.
5. Do not change unrelated code, rename files gratuitously, add speculative features, or rewrite project history.
6. Do not commit or create branches unless the user explicitly asks.
7. Never leave unfinished work or known limitations in the tree unless they are explicitly planned to be fixed later — every documented limitation must map to a tracked roadmap item or planned follow-up, and work-in-progress must not be presented as complete.

### Rust and dependency policy

- Preserve the kernel's `no_std`/freestanding constraints. Do not introduce `std` into kernel code.
- Prefer `core` and existing in-tree abstractions. Do not add third-party Rust dependencies without a concrete need and compatibility/security review.
- Keep the Crabshell parser independent of kernel I/O and VFS implementation. Kernel execution belongs in `src/shell.rs` or an appropriate kernel service.
- Do not add allocation-dependent APIs before a real heap exists. Fixed-capacity structures must document their limits and exhaustion behavior.
- Respect the workspace structure and the host-testable `rustix-kernel` library versus freestanding `rustix` binary boundary.

### Unsafe and hardware code

Unsafe code is expected only at explicit hardware, boot-protocol, assembly, or raw-memory boundaries. Keep each unsafe block narrow and document the invariant that makes it sound. Do not add broad `unsafe impl`, mutable global references, unchecked pointer arithmetic, or unreviewed inline/global assembly.

Before changing boot or memory code, account for these facts:

- Limine fills response pointers before `_start`; the request records must remain writable in the ELF image.
- Rustix validates nullness, alignment, counts, arithmetic, and physical ranges, but cannot prove that a non-null bootloader pointer is readable.
- Physical ranges are half-open `[start, end)` and must use checked arithmetic.
- Only regions classified `Usable` may enter the frame allocator. ACPI, bootloader-reclaimable, framebuffer, reserved, unknown, and other types are not free frames.
- A `Frame` is a physical address, not a dereferenceable pointer. HHDM access is allowed only through checked full-frame token-based paths that rely on the documented Limine contract; never access arbitrary physical addresses. Do not change CR3 until a complete, reviewed transition mapping policy and ownership proof exist.
- The default boot path activates an allocator-owned clone of Limine's reachable hierarchy (see `src/paging.rs`); the inherited root itself is retained untouched. Do not casually replace or mutate either root outside the reviewed candidate-builder transitions: preserve the executing kernel, boot stack, `BootInfo`, request/response data, exception stacks, and mappings needed to continue execution.
- Kernel-origin exceptions, NMI, double fault, and machine check remain fatal. Only the opt-in synchronous process probe routes other CPL3 exceptions through process teardown; do not treat this diagnostic handler as general recovery. The single-vCPU APIC path enables only configured, registered routes after IRQ dispatch/EOI setup and tests. Do not broaden IRQ use or add preemption without a reviewed ownership, synchronization, and validation plan.
- The shell and VFS run in ring 0 and are not isolated or secure.

For hardware changes, document assumptions about CPU mode, selectors, stacks, page permissions, interrupt state, and failure handling. Avoid new architecture mechanisms that cannot be statically reviewed or validated.

### Shell and filesystem contract

- Crabshell is presently a kernel-mode serial shell, not a userspace program or a POSIX shell.
- Its parser is a separate `no_std`, allocation-free crate; retain that boundary.
- The RAM filesystem is volatile and bounded. Preserve explicit errors and test capacity, path, and mutation edge cases.
- Do not imply persistence beyond bounded RWFS (ordinary shell paths and syscalls when a volume is mounted; `ramfs` namespace contents are volatile), or links and shell features that do not exist. RWFS permissions/sticky semantics are enforced by RWFS itself; the RAM shell filesystem has none.
- Update the parser tests and `docs/architecture/crabshell.md` when adding or changing commands.

## Validation workflow

Run the narrowest relevant checks first, then broaden them. From the repository root, the supported commands are:

```sh
just fmt
just test
just check
just build
just image
just smoke
just input-smoke
just process-smoke
just user-fault-smoke
just verify
```

`just test` runs host-side library tests, including ACPI, scheduler, input-queue, paging, frame allocator, heap, VFS, and Crabshell coverage. `just check` checks `x86_64-unknown-none`; `just build` links the optimized ELF. `just verify` includes formatting, host tests, target check, pinned Limine image creation, BIOS/OVMF boot, active-map, cooperative-thread, UART/PS/2 input, fatal kernel #PF/#GP/#UD/#DE, Ring 3 process, and CPL3 #PF/#GP/#UD/#DE QEMU smokes. `just process-smoke` checks syscall write/EFAULT, blocking child wait (a running represented child blocks; `ENOTSUP` is only for pids outside the bounded task set), exit, kernel wait/reap, and teardown; `just user-fault-smoke` checks CPL3 exception termination and teardown. Image/boot checks need Python, `xorriso`, QEMU, OVMF, the Rust target, and network access for the first pinned Limine download; Linux/WSL also needs `cc` to build Limine's host utility.

For changes to `src/main.rs`, `src/boot.rs`, linker/request configuration, `src/arch/x86_64/`, `src/frame.rs`, or paging/heap code, the intended full validation is `just verify`. If the environment does not permit a check, report the exact blocker and leave the corresponding roadmap criterion pending.

Do not claim a check passed unless it was run and its successful result was observed. Editor diagnostics are useful but are not a substitute for `cargo test`, a target build, or QEMU. A target check is not a final link; a linked ELF is not proof of boot; a prompt smoke test is not proof of interactive shell behavior or physical-hardware correctness.

## Record durable knowledge (Entire Brain) — do not skip

This repository uses Entire Brain/Graph (see `.entire/agent-guide.md`, included at the end of this file). Retrieval (`entire brain brief`/`recall`, `entire graph query`) is only half the workflow; the other half is writing back what you learned. Before reporting work complete, record durable knowledge that the code and docs do not already state:

```sh
entire brain remember "<memory>" --path <category.subcategory.type> --json
```

- Categories are `architecture`, `constraints`, `preferences`, `project`, `workflow`. Supply `--path` explicitly (do not rely on auto-classification); each segment is lowercase letters, digits, and underscores only, e.g. `project.build.standalone_apps`, `project.storage.default_filesystem`, `workflow.entire_brain.remember`.
- Record: decisions and their rationale (including user decisions), rejected approaches, invariants that must stay true, gotchas and build/tool quirks you discovered, and validation limits or blockers a future agent would otherwise rediscover the hard way.
- Do not record: secrets or credentials, unverified speculation, transient status already stated in code/docs, or one memory per trivial edit. One concise memory per durable lesson is enough. Brain complements — never replaces — updating the relevant `docs/` and roadmap status in the same change.
- If the `entire` command is unavailable or the remember call fails, say so in your final report instead of silently skipping this step.

## Completion criteria for agent changes

Before reporting work complete:

- Ensure source, tests, docs, and call sites agree.
- Review unsafe and hardware assumptions, including error paths and capacity limits.
- Run appropriate formatting/tests/build/boot checks, or clearly state why they could not run.
- Record any durable decision, gotcha, or invariant learned this session with `entire brain remember` (see the section above), or confirm there was none worth recording.
- Report files changed, behavior delivered, validation actually observed, and remaining risks.
- Keep milestone status accurate. A subsystem is not complete just because it has code.

<!-- entire-agent:begin -->
Read .entire/agent-guide.md for this repository's workflow, source inspection, and verification guidance.
@.entire/agent-guide.md
<!-- entire-agent:end -->

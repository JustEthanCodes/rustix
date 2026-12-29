# Userspace development guide

This guide describes the current, deliberately small userspace path. Rustix can launch its bundled static ELF init and exercise syscall-driven child processes, and filesystem-backed launch exists (`spawn_path`/`exec_path` and their argv variants, current ABI 1.12), but it does not yet provide a user packaging format or a general-purpose process environment.

## Components and ownership

- `crates/rustix-user` is an `x86_64`-only `no_std` library. It provides typed syscall wrappers, the ABI version constant, process entry support, bounded console output and formatting helpers, panic reporting, and an optional allocator backed by Rustix anonymous mappings.
- `crates/librustix` is the Milestone 6 SDK crate: a separate `no_std` workspace crate, independent of kernel internals, that builds on `rustix-user` and exposes the documented application-facing surface (checked `run_app` entry, stdout/stderr formatting macros, exit/spawn/exec/wait, panic reporting, and the allocator re-export). It exposes only services implemented today; see the crate documentation for the startup contract and its explicit non-goals.
- `crates/rustix-hello` is the standalone SDK sample application. It depends only on `librustix` and is the reproducible outside-the-kernel build example (see below).
- `crates/rustz` is the from-scratch Rustix compiler for a documented Rust subset: it lexes, parses, type-checks, encodes x86-64 machine code, and writes static Rustix ELF64 executables directly (no rustc/LLVM/assembler/linker for the target). Its core and command-line driver (`cli.rs`) are `no_std` + `alloc`; the host CLI is only the `hosted` `std::fs` shim, and the Rustix-targeted binary (`rustix_main.rs`) runs on Rustix through the versioned `int 0x80` syscall ABI. See [Rustz](../architecture/rustz.md).
- `crates/rustix-init/src/main.rs` contains the bundled init and the diagnostic child/fault variants built from the same source.
- `crates/rustix-login`, `crates/rustix-userctl`, and `crates/rustix-shell` are the M6b system programs (kernel-mediated login, account administration, and the userspace shell). `crates/rustix-{cat,ls,mkdir,touch,cp,mv,rm,rmdir,echo}` are the standalone command utilities, joined at ABI 1.10 by `rustix-{editt,head,tail,wc,grep,find,du,stat,chmod,cksum,sha256sum,base64,env,printenv,whoami,id,date,uname,ps,kill,test,sleep,true,false,pwd,diskutil}` (the `test` image is also installed as `/usr/bin/[`, and `mv` now uses the kernel rename syscall); init embeds all of these payloads and installs them idempotently into `/usr/bin` on the default RWFS root (skipping the write when the on-disk file already matches, since RWFS append-only commits make byte-identical rewrites pure sector waste). The shell keeps only `cd`/`pwd`/`write`/`append`/`help`/`clear`/`exit` as builtins; `ls`/`cat`/`cp`/`mv`/`mkdir`/`touch`/`rm`/`rmdir`/`echo`/`sudo`/`shutdown`/`reboot` run as external `PATH` programs (`shutdown`/`reboot` are the root-only `power_control` syscall front-ends; administrators reach them through `sudo`). `meminfo` and `ramfs` report unavailable in the userspace shell (kernel-shell only).
- `build.rs` builds the runtime and static user ELF payloads for `x86_64-unknown-none`, then embeds the normal init image into the kernel build. These payloads are build artifacts under Cargo's output directory.
- `src/elf.rs` validates and loads the supported static ELF64 format, and `src/process.rs` prepares a private process root, image, guard page, and initial stack. The syscall dispatcher and ABI contract are documented in [Process runtime and syscall ABI](../architecture/syscall-abi.md).

The kernel owns process records, page tables, physical frames, and user-memory access. A user process may pass a virtual pointer to a syscall, but must not assume that the kernel trusts or directly dereferences it. Syscall wrappers reduce register-level calling mistakes; they do not replace kernel validation or turn arbitrary pointers into safe Rust references.

## What a userspace program can rely on today

The implemented ABI reports version `0x0001_000c` (1.12) with syscall 0. Syscall 50 remains the opt-in close-unmapped spawn variant added under reported ABI 1.11. Its current bounded syscall set includes:

- `write` to the initial console output streams, with short writes possible;
- `exit` and child `wait` with optional status copy-out;
- process-local console descriptor `close` and `dup`;
- zeroed read/write, non-executable anonymous mappings (`mmap` and bounded multi-page `mmap_region`) and exact unmapping;
- `spawn` from a user-provided static ELF image and non-returning `exec` replacement;
- ABI v1.2 filesystem calls on the default RWFS root: `open` (create/truncate/append), `read`, file `write`, and launch by path (`spawn_path`/`exec_path`), returning `-ENOTSUP` when no persistent volume is mounted; descriptor 0 reads serial terminal input nonblocking.
- Milestone 6b account and process-control calls: credential verification and account management, `sudo_exec`, `power_control`, pipes, `kill` (including process groups via a negative pid), `try_wait`, process groups (`set_process_group`/`get_process_group`), spawn-time descriptor remapping (`spawn_path_argv_remap`, syscall 48, which preserves unrelated inherited descriptors), explicit close-unmapped remapping (`spawn_path_argv_remap_close_unmapped`, syscall 50), and the `^C` poll (`terminal_ctrl_c_pending`) — the primitives behind the userspace shell's pipelines, redirection, and foreground Ctrl+C routing.
- ABI v1.12 disk-management calls: `disk_list`/`disk_info` (unprivileged, fixed 304-byte records) and root-only `disk_mount`/`disk_format` over the bounded QEMU virtio-blk device set; path-based file calls route across mounted RWFS volumes by longest-prefix canonical match.

The `librustix` SDK exposes the disk surface as `librustix::disk` (`DiskInfo`, `list`, `info`, `mount`, `format`, and the wire constants); `rustix-diskutil` (`/usr/bin/diskutil`) is the installed front-end with `list`/`info`/`mount`/`format <disk> rwfs --yes`. Its `--yes` gate and path checks are usability safeguards only — the kernel re-checks root credentials, the confirmation constant, mounted-disk state, and mountpoint validity on every call. Scope is QEMU transitional virtio-blk whole disks only: no partition table, no physical devices, bounded device/mount counts, no unmount (a mounted disk cannot be reformatted until reboot), and `format` is destructive and non-atomic on I/O failure.

The ABI guide is the source of truth for register arguments, stable negative error values, limits, pointer rules, and edge-case behavior. Do not infer support from a wrapper or constant alone: consult the call's implementation and tests. Command execution is available through spawn/exec and by-path launch (the userspace shell uses it for external commands); signals are bounded to `kill` (34) default termination with no handlers or masks. The ABI v1.2 filesystem calls (`open`, `read`, `spawn_path`, `exec_path`) are implemented against the default RWFS root (see [Process runtime and syscall ABI](../architecture/syscall-abi.md), `just sdk-fs-smoke`, and `just fd0-smoke`); without a mounted volume the file calls return `-ENOTSUP`, and descriptor 0 reads return currently queued serial bytes (`0` if none). Persistent RWFS is the default root filesystem for ordinary paths; volatile `RamFs` remains only as an optional explicit backend through the kernel-shell `ramfs` command namespace (and a clearly labelled no-volume fallback), so new applications must not assume RamFs semantics — 1 KiB file cap, loss on reboot — for default paths. Prefer the `librustix` SDK surface over raw `rustix-user` calls in new applications: it checks the ABI version at entry and maps errors to its own `Error` type, and it will grow file/process APIs only as the kernel implements them.

The runtime's supported execution model is constrained:

- x86_64 Ring 3, one CPU, cooperative process switching, and IF disabled while user code runs;
- at most four active process slots, including init;
- static, non-interpreted ELF64 images, bounded by the parser's segment/program-header/page limits;
- an initial stack of 1–16 zeroed pages with an unmapped guard;
- user mappings confined to the lower canonical half and constrained by permission metadata and W^X policy;
- process roots with private user mappings but shared supervisor-only upper-half mappings derived from Limine's hierarchy.

These constraints are not general-purpose userspace guarantees, a POSIX environment, or a complete security boundary. See [Security policy](../security.md) for the trust and isolation limits.

## Standalone SDK applications

The supported standalone build is the `rustix-hello` sample, driven by `just sdk-build` (mirrored by `make sdk-build`) from the repository root:

```sh
RUSTFLAGS="-Ccode-model=small -Crelocation-model=static -Ctarget-feature=-avx,-avx2,-avx512f -Clink-arg=-T$PWD/crates/rustix-hello/linker.ld -Clink-arg=--build-id=none -Clink-arg=--strip-debug" \
  cargo build --locked --release --target x86_64-unknown-none -p rustix-hello \
  --config 'profile.release.lto=false'
```

The artifact is `target/x86_64-unknown-none/release/rustix-hello`: a static, non-interpreted ELF64 executable with entry `_start`. Two parts of that command need explanation. `RUSTFLAGS` is set explicitly because the repository-root `.cargo/config.toml` carries kernel-only flags (kernel code model, kernel linker script) that must not apply to Ring 3 images; the environment value replaces the configured rustflags for this build. LTO is disabled because the workspace release profile enables it for the kernel, but the prebuilt `alloc` bitcode carries the kernel code model and cannot merge with a small-model user link; the kernel payload build links without LTO for the same reason. Applications outside this repository should copy the flags and `crates/rustix-hello/linker.ld` into their own project rather than inheriting this repository's root cargo config.

QEMU validation exercises the same sample source through the implemented launch path: the kernel build script compiles the `rustix-hello` source against the `librustix` rlib, init spawns that payload from memory, and `just process-smoke` checks the sample's serial markers and its exit status 24. The cargo-built artifact above is verified buildable with the documented ELF shape; it is not itself copied into the QEMU image. Launching applications from a filesystem path is implemented (`spawn_path`/`exec_path`).

## Runtime conventions

Prefer the typed API in `rustix-user` over raw inline assembly. The ABI returns nonnegative success values and negative error numbers in `RAX`; wrappers expose the result through their Rust return types. A successful write may consume fewer bytes than requested and each syscall accepts at most 4096 bytes, so output code that needs complete delivery must chunk larger buffers, retry the unwritten suffix, and handle a no-progress/error result. Do not assume console output is input, or that descriptor 0 is currently readable.

The optional `UserAllocator` obtains pages from the anonymous mapping syscalls and subdivides them into bounded size classes. It is opt-in: programs that use `alloc`-based collections must provide this allocator (or another supported allocator) and must respect its size/alignment limits. Mapped allocator pages are retained until process teardown; there is no per-allocation page return. Allocation failure must be handled within the program's available policy; the kernel process boundary does not make infallible allocation safe.

`run_main` is the runtime's process-entry helper. SDK applications should define `_start` as a naked stub that captures the untouched entry `rsp` into `rdi` and calls a Rust entry function (see `crates/rustix-hello/src/main.rs` and the `librustix` crate docs), then use `run_app_with_args` to receive the kernel argv/environment layout; a plain Rust `_start` body has already moved `rsp` in its prologue and cannot locate that layout. Panic reporting is best effort because the process may be unable to write, and a panic is not a recoverable process-control mechanism. Applications should check ABI discovery and syscall results explicitly and use `exit` with a deliberate status.

## Build and validation workflow

From the repository root:

```sh
just fmt
just test
just check
just build
just smoke
just process-smoke
just user-fault-smoke
just verify
```

`just build` compiles the kernel and the build script's bundled payloads. `just smoke` exercises ordinary boot. `just process-smoke` uses a diagnostic process image to test syscall behavior, spawn/wait/exec, bounded capacity, and teardown. `just rustz-smoke` compiles a sample with the in-repo `rustz` compiler and runs it in Ring 3. `just user-fault-smoke` validates selected user-fault termination paths. `just verify` runs the repository's full prescribed suite; consult the [testing guide](testing.md) for the exact checks and their limitations.

There is a supported standalone *build* command (`just sdk-build`, above), but no user packaging format yet: init installs the bundled payloads into `/usr/bin`, and the userspace shell launches them by `PATH` search (filesystem-backed launch is implemented); beyond the bundled payloads, applications are still added by extending the payload build deliberately. To add a user-program experiment, extend the existing payload build path deliberately, document its ELF and embedding contract, and add host tests for parsing/rollback plus a QEMU lifecycle check. Avoid changing `build.rs` payload variants as if they were a stable third-party application interface. Keep diagnostic fault payloads isolated to opt-in features and ensure the normal build still embeds the intended init.

## Extending the ABI safely

Before adding a syscall, update the contract in `docs/architecture/syscall-abi.md` and specify:

1. A new, never-reused syscall number and ABI versioning policy.
2. Argument widths, register mapping, result/error values, and partial-progress behavior.
3. User-pointer range, alignment, permission, and copy-in/copy-out rules.
4. Ownership and cleanup behavior on success, failure, process exit, and retry.
5. Fixed limits and how exhaustion is reported.
6. Host-side negative tests and an integration smoke for the live privilege boundary.

Do not change existing v1 meanings to make a new operation convenient. Keep syscall handlers bounded and allocation behavior explicit; user pointers and ELF bytes remain untrusted even when they originate from another Rustix process.

## Related documentation

- [Process runtime and syscall ABI](../architecture/syscall-abi.md)
- [Architecture overview](../architecture/overview.md)
- [Security and unsafe-code policy](../security.md)
- [Build and toolchain guide](building.md)
- [Testing and verification](testing.md)
- [Roadmap and acceptance criteria](../roadmap/README.md)

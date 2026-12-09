# Building Rustix

## Prerequisites

- Rust stable with `rustfmt` and `clippy`; the repository pins these in `rust-toolchain.toml`.
- The `x86_64-unknown-none` target. The toolchain file requests it automatically; if needed, install it with `rustup target add x86_64-unknown-none`.
- [`just`](https://just.systems/) to run the repository's named tasks.
- Python 3 (standard library only), invoked as `python3`; `xorriso`; and QEMU with `qemu-system-x86_64` for image creation and boot smoke tests.
- OVMF/edk2 firmware for `just uefi-smoke` and `just verify`: the `ovmf` package on Ubuntu/WSL, or a QEMU package that bundles edk2 firmware on macOS (MacPorts/Homebrew install it under `/opt/{local,homebrew}/share/qemu`).
- A C compiler providing `cc` on Linux/WSL to build Limine's host utility from the pinned archive; Windows uses the bundled `limine.exe`.

An ELF inspection tool such as `llvm-readelf` or `readelf` is useful when diagnosing linker output. The first image build downloads the pinned Limine v12.9.3 binary archive into `target/tools/` and verifies its published SHA-256 before extraction.

## Common commands

Run from the repository root:

```sh
just help
just fmt       # check Rust formatting
just test      # ACPI, IRQ, scheduler, input, paging, heap, VFS, and parser host tests
just clippy    # lint workspace libraries with warnings denied
just check     # type-check the freestanding kernel target
just build       # optimized kernel ELF
just image       # hybrid BIOS/UEFI ISO at target/rustix.iso
just debug-build # optimized kernel ELF with full debug symbols
just debug-image # ISO built from the debug-symbol-enabled ELF
just debug-run   # paused QEMU with a loopback GDB stub for Zed/CodeLLDB
just smoke       # bounded QEMU BIOS boot to the Crabshell prompt
just uefi-smoke      # bounded QEMU/OVMF boot; check ACPI MADT, CR3 transition, and prompt
just storage-smoke   # test read-only virtio-blk/ROFS DMA path under OVMF, then restore default image
just active-map-smoke # probe active mapping/TLB invalidation, then restore the default image
just frame-smoke     # probe one owned frame through the HHDM, then restore the default image
just thread-smoke    # test IRQ locks, cooperative waits, timer preemption and FPU state; restores default image
just input-smoke     # test UART/PS/2 IRQ input and shell wakeup under OVMF
just fault-smoke          # inject CPL0 faults; verify fatal handling
just process-smoke        # exercise bounded Ring 3 process and syscall lifecycle
just user-fault-smoke     # exercise supported CPL3 termination and teardown
just userspace-failure-smoke # verify init-launch failure is reported and shell fallback works
just storage-write-smoke  # opt-in virtio-blk write/flush probe on a disposable fixture
just storage-rwfs-smoke   # RWFS replacement across two OVMF boots of one disposable disk
just storage-boot-smoke   # normal QEMU boot mounts persistent RWFS before Crabshell
just random-smoke         # RDSEED-backed CSPRNG probe under QEMU -cpu max
just wall-clock-smoke     # CMOS RTC wall-clock conversion under OVMF
just acpi-shutdown-smoke  # validated FADT/DSDT S5 shutdown under OVMF
just acpi-reboot-smoke    # validated FADT reset reboot under OVMF
just verify-parallel      # fmt/test/check, then every QEMU smoke concurrently in isolated workdirs
just run                  # interactive QEMU (Ctrl+C to stop)
just verify               # formatting, tests, build, boot, storage, scheduler, input, and process checks
```

Equivalent Rust checks are `cargo fmt --all -- --check`, `cargo test --workspace --lib`, `cargo check --target x86_64-unknown-none`, and `cargo build --release --target x86_64-unknown-none`. Image creation and QEMU validation are provided by `scripts/boot.py` and are intentionally part of `just verify`.

The optimized ELF is written to `target/x86_64-unknown-none/release/rustix`. `cargo check` checks the target without producing a boot image. The library tests run on the host and exercise code that does not require privileged instructions.

## Target-specific linker setup

`.cargo/config.toml` applies the Rustix linker script and x86_64 kernel constraints only to `x86_64-unknown-none`. `linker.ld` emits an ELF64 x86_64 image at the higher-half base, retains Limine request sections in a writable load segment for bootloader response pointers, defines `_start` as an assembly entry shim, and exports the load-image boundary symbols consumed by `BootInfo`. The shim captures the initial stack pointer before entering Rust. The only third-party Rust crates are `rand_chacha` and `rand_core` (the CSPRNG, see `docs/security.md`); the boot protocol is represented by small in-tree Rust structures and constants, and Limine itself is an external pinned binary archive, not a crate. The workspace includes `crates/rustix-user`, a `no_std` syscall-wrapper library; the kernel build script compiles it for `x86_64-unknown-none` and links it into the static diagnostic init ELF. The Milestone 6 SDK crate `crates/librustix` layers on `rustix-user`, and the standalone sample `crates/rustix-hello` builds outside the kernel with `just sdk-build`; its `RUSTFLAGS` deliberately override this file's kernel-only flags, as documented in the [userspace guide](userspace.md). Root cargo config therefore must not be used to build Ring 3 applications directly.

Changing the target, virtual base, relocation model, or request ABI requires updating the linker script, protocol documentation, and validation plan together. Do not use host builds of the kernel binary as evidence that the freestanding target links correctly.

## Building and smoke-testing a boot image

`limine.conf` boots the kernel immediately and enables 38,400-baud serial output. `just image` builds the ELF, fetches Limine v12.9.3's binary ZIP from its immutable GitHub release, checks the pinned SHA-256, prepares a BIOS/UEFI hybrid ISO, and installs the BIOS boot code. The Limine archive and extracted tools remain under ignored `target/`; no third-party binaries are checked into the source tree.

`just smoke` launches `target/rustix.iso` in `qemu-system-x86_64` with a 256 MiB q35 machine in its default BIOS mode, headless display, captured COM1 output, and a 20-second deadline. QEMU is expected to remain running at the interactive shell; the runner polls the serial log and terminates QEMU as soon as the required markers appear (the 20-second deadline bounds a hung or failed boot), requiring the startup banner, Crabshell-ready message, page-table transition, and initial prompt. On a failure it prints the serial log. The log remains at `target/rustix-qemu-serial.log` for inspection.

`just uefi-smoke` boots the same ISO under OVMF with the same deadline and checks the normal boot markers plus `ACPI MADT copied: LAPIC=0xfee00000, 1 local APICs, 1 I/O APICs, 5 overrides`. `just storage-smoke` builds an isolated diagnostic kernel and a deterministic read-only ROFS disk, attaches a transitional virtio-blk device under OVMF, checks read/error/timeout/reset markers, and restores the default image. It validates only the configured QEMU identity-DMA path. Both workflows find combined or split OVMF firmware only in standard system directories; for split CODE/VARS firmware they copy the variables template to a temporary directory under `target/` so the installed template is never written. On Ubuntu/WSL, install OVMF with `sudo apt install ovmf`. `just verify` includes the BIOS/OVMF boot checks, storage, active-map, cooperative-thread, and UART/PS/2 input smokes; the BIOS test independently checks the non-UEFI boot path.

`just run` launches the normal image with the serial port attached to the host terminal. Default boot starts the bundled userspace init; the kernel-mode Crabshell is a fallback/development shell. Stop the emulator with `Ctrl+C`. Process and fault probes are separate opt-in targets and do not replace the normal image.

## Debugging the kernel from Zed

On the Windows Zed workspace with the repository built through WSL2, run the `Rustix: QEMU Debug Server` task from the task picker. It builds the release ELF with full DWARF debug information, creates the ISO, and starts QEMU paused with its GDB stub bound only to `127.0.0.1:1234`. Then open Zed's debugger (`F4`) and start `Rustix: QEMU (CodeLLDB)`. The configuration loads the ELF from the Windows worktree, maps WSL compiler paths back to the workspace, and sets a breakpoint at `rustix_start`; continue once from the initial reset stop to reach the Rust entry function. Stop QEMU with `Ctrl+C` in its task terminal.

The debug build uses a per-command Cargo profile override and does not change the normal release profile. It writes to the usual release ELF and ISO paths, so a later `just build`, `just image`, or `just run` rebuilds the normal image. CodeLLDB remote debugging must be available in Zed. The GDB stub listens on loopback only; do not change this to a public interface.

## Debugging from VS Code

In the Dev Container, run the `Rustix: QEMU Debug Server` task to build the debug image and start QEMU paused with its GDB stub on `127.0.0.1:1234`. Then start the `Rustix: QEMU (CodeLLDB)` launch configuration; it connects to the stub and sets a breakpoint at `rustix_start`. Continue once from QEMU's initial reset stop to reach the Rust entry point. Stop QEMU from the task terminal when finished. The loopback-only GDB stub must not be exposed on a public interface.

`just verify` includes BIOS and OVMF emulator smoke tests, including the read-only virtio-blk/ROFS storage path, and therefore needs Python 3, xorriso, QEMU, OVMF, network access for the first Limine download, and the Rust target. `.github/workflows/ci.yml` installs the system tools, including `ovmf`, on Ubuntu 24.04 and runs the same checks as separate parallel jobs: host formatting/tests/clippy/target check/build, the boot/input, memory, storage (including normal-boot RWFS), scheduler, process/fault, and ACPI power smokes — i.e. the `just verify` smoke set plus `frame-smoke`. Each job first verifies `rustc --version` is the pinned toolchain from `rust-toolchain.toml`. `.rwx/ci.yml` mirrors that split as RWX tasks triggered by Entire push/trail events (or `rwx run .rwx/ci.yml` locally); it clones the public GitHub mirror and layers a shared deps task (system packages, pinned Rust toolchain, warmed cargo registry) under the same smoke tasks. This verifies both boot paths in CI; it is still not a substitute for testing physical hardware.

## Troubleshooting

- **Target not installed:** install `x86_64-unknown-none` as shown above.
- **`just` not found:** install `just`; Rust-only checks can still be run with the Cargo commands above.
- **`xorriso` or QEMU not found:** install the host image/emulator tools listed in prerequisites, then retry `just image` or `just smoke`.
- **OVMF not found:** install the `ovmf` package (for example, `sudo apt install ovmf` on Ubuntu/WSL), then retry `just uefi-smoke`.
- **`cc` not found on Linux/WSL:** install a C compiler (for example, `build-essential` on Ubuntu), then retry `just image`.
- **Limine SHA-256 mismatch:** the pinned archive may have changed or been corrupted; the script removes the mismatched download and refuses to use it. Check the official v12.9.3 release digest before changing the pin.
- **Linker-script error:** build only for `x86_64-unknown-none`; confirm the invocation runs from the repository root so `linker.ld` resolves.
- **No serial output:** inspect `target/rustix-qemu-serial.log` and QEMU's stderr. The image config and Rustix COM1 driver both use 38,400 baud.

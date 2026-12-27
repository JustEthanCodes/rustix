kernel_target := "x86_64-unknown-none"

# List the common development tasks.
help:
    @just --list

# Format all Rust sources and fail if formatting changes are needed.
fmt:
    cargo fmt --all -- --check

# Check the freestanding kernel for the target architecture.
check:
    cargo check --locked --target {{kernel_target}}

# Lint the workspace libraries; warnings are errors.
clippy:
    cargo clippy --locked --workspace --lib -- -D warnings

# Build the optimized kernel ELF for the target architecture.
build:
    cargo build --locked --release --target {{kernel_target}}

# Build the optimized kernel ELF with full debug symbols for CodeLLDB.
debug-build:
    cargo build --locked --release --target {{kernel_target}} --config profile.release.debug=true

# Create a debug-symbol-enabled Limine ISO.
debug-image: debug-build
    python3 scripts/boot.py image

# Run QEMU paused with a loopback-only GDB stub for Zed/CodeLLDB.
debug-run: debug-image
    python3 scripts/boot.py debug

# Build a pinned Limine BIOS/UEFI hybrid ISO. Requires Python 3 and xorriso.
image: build
    python3 scripts/boot.py image

# Boot the ISO in QEMU's default BIOS mode and verify Crabshell's prompt.
smoke: image
    python3 scripts/boot.py smoke

# Boot the ISO with OVMF and verify ACPI MADT, CR3 transition, and prompt.
uefi-smoke: image
    python3 scripts/boot.py uefi-smoke

# Probe active owned-page mappings and TLB invalidation in QEMU, then restore the default image.
active-map-smoke:
    python3 scripts/boot.py active-map-smoke

# Probe checked HHDM access, inherited mappings, and an inactive candidate root in QEMU.
frame-smoke:
    python3 scripts/boot.py frame-smoke

# Exercise transitional virtio-blk DMA, mount/read ROFS under OVMF, then restore the default image.
storage-smoke:
    python3 scripts/boot.py storage-smoke

# Exercise opt-in virtio-blk writes and flush on a disposable image, then restore the default image.
storage-write-smoke:
    python3 scripts/boot.py storage-write-smoke

# Probe the RDSEED-backed CSPRNG under QEMU's max CPU model, then restore the default image.
random-smoke:
    python3 scripts/boot.py random-smoke

# Verify CMOS RTC wall-clock conversion and reporting under OVMF.
wall-clock-smoke: image
    python3 scripts/boot.py wall-clock-smoke

# Verify validated ACPI S5 shutdown in OVMF; restore the default image afterward.
acpi-shutdown-smoke:
    python3 scripts/boot.py acpi-shutdown-smoke

# Verify the validated FADT reset path in OVMF; restore the default image afterward.
acpi-reboot-smoke:
    python3 scripts/boot.py acpi-reboot-smoke

# Verify RWFS file replacement across two OVMF boots of the same disposable disk.
storage-rwfs-smoke:
    python3 scripts/boot.py storage-rwfs-smoke

# Abruptly kill QEMU before RWFS root commit, then verify remount recovery.
storage-rwfs-powercut-smoke:
    python3 scripts/boot.py storage-rwfs-powercut-smoke

# Verify normal QEMU boot mounts persistent RWFS before starting Crabshell.
storage-boot-smoke:
    python3 scripts/boot.py storage-boot-smoke

# Verify userspace pipelines, redirection, foreground Ctrl+C, and prompt recovery under OVMF.
shell-pipeline-smoke:
    python3 scripts/boot.py shell-pipeline-smoke

# Run bundled init in Ring 3 and verify syscalls, nested spawn, reuse, exec, and teardown in QEMU.
process-smoke:
    python3 scripts/boot.py process-smoke

# Compile a sample with rustz, run it in Ring 3 in QEMU, then restore the default image.
rustz-smoke:
    python3 scripts/boot.py rustz-smoke

# Verify ABI v1.2 open/write and spawn-by-path launch from persistent RWFS across two boots.
sdk-fs-smoke:
    python3 scripts/boot.py sdk-fs-smoke

# Verify descriptor 0 terminal-input reads from a Ring 3 process over the serial socket.
fd0-smoke:
    python3 scripts/boot.py fd0-smoke

# Verify kernel-mediated login: wrong then correct password, credential adoption, shadow denial.
login-smoke:
    python3 scripts/boot.py login-smoke

# Verify multi-disk diskutil: list/info, sudo format/mount, routed file I/O, busy reformat rejection.
diskutil-smoke:
    python3 scripts/boot.py diskutil-smoke

# Verify root-only power_control: denied direct shutdown, sudo reboot reset, sudo shutdown S5 exit.
power-smoke:
    python3 scripts/boot.py power-smoke

# Verify failed-login policy: three wrong attempts, then init fallback to the kernel shell.
login-delay-smoke:
    python3 scripts/boot.py login-delay-smoke

# Inject a normal-boot userspace launch failure and verify report + shell fallback in QEMU.
userspace-failure-smoke:
    python3 scripts/boot.py userspace-failure-smoke

# Terminate Ring 3 processes on #PF/#GP/#UD/#DE and verify wait/reap plus teardown in QEMU.
user-fault-smoke:
    python3 scripts/boot.py user-fault-smoke

# Exercise IRQ-safe locking, cooperative waits, timer preemption, and FPU state in OVMF.
thread-smoke:
    python3 scripts/boot.py thread-smoke

# Exercise UART and PS/2 IRQ input waking the cooperative shell in OVMF.
input-smoke: image
    python3 scripts/boot.py input-smoke

# Inject controlled exceptions in QEMU, then restore the default release image.
fault-smoke:
    python3 scripts/boot.py fault-smoke

# Run Crabshell interactively over the host terminal's serial connection.
run: image
    python3 scripts/boot.py run

# Build the standalone librustix sample application outside the kernel build.
# RUSTFLAGS overrides the kernel-only root cargo config; LTO is disabled
# because the prebuilt alloc bitcode carries a different code model than the
# small-model Ring 3 link (the kernel payload build links without LTO too).
sdk-build:
    RUSTFLAGS="-Ccode-model=small -Crelocation-model=static -Ctarget-feature=-avx,-avx2,-avx512f -Clink-arg=-T{{justfile_directory()}}/crates/rustix-hello/linker.ld -Clink-arg=--build-id=none -Clink-arg=--strip-debug" cargo build --locked --release --target {{kernel_target}} -p rustix-hello --config 'profile.release.lto=false'
    @ls -l target/{{kernel_target}}/release/rustix-hello

# Report embedded payload and installed /usr/bin sizes against script-parsed kernel budgets.
image-budget: build
    python3 scripts/image-budget.py

# Run host-side unit tests for architecture-independent kernel and shell code.
# RUST_MIN_STACK: several paging tests construct the ~80 KiB process-root
# owner set; the default libtest thread stack overflows them in debug builds.
test:
    RUST_MIN_STACK=67108864 cargo test --locked --workspace --lib

# Re-run host tests on change. Requires cargo-watch (`cargo install cargo-watch`).
watch-test:
    RUST_MIN_STACK=67108864 cargo watch --locked -x 'test --workspace --lib'

# Run formatting, host tests, target checks, and boot, storage, scheduler, input, process, and power QEMU smokes.
verify: fmt test check image-budget smoke uefi-smoke storage-smoke storage-rwfs-powercut-smoke storage-boot-smoke shell-pipeline-smoke active-map-smoke thread-smoke input-smoke fault-smoke process-smoke rustz-smoke sdk-fs-smoke fd0-smoke login-smoke diskutil-smoke power-smoke login-delay-smoke userspace-failure-smoke user-fault-smoke acpi-shutdown-smoke acpi-reboot-smoke

# Run fmt/tests/checks, then every QEMU smoke concurrently; each smoke builds in an isolated target dir.
verify-parallel: fmt test check
    python3 scripts/boot.py verify-parallel

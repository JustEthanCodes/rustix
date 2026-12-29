.DEFAULT_GOAL := help

CARGO ?= cargo
PYTHON ?= python3
KERNEL_TARGET ?= x86_64-unknown-none

.PHONY: help fmt test check clippy build debug-build debug-image debug-run image smoke uefi-smoke \
	active-map-smoke frame-smoke process-smoke rustz-smoke sdk-fs-smoke fd0-smoke login-smoke diskutil-smoke power-smoke login-delay-smoke user-fault-smoke thread-smoke \
	input-smoke fault-smoke run verify verify-parallel wall-clock-smoke random-smoke \
	storage-smoke storage-write-smoke storage-rwfs-smoke storage-rwfs-powercut-smoke storage-boot-smoke shell-pipeline-smoke \
	userspace-failure-smoke acpi-shutdown-smoke acpi-reboot-smoke sdk-build image-budget

help:
	@printf '%s\n' \
		'Rustix development targets:' \
		'  fmt                 Check Rust formatting' \
		'  test                Run host-side library tests' \
		'  check               Check the freestanding kernel target' \
		'  build               Build the optimized kernel ELF' \
		'  image               Build the BIOS/UEFI hybrid ISO' \
		'  smoke               Run the BIOS boot smoke test' \
		'  uefi-smoke          Run the OVMF boot smoke test' \
		'  verify              Run the full verification sequence (mirrors `just verify`)' \
		'  verify-parallel     Run every QEMU smoke concurrently' \
		'  sdk-build           Build the standalone librustix sample app'

fmt:
	$(CARGO) fmt --all -- --check

test:
	RUST_MIN_STACK=67108864 $(CARGO) test --locked --workspace --lib

check:
	$(CARGO) check --locked --target $(KERNEL_TARGET)

clippy:
	$(CARGO) clippy --locked --workspace --lib -- -D warnings

build:
	$(CARGO) build --locked --release --target $(KERNEL_TARGET)

debug-build:
	$(CARGO) build --locked --release --target $(KERNEL_TARGET) --config profile.release.debug=true

debug-image: debug-build
	$(PYTHON) scripts/boot.py image

debug-run: debug-image
	$(PYTHON) scripts/boot.py debug

image: build
	$(PYTHON) scripts/boot.py image

smoke: image
	$(PYTHON) scripts/boot.py smoke

uefi-smoke: image
	$(PYTHON) scripts/boot.py uefi-smoke

active-map-smoke:
	$(PYTHON) scripts/boot.py active-map-smoke

frame-smoke:
	$(PYTHON) scripts/boot.py frame-smoke

process-smoke:
	$(PYTHON) scripts/boot.py process-smoke

rustz-smoke:
	$(PYTHON) scripts/boot.py rustz-smoke

sdk-fs-smoke:
	$(PYTHON) scripts/boot.py sdk-fs-smoke

fd0-smoke:
	$(PYTHON) scripts/boot.py fd0-smoke

login-smoke:
	$(PYTHON) scripts/boot.py login-smoke

diskutil-smoke:
	$(PYTHON) scripts/boot.py diskutil-smoke

power-smoke:
	$(PYTHON) scripts/boot.py power-smoke

login-delay-smoke:
	$(PYTHON) scripts/boot.py login-delay-smoke

user-fault-smoke:
	$(PYTHON) scripts/boot.py user-fault-smoke

thread-smoke:
	$(PYTHON) scripts/boot.py thread-smoke

input-smoke: image
	$(PYTHON) scripts/boot.py input-smoke

fault-smoke:
	$(PYTHON) scripts/boot.py fault-smoke

wall-clock-smoke: image
	$(PYTHON) scripts/boot.py wall-clock-smoke

random-smoke:
	$(PYTHON) scripts/boot.py random-smoke

storage-smoke:
	$(PYTHON) scripts/boot.py storage-smoke

storage-write-smoke:
	$(PYTHON) scripts/boot.py storage-write-smoke

storage-rwfs-smoke:
	$(PYTHON) scripts/boot.py storage-rwfs-smoke

storage-rwfs-powercut-smoke:
	$(PYTHON) scripts/boot.py storage-rwfs-powercut-smoke

storage-boot-smoke:
	$(PYTHON) scripts/boot.py storage-boot-smoke

shell-pipeline-smoke:
	$(PYTHON) scripts/boot.py shell-pipeline-smoke

userspace-failure-smoke:
	$(PYTHON) scripts/boot.py userspace-failure-smoke

acpi-shutdown-smoke:
	$(PYTHON) scripts/boot.py acpi-shutdown-smoke

acpi-reboot-smoke:
	$(PYTHON) scripts/boot.py acpi-reboot-smoke

run: image
	$(PYTHON) scripts/boot.py run

# Build the standalone librustix sample application outside the kernel build.
# Mirrors `just sdk-build`: RUSTFLAGS overrides the kernel-only root cargo
# config, and LTO is disabled for the small-model Ring 3 link.
sdk-build:
	RUSTFLAGS="-Ccode-model=small -Crelocation-model=static -Ctarget-feature=-avx,-avx2,-avx512f -Clink-arg=-T$(CURDIR)/crates/rustix-hello/linker.ld -Clink-arg=--build-id=none -Clink-arg=--strip-debug" $(CARGO) build --locked --release --target $(KERNEL_TARGET) -p rustix-hello --config 'profile.release.lto=false'
	@ls -l target/$(KERNEL_TARGET)/release/rustix-hello

# Report embedded payload and installed /usr/bin sizes against kernel budgets.
image-budget: build
	$(PYTHON) scripts/image-budget.py

# Run sequentially: QEMU probes rebuild shared kernel/image artifacts.
# Mirrors `just verify` exactly (fmt, test, check, then the 22 QEMU smokes).
verify:
	$(MAKE) fmt
	$(MAKE) test
	$(MAKE) check
	$(MAKE) image-budget
	$(MAKE) smoke
	$(MAKE) uefi-smoke
	$(MAKE) storage-smoke
	$(MAKE) storage-rwfs-powercut-smoke
	$(MAKE) storage-boot-smoke
	$(MAKE) shell-pipeline-smoke
	$(MAKE) active-map-smoke
	$(MAKE) thread-smoke
	$(MAKE) input-smoke
	$(MAKE) fault-smoke
	$(MAKE) process-smoke
	$(MAKE) rustz-smoke
	$(MAKE) sdk-fs-smoke
	$(MAKE) fd0-smoke
	$(MAKE) login-smoke
	$(MAKE) diskutil-smoke
	$(MAKE) power-smoke
	$(MAKE) login-delay-smoke
	$(MAKE) userspace-failure-smoke
	$(MAKE) user-fault-smoke
	$(MAKE) acpi-shutdown-smoke
	$(MAKE) acpi-reboot-smoke

verify-parallel:
	$(PYTHON) scripts/boot.py verify-parallel

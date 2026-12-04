# Rustix documentation

Rustix is a 64-bit, Rust-first, Unix-like operating-system project. This index separates current implementation facts from planned interfaces: roadmap items are proposals until the corresponding code and tests exist.

## Start here

- [Project and implementation overview](architecture/overview.md)
- [Process runtime and syscall ABI](architecture/syscall-abi.md)
- [Boot protocol and current entry path](architecture/boot.md)
- [Memory-management direction](architecture/memory.md)
- [ACPI table parsing foundation](architecture/acpi.md)
- [Timekeeping and RTC wall clock](architecture/time.md)
- [Interrupts and IRQ vector allocation](architecture/interrupts.md)
- [x86_64 drivers and hardware boundary](architecture/drivers.md)
- [Storage architecture, ROFS v1, and M5b layout](architecture/storage.md)
- [Build and toolchain guide](development/building.md)
- [Userspace development guide](development/userspace.md)
- [Testing and verification](development/testing.md)
- [Security and unsafe-code policy](security.md)
- [Milestones and acceptance criteria](roadmap/README.md)

## Current status

Rustix is a bare-metal `no_std` Rust kernel targeting `x86_64-unknown-none`. Limine supplies the boot handoff only. The kernel validates and snapshots boot metadata, clones and activates an owned page-table hierarchy, manages bounded physical frames and heap growth, configures a single-vCPU APIC/PIT and selected input IRQs, and supports both a controlled Ring 3 init runtime and a kernel-mode serial shell. Crabshell's parser is a separate allocation-free crate; its RAM filesystem is volatile.

Milestones 0–3 have locally met their documented exit criteria. Milestone 4's bounded single-vCPU scope is implemented: default boot launches a controlled Ring 3 `rustix-init` through the versioned syscall ABI, with generation-safe process slots, nested spawn, `exec`, reusable TSS entry stacks, and a four-process concurrency bound. The runtime is cooperative and IF-disabled, with shared Limine-derived kernel mappings; do not interpret this as general-purpose process isolation or a curated kernel mapping policy. Milestone 5a's bounded read-only storage scope was locally validated on 2026-12-01. It includes MCFG/ECAM-based PCI discovery, a QEMU-only transitional virtio-blk path with bounded DMA ownership/reset, a deterministic read-only ROFS v1 image, and a tested VFS descriptor contract. The OVMF storage smoke covered block reads, nested lookup, sector-boundary data, write-protection rejection, device-error reporting, forced timeout/reset, and frame reclamation. The opt-in M5b QEMU smoke checks one raw-sector write, flush, read-back, and image contents on a disposable fixture. A separate initial RWFS implementation now supports bounded inode persistence, directory/file creation, permission-checked reads, owner/root mode changes, execute checks, sticky-aware removal of files/empty directories, non-replacing rename, and append-only copy-on-write file replacement; host tests validate simulated remount and failure recovery. `just storage-rwfs-smoke` additionally formats and mutates a disposable image during one OVMF boot, then remounts and verifies the file in a second OVMF boot using a new QEMU process. This confirms persistence across a cold process restart, not an in-guest ACPI reboot or physical-media power-loss behavior. On 2026-12-04, the normal `just run` Crabshell path mounted QEMU RWFS, and `just storage-boot-smoke` passed by writing/reading through `pfs` and verifying the file after a fresh QEMU process restarted and remounted the disk; M5b's bounded QEMU q35/OVMF exit criteria are met locally. The RWFS volume is not registered with the normal ACPI power-transition flush path, and physical media/power-loss behavior remain unvalidated. RWFS is not integrated with the generic VFS or syscalls; inode-slot/data-extent reclamation remains future work. Bounded ACPI shutdown/reboot operations parse validated FADT/DSDT controls and require flush-before-transition semantics; both isolated QEMU/OVMF exit probes passed in `just verify` on 2026-12-04. Physical-hardware support and RWFS persistence across an in-guest transition remain unvalidated. A bounded early-boot CMOS RTC read now reports Unix seconds when valid under the documented UTC configuration assumption, while PIT monotonic time remains separate for elapsed-time calculations; invalid or unavailable RTC data has no fallback. An experimental ChaCha20 CSPRNG is seeded and reseeded from RDSEED when supported and fails closed otherwise; it has no independent-source diversity or physical-hardware validation and is not a production-security claim. Process/syscall filesystem integration, physical-hardware support, SMP, and broad Unix compatibility remain future work. On 2026-12-03, `just verify` passed with 256 kernel tests and its boot, process, fault, scheduler, and input checks; the separate `just wall-clock-smoke` passed under OVMF, and `just random-smoke` passed with RDSEED under QEMU `-cpu max`. On 2026-12-02, `just fmt`, `just test` (247 kernel tests), `just check`, and `just build` passed, as did the opt-in `just storage-rwfs-smoke`, validating the tested two-boot cold-process-restart path; these checks do not establish in-guest ACPI reboot or physical-media power-loss behavior. On 2026-12-01, earlier workspace tests passed with 224 kernel tests. On 2026-11-24, `just verify` passed on the then-current worktree with 195 kernel host tests, target check/build, boot and scheduler/input smokes, process lifecycle coverage, and CPL3/CPL0 fault coverage, including the malformed syscall-return regression.

Historical validation records are retained in the [roadmap](roadmap/README.md) and [testing guide](development/testing.md). The 2026-11-06 hosted CI result covers only its published commit, not current uncommitted changes.

## Documentation conventions

- **Implemented** means present in the repository; the cited validation describes what was actually exercised, not a proof of all properties.
- **Planned** means an architectural direction, not a stable ABI or delivered capability.
- **Bounded** calls out fixed capacities, supported inputs, or execution modes; it must not be generalized beyond those limits.
- **Locally validated** records a local command/result and does not imply CI coverage or physical-hardware validation.
- Any future ABI proposal must state versioning, error behavior, memory ownership, and compatibility expectations before it is treated as stable.

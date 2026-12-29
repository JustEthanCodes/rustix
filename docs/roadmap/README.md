# Rustix roadmap

This roadmap describes an incremental path from the current bare-metal kernel to a useful Unix-like operating system. It is a dependency plan, not a schedule or a claim of compatibility. Features become current only after the implementation, tests, and exit criteria below agree.

## Contents

- [Milestone 0 — repeatable Rust kernel boot](#milestone-0--repeatable-rust-kernel-boot-done)
- [Milestone 1 — validated boot state and machine diagnostics](#milestone-1--validated-boot-state-and-machine-diagnostics-done)
- [Milestone 2 — memory ownership, paging, heap, and exceptions](#milestone-2--memory-ownership-paging-heap-and-exceptions-done)
- [Milestone 3 — IRQs, time, and kernel scheduling](#milestone-3--irqs-time-and-kernel-scheduling-done-locally-single-vcpu-smp-deferred)
- [Milestone 4 — isolated processes and syscall ABI](#milestone-4--isolated-processes-and-syscall-abi-done-locally-bounded-single-vcpu-scope)
- [Milestone 5 — VFS, storage, and device ownership](#milestone-5--vfs-storage-and-device-ownership-done-locally-for-bounded-q35ovmf-scope)
- [Milestone 6 — initial userspace and command-line utilities](#milestone-6--initial-userspace-and-command-line-utilities)
- [Milestone 7 — deferred work and validation debt](#milestone-7--deferred-work-and-validation-debt)
- [Milestone 8 — Oxide bootloader](#milestone-8--oxide-bootloader-long-term)
- [Milestone 9 — Rust SDK expansion](#milestone-9--rust-sdk-expansion-long-term)
- [Milestone 10 — networking](#milestone-10--networking-long-term-after-drivers-and-process-isolation)
- [Milestone 11 — installation, updates, and physical security](#milestone-11--installation-updates-and-physical-security-long-term)
- [Milestone 12 — graphical console and GUI](#milestone-12--graphical-console-and-gui-long-term)
- [Milestone 13 — Linux guest environments](#milestone-13--linux-guest-environments-wsl-2inspired-exploratory-after-milestone-12)
- [Milestone 14 — ARM64 platform support](#milestone-14--arm64-aarch64-platform-support-long-term)
- [Toolchain track — rustz compiler](#toolchain-track--rustz-compiler-in-progress)

## How to read status

- A checked box means the source/design work exists; it does **not** imply the code compiled, linked, booted, or passed an integration test.
- A milestone is not complete until its stated exit criteria are met and the evidence is recorded.
- Hardware work needs target build and emulator evidence. Host tests cannot validate privileged instructions, bootloader pointers, page tables, device I/O, or exception-entry assembly.
- Future work is intentionally not represented by placeholder APIs or dummy implementations.

## Current status

- **Milestone 0: local exit criteria met from a clean detached worktree; hosted CI observed.** On 2026-10-16, `just verify` passed in WSL2 Ubuntu 24.04 from both the working tree and a clean detached worktree with an empty `target` directory. On 2026-11-06, GitHub Actions run [#5](https://github.com/JustEthanCodes/rustix/actions/runs/42288095710) completed successfully on `dev` at `770f9c742dd07a00f6b53274ea05a1eca010d146`; its `kernel-and-boot-smoke` job ran `just verify`. This verifies hosted CI on that remote commit, not today’s uncommitted changes.
- **Milestone 1: validation criteria met for the current Limine path.** The bounded boot snapshot, memory-range classification, and CPUID reporting were covered by host tests and QEMU reporting; the Limine pointer-readability trust boundary remains explicit.
- **Milestone 2: local exit criteria met on 2026-10-24; hosted CI observed, physical-hardware validation pending.** The boot path owns and activates a clone of Limine's reachable page-table hierarchy, preserves inherited mappings, hardens kernel HHDM aliases to R/NX or RW/NX while retaining PAT attributes, invalidates stale translations on CR3 transitions, and retains table-frame tokens. `just verify`, `just frame-smoke`, and `just fault-smoke` passed after final review; QEMU exercised the active-PCID/CR3 invalidation path with CR4.PGE clear. The PGE-toggle path is statically reviewed but was not exercised by this QEMU configuration. The successful 2026-11-06 hosted `just verify` run covers the published Milestone 2 state, but not today's uncommitted changes. Broad mapping policy, reclamation, IRQ-safe allocation, and physical-hardware validation remain outside this milestone's completed scope.
- **Milestone 4: bounded single-vCPU scope complete and locally verified.** `just verify` passed on 2026-11-24 with 195 kernel host tests, target check/build, BIOS/OVMF boot, scheduler/input, process, and fault smokes. The default boot launches bundled init; the bounded runtime supports generation-safe process slots, reusable TSS entry stacks, nested child-originated spawn, and append-only `exec` (syscall 11). QEMU coverage includes nested spawn, slot reuse, orphan cleanup, exec replacement and old-image reclamation, shell fallback on failed launch, and malformed syscall-return termination. The runtime remains cooperative, IF-disabled, and limited to four concurrent processes. General scheduling, curated kernel mappings, SMP, and physical-hardware validation remain future work.
- **Milestone 5a: bounded read-only storage slice locally validated on 2026-12-01; physical-hardware validation remains pending.** `ReadOnlyFilesystem`, volatile `RamFs`, the eight-mount path router, and 16-slot read-only descriptor contract are host-tested; descriptor operations are not integrated with process/syscall filesystem I/O. Boot validates copied MCFG windows, temporarily maps ECAM read-only/UC, and performs bounded PCI discovery. The opt-in OVMF `just storage-smoke` path selected the transitional `1af4:1001` device, issued read-only DMA through a bounded legacy split queue, mounted the deterministic ROFS v1 image, looked up `/docs/note`, and verified bytes across a sector boundary. It also exercised an unsupported-request device error and a suppressed-notify timeout; reset and bus-master-clear readback were required before DMA frame reclamation. `src/dma.rs` ownership transitions and `src/block.rs` bounds/errors have host coverage; ROFS host tests cover valid mount/lookup/read, malformed metadata, and I/O failure propagation. The default `just fmt`, `just test` (224 kernel tests plus workspace tests), `just check`, and `just build` passed on 2026-12-01. A full `just verify` attempt also reached the fault-smoke sequence but hit the local 180-second command limit before completion. The storage-smoke workflow restored the default release image after completion. This evidence is limited to the configured QEMU q35/OVMF path: no IOMMU isolation, non-coherent DMA support, physical-hardware validation, writable storage, partition discovery, or process/syscall filesystem interface is claimed.
- **Milestone 5b: writable filesystem, permissions, and platform services met locally on 2026-12-04 for the bounded q35/OVMF QEMU scope.** `just verify` and `just storage-boot-smoke` passed: normal `just run` provisioning mounts persistent RWFS when available and exposes the distinct `pfs` namespace while ordinary paths remain volatile RAM. `src/rwfs.rs` implements a persistent 64-inode schema with owner/group/mode enforcement, atomic whole-file replacement, and checkpoint recovery; `just storage-rwfs-smoke` verified a `pfs`-written file across a cold QEMU restart and remount. `just random-smoke` and `just wall-clock-smoke` covered the bounded ChaCha20/RDSEED-gated CSPRNG and CMOS RTC, and the ACPI shutdown/reboot smokes covered no-volume power transitions. Physical media, in-guest RWFS power-transition recovery, power-loss validation, generic VFS/process-syscall integration, and user-space filesystem utilities remain pending or deferred to later milestones.

## Dependency path

```text
Reliable boot (done locally)
    -> validated boot state (done locally)
    -> owned mappings + frame allocation + heap + fault diagnostics (done locally)
    -> timer/IRQ model + scheduler + IRQ-safe locking + timer preemption (done locally, single-vCPU)
    -> isolated processes + syscall ABI (done locally, bounded single-vCPU scope)
    -> M5a PCI/DMA + block I/O + read-only/basic VFS (done locally, q35/OVMF)
    -> M5b writable filesystem + permissions + platform services (done locally, q35/OVMF)
    -> M6 userspace runtime, accounts, shell + tools, and initial SDK crate
    -> M7 deferred-work consolidation (M0–M6 deferrals not needed by M6)
    -> M8 Oxide bootloader (replace Limine on the supported x86_64 path)
    -> M9 expanded Rust SDK for established Rustix services
    -> M10 networking
    -> M11 installation and updates
    -> M12 GUI and application interfaces
    -> M13 optional Linux guest VM environment
    -> M14 ARM64 platform support
```

Some device-driver work can proceed in parallel after the core ownership, locking, and testing rules exist. It must not bypass them with direct, unreviewed hardware access.

---

## Milestone 0 — repeatable Rust kernel boot (DONE)

### Implementation present

- [x] `no_std` Rust kernel binary for `x86_64-unknown-none` with its own ELF linker layout and `_start`.
- [x] Limine boot requests and documented external-loader boundary.
- [x] COM1 serial output/input, startup reporting, and panic/fatal halt path.
- [x] Narrow x86 port-I/O helpers and raw non-blocking PS/2-compatible scancode polling.
- [x] `just` tasks for formatting, host tests, target checks, ELF/image builds, and QEMU smoke/run workflows.
- [x] Pinned Limine v12.9.3 binary archive with SHA-256 verification, BIOS/UEFI hybrid image recipe, and CI workflow.
- [x] Separate allocation-free Crabshell parser, kernel serial frontend, and bounded volatile RAM filesystem.

### Validation evidence and remaining proof

- [x] Current source passed formatting, host tests, target check, and optimized build through `just verify`.
- [x] The pinned image built and the bounded QEMU smoke test reached the Crabshell prompt in WSL2 Ubuntu 24.04 on 2026-10-16.
- [x] A separate interactive QEMU session exercised `help`, `ls`, `meminfo`, directory navigation, and file create/write/append/read/copy/move/remove operations; `cp` replaced an existing destination, `rmdir` refused a nonempty directory, and unsupported `memtest` was rejected as expected.
- [x] Repeat verification from a clean detached worktree with an empty `target` directory and uncached build/tool state; fresh Limine download/host-tool compilation, image creation, and QEMU prompt smoke test all passed on 2026-10-16.
- [x] Observe the hosted CI workflow; GitHub Actions run #5 completed successfully on the published `dev` commit on 2026-11-06 (see run #5 above).

The QEMU serial log showed the startup banner, HHDM offset, validated memory-map summary, frame counts, CPUID report, and initial prompt. The interactive command check is a focused manual test, not exhaustive shell coverage or a persistence test. `cat` returned `hello Rustix from QEMU`, `cp` replaced an existing destination with source data, `rmdir` refused a nonempty directory, and `pwd` returned to `/home/rustix` after cleanup. If a future smoke test fails, preserve `target/rustix-qemu-serial.log` as failure evidence.

**Exit criteria:** met locally. A clean detached worktree with uncached build/tool state built the image, reached `_start`, reported the expected startup state, and reached the Crabshell prompt in the automated QEMU test. Hosted CI was also observed passing on the published commit noted above; it does not imply that later uncommitted changes passed CI.

---

## Milestone 1 — validated boot state and machine diagnostics (DONE)

### Source work present

- [x] Copy Limine HHDM and memory-map information into an owned `BootInfo` before shell startup.
- [x] Bound map entries; check pointer nullness/alignment, count conversion, arithmetic, nonzero ranges, and overlap.
- [x] Convert ranges to half-open `[start, end)` physical intervals.
- [x] Preserve usable, reserved, ACPI, bad-memory, bootloader-reclaimable, executable/module, framebuffer, and unknown region classifications.
- [x] Reject the complete snapshot rather than continue with partial or invalid map metadata.
- [x] Report baseline CPUID vendor/features and document the initial COM1 console scope.
- [x] Document that classifying a range does not transfer ownership or authorize access/reclamation.

### Validation evidence and documented boundary

- [x] Host tests cover malformed and boundary memory-map values, including empty input, capacity, zero length, overflow, overlap, adjacency, and unknown types.
- [x] Build and boot the image with the current request-section/linker layout; the QEMU serial log showed the boot metadata and CPUID report.
- [x] Review and document the Limine pointer-readability trust boundary: numeric checks cannot prove non-null response data is mapped and readable; repeat this review before adding another boot source.

Serial/report formatting remains inline in kernel output, so there is no host-testable pure formatter to test. Extracting one and adding formatting tests is optional polish, not an unmet exit criterion.

**Exit criteria:** met for the current Limine path. Host tests and QEMU metadata/reporting were observed in the 2026-10-16 WSL2 `just verify` run, including the clean detached-worktree verification. The pointer-readability trust boundary remains documented and must be reconsidered before adding another boot source.

---

## Milestone 2 — memory ownership, paging, heap, and exceptions (DONE)

This milestone establishes a safe basis for future allocation and kernel services. HHDM access is limited to checked full-frame token paths that rely on Limine's documented contract. The boot path clones the complete reachable inherited hierarchy and activates it only after validating the requested stack span, kernel segments, candidate-root HHDM alias, and kernel-image HHDM permissions.

### Source work present

- [x] Fixed-capacity frame allocator over validated `Usable` ranges, with page alignment, first-MiB reservation, deallocation, coalescing, bounded metadata, and host tests (`src/frame.rs`).
- [x] Initialize allocator metadata from the boot snapshot and expose counts through Crabshell `meminfo`.
- [x] Specify frame-token ownership and failure semantics: `Frame` is non-copyable, failed deallocation returns the token without changing allocator state, and the current API documents (but does not enforce) one allocator instance per physical map.
- [x] Bootstrap GDT/TSS/IDT and fatal handlers for exception vectors 0–31.
- [x] Give double faults a dedicated IST stack; report saved register/error context and CR2/error bits for page faults.
- [x] Keep maskable IRQ delivery disabled; current exception handling is fatal-only.

### Required memory-management work

- [x] Read `CR4.LA57` and `CPUID.80000008H` when available to report active/max address widths; validate Limine pointers against active canonical width and host-test 48-/57-bit boundaries.
- [x] Document base revision 3 HHDM region coverage, page-boundary behavior, and x86 permissions/cache attributes. HHDM access is limited to opt-in, checked frame and candidate-table probes relying on the protocol contract; there is no general physical-memory service.
- [x] Reject physical map ranges outside the reported CPUID width when available; validate page-rounded HHDM address arithmetic/canonicality for base revision 3 mapped types. This is protocol-derived validation, not a page-table walk or proof of pointer readability.
- [x] Record current transition-critical objects, their mapping sources/permissions, and unresolved bounds in `docs/architecture/memory.md`.
- [x] Capture Limine's executable physical/virtual bases and resolve the complete linker-defined half-open kernel-image span in `BootInfo`; validate the linker/loader base agreement, canonical virtual span, arithmetic, and reported physical width.
- [x] Capture and validate the linker-defined page-aligned text, rodata, and data segment bounds in `BootInfo`; host-test their ordering, contiguity, rounded image coverage, and derived physical ranges. `just verify` reported all three in QEMU on 2026-10-21. This metadata does not prove inherited page-table coverage or live permissions.
- [x] Request a 256 KiB Limine x86_64 stack, require its response, and capture/validate the requested span from entry `RSP`; verify its HHDM translation and `BootloaderReclaimable` backing. `just frame-smoke` walked all 64 pages in QEMU. This request fixed stack-frame overflow in the diagnostic path.
- [x] Record that Limine guarantees at least the requested stack size but does not report the larger allocation's exact bounds or guard status; preserve the requested 256 KiB span and do not infer a guard page.
- [x] Decode the inherited CR3 root address and interpret its low bits using the reported physical-address width and active `CR4.PCIDE` state; host-test reserved-bit and width rejection. `just frame-smoke` reads the root, walks kernel segments and the requested stack span, compares effective PAT/MTRR types for kernel-image/HHDM aliases, and exercises the active-root transition.
- [x] Document the active clone's kernel alias W^X policy, inherited cache behavior, MMIO limits, huge-page splitting, stack bounds, and inherited-root preservation in `docs/architecture/memory.md`.
- [x] Clone every reachable present inherited page-table hierarchy entry into allocator-owned table frames, preserving inherited leaves and non-present entries. Validate kernel segments, the full requested stack span, candidate-root HHDM access, and critical paths; keep the inherited root and backing frames untouched.
- [x] Add pure host-tested 4 KiB mapping-range validation and leaf-PTE bit encoding. Validation requires alignment, checked bounds, known physical width, canonical virtual ranges, and W^X; encoding bounds the physical width and PAT index and requires NXE for non-executable entries. These helpers alone do not prove frame ownership, mapping coverage, or PAT cache semantics, and do not touch tables.
- [x] Implement a bounded candidate-root builder for 4 KiB mappings backed by allocator-issued table and leaf tokens. It requires NXE, uses range-bound PAT attributes, restricts walks to owned tables, and holds a unique mutable backend borrow. Mapping preflights the path and prepares all missing tables before linking them; host tests cover 4-/5-level paths, W^X, ownership rejection, and rollback. An active-state guard prevents candidate mutation/release while CR3 names its root.
- [x] Ensure candidate mapping failure (including frame exhaustion and prepare failure) rolls back partial page-table allocations without changing the active root. Host tests cover rollback and retryable release failure; `just frame-smoke` maps, walks, unmaps, and releases a separate candidate mapping in QEMU.
- [x] Validate and activate the cloned root in QEMU, preserving CR3 low-bit mode, invalidating the active PCID, and flushing global translations when CR4.PGE is enabled; verify the active CR3 plus critical translations after the switch. On failure, restore and verify the inherited root with the same TLB invalidation before releasing the inactive candidate.
- [x] Add host tests for raw PTE-bit encoding and parsing a supplied PAT layout to find WB/UC/WC indexes.
- [x] Read EFER.NXE only when NX is supported and read `IA32_PAT` only when PAT is supported; report these read-only values and recognized PAT indexes at boot.
- [x] Host-test that rejected deallocations preserve free-range state and return the frame token for unaligned, unmanaged, already-free, and range-table-full cases.
- [x] Add a pure host-tested MTRR decoder/resolver for supplied fixed and variable register values, including disabled-MTRR behavior and overlap rules. Host tests and `just verify` passed on 2026-10-21.
- [x] Capture supported MTRR capability, default-type, fixed-range, and variable-range registers read-only at boot. Retain at most 32 variable pairs; report capacity overflow explicitly without a partial snapshot. Host tests cover feature gating, supported fixed/variable register reads, unsupported fixed ranges, and capacity overflow. `just verify` passed on 2026-10-22; the QEMU serial log reported the live MTRR summary.
- [x] Validate captured MTRR capability/default-type bits, register counts and fixed-range availability, WC support, and variable-range mask/alignment; resolve the Intel SDM Table 11-7 PAT/MTRR combinations for one physical address only when `CR0.CD=0` and `CR0.NW=0`. Host tests cover all 30 documented type pairs and malformed inputs. Boot validates the captured PAT/MTRR state and prints a diagnostic resolution at PA 0; `just verify` passed on 2026-10-22. This policy helper does not establish the cache type of an inherited mapping.
- [x] Add a pure range-level PAT selector that returns an index only when it yields the requested effective type across every fixed/variable MTRR transition in the aligned physical range. Host tests cover variable boundaries, fixed-range transitions, no-uniform-index failure, and malformed range inputs. This remains policy-only and does not inspect live PTEs or aliases.
- [x] Compose range-level PAT selection with validated mapping metadata; bind the selected attributes to the physical extent and use them to encode individual 4 KiB leaves. Host tests cover a range crossing variable-MTRR types, width mismatch, and rejecting attributes for a different extent. This does not inspect inherited PTEs, establish frame ownership, or detect cache aliases.
- [x] Calculate HHDM addresses only for allocator-issued frame tokens whose complete page remains in a validated `Usable` region, with known physical width and checked protocol bounds. `just frame-smoke` passed in QEMU: one frame was written, read, cleared, and returned to the allocator. This relies on Limine's base revision 3 HHDM guarantee and does not inspect live PTEs or validate arbitrary physical addresses.
- [x] Validate the inherited CR3 root's numeric HHDM location only when its page lies wholly in a validated `BootloaderReclaimable` region and address-width arithmetic passes. Host tests reject unknown widths and other region types; `just frame-smoke` reads the 512 root entries in QEMU and confirms the HHDM access.
- [x] Add a bounded read-only 4-/5-level page-table walker with synthetic host tests for translations, permissions, PAT selection bits, 2 MiB pages, and absent entries. The opt-in QEMU probe follows every page in linker-defined text/rodata/data spans and the requested stack span, checking translations and effective cache types for kernel-image/HHDM aliases.
- [x] Add host-tested candidate page-table mapping/unmapping and transactional ownership handling; `just frame-smoke` verifies a separate candidate root can map, walk, unmap, and release one frame without changing CR3. The default boot path separately activates an inherited-root clone after critical translation and kernel-alias permission/cache checks.
- [x] Harden kernel-image HHDM aliases before activation: text/rodata become R/NX and data/BSS become RW/NX. Split inherited 1 GiB/2 MiB mappings as needed while preserving translation and PAT bits. Host tests cover both large-page splits; QEMU verifies every kernel-image alias retains its physical translation, desired permissions, and PAT index.
- [x] Add a 256 KiB BSS-backed global heap with 128 allocation records, first-fit aligned placement, exact-layout free/reuse, deterministic arena/metadata exhaustion, and an explicit prohibition on interrupt-context allocation. Host tests cover alignment, reuse, exhaustion, and invalid frees; the QEMU boot probe exercises the global allocator before entering the shell. The arena is fixed and does not grow from physical frames.

### Required exception/descriptor validation

- [x] Source contains GDT/TSS/IDT setup and normalized stubs for architectural exception vectors 0–31; double fault uses IST1.
- [x] Target-assemble/link and inspect the stubs and descriptor setup; ELF disassembly confirms call-stack alignment and the error-code normalization paths, while compile-time size assertions pin the IDT, TSS, and exception-context layouts.
- [x] Add QEMU fault-injection tests for a controlled page fault and invalid opcode. `just fault-smoke` verifies vector diagnostics, the exact CR2 address, no shell prompt or return marker, and that QEMU remains halted until its timeout; it then restores the default release kernel and ISO.
- [x] Boot the descriptor setup and both tested exception paths in QEMU. These checks cover only the injected page fault and invalid opcode, not all vectors or physical hardware.

**Exit criteria:** met locally on 2026-10-24. `just verify`, `just frame-smoke`, and `just fault-smoke` passed after final review, covering host tests, the target build, active cloned-root boot, frame and candidate-map probes, heap behavior, and fatal page-fault/invalid-opcode diagnostics. The QEMU configuration reported CR4.PGE clear and exercised the CR3 reload path; the PGE-toggle global-TLB path is statically reviewed but was not exercised in QEMU. The active hierarchy preserves Limine's complete reachable mapping graph and hardens the kernel-image HHDM aliases; it is not a clean-room address-space policy, does not reclaim the old root or leaf frames, and has no general active mapping service. Hosted CI passed on the published `dev` state on 2026-11-06; physical-hardware validation remains pending, and the hosted run does not cover today's uncommitted changes.

---

## Milestone 3 — IRQs, time, and kernel scheduling (DONE locally; single-vCPU, SMP deferred)

Do not enable interrupts as a side effect of installing exception gates. IRQ delivery needs its own controller, acknowledgement, masking, ownership, and synchronization design.

### Implementation and remaining work

The current source includes host-tested bounded ACPI parsing and span authorization, a boot-only read-only/NX ACPI reader that copies MADT data into owned state, xAPIC/I/O APIC routing, allocated IRQ dispatch and acknowledgement, a PIT timer, a single-vCPU scheduler with cooperative waits and timer preemption, guarded thread stacks, bounded frame-backed heap growth, and interrupt-driven UART/PS/2 queues. `IrqSpinLock` saves/disables local interrupts and restores the prior IF state; the heap uses it, while scheduler mutations are serialized by local interrupt masking. Timer IRQ assembly saves x87/SSE state before Rust dispatch, and context switches preserve per-context FXSAVE state; AVX/XSAVE remains disabled. On 2026-11-13, `just verify` passed with 130 host tests and BIOS/OVMF coverage for active mapping, timer preemption/FPU state, locks, cooperative waits, and input. SMP is not part of this completed single-vCPU slice.

**Ring 3 prerequisite gate:** the single-vCPU IRQ-safe locking and timer-preemption prerequisites in this milestone are now implemented and validated. This only establishes scheduler progress and local interrupt-safe locking; it does not provide user/kernel isolation, safe syscall entry/return, per-process kernel stacks, or any other Milestone 4 guarantee.

- [x] Use the existing single-vCPU QEMU `q35` configuration with the local APIC and MADT-described I/O APIC; keep legacy PIC routing masked. OVMF smokes observed timer and device IRQ delivery.
- [x] Read bounded ACPI tables through the validated read-only/NX path. The reader checks table bounds/signatures/checksums and copies the required MADT data into owned state; host tests cover malformed tables and span authorization, and OVMF reports the copied MADT.
- [x] Parse the selected machine's MADT topology and interrupt-source overrides. Host parser tests and OVMF boot cover the data used by APIC routing; FADT/HPET/MCFG work remains limited to this milestone's needs.
- [x] Add fixed-capacity IRQ vector ownership, masked-first controller routes, dispatch, spurious/unexpected-vector handling, and EOI. OVMF observed timer IRQ delivery and acknowledgement; input routes are also tested.
- [x] Route an approximately 100 Hz 8254 PIT through the I/O APIC and maintain atomic monotonic ticks. Host tests cover divisor and elapsed-time arithmetic, including fractional-tick rounding drift; OVMF verifies live timer delivery and EOI. Wall-clock time remains separate and is not provided.
- [x] Add bounded wait queues, cooperative sleep/wakeup, and event handoff; host scheduler tests and OVMF `thread-smoke` cover wakeup and timed sleep.
- [x] Establish IRQ-safe lock primitives and broader context-specific locking rules before enabling timer preemption. `src/sync.rs` provides an IRQ-save spin lock that restores the prior RFLAGS.IF state; the heap uses it, while scheduler policy changes mask local interrupts and do not hold a lock across context switches. IRQ handlers remain allocation-free and do not acquire the heap lock. Host tests and the OVMF thread smoke validate lock operations and both enabled/disabled IF restoration.
- [x] Implement owned-frame active map/unmap with explicit mapping/cache policy, transactional rollback, and local TLB invalidation. Host tests cover failure rollback; `active-map-smoke` passed live mapping, access, invalidation, and reclamation in QEMU.
- [x] Extend the 256 KiB bootstrap heap with a bounded 1 MiB frame-backed, demand-mapped region. Host tests cover growth, reuse, and failed growth; `thread-smoke` observed bootstrap exhaustion, growth, and reuse.
- [x] Keep allocator operations out of IRQ/exception handlers; handlers use bounded, allocation-free work, and the heap contract explicitly forbids IRQ-context allocation. The IRQ-save heap lock prevents local interrupt reentrancy, but does not make allocation appropriate in handlers. Exhaustion is fallible at the allocator boundary.
- [x] Keep bootloader-reclaimable and ACPI memory, the active bootstrap stack, and Limine's inherited page-table root reserved; the active cloned root retains its owned table frames and does not reclaim the old root or inherited leaf frames.
- [x] Add single-vCPU cooperative threads with owned guarded stacks, lifecycle, yield, event wait/wakeup, timed sleep, and context-switch tests. The OVMF thread smoke passed these paths.
- [x] Add single-vCPU PIT timer-driven preemption after locking, stack, timer, wait-queue, and interrupt-return invariants have deterministic tests. The OVMF `thread-smoke` verifies two non-yielding workers both run, checks x87/SSE state survives asynchronous preemption, and validates the IRQ-save lock's IF behavior. Timer EOI is issued before a context switch; IRQ/exception handlers remain bounded and allocation-free. SMP remains a separate later sub-milestone.
- [x] Implement interrupt-driven UART RX and PS/2 raw-scancode queues with bounded buffers and scheduler event wakeups; preserve polling fallback. OVMF `input-smoke` sends a shell command over UART and verifies a PS/2 make scancode after the shell blocks for input.

**Exit criteria:** met locally for the single-vCPU scope. `just verify` passed on 2026-11-13, covering host tests, target check/build, BIOS/OVMF boot, APIC routing/PIT EOI, active mapping/TLB behavior, guarded stacks, cooperative waits, non-yielding timer preemption, FPU-state preservation, IRQ-save lock IF restoration, and UART/PS/2 wakeups. IRQ/exception handlers remain allocation-free. SMP, physical-hardware validation, and userspace are still out of scope.

---

## Milestone 4 — isolated processes and syscall ABI (DONE locally; bounded single-vCPU scope)

Userspace begins only after page tables, exception handling, scheduling, and controlled memory allocation are trustworthy. The syscall ABI is a product interface and must not emerge accidentally from internal functions. Milestone 3's single-vCPU IRQ-safe locking and timer-preemption gate is locally validated; this enables scheduler progress but does not by itself make user code isolated or safe. SMP remains outside this milestone.

### Planned work

- [x] Decide and document the initial x86_64 user-entry/syscall mechanism, register convention, selector/MSR setup, per-CPU state requirements, and safe return path. The design uses a DPL-3 `int $0x80` gate and validated `IRETQ`, with no syscall MSRs or `SWAPGS`. Vector `0x80` is excluded from the device allocator; the GDT installs asserted Ring 3 selectors, and the gate saves GPR/x87/SSE state and sanitizes return flags. The bounded runtime exercises entry/return and mapping-aware return checks on per-task entry stacks; execution remains cooperative rather than general-purpose scheduling. Revisit the entry model if per-process stacks or SMP requirements change.
- [x] Define per-process address-space construction without deep-cloning the entire kernel page-table tree for every process. The design shares validated supervisor-only upper-half subtrees, keeps lower-half tables and user frames process-owned, and specifies kernel-owner lifetime, teardown, permission, and local TLB rules. Implemented and host/QEMU validated for the bounded process-root path; broader isolation and curated kernel mappings remain future work.
- [x] Complete the initial user/kernel page-permission and process-owned address-space path, including teardown and local TLB invalidation rules. The implementation shares validated supervisor-only kernel entries, maps/unmaps private lower-half user frames, retains executable/writable metadata, validates the initial entry and writable NX stack, and destroys the root only after switching away. Host tests cover ownership and rollback; `just verify` validates one activation/return/teardown cycle and frame-count restoration in QEMU. The bounded process set, reusable/reclaimed TSS entry stacks, and scheduler-owned guarded task-stack reclamation are validated by process and fault QEMU smokes; general scheduling, curated kernel mappings, and broader isolation guarantees remain future work.
- [x] Complete copy-in/copy-out semantics for the initial implemented syscall set. Frame-token-based helpers preflight ranges and permissions; bounded `write` and `wait` use them. Host tests cover cross-page copies, permissions, partial writes, and descriptor errors. `just process-smoke` verifies invalid write/status pointers return `-EFAULT` without kernel corruption or consuming the child, then successfully copies status and reaps after the real child exits. QEMU fault smokes verify CPL3 termination and fatal CPL0 separation for #PF/#GP/#UD/#DE. Transfer semantics for future syscalls remain pending.
- [x] Specify v1 version discovery, initial syscall numbers/argument meanings, fixed-width layouts, negative error encoding, bounded partial-write/copy behavior, wait semantics, no-restart policy, and append-only compatibility before exposing calls. The contract is documented in `docs/architecture/syscall-abi.md`; host-tested decoding and the dedicated gate/stub are implemented. The bounded runtime supports ABI-version, descriptor-authorized write, close/dup, user-originated spawn, wait, one-page/multi-page mmap/munmap, exec, and exit. Init can create up to three cooperative children from copied user ELF images; process smokes also verify nested spawn, copyout retry, slot reuse, and exit/reap. This validates the bounded cooperative runtime; general scheduling and interruption remain future work. Future read/open, general file-object semantics, signals, and clocks need implementation/specification.
- [x] Implement and validate the bounded initial process lifecycle and descriptor-table semantics: create/load, exit, wait, close, duplication/inheritance, and cleanup for init and up to three children. `just process-smoke` exercises fixed task/PID capacity rejection, malformed-image and invalid-source rejection, immediate source unmapping, status-copyout retry, root reclamation only after successful copyout, wait/reap, descriptor operations, and final frame restoration. The fixed-capacity table inherits console streams, supports close/dup with lowest-free descriptor allocation, clears handles on exit, and returns `EMFILE` on exhaustion; host tests cover defaults, inheritance, duplicate independence, invalid/closed entries, slot reuse, capacity, and exit cleanup. The lifecycle supports child-originated spawn, `exec`, generation-safe reuse, and reusable TSS entry stacks within a fixed four-process capacity. General file-object ownership and unbounded task/PID capacity remain out of scope.
- [x] Integrate and validate a bounded static ELF64 loader and execution path. The allocation-free parser validates `PT_LOAD` bounds, alignment, permissions, lower-half ranges, overlaps, file bounds, and executable entry points. `process::prepare_user_program` creates a private root, loads a validated image, reserves an unmapped guard, maps a zero-filled RW/NX stack of 1–16 pages, and validates the initial Ring 3 IRET frame. Syscall 10 invokes this path from a copied user buffer; QEMU runs three spawned children with two-page stacks and rejects a fourth child at the fixed capacity. Host tests cover malformed/partial loads, injected page-table preparation/cache failures, every remaining-frame budget below success, and process-root metadata exhaustion. The bound is deliberate: at most four processes (init plus three children) may be active, and the same preparation path supports default-boot init, spawn, and `exec`. Future application naming/resource conventions remain for a later userland milestone.
- [x] Complete and validate the initial user-mode exception policy. The installed process runtime terminates noncritical CPL3 faults with status `128 + vector`, while kernel-origin faults and NMI/#DF/#MC remain fatal. QEMU exercises #PF/#GP/#UD/#DE from CPL3 and #PF/#GP/#UD/#DE from CPL0; this does not provide recovery for arbitrary kernel accesses or all architectural vectors.
- [x] Define bounded user virtual-memory regions, stack/guard behavior, and an anonymous allocation interface before running the controlled user programs. The loader and spawn path reserve ELF segments, a bounded 1–16-page initial stack, and an unmapped guard; `UserRegionTable` tests cover first-fit anonymous reservations, overlap, overflow, invalid ranges, and capacity exhaustion. The ABI maps zero-filled RW/NX pages and exact anonymous regions up to 1 MiB; QEMU checks cross-page access, partial-unmap rejection, stale-address `EFAULT`, and teardown/frame restoration. Host tests cover preparation rollback, sub-success frame exhaustion, and process-root/mapping/table metadata exhaustion; QEMU covers invalid spawn pointers, malformed ELF rejection, three spawned processes, fixed-capacity rejection, two-page stack zeroing, and source unmapping before execution. Individual PTE writes remain infallible under the current backend contract, so mid-write injection is not applicable. Dynamic stack growth and a general-purpose runtime remain future work.
- [x] Complete a small, `no_std`-friendly shared userspace runtime crate for process entry, syscall wrappers, panic handling, common I/O/formatting, and a user allocator backed by the anonymous mapping interface. The `crates/rustix-user` workspace crate supplies typed syscall wrappers, `run_main`, panic reporting, short-write-safe output, allocation-free formatting, and an opt-in spinlock-protected size-class allocator backed by one-page mmap calls. Host tests cover the allocator's alignment, reuse, class separation, and exhaustion behavior; `rustix-init` opts in and validates `Vec`/`Box` allocation in `just process-smoke`. The allocator supports requests through 2048 bytes with alignment no greater than 2048, and retains mapped pages until process teardown. This is not a general userspace process runtime: independent downstream-app integration and general process scheduling remain outstanding.
- [x] Complete the first controlled user-visible target: a reproducibly built minimal `no_std` `rustix-init` loaded from a non-filesystem source. `just process-smoke` runs init in Ring 3; init copies a separately compiled child ELF into user memory, spawns three children through syscall 10, verifies fourth-child capacity rejection, unmaps the source before execution, validates child status 7 with copyout retry and per-child root reclamation, then exits with status 42 for kernel wait/reap. Default boot launches init; the process smoke additionally exercises bounded nested spawn and `exec`. A general-purpose process-launch service remains future work. Persistent filesystem loading and ordinary command utilities follow in Milestones 5 and 6.
- [x] Extend adversarial coverage for the implemented bounded process/syscall path. Host tests cover pointer-range overflow, invalid mappings and permissions, invalid write descriptors, malformed/partially failed ELF loads, preparation rollback after injected table/cache failures and sub-success frame exhaustion, multi-page stack clearing, and process-root/mapping/private-table metadata exhaustion with ownership-preserving failures. `just process-smoke` covers bad spawn pointers, malformed user ELF, three child tasks and capacity rejection, zeroed multi-page stacks, source unmapping, wait-copyout retry, root retention on failed copyout, per-child root reclamation after successful waits, user/kernel fault separation, process teardown, and frame restoration. The separate fault smoke covers CPL3 termination and kernel-fatal separation, including malformed syscall-return termination. Mid-PTE-write injection is not applicable under the infallible write contract; general file-object semantics and unbounded process scheduling remain out of scope.

### First user-visible target

A small controlled `init` process should start from a reproducible image, write through a descriptor, exit with a status, and be waited on by a kernel test harness. Do not claim userspace or process isolation from ring-0 tasks that merely use process-shaped structs.

**Exit criteria: met locally for the bounded single-vCPU Milestone 4 scope.** The default boot launches an isolated Ring 3 init using a versioned syscall subset. Host and QEMU coverage exercise invalid user pointers, process teardown, image validation, source unmapping, wait/status-copyout retry, multi-page stack initialization, per-child root reclamation, nested spawn, generation-safe slot/TSS-stack reuse, `exec` replacement, and normal-boot behavior. `just user-fault-smoke` also validates that a malformed syscall-return frame (`RSP = 0`) terminates the process with status 141, is waited/reaped, tears down its root, and leaves the kernel alive. The implementation is bounded to four concurrent processes, cooperative execution with IF disabled, and a shared Limine-derived kernel mapping; this does not provide general scheduling, curated kernel mappings, SMP, or physical-hardware validation. `just verify` passed on 2026-11-24 with 195 kernel host tests, target check/build, BIOS/OVMF boot, scheduler/input smokes, process lifecycle coverage, and CPL3/CPL0 fault coverage including malformed syscall-return termination. Individual PTE-write failure injection is unsupported by the infallible backend contract.

---

## Milestone 5 — VFS, storage, and device ownership (DONE locally for bounded q35/OVMF scope)

Keep the current RAM filesystem as a bootstrap/test implementation. Persistence and device drivers require explicit block ownership, error handling, and recovery behavior. Split this milestone into M5a (PCI/DMA, block I/O, and a read-only/basic VFS slice) and M5b (writable storage, permissions, and platform services) so each checkpoint has a bounded validation target.

### M5a — PCI/DMA, block I/O, and read-only/basic VFS

- [x] Define VFS node, mount, path, metadata, and read-only file-descriptor contracts independently of a particular disk format. The bounded router uses absolute paths and immutable mount borrows; process/syscall integration remains a separate gate.
- [x] Preserve volatile RAMFS as a test backend; host tests cover mount/path errors, fixed-capacity exhaustion, partial reads, stale node IDs, and descriptor lifetime/offset behavior.
- [x] Establish bounded PCI/device discovery, including checked ACPI MCFG handling where required, before adding PCI-backed devices. Keep discovery separate from individual driver policy. Boot validates complete MCFG windows, temporarily maps ECAM pages read-only/UC, reads 16-byte function headers, and removes the borrowed mappings. The 2026-12-01 OVMF smoke observed six functions across 256 buses. BAR probing/assignment and capability traversal remain excluded; the separate opt-in QEMU path reads one firmware-assigned I/O BAR and performs only the selected virtio-blk configuration required for its smoke.
- [x] Define DMA buffer ownership, address translation, cache assumptions, reset, and error handling before device DMA. The host-tested `DmaBuffer` enforces address masks and CPU/device ownership; the QEMU-only virtio-blk path asserts coherent identity DMA, uses allocator-owned frames, and returns tokens only after completion or confirmed reset plus bus-master disable. It does not provide IOMMU isolation or non-coherent cache maintenance.
- [x] Define a bounded read-only block-device request contract with geometry, range/alignment/size validation, and timeout/device-error variants in `src/block.rs`; host tests exercise validation and error propagation.
- [x] Add a QEMU-supported block-device driver on the shared PCI/DMA foundations, including bounded completion polling, unsupported-request error handling, timeout reset, and fail-closed DMA token reclamation. The legacy virtio-blk path is restricted to a selected segment-0 transitional device with a firmware-assigned I/O BAR.
- [x] Choose and document the first on-disk filesystem format before implementing writable storage. [`storage.md`](../architecture/storage.md) specifies ROFS v1 byte order, 512-byte blocks, metadata/checksum bounds, corruption behavior, and read-only semantics. M5a uses a raw image starting at LBA 0; partition discovery is not implemented.
- [x] Test read-only mount, lookup, and read behavior against a deterministic image, including malformed metadata and I/O errors. Host tests cover parser and backend failures; `just storage-smoke` verifies QEMU block reads, mount, nested lookup, sector-boundary data, device-error reporting, and timeout/reset reclamation. No on-disk write operations are exposed; volatile RAMFS remains the writable test backend.
- [x] Define the VFS read-only descriptor contract: bounded open slots, independent offsets, shared offsets across `dup`, close, and EOF behavior are host-tested. Process/syscall filesystem integration remains a separate gate and is not exposed in M5a.

### M5b — writable filesystem, permissions, and platform services

M5b's bounded q35/OVMF QEMU scope was locally validated on 2026-12-04. Ordinary `just run` provisions a disk only on first creation, mounts persistent RWFS when available, and exposes the distinct `pfs` namespace while ordinary paths remain volatile RAM. `just storage-boot-smoke` passed: it wrote and read a file through Crabshell, cold-started a fresh QEMU process, and verified the file after RWFS remount. `src/rwfs.rs` implements a persistent 64-inode schema, owner/group/mode checks, atomic whole-file replacement, and checkpoint recovery; extents and tombstoned inode slots are not reclaimed. The current disk driver remains QEMU q35/OVMF-only, the filesystem is not integrated through generic VFS or process syscalls, and writable-volume flushing is not connected to normal ACPI power transitions. The ACPI probes cover no-volume transitions only. Physical-media support, in-guest RWFS power-transition recovery, and power-loss validation remain pending. The experimental CSPRNG and CMOS RTC have bounded implementations and QEMU/host coverage, but are not production-security or physical-hardware claims.

- [x] On detected corruption, report the failure and refuse writable mounting rather than attempting automatic repair. The checkpoint mount returns an error when no valid snapshot remains and falls back to a valid older snapshot read-only; host tests cover both cases and verify device I/O errors propagate. Plan a separate offline checker/repair tool; no automatic repair is attempted.
- [x] Define crash-safe atomic replacement or equivalent transactional behavior for critical files such as account metadata and credentials. RWFS whole-file replacement writes fresh append-only data and flushes it before checkpoint publication; host failure-injection tests remount after each write/flush cut and observe only the old or new file (recovery-evidence scope: [`storage.md`](../architecture/storage.md)). The QEMU smoke also verifies persistence across a cold process restart; RWFS persistence recovery across an in-guest ACPI reboot remains untested.
- [x] Define explicit no-space errors and partial-write behavior. Never silently discard or overwrite existing user data to recover space.
- [x] Add persistent write/read/remount and failure-injection integration tests; never claim persistence from an in-memory cache alone. Host tests cut each replacement write/flush boundary and verify old-or-new recovery; `just storage-rwfs-smoke` prepares a file on a disposable disk and verifies it after remount in a second OVMF boot using a fresh QEMU process (recovery-evidence scope: [`storage.md`](../architecture/storage.md)).
- [x] Define the planned top-level filesystem layout: `/home`, `/root`, `/etc`, `/usr`, `/dev`, `/proc`, `/sys`, `/tmp`, `/var`, `/run`, `/mnt`, `/media`, and `/boot`, plus `/usr/sbin`. Document that `/proc` and `/sys` are future virtual interfaces, `/dev` exposes device interfaces, `/tmp` and `/run` are volatile, and mount-point and boot-file usage depends on later storage/boot design.
- [x] Specify filesystem ownership and permission metadata. RWFS persists owner/group/mode, applies default creation modes and umask, and checks owner/group/other read, write, and execute access. `set_mode` is limited to the inode owner or UID 0. Remove and non-replacing rename enforce parent write+execute permissions and sticky-directory ownership (UID 0, directory owner, or entry owner); tests exercise a `01777` directory and confirm unrelated users cannot remove or rename another user's entries. The same policy supports `/tmp` and later `/home/Public/`; generic VFS/syscall integration remains future work.
- [x] Specify that `/etc` and `/usr` are root-owned and writable only by root, while normal users may read configuration and execute permitted programs. Keep readable account metadata separate from a root-only credential file containing password hashes. Reserve `/usr/Apps` for globally installed `.app` GUI applications and `/usr/bin` for globally installed extensionless command-line tools; `/usr/sbin` is reserved for system-administration tools if needed.
- [x] Provide a software CSPRNG before password hashing or security-sensitive random values. `src/random.rs` wraps ChaCha20, bounds output requests and reseeds, and returns explicit errors without predictable fallback; the RDSEED backend is CPUID-gated, bounded-retry, and performs basic repeated-word/all-zero checks. Host tests cover deterministic stream behavior, initialization failure, unavailable entropy, oversized requests, and fail-closed reseed behavior. `just random-smoke` validates RDSEED initialization and output under QEMU `-cpu max`; normal QEMU boot without RDSEED reports the service unavailable. This uses one current hardware seed source, is not independently entropy-diverse or physically validated, and is not a production-security claim.
- [x] Provide wall-clock time before persistent audit logs require calendar timestamps. The early-boot CMOS RTC reader takes bounded stable snapshots and converts BCD/binary, 12/24-hour values to Unix seconds under the documented assumption that the RTC is configured to UTC; its two-digit year uses a 1970–2069 pivot. Invalid or unavailable RTC data is reported without halting or inventing a fallback. PIT monotonic time remains the source for elapsed-time and timeout calculations. Host conversion tests and `just wall-clock-smoke` validate the pure policy and QEMU/OVMF success path; physical RTC accuracy, timezone configuration, and unavailable-hardware behavior remain unvalidated.
- [x] Validate bounded shutdown/reboot operations and flush-before-transition failure behavior. FADT/DSDT parsing, host flush-order tests, and isolated no-volume OVMF/QEMU probes passed locally as part of `just verify` on 2026-12-04. This does not yet flush the RWFS mount during a normal transition; physical hardware and persistence across in-guest RWFS reboot remain unvalidated.
- [x] Make persistent RWFS available to the normal interactive QEMU boot and Crabshell, with safe first-run provisioning, explicit RAM-versus-disk messaging, and a cold-restart smoke that proves a file written through `pfs` survives. `just storage-boot-smoke` passed locally on 2026-12-04: it provisions a disposable blank image, exercises `pfs write`/`pfs cat` in normal Crabshell boots, restarts QEMU, and verifies the committed file after remount. Existing images are not autoformatted; mount failures are reported and fall back to the RAM shell.

**M5a exit criteria:** met locally on 2026-12-01 for the bounded q35/OVMF QEMU path. PCI discovery, DMA ownership, successful block reads, unsupported-request errors, suppressed-notify timeout/reset, read-only ROFS image mount/lookup/read, malformed metadata, I/O errors, and frame reclamation are validated. Process/syscall integration and physical-hardware support remain out of scope; no writable mount is implied.

**M5b exit criteria:** met locally on 2026-12-04 for the bounded QEMU q35/OVMF scope. `just verify` and `just storage-boot-smoke` passed; the normal interactive QEMU path mounted RWFS, exposed persistent `pfs` operations distinct from volatile RAM commands, and preserved a `pfs`-written file across a cold QEMU process restart and remount. The ACPI power probes validate only transitions with no writable volume mounted; normal-transition RWFS flush integration, in-guest power-transition recovery, physical media, and power-loss behavior remain future validation. Generic VFS/process-syscall integration and user-space filesystem utilities remain outside M5b and belong to later work.

---

## Milestone 6 — initial userspace and command-line utilities

Crabshell is currently an in-kernel parser/frontend. The long-term terminal application should reuse its parser model without linking kernel internals or bypassing syscalls.

The planned filesystem layout is illustrated below. This is a directory-layout proposal, not a claim that these paths or services are implemented; `/dev`, `/proc`, and `/sys` are intended system interfaces, while `/tmp` and `/run` are volatile.

```text
/
├── boot/
├── dev/
├── etc/
├── home/
│   ├── Public/  (created when a second account is added)
│   └── test/
│       ├── Apps/
│       ├── Desktop/
│       ├── Documents/
│       ├── Downloads/
│       ├── Pictures/
│       ├── Videos/
│       ├── .bin/
│       ├── .config/
│       └── .local/
├── media/
├── mnt/
├── proc/
├── root/
├── run/
├── sys/
├── tmp/
├── usr/
│   ├── Apps/
│   ├── bin/
│   └── sbin/
└── var/
    └── log/
```

### Planned work

#### M6a — standalone Rust application path

**Groundwork (2026-12-09; M6a exit criteria met — see steps below):** the separate `crates/librustix` SDK crate now exists with a documented application-facing surface (checked entry, console formatting, exit/spawn/exec/wait, panic reporting, allocator), and the standalone `crates/rustix-hello` sample builds outside the kernel build via `just sdk-build`. The kernel payload build compiles the same sample source against the SDK rlib, and `just process-smoke` runs it in QEMU through the existing spawn-from-memory path (distinct markers, exit status 24 waited/reaped by init, normal boot included). Executable search, environment, current directory, and filesystem-backed launch remain pending: ABI v1.2 `open`/`read`/`spawn_path`/`exec_path`, their error numbers, and descriptor/current-directory semantics are specified in [`syscall-abi.md`](../architecture/syscall-abi.md) but return `-ENOSYS` until implemented against RWFS. Step 1 of that slice landed 2026-12-09: `ProcessTable` now models generalized descriptors (console streams plus reference-counted open file descriptions sharing one offset across `dup`, spawn inheritance, and exit cleanup) and a per-process normalized absolute current directory inherited on spawn, all host-tested with no new syscall dispatched yet. Step 2 landed 2026-12-09: numbers 12–15, errors 13–17, and host-tested decode/wrappers in `rustix-user`/`librustix` (path syscalls take NUL-terminated paths); the dispatcher still returns `-ENOSYS` for them and `ABI_MINOR` stays 1 until the RWFS dispatch step. Step 3 landed 2026-12-09: RWFS path resolution (`resolve_path`/`resolve_parent` with directory execute checks) is host-tested, and normal boot now mounts RWFS before the userspace runtime with the mount threaded into every process syscall context, ready for dispatch. Step 4 landed 2026-12-09: dispatch is implemented on RWFS (`open` with create/truncate, `read`, file `write` by bounded read-modify-replace, `spawn_path`, `exec_path`; `-ENOTSUP` without a mounted volume), `ABI_MINOR` is now 2, and `just sdk-fs-smoke` proves init writing the SDK sample to RWFS and spawning it by path on first boot and from the persisted file on a cold-restart second boot. Step 5 landed 2026-12-09: descriptor 0 reads serial terminal input nonblocking (IRQ queue, then direct UART poll under IF-clear dispatch; `0` when nothing is queued), proven by `just fd0-smoke` with a socket-supplied line echoed by a Ring 3 reader; with that, the filesystem-launch bullet below is complete. Step 6 landed 2026-12-09: `chdir`/`getcwd`/`mkdir` (16/17/20, plus `EEXIST` error 18), the argv/environment initial-stack layout with `spawn_path_argv`/`exec_path_argv` (18/19, ABI minor 3), slash-less executable search (`/usr/bin`, then `/bin`), and exec-by-path proof inside `just sdk-fs-smoke`; with cwd now user-settable and argv/environment established, M6a's remaining bullets are complete. Storage-default decision (2026-12-09): when that implementation lands, persistent RWFS becomes the default root filesystem for shell and syscall paths, replacing today's RAM-first/`pfs`-namespace split; the volatile `RamFs` is retained as an optional backend reached only through an explicit planned `ramfs` command (and as a clearly labelled fallback when no persistent volume mounts), never as the silent default. The remaining bullets below therefore stay unchecked.

- [x] Build on the minimal `init` process and syscall/runtime foundations from Milestone 4. Establish executable search, environment, current directory, descriptor inheritance, and process startup rules using the VFS. (Completed 2026-12-09: cwd with `chdir`/`getcwd`, descriptor inheritance across spawn/exec, argv/environment initial-stack layout, and fixed slash-less search `/usr/bin` → `/bin` — configurable user `PATH` and login environment remain M6b shell work, as does blocking TTY input.)
- [x] Create an initial Rust-only Rustix SDK as a separate workspace crate, independent of kernel internals and the bundled `rustix-init` payload. The SDK may build on the lower-level `rustix-user` syscall-wrapper crate, but must expose its own documented application-facing surface. Package the supported target/build configuration, linker/startup requirements, and a reproducible way to build a standalone Rust application outside the kernel build and run it through the normal application-launch path. Validate with a sample app and an end-to-end build/load/run test. Go, Java, C/C++, and other toolchains require separate compiler/runtime/ABI work and are deferred. (Completed 2026-12-09: `librustix` + `rustix-hello`, `just sdk-build` standalone build, and QEMU build/load/run via spawn-from-memory, spawn-by-path with argv, executable search, and exec-by-path in `just process-smoke`/`just sdk-fs-smoke`.)
- [x] Specify and implement filesystem-backed process launch before user tools run from the system image. (Completed 2026-12-09 in steps 1–5 above: descriptors/cwd, decode/wrappers, RWFS resolution+mount plumbing, dispatch, and descriptor-0 input; validated by `just sdk-fs-smoke` and `just fd0-smoke`.) ABI v1 has no `open`/`read`, descriptors 1–2 are console streams only, descriptor 0 has no input read, and `spawn`/`exec` accept ELF images from user memory; the M6 exit criteria require tools to run from a reproducible filesystem image. Add append-only ABI calls for file open/read/write (including create/truncate semantics) and terminal input (`read` on descriptor 0), plus file-backed exec or spawn-by-path, VFS-backed file descriptors for RWFS, and per-process working-directory/path resolution. RWFS is the default root filesystem for these calls; volatile `RamFs` remains an optional explicit backend (planned shell `ramfs` command, later volatile mounts such as `/tmp`/`/run`, and a banner-labelled no-volume fallback), not the default, because its 1 KiB file cap cannot hold executables and its contents do not survive reboot. Update `docs/architecture/syscall-abi.md` before implementing; do not repurpose existing syscall numbers.

**M6a exit criteria: met locally on 2026-12-09.** The separate SDK crate builds a standalone Rust application reproducibly outside the kernel build (`just sdk-build`), and that application loads and runs through the documented application-launch path — including launch from a filesystem path — with end-to-end tests (`just process-smoke`, `just sdk-fs-smoke`, `just fd0-smoke`). Only interfaces backed by implemented Rustix services are exposed. Remaining M6a-adjacent work is M6b scope: configurable `PATH`/login environment, blocking TTY reads, accounts, and the userspace shell.

#### M6b — user accounts, shell, and command-line environment

**Begun 2026-12-10 (step 1):** per-process credentials now live in `ProcessTable` (kernel-created initial process is root 0/0 as an interim identity, inherited on spawn, preserved across `exec`, changeable only by kernel dispatch via `set_credentials` — no userspace syscall), and all RWFS dispatch (`open`/`read`/file `write`/`spawn_path`/`exec_path`/`chdir`/`mkdir`, executable search) now authorizes with the calling process's credentials instead of a hard-coded root. Host tests cover inheritance/replacement/exit retention; QEMU smokes (`process-smoke`, `sdk-fs-smoke`) are unchanged because every current process is still root. Step 2 landed 2026-12-10: account storage formats and first-boot provisioning in `src/accounts.rs` (documented in [`accounts.md`](../architecture/accounts.md)) — `/etc/passwd` (0644) and root-only `/etc/shadow` (0600) with disabled password state, root plus first regular administrator `rustix` (UID/GID 1000), private `/home/rustix` skeleton (0700) and `/root`, created idempotently at RWFS mount and host-tested including remount persistence; the second `sdk-fs-smoke` boot against the same volume exercises the already-provisioned path. Step 3 landed 2026-12-10: password hashing is implemented in `accounts.rs` as PBKDF2-HMAC-SHA256 (600,000 iterations, 16-byte CSPRNG salts, in-tree SHA-256/HMAC with FIPS/RFC known-answer tests, constant-time verify) — chosen over Argon2id for v1 because it is memoryless within kernel dispatch; Argon2id remains the documented future `set2` direction once frame-backed scratch exists. No caller sets passwords yet, so provisioned accounts stay disabled. Step 4 landed 2026-12-10: kernel-mediated `verify_credentials` (21) and root-only `set_password` (22) syscalls (ABI minor 4) — the kernel reads the shadow store itself, verifies with failure counters/delays, refuses direct root login, and adopts the verified identity as the caller's credentials on success; plus the `rustix-login` userspace program, proven by `just login-smoke` (wrong then correct password over the serial socket, uid adoption, shadow denial afterwards, exec of the installed sample). Step 5 landed 2026-12-10: account lifecycle kernel operations (`create_account`/`remove_account`/`set_account_admin`, syscalls 23–25, root-only, home skeleton owned by the new account via a new root-only `Rwfs::set_owner`) and `sudo_exec` (26: administrator check, in-kernel password re-verification with shared failure delays, `/var/log/sudo.log` audit append, trusted absolute paths only, credential restore on failed exec; ABI minor 5), plus the `rustix-userctl` tool (`create`/`passwd`/`remove`/`admin`). `just sdk-fs-smoke` now also proves userctl creation and a wrong-then-right sudo exec by a verified alice child. The RWFS commit path was slimmed (5152-byte encode buffer + root-record-only stale check instead of two stacked 32 KiB buffers) after QEMU double faults on the 96 KiB entry stack. Step 6 landed 2026-12-10: the kernel-shell default flip — ordinary Crabshell paths now run on persistent RWFS when mounted (starting in `/home/rustix`, with `chdir`-normalized cwd, `write`/`append`/`cp`/`mv` bounded to 8192-byte shell transfers), the transitional `pfs` namespace is removed (parser rejects it), and the retained volatile RamFs is reachable through the explicit `ramfs` command namespace plus the labelled no-volume fallback; `just storage-boot-smoke` proves ordinary-path persistence across a cold restart. Step 7 landed 2026-12-10: the userspace shell (`crates/rustix-shell`) — Crabshell-grammar builtins over syscalls (ls/cd/pwd/cat/write/append/cp/mv/mkdir/touch/rm/rmdir/help/clear/exit, `meminfo` explicitly unavailable, `ramfs` explicitly kernel-shell-only), external commands via `PATH` search with slash-less spawn semantics, nonblocking fd0 line editing — plus the supporting syscalls `unlink`/`rmdir`/`list_directory`/`stat`/`seek` (27–31, ABI minor 6) with SDK `File::seek`/`stat`/`list_directory` wrappers. Login now resolves home/shell from `/etc/passwd`, `chdir`s home, and execs the shell with `USER`/`HOME`/`PATH` (`~/.bin` before `/usr/bin`) environment; `just login-smoke` drives a full session (pwd, write, cat, external hello via PATH, exit). Step 8 landed 2026-12-11: command utilities as separate crates — `rustix-cat`/`rustix-ls`/`rustix-mkdir`/`rustix-touch`/`rustix-cp`/`rustix-mv`/`rustix-rm`/`rustix-rmdir`/`rustix-echo` — built by the `build.rs` payload loop, embedded in init, and installed idempotently into `/usr/bin` (byte-compare skip, since RWFS is append-only and rewriting identical payloads every boot exhausts sectors on persistent disks). The shell's `ls`/`cat`/`cp`/`mv`/`mkdir`/`touch`/`rm`/`rmdir` builtins were removed: those grammar names now delegate to external launch (`BuiltinOutcome::External`), leaving `cd`/`pwd`/`write`/`append`/`help`/`clear` as builtins; utilities stream in 1024-byte chunks (no 8192-byte shell transfer cap) and are spawned with 4 stack pages (`ls` overflowed 2 pages in QEMU). Embedding growth raised `MAX_ELF_LOAD_PAGES` 128→192 and `MAX_PROCESS_MAPPINGS` 128→256 (init image now ~151 load pages). `just login-smoke` drives every utility end-to-end (ls/echo/mkdir/cp/cat/mv/rm/rmdir/touch) in the login session. Step 9 landed 2026-12-11: root-only `power_control` (syscall 32, ABI minor 7) — flush-then-transition via the existing validated ACPI S5/FADT-reset path (`src/power.rs` flush-before-power ordering, new `Rwfs::flush_device`), never returning on success (platform off/reset, else halt) — plus `rustix-shutdown`/`rustix-reboot` utilities and a `rustix-sudo` utility (PATH resolution, trusted-path mirror check, no-echo password prompt, kernel-verified `sudo_exec`), so administrators power off via `sudo shutdown` while direct calls from uid 1000 get `-EACCES`. Init's shell/userctl installs became idempotent alongside the utilities (the persistent-power disk filled otherwise). Root slots rose 4→6 (`MAX_PROCESS_ADDRESS_SPACES`; tasks stay 4) because exec's transient replacement root plus the spawner orphan's root could overlap in the sudo-exec path. Adopted orphan zombies now remain supervisor-waitable until the kernel reclaims their process root and task stacks before reusing bounded slots. `just power-smoke` proves denial, a sudo reboot resetting the guest (second boot on the same socket), and a sudo shutdown exiting QEMU. Step 10 landed 2026-12-11: the remaining M6b integration tests — init now verifies `/var/log/sudo.log` contents after its sudo round (both `result=fail` for the wrong-password attempt and `result=ok` for alice's elevation; `just sdk-fs-smoke` waits the marker on both boots); `just storage-boot-smoke` also proves `ramfs` contents vanish across a cold restart while the RWFS note survives (`crabshell: path not found` on the second boot); and new `just login-delay-smoke` proves three wrong passwords exhaust login (exactly three prompts, never verified) and init falls back to the kernel shell — the kernel's 2²⁰ spin delay from the third failure is far below one PBKDF2 verification under emulation, so the test asserts behavior, not wall-clock timing. Step 11 landed 2026-12-11, completing the bounded M6b scope: shell quoting/escaping/history (`crabshell::split_words` with host parser tests — single/double quotes, backslash escapes, concatenated segments; Up/Down history recall in the line editor; both driven end-to-end in `just login-smoke`), plus the process-control primitives (all ABI minor 8): bounded nonblocking kernel pipes (syscall 33, 4096-byte rings, at most 4 live, description-refcounted lifetimes in `ProcessTable`), `kill` (34; SIGINT/SIGKILL/SIGTERM only, default termination delivered at the target's next syscall entry, root-or-same-uid authorization), and nonblocking `try_wait` (35). The init pipe+signal round proves the data path and SIGTERM delivery (wait status 143) inside `just sdk-fs-smoke`. Two runtime facts shape the semantics and are documented in the ABI: user tasks are not timer-preempted while spinning in syscalls (IF is clear in Ring 3), so a polling parent starves its child — the shell therefore blocks in `wait_child`, and `try_wait` is a library primitive for future foreground control rather than a polling loop today; and pipe reads are nonblocking (0 means empty; EOF is indistinguishable in v1). Step 12 landed 2026-12-14: the ABI 1.10 utility expansion — nine syscalls (37–45: rename/chmod/getpid/get_credentials/metadata/clock_time/list_processes/sleep/list_directory_from) with host-tested decode/wrappers; SDK `time` (monotonic/wall clocks + civil conversion), `parse`, `hash` (SHA-256, zlib CRC-32, POSIX cksum CRC), and `mem` (1 MiB anonymous regions) modules plus a paged `walk_tree`; 25 new standalone tools (`editt` full-screen editor, head/tail/wc/grep/find/du/stat/chmod/cksum/sha256sum/base64/env/printenv/whoami/id/date/uname/ps/kill/test/sleep/true/false/pwd, with `test` also installed as `[`), `mv` moved onto the rename syscall (directories included), and `ls -l` long format. Supporting kernel work: an RWFS append-extend fast path (sequential writes extend the frontier extent instead of whole-file replacement per 4 KiB call — without it, installing the enlarged utility set exhausts a 4 MiB volume quadratically), and raised image budgets (`MAX_ELF_LOAD_PAGES` 192→512, `MAX_PROCESS_MAPPINGS` 256→512 with records packed to 16 bytes, `RWFS_MAX_INODES` 64→128 format-compatibly; init embeds 38 payloads at ~376 load pages). `just login-smoke` drives the new tools and two `editt` rounds end-to-end; an init kill-utility round (spawn `sleep`, run `kill` against it) proves signal delivery through the utility. Step 13 landed 2026-12-14: ABI 1.11 process control and shell pipelines — process groups (`set_process_group`/`get_process_group`, 46–47; v1 rules: the caller moves only itself or its children, a nonzero pgid must name a running group leader that is also the caller's child, groups inherit across spawn and survive `exec`), `spawn_path_argv_remap` (48; at most 8 `(source fd, target fd)` pairs applied to the child's inherited descriptor table with all sources validated before mutation — the primitive pipelines and redirection build on), `terminal_ctrl_c_pending` (49; consumes one queued `0x03` byte, the foreground shell's Ctrl+C poll), `kill` negative-pid group signalling, and the `open` append flag (bit 3). The userspace shell gained pipelines and redirection for external commands (`|`, `<`, `>`, `>>`, `2>`, `2>>`): stages run on kernel pipes wired through fd remaps, are grouped under the first stage's process group, and `^C` discards the line at the prompt or SIGINTs the whole foreground group while a command runs. Supporting policy landed with it: by-path launch enforces the execute bit (`Access::Execute`; init repairs embedded payload modes to `0755` on first boot), `/home/Public` is provisioned root-owned sticky `01777` when a second account appears, `/etc`/`/usr` root-ownership write restrictions are host-tested, and `scripts/image-budget.py` (`just image-budget`, inside `just verify`) reports embedded-payload sizes, ELF load pages, sector-rounded bytes, and inode counts against the kernel budgets. Validation on 2026-12-14: `just verify-parallel` (fmt, host tests, target check, and all 18 QEMU smokes) and `just image-budget` passed; the pipeline/redirection/Ctrl+C shell paths are implemented and host-covered but are not yet driven end-to-end by a QEMU smoke. Still deferred beyond M6b: signal handlers/masks, blocking TTY reads and the TTY/PTY abstraction, recovery media (Milestone 11, per its bullet), and `.app` installation (Milestone 12). Step 14 landed 2026-12-21: ABI 1.12 multi-disk management — `src/storage.rs`'s bounded `DiskManager` owns up to 4 driven QEMU transitional virtio-blk devices (PCI-ordered `disk0`… indices, 4 further devices reported unmanaged, excess counted in a boot diagnostic) plus their RWFS state; the first mountable volume is the boot root at `/` and every other formatted volume mounts explicitly. New syscalls 51–54 (`disk_list`/`disk_info` unprivileged with a fixed 304-byte LE record; root-only `disk_mount` at an existing directory and `disk_format` gated by the `RDSKFMAT` confirmation and mounted-disk rejection) sit beside errors 21 `EBUSY`/22 `ENOTFORMATTED`. Path-based filesystem dispatch now routes by longest-prefix canonical match across mounted volumes, open file descriptions record their volume for read/write/seek/dup/inheritance, account and provisioning operations stay anchored to the boot root, `rename` refuses cross-volume moves, and `power_control` flushes every mounted writable volume before shutdown/reboot. The `rustix-diskutil` crate (`/usr/bin/diskutil`: `list`/`info`/`mount`/`format <disk> rwfs --yes`) is embedded and installed by init, with typed `librustix::disk`/`rustix-user` wrappers. Validation on 2026-12-21: host tests (385 workspace), target check with and without `qemu-storage`, `just image-budget`, `just diskutil-smoke`, and `just verify-parallel` (fmt, host tests, target check, and all 21 QEMU smokes including `smoke`, `storage-boot-smoke`, and `diskutil-smoke`) — a two-disk OVMF session proving list/info, missing-confirmation and non-root denials, sudo format of a blank disk, mount at an existing directory, chmod/write/cat/ls routed to the second volume, and `-EBUSY` reformat rejection for the data disk and boot root. Still deferred: unmount, partition tables, non-virtio or physical devices, and in-guest ACPI-reboot persistence of mounted secondary volumes.

- [x] Design a local-account and privilege model. Reserve UID/GID 0 for root, IDs 1–999 for future system/service accounts, and assign regular users IDs starting at 1000; initially give each user a primary group with the same ID. Use local username/password authentication, with a reviewed password-hashing implementation, a unique salt, and the Milestone 5 CSPRNG; Argon2id is a candidate, but exact implementation and parameters require a later security review. Never store plaintext passwords. (Completed 2026-12-11: steps 1–3 — per-process credentials, `/etc/passwd`/`/etc/shadow` formats, and PBKDF2-HMAC-SHA256 hashing with CSPRNG salts; Argon2id remains the documented future `set2` direction.)
- [x] Create the first regular account through installation or first-boot setup and grant it administrator privileges. Later accounts are standard users by default; root can explicitly grant or revoke administrator status. Run a text login prompt on the serial/terminal console and start the shell under the authenticated user's identity. Do not permit direct root login during normal operation; GUI login is deferred to the GUI milestone. The login prompt is itself a userspace program; because `/etc/shadow` is root-only, credential verification must go through the kernel-mediated privilege mechanism below (or an equivalent root login service), not by reading the credential file as the user. (Completed 2026-12-11: steps 2 and 4 — first regular administrator provisioned disabled at first boot, password set via `set_password`, text login (`rustix-login`) starts the shell under the authenticated identity and refuses direct root login.)
- [x] Create `/home/{username}/` for each regular user and `/root/` for the root account. Give regular-user homes `Apps/`, `Desktop/`, `Documents/`, `Downloads/`, `Pictures/`, `Videos/`, `.local/`, `.config/`, and `.bin/` directories. Homes and newly created files are private by default. Use owner/group/other read, write, and execute permissions initially; defer ACLs. (Completed 2026-12-11: step 2 — `/home/rustix` skeleton subdirectories and `/root/`, created idempotently at RWFS mount.)
- [x] Create `/home/Public/` when a second account is added. All users may read it and add files; only a file's owner or root may change or remove that file. Implement and test this with sticky-directory semantics rather than ordinary `rwx` bits alone. (Completed 2026-12-14: step 13 — `ensure_public_directory` provisions `/home/Public` root-owned `01777` when a second account is created and leaves an existing directory untouched; sticky add/remove semantics are host-tested in `accounts::tests`, building on the RWFS sticky-aware remove/rename already validated in Milestone 5b.)
- [x] Keep `/etc` and `/usr` root-owned and writable only by root. Normal users may read configuration and execute permitted programs. Store readable account metadata separately from password hashes, which must be in a root-only credential file. Global `.app` files go in `/usr/Apps/`; global extensionless command-line tools go in `/usr/bin/`. (Completed 2026-12-14: steps 2–4 established `/etc/passwd` (0644) versus root-only `/etc/shadow` (0600); step 13's host test asserts `/usr`, `/usr/bin`, `/usr/Apps`, and `/etc` stay root-owned `0755` with non-root creation denied, and launch enforces the execute bit.)
- [x] Provide a root-only `userctl` command-line tool for creating, disabling, removing, and administering accounts, changing passwords, and granting or revoking administrator privileges. Account removal disables login but preserves the home directory unless file deletion is explicitly requested. (Completed 2026-12-11: step 5 — `rustix-userctl` (`create`/`passwd`/`remove`/`admin`) over root-only account syscalls 23–25.)
- [ ] Provide designated, administrator-controlled recovery media that can reset any local account, including an administrator account, without a separate recovery secret in the initial design. This depends on the installer/boot layout, which is Milestone 11 scope; if M6b completes first, land the account-reset policy here and the media mechanics in Milestone 11. Document that this alone does not protect against physical attackers; secure boot and disk encryption are separate future security work.
- [x] Specify a kernel-mediated privilege mechanism for login credential verification, `sudo`, `userctl`, `shutdown`, and `reboot` before implementing them. RWFS does not support setuid/setgid bits, so file permissions alone cannot grant root execution; define how the kernel authorizes a privileged operation on behalf of an authenticated administrator and how the invoking identity is verified. (Completed 2026-12-11: steps 4–5 — `verify_credentials`/`set_password` and account lifecycle/`sudo_exec`; extended to `shutdown`/`reboot` by root-only `power_control` in step 9.)
- [x] Restrict `sudo` to administrators; require the invoking administrator's password for every invocation, with no credential caching. Run the requested command as root using a restricted trusted command path, not the caller's environment. Add increasing delays after repeated failed password attempts rather than permanent account lockout. Record successful and failed privileged actions in `/var/log/` without logging passwords. (Completed 2026-12-11: step 5 — administrator-only `sudo_exec` with in-kernel password re-verification, shared failure delays, trusted absolute paths, and `/var/log/sudo.log` audit; audit contents verified in step 10.)
- [x] Establish normal command lookup order as `~/.bin/` before `/usr/bin/`; `sudo` must use its restricted trusted system path instead of inheriting the user's search path. Define the full search semantics: whether `PATH` is configurable or fixed, whether the current directory is ever searched (default: no), where shell builtins fit, and whether the per-user tool directory stays `~/.bin/` or is renamed now that tools are extensionless. Only files with execute permission are launch candidates; specify how the search reports a found-but-not-executable name. Specify the login environment (`HOME`, `USER`, `PATH`) set by the serial login prompt. (Completed 2026-12-14: steps 7–9 fixed login-supplied `PATH` with `~/.bin` before `/usr/bin`, the trusted `sudo` path, and the login environment; the current directory is never searched; `~/.bin` is retained; step 13 enforces the execute bit on launch — a found-but-not-executable name fails with `-EACCES`.)
- [ ] Port or adapt Crabshell into a userspace terminal application that uses only the documented syscall/VFS interfaces. Introduce TTY and PTY abstractions for serial and later graphical terminals so the shell does not depend on a specific device. Specify line-editing behavior (echo, backspace/delete, escape sequences) alongside the planned quoting, escaping, and history, and test it through the TTY/PTY interface.
- [x] Make persistent RWFS the default filesystem for the userspace shell and syscall paths (ordinary paths, accounts, home directories, and preinstalled tools live on the persistent volume), reversing today's kernel-shell split where ordinary paths are volatile RAM and RWFS is reached only through the `pfs` namespace. Retain `RamFs` in the tree as an optional volatile backend — do not delete it — reached explicitly through a planned `ramfs` command namespace (mirroring today's `pfs` subcommands inverted, e.g. `ramfs ls`/`ramfs cat`/`ramfs write`), with a clear warning that its contents are lost on reboot; later volatile mounts such as `/tmp` and `/run` may also use it. If no persistent volume mounts, a `RamFs` session may run only as an explicitly banner-labelled volatile fallback (as today) and must never be presented as persistent; existing images are still never autoformatted or auto-repaired. Remove the transitional `pfs` namespace in the same change that flips the default — ordinary RWFS paths replace it, and it is not kept as an alias. (Completed 2026-12-11: steps 6–7 — kernel-shell ordinary paths flipped to RWFS with `pfs` removed and `ramfs` retained as the explicit volatile namespace, and the userspace shell starts on RWFS via syscalls.)
- [x] Move `cp`, `mv`, `mkdir`, and future command-line utilities into separate application crates using the shared userspace runtime, with no file extension (macOS-style). Preinstall the initial tools in the reproducible system image. Later per-user installation copies files into `~/.bin/`; global installation into `/usr/bin/` requires root. Never silently overwrite a same-named tool; defer package management, dependency tracking, and automatic updates. (Completed 2026-12-11: step 8 — standalone utility crates built by `build.rs`, embedded in init, and installed idempotently (byte-compare skip) into `/usr/bin`.)
- [x] Track the installed image size and per-binary contributions as the static utility set grows. Keep `librustix` lean and `no_std`-friendly, avoid duplicating embedded resources across tools, and set explicit image/storage budgets before adding many separately linked utilities. (Completed 2026-12-14: step 13 — `scripts/image-budget.py` runs inside `just verify`, reports every embedded payload's size/ELF pages/sector-rounded bytes and inode usage against budgets parsed from the kernel constants, and fails on overflow; passed 2026-12-14 with 41 payloads.)
- [x] Add bounded pipe buffers and a minimal process-control model: foreground process groups, `SIGINT` for `Ctrl+C`, `SIGCHLD`/wait status for child exit, and a basic `kill` mechanism. Implement these before enabling pipelines, redirection, or interrupting a foreground command. Keep semantics explicit and tested rather than claiming full POSIX job control. (Completed 2026-12-14: step 13 — process groups (46–47) with v1 authorization rules, `^C` polling (49) routed to `kill`'s group form for the foreground group, and wait status/`kill` from steps 9/11; host tests cover group inheritance/set/signal semantics, and the shell path is implemented — a dedicated QEMU smoke for foreground Ctrl+C remains future coverage work. Signal handlers/masks stay deferred.)
- [x] Add command-line quoting, escaping, and history only with parser tests; enable redirection and pipelines only after the corresponding descriptor, pipe, TTY/PTY, and signal semantics are implemented. (Completed 2026-12-14: quoting/history landed in step 11 with parser tests; step 13 enabled pipelines and redirection (`<`, `>`, `>>`, `2>`, `2>>`) for external commands on kernel pipes plus spawn-time fd remaps (48) and process groups — the TTY/PTY abstraction itself remains deferred under its own bullet.)
- [ ] Defer installation of single-file GUI `.app` files into `~/Apps/` or `/usr/Apps/` to the GUI milestone. Initial installation there is copying a file and removal is deleting it; global installation requires root, and name conflicts must never silently overwrite an existing app.
- [x] Add administrator-only `shutdown` and `reboot` user commands as separate extensionless command crates, using the Milestone 5 kernel/platform operations. (Completed 2026-12-11: step 9 — `rustix-shutdown`/`rustix-reboot` fronting root-only `power_control`; administrators use `sudo`.)
- [ ] Add integration tests for login identity, account-ID allocation, password verification and failure delays, private homes, `/home/Public/` sticky-directory behavior, `/etc` and `/usr` write restrictions, `sudo` authorization and trusted command lookup, `userctl` authorization, account recovery, process signals/wait status, pipes, foreground `Ctrl+C`, and launching tools as user processes. Verify password hashes are not exposed and credentials never appear in logs. Also verify the storage-default split end to end: a file written through an ordinary (default) path survives a cold restart on RWFS, a file written through the explicit `ramfs` command does not, and a no-volume boot reports the volatile fallback instead of implying persistence. (Partially covered 2026-12-14: `just verify-parallel` exercises login identity, provisioning, password failure delays, `sudo` audit, `userctl`, signals/wait/pipes, and the storage-default split; `/home/Public` and `/etc`/`/usr` restrictions are host-tested; account recovery remains Milestone 11 scope and foreground `Ctrl+C`/pipeline shell paths still lack a dedicated QEMU smoke.)

**M6 exit criteria:** the M6a standalone Rust SDK/application path passes its end-to-end test. For M6b, the userspace shell and basic extensionless command-line tools run as separate processes from a reproducible filesystem image — persistent RWFS by default, with volatile `RamFs` available only through the explicit `ramfs` command or a clearly labelled no-volume fallback; process isolation claims are limited to explicitly documented and tested guarantees, including user/kernel mapping permissions, syscall pointer validation, process teardown, and the shared-kernel-mapping limitations. Local login and account administration enforce the documented identity and permission model, and the implemented account, `sudo`, process-control, and command-launch behavior is tested; no shell command directly calls kernel-private VFS internals. Recovery-media mechanics remain M11, TTY/PTY and blocking reads remain M12, and signal handlers/masks plus the dedicated shell-pipeline/Ctrl+C QEMU smoke remain open design or validation work rather than completed M6 behavior. The SDK remains Rust-only; additional programming languages are deferred.

**M6 bounded scope: implemented on 2026-12-14 (steps 1–13 above; validated by `just verify-parallel` — fmt, host tests, target check, and all 18 QEMU smokes — plus `just image-budget`, all passing on 2026-12-14).** The still-unchecked deferred bullets remain open: the TTY/PTY abstraction and blocking TTY reads, signal handlers/masks, account recovery media (Milestone 11), `.app` installation (Milestone 12), a dedicated QEMU smoke for shell pipelines/redirection/foreground Ctrl+C, and physical-hardware validation. Process isolation claims remain limited to the documented and tested guarantees (user/kernel mapping permissions, syscall pointer validation, process teardown, shared-kernel-mapping limitations).

---

## Milestone 7 — deferred work and validation debt

Milestones 0–6 were deliberately bounded slices; each recorded deferrals in its status notes, exit criteria, and architecture documents. This milestone revisits that debt before the Oxide bootloader and later SDK, networking, installation, GUI, and platform tracks expand the surface area again. Anything Milestone 6 depends on (for example, filesystem-backed process launch and the process/syscall VFS integration) is implemented there, not deferred here. Everything else deferred from earlier milestones is either implemented and validated now, explicitly re-deferred to a named later milestone with rationale, or documented as unsupported — no silent drops.

### Disposition of Milestones 0–6 deferrals

The audit separates unsupported behavior from work that remains in scope. A documented limitation is not validation, and a QEMU result is not physical-hardware evidence.

| Origin | Disposition |
|---|---|
| M0–M1: optional report-formatting polish and Limine response-pointer readability | Formatter extraction remains optional, not an exit criterion. Numeric checks cannot prove a non-null loader pointer is mapped/readable; retain this trust boundary and reassess it when M8 introduces a second boot source. |
| M2: inherited paging and physical-memory ownership | M7 evaluated reclamation and explicitly defers it: the active clone owns new table frames, but inherited loader pages have no allocator ownership transfer or complete provenance/reclaim proof; preserve all transition-critical data. A clean-room mapping policy and general physical/MMIO mapping service remain unsupported pending a reviewed mapping inventory and transition contract. |
| M3: multiprocessor and broader interrupt/platform support | SMP is not part of M7: Rustix remains supported only on one vCPU until a separately scoped ownership, per-CPU locking, and TLB-shootdown design is approved. x2APIC, multi-I/O-APIC discovery, and broad ACPI/PCI resource management remain unsupported by the current platform path. |
| M4: general process/VM behavior | M7 evaluated scheduling and keeps the current four-process cooperative runtime: Ring 3 runs with maskable interrupts disabled, so kernel-thread timer preemption does not provide general user-process preemption. General user scheduling, dynamic stack growth, broad fault recovery, and a general userspace VM service remain unsupported pending separate designs; kernel-origin faults and the documented fatal vectors are not converted into recovery paths here. |
| M5: persistent storage and physical devices | Bounded RWFS extent/inode-slot reclamation is implemented and locally validated below. Multi-extent streaming is explicitly unsupported under the narrowed single-extent/all-or-error contract; raw LBA-0 images remain the only supported layout (partition discovery is explicitly out of scope). Mounted-RWFS flush-before-reboot persistence has QEMU/OVMF evidence; host stable-image tests model loss of unflushed writes, and `just storage-rwfs-powercut-smoke` validates recovery from one deterministic pre-root-commit QEMU process interruption; the RWFS recovery-evidence scope is defined in [`storage.md`](../architecture/storage.md). Physical-media guarantees remain unproven. Physical-device DMA is explicitly unsupported until a target-specific coherent/addressing/isolation design is reviewed; physical-hardware validation remains open. Generic-VFS integration remains deferred while the syscall path targets the single RWFS backend. |
| M6: userspace and shell gaps | Recovery-media mechanics remain M11; `.app` installation and TTY/PTY-backed GUI terminal work remain M12. Signal handlers/masks have no committed ABI and remain unsupported pending a separate design. The focused OVMF pipeline/redirection/foreground-Ctrl-C smoke is now implemented and passed locally (see below). |
| Physical-hardware evidence | No physical-hardware result is claimed. Keep the M7 validation item open and run it only where compatible hardware is available; QEMU coverage does not close it. |

The M6 items explicitly required for its bounded exit criteria are implemented and validated as recorded above; this audit does not reopen them. The audit itself does not close implementation items: RWFS reclamation is checked separately below based on its 2026-12-15 validation, while physical-hardware validation remains open.

### Planned work

- [x] Audit every deferral recorded in Milestones 0–6 and classify each item: required by M6 (already handled there), implementable now, or genuinely long-term. Record the disposition for each deferred item. (Completed 2026-12-14; dispositions and remaining validation gates are recorded above.)
- [x] RWFS reclamation (bounded scope, locally validated 2026-12-15): metadata v3 persists inode generations while v1/v2 remain readable; tombstoned slots are reusable without allowing stale `RwfsNode` or open-file handles to alias the replacement inode. First-fit extent allocation excludes live data and the prior checkpoint's referenced extents; reclamation republishes current metadata to both checkpoint roots before allowing obsolete sectors to be reused. Mount/remount conservatively uses the high-water frontier until reclamation establishes a safe view. Host failure-injection tests cover each boundary of both checkpoint republishes and recovery; reuse and stale-handle tests cover remount and slot reuse. `just test`, `just verify`, and `just sdk-fs-smoke` passed locally on 2026-12-15. This is bounded host/QEMU evidence only, not physical-media or arbitrary power-loss validation.
- [x] Streaming writes and appends — contract narrowed on 2026-12-15 instead of adding multi-extent metadata. RWFS stores one contiguous extent per file and performs file writes all-or-error with respect to disk capacity: `ENOSPC` does not accept a prefix or advance the descriptor offset; the append fast path only extends the current frontier extent, and a non-contiguous append falls back to a complete replacement extent. Positive short file writes remain possible only when user-buffer copying transfers a prefix before a fault; bounded pipes also return short counts. The storage and syscall ABI documents now state these limits. A host test verifies no-space append leaves metadata and device operations unchanged. `just fmt`, `just test`, and `just verify` passed locally on 2026-12-15. Multi-extent files and capacity-driven short file writes remain unsupported.
- [x] Partition-table discovery disposition: MBR/GPT parsing is not implemented; whole-device raw-sector images with the filesystem at LBA 0 remain the only supported layout. Partitioned disks and physical-media support are not implied (see `docs/architecture/storage.md`).
- [x] Writable-volume power transitions (bounded QEMU/OVMF scope): root-only syscall 32 connects mounted RWFS to the ACPI transition flush contract through `PowerFlush`; a failed device flush aborts the transition. This is a single-mounted-RWFS adapter, not a generic volume registry. Clean in-guest reboot and shutdown paths are covered; host-modeled crash recovery and one QEMU process-interruption boundary are tracked separately below. What this evidence covers and what remains unverified is scoped in [`storage.md`](../architecture/storage.md).
- [x] Host-modeled power-loss recovery for mounted RWFS: at every one-sector replacement write/flush boundary, discard unflushed sectors and remount from the last stable image; recovery selects the old complete file until the final commit flush, then the new complete file. Its evidence scope is defined in [`storage.md`](../architecture/storage.md).
- [x] In-flight QEMU process interruption during mounted RWFS mutation: the probe halts before issuing the new root-record write, after replacement data and candidate metadata have been flushed; the harness hard-kills QEMU, then a fresh OVMF process remounts the same disposable raw image and verifies the previous committed generation and data. It covers one deterministic pre-commit boundary on the configured q35/OVMF virtio path; the full evidence scope is defined in [`storage.md`](../architecture/storage.md).
- [x] DMA disposition: no physical target is selected, so do not implement generic cache maintenance or IOMMU setup speculatively. The legacy virtio-blk driver is explicitly supported only on its configured coherent q35/OVMF identity-DMA path; physical-device DMA is unsupported pending target-specific address-translation, coherency, ownership, and isolation review. This does not validate physical hardware.
- [x] Memory/process disposition: keep the inherited Limine root and leaf frames unreclaimed because the active clone does not transfer their ownership, the current allocator does not account for loader-reclaimable pages, and no full provenance/last-use proof exists. Retain the shared Limine-derived upper half until a complete mapping inventory and reviewed transition contract support a curated policy. Keep the four-process Ring 3 runtime cooperative; general userspace preemption/scheduling is unsupported until interruptible user context, address-space transitions, task/stack ownership, and lifecycle rules are designed. No reclaim, mapping-policy, or scheduler implementation is claimed; see [memory.md](../architecture/memory.md).
- [x] SMP: decision recorded 2026-12-14 — keep SMP out of M7 and unsupported on the current single-vCPU path until a separately scoped design and milestone are approved. Any future attempt requires its own ownership, locking, per-CPU state, and TLB-shootdown design; it is not implied by this milestone.
- [x] Focused QEMU/OVMF coverage exercises userspace shell pipelines, redirection, foreground Ctrl+C (status 130), child completion/status, and return to the shell prompt, including supervisor reclamation of an adopted orphan's process root and task stacks before bounded-slot reuse. Adopted zombie process records remain supervisor-owned until task exit and resource reclamation complete; host lifecycle tests cover adopted zombies before and after their parent exits.
- [ ] Physical-hardware validation: exercise boot, storage, and power transitions on real hardware where available; keep QEMU-only evidence labeled as such.

**Exit criteria:** every deferral recorded in Milestones 0–6 has a documented disposition — implemented and validated, re-deferred to a named later milestone with rationale, or explicitly unsupported. Affected `just` smokes and `just verify` pass, and `docs/architecture/*` and this roadmap agree on what remains deferred. Recorded validation evidence is summarized in the [testing guide](../development/testing.md); physical-hardware validation remains outstanding, so M7 is still open.

---

## Milestone 8 — Oxide bootloader (long-term)

Replace Limine as the required x86_64 boot path with a Rustix-maintained Oxide bootloader. Keep the existing Limine path available during development until Oxide satisfies the same kernel handoff and boot-validation requirements; this milestone does not claim that the loader is a kernel service or that AArch64 support is included.

### Planned work

- [ ] Specify a versioned kernel handoff contract: entry mode and registers, stack, kernel image placement, memory-map ownership and classifications, address-space assumptions, ACPI data, and any optional framebuffer or platform metadata. Define rejection behavior for missing, malformed, or unsupported data.
- [ ] Inventory and remove kernel assumptions that depend on Limine request records, response formats, linker sections, or inherited mappings. Preserve the existing memory-ownership rules and explicit trust boundaries in the new handoff.
- [ ] Implement Oxide as a separately built boot artifact for the documented x86_64 firmware/emulator configurations, with bounded image loading, diagnostics, and explicit failure behavior.
- [ ] Boot the unchanged kernel through Oxide and exercise the normal initialization path in QEMU, including memory-map validation, allocator setup, and current integration smokes. Add malformed-handoff and boundary tests where the contract permits host testing.
- [ ] Keep Limine as a temporary comparison/fallback path until parity is demonstrated; then remove Limine from the standard build/image workflow and update the boot documentation and installer contract.

**Exit criteria:** Oxide reliably boots the supported x86_64 kernel in the documented QEMU configurations, the existing kernel and integration validation passes through that path, malformed handoff state fails visibly, and the standard build/boot workflow no longer requires Limine. Physical-hardware and Secure Boot support remain separate claims requiring their own validation.

---

## Milestone 9 — Rust SDK expansion (long-term)

Milestone 6 establishes a separate Rust SDK crate and a small standalone-app workflow. This milestone turns that starting point into the comprehensive, well-documented Rust application platform for the Rustix services that earlier milestones actually provide. It is Rust-only: other language toolchains and runtimes are separate future projects, not source-to-Rust translation features.

### Planned work

- [ ] Stabilize and version the separate SDK crate's public API independently from kernel-private modules. Define compatibility policy, supported Rust toolchains/targets, release artifacts, and migration guidance.
- [ ] Organize the SDK into clear layers: safe syscall wrappers, allocation/runtime support, and higher-level libraries. Keep raw ABI entry points small and make unsupported operations explicit.
- [ ] Expand safe APIs to cover the implemented process, descriptor, filesystem, time, input/output, and memory services as those kernel interfaces become available; define ownership, error, partial-I/O, and resource-limit behavior for each.
- [ ] Provide reusable application startup, panic/error reporting, allocation support, and common Rust utility abstractions without exposing kernel internals or requiring applications to link the kernel.
- [ ] Provide project templates, build/link configuration, local run/debug workflows, and reproducible packaging for standalone Rust applications. Keep the normal kernel build and SDK application builds independently invocable.
- [ ] After the GUI milestone's application interfaces exist, add Rust SDK bindings and examples for the documented window, event, and rendering APIs. Do not expose a GUI API before a supported windowing contract exists.
- [ ] Keep Milestone 9 APIs limited to services implemented by this point. Networking bindings are added with Milestone 10 after its network interfaces exist; they are not a prerequisite for completing this SDK milestone. Do not promise general sockets or protocol support ahead of implementation.
- [ ] Add runnable sample applications and compatibility tests that exercise SDK releases against supported Rustix images, including ABI mismatch and unsupported-call behavior.
- [ ] Document SDK security boundaries: safe wrappers cannot compensate for kernel bugs, and all user pointers, handles, and external data remain subject to kernel validation.

**Exit criteria:** developers can create, build, debug, package, and run standalone Rust applications using a separately versioned SDK without depending on kernel internals. Each published API is backed by an implemented Rustix service, documented semantics, and integration tests. The SDK remains Rust-only; Go, Java, C/C++, and other language support are deferred to separately scoped compiler/runtime work.

---

## Milestone 10 — networking (long-term, after drivers and process isolation)

Networking is not implied by the current device drivers. The initial target should be a tightly scoped virtual-device path with clear ownership and bounded buffers.

### Planned work

- [ ] Build on the PCI discovery and DMA ownership/mapping foundations established in Milestone 5; add only networking-specific device and buffer policy here.
- [ ] Implement one virtual NIC driver with bounded queues and timeouts; test against QEMU user networking.
- [ ] Choose and document a minimal link/network protocol scope before implementation. Keep packet parsing length-checked and fuzzable on the host.
- [ ] Add interface configuration, routing, socket/descriptor ownership, and per-process access policy.
- [ ] Add adversarial packet tests and integration tests for link loss, malformed packets, queue exhaustion, and device reset.
- [ ] Add higher-level transports/services only when the required protocol semantics, tested CSPRNG/entropy-source behavior, and security model are designed.

**Exit criteria:** documented user processes can communicate through a tested virtual NIC/network stack, with malformed input and resource exhaustion handled safely. Do not claim internet, TLS, or POSIX sockets merely from a packet driver.

---

## Milestone 11 — installation, updates, and physical security (long-term)

This milestone depends on persistent storage. Local installation and update workflows can precede networking; remote update-server integration additionally depends on the networking and GUI milestones. Recovery media by itself is not protection against physical attackers.

### Planned work

- [ ] Define a reproducible installer for placing Rustix on a target disk, including partition/boot setup, first-boot account creation, failure handling, and recovery. Preserve a supported local/offline install path.
- [ ] Define system upgrade transactions with integrity checks, safe interruption behavior, and rollback or recovery after a failed upgrade. Do not report success until changes are durable.
- [ ] Add a package manager for both `.app` GUI applications and extensionless command-line tools. Support per-user and system-wide installation/removal; system-wide changes require root. Keep package/dependency metadata and file ownership consistent with the filesystem policy.
- [ ] Require signed update metadata and packages, verified before installation. Trust Rustix's official signing keys for system updates; require explicit user trust for third-party user-app publishers or repositories. In-app updaters must use the same verification policy.
- [ ] Route system-application updates through Rustix system updates and the package manager. Allow user-installed applications to update through either a verified in-app updater or the package manager.
- [ ] Once networking and the GUI are available, let the GUI check an update server and fetch eligible system and application updates. Keep the local/offline update path available.
- [ ] Design secure boot, disk encryption, and key recovery as long-term physical-security goals. Specify the threat model and recovery-key policy before claiming protection against physical attackers.

**Exit criteria:** a documented local installation and upgrade path recovers safely from interrupted or invalid updates; package signatures and repository trust are enforced; and physical-security claims match the implemented boot and key-protection mechanisms.

---

## Milestone 12 — graphical console and GUI (long-term)

A GUI is intentionally downstream of stable memory management, interrupts/input, process isolation, drivers, and userspace. Keep Crabshell's parser independent so a graphical terminal frontend can reuse it.

### Planned work

- [ ] Add validated framebuffer discovery and memory ownership; implement a minimal text/graphics console without compromising serial panic diagnostics.
- [ ] Establish an input subsystem that separates raw device events from key mapping and terminal policy. Plan PS/2 and USB HID support separately; do not treat the current raw scancode poller as a keyboard driver stack.
- [ ] Define a graphics buffer ownership/presentation API, clipping rules, pixel format, and bounds/overflow checks.
- [ ] Implement a minimal compositor/windowing policy only after process isolation and input routing are ready.
- [ ] Define and launch single-file `.app` GUI applications using the documented static ELF64 format and shared userspace runtime; specify how any required resources are embedded.
- [ ] Support drag-and-drop installation of a `.app` file into `~/Apps/`; global installation into `/usr/Apps/` requires root. Reject malformed apps and never silently overwrite an existing file.
- [ ] Run Crabshell as a terminal application in a GUI window using the same parser and userspace services as the serial/TTY path, backed by the TTY/PTY interface rather than direct device access.
- [ ] Preserve serial as a headless recovery/debug console and add repeatable QEMU display/input tests.

**Exit criteria:** a documented GUI session starts from userspace, renders a terminal, accepts tested input, and does not require direct kernel-private VFS access.

---

## Milestone 13 — Linux guest environments (WSL 2–inspired; exploratory, after Milestone 12)

The long-term goal is to run Linux applications by hosting a real Linux kernel in a virtual machine, rather than translating Linux system calls into Rustix services. This is inspired by WSL 2's virtualized-kernel approach, not a promise to reproduce WSL's Windows integration or compatibility. Rustix would act as the host OS and hypervisor environment; the guest kernel would provide Linux's application ABI. This milestone depends on a mature Rustix host, persistent storage, device ownership, and a reviewed virtualization and isolation design. It is a separate direction from Rustix's native Rust SDK and does not make Linux applications native Rustix processes.

### Feasibility gate

- [ ] Survey x86_64 virtualization support (Intel VMX and AMD SVM), firmware/platform requirements, and the intended QEMU/physical-hardware test environments. Document how nested virtualization will be tested and what happens when hardware virtualization is unavailable.
- [ ] Produce a VM lifecycle and threat-model design covering guest creation, vCPU state, memory ownership, teardown, failure handling, resource limits, and the host/guest isolation boundary.
- [ ] Build a small proof of concept that enters and exits a minimal guest under the intended test setup, demonstrates bounded memory/vCPU resources, and leaves the host operational after a controlled guest failure.

**Gate decision:** do not commit to the remaining VM/device/integration implementation until the design and proof-of-concept results demonstrate a supportable isolation model and repeatable validation path. If the gate fails, revise or defer the milestone rather than weakening the safety requirements.

### Conditional implementation work

- [ ] Establish required host foundations, including reliable memory reservation, interrupt/device ownership, timers, and persistent storage. Keep VM memory and CPU resources bounded and accounted for.
- [ ] Define a narrow virtual-device set for the first guest, with explicit I/O, DMA or shared-memory policy, reset behavior, and timeouts. Prefer emulated or otherwise safely mediated devices until a reviewed device-assignment model exists.
- [ ] Boot a reproducible Linux guest kernel and minimal test image in a bounded VM. Validate guest boot, vCPU execution, virtual console, shutdown, resource exhaustion, and host survival after guest failure.
- [ ] Add a controlled host-to-guest file/console integration only after guest isolation and data-sharing semantics are specified. Keep guest filesystems and processes distinct from Rustix-native userspace unless an explicit sharing interface is implemented.
- [ ] Document supported guest kernel/configuration and compatibility scope. Test a small representative Linux application set inside the guest; do not claim universal Linux application compatibility from successful guest boot.
- [ ] Add adversarial and failure-injection tests for malformed guest images, VM resource exhaustion, device errors, guest crashes, and teardown/reclamation.

**Exit criteria:** Rustix can reproducibly launch and stop a documented Linux guest on the supported virtualization target, run a stated test set of Linux applications inside that guest, enforce configured CPU/memory/device limits, and remain operational after guest failure. Security and compatibility claims must be limited to the tested host/guest configuration. This is not a Linux syscall-translation layer and does not imply support for Linux applications running directly as Rustix processes.

---

## Milestone 14 — ARM64 (AArch64) platform support (long-term)

The current implementation targets x86_64. Add ARM64 as a separate platform backend without weakening the existing x86_64 path or implying feature parity. Start with one documented emulator configuration and expand only when its boot, memory, interrupt, and device contracts are validated.

### Planned work

- [ ] Select and document the initial AArch64 execution environment, firmware/boot protocol, Rust target, linker layout, entry state, and supported CPU/platform assumptions. Use QEMU `virt` as the first repeatable emulator target.
- [ ] Add an isolated AArch64 architecture backend and target-specific build/boot configuration; preserve the working x86_64 target and share code only where the architecture-independent contract is clear.
- [ ] Establish a minimal boot path with bounded serial diagnostics and validated boot metadata, kernel-image bounds, stack state, and usable-memory ownership. Reject unsupported or malformed handoff state visibly.
- [ ] Implement the architecture-specific exception/vector setup, translation-table and cache-maintenance operations, timer, and interrupt-controller path required by the kernel's supported runtime. Keep privileged instructions and raw MMIO access narrow and documented.
- [ ] Adapt the existing kernel services incrementally to explicit architecture interfaces. Keep features unavailable on AArch64 disabled rather than silently approximating their behavior.
- [ ] Add host tests for architecture-independent policy and repeatable AArch64 QEMU tests for boot, diagnostics, memory setup, and configured interrupt/timer behavior. Track physical-hardware validation separately.

**Exit criteria:** the documented AArch64 QEMU target boots the Rustix kernel through a validated platform initialization path, runs the explicitly supported kernel services with integration evidence, and leaves the existing x86_64 validation path passing. This milestone does not claim userspace or full feature parity across architectures.

---

## Toolchain track — rustz compiler (in progress)

`crates/rustz` is Rustix's own compiler for a documented Rust subset, intended to make Rustix builds faster and lighter and eventually to run on Rustix and compile itself. It does not build on rustc, LLVM, an assembler, or a linker for the target: it parses source, checks types, encodes x86-64 machine code directly, and writes static Rustix ELF64 executables by hand. See [docs/architecture/rustz.md](../architecture/rustz.md).

### Milestone 0 — bootstrap compiler (DONE locally 2026-12-22)

- [x] `no_std` + `alloc` compiler core: lexer, parser, type checker, x86-64 instruction encoder, code generator, static ELF64 writer, with `hosted` std CLI.
- [x] Documented Rust subset v0.1: `i64`/`bool`/`str`/`()`/`!`, functions, `let`/`let mut`, `if`/`else`, `while`, `return`, calls, arithmetic/bitwise/shift/comparison/logical operators, builtins `__write`/`__exit`/`__syscall6`, prelude `print`/`eprint`.
- [x] Output matches the kernel's static ELF64 loader contract (`src/elf.rs`): page-aligned R+X text at `0x40000000`, no dynamic/interp/TLS, entry in RX segment, deterministic bytes.
- [x] `just rustz-smoke` (QEMU): the kernel build compiles `crates/rustz/samples/ring3.rs` with rustz, init spawns it in Ring 3, and the sample's self-checks pass (exit 42 verified by init). Observed passing on 2026-12-22.
- [x] Host tests: 78 tests for the core (84 with `hosted`), including lexer/parser/checker/encoder/codegen/ELF-writer and end-to-end compile tests.

### Milestone 1 — typed integers, loops, and statics (DONE locally 2026-12-25)

- [x] Fixed-width integer family (`i8`, `i16`, `i32`, `i64`, `isize`, `u8`, `u16`, `u32`, `u64`, `usize`) with canonical 64-bit representation, width-correct wrapping arithmetic, signed/unsigned division, remainder, comparisons, and shifts, plus `!` complement and `as` casts.
- [x] Integer literal inference from context (default `i64`) with range validation, including negated literals (`-128` as `i8`).
- [x] `loop`/`break`/`continue` and `else if` chains; control-flow validation of loop contexts and divergent infinite loops.
- [x] Compile-time constant evaluator for `const`/`static`/`static mut` scalar initializers, sharing the runtime wrapping/shift/comparison semantics; `static mut` emitted in a read/write ELF data segment via RIP-relative access.
- [x] `just rustz-smoke` (QEMU) passed on 2026-12-25: the rustz-compiled sample exercises the new features (including mutable statics and static `str` in the data segment) and exits 42, verified by init.
- [x] Host tests: 124 tests for the core (130 with `hosted`).

### Milestone 2 — structs (DONE locally 2026-12-25)

- [x] Struct definitions (`struct Name { field: TYPE, ... }`) with scalar or nested struct fields, declaration-order 64-bit word layout, duplicate/primitive-collision/unknown-type/empty-struct/recursive-type validation.
- [x] Struct literals (`Name { field: expr, ... }`, free field order, duplicate/missing/unknown-field checks, expected-type propagation into field expressions) and field access chains (`p.x`, `p.inner.x`) with unit and multi-word (`str`) field support.
- [x] Field assignment (`p.x = ...`, `p.inner.y = ...`), whole-struct copies, struct-typed field assignment, and self-referential whole-struct reassignment evaluated into a temporary slot.
- [x] Codegen frame-slot layout for fields and nested structs, exact static frame sizing, and explicit rejection of unsupported struct positions (function parameters/returns, items, discarded values) with diagnostics.
- [x] `just rustz-smoke` (QEMU) passed on 2026-12-25 with the sample covering struct literals, field reads/writes, copies, 6-word nested structs, and `str` fields; serial marker `rustz: structs ok` observed.
- [x] Host tests: 149 tests for the core (155 with `hosted`).

### Milestone 3 — enums and `match` (DONE locally 2026-12-25)

- [x] Enum definitions (`enum Name { Variant, Variant(Type, ...), ... }`) with unit and tuple-payload variants, payload types covering scalars, structs, and other enums, duplicate/empty/primitive-collision/recursive-type validation, and a 6-word size bound (`MAX_RETURN_WORDS`).
- [x] Fixed tag-plus-payload layout: word 0 is the variant tag, payload fields follow from word 1 in declaration order; enum values are first-class locals, struct fields, function parameters, return values, and match results.
- [x] `Enum::Variant` / `Enum::Variant(args...)` construction and `match` expressions with enum variant patterns (including payload bindings and `_`), boolean patterns, signed/unsigned integer literal patterns, wildcard `_`, expression arms, and block arms; exhaustiveness checking for enums, booleans, and integers.
- [x] Concrete, non-generic prelude enums `Option { None, Some(i64) }` and `Result { Ok(i64), Err(i64) }`.
- [x] Codegen: six-word return/expression register set (`RAX`, `RDX`, `RCX`, `RSI`, `R8`, `R9`), enum materialization into temporary slots, linear match lowering with payload binding copies, and enum fields inside structs.
- [x] `just rustz-smoke` (QEMU) passed on 2026-12-25: the sample uses enums, `match`, prelude `Option`/`Result`, enum params/returns, a 5-word enum, struct/`str` payloads, and block arms; serial markers `rustz: match ok` and `rustz: enum str ok` observed, exit 42 verified by init.
- [x] Host tests: 179 tests for the core (185 with `hosted`).

### Milestone 4 — struct ABI, nested patterns, and `if let` (DONE locally 2026-12-25)

- [x] Struct parameters and returns through the six-word register convention; all structs bounded to 6 words (`MAX_RETURN_WORDS`) like enums; callees receive by-value copies; struct literal field shorthand (`Point { x, y }`).
- [x] Struct-valued match results and field access on struct-valued rvalues (literals, calls, match results).
- [x] Recursive patterns: nested enum patterns, literal patterns inside enum payloads, struct patterns with shorthand/explicit fields and omitted-field ignoring, bare binding patterns, and wildcards at any depth.
- [x] `if let` with `else`/`else if let`, nested patterns, struct patterns, bindings scoped to the then-block, and divergence-aware flow analysis.
- [x] Recursive pattern-matrix exhaustiveness checking that rejects partially covered nested combinations.
- [x] `just rustz-smoke` (QEMU) passed on 2026-12-25: the sample covers struct params/returns (including a 4-word struct), field shorthand, struct patterns, nested enum/struct patterns, literal payload patterns, and `if let`; serial markers `rustz: struct abi ok` and `rustz: nested patterns and if let ok` observed, exit 42 verified by init.
- [x] Host tests: 194 tests for the core (200 with `hosted`).

### Milestone 5 — fixed-size arrays and indexing (DONE locally 2026-12-25)

- [x] `[T; N]` array type with positive integer-literal length, element types covering scalars/structs/enums/nested arrays, and a 6-word total bound (`MAX_RETURN_WORDS`).
- [x] Array literals `[e1, e2, ...]` and repeat literals `[value; N]`, with expected-type propagation and non-literal element inference.
- [x] `usize` indexing reads and writes (`a[i]`, `a[i][j]`, `points[i].x`, `buffer.cells[i]`), dynamic places for computed addresses, and composition with field access.
- [x] Defined bounds behavior: constant out-of-range indices are compile-time diagnostics; dynamic indices are checked at runtime with an unsigned compare and trap via `ud2` (#UD → kernel process exit status 134) before any memory access.
- [x] Arrays as parameters/returns, struct fields, enum payloads, and match/`if let` binding scrutinees.
- [x] `just rustz-smoke` (QEMU) passed on 2026-12-25: `ring3.rs` covers array literals, repeat literals, reads/writes, nested arrays, arrays of structs, array fields, array params/returns, dynamic in-bounds indexing, and `[str; 2]`; `bounds.rs` performs a dynamic out-of-bounds access and init observes status 134 without the success marker printing.
- [x] Host tests: 213 tests for the core (219 with `hosted`).

### Milestone 6 — no_std Rustix-facing driver (DONE locally 2026-12-25)

- [x] Moved command-line parsing, default output naming, and the read/compile/write flow into the no_std compiler core (`crates/rustz/src/cli.rs`) behind a `DriverIo` trait; `crates/rustz/src/driver.rs` is now only a `std::fs`/standard-streams shim for the `hosted` feature.
- [x] Rustix-targeted binary (`crates/rustz/src/rustix_main.rs`): `_start` captures the initial stack, parses argv, checks the ABI version, and implements `DriverIo` over `rustix_user` `open` (12), `read` (13), `write` (2), and `close` (6) through `int 0x80`.
- [x] General-purpose bump global allocator (`crates/rustz/src/rustix_allocator.rs`) backed by `rustix_user::mmap_region`, since the SDK's `UserAllocator` is capped at 2048-byte blocks.
- [x] Kernel build compiles the no_std `rustz` rlib and `rustix_main.rs` into `rustz.elf` (335,000 bytes) using `crates/rustz/linker.ld`; init installs it as `/usr/bin/rustz` and runs it against a disposable RWFS volume.
- [x] `just rustz-smoke` (QEMU) passed on 2026-12-25: rustz running on Rustix compiled `samples/on_rustix.rs` from `/rustz/input.rs` to `/rustz/output`; the produced ELF ran on Rustix, printed `rustz on rustix: compiled on rustix`, and exited 42; a second run on an invalid source exited 1 and rendered `error: expected \`i64\`, found \`bool\`` at ` --> /rustz/bad.rs:2:17` on stderr.
- [x] Host tests: 221 tests for the core (227 with `hosted`), including mock-`DriverIo` tests of the shared no_std CLI.

### Milestone 7 — references and slices (DONE locally 2026-12-25)

- [x] Reference types `&T` and `&mut T` (one-word pointers), borrow expressions `&place`/`&mut place`, dereference reads/writes `*r`, field/element projection through references (`(*r).x = v;`), and `&str` type resolving to `str` while `&mut str` and `&` of `str` are rejected.
- [x] Slice types `&[T]` and `&mut [T]` (two-word fat pointer: data pointer, runtime length), slice creation from arrays in slice-typed contexts (`let s: &[T] = &array;`, function arguments), runtime bounds checks on slice indexing (same `#UD`/status 134 trap), mutable slice element writes, slices of `str`/structs/enums, and `.len()` on arrays, slices, and `str`.
- [x] Mutability tracking for places: `&mut` and writes through `&mut T`/`&mut [T]` require a mutable place or mutable reference; writing through shared references or immutable slices is rejected; references and slices are confined to locals and function parameters (no returns, aggregate fields, enum payloads, array elements, or statics); no borrow checker/lifetimes.
- [x] Codegen: indirect places through stored pointer addresses, runtime slice length checks, `lea`-based address taking for locals/fields/elements/statics, and register passing for reference/slice parameters within the 6-word limit.
- [x] `just rustz-smoke` (QEMU) passed on 2026-12-25: the ring3 sample covers `&mut` to locals/struct fields/array elements, shared refs, refs to statics, `&str` params, immutable/mutable slices, `.len()`, and slices of `str`, with marker `rustz: refs and slices ok`; the on-Rustix sample also compiles and runs using slices and `&mut`.
- [x] Host tests: 232 tests for the core (238 with `hosted`).

### Milestone 8 — `while let`, `for` ranges, and integer formatting (DONE locally 2026-12-25)

- [x] `while let Pattern = expr { ... }` with nested patterns, bindings scoped to the loop body, re-evaluated scrutinee each iteration, and `break`/`continue`.
- [x] `for name in start..end` and `start..=end` over integer types, with endpoint evaluation once, type inference from the non-literal endpoint, immutable per-iteration binding, `_` discard, width-correct signed/unsigned comparisons, and overflow-safe inclusive increments; `break`/`continue` with `continue` advancing.
- [x] `__write_byte(fd, byte) -> i64` compiler builtin over syscall 2, and prelude `write_i64(fd, value)` / `print_i64(value)` decimal formatters (no heap allocation, handling negative values and `i64::MIN`).
- [x] `just rustz-smoke` (QEMU) passed on 2026-12-25 with while-let/for checks, printed numbers (`12345`, `-42`, `i64::MIN`, `0`), marker `rustz: loops and formatting ok`, and the on-Rustix sample also using `for`/`while let`.
- [x] Host tests: 242 tests for the core (248 with `hosted`).

### Milestone 9 — modules (DONE locally 2026-12-25)

- [x] Inline modules (`mod name { ... }`, nestable) and `pub` visibility for modules, structs, enums, functions, constants, statics, and struct fields; private-by-default access limited to the declaring module and its descendants, with the crate root as ancestor of every module.
- [x] `use` declarations with `as` aliases, `crate::`/`self::`/`super::` prefixes, fixed-point import resolution, and explicit rejection of `pub use`, external `mod name;`, grouped/glob imports, and direct enum-variant imports.
- [x] Qualified paths in types, function calls, item references, struct literals, enum constructors, and patterns; module-scoped constants, statics, and `static mut`.
- [x] Per-module canonical declaration keys (`module::name`) and codegen labels, so identical private names in different modules do not collide; checker resolves names and rewrites call/item references to canonical keys.
- [x] `just rustz-smoke` (QEMU) passed on 2026-12-25: the ring3 sample defines modules with private/public functions and fields, `use` aliases, module `static mut` state, and duplicate private function names, printing marker `rustz: modules ok`; the on-Rustix sample also declares and imports a module.
- [x] Host tests: 258 tests for the core (264 with `hosted`).

### Milestone 10 — generics and monomorphization (DONE locally 2026-12-25)

- [x] Type parameter lists on `fn`, `struct`, and `enum` declarations (`<T, U>`), parsed with duplicate/primitive-collision diagnostics; generic `const`/`static` rejected.
- [x] Generic type arguments in type positions (`Pair<i64, bool>`, `Maybe<Maybe<i64>>`), including nested `>>` token splitting and generic arguments in arrays, references, slices, struct fields, and enum payloads.
- [x] Type-parameter inference for generic function calls (non-integer-literal arguments, expected result type, then integer-literal arguments), generic struct literals (expected type or field initializers), and generic enum constructors (expected type or payload arguments).
- [x] On-demand monomorphization with cached concrete struct/enum layouts and function instances (`identity<i64>`, `Pair<i64, bool>`), per-instance signatures and codegen labels, recursive-instantiation detection, and a 256-instance limit.
- [x] `just rustz-smoke` (QEMU) passed on 2026-12-25: the ring3 sample exercises generic functions (`identity`, `make_pair`, `first_item`, `maybe_value`, `set_value`), generic struct `Pair<T, U>`, generic enum `Maybe<T>` with payload/unit variants and match, and generic slice inference, printing `rustz: generics ok` and exiting 42; the on-Rustix sample also calls a generic `identity<T>`.
- [x] Host tests: 270 tests for the core (276 with `hosted`).

### Milestone 11 — multi-file modules (`mod name;`) (DONE locally 2026-12-25)

- [x] `mod name;` and `pub mod name;` external file modules, including nested external modules inside inline or external modules, with the deterministic `<base>/<module segments>.rs` path convention.
- [x] `compile_with_loader(source, base_directory, loader)` in the no_std core; `compile(source)` rejects external modules when no loader is configured; hosted and Rustix CLIs implement the loader over their `DriverIo` (`std::fs` or `int 0x80` `open`/`read`).
- [x] Spans carry a file id (0 = root input, 1+ = loaded modules); the CLI renders diagnostics against the correct loaded source file for parse and type errors.
- [x] `rustz.elf` built with `-Copt-level=s` and `--strip-all` (386,272 bytes) so the probe init carrier stays within the 512-page image/mapping limits (471 pages observed).
- [x] `just rustz-smoke` (QEMU) passed on 2026-12-25: `ring3.rs` declares `mod external;` resolved from `crates/rustz/samples/external.rs`, printing `rustz: external module ok`; the on-Rustix compile loads `/rustz/helpers.rs` for `mod helpers;` (containing a nested inline module) and runs the produced program.
- [x] Host tests: 279 tests for the core (285 with `hosted`).

### Milestone 12 — aggregate constants/statics and array patterns (DONE locally 2026-12-25)

- [x] `const`, `static`, and `static mut` items of struct, enum, and array types (including embedded `str` values and nested aggregates), with field/element reads and writes on statics and `const` items emitted as read-only rodata slots.
- [x] Extended constant evaluation: struct literals, enum constructors, array and repeat literals, field access, array indexing, and `.len()`, with aggregate `ConstValue` trees flattened into exact memory words (enum padding zero-filled, `str` fields/array elements storing string-pool pointers + lengths).
- [x] Array patterns `[p1, p2, ...]` for fixed-size arrays, with literal/binding/wildcard/enum/struct/nested-array subpatterns, element-wise codegen tests, length diagnostics, and recursive pattern-matrix exhaustiveness.
- [x] `just rustz-smoke` (QEMU) passed on 2026-12-25: the ring3 sample uses aggregate `const`/`static`/`static mut` values (`BASE_POINT`, `COEFFICIENTS`, `DEFAULT_SIGNAL`, `DEFAULT_ARRAY_STATE`, `SCRATCH_LABEL`, `SCRATCH`) and array patterns (literal/binding, nested `[[a,b],[c,d]]`, struct pattern with literal, enum payload array), printing `rustz: aggregate consts and array patterns ok`; the on-Rustix sample also uses `const BASE: Point`, `const OFFSETS: [i64; 3]`, and a `[a, b, c]` pattern.
- [x] Host tests: 287 tests for the core (293 with `hosted`).

### Milestone 13 — traits, methods, and trait bounds (DONE locally 2026-12-25)

- [x] `trait Name { ... }` definitions with `self`, `&self`, and `&mut self` receivers, trait names in the type namespace (`pub trait`, paths, `use` imports), and no default bodies/associated items/receiver-less methods.
- [x] `impl Trait for Type { ... }` and inherent `impl Type { ... }` blocks (concrete targets including generic instances), with full method-set checking, exact receiver/parameter/return-type agreement, duplicate impl/method rejection, and synthetic `<Target as Trait>::method` / `Target::method` function lowering.
- [x] Method call syntax `receiver.method(args...)` with static dispatch (inherent methods first, ambiguity error across multiple trait impls), auto-borrow of value receivers (`&self`/`&mut self`, mutability-checked), reference auto-deref for method lookup and field access (`self.x`, `value.bump()` through `&mut T`), and built-in `.len()` fallback.
- [x] Trait bounds on generic function type parameters (`fn f<T: Trait>`, multiple bounds with `+`), validated at definition time and checked against the complete trait impl table during monomorphization (`type X does not implement trait T`).
- [x] `just rustz-smoke` (QEMU) passed on 2026-12-25: the ring3 sample defines `trait Score` with three receivers, implements it for `Point` plus an inherent `Point::product`, and uses generic bounded helpers `total_score<T: Score>`, `add_score<T: Score>`, and `bump_score<T: Score>(&mut T)`, printing `rustz: traits and methods ok`; the on-Rustix sample defines `trait Scale`, `impl Scale for Point`, and `fn scaled<T: Scale>`.
- [x] Host tests: 294 tests for the core (300 with `hosted`).

### Milestone 14 — general formatting intrinsic (`__format`) (DONE locally 2026-12-25)

- [x] New `crates/rustz/src/format.rs` compile-time format-string parser supporting literal text, `{{`/`}}` escapes, `{}` display, `{:x}`/`{:X}` hex, `{:b}` binary, and `{:o}` octal, with malformed-brace and unsupported-specifier diagnostics.
- [x] `__format(fd, "fmt", args...)` compiler builtin validated in the checker: literal-only format string, exact placeholder count, display for integers/`bool`/`str`, radix specs for integers only, reserved name (cannot be redefined).
- [x] Codegen evaluates fd and all arguments left to right into frame slots before output, emits literal segments as direct `write` syscalls, and calls allocation-free prelude helpers (`write_str`, `write_bool`, `write_u64_base`, `write_u64`, `write_i64`, `write_hex_lower`, `write_hex_upper`, `write_binary`, `write_octal`), width-normalizing signed/narrow values before radix formatting.
- [x] `just rustz-smoke` (QEMU) passed on 2026-12-25: `ring3.rs` prints `rustz: format=-42 hex=ff upper=FF bin=101 oct=10 bool=true text=ok`, `rustz: narrow=ff wide=ffffffffffffffff braces={} ok`, and `rustz: format intrinsic ok`; the on-Rustix sample prints `rustz on rustix: format=42 hex=ff`.
- [x] Host tests: 305 tests for the core (311 with `hosted`).

### Milestone 15 — `Self`, default trait methods, and associated functions (DONE locally 2026-12-25)

- [x] `Self` type resolution in trait/impl signatures (including `&Self`), local annotations, `Self { ... }` struct literals, and `Self::function()`/`Self::Variant` paths; trait signature validation defers `Self`-mentioning types to concrete impl matching.
- [x] Default trait method bodies (`fn m(...) -> T { ... }`); impls may omit them and get a per-target materialized function using the trait's module for name resolution, or override them with a signature-checked implementation.
- [x] Associated functions (receiver-less trait/impl methods) with `Type::function(...)` and `Self::function(...)` path-call resolution, generic-bound dispatch via `T::function(...)`, and separation from receiver method lookup (dot calls only find receiver methods; path calls only find associated functions).
- [x] `just rustz-smoke` (QEMU) passed on 2026-12-25: `ring3.rs` adds `Score::from_parts` (associated function), a default `Score::doubled` method, `build_point<T: Score>`, and `Self` usage, printing `rustz: Self, defaults, and associated functions ok`; the on-Rustix sample adds `Scale::origin` and a default `Scale::scale_twice` method.
- [x] Host tests: 310 tests for the core (316 with `hosted`).

### Milestone 16 — generic `impl` blocks (DONE locally 2026-12-25)

- [x] Generic `impl<T, ...> Target { ... }` blocks for inherent methods/associated functions and generic trait implementations (`impl<T: Score> Score for Pair<T, T>`), with parser support for type parameters and bounds on impl blocks, and rejection of generic methods (`fn method<U>`) and bare type-parameter targets.
- [x] Template-based method lookup: concrete impl entries first, then `GenericImplTemplate` matching via `match_template_type`, impl type-parameter bound checking via `template_bounds_hold`, trait bound satisfaction through `type_implements_trait` (including generic trait impls), and on-demand method/associated-function instantiation (`instantiate_impl_method` + `register_method_function`) with concrete function keys and per-instance pending functions.
- [x] Expected-type inference for associated functions on generic type templates (`let p: Pair<u8, i64> = Pair::make(250, -5);`).
- [x] `just rustz-smoke` (QEMU) passed on 2026-12-25: `ring3.rs` uses generic inherent `Pair<T, U>` methods/associated functions (`first`, `make`, `swap`) plus generic trait impl `impl<T: Quantity> Quantity for Pair<T, T>` and bounded `impl<T: Quantity> Pair<T, T>`, printing `rustz: generic impls ok`; the on-Rustix sample adds a generic `Holder<T>` inherent impl and `impl<T: Amount> Amount for Holder<T>`.
- [x] Host tests: 317 tests for the core (323 with `hosted`).

### Milestone 17 — trait objects and dynamic dispatch (DONE locally 2026-12-27)

- [x] `&dyn Trait` / `&mut dyn Trait` two-word fat pointers `(data pointer, vtable pointer)`; `Ty::Dyn { trait_index, mutable }` with interned trait keys, `TypeExprKind::DynRef` parsing (`&dyn`/`&mut dyn` only — bare `dyn Trait` and `as &dyn` casts rejected), and object-safety validation (every method needs a `self`/`&self`/`&mut self` receiver; no `Self` in parameter/return types).
- [x] Coercion from `&Concrete`/`&mut Concrete` to `&dyn Trait`/`&mut dyn Trait` at expected-type positions (let annotations, call arguments, assignments, match arms), verifying the concrete type implements the trait including through generic trait impls, and recording vtable method function keys in trait declaration order in `Analysis.dyn_vtables`.
- [x] One read-only vtable per `(trait, concrete type)` emitted in the text segment's read-only tail with absolute method addresses; dyn method calls rewrite to `ExprKind::DynCall`, loading the vtable entry through `R11`/`R10` and calling indirectly; `&mut self` methods require `&mut dyn`, inherent methods are unavailable on trait objects, and trait objects are restricted to locals/parameters (no struct/enum/array/static storage, no matching, no returning `&dyn` past the frame).
- [x] `just rustz-smoke` (QEMU) passed on 2026-12-27: `ring3.rs` coerces two concrete types to `&dyn DynamicValue` and `&mut dyn DynamicCounter` (shared and mutable vtable dispatch through parameters and locals) printing `rustz: trait objects ok`; the on-Rustix sample dispatches a `&dyn Measured` object.
- [x] Host tests: 329 tests for the core (335 with `hosted`).

### Planned work

- [ ] Grow the language subset toward self-hosting: borrow checking/lifetimes, heap allocation/`String` and buffer formatting, advanced traits (generic traits, associated types/constants, trait objects in aggregates), and dynamic formatting beyond `__format`'s fixed specifier set.
- [ ] Generic traits, associated types/constants, and trait bounds on struct/enum type parameters; `Box<dyn Trait>`/by-value `dyn Trait` if heap allocation lands.
- [ ] Explicit turbofish type arguments at expression call sites if needed.
- [ ] `pub use` re-exports, grouped/glob `use` imports.
- [ ] Slice array patterns/rest patterns (`[a, ..]`); matching on `str`.
- [ ] Improve code generation: direct operand handling, constant folding, dead-code elimination, and compact addressing modes; measure output size and compile time against rustc-built equivalents.
- [ ] Self-compile milestone: rustz running on Rustix compiles `crates/rustz` into a working Rustix binary that runs in QEMU and reproduces its output.
- [ ] Integrate rustz outputs with the Rustix payload/image workflow (beyond the opt-in `probe-rustz` smoke) once the subset covers real applications.

**Exit criteria:** rustz compiles its own source on Rustix, the produced compiler runs in QEMU and compiles a program that runs on Rustix, and host tests plus QEMU smokes cover the documented subset and output contract.

### Rustc-replacement track (planned)

Long-term goal, stated by the project owner: rustz becomes a drop-in, full
replacement for `rustc` — able to build arbitrary Rust projects quickly, on
Rustix and on macOS, Windows, and Linux hosts. This is a multi-stage program,
not a committed schedule; each stage below has its own exit criteria and none
of it is validated yet. The near-term ordering is deliberate: language
completeness first, then self-hosting, then the Rustix tree, then the
driver/ecosystem surface, then non-x86_64 and non-Rustix targets, then
performance. Reaching "builds all Rust projects" requires the full language
(macros, async, unsafe/FFI, the standard library) plus every target ABI — the
milestones below sequence that work but do not claim it is small.

- [ ] **RC-1 — borrow checking and lifetimes.** Region inference for
  references/slices, borrow/move checking for locals and aggregates,
  lifetime parameters on functions/structs/enums/traits, and `'static`.
  Prerequisite for compiling real-world Rust; largest single language gap.
  First increments landed 2026-12-27/29 (352 host tests plus
  `just rustz-smoke`): lexical borrow checking with statement-region
  temporary loans promoted to last-use-expiring scope loans on place roots;
  provenance-based reference returns; lifetime parameters — `'a` syntax,
  region-tagged `&`/`&mut`/`&[..]`/`&dyn` types, `'static`, Rust's elision
  rules, unused/undeclared-lifetime diagnostics, and call-site region
  binding with return-type substitution (which subsumed the provenance
  approximation); and method lifetimes with alpha-equivalent trait/impl
  signature matching, region-carrying `&dyn` receivers, slice and
  trait-object returns, `&T`→`&dyn`/`&array`→`&[T]` coercion at every
  expected-type position, meet-based region binding (`Temp < Local <
  Named < Static`), place-level move tracking for `&mut`/`&mut [T]`/
  `&mut dyn` bindings and aggregate fields, and borrow storage in
  aggregates; and lifetime parameters on structs and enums
  (`struct S<'a, T> { r: &'a T }`) with per-region-argument monomorphized
  instances, literal/expected-type region inference, deep structural
  region binding/substitution at call sites, and covariant region
  compatibility (`Infer`/`'static`/rank subsumption in shared positions,
  exact regions under `&mut`), which subsumed the `'static`-only
  aggregate-borrow restriction. Remaining: lifetime parameters on
  traits/impls (methods exist only on concrete instances such as
  `impl S<'static>`), borrow fields in `const`/`static` initializers,
  full variance (distinct named regions never unify), higher-ranked
  lifetimes, and named-region bounds.
- [ ] **RC-2 — heap allocation and owned types.** `Box<T>`, `Vec<T>`,
  `String`, and buffer formatting (`format!`-style) over a Rustix allocator
  shim; required before rustz can compile `alloc`-dependent code including
  itself.
- [ ] **RC-3 — remaining trait system.** Generic traits, associated
  types/constants, trait objects in aggregates and return position,
  struct/enum type-parameter bounds, and the remaining object-safety/dyn
  corners.
- [ ] **RC-4 — macros.** `macro_rules!` with hygiene, then the std macros
  (`format!`, `vec!`, `println!`-family); proc macros are a separate later
  decision (a proc-macro host is effectively a second compiler).
- [ ] **RC-5 — unsafe and FFI surface.** Raw pointer arithmetic/casts,
  unions, `extern "C"` declarations and calls, inline assembly or a documented
  substitute, `transmute`-class intrinsics with safety diagnostics, and
  target-feature attributes — the substrate `core`/`std` and OS crates need.
- [ ] **RC-6 — self-host.** rustz (running natively on Rustix and as a host
  binary) compiles `crates/rustz` into a working compiler whose output
  reproduces its own behavior; dogfoods RC-1 through RC-5.
- [ ] **RC-7 — Rustix tree on rustz.** `librustix`, `rustix-user`, the
  userspace shell, and all standalone utilities build with rustz instead of
  rustc inside `build.rs`; `just verify-parallel`-equivalent QEMU validation
  passes on rustz-produced payloads.
- [ ] **RC-8 — rustc-compatible driver surface.** rustc-style CLI (crate
  inputs, `--extern`, `-C`/`-O`/`--edition`/`--cfg`, crate name/metadata), a
  crate-graph model so multi-crate projects build, rustc-compatible
  diagnostic rendering (including `--error-format=json`), and panic/runtime
  shims so compiled programs have defined startup/teardown.
- [ ] **RC-9 — `core`/`alloc`/`std` coverage.** Enough of the standard
  library for real crates: start with `core`/`alloc` subsets on Rustix, then a
  documented hosted-`std` subset per OS; maintain an explicit crate-compat
  matrix of what builds and what does not.
- [ ] **RC-10 — non-x86_64 and non-Rustix targets.** AArch64 backend first
  (Linux/macOS), then Windows (MSVC and GNU ABIs) with OS shims; each target
  gets its own ABI lowering, panic/runtime, and QEMU/hardware validation.
- [ ] **RC-11 — performance.** Optimizing pipeline (inlining,
  constant propagation/folding, dead-code elimination, register allocation,
  compact addressing), parallel compilation, and incremental builds; measured
  against rustc on a defined benchmark suite with published numbers.
- [ ] **RC-12 — ecosystem gate.** A defined set of real-world crates builds
  and runs on every supported target; "drop-in replacement" is only claimed
  once this gate passes, not before.

**Rustc-replacement exit criteria (aspirational):** rustz builds the Rustix
userspace tree and a documented set of external crates on Rustix, macOS,
Linux, and Windows without rustc/LLVM, at a compile-time and output-quality
level competitive with rustc, with diagnostics and driver behavior
compatible enough to substitute in existing build workflows.

---

## Cross-cutting acceptance gates

Every milestone should include the relevant subset of these gates:

1. **Design:** documented ownership, invariants, resource limits, error semantics, and unsupported cases.
2. **Tests:** host tests for pure policy and malformed/boundary input; integration tests for hardware-facing behavior.
3. **Safety:** review unsafe blocks, pointer provenance/access, integer overflow, privilege boundaries, concurrency, and cleanup/rollback paths.
4. **Build:** format, host tests, target check, and final ELF link as appropriate.
5. **Boot/integration:** QEMU tests for changes to boot, paging, descriptors, interrupts, drivers, processes, or persistence.
6. **Documentation/status:** update architecture and roadmap docs; never check off a criterion without evidence.
7. **Compatibility:** claim Unix/POSIX behavior only for the exact documented subset with conformance-style tests.
8. **Privilege boundaries:** test user/kernel fault separation, file ownership and special permission bits, credential confidentiality, trusted `sudo` command lookup, and recovery assumptions.
9. **Resource readiness:** do not begin process, VFS-cache, or driver workloads that require dynamic allocation, active mappings, DMA, wall-clock time, or secure randomness until the corresponding service and failure behavior are validated.

## Working rule

Prefer a small end-to-end vertical slice over broad, unbootable scaffolding. A source file, interface, or architecture document is not proof that the corresponding subsystem is operational. When a check cannot run, record the exact environment blocker and leave that acceptance gate pending.

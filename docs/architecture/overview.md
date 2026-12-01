# Architecture overview

## Goals

Rustix is a from-scratch operating system project with its own kernel, written in Rust. The intended initial platform is 64-bit x86 (`x86_64`), with a Unix-like process and file-descriptor model. The kernel should eventually own machine initialization, physical and virtual memory management, interrupt handling, scheduling, system calls, and device policy. A bootloader is a transport into the kernel, not a replacement for those facilities.

Unix-like is a compatibility direction. It does **not** mean the current kernel is POSIX-compliant, nor does it commit the project to a particular existing kernel's internals. Compatibility profiles and a userland should be defined only after the underlying process, descriptor, and syscall semantics are implemented and tested.

## Current implementation

1. Cargo builds a `no_std`, `no_main` ELF for `x86_64-unknown-none` and uses Limine for the boot handoff.
2. `_start` initializes COM1 and exception diagnostics, captures a validated boot snapshot and frame-allocator state, activates a clone of Limine's page tables, configures the validated single-vCPU APIC/PIT path, installs bounded heap growth, and starts the shell runtime when timer and UART IRQ setup succeed.
3. After core setup, default boot prepares and launches the bundled static ELF `rustix-init` in Ring 3. The initial syscall subset supports ABI discovery, console write, exit/wait, selected descriptor operations, bounded anonymous mappings, spawn, and exec. The runtime is fixed-capacity, cooperative, and keeps maskable interrupts disabled during user execution.
4. Crabshell remains a kernel-mode COM1 development/recovery shell. It reads an ASCII command line from a bounded IRQ queue and waits cooperatively while idle; polling is fallback. Its separately packaged `crabshell` `no_std` parser performs no allocation or kernel I/O.
5. The kernel library contains checked memory accounting, bounded ACPI/IRQ/time/input/scheduler policies, heap tests, a bounded VFS, and read-only ROFS v1 parsing. An opt-in q35/OVMF test exercises a legacy virtio-blk DMA read and ROFS mount.

The shell and RAM filesystem run in kernel mode; RAMFS files exist only in RAM and disappear at reboot. A separate documented ROFS v1 backend is read-only and exercised only by the opt-in QEMU storage smoke; it is not exposed through process syscalls. Kernel-origin exceptions remain fatal; while the controlled process callback is installed, supported noncritical CPL3 exceptions terminate that process, with QEMU coverage for CPL3 #PF/#GP/#UD/#DE and malformed syscall-return termination. This bounded diagnostic/runtime path is not general exception recovery. Selected timer/UART/PS/2 IRQ routes are enabled after APIC, IDT, and handler setup. The single-vCPU scheduler supports cooperative waits/yields and PIT-driven preemption; IRQ-safe locking protects the global heap, while IRQ/exception allocation remains prohibited. Timer context switches preserve x87/SSE state with per-context FXSAVE areas. The active page tables are an owned clone of Limine's reachable hierarchy, with bounded active mapping and a global heap consisting of a 256 KiB BSS arena plus up to 1 MiB of frame-backed growth. The default kernel launches a controlled Ring 3 `rustix-init` through the documented syscall ABI; process execution remains bounded and cooperative, not a general userspace scheduler. There is no clean-room kernel mapping policy, general-purpose MMIO/mapping policy, complete frame reclamation policy, SMP, userspace process scheduler, writable on-disk filesystem, or network stack.

## Intended layers (planned)

```text
User programs and system utilities
        | versioned syscall ABI
Kernel services: processes, descriptors, VFS, IPC, signals
        | explicit ownership and authorization checks
Core kernel: scheduler, virtual memory, physical frames, interrupts
        | narrow architecture abstractions
x86_64 platform: paging, exceptions, timers, AP startup, drivers
        | Limine boot handoff only
Firmware and hardware
```

The diagram is a target decomposition, not a claim that those layers are implemented. Architecture-independent policy should live in safe Rust where possible; privileged instructions and raw device access should stay in small, reviewed architecture modules.

## Design constraints

- **Freestanding:** kernel code does not link `std`; global allocation is bounded, frame-backed growth is explicit, and allocation is forbidden in IRQ/exception context.
- **Explicit unsafe boundaries:** raw pointers from boot protocol responses and x86 port I/O are unsafe. Each use must document its preconditions and remain short-lived.
- **Fail visibly:** early boot failures should produce serial diagnostics where possible and then halt, rather than continue with invalid machine state.
- **Checked arithmetic:** physical ranges, sizes, and address translations must reject overflow.
- **Append-only ABI:** syscall ABI v1 is documented and versioned. Existing numbers, meanings, and error values must not be repurposed; new calls require explicit semantics and tests. The ABI's existence does not imply POSIX compatibility or a general application environment.
- **Hardware-independent tests:** parsing, range arithmetic, and policy should be testable as ordinary host-side Rust wherever possible.

## Boot and CPU assumptions

The current target is x86_64, with a 4 KiB page-oriented linker layout and no red zone. Limine performs the initial platform setup required by its protocol. Rustix must not assume that receiving a memory-map response means it owns the loader's page tables or can overwrite reserved regions. The bootstrap enables only validated single-vCPU APIC routes after their handlers and EOI paths are ready; it does not start application processors. Timer preemption is enabled only after the scheduler runtime is live.

See [Boot protocol](boot.md), [Memory management](memory.md), [x86_64 drivers](drivers.md), [Crabshell](crabshell.md), and [the roadmap](../roadmap/README.md) for subsystem boundaries and planned acceptance criteria.

# x86_64 drivers

## Driver boundary

Rustix keeps privileged platform access in `src/arch/x86_64/`. Device-facing routines should be small, explicit about polling/interrupt assumptions, and separated from policy such as terminal input or process I/O. The current drivers are intentionally early-boot building blocks, not a finished device model.

## Implemented drivers

| Driver | Source | Status and limits |
|---|---|---|
| 16550-compatible COM1 serial | [`src/arch/x86_64/serial.rs`](../../src/arch/x86_64/serial.rs) | Polling formatted output and early-boot input; after APIC setup, IRQ4 drains RX bytes into a bounded queue and wakes the cooperative shell. Bounded transmit waits remain in use. |
| x86 port I/O primitives | [`src/arch/x86_64/io.rs`](../../src/arch/x86_64/io.rs) | Small unsafe `in`/`out` wrappers used by platform drivers. |
| PS/2-compatible keyboard controller | [`src/arch/x86_64/keyboard.rs`](../../src/arch/x86_64/keyboard.rs) | Bounded IRQ1 drain into a raw-scancode queue, plus non-blocking polling fallback; filters auxiliary-device and controller-error bytes. |
| Local APIC, I/O APIC, and PIT | [`src/arch/x86_64/apic.rs`](../../src/arch/x86_64/apic.rs) | One-vCPU MADT-routed IRQ delivery; PIC routes remain masked. PIT supplies the approximately 100 Hz scheduler tick. |
| Legacy transitional virtio-blk | [`src/arch/x86_64/virtio_blk.rs`](../../src/arch/x86_64/virtio_blk.rs) | Opt-in QEMU q35/OVMF path only: selected segment-0 devices, firmware-assigned I/O BAR, 32-bit identity DMA, one bounded split queue per device, one-sector polled reads/writes, negotiated flush when offered, timeout reset, and explicit DMA-frame reclamation. `storage-smoke` stays read-only; `storage-write-smoke` uses a disposable image. Since ABI 1.12 boot enumerates every matching function in PCI order (bounded by `DiskManager`'s 4 managed + 4 reported-unmanaged slots) and `src/storage.rs` owns each driver's filesystem state. Physical-device use is unsupported: there is no IOMMU setup or non-coherent cache maintenance, and no physical target has been selected. |

The PS/2 driver assumes a legacy controller is present. Initialization uses bounded waits; raw scancodes are not translated, and USB HID is unsupported. UART and keyboard IRQ paths use bounded queues to wake tasks waiting for input; runnable threads are also subject to PIT preemption. Polling remains available for early boot/fallback.

## Driver development rules

- Keep port I/O, MMIO, DMA, and interrupt entry points in architecture/device modules; do not expose raw I/O ports to generic kernel services.
- Document required privilege level, device assumptions, concurrency/interrupt context, and whether a call can block.
- Bound waits in early boot, avoid allocation in low-level paths, and propagate/report device absence rather than hanging startup.
- Separate raw hardware events from key mapping, terminal semantics, and user-visible input policy.
- Add emulator/hardware tests when an integration harness exists; host tests alone cannot validate port I/O.

## Driver status and remaining work

`src/time.rs` provides host-tested PIT divisor selection and monotonic tick arithmetic; the x86_64 APIC driver programs the PIT and delivers live ticks. This is a monotonic tick source, not wall-clock time. Single-vCPU timer preemption is implemented with IRQ-safe locking and validated context switching; SMP still requires separately designed per-CPU and synchronization rules. Boot copies MCFG, validates complete ECAM windows, temporarily maps validated pages read-only/UC, and reads PCI function headers for a bounded 256-bus/128-function inventory. The separate opt-in storage path then uses PCI configuration mechanism 1 only for selected transitional virtio-blk functions; it reads firmware-assigned I/O BARs without probing or assigning resources, and since ABI 1.12 initializes every matching device in PCI order for the bounded `DiskManager` (whole disks only, no partition discovery). `src/dma.rs` and `src/block.rs` provide the host-tested ownership and bounded block contracts used by the QEMU driver. `src/rwfs.rs` contains a bounded writable filesystem with host-tested checkpointed file replacement. RWFS is not connected to the generic VFS. See [storage.md](storage.md) for its format, append-only allocator, recovery limits, and ROFS v1 constraints. The M7 DMA disposition is QEMU-only: no physical target is selected, and physical-device support is explicitly unsupported until identity addressing, coherency/cache maintenance, and isolation requirements are reviewed for a specific device. No IOMMU, non-coherent cache support, generic BAR/capability handling, physical-hardware validation, framebuffer/console output, or networking is implemented. The opt-in writable block probes validate only the configured QEMU device path.

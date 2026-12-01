# Read-only storage slice (M5a)

## Supported QEMU device path

The opt-in `just storage-smoke` workflow configures QEMU `q35` with one transitional `virtio-blk-pci` device (`disable-modern=on`, queue size 8) and an eight-sector raw image attached read-only. OVMF assigns its segment-0 I/O BAR. Rustix selects only the enumerated `1af4:1001` PCI function with mass-storage/SCSI class codes, reads its firmware-assigned I/O BAR without probing or rewriting it, and uses PCI configuration mechanism 1 for the selected function only.

The driver is deliberately narrow: one queue, 3–8 descriptors, one 512-byte sector per polled request, a bounded completion loop, 32-bit DMA addresses, and no optional virtio features. Two contiguous allocator-owned frames hold the legacy split queue; a separate allocator-owned frame holds the request header, data sector, and status. The queue remains protocol-shared until reset. Request data uses the `DmaBuffer` CPU/device handoff. On timeout, the driver requests a device reset and clears PCI bus mastering; it returns tokens only after reset and command-register readback confirm quiescence. If that cannot be confirmed, frames are intentionally leaked rather than reused. `shutdown` performs the same stop-before-reclaim sequence.

This is a QEMU test path, not a general PCI authorization policy. Its `IdentityDmaPolicy` assertion is justified only by this configured coherent identity-DMA emulator path. There is no IOMMU setup, isolation from other physical memory, non-coherent cache maintenance, general BAR assignment/probing, capability traversal, writable request support, partition discovery, interrupt-driven block I/O, or physical-hardware validation. A timeout by itself is never treated as proof that DMA has stopped.

## ROFS v1 on-disk format

All values are little-endian. The block and sector size is exactly 512 bytes. The image begins directly with the filesystem; there is no partition table or offset. CRC fields use the reflected IEEE CRC-32 algorithm (polynomial `0xedb88320`, initial and final XOR `0xffffffff`), stored as little-endian `u32`.

### Sector 0: superblock

| Byte range | Field |
|---|---|
| 0–7 | Magic `RUSTIXFS` |
| 8–9 | Version (`1`) |
| 10–11 | Sector size (`512`) |
| 12–15 | Reserved; must be zero |
| 16–23 | Total sectors (`u64`) |
| 24–31 | Inode-table starting LBA (`u64`, exactly `1` in v1) |
| 32–35 | Inode count (`u32`, 1–128) |
| 36–39 | Inode size (`u32`, exactly 64) |
| 40–43 | CRC-32 of exactly `inode_count * 64` bytes from the inode table |
| 44–47 | CRC-32 of bytes 0–43 |
| 48–511 | Reserved; must be zero |

The table occupies `ceil(inode_count * 64 / 512)` sectors and is bounded to 16 sectors. Its extent and the declared total-sector count must fit the block-device geometry.

### Inode table: 64-byte records

| Byte range | Field |
|---|---|
| 0 | Kind: 0 unused, 1 directory, 2 regular file |
| 1 | UTF-8 name length (0–32) |
| 2–3 | Parent inode index (`u16`) |
| 4–35 | UTF-8 name bytes, zero-padded to 32 bytes |
| 36–43 | Data start LBA (`u64`) |
| 44–51 | File size in bytes (`u64`) |
| 52–55 | Data extent length in sectors (`u32`) |
| 56–59 | Reserved; must be zero |
| 60–63 | CRC-32 of bytes 0–59 |

Inode zero is the root directory: parent zero, name `/`, and no data extent. Other live inode names are nonempty path components: `/`, NUL, `.`, and `..` are not permitted inside a component. Sibling names are unique; each live node must reach the root through directory parents. Unused records must have zero fields. Directories have no data extent. Empty files have no extent. Nonempty file extents start after metadata, fit the declared volume, hold the complete file size, and must not overlap each other.

Mounting validates geometry, every checksum, reserved bytes, names, parent chains, duplicate siblings, and extents before publishing a filesystem. Reads are synchronous and read-only; errors propagate as `FsError::Io`. Corrupt metadata or device errors fail the mount/read and are not repaired. The format has no timestamps, permissions, links, writes, flush semantics, or crash-recovery protocol.

`scripts/boot.py storage-smoke` deterministically emits the fixture image `target/rustix-rofs-smoke.img`: eight sectors containing `/docs/note`, with 600 bytes whose sector boundary at offset 512 is `a` then `b`. The QEMU probe reads eight bytes at offset 510 and requires `aabbbbbb`; it then submits an unsupported request and verifies device-error reporting, suppresses a queue notification to exercise the bounded timeout/reset path, and confirms allocator frame return. The timeout case validates the driver's bounded recovery path after a deliberate missing notification; it does not simulate an arbitrary physical device hang. Host tests independently cover valid mount/lookup/read, malformed metadata, block I/O failures, and DMA ownership transitions.

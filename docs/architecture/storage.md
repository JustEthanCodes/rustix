# Storage architecture

## M5b write/flush contract foundation

`src/block.rs` now defines an opt-in `WritableBlockDevice` capability alongside the existing read-only `BlockDevice` contract. Checked writes validate sector alignment, range, and transfer bounds before dispatch. A completed write is not necessarily durable; `flush` must make all earlier completed writes durable, and must return `FlushUnsupported` when it cannot provide that guarantee. Host tests exercise validation and device/flush error propagation.

The checked contract and opt-in QEMU probes are block-layer foundations, and the default M5a smoke remains read-only. The separate RWFS implementation is described below. `just storage-rwfs-smoke` exercises a disposable raw image across two OVMF boots: one boot formats and mutates RWFS, then a fresh QEMU process remounts the same image and verifies the committed file generation and metadata. `just storage-boot-smoke` provisions a disposable image, executes ordinary `write`/`cat` through the normal QEMU Crabshell, then verifies the written file after a cold process restart and RWFS remount; this passed locally on 2026-12-04. Ordinary paths persist on RWFS; the former transitional `pfs` namespace was removed by the Milestone 6 flip. `just storage-rwfs-powercut-smoke` now halts the guest before the new root-record write after flushing the candidate data and metadata, hard-kills QEMU, and verifies the previous generation after a fresh OVMF mount. This is a deterministic QEMU process-interruption check, not physical-media or arbitrary power-loss proof. A writable filesystem must refuse writable mounting when it cannot establish the flush guarantee; it must not infer durability from a successful write request.

The bounded ACPI power API parses legacy System-I/O PM1 controls plus a restricted root-level DSDT `_S5_` package for shutdown, and accepts reboot only when FADT supplies a validated System-I/O reset GAS. Its contract flushes writable storage before masking interrupts and writing power registers; a flush error prevents the transition, and unsupported reboot fails before flushing. Since ABI 1.12 the flush step walks every mounted RWFS volume through `DiskManager::flush_all`, which continues past individual failures and reports the first error so remaining volumes are still attempted; this replaces the earlier single-mounted-RWFS `PowerFlush` adapter. The isolated `just acpi-shutdown-smoke` and `just acpi-reboot-smoke` probes use `NoWritableVolumes` before any writable device or filesystem is mounted, and require OVMF/QEMU to exit after the respective guest request; both passed as part of `just verify` on 2026-12-04. `just power-smoke` additionally writes an RWFS file before an in-guest ACPI reboot and reads it after the guest reaches init again on the same QEMU socket and disk; it also exercises root-only shutdown and QEMU exit. This validates only the configured QEMU/OVMF path, not arbitrary power loss, physical-media durability, or physical-hardware support.

## M5a read-only storage slice

## Supported QEMU device path

The opt-in `just storage-smoke` workflow configures QEMU `q35` with one transitional `virtio-blk-pci` device (`disable-modern=on`, queue size 8) and an eight-sector raw image attached read-only. OVMF assigns its segment-0 I/O BAR. Rustix selects only the enumerated `1af4:1001` PCI function with mass-storage/SCSI class codes, reads its firmware-assigned I/O BAR without probing or rewriting it, and uses PCI configuration mechanism 1 for the selected function only.

The driver is deliberately narrow: one queue, 3–8 descriptors, one 512-byte sector per polled request, a bounded completion loop, 32-bit DMA addresses, and only the read-only and flush feature bits needed by these probes. Two contiguous allocator-owned frames hold the legacy split queue; a separate allocator-owned frame holds the request header, data sector, and status. The queue remains protocol-shared until reset. Request data uses the `DmaBuffer` CPU/device handoff. On timeout, the driver requests a device reset and clears PCI bus mastering; it returns tokens only after reset and command-register readback confirm quiescence. If that cannot be confirmed, frames are intentionally leaked rather than reused. `shutdown` performs the same stop-before-reclaim sequence.

This is a QEMU test path, not a general PCI authorization policy. Its `IdentityDmaPolicy` assertion is justified only by this configured coherent identity-DMA emulator path. M7 explicitly leaves physical-device DMA unsupported: no physical target is selected, and Rustix has no IOMMU setup, isolation from other physical memory, or non-coherent cache maintenance. Do not enable this driver for a physical device without a target-specific address-translation, coherency, ownership, and quiescence review. General BAR assignment/probing, capability traversal, partition discovery, interrupt-driven block I/O, and physical-hardware validation are also absent. The driver and filesystems consume the whole block device starting at LBA 0: raw-sector images with Rustix filesystem metadata at that offset are the only supported layout. MBR/GPT partition tables are not parsed, so partitioned disks are unsupported. The default `storage-smoke` remains read-only. A separate `storage-write-smoke` negotiates only the virtio-blk read-only/flush features it understands and tests one sector write plus flush on its disposable fixture; it is not a writable filesystem or crash-safe transaction test. A timeout by itself is never treated as proof that DMA has stopped.

## ROFS v1 on-disk format

All values are little-endian. The block and sector size is exactly 512 bytes. The image begins directly with the filesystem at LBA 0; there is no partition table or offset. This raw-sector image layout is the only currently supported storage layout; Rustix does not discover MBR or GPT partitions. CRC fields use the reflected IEEE CRC-32 algorithm (polynomial `0xedb88320`, initial and final XOR `0xffffffff`), stored as little-endian `u32`.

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

`scripts/boot.py storage-smoke` deterministically emits the fixture image `target/rustix-rofs-smoke.img`: eight sectors containing `/docs/note`, with 600 bytes whose sector boundary at offset 512 is `a` then `b`. The QEMU probe reads eight bytes at offset 510 and requires `aabbbbbb`, verifies that the read-only device rejects writes, then submits an unsupported request and verifies device-error reporting, suppresses a queue notification to exercise the bounded timeout/reset path, and confirms allocator frame return. `storage-write-smoke` attaches the same disposable fixture read-write, writes and flushes sector 7, reads it back in-kernel, then verifies the raw image after QEMU stops. This proves the configured QEMU block write/flush path only; it does not prove filesystem atomicity or reboot recovery. The timeout case validates the driver's bounded recovery path after a deliberate missing notification; it does not simulate an arbitrary physical device hang. Host tests independently cover valid mount/lookup/read, malformed metadata, block I/O failures, and DMA ownership transitions.

## Filesystem layout and planned mounts

The path table distinguishes the filesystem/account layout now provisioned on RWFS from future virtual interfaces and mounts. The ROFS v1 test fixture still contains only `/docs/note`; it is separate from the persistent RWFS root used by normal shell and syscall paths. The volatile RAM filesystem remains an optional backend.

| Path | Planned role and constraints |
|---|---|
| `/home` | User home directories; `/home/Public/` is provisioned root-owned with sticky mode `01777` when a second account is created. |
| `/root` | Root user's home directory. |
| `/etc` | Root-owned configuration; normal users may read permitted files but cannot modify them. |
| `/usr` | Root-owned system software and shared data; normal users may read and execute permitted files. |
| `/usr/Apps` | Globally installed `.app` GUI applications. |
| `/usr/bin` | Globally installed extensionless command-line tools. |
| `/usr/sbin` | Reserved for system-administration tools if needed. |
| `/dev` | Device interfaces; it is not ordinary persistent file storage. |
| `/proc`, `/sys` | Future virtual interfaces, not ordinary on-disk directories. |
| `/tmp` | Volatile temporary storage with sticky-directory semantics (mode equivalent to `01777`). |
| `/var` | Variable system data; contents and persistence policy remain to be defined. |
| `/run` | Volatile runtime state. |
| `/mnt`, `/media` | Mount points; actual usage depends on later storage and device policy. |
| `/boot` | Boot files; placement and update behavior depend on later storage/boot design. |

RWFS mounts and account/system directories are provisioned, with ownership, permission, and sticky-directory checks enforced by RWFS and syscall dispatch. Generic-VFS integration remains unimplemented; `/dev`, `/proc`, `/sys`, `/tmp`, `/run`, and device/media mount policy remain planned rather than implemented services.

### Ownership and permissions

Persistent inode records store a `u32` owner UID, a `u32` primary GID, and mode bits `0o777` plus the directory sticky bit `0o1000`. Setuid/setgid bits and supplementary groups are unsupported; access selects owner, primary-group, or other bits. UID 0 bypasses read/write checks and may execute only when at least one execute bit is set. File creation defaults to `0o666 & !umask`, directory creation to `0o777 & !umask`, and umask is restricted to `0o777`. RWFS persists and enforces access for lookup, read, create, and replace; `check_access` exposes read/write/execute checks, and `set_mode` permits the inode owner or UID 0 to change mode. Empty-file/empty-directory removal and non-replacing rename require write+execute access to the relevant parent directories. In sticky source directories, mutation is restricted to UID 0, the directory owner, or the entry owner. Sticky bits on files are rejected. This policy is implemented in RWFS and enforced through validated syscall dispatch (including the account model in `src/accounts.rs`); it is not integrated with the generic VFS.

### Planned account and system-file policy

`/etc` and `/usr` are provisioned root-owned and writable only by root; ordinary users may read permitted configuration and execute permitted programs. Readable account identifiers, home paths, and shell names are stored separately from root-only password hashes in `/etc/passwd` and `/etc/shadow`. `/usr/Apps` is reserved for globally installed `.app` GUI applications, `/usr/bin` contains extensionless command-line tools, and `/usr/sbin` remains reserved for administration tools if needed. The account database is implemented by `src/accounts.rs` (see [`accounts.md`](accounts.md)) and enforced through syscall dispatch, not the generic VFS. `/home/Public` sticky provisioning and the current `/etc`/`/usr` restrictions are implemented; GUI app installation remains deferred to M12.

### No-space and partial-write contract

RWFS deliberately uses a single-contiguous-extent, all-or-error contract for each file write; multi-extent files and capacity-driven positive-short writes are not implemented. Whole-file create/replace reserves one complete extent and validates the candidate metadata before writing. If no complete extent fits, it returns `NoSpace` without issuing writes, leaving the prior file and checkpoint unchanged. At EOF, `append_file_data` extends the existing extent in place only when it reaches the allocation frontier; it writes the affected tail sectors, preserves any old partial-sector prefix, flushes data before the metadata commit, and either commits the complete append or returns an error. If the frontier lacks room, it returns `NoSpace` without writing a prefix or searching for a second extent. If the existing extent is not at the frontier, the syscall falls back to whole-file replacement, which requires a fresh contiguous extent. The shared descriptor offset advances only after the complete RWFS transaction commits. Thus disk-capacity exhaustion never yields a positive short file write; a positive prefix can still be reported when copying a user buffer faults after transferring a prefix, and pipe writes may be short when bounded pipe capacity is exhausted. No operation silently truncates, overwrites unrelated files, or reclaims live data to make room. Host tests cover no-space rejection before device operations and all-or-nothing replacement recovery on a simulated stable disk.

## M5b bounded writable filesystem (initial implementation)

`src/rwfs.rs` provides a bounded formatted/mounted filesystem with a fixed 256-inode table (encoded length derives from the stored inode count, so volumes formatted at former smaller caps mount unchanged), directory lookup/enumeration, create-directory/create-file, permission-checked reads, whole-file replacement, owner/root mode changes and access checks, removal of files or empty directories, and non-replacing rename. Inode records persist owner UID, primary GID, mode, file size, and extents; create modes apply the requested umask, and RWFS mutations use the shared permission policy. Sticky-directory restrictions are enforced for remove and rename. The filesystem is not mounted through the generic VFS, but is exposed through validated process syscalls.

The interactive `just run` workflow explicitly builds the QEMU-only `qemu-storage` feature, starts q35 with OVMF and a dedicated `target/rustix-persistent.img`, and keeps the volume mounted for the kernel shell lifetime. If that path does not exist, the host runner creates it exclusively and invokes a separate provisioning image; `format_rwfs` also refuses nonzero root sectors. Existing images are never autoformatted. An absent device, unsupported geometry, corrupt volume, or mount error is reported and falls back to the volatile RAM shell. Ordinary shell paths and file commands operate on the mounted RWFS (the Milestone 6 default flip); the volatile backend remains available through the explicit `ramfs` root namespace (`status`, `ls`, `cat`, `write`, `mkdir`, `rm`, `rmdir`), and process syscalls serve the same RWFS mount. This virtio path remains specific to the configured QEMU q35/OVMF coherent identity-DMA environment and is not physical-device support.

### Default filesystem (Milestone 6, kernel shell flip landed)

The default flip has landed for the kernel shell and syscall paths: persistent RWFS is the default root filesystem for ordinary shell paths, syscall file descriptors, accounts, and preinstalled tools, so ordinary paths persist across restarts. `RamFs` is not removed; it remains an optional volatile backend reached explicitly through the `ramfs` command namespace, may later back volatile mounts such as `/tmp` and `/run`, and remains the banner-labelled fallback session when no persistent volume mounts. The transitional `pfs` namespace was removed in the same change — ordinary RWFS paths replace it and it is not kept as an alias. `just storage-boot-smoke` proves ordinary-path persistence and `ramfs` volatility across a cold restart; the userspace shell likewise starts on RWFS paths via syscalls.

The metadata snapshot has a 32-byte header followed by 80-byte inode records, capped by the checkpoint layer's 32 KiB limit. Record CRCs, the enclosing root metadata CRC, reserved bytes, UTF-8 component names, parent chains, duplicate siblings, permission modes, tombstones, inode generations, and extent bounds/overlap are validated before mount. The root inode is record zero. Removed inode slots become generation-bearing tombstones and may be reused; `RwfsNode` handles and RWFS open-file descriptions carry `(inode index, generation)`, so a stale handle cannot alias a new object in a recycled slot.

Data extents are allocated with bounded first-fit search while excluding live extents and extents referenced by the previous checkpoint snapshot. Reclaim republishes the current metadata into both root slots; after both commits succeed, extents no longer referenced by current metadata can be reused. A mount starts with the older-root extent set unknown and conservatively allocates at the high-water frontier until a successful reclaim establishes a safe view. Live data is never moved, so fragmentation can still produce `NoSpace` even when the volume has enough aggregate free sectors.

Whole-file replacement follows this implemented order:

1. Reserve a bounded first-fit extent, excluding current and fallback-snapshot references. If an otherwise suitable extent is protected only by an older root, first reclaim by committing current metadata to both roots. Validate the candidate metadata before writing file contents. If no extent fits even after reclaim, return `NoSpace` without a data or checkpoint write.
2. Write the complete new file contents to the reserved extent and flush them. The active file and its data remain untouched.
3. Invalidate the inactive root and flush; write and flush the candidate metadata bank; write and flush the next-generation root record.
4. Publish the new in-memory generation only after the final flush succeeds. After any I/O failure the handle is latched stale and requires remount before further use; the shell attempts an in-place remount automatically and keeps reporting the stale state if that fails.

Host tests model volatile sectors separately from the flush-stable image. They cut before each of the eight one-sector replacement write/flush operations, discard volatile writes on recovery, and verify that remount selects the old complete file until the final commit flush makes the new file durable; the successful path selects the new generation. Other tests verify persistent UID/mode across remount, owner/group/other execute checks, owner/root mode changes, sticky-directory remove/rename authorization, empty-directory enforcement, cycle rejection, stale-node behavior after removal, corruption fallback, I/O error propagation, and no-space behavior. The opt-in `just storage-rwfs-smoke` prepares a disposable image, replaces `/etc/shadow`, then verifies the committed generation, contents, UID, mode, and data sector after a fresh OVMF process remount. `just storage-rwfs-powercut-smoke` prepares the same known state, starts a second replacement, and hard-kills QEMU at the pre-root-record-write boundary after data and candidate metadata flushes; a fresh OVMF process must recover the previous generation and contents, and the previous data sector is checked directly. This validates a deterministic QEMU process interruption at one checkpoint boundary, not physical-media or arbitrary power-loss behavior. Checksums detect accidental damage; they are not authentication.

## Multi-disk RWFS volumes and mount routing (ABI 1.12)

`src/storage.rs` replaces the single-device assumption with `DiskManager`, a fixed-capacity owner of discovered QEMU transitional virtio-blk functions and their filesystem state. Device slots are assigned stable per-boot indices in PCI-address order (`disk0`, `disk1`, …): at most `MAX_MANAGED_DISKS` (4) devices are driven, up to `MAX_UNMANAGED_DISKS` (4) further detected devices are reported through the ABI as unmanaged and never touched, and devices beyond that are counted in a boot diagnostic only. Each managed slot is one of: a live `Rwfs` volume (mounted at a directory, or formatted-but-unmounted), a driver-owned device whose probe found no RWFS (blank or foreign — format-eligible only through the explicit destructive path), or an unsupported device (driver init failed, write-protected, or no flush). The first mountable RWFS volume becomes the boot root at `/`; every other formatted volume stays unmounted until `disk_mount` places it at an existing directory.

Path-based filesystem syscalls route through the mount table: the canonicalized absolute path is matched against mountpoints by longest prefix, and the remainder resolves inside the selected volume's inode tree. `.`/`..` normalize before routing, an exact mountpoint match resolves to that volume's root, and `/` always selects the boot root. Open file descriptions record their volume index, so `read`, `write`, `seek` (including `SEEK_END`), `dup`, spawn inheritance, and `fstat`-family operations keep using the correct disk regardless of later mounts. Account verification/administration, password, audit, and system-provisioning operations remain anchored to the boot root volume deliberately. `rename` requires both endpoints to canonicalize into the same volume and returns `-ENOTSUP` across volumes. There is no unmount: a mounted disk cannot be reformatted until reboot, and `disk_format` rejects mounted volumes before any device write.

`disk_format` (syscall 54) is root-only, requires the explicit `RSI = "RDSKFMAT"` confirmation at decode, and runs `format_rwfs`'s blank-root check — a non-blank device is refused, so formatting is destructive but never silently overwrites recognized data. It is non-atomic on I/O failure: the driver handle returns to its managed slot, but partial sectors may remain. `disk_mount` (53) requires an absolute path to an existing directory resolved in the pre-mount namespace, rejects `/` for non-root volumes and duplicate mountpoints, and never formats — an unformatted or foreign disk fails with `-ENOTFORMATTED`. `disk_list`/`disk_info` (51/52) are unprivileged and return the fixed 304-byte wire record documented in `syscall-abi.md`.

This remains a QEMU-only path: transitional virtio-blk, whole disks only (no partition table), 512-byte sectors, coherent identity DMA, and the same single-vCPU/IF-disabled dispatch assumptions as the single-disk driver. There is no physical-hardware claim. Host tests in `src/storage.rs` cover ID ordering, route longest-prefix/`..` behavior, mountpoint rejection cases, mounted-format rejection without device writes, format confirmation plumbing, and flush-all success/failure; `just diskutil-smoke` exercises the full flow in QEMU with two whole-disk images.

### RWFS metadata snapshot v3 (v1/v2 remain readable)

The current inode table uses 80-byte records after a 32-byte header. All integers are little-endian and all CRCs use the ROFS v1 reflected IEEE parameters. Header fields are: magic `RWMETA01` (bytes 0–7), version 3 (8–9), inode count 1–256 (10–11), inode record size 80 (12–13), header size 32 (14–15), high-water data LBA (16–23), and volume sector count (24–31). The decoder accepts version 1 images without tombstones and version 2 images with tombstones. Legacy entries receive generation 1 when loaded; the next successful mutation writes v3.

Each inode record stores kind (byte 0: 0 tombstone, 1 directory, 2 file), component length (1), parent index (2–3), UTF-8 name padded to 32 bytes (4–35), owner UID (36–39), primary GID (40–43), mode (44–45), zero reserved bytes (46–47), data start LBA (48–55), size (56–63), data sectors (64–67), generation (68–75), and CRC-32 of bytes 0–75 (76–79). In v1/v2, bytes 68–75 must be zero. V3 live entries and tombstones require nonzero generations; removing a node advances the generation and stores that value in its tombstone, and slot reuse preserves it. Directories and empty files have no extent; nonempty file extents are bounded by the volume and non-overlapping. Root is inode zero with name `/` and parent zero.

The checkpoint layout reserves root sectors at LBA 0 and 1. Each root points to its own 64-sector metadata bank: slot A begins at LBA 2, slot B at LBA 66, and file-data allocation begins at or after LBA 130. Metadata is capped at 32 KiB.

### Checkpoint root record encoding v1

A committed root sector is little-endian and uses CRC-32 with the same parameters:

| Byte range | Field |
|---|---|
| 0–7 | Magic `RUSTIXW1` |
| 8–9 | Format version (`1`) |
| 10–11 | Sector size (`512`) |
| 12–15 | State (`1` = committed) |
| 16–23 | Generation (`u64`, nonzero) |
| 24–31 | Metadata-bank LBA (fixed by root slot) |
| 32–35 | Metadata byte length (`u32`, 1–32768) |
| 36–39 | Metadata sector count (`u32`, exactly `ceil(length / 512)`) |
| 40–43 | CRC-32 of exactly the metadata bytes |
| 44–47 | CRC-32 of bytes 0–43 |
| 48–511 | Reserved; must be zero |

An all-zero root sector denotes an unused slot. `rwfs` implements this root-record codec, validates metadata-bank checksums and the RWFS inode schema on mount, and writes checkpoint snapshots with the ordering above. A valid root paired with an invalid nonzero root is selected read-only; duplicate generations also disable writes. A corrupt newest metadata snapshot — whether detected by CRC or CRC-valid but semantically invalid when decoded — falls back to a valid older snapshot read-only, because `mount_rwfs` validates each candidate during checkpoint selection. No automatic repair is attempted.

The checkpoint layer failure-injects interruption/device errors at each invalidation, metadata-write, and flush boundary; file replacement tests additionally discard all writes not made durable by a flush at every transaction boundary, then remount from the stable image. Reclamation tests inject failures across both metadata republishes and verify a valid recovery snapshot; reuse tests verify deleted extents can satisfy a later larger allocation and that recycled inode generations reject stale handles. This validates the modeled crash paths on the host test device. The QEMU storage smokes cover both a cold remount after a completed replacement and a hard process interruption before the new root record write; the latter verifies recovery of the previous committed generation. They do not emulate loss of physical-device volatile caches or physical-media power failure. In-guest ACPI reboot behavior, generic-VFS integration, other interruption boundaries, and physical-media durability remain distinct validation scopes.

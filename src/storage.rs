//! Bounded multi-disk storage manager for whole-disk QEMU transitional
//! virtio-blk devices.
//!
//! The manager owns every supported disk discovered at boot in PCI-address
//! order and assigns stable per-boot indexes (`disk0`, `disk1`, ...). Each
//! slot is exactly one of: a raw driver handle with no filesystem, an
//! `Rwfs` volume (formatted, mounted or not), or an unsupported device that
//! was detected but could not be initialized. Devices beyond the managed
//! capacity are recorded as unmanaged and reported, never driven.
//!
//! Scope: whole-disk devices only. There is no partition table, no
//! partition support, and no physical-hardware claim — enumeration accepts
//! only the validated transitional virtio-blk PCI function.
//!
//! Mount routing uses a fixed-capacity mount table: each `Rwfs` volume has
//! at most one normalized absolute mountpoint, and path lookup picks the
//! longest matching mountpoint. The boot root volume is mounted at `/`.
//! There is no unmount in this version: a mounted disk cannot be reformatted
//! until reboot.

use crate::block::{BlockIoError, WritableBlockDevice};
use crate::pci::PciAddress;
use crate::permissions::Credentials;
use crate::rwfs::{self, CheckpointError, Rwfs, RwfsNodeKind};
use crate::syscall::{
    DISK_FS_FOREIGN, DISK_FS_NONE, DISK_FS_RWFS, DISK_INFO_BYTES, DISK_STATE_FORMATTED_UNMOUNTED,
    DISK_STATE_MOUNTED, DISK_STATE_UNFORMATTED, DISK_STATE_UNMANAGED, DISK_STATE_UNSUPPORTED,
    MAX_PATH_BYTES,
};

/// Maximum number of disks the manager drives (driver + filesystem state).
pub const MAX_MANAGED_DISKS: usize = 4;
/// Maximum number of additionally reported but unmanaged excess devices.
pub const MAX_UNMANAGED_DISKS: usize = 4;
/// Maximum disks reported through the ABI (`disk list`).
pub const MAX_REPORTED_DISKS: usize = MAX_MANAGED_DISKS + MAX_UNMANAGED_DISKS;

/// Normalized absolute mountpoint stored in the mount table. Always begins
/// with `/`, contains no `.`/`..`/duplicate separators, and never ends in
/// `/` except for the root mountpoint itself.
#[derive(Clone, Copy)]
pub struct MountPoint {
    bytes: [u8; MAX_PATH_BYTES],
    len: usize,
}

impl MountPoint {
    /// The root mountpoint `/` used by the boot volume.
    pub fn root() -> Self {
        let mut point = Self {
            bytes: [0; MAX_PATH_BYTES],
            len: 1,
        };
        point.bytes[0] = b'/';
        point
    }

    /// Wrap an already-normalized absolute path (`/`-prefixed, no `.`/`..`,
    /// no trailing slash, at most [`MAX_PATH_BYTES`] bytes). Returns `None`
    /// for anything else; callers must canonicalize first.
    pub fn parse_normalized(path: &[u8]) -> Option<Self> {
        if path.is_empty()
            || path.len() > MAX_PATH_BYTES
            || path[0] != b'/'
            || (path.len() > 1 && path.ends_with(b"/"))
            || path.windows(2).any(|pair| pair == b"//")
            || path
                .split(|byte| *byte == b'/')
                .any(|component| component == b"." || component == b"..")
        {
            return None;
        }
        let mut point = Self {
            bytes: [0; MAX_PATH_BYTES],
            len: path.len(),
        };
        point.bytes[..path.len()].copy_from_slice(path);
        Some(point)
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }

    pub fn is_root(&self) -> bool {
        self.len == 1
    }
}

/// Filesystem probe outcome recorded for a device with no mounted `Rwfs`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FsProbe {
    /// No RWFS checkpoint found (typically a blank disk).
    Unformatted,
    /// Non-blank device whose root sectors did not yield a valid RWFS
    /// checkpoint (foreign or corrupt data).
    Foreign,
}

/// Classify a failed [`rwfs::mount_rwfs_or_return`] probe.
pub fn classify_probe(error: &CheckpointError) -> FsProbe {
    match error {
        CheckpointError::Unformatted | CheckpointError::BadMagic => FsProbe::Unformatted,
        _ => FsProbe::Foreign,
    }
}

/// One managed disk slot. Exactly one variant is live per slot index.
/// Volumes stay inline so the manager owns a fixed-capacity, heap-free table.
#[allow(clippy::large_enum_variant)]
pub enum DiskSlot<D> {
    /// Unused tail of the fixed-capacity table.
    Empty,
    /// Driver initialized; the device carries no usable RWFS (blank or
    /// foreign data). Format-eligible through the explicit destructive path.
    Device {
        address: PciAddress,
        device: D,
        probe: FsProbe,
    },
    /// An `Rwfs` checkpoint is loaded. `mountpoint` is `Some` while the
    /// volume is reachable through path routing; `boot_root` marks the
    /// volume mounted at `/` during boot.
    Volume {
        address: PciAddress,
        fs: Rwfs<D>,
        mountpoint: Option<MountPoint>,
        boot_root: bool,
    },
    /// Detected but unusable: driver init failed, the device is
    /// write-protected, or it lacks flush support. Reported only.
    Unsupported {
        address: PciAddress,
        reason: &'static str,
    },
}

/// Wire-ready disk description produced by [`DiskManager::info`]. Field
/// layout is encoded by [`DiskInfo::encode`]; keep it in sync with
/// `docs/architecture/syscall-abi.md` and `rustix-user`'s decoder.
pub struct DiskInfo {
    pub index: u32,
    pub address: PciAddress,
    pub capacity_sectors: u64,
    pub sector_size: u32,
    pub writable: bool,
    pub flush: bool,
    pub fs_kind: u32,
    pub state: u32,
    pub boot_root: bool,
    pub mountpoint: Option<MountPoint>,
}

impl DiskInfo {
    /// Encode one fixed-size little-endian record into `out`
    /// ([`DISK_INFO_BYTES`] bytes; caller zero-fills is handled here).
    pub fn encode(&self, out: &mut [u8]) -> usize {
        debug_assert!(out.len() >= DISK_INFO_BYTES);
        out[..DISK_INFO_BYTES].fill(0);
        let record = &mut out[..DISK_INFO_BYTES];
        record[0..4].copy_from_slice(&self.index.to_le_bytes());
        record[4..6].copy_from_slice(&self.address.segment_group.to_le_bytes());
        record[6] = self.address.bus;
        record[7] = self.address.device;
        record[8] = self.address.function;
        // 9..12 reserved, already zero.
        record[12..20].copy_from_slice(&self.capacity_sectors.to_le_bytes());
        record[20..24].copy_from_slice(&self.sector_size.to_le_bytes());
        let mut flags = 0u32;
        if self.writable {
            flags |= crate::syscall::DISK_FLAG_WRITABLE;
        }
        if self.flush {
            flags |= crate::syscall::DISK_FLAG_FLUSH;
        }
        if self.boot_root {
            flags |= crate::syscall::DISK_FLAG_BOOT_ROOT;
        }
        record[24..28].copy_from_slice(&flags.to_le_bytes());
        record[28..32].copy_from_slice(&self.fs_kind.to_le_bytes());
        record[32..36].copy_from_slice(&self.state.to_le_bytes());
        if let Some(point) = &self.mountpoint {
            let bytes = point.as_bytes();
            record[36..40].copy_from_slice(&(bytes.len() as u32).to_le_bytes());
            record[40..40 + bytes.len()].copy_from_slice(bytes);
        }
        DISK_INFO_BYTES
    }
}

/// Errors reported by [`DiskManager::mount`] and [`DiskManager::format`].
/// Mapped to `SyscallError` at the dispatch boundary.
#[derive(Debug)]
pub enum DiskError {
    /// Disk index outside the managed range.
    InvalidIndex,
    /// Slot holds an unsupported device.
    Unsupported,
    /// Disk is reported but not driven (excess device).
    Unmanaged,
    /// Disk already has a mountpoint.
    AlreadyMounted,
    /// Format target already carries an RWFS volume.
    AlreadyFormatted,
    /// Format target is mounted.
    Busy,
    /// Mount target carries no RWFS filesystem.
    NotFormatted,
    /// Mountpoint is not a usable normalized directory path.
    MountPointInvalid,
    /// Mountpoint is already used by another volume.
    MountPointExists,
    /// Mountpoint path does not exist.
    NotFound,
    /// Mountpoint exists but is not a directory.
    NotDirectory,
    /// Underlying RWFS/block failure.
    Fs(CheckpointError),
}

/// Fixed-capacity owner of managed disks and their filesystem state.
pub struct DiskManager<D> {
    slots: [DiskSlot<D>; MAX_MANAGED_DISKS],
    managed_count: usize,
    unmanaged: [Option<PciAddress>; MAX_UNMANAGED_DISKS],
    unmanaged_count: usize,
    /// Devices seen beyond reporting capacity (boot diagnostic only).
    ignored_devices: usize,
}

impl<D: WritableBlockDevice> Default for DiskManager<D> {
    fn default() -> Self {
        Self::new()
    }
}

impl<D: WritableBlockDevice> DiskManager<D> {
    pub const fn new() -> Self {
        Self {
            slots: [const { DiskSlot::Empty }; MAX_MANAGED_DISKS],
            managed_count: 0,
            unmanaged: [None; MAX_UNMANAGED_DISKS],
            unmanaged_count: 0,
            ignored_devices: 0,
        }
    }

    /// Record a managed disk slot. `index` must equal the current managed
    /// count: callers add slots in PCI order, one per discovered device.
    pub fn add(&mut self, slot: DiskSlot<D>) -> bool {
        if self.managed_count >= MAX_MANAGED_DISKS {
            return false;
        }
        self.slots[self.managed_count] = slot;
        self.managed_count += 1;
        true
    }

    /// Record an excess device that is reported but never driven.
    /// Returns `false` when the unmanaged report table is full.
    pub fn add_unmanaged(&mut self, address: PciAddress) -> bool {
        if self.unmanaged_count >= MAX_UNMANAGED_DISKS {
            self.ignored_devices += 1;
            return false;
        }
        self.unmanaged[self.unmanaged_count] = Some(address);
        self.unmanaged_count += 1;
        true
    }

    /// Number of disks reported through the ABI.
    pub fn reported_count(&self) -> usize {
        self.managed_count + self.unmanaged_count
    }

    /// Devices detected beyond reporting capacity.
    pub fn ignored_count(&self) -> usize {
        self.ignored_devices
    }

    fn slot(&self, index: usize) -> Option<&DiskSlot<D>> {
        if index < self.managed_count {
            Some(&self.slots[index])
        } else {
            None
        }
    }

    /// Describe disk `index` for the ABI. `None` for out-of-range indexes.
    pub fn info(&self, index: u32) -> Option<DiskInfo> {
        let index_usize = usize::try_from(index).ok()?;
        if index_usize < self.managed_count {
            let slot = &self.slots[index_usize];
            let address = match slot {
                DiskSlot::Device { address, .. }
                | DiskSlot::Volume { address, .. }
                | DiskSlot::Unsupported { address, .. } => *address,
                DiskSlot::Empty => return None,
            };
            let (
                capacity_sectors,
                sector_size,
                writable,
                flush,
                fs_kind,
                state,
                mountpoint,
                boot_root,
            ) = match slot {
                DiskSlot::Device { device, probe, .. } => {
                    let geometry = device.geometry();
                    (
                        geometry.block_count(),
                        geometry.block_size(),
                        !device.is_write_protected(),
                        device.supports_flush(),
                        match probe {
                            FsProbe::Unformatted => DISK_FS_NONE,
                            FsProbe::Foreign => DISK_FS_FOREIGN,
                        },
                        DISK_STATE_UNFORMATTED,
                        None,
                        false,
                    )
                }
                DiskSlot::Volume {
                    fs,
                    mountpoint,
                    boot_root,
                    ..
                } => {
                    let device = fs.device();
                    let geometry = device.geometry();
                    (
                        geometry.block_count(),
                        geometry.block_size(),
                        fs.writable() && !device.is_write_protected(),
                        device.supports_flush(),
                        DISK_FS_RWFS,
                        if mountpoint.is_some() {
                            DISK_STATE_MOUNTED
                        } else {
                            DISK_STATE_FORMATTED_UNMOUNTED
                        },
                        *mountpoint,
                        *boot_root,
                    )
                }
                DiskSlot::Unsupported { .. } => (
                    0,
                    0,
                    false,
                    false,
                    DISK_FS_NONE,
                    DISK_STATE_UNSUPPORTED,
                    None,
                    false,
                ),
                DiskSlot::Empty => return None,
            };
            return Some(DiskInfo {
                index,
                address,
                capacity_sectors,
                sector_size,
                writable,
                flush,
                fs_kind,
                state,
                boot_root,
                mountpoint,
            });
        }
        let unmanaged_index = index_usize - self.managed_count;
        let address = *self.unmanaged.get(unmanaged_index)?.as_ref()?;
        Some(DiskInfo {
            index,
            address,
            capacity_sectors: 0,
            sector_size: 0,
            writable: false,
            flush: false,
            fs_kind: DISK_FS_NONE,
            state: DISK_STATE_UNMANAGED,
            boot_root: false,
            mountpoint: None,
        })
    }

    /// Mutable access to the `Rwfs` volume in managed slot `index`, whether
    /// or not it currently has a mountpoint. Open file descriptions route
    /// through this; only mounted volumes are reachable by path.
    pub fn volume_mut(&mut self, index: usize) -> Option<&mut Rwfs<D>> {
        match self.slots.get_mut(index)? {
            DiskSlot::Volume { fs, .. } => Some(fs),
            _ => None,
        }
    }

    /// Immutable access to the `Rwfs` volume in managed slot `index`.
    pub fn volume(&self, index: usize) -> Option<&Rwfs<D>> {
        match self.slot(index)? {
            DiskSlot::Volume { fs, .. } => Some(fs),
            _ => None,
        }
    }

    /// The boot root volume (mounted at `/`), if one was established.
    pub fn root_volume_mut(&mut self) -> Option<&mut Rwfs<D>> {
        self.slots[..self.managed_count]
            .iter_mut()
            .find_map(|slot| match slot {
                DiskSlot::Volume {
                    fs,
                    boot_root: true,
                    ..
                } => Some(fs),
                _ => None,
            })
    }

    /// Immutable access to the boot root volume.
    pub fn root_volume(&self) -> Option<&Rwfs<D>> {
        self.slots[..self.managed_count]
            .iter()
            .find_map(|slot| match slot {
                DiskSlot::Volume {
                    fs,
                    boot_root: true,
                    ..
                } => Some(fs),
                _ => None,
            })
    }

    /// Managed slot index of the boot root volume, if one was established.
    pub fn root_slot(&self) -> Option<usize> {
        self.slots[..self.managed_count].iter().position(|slot| {
            matches!(
                slot,
                DiskSlot::Volume {
                    boot_root: true,
                    ..
                }
            )
        })
    }

    /// Route a normalized absolute path to the volume with the longest
    /// matching mountpoint. Returns the managed slot index and the
    /// in-volume absolute path (always `/`-prefixed). `None` when no volume
    /// is mounted or the path cannot be represented.
    pub fn route<'a>(&self, canonical: &'a [u8]) -> Option<(usize, &'a [u8])> {
        debug_assert!(canonical.first() == Some(&b'/'));
        let mut best: Option<(usize, usize)> = None;
        for (index, slot) in self.slots[..self.managed_count].iter().enumerate() {
            let DiskSlot::Volume {
                mountpoint: Some(point),
                ..
            } = slot
            else {
                continue;
            };
            let mount = point.as_bytes();
            let matches = if point.is_root() {
                true
            } else {
                canonical == mount
                    || (canonical.len() > mount.len()
                        && canonical.starts_with(mount)
                        && canonical[mount.len()] == b'/')
            };
            if matches && best.is_none_or(|(_, best_len)| mount.len() > best_len) {
                best = Some((index, mount.len()));
            }
        }
        let (index, mount_len) = best?;
        let sub = if mount_len == 1 {
            canonical
        } else if canonical.len() == mount_len {
            b"/"
        } else {
            &canonical[mount_len..]
        };
        Some((index, sub))
    }

    /// Mount the formatted-but-unmounted volume `index` at `canonical`, an
    /// already-normalized absolute path that must name an existing directory
    /// in the pre-mount namespace. `credentials` gate the directory lookup.
    /// The boot root volume cannot be remounted; `/` is rejected as a
    /// mountpoint for any other volume.
    pub fn mount(
        &mut self,
        index: u32,
        canonical: &[u8],
        credentials: Credentials,
    ) -> Result<(), DiskError> {
        let index_usize = usize::try_from(index).map_err(|_| DiskError::InvalidIndex)?;
        if index_usize >= self.managed_count {
            return Err(DiskError::InvalidIndex);
        }
        match &self.slots[index_usize] {
            DiskSlot::Volume {
                mountpoint: Some(_),
                ..
            } => return Err(DiskError::AlreadyMounted),
            DiskSlot::Volume { .. } => {}
            DiskSlot::Device { .. } => return Err(DiskError::NotFormatted),
            DiskSlot::Unsupported { .. } => return Err(DiskError::Unsupported),
            DiskSlot::Empty => return Err(DiskError::InvalidIndex),
        }
        if canonical == b"/" {
            return Err(DiskError::MountPointInvalid);
        }
        let point = MountPoint::parse_normalized(canonical).ok_or(DiskError::MountPointInvalid)?;
        // Duplicate mountpoint across any mounted volume.
        for slot in &self.slots[..self.managed_count] {
            if let DiskSlot::Volume {
                mountpoint: Some(existing),
                ..
            } = slot
                && existing.as_bytes() == point.as_bytes()
            {
                return Err(DiskError::MountPointExists);
            }
        }
        // The mountpoint must name an existing directory in the namespace as
        // it stands before this mount (longest-prefix routing).
        let (volume_index, sub) = self.route(canonical).ok_or(DiskError::NotFound)?;
        let sub_str = core::str::from_utf8(sub).map_err(|_| DiskError::MountPointInvalid)?;
        let fs = self
            .volume(volume_index)
            .ok_or(DiskError::MountPointInvalid)?;
        let node = fs
            .resolve_path("/", sub_str, credentials)
            .map_err(|error| match error {
                CheckpointError::NotFound => DiskError::NotFound,
                other => DiskError::Fs(other),
            })?;
        let metadata = fs.metadata(node).map_err(DiskError::Fs)?;
        if metadata.kind != RwfsNodeKind::Directory {
            return Err(DiskError::NotDirectory);
        }
        if let DiskSlot::Volume { mountpoint, .. } = &mut self.slots[index_usize] {
            *mountpoint = Some(point);
        }
        Ok(())
    }

    /// Format managed disk `index` as a fresh RWFS volume. Only a
    /// [`DiskSlot::Device`] slot is eligible: mounted and formatted volumes
    /// are rejected before any write, unsupported/unmanaged disks are
    /// rejected outright, and `format_rwfs`'s blank-root check still guards
    /// the destructive path. On failure the driver handle is restored to
    /// its slot so the disk remains managed.
    pub fn format(&mut self, index: u32) -> Result<(), DiskError> {
        let index_usize = usize::try_from(index).map_err(|_| DiskError::InvalidIndex)?;
        if index_usize >= self.managed_count {
            return Err(DiskError::InvalidIndex);
        }
        let slot = core::mem::replace(&mut self.slots[index_usize], DiskSlot::Empty);
        let DiskSlot::Device {
            address,
            device,
            probe,
        } = slot
        else {
            let error = match &slot {
                DiskSlot::Volume {
                    mountpoint: Some(_),
                    ..
                } => DiskError::Busy,
                DiskSlot::Volume { .. } => DiskError::AlreadyFormatted,
                DiskSlot::Unsupported { .. } => DiskError::Unsupported,
                _ => DiskError::InvalidIndex,
            };
            self.slots[index_usize] = slot;
            return Err(error);
        };
        match rwfs::format_rwfs_or_return(device) {
            Ok(fs) => {
                self.slots[index_usize] = DiskSlot::Volume {
                    address,
                    fs,
                    mountpoint: None,
                    boot_root: false,
                };
                Ok(())
            }
            Err((device, error)) => {
                self.slots[index_usize] = DiskSlot::Device {
                    address,
                    device,
                    probe,
                };
                Err(DiskError::Fs(error))
            }
        }
    }

    /// Flush every loaded RWFS volume (mounted or formatted-unmounted).
    /// Continues past individual failures and reports the first error so a
    /// power transition can still attempt the remaining volumes.
    pub fn flush_all(&mut self) -> Result<(), BlockIoError> {
        let mut first_error = None;
        for slot in &mut self.slots[..self.managed_count] {
            if let DiskSlot::Volume { fs, .. } = slot
                && let Err(error) = fs.flush_device()
                && first_error.is_none()
            {
                first_error = Some(error);
            }
        }
        match first_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::block::{BlockDevice, BlockGeometry, BlockIoError};
    use crate::rwfs::{format_rwfs, RWFS_SECTOR_SIZE};

    const TEST_SECTORS: usize = 160;

    struct MemoryDisk {
        sectors: [[u8; RWFS_SECTOR_SIZE]; TEST_SECTORS],
        write_protected: bool,
        flush_supported: bool,
        flush_calls: usize,
    }

    impl MemoryDisk {
        fn new() -> Self {
            Self {
                sectors: [[0; RWFS_SECTOR_SIZE]; TEST_SECTORS],
                write_protected: false,
                flush_supported: true,
                flush_calls: 0,
            }
        }
    }

    impl BlockDevice for MemoryDisk {
        fn geometry(&self) -> BlockGeometry {
            BlockGeometry::new(
                RWFS_SECTOR_SIZE as u32,
                TEST_SECTORS as u64,
                RWFS_SECTOR_SIZE as u32,
            )
            .unwrap()
        }

        unsafe fn read_blocks_unchecked(
            &mut self,
            lba: u64,
            output: &mut [u8],
        ) -> Result<(), BlockIoError> {
            let start = lba as usize;
            for (index, chunk) in output.chunks_exact_mut(RWFS_SECTOR_SIZE).enumerate() {
                chunk.copy_from_slice(&self.sectors[start + index]);
            }
            Ok(())
        }
    }

    impl WritableBlockDevice for MemoryDisk {
        fn is_write_protected(&self) -> bool {
            self.write_protected
        }

        fn supports_flush(&self) -> bool {
            self.flush_supported
        }

        unsafe fn write_blocks_unchecked(
            &mut self,
            lba: u64,
            input: &[u8],
        ) -> Result<(), BlockIoError> {
            let start = lba as usize;
            for (index, chunk) in input.chunks_exact(RWFS_SECTOR_SIZE).enumerate() {
                self.sectors[start + index].copy_from_slice(chunk);
            }
            Ok(())
        }

        fn flush(&mut self) -> Result<(), BlockIoError> {
            self.flush_calls += 1;
            Ok(())
        }
    }

    fn address(function: u8) -> PciAddress {
        PciAddress {
            segment_group: 0,
            bus: 0,
            device: 4,
            function,
        }
    }

    fn root_credentials() -> Credentials {
        Credentials {
            uid: 0,
            primary_gid: 0,
        }
    }

    /// Build a manager with two devices: slot 0 formatted+mounted at `/`,
    /// slot 1 formatted but unmounted.
    fn two_volume_manager() -> DiskManager<MemoryDisk> {
        let mut manager = DiskManager::new();
        let root = format_rwfs(MemoryDisk::new()).unwrap();
        assert!(manager.add(DiskSlot::Volume {
            address: address(0),
            fs: root,
            mountpoint: Some(MountPoint::root()),
            boot_root: true,
        }));
        let data = format_rwfs(MemoryDisk::new()).unwrap();
        assert!(manager.add(DiskSlot::Volume {
            address: address(1),
            fs: data,
            mountpoint: None,
            boot_root: false,
        }));
        manager
    }

    #[test]
    fn route_picks_longest_mountpoint() {
        let mut manager = two_volume_manager();
        // Mount slot 1 at /mnt/data.
        manager
            .mount(1, b"/mnt/data", root_credentials())
            .unwrap_err(); // /mnt does not exist yet on root
                           // Create /mnt and /mnt/data on the root volume.
        let fs = manager.root_volume_mut().unwrap();
        let creds = root_credentials();
        let (root_parent, name) = fs.resolve_parent("/", "/mnt", creds).unwrap();
        fs.create_directory(root_parent, name, creds, 0).unwrap();
        let mnt = fs.resolve_path("/", "/mnt", creds).unwrap();
        fs.create_directory(mnt, "data", creds, 0).unwrap();
        manager.mount(1, b"/mnt/data", creds).unwrap();

        let (_, sub) = manager.route(b"/").unwrap();
        assert_eq!(sub, b"/");
        assert_eq!(manager.route(b"/etc/passwd").unwrap().1, b"/etc/passwd");
        assert_eq!(manager.route(b"/mnt/data").unwrap().1, b"/");
        assert_eq!(manager.route(b"/mnt/data/file").unwrap().1, b"/file");
        assert_eq!(manager.route(b"/mnt/database").unwrap().1, b"/mnt/database");
        // Nested mount: slot for a third disk at /mnt/data/inner.
    }

    #[test]
    fn mount_rejects_invalid_targets() {
        let mut manager = two_volume_manager();
        let creds = root_credentials();
        {
            let fs = manager.root_volume_mut().unwrap();
            let (parent, name) = fs.resolve_parent("/", "/mnt", creds).unwrap();
            fs.create_directory(parent, name, creds, 0).unwrap();
            let (parent, name) = fs.resolve_parent("/", "/file", creds).unwrap();
            fs.create_file(parent, name, creds, 0, b"data").unwrap();
        }

        // "/" is never a valid new mountpoint.
        assert!(matches!(
            manager.mount(1, b"/", creds),
            Err(DiskError::MountPointInvalid)
        ));
        // Missing directory.
        assert!(matches!(
            manager.mount(1, b"/missing", creds),
            Err(DiskError::NotFound)
        ));
        // Existing non-directory.
        assert!(matches!(
            manager.mount(1, b"/file", creds),
            Err(DiskError::NotDirectory)
        ));
        // Unnormalized path.
        assert!(matches!(
            manager.mount(1, b"/mnt/../mnt", creds),
            Err(DiskError::MountPointInvalid)
        ));
        // Success, then duplicate and already-mounted rejection.
        manager.mount(1, b"/mnt", creds).unwrap();
        assert!(matches!(
            manager.mount(1, b"/mnt", creds),
            Err(DiskError::AlreadyMounted)
        ));
        // A second volume mounting the same path is a duplicate.
        let third = format_rwfs(MemoryDisk::new()).unwrap();
        assert!(manager.add(DiskSlot::Volume {
            address: address(2),
            fs: third,
            mountpoint: None,
            boot_root: false,
        }));
        assert!(matches!(
            manager.mount(2, b"/mnt", creds),
            Err(DiskError::MountPointExists)
        ));
    }

    #[test]
    fn format_only_accepts_blank_device_slots() {
        let mut manager = DiskManager::new();
        assert!(manager.add(DiskSlot::Device {
            address: address(0),
            device: MemoryDisk::new(),
            probe: FsProbe::Unformatted,
        }));
        // Blank device formats into an unmounted volume.
        manager.format(0).unwrap();
        assert_eq!(
            manager.info(0).unwrap().state,
            DISK_STATE_FORMATTED_UNMOUNTED
        );
        // Formatted volume cannot be reformatted.
        assert!(matches!(
            manager.format(0),
            Err(DiskError::AlreadyFormatted)
        ));
        // Mount it, then format is Busy.
        let fs = manager.root_volume_mut();
        assert!(fs.is_none()); // no root yet
                               // Mount requires an existing directory; with no root volume there
                               // is no namespace, so mount fails NotFound.
        assert!(matches!(
            manager.mount(0, b"/mnt", root_credentials()),
            Err(DiskError::NotFound)
        ));
    }

    #[test]
    fn mounted_volume_rejects_format() {
        let mut manager = two_volume_manager();
        let creds = root_credentials();
        let fs = manager.root_volume_mut().unwrap();
        let (parent, name) = fs.resolve_parent("/", "/mnt", creds).unwrap();
        fs.create_directory(parent, name, creds, 0).unwrap();
        manager.mount(1, b"/mnt", creds).unwrap();
        assert!(matches!(manager.format(1), Err(DiskError::Busy)));
        // The mounted volume is still usable.
        assert_eq!(manager.route(b"/mnt/x").unwrap().0, 1);
    }

    #[test]
    fn unmanaged_and_unsupported_report_state() {
        let mut manager = DiskManager::<MemoryDisk>::new();
        assert!(manager.add(DiskSlot::Unsupported {
            address: address(0),
            reason: "write-protected",
        }));
        assert!(manager.add_unmanaged(address(1)));
        assert!(manager.add_unmanaged(address(2)));
        assert_eq!(manager.reported_count(), 3);
        assert_eq!(manager.info(0).unwrap().state, DISK_STATE_UNSUPPORTED);
        assert_eq!(manager.info(1).unwrap().state, DISK_STATE_UNMANAGED);
        assert_eq!(manager.info(2).unwrap().state, DISK_STATE_UNMANAGED);
        assert!(manager.info(3).is_none());
        assert!(matches!(manager.format(1), Err(DiskError::InvalidIndex)));
        assert!(matches!(
            manager.mount(1, b"/x", root_credentials()),
            Err(DiskError::InvalidIndex)
        ));
    }

    #[test]
    fn disk_info_wire_layout() {
        let manager = two_volume_manager();
        let info = manager.info(1).unwrap();
        let mut record = [0xAAu8; DISK_INFO_BYTES];
        assert_eq!(info.encode(&mut record), DISK_INFO_BYTES);
        assert_eq!(&record[0..4], &1u32.to_le_bytes());
        // PCI address: segment_group u16 @4, bus @6, device @7, function @8.
        assert_eq!(record[6], 0);
        assert_eq!(record[7], 4);
        assert_eq!(record[8], 1);
        // capacity is block_count = TEST_SECTORS
        assert_eq!(
            u64::from_le_bytes(record[12..20].try_into().unwrap()),
            TEST_SECTORS as u64
        );
        assert_eq!(u32::from_le_bytes(record[20..24].try_into().unwrap()), 512);
        assert_eq!(
            u32::from_le_bytes(record[28..32].try_into().unwrap()),
            DISK_FS_RWFS
        );
        assert_eq!(
            u32::from_le_bytes(record[32..36].try_into().unwrap()),
            DISK_STATE_FORMATTED_UNMOUNTED
        );
        // Reserved tail must be zero.
        assert!(record[296..].iter().all(|byte| *byte == 0));
    }

    fn flush_calls(manager: &DiskManager<MemoryDisk>, index: usize) -> usize {
        match &manager.slots[index] {
            DiskSlot::Volume { fs, .. } => fs.device().flush_calls,
            _ => panic!("expected volume slot"),
        }
    }

    #[test]
    fn flush_all_visits_every_volume() {
        let mut manager = two_volume_manager();
        let before0 = flush_calls(&manager, 0);
        let before1 = flush_calls(&manager, 1);
        manager.flush_all().unwrap();
        assert!(flush_calls(&manager, 0) > before0);
        assert!(flush_calls(&manager, 1) > before1);
    }
}

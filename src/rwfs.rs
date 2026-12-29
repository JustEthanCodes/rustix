//! Bounded append-only writable filesystem over a checked block device.
//!
//! The filesystem persists a bounded inode table and file data through a two-root
//! checkpoint. Obsolete extents are reused only after both roots no longer reference
//! them, and tombstoned inode slots carry generations to reject stale node handles.

use crate::block::{
    read_blocks_checked, write_blocks_checked, BlockDevice, BlockIoError, WritableBlockDevice,
};
use crate::permissions::{
    allows, creation_mode, may_remove, Access, Credentials, FileIdentity, FileMode, PermissionError,
};

pub const RWFS_SECTOR_SIZE: usize = 512;
/// Inode-table capacity. The encoded length derives from the stored
/// `inode_count` (never from this cap), so volumes formatted with a
/// smaller cap mount unchanged; the cap only bounds how far
/// `inode_count` may grow. The 64-sector (32 KiB) metadata bank holds
/// at most 409 records — raising this cap past 409 would move
/// `RWFS_DATA_START_LBA` and break the on-disk layout.
pub const RWFS_MAX_INODES: usize = 256;
const FS_METADATA_MAGIC: &[u8; 8] = b"RWMETA01";
const FS_METADATA_VERSION: u16 = 3;
const FS_METADATA_VERSION_TOMBSTONES: u16 = 2;
const FS_METADATA_VERSION_INITIAL: u16 = 1;
const FS_METADATA_HEADER_BYTES: usize = 32;
const FS_INODE_RECORD_BYTES: usize = 80;
pub const RWFS_ROOT_SLOTS: usize = 2;
pub const RWFS_METADATA_BANK_SECTORS: u64 = 64;
pub const RWFS_ROOT_A_LBA: u64 = 0;
pub const RWFS_ROOT_B_LBA: u64 = 1;
pub const RWFS_METADATA_A_LBA: u64 = 2;
pub const RWFS_METADATA_B_LBA: u64 = RWFS_METADATA_A_LBA + RWFS_METADATA_BANK_SECTORS;
pub const RWFS_DATA_START_LBA: u64 = RWFS_METADATA_B_LBA + RWFS_METADATA_BANK_SECTORS;
pub const RWFS_METADATA_MAX_BYTES: usize = RWFS_METADATA_BANK_SECTORS as usize * RWFS_SECTOR_SIZE;
/// Exact encoded snapshot size: header plus one record per inode. Commit
/// paths buffer only this much (20512 B at the 256-inode cap), not the
/// whole 32 KiB bank.
const ENCODED_METADATA_MAX_BYTES: usize =
    FS_METADATA_HEADER_BYTES + RWFS_MAX_INODES * FS_INODE_RECORD_BYTES;

const ROOT_MAGIC: &[u8; 8] = b"RUSTIXW1";
const ROOT_VERSION: u16 = 1;
const ROOT_COMMITTED: u32 = 1;
const ROOT_CHECKSUM_OFFSET: usize = 44;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckpointError {
    InvalidSlot,
    BadMagic,
    UnsupportedVersion,
    InvalidRecord,
    ChecksumMismatch,
    MetadataTooLarge,
    OutOfRange,
    Unformatted,
    CorruptRoots,
    InvalidGeometry,
    BufferTooSmall,
    MetadataChecksumMismatch,
    BlockIo(BlockIoError),
    ReadOnly,
    NoSpace,
    GenerationExhausted,
    StaleCheckpoint,
    InvalidMetadata,
    InvalidName,
    PermissionDenied,
    NotFound,
    NotDirectory,
    IsDirectory,
    AlreadyExists,
    DirectoryNotEmpty,
    IsRoot,
    RenameCycle,
    InodeTableFull,
    InvalidMode,
    /// `append_file_data` fast path unavailable: the file's extent does
    /// not end at the allocation frontier, so the caller must fall back
    /// to whole-file replacement. Never a user-visible outcome.
    ExtentNotContiguous,
    NodeGenerationExhausted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RwfsNode(usize, u64);

impl RwfsNode {
    /// Backend-local inode index, for kernel-side descriptor bookkeeping.
    pub const fn index(self) -> usize {
        self.0
    }

    /// Persistent inode generation, required with the index to rebuild a handle.
    pub const fn generation(self) -> u64 {
        self.1
    }

    /// Rebuild a node handle from a previously obtained index and generation.
    pub const fn from_index(index: usize, generation: u64) -> Self {
        Self(index, generation)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RwfsNodeKind {
    Directory,
    File,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RwfsNodeMetadata {
    pub kind: RwfsNodeKind,
    pub size: u64,
    pub identity: FileIdentity,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RwfsDirectoryEntry {
    pub node: RwfsNode,
    pub name: [u8; 32],
    pub name_len: usize,
    pub metadata: RwfsNodeMetadata,
}

#[derive(Clone, Copy)]
struct RwfsInode {
    kind: u8,
    name: [u8; 32],
    name_len: u8,
    parent: u16,
    owner_uid: u32,
    owner_gid: u32,
    mode: u16,
    data_lba: u64,
    size: u64,
    data_sectors: u32,
    generation: u64,
}

impl RwfsInode {
    const EMPTY: Self = Self {
        kind: 0,
        name: [0; 32],
        name_len: 0,
        parent: 0,
        owner_uid: 0,
        owner_gid: 0,
        mode: 0,
        data_lba: 0,
        size: 0,
        data_sectors: 0,
        generation: 0,
    };

    fn tombstone(generation: u64) -> Self {
        Self {
            generation,
            ..Self::EMPTY
        }
    }

    fn identity(self) -> Result<FileIdentity, CheckpointError> {
        let mode = FileMode::new(self.mode).map_err(|_| CheckpointError::InvalidMetadata)?;
        Ok(FileIdentity {
            owner_uid: self.owner_uid,
            owner_gid: self.owner_gid,
            mode,
        })
    }

    fn kind(self) -> Result<RwfsNodeKind, CheckpointError> {
        match self.kind {
            1 => Ok(RwfsNodeKind::Directory),
            2 => Ok(RwfsNodeKind::File),
            _ => Err(CheckpointError::InvalidMetadata),
        }
    }

    fn is_tombstone(self) -> bool {
        self.kind == 0
            && self.name.iter().all(|byte| *byte == 0)
            && self.name_len == 0
            && self.parent == 0
            && self.owner_uid == 0
            && self.owner_gid == 0
            && self.mode == 0
            && self.data_lba == 0
            && self.size == 0
            && self.data_sectors == 0
            && self.generation != 0
    }
}

#[derive(Clone, Copy)]
struct RwfsMetadata {
    inodes: [RwfsInode; RWFS_MAX_INODES],
    inode_count: usize,
    next_free_lba: u64,
    volume_sectors: u64,
}

impl RwfsMetadata {
    fn empty(volume_sectors: u64) -> Self {
        let mut metadata = Self {
            inodes: [RwfsInode::EMPTY; RWFS_MAX_INODES],
            inode_count: 1,
            next_free_lba: RWFS_DATA_START_LBA,
            volume_sectors,
        };
        let mut root_name = [0; 32];
        root_name[0] = b'/';
        metadata.inodes[0] = RwfsInode {
            kind: 1,
            name: root_name,
            name_len: 1,
            parent: 0,
            owner_uid: 0,
            owner_gid: 0,
            mode: 0o755,
            generation: 1,
            ..RwfsInode::EMPTY
        };
        metadata
    }
}

#[derive(Clone, Copy)]
struct DataExtent {
    start: u64,
    sectors: u64,
}

impl DataExtent {
    const EMPTY: Self = Self {
        start: 0,
        sectors: 0,
    };
}

pub struct Rwfs<D> {
    device: D,
    checkpoint: CheckpointMount,
    metadata: RwfsMetadata,
    protected_extents: [DataExtent; RWFS_MAX_INODES],
    protected_extent_count: usize,
    protected_extents_known: bool,
    stale: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CheckpointRecord {
    slot: usize,
    generation: u64,
    metadata_lba: u64,
    metadata_len: u32,
    metadata_sectors: u32,
    metadata_crc: u32,
}

impl CheckpointRecord {
    pub const fn slot(self) -> usize {
        self.slot
    }

    pub const fn generation(self) -> u64 {
        self.generation
    }

    pub const fn metadata_lba(self) -> u64 {
        self.metadata_lba
    }

    pub const fn metadata_len(self) -> u32 {
        self.metadata_len
    }

    pub const fn metadata_sectors(self) -> u32 {
        self.metadata_sectors
    }

    pub const fn metadata_crc(self) -> u32 {
        self.metadata_crc
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecoverySelection {
    pub active: CheckpointRecord,
    /// False when a non-empty root record is invalid or both roots have the
    /// same generation. A future mount must not permit writes in that state.
    pub writable: bool,
}

pub fn encode_root_record(
    slot: usize,
    generation: u64,
    metadata: &[u8],
    output: &mut [u8; RWFS_SECTOR_SIZE],
) -> Result<CheckpointRecord, CheckpointError> {
    if slot >= RWFS_ROOT_SLOTS {
        return Err(CheckpointError::InvalidSlot);
    }
    if generation == 0 || metadata.is_empty() {
        return Err(CheckpointError::InvalidRecord);
    }
    if metadata.len() > RWFS_METADATA_MAX_BYTES {
        return Err(CheckpointError::MetadataTooLarge);
    }
    encode_root_record_with_crc(slot, generation, metadata.len(), crc32(metadata), output)
}

fn encode_root_record_with_crc(
    slot: usize,
    generation: u64,
    metadata_len: usize,
    metadata_crc: u32,
    output: &mut [u8; RWFS_SECTOR_SIZE],
) -> Result<CheckpointRecord, CheckpointError> {
    if slot >= RWFS_ROOT_SLOTS {
        return Err(CheckpointError::InvalidSlot);
    }
    if generation == 0 || metadata_len == 0 {
        return Err(CheckpointError::InvalidRecord);
    }
    if metadata_len > RWFS_METADATA_MAX_BYTES {
        return Err(CheckpointError::MetadataTooLarge);
    }
    let sectors = metadata_len
        .checked_add(RWFS_SECTOR_SIZE - 1)
        .ok_or(CheckpointError::MetadataTooLarge)?
        / RWFS_SECTOR_SIZE;
    let metadata_lba = metadata_lba_for_slot(slot);
    let mut record = [0u8; RWFS_SECTOR_SIZE];
    record[..8].copy_from_slice(ROOT_MAGIC);
    record[8..10].copy_from_slice(&ROOT_VERSION.to_le_bytes());
    record[10..12].copy_from_slice(&(RWFS_SECTOR_SIZE as u16).to_le_bytes());
    record[12..16].copy_from_slice(&ROOT_COMMITTED.to_le_bytes());
    record[16..24].copy_from_slice(&generation.to_le_bytes());
    record[24..32].copy_from_slice(&metadata_lba.to_le_bytes());
    record[32..36].copy_from_slice(&(metadata_len as u32).to_le_bytes());
    record[36..40].copy_from_slice(&(sectors as u32).to_le_bytes());
    record[40..44].copy_from_slice(&metadata_crc.to_le_bytes());
    let record_crc = crc32(&record[..ROOT_CHECKSUM_OFFSET]);
    record[ROOT_CHECKSUM_OFFSET..ROOT_CHECKSUM_OFFSET + 4]
        .copy_from_slice(&record_crc.to_le_bytes());
    output.copy_from_slice(&record);
    Ok(CheckpointRecord {
        slot,
        generation,
        metadata_lba,
        metadata_len: metadata_len as u32,
        metadata_sectors: sectors as u32,
        metadata_crc,
    })
}

pub fn decode_root_record(
    slot: usize,
    sector: &[u8; RWFS_SECTOR_SIZE],
    device_sectors: u64,
) -> Result<Option<CheckpointRecord>, CheckpointError> {
    if slot >= RWFS_ROOT_SLOTS {
        return Err(CheckpointError::InvalidSlot);
    }
    if sector.iter().all(|byte| *byte == 0) {
        return Ok(None);
    }
    if &sector[..8] != ROOT_MAGIC {
        return Err(CheckpointError::BadMagic);
    }
    if read_u16(sector, 8) != ROOT_VERSION {
        return Err(CheckpointError::UnsupportedVersion);
    }
    if read_u16(sector, 10) != RWFS_SECTOR_SIZE as u16
        || read_u32(sector, 12) != ROOT_COMMITTED
        || sector[48..].iter().any(|byte| *byte != 0)
    {
        return Err(CheckpointError::InvalidRecord);
    }
    if crc32(&sector[..ROOT_CHECKSUM_OFFSET]) != read_u32(sector, ROOT_CHECKSUM_OFFSET) {
        return Err(CheckpointError::ChecksumMismatch);
    }
    let generation = read_u64(sector, 16);
    let metadata_lba = read_u64(sector, 24);
    let metadata_len = read_u32(sector, 32);
    let metadata_sectors = read_u32(sector, 36);
    let metadata_crc = read_u32(sector, 40);
    let expected_sectors = metadata_len
        .checked_add(RWFS_SECTOR_SIZE as u32 - 1)
        .ok_or(CheckpointError::InvalidRecord)?
        / RWFS_SECTOR_SIZE as u32;
    let metadata_end = metadata_lba
        .checked_add(u64::from(metadata_sectors))
        .ok_or(CheckpointError::OutOfRange)?;
    if generation == 0
        || metadata_len == 0
        || metadata_len as usize > RWFS_METADATA_MAX_BYTES
        || metadata_sectors == 0
        || metadata_sectors != expected_sectors
        || metadata_lba != metadata_lba_for_slot(slot)
        || metadata_end > device_sectors
    {
        return Err(CheckpointError::InvalidRecord);
    }
    Ok(Some(CheckpointRecord {
        slot,
        generation,
        metadata_lba,
        metadata_len,
        metadata_sectors,
        metadata_crc,
    }))
}

pub fn load_checkpoint_metadata<D: BlockDevice>(
    device: &mut D,
    record: CheckpointRecord,
    output: &mut [u8],
) -> Result<usize, CheckpointError> {
    let geometry = device.geometry();
    if geometry.block_size() != RWFS_SECTOR_SIZE as u32 {
        return Err(CheckpointError::InvalidGeometry);
    }
    let metadata_len = record.metadata_len as usize;
    if output.len() < metadata_len {
        return Err(CheckpointError::BufferTooSmall);
    }
    let mut sector = [0u8; RWFS_SECTOR_SIZE];
    let mut copied = 0usize;
    for index in 0..record.metadata_sectors {
        read_blocks_checked(device, record.metadata_lba + u64::from(index), &mut sector)
            .map_err(CheckpointError::BlockIo)?;
        let count = (metadata_len - copied).min(RWFS_SECTOR_SIZE);
        output[copied..copied + count].copy_from_slice(&sector[..count]);
        copied += count;
    }
    if crc32(&output[..metadata_len]) != record.metadata_crc {
        return Err(CheckpointError::MetadataChecksumMismatch);
    }
    Ok(metadata_len)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CheckpointMount {
    active: CheckpointRecord,
    writable: bool,
}

impl CheckpointMount {
    pub const fn generation(self) -> u64 {
        self.active.generation
    }

    pub const fn metadata_len(self) -> usize {
        self.active.metadata_len as usize
    }

    pub const fn writable(self) -> bool {
        self.writable
    }
}

/// Validate root records and their metadata before exposing a checkpoint.
/// Corrupt roots force read-only recovery from the other valid root when possible.
pub fn mount_checkpoint<D: crate::block::WritableBlockDevice>(
    device: &mut D,
    metadata_output: &mut [u8],
) -> Result<CheckpointMount, CheckpointError> {
    // Opaque form: checkpoints are length+CRC checked here; interpreting the
    // metadata bytes is the caller's layer (see `mount_rwfs`).
    mount_checkpoint_validated(device, metadata_output, |_| Ok(()))
}

/// [`mount_checkpoint`] plus a validation hook over each candidate snapshot.
///
/// A candidate is acceptable only if it loads (whole-metadata CRC) *and* the
/// validator accepts its bytes. The newest acceptable candidate wins; if the
/// selected root fails either check but the other root is valid, recovery
/// falls back to that older snapshot read-only — including the case where the
/// newest snapshot is CRC-valid but semantically invalid (future version,
/// bad fields with recomputed CRCs, writer bug), which previously made the
/// whole volume unmountable. Device I/O errors are not recoverable here and
/// propagate immediately, as before.
fn mount_checkpoint_validated<
    D: crate::block::WritableBlockDevice,
    V: Fn(&[u8]) -> Result<(), CheckpointError>,
>(
    device: &mut D,
    metadata_output: &mut [u8],
    validate: V,
) -> Result<CheckpointMount, CheckpointError> {
    if device.geometry().block_size() != RWFS_SECTOR_SIZE as u32 {
        return Err(CheckpointError::InvalidGeometry);
    }
    let mut root_a_sector = [0u8; RWFS_SECTOR_SIZE];
    let mut root_b_sector = [0u8; RWFS_SECTOR_SIZE];
    read_blocks_checked(device, RWFS_ROOT_A_LBA, &mut root_a_sector)
        .map_err(CheckpointError::BlockIo)?;
    read_blocks_checked(device, RWFS_ROOT_B_LBA, &mut root_b_sector)
        .map_err(CheckpointError::BlockIo)?;
    let root_a = decode_root_record(0, &root_a_sector, device.geometry().block_count());
    let root_b = decode_root_record(1, &root_b_sector, device.geometry().block_count());
    let mut selection = select_recovery_root(root_a, root_b)?;

    // Returns Err(error) for a candidate that loaded but failed validation,
    // Err(error) for a load failure, or Ok(len) when fully acceptable. The
    // `loaded` flag distinguishes validation failures (recoverable via the
    // older snapshot) from load failures (recoverable only on CRC mismatch,
    // matching the historical behaviour for I/O errors).
    fn try_candidate<
        D: crate::block::WritableBlockDevice,
        V: Fn(&[u8]) -> Result<(), CheckpointError>,
    >(
        device: &mut D,
        record: CheckpointRecord,
        metadata_output: &mut [u8],
        validate: &V,
    ) -> Result<(), (CheckpointError, bool)> {
        let loaded = load_checkpoint_metadata(device, record, metadata_output)
            .map_err(|error| (error, false))?;
        validate(&metadata_output[..loaded]).map_err(|error| (error, true))
    }

    if let Err((error, loaded)) =
        try_candidate(device, selection.active, metadata_output, &validate)
    {
        let recoverable = loaded || error == CheckpointError::MetadataChecksumMismatch;
        if !recoverable {
            return Err(error);
        }
        let fallback = if selection.active.slot == 0 {
            root_b
        } else {
            root_a
        };
        let Ok(Some(fallback)) = fallback else {
            return Err(error);
        };
        if try_candidate(device, fallback, metadata_output, &validate).is_err() {
            return Err(error);
        }
        selection.active = fallback;
        selection.writable = false;
    }
    Ok(CheckpointMount {
        active: selection.active,
        writable: selection.writable && !device.is_write_protected() && device.supports_flush(),
    })
}

/// Read only the two root records and select the active checkpoint
/// (no metadata-bank load). Used for the commit-time stale check.
fn read_active_checkpoint<D: crate::block::WritableBlockDevice>(
    device: &mut D,
) -> Result<CheckpointMount, CheckpointError> {
    if device.geometry().block_size() != RWFS_SECTOR_SIZE as u32 {
        return Err(CheckpointError::InvalidGeometry);
    }
    let mut root_a_sector = [0u8; RWFS_SECTOR_SIZE];
    let mut root_b_sector = [0u8; RWFS_SECTOR_SIZE];
    read_blocks_checked(device, RWFS_ROOT_A_LBA, &mut root_a_sector)
        .map_err(CheckpointError::BlockIo)?;
    read_blocks_checked(device, RWFS_ROOT_B_LBA, &mut root_b_sector)
        .map_err(CheckpointError::BlockIo)?;
    let root_a = decode_root_record(0, &root_a_sector, device.geometry().block_count());
    let root_b = decode_root_record(1, &root_b_sector, device.geometry().block_count());
    let selection = select_recovery_root(root_a, root_b)?;
    Ok(CheckpointMount {
        active: selection.active,
        writable: selection.writable && !device.is_write_protected() && device.supports_flush(),
    })
}

/// Atomically publish a metadata snapshot using the inactive root slot.
/// On any I/O error, callers must remount before attempting another write.
pub fn commit_checkpoint<D: crate::block::WritableBlockDevice>(
    device: &mut D,
    current: CheckpointMount,
    metadata: &[u8],
) -> Result<CheckpointMount, CheckpointError> {
    commit_checkpoint_with_writer(device, current, metadata.len(), |device, lba, sectors| {
        let mut checksum = !0u32;
        let mut sector = [0u8; RWFS_SECTOR_SIZE];
        for index in 0..sectors {
            sector.fill(0);
            let start = index * RWFS_SECTOR_SIZE;
            let end = (start + RWFS_SECTOR_SIZE).min(metadata.len());
            let bytes = &metadata[start..end];
            sector[..bytes.len()].copy_from_slice(bytes);
            checksum = crc32_extend(checksum, bytes);
            write_blocks_checked(device, lba + index as u64, &sector)
                .map_err(CheckpointError::BlockIo)?;
        }
        Ok(!checksum)
    })
}

fn commit_checkpoint_metadata<D: WritableBlockDevice>(
    device: &mut D,
    current: CheckpointMount,
    metadata: &RwfsMetadata,
) -> Result<CheckpointMount, CheckpointError> {
    validate_fs_metadata(metadata, true)?;
    let metadata_len = fs_metadata_encoded_len(metadata)?;
    commit_checkpoint_with_writer(device, current, metadata_len, |device, lba, sectors| {
        write_fs_metadata(device, lba, sectors, metadata)
    })
}

fn commit_checkpoint_with_writer<D, F>(
    device: &mut D,
    current: CheckpointMount,
    metadata_len: usize,
    write_metadata: F,
) -> Result<CheckpointMount, CheckpointError>
where
    D: WritableBlockDevice,
    F: FnOnce(&mut D, u64, usize) -> Result<u32, CheckpointError>,
{
    if !current.writable || device.is_write_protected() || !device.supports_flush() {
        return Err(CheckpointError::ReadOnly);
    }
    let geometry = device.geometry();
    if geometry.block_size() != RWFS_SECTOR_SIZE as u32 {
        return Err(CheckpointError::InvalidGeometry);
    }
    if geometry.block_count() < RWFS_DATA_START_LBA {
        return Err(CheckpointError::NoSpace);
    }
    if metadata_len == 0 || metadata_len > RWFS_METADATA_MAX_BYTES {
        return Err(CheckpointError::NoSpace);
    }
    let generation = current
        .active
        .generation
        .checked_add(1)
        .ok_or(CheckpointError::GenerationExhausted)?;
    let target_slot = 1 - current.active.slot;
    let target_root_lba = target_slot as u64;
    let target_metadata_lba = metadata_lba_for_slot(target_slot);
    let sectors = metadata_len
        .checked_add(RWFS_SECTOR_SIZE - 1)
        .ok_or(CheckpointError::NoSpace)?
        / RWFS_SECTOR_SIZE;
    if target_metadata_lba
        .checked_add(sectors as u64)
        .is_none_or(|end| end > geometry.block_count())
    {
        return Err(CheckpointError::NoSpace);
    }
    // Compare only the selected root record. The bank is checked during mount;
    // a corrupt newest bank with a valid root record is safely overwritten.
    let latest = read_active_checkpoint(device)?;
    if latest.active != current.active || !latest.writable {
        return Err(CheckpointError::StaleCheckpoint);
    }
    let mut inactive_root = [0u8; RWFS_SECTOR_SIZE];
    write_blocks_checked(device, target_root_lba, &inactive_root)
        .map_err(CheckpointError::BlockIo)?;
    device.flush().map_err(CheckpointError::BlockIo)?;

    let metadata_crc = write_metadata(device, target_metadata_lba, sectors)?;
    device.flush().map_err(CheckpointError::BlockIo)?;

    let active = encode_root_record_with_crc(
        target_slot,
        generation,
        metadata_len,
        metadata_crc,
        &mut inactive_root,
    )?;
    write_blocks_checked(device, target_root_lba, &inactive_root)
        .map_err(CheckpointError::BlockIo)?;
    device.flush().map_err(CheckpointError::BlockIo)?;
    Ok(CheckpointMount {
        active,
        writable: true,
    })
}

fn write_fs_metadata<D: WritableBlockDevice>(
    device: &mut D,
    lba: u64,
    sectors: usize,
    metadata: &RwfsMetadata,
) -> Result<u32, CheckpointError> {
    let metadata_len = fs_metadata_encoded_len(metadata)?;
    let mut checksum = !0u32;
    let mut sector = [0u8; RWFS_SECTOR_SIZE];
    for index in 0..sectors {
        sector.fill(0);
        let start = index * RWFS_SECTOR_SIZE;
        let length = (metadata_len - start).min(RWFS_SECTOR_SIZE);
        encode_fs_metadata_range(metadata, start, &mut sector[..length])?;
        checksum = crc32_extend(checksum, &sector[..length]);
        write_blocks_checked(device, lba + index as u64, &sector)
            .map_err(CheckpointError::BlockIo)?;
    }
    Ok(!checksum)
}

/// Format a blank checkpoint volume with an empty root directory.
/// This overwrites the root and metadata-bank regions; the caller must choose
/// the target device intentionally.
pub fn format_rwfs<D: WritableBlockDevice>(mut device: D) -> Result<Rwfs<D>, CheckpointError> {
    let (checkpoint, metadata) = format_rwfs_write(&mut device)?;
    Ok(Rwfs {
        device,
        checkpoint,
        metadata,
        protected_extents: [DataExtent::EMPTY; RWFS_MAX_INODES],
        protected_extent_count: 0,
        protected_extents_known: true,
        stale: false,
    })
}

/// Format `device` through a mutable borrow so the caller keeps ownership
/// on failure. On success the checkpoint mount and metadata are returned
/// for the caller to wrap in an owning `Rwfs`.
fn format_rwfs_write<D: WritableBlockDevice>(
    device: &mut D,
) -> Result<(CheckpointMount, RwfsMetadata), CheckpointError> {
    let geometry = device.geometry();
    if geometry.block_size() != RWFS_SECTOR_SIZE as u32 {
        return Err(CheckpointError::InvalidGeometry);
    }
    if geometry.block_count() < RWFS_DATA_START_LBA {
        return Err(CheckpointError::NoSpace);
    }
    if device.is_write_protected() || !device.supports_flush() {
        return Err(CheckpointError::ReadOnly);
    }

    let mut root_a = [0; RWFS_SECTOR_SIZE];
    let mut root_b = [0; RWFS_SECTOR_SIZE];
    read_blocks_checked(device, RWFS_ROOT_A_LBA, &mut root_a).map_err(CheckpointError::BlockIo)?;
    read_blocks_checked(device, RWFS_ROOT_B_LBA, &mut root_b).map_err(CheckpointError::BlockIo)?;
    if root_a.iter().any(|byte| *byte != 0) || root_b.iter().any(|byte| *byte != 0) {
        return Err(CheckpointError::InvalidRecord);
    }

    let metadata = RwfsMetadata::empty(geometry.block_count());
    let mut encoded = [0; ENCODED_METADATA_MAX_BYTES];
    let metadata_len = encode_fs_metadata(&metadata, &mut encoded)?;
    let mut sector = [0; RWFS_SECTOR_SIZE];
    let sectors = metadata_len.div_ceil(RWFS_SECTOR_SIZE);
    for index in 0..sectors {
        sector.fill(0);
        let start = index * RWFS_SECTOR_SIZE;
        let end = (start + RWFS_SECTOR_SIZE).min(metadata_len);
        sector[..end - start].copy_from_slice(&encoded[start..end]);
        write_blocks_checked(device, RWFS_METADATA_A_LBA + index as u64, &sector)
            .map_err(CheckpointError::BlockIo)?;
    }
    device.flush().map_err(CheckpointError::BlockIo)?;
    let mut root_sector = [0; RWFS_SECTOR_SIZE];
    let active = encode_root_record(0, 1, &encoded[..metadata_len], &mut root_sector)?;
    write_blocks_checked(device, RWFS_ROOT_A_LBA, &root_sector)
        .map_err(CheckpointError::BlockIo)?;
    device.flush().map_err(CheckpointError::BlockIo)?;
    Ok((
        CheckpointMount {
            active,
            writable: true,
        },
        metadata,
    ))
}

/// [`mount_rwfs`] variant that returns the device on failure so the caller
/// keeps driver ownership (the multi-disk storage manager needs the device
/// back to serve a later `mount` or `format` attempt, or to report state).
pub fn mount_rwfs_or_return<D: WritableBlockDevice>(
    mut device: D,
) -> Result<Rwfs<D>, (D, CheckpointError)> {
    match load_mounted(&mut device) {
        Ok((checkpoint, metadata)) => Ok(Rwfs {
            device,
            checkpoint,
            metadata,
            protected_extents: [DataExtent::EMPTY; RWFS_MAX_INODES],
            protected_extent_count: 0,
            protected_extents_known: false,
            stale: false,
        }),
        Err(error) => Err((device, error)),
    }
}

/// [`format_rwfs`] variant that returns the device on failure for the same
/// ownership reason as [`mount_rwfs_or_return`]. The destructive write path
/// is unchanged: root-sector validation still runs before any write.
pub fn format_rwfs_or_return<D: WritableBlockDevice>(
    mut device: D,
) -> Result<Rwfs<D>, (D, CheckpointError)> {
    match format_rwfs_write(&mut device) {
        Ok((checkpoint, metadata)) => Ok(Rwfs {
            device,
            checkpoint,
            metadata,
            protected_extents: [DataExtent::EMPTY; RWFS_MAX_INODES],
            protected_extent_count: 0,
            protected_extents_known: true,
            stale: false,
        }),
        Err(error) => Err((device, error)),
    }
}

/// Load and decode the mounted checkpoint from `device` without taking
/// ownership of it, so an existing handle can be remounted in place.
fn load_mounted<D: WritableBlockDevice>(
    device: &mut D,
) -> Result<(CheckpointMount, RwfsMetadata), CheckpointError> {
    let mut encoded = [0; RWFS_METADATA_MAX_BYTES];
    // Validate during checkpoint selection: a newest snapshot that is
    // CRC-valid but semantically invalid falls back read-only to the older
    // snapshot instead of failing the whole mount. Capture the block count
    // first so the validator closure does not borrow the device.
    let block_count = device.geometry().block_count();
    let checkpoint = mount_checkpoint_validated(device, &mut encoded, |bytes| {
        decode_fs_metadata(bytes, block_count).map(|_| ())
    })?;
    let metadata = decode_fs_metadata(&encoded[..checkpoint.metadata_len()], block_count)?;
    Ok((checkpoint, metadata))
}

pub fn mount_rwfs<D: WritableBlockDevice>(mut device: D) -> Result<Rwfs<D>, CheckpointError> {
    let (checkpoint, metadata) = load_mounted(&mut device)?;
    Ok(Rwfs {
        device,
        checkpoint,
        metadata,
        protected_extents: [DataExtent::EMPTY; RWFS_MAX_INODES],
        protected_extent_count: 0,
        protected_extents_known: false,
        stale: false,
    })
}

impl<D: WritableBlockDevice> Rwfs<D> {
    pub const fn root_node(&self) -> RwfsNode {
        RwfsNode(0, self.metadata.inodes[0].generation)
    }

    pub const fn generation(&self) -> u64 {
        self.checkpoint.generation()
    }

    pub const fn writable(&self) -> bool {
        !self.stale && self.checkpoint.writable()
    }

    /// Whether a commit I/O error has latched this handle stale. A stale
    /// handle rejects every operation until [`Self::try_remount`] succeeds.
    pub const fn stale(&self) -> bool {
        self.stale
    }

    /// Reload checkpoint + metadata from the device in place, clearing the
    /// stale latch on success. On failure the handle is left untouched
    /// (still stale, same generation), so callers can retry later; the
    /// underlying device is never consumed by a failed attempt.
    pub fn try_remount(&mut self) -> Result<(), CheckpointError> {
        let (checkpoint, metadata) = load_mounted(&mut self.device)?;
        self.checkpoint = checkpoint;
        self.metadata = metadata;
        self.protected_extents.fill(DataExtent::EMPTY);
        self.protected_extent_count = 0;
        self.protected_extents_known = false;
        self.stale = false;
        Ok(())
    }

    pub fn into_device(self) -> D {
        self.device
    }

    /// Borrow the underlying block device for geometry/capability queries.
    /// The multi-disk storage manager uses this for `diskutil info`.
    pub const fn device(&self) -> &D {
        &self.device
    }

    /// Flush the underlying device without a checkpoint commit. Commits
    /// already flush internally; this exists for the platform power path
    /// (`FlushBeforePower`), which must make every completed write durable
    /// before a shutdown/reboot transition.
    pub fn flush_device(&mut self) -> Result<(), crate::block::BlockIoError> {
        self.device.flush()
    }

    /// Re-publish the current metadata into both checkpoint slots. Once both
    /// commits succeed, extents referenced only by an older root can be reused.
    /// Live file data is never moved; fragmented free space may still be unusable.
    pub fn reclaim(&mut self) -> Result<(), CheckpointError> {
        self.ensure_writable()?;
        validate_fs_metadata(&self.metadata, true)?;
        let first =
            match commit_checkpoint_metadata(&mut self.device, self.checkpoint, &self.metadata) {
                Ok(checkpoint) => checkpoint,
                Err(error) => {
                    self.stale = true;
                    return Err(error);
                }
            };
        self.checkpoint = first;
        let second =
            match commit_checkpoint_metadata(&mut self.device, self.checkpoint, &self.metadata) {
                Ok(checkpoint) => checkpoint,
                Err(error) => {
                    self.stale = true;
                    return Err(error);
                }
            };
        self.checkpoint = second;
        let current = self.metadata;
        self.remember_protected_extents(&current);
        Ok(())
    }

    pub fn lookup(
        &self,
        directory: RwfsNode,
        name: &str,
        credentials: Credentials,
    ) -> Result<RwfsNode, CheckpointError> {
        self.ensure_fresh()?;
        let parent = self.inode(directory)?;
        if parent.kind()? != RwfsNodeKind::Directory {
            return Err(CheckpointError::NotDirectory);
        }
        validate_component(name)?;
        self.require_access(directory.0, credentials, Access::Execute)?;
        self.metadata.inodes[..self.metadata.inode_count]
            .iter()
            .enumerate()
            .skip(1)
            .find(|(_, inode)| {
                inode.kind != 0
                    && usize::from(inode.parent) == directory.0
                    && inode.name_len as usize == name.len()
                    && &inode.name[..name.len()] == name.as_bytes()
            })
            .map(|(index, inode)| RwfsNode(index, inode.generation))
            .ok_or(CheckpointError::NotFound)
    }

    /// Resolve `path` against a normalized absolute current-directory path.
    ///
    /// Absolute paths ignore `cwd_path`; relative paths start there. Empty
    /// components and `.` are skipped, `..` moves to the parent (root's
    /// parent is itself), and every named component requires execute access
    /// on its directory through [`Self::lookup`]. A trailing slash demands
    /// a directory. This is the kernel-side path policy for the ABI v1.2
    /// filesystem calls; permission failures surface as `PermissionDenied`.
    pub fn resolve_path(
        &self,
        cwd_path: &str,
        path: &str,
        credentials: Credentials,
    ) -> Result<RwfsNode, CheckpointError> {
        self.ensure_fresh()?;
        if path.is_empty() {
            return Err(CheckpointError::InvalidName);
        }
        if cwd_path.is_empty() || !cwd_path.starts_with('/') {
            return Err(CheckpointError::InvalidName);
        }
        let mut current = if path.starts_with('/') {
            self.root_node()
        } else {
            self.resolve_absolute(cwd_path, credentials)?
        };
        for component in path.split('/') {
            if component.is_empty() || component == "." {
                continue;
            }
            if component == ".." {
                self.require_access(current.0, credentials, Access::Execute)?;
                current = self.parent_node(current)?;
                continue;
            }
            current = self.lookup(current, component, credentials)?;
        }
        if path.ends_with('/') && self.inode(current)?.kind()? != RwfsNodeKind::Directory {
            return Err(CheckpointError::NotDirectory);
        }
        Ok(current)
    }

    /// Split `path` into its resolved parent directory and final component,
    /// for create/truncate-style operations where the final name may not
    /// exist yet. The returned name borrows from `path`.
    pub fn resolve_parent<'a>(
        &self,
        cwd_path: &str,
        path: &'a str,
        credentials: Credentials,
    ) -> Result<(RwfsNode, &'a str), CheckpointError> {
        if path.is_empty() || path.ends_with('/') {
            return Err(CheckpointError::InvalidName);
        }
        let (name, parent_path) = match path.rfind('/') {
            Some(index) => (&path[index + 1..], &path[..index]),
            None => (path, ""),
        };
        if name.is_empty() || name == "." || name == ".." {
            return Err(CheckpointError::InvalidName);
        }
        // Full component validation (length/NUL) happens in `prepare_child`
        // on every create path that consumes this name.
        let parent = if parent_path.is_empty() {
            // No slash (relative to cwd) or a leading slash (`/name`).
            if path.starts_with('/') {
                self.root_node()
            } else {
                self.resolve_path(cwd_path, ".", credentials)?
            }
        } else if parent_path == "/" {
            self.root_node()
        } else {
            self.resolve_path(cwd_path, parent_path, credentials)?
        };
        if self.inode(parent)?.kind()? != RwfsNodeKind::Directory {
            return Err(CheckpointError::NotDirectory);
        }
        Ok((parent, name))
    }

    fn resolve_absolute(
        &self,
        cwd_path: &str,
        credentials: Credentials,
    ) -> Result<RwfsNode, CheckpointError> {
        let mut current = self.root_node();
        for component in cwd_path.split('/') {
            if component.is_empty() || component == "." {
                continue;
            }
            if component == ".." {
                self.require_access(current.0, credentials, Access::Execute)?;
                current = self.parent_node(current)?;
                continue;
            }
            current = self.lookup(current, component, credentials)?;
        }
        Ok(current)
    }

    fn parent_node(&self, node: RwfsNode) -> Result<RwfsNode, CheckpointError> {
        let parent = usize::from(self.inode(node)?.parent);
        self.node_at(parent)
    }

    pub fn metadata(&self, node: RwfsNode) -> Result<RwfsNodeMetadata, CheckpointError> {
        self.ensure_fresh()?;
        let inode = self.inode(node)?;
        Ok(RwfsNodeMetadata {
            kind: inode.kind()?,
            size: inode.size,
            identity: inode.identity()?,
        })
    }

    /// Return the `ordinal`th live child after checking directory read/search access.
    pub fn directory_entry(
        &self,
        directory: RwfsNode,
        ordinal: usize,
        credentials: Credentials,
    ) -> Result<Option<RwfsDirectoryEntry>, CheckpointError> {
        self.ensure_fresh()?;
        if self.inode(directory)?.kind()? != RwfsNodeKind::Directory {
            return Err(CheckpointError::NotDirectory);
        }
        self.require_access(directory.0, credentials, Access::Read)?;
        self.require_access(directory.0, credentials, Access::Execute)?;
        let mut current = 0;
        for (index, inode) in self.metadata.inodes[..self.metadata.inode_count]
            .iter()
            .enumerate()
            .skip(1)
        {
            if inode.kind != 0 && usize::from(inode.parent) == directory.0 {
                if current == ordinal {
                    return Ok(Some(RwfsDirectoryEntry {
                        node: RwfsNode(index, inode.generation),
                        name: inode.name,
                        name_len: usize::from(inode.name_len),
                        metadata: RwfsNodeMetadata {
                            kind: inode.kind()?,
                            size: inode.size,
                            identity: inode.identity()?,
                        },
                    }));
                }
                current += 1;
            }
        }
        Ok(None)
    }

    pub fn check_access(
        &self,
        node: RwfsNode,
        credentials: Credentials,
        access: Access,
    ) -> Result<(), CheckpointError> {
        self.ensure_fresh()?;
        self.inode(node)?;
        self.require_access(node.0, credentials, access)
    }

    pub fn set_mode(
        &mut self,
        node: RwfsNode,
        credentials: Credentials,
        mode: FileMode,
    ) -> Result<(), CheckpointError> {
        self.ensure_writable()?;
        let inode = *self.inode(node)?;
        if credentials.uid != 0 && credentials.uid != inode.owner_uid {
            return Err(CheckpointError::PermissionDenied);
        }
        if inode.kind()? == RwfsNodeKind::File && mode.is_sticky() {
            return Err(CheckpointError::InvalidMode);
        }
        let mut candidate = self.metadata;
        candidate.inodes[node.0].mode = mode.bits();
        self.commit_candidate(&candidate, None)
    }

    /// Change an inode's owner/group. Root callers only (kernel account
    /// provisioning/management); the root inode itself cannot change hands.
    pub fn set_owner(
        &mut self,
        node: RwfsNode,
        credentials: Credentials,
        owner_uid: u32,
        owner_gid: u32,
    ) -> Result<(), CheckpointError> {
        self.ensure_writable()?;
        self.inode(node)?;
        if credentials.uid != 0 || node.0 == 0 {
            return Err(CheckpointError::PermissionDenied);
        }
        let mut candidate = self.metadata;
        candidate.inodes[node.0].owner_uid = owner_uid;
        candidate.inodes[node.0].owner_gid = owner_gid;
        self.commit_candidate(&candidate, None)
    }

    pub fn read_file(
        &mut self,
        node: RwfsNode,
        credentials: Credentials,
        offset: u64,
        destination: &mut [u8],
    ) -> Result<usize, CheckpointError> {
        self.ensure_fresh()?;
        let inode = *self.inode(node)?;
        if inode.kind()? != RwfsNodeKind::File {
            return Err(CheckpointError::IsDirectory);
        }
        self.require_access(node.0, credentials, Access::Read)?;
        if offset >= inode.size || destination.is_empty() {
            return Ok(0);
        }
        let count = usize::try_from((inode.size - offset).min(destination.len() as u64))
            .map_err(|_| CheckpointError::InvalidMetadata)?;
        let mut copied = 0;
        let mut sector = [0; RWFS_SECTOR_SIZE];
        while copied < count {
            let file_offset = offset + copied as u64;
            let sector_index = file_offset / RWFS_SECTOR_SIZE as u64;
            let within_sector = (file_offset % RWFS_SECTOR_SIZE as u64) as usize;
            read_blocks_checked(&mut self.device, inode.data_lba + sector_index, &mut sector)
                .map_err(CheckpointError::BlockIo)?;
            let chunk = (RWFS_SECTOR_SIZE - within_sector).min(count - copied);
            destination[copied..copied + chunk]
                .copy_from_slice(&sector[within_sector..within_sector + chunk]);
            copied += chunk;
        }
        Ok(copied)
    }

    #[inline(never)]
    pub fn create_directory(
        &mut self,
        parent: RwfsNode,
        name: &str,
        credentials: Credentials,
        umask: u16,
    ) -> Result<RwfsNode, CheckpointError> {
        self.ensure_writable()?;
        let mode = creation_mode(true, umask).map_err(map_permission_error)?;
        let mut candidate = self.metadata;
        let node = self.prepare_child(&mut candidate, parent, name, credentials, 1, mode.bits())?;
        self.commit_candidate(&candidate, None)?;
        Ok(node)
    }

    #[inline(never)]
    pub fn create_file(
        &mut self,
        parent: RwfsNode,
        name: &str,
        credentials: Credentials,
        umask: u16,
        contents: &[u8],
    ) -> Result<RwfsNode, CheckpointError> {
        self.ensure_writable()?;
        let mode = creation_mode(false, umask).map_err(map_permission_error)?;
        let mut candidate = self.metadata;
        let node = self.prepare_child(&mut candidate, parent, name, credentials, 2, mode.bits())?;
        self.store_file_contents(&mut candidate, node, contents)?;
        self.commit_candidate(&candidate, Some((node.0, contents)))?;
        Ok(node)
    }

    /// Append `data` at the current end of a regular file, extending its
    /// existing extent in place when that extent still ends at the
    /// allocation frontier (`next_free_lba`). This is the fast path for
    /// sequential streaming writes (installers, `cp`, editor saves): the
    /// prior bytes are not rewritten, so growth costs only the new
    /// sectors instead of a fresh whole-file allocation per write.
    ///
    /// When another allocation has taken the sectors after this file's
    /// extent, returns [`CheckpointError::ExtentNotContiguous`] without
    /// changing anything; the caller falls back to [`Self::replace_file`].
    /// Crash behavior matches replacement: new sectors are written and
    /// flushed before the metadata commit publishes the new size, and a
    /// rewritten partial tail sector keeps its existing prefix bytes
    /// intact, so the pre-commit snapshot still reads the old content.
    pub fn append_file_data(
        &mut self,
        node: RwfsNode,
        credentials: Credentials,
        data: &[u8],
    ) -> Result<(), CheckpointError> {
        self.ensure_writable()?;
        let inode = *self.inode(node)?;
        if inode.kind()? != RwfsNodeKind::File {
            return Err(CheckpointError::IsDirectory);
        }
        self.require_access(node.0, credentials, Access::Write)?;
        if data.is_empty() {
            return Ok(());
        }
        let old_size = inode.size;
        let new_size = old_size
            .checked_add(data.len() as u64)
            .ok_or(CheckpointError::NoSpace)?;
        let new_sectors = new_size
            .checked_add(RWFS_SECTOR_SIZE as u64 - 1)
            .ok_or(CheckpointError::NoSpace)?
            / RWFS_SECTOR_SIZE as u64;
        let new_sectors_u32 = u32::try_from(new_sectors).map_err(|_| CheckpointError::NoSpace)?;
        let old_sectors = u64::from(inode.data_sectors);
        let mut candidate = self.metadata;
        // Extent start for the tail: the existing extent, or the
        // allocation frontier for an empty file.
        let extent_start = if old_sectors == 0 {
            candidate.next_free_lba
        } else {
            let end = inode
                .data_lba
                .checked_add(old_sectors)
                .ok_or(CheckpointError::NoSpace)?;
            if end != candidate.next_free_lba {
                return Err(CheckpointError::ExtentNotContiguous);
            }
            inode.data_lba
        };
        let additional = new_sectors - old_sectors;
        let frontier_end = candidate
            .next_free_lba
            .checked_add(additional)
            .ok_or(CheckpointError::NoSpace)?;
        if frontier_end > self.device.geometry().block_count() {
            return Err(CheckpointError::NoSpace);
        }
        if old_sectors == 0 {
            candidate.inodes[node.0].data_lba = extent_start;
        }
        candidate.inodes[node.0].size = new_size;
        candidate.inodes[node.0].data_sectors = new_sectors_u32;
        candidate.next_free_lba = frontier_end;

        // Validate before touching the device, mirroring `commit_candidate`.
        validate_fs_metadata(&candidate, true)?;

        // Write every sector from the one holding the old end onward:
        // the partial tail sector merges old prefix bytes with new data,
        // later sectors are pure new data (zero-padded).
        let first_sector = (old_size / RWFS_SECTOR_SIZE as u64) as usize;
        let mut sector_index = first_sector;
        while sector_index < new_sectors as usize {
            let sector_start = sector_index as u64 * RWFS_SECTOR_SIZE as u64;
            let mut sector = [0u8; RWFS_SECTOR_SIZE];
            if sector_start < old_size {
                // Partial tail sector: preserve bytes below old_size.
                read_blocks_checked(
                    &mut self.device,
                    extent_start + sector_index as u64,
                    &mut sector,
                )
                .map_err(|error| {
                    self.stale = true;
                    CheckpointError::BlockIo(error)
                })?;
                let keep = (old_size - sector_start) as usize;
                sector[keep..].fill(0);
            }
            let at = if sector_start < old_size {
                (old_size - sector_start) as usize
            } else {
                0
            };
            let data_offset = (sector_start + at as u64).saturating_sub(old_size) as usize;
            let data_take = data
                .len()
                .saturating_sub(data_offset)
                .min(RWFS_SECTOR_SIZE - at);
            if data_take > 0 {
                sector[at..at + data_take]
                    .copy_from_slice(&data[data_offset..data_offset + data_take]);
            }
            if let Err(error) = write_blocks_checked(
                &mut self.device,
                extent_start + sector_index as u64,
                &sector,
            ) {
                self.stale = true;
                return Err(CheckpointError::BlockIo(error));
            }
            sector_index += 1;
        }
        if let Err(error) = self.device.flush() {
            self.stale = true;
            return Err(CheckpointError::BlockIo(error));
        }
        match commit_checkpoint_metadata(&mut self.device, self.checkpoint, &candidate) {
            Ok(checkpoint) => {
                let previous = self.metadata;
                self.checkpoint = checkpoint;
                self.metadata = candidate;
                self.remember_protected_extents(&previous);
                Ok(())
            }
            Err(error) => {
                self.stale = true;
                Err(error)
            }
        }
    }

    #[inline(never)]
    pub fn replace_file(
        &mut self,
        node: RwfsNode,
        credentials: Credentials,
        contents: &[u8],
    ) -> Result<(), CheckpointError> {
        self.ensure_writable()?;
        let inode = *self.inode(node)?;
        if inode.kind()? != RwfsNodeKind::File {
            return Err(CheckpointError::IsDirectory);
        }
        self.require_access(node.0, credentials, Access::Write)?;
        let mut candidate = self.metadata;
        self.store_file_contents(&mut candidate, node, contents)?;
        self.commit_candidate(&candidate, Some((node.0, contents)))
    }

    pub fn remove(
        &mut self,
        node: RwfsNode,
        credentials: Credentials,
    ) -> Result<(), CheckpointError> {
        self.ensure_writable()?;
        if node.0 == 0 {
            return Err(CheckpointError::IsRoot);
        }
        let inode = *self.inode(node)?;
        let parent = self.inode(self.node_at(usize::from(inode.parent))?)?;
        if parent.kind()? != RwfsNodeKind::Directory {
            return Err(CheckpointError::InvalidMetadata);
        }
        if !may_remove(parent.identity()?, inode.identity()?, credentials) {
            return Err(CheckpointError::PermissionDenied);
        }
        if inode.kind()? == RwfsNodeKind::Directory
            && self.metadata.inodes[1..self.metadata.inode_count]
                .iter()
                .any(|child| child.kind != 0 && usize::from(child.parent) == node.0)
        {
            return Err(CheckpointError::DirectoryNotEmpty);
        }
        let mut candidate = self.metadata;
        let generation = inode
            .generation
            .checked_add(1)
            .ok_or(CheckpointError::NodeGenerationExhausted)?;
        candidate.inodes[node.0] = RwfsInode::tombstone(generation);
        self.commit_candidate(&candidate, None)
    }

    pub fn rename(
        &mut self,
        node: RwfsNode,
        new_parent: RwfsNode,
        new_name: &str,
        credentials: Credentials,
    ) -> Result<(), CheckpointError> {
        self.ensure_writable()?;
        if node.0 == 0 {
            return Err(CheckpointError::IsRoot);
        }
        validate_component(new_name)?;
        let inode = *self.inode(node)?;
        let source_parent = self.inode(self.node_at(usize::from(inode.parent))?)?;
        if source_parent.kind()? != RwfsNodeKind::Directory {
            return Err(CheckpointError::InvalidMetadata);
        }
        if !may_remove(source_parent.identity()?, inode.identity()?, credentials) {
            return Err(CheckpointError::PermissionDenied);
        }
        if self.inode(new_parent)?.kind()? != RwfsNodeKind::Directory {
            return Err(CheckpointError::NotDirectory);
        }
        self.require_access(new_parent.0, credentials, Access::Write)?;
        self.require_access(new_parent.0, credentials, Access::Execute)?;

        if inode.parent as usize == new_parent.0
            && inode.name_len as usize == new_name.len()
            && &inode.name[..new_name.len()] == new_name.as_bytes()
        {
            return Ok(());
        }
        if self.metadata.inodes[1..self.metadata.inode_count]
            .iter()
            .enumerate()
            .any(|(index, other)| {
                index + 1 != node.0
                    && other.kind != 0
                    && usize::from(other.parent) == new_parent.0
                    && other.name_len as usize == new_name.len()
                    && &other.name[..new_name.len()] == new_name.as_bytes()
            })
        {
            return Err(CheckpointError::AlreadyExists);
        }
        if inode.kind()? == RwfsNodeKind::Directory
            && self.is_descendant_or_self(node.0, new_parent.0)?
        {
            return Err(CheckpointError::RenameCycle);
        }

        let mut candidate = self.metadata;
        let moved = &mut candidate.inodes[node.0];
        moved.parent = new_parent.0 as u16;
        moved.name = [0; 32];
        moved.name[..new_name.len()].copy_from_slice(new_name.as_bytes());
        moved.name_len = new_name.len() as u8;
        self.commit_candidate(&candidate, None)
    }

    fn is_descendant_or_self(
        &self,
        ancestor: usize,
        mut node: usize,
    ) -> Result<bool, CheckpointError> {
        for _ in 0..=self.metadata.inode_count {
            if node == ancestor {
                return Ok(true);
            }
            if node == 0 {
                return Ok(false);
            }
            let inode = self.inode(self.node_at(node)?)?;
            if inode.kind()? != RwfsNodeKind::Directory {
                return Err(CheckpointError::InvalidMetadata);
            }
            node = usize::from(inode.parent);
        }
        Err(CheckpointError::InvalidMetadata)
    }

    fn prepare_child(
        &self,
        candidate: &mut RwfsMetadata,
        parent: RwfsNode,
        name: &str,
        credentials: Credentials,
        kind: u8,
        mode: u16,
    ) -> Result<RwfsNode, CheckpointError> {
        let parent_inode = self.inode(parent)?;
        if parent_inode.kind()? != RwfsNodeKind::Directory {
            return Err(CheckpointError::NotDirectory);
        }
        self.require_access(parent.0, credentials, Access::Write)?;
        self.require_access(parent.0, credentials, Access::Execute)?;
        validate_component(name)?;
        if candidate.inodes[..candidate.inode_count]
            .iter()
            .any(|inode| {
                inode.kind != 0
                    && inode.parent as usize == parent.0
                    && inode.name_len as usize == name.len()
                    && &inode.name[..name.len()] == name.as_bytes()
            })
        {
            return Err(CheckpointError::AlreadyExists);
        }
        let reused = candidate.inodes[1..candidate.inode_count]
            .iter()
            .position(|inode| inode.kind == 0)
            .map(|offset| offset + 1);
        let index = match reused {
            Some(index) => index,
            None if candidate.inode_count < RWFS_MAX_INODES => candidate.inode_count,
            None => return Err(CheckpointError::InodeTableFull),
        };
        let generation = if index < candidate.inode_count {
            candidate.inodes[index].generation
        } else {
            1
        };
        if generation == 0 {
            return Err(CheckpointError::InvalidMetadata);
        }
        let mut name_bytes = [0; 32];
        name_bytes[..name.len()].copy_from_slice(name.as_bytes());
        candidate.inodes[index] = RwfsInode {
            kind,
            name: name_bytes,
            name_len: name.len() as u8,
            parent: parent.0 as u16,
            owner_uid: credentials.uid,
            owner_gid: credentials.primary_gid,
            mode,
            generation,
            ..RwfsInode::EMPTY
        };
        if index == candidate.inode_count {
            candidate.inode_count += 1;
        }
        Ok(RwfsNode(index, generation))
    }

    fn reserve_data_extent(&mut self, sectors: u64) -> Result<u64, CheckpointError> {
        if !self.protected_extents_known {
            let start = self.metadata.next_free_lba;
            if start
                .checked_add(sectors)
                .is_some_and(|end| end <= self.device.geometry().block_count())
            {
                return Ok(start);
            }
            self.find_data_extent(sectors, false)?;
            self.reclaim()?;
            return self.find_data_extent(sectors, false);
        }
        match self.find_data_extent(sectors, true) {
            Ok(start) => Ok(start),
            Err(CheckpointError::NoSpace) => {
                self.find_data_extent(sectors, false)?;
                self.reclaim()?;
                self.find_data_extent(sectors, false)
            }
            Err(error) => Err(error),
        }
    }

    fn find_data_extent(
        &self,
        sectors: u64,
        include_protected: bool,
    ) -> Result<u64, CheckpointError> {
        let volume_sectors = self.device.geometry().block_count();
        let mut start = RWFS_DATA_START_LBA;
        for _ in 0..=(RWFS_MAX_INODES * 2) {
            let end = start.checked_add(sectors).ok_or(CheckpointError::NoSpace)?;
            if end > volume_sectors {
                return Err(CheckpointError::NoSpace);
            }
            let mut next_start = start;
            for inode in &self.metadata.inodes[..self.metadata.inode_count] {
                if inode.data_sectors == 0 {
                    continue;
                }
                let extent_end = inode
                    .data_lba
                    .checked_add(u64::from(inode.data_sectors))
                    .ok_or(CheckpointError::InvalidMetadata)?;
                if start < extent_end && inode.data_lba < end {
                    next_start = next_start.max(extent_end);
                }
            }
            if include_protected {
                for extent in &self.protected_extents[..self.protected_extent_count] {
                    let extent_end = extent
                        .start
                        .checked_add(extent.sectors)
                        .ok_or(CheckpointError::InvalidMetadata)?;
                    if start < extent_end && extent.start < end {
                        next_start = next_start.max(extent_end);
                    }
                }
            }
            if next_start == start {
                return Ok(start);
            }
            start = next_start;
        }
        Err(CheckpointError::NoSpace)
    }

    fn remember_protected_extents(&mut self, metadata: &RwfsMetadata) {
        self.protected_extents.fill(DataExtent::EMPTY);
        self.protected_extent_count = 0;
        for inode in &metadata.inodes[..metadata.inode_count] {
            if inode.kind == 2 && inode.data_sectors != 0 {
                self.protected_extents[self.protected_extent_count] = DataExtent {
                    start: inode.data_lba,
                    sectors: u64::from(inode.data_sectors),
                };
                self.protected_extent_count += 1;
            }
        }
        self.protected_extents_known = true;
    }

    #[inline(never)]
    fn store_file_contents(
        &mut self,
        candidate: &mut RwfsMetadata,
        node: RwfsNode,
        contents: &[u8],
    ) -> Result<(), CheckpointError> {
        let size = u64::try_from(contents.len()).map_err(|_| CheckpointError::NoSpace)?;
        let sectors = contents
            .len()
            .checked_add(RWFS_SECTOR_SIZE - 1)
            .ok_or(CheckpointError::NoSpace)?
            / RWFS_SECTOR_SIZE;
        let sectors_u32 = u32::try_from(sectors).map_err(|_| CheckpointError::NoSpace)?;
        let start = if sectors == 0 {
            0
        } else {
            self.reserve_data_extent(sectors as u64)?
        };
        let end = start
            .checked_add(sectors as u64)
            .ok_or(CheckpointError::NoSpace)?;
        let inode = &mut candidate.inodes[node.0];
        inode.data_lba = start;
        inode.size = size;
        inode.data_sectors = sectors_u32;
        candidate.next_free_lba = candidate.next_free_lba.max(end);
        Ok(())
    }

    #[inline(never)]
    fn commit_candidate(
        &mut self,
        candidate: &RwfsMetadata,
        file_data: Option<(usize, &[u8])>,
    ) -> Result<(), CheckpointError> {
        validate_fs_metadata(candidate, true)?;
        if let Some((node, contents)) = file_data {
            let inode = candidate.inodes[node];
            let mut sector = [0; RWFS_SECTOR_SIZE];
            for index in 0..inode.data_sectors as usize {
                sector.fill(0);
                let start = index * RWFS_SECTOR_SIZE;
                let end = (start + RWFS_SECTOR_SIZE).min(contents.len());
                if start < end {
                    sector[..end - start].copy_from_slice(&contents[start..end]);
                }
                if let Err(error) =
                    write_blocks_checked(&mut self.device, inode.data_lba + index as u64, &sector)
                {
                    self.stale = true;
                    return Err(CheckpointError::BlockIo(error));
                }
            }
            if let Err(error) = self.device.flush() {
                self.stale = true;
                return Err(CheckpointError::BlockIo(error));
            }
        }
        match commit_checkpoint_metadata(&mut self.device, self.checkpoint, candidate) {
            Ok(checkpoint) => {
                let previous = self.metadata;
                self.checkpoint = checkpoint;
                self.metadata = *candidate;
                self.remember_protected_extents(&previous);
                Ok(())
            }
            Err(error) => {
                self.stale = true;
                Err(error)
            }
        }
    }

    fn node_at(&self, index: usize) -> Result<RwfsNode, CheckpointError> {
        self.metadata
            .inodes
            .get(index)
            .filter(|inode| index < self.metadata.inode_count && inode.kind != 0)
            .map(|inode| RwfsNode(index, inode.generation))
            .ok_or(CheckpointError::NotFound)
    }

    fn inode(&self, node: RwfsNode) -> Result<&RwfsInode, CheckpointError> {
        self.metadata
            .inodes
            .get(node.0)
            .filter(|inode| {
                node.0 < self.metadata.inode_count && inode.kind != 0 && inode.generation == node.1
            })
            .ok_or(CheckpointError::NotFound)
    }

    fn require_access(
        &self,
        node: usize,
        credentials: Credentials,
        access: Access,
    ) -> Result<(), CheckpointError> {
        let inode = self.metadata.inodes[node];
        if allows(inode.identity()?, credentials, access) {
            Ok(())
        } else {
            Err(CheckpointError::PermissionDenied)
        }
    }

    fn ensure_fresh(&self) -> Result<(), CheckpointError> {
        if self.stale {
            Err(CheckpointError::StaleCheckpoint)
        } else {
            Ok(())
        }
    }

    fn ensure_writable(&self) -> Result<(), CheckpointError> {
        self.ensure_fresh()?;
        if self.checkpoint.writable {
            Ok(())
        } else {
            Err(CheckpointError::ReadOnly)
        }
    }
}

fn map_permission_error(error: PermissionError) -> CheckpointError {
    match error {
        PermissionError::InvalidMode | PermissionError::InvalidUmask => {
            CheckpointError::InvalidMode
        }
    }
}

fn fs_metadata_encoded_len(metadata: &RwfsMetadata) -> Result<usize, CheckpointError> {
    FS_METADATA_HEADER_BYTES
        .checked_add(
            metadata
                .inode_count
                .checked_mul(FS_INODE_RECORD_BYTES)
                .ok_or(CheckpointError::InvalidMetadata)?,
        )
        .ok_or(CheckpointError::InvalidMetadata)
}

fn encode_fs_metadata_header(metadata: &RwfsMetadata, output: &mut [u8; FS_METADATA_HEADER_BYTES]) {
    output.fill(0);
    output[..8].copy_from_slice(FS_METADATA_MAGIC);
    output[8..10].copy_from_slice(&FS_METADATA_VERSION.to_le_bytes());
    output[10..12].copy_from_slice(&(metadata.inode_count as u16).to_le_bytes());
    output[12..14].copy_from_slice(&(FS_INODE_RECORD_BYTES as u16).to_le_bytes());
    output[14..16].copy_from_slice(&(FS_METADATA_HEADER_BYTES as u16).to_le_bytes());
    output[16..24].copy_from_slice(&metadata.next_free_lba.to_le_bytes());
    output[24..32].copy_from_slice(&metadata.volume_sectors.to_le_bytes());
}

fn encode_fs_inode(inode: &RwfsInode, output: &mut [u8; FS_INODE_RECORD_BYTES]) {
    output.fill(0);
    output[0] = inode.kind;
    output[1] = inode.name_len;
    output[2..4].copy_from_slice(&inode.parent.to_le_bytes());
    output[4..36].copy_from_slice(&inode.name);
    output[36..40].copy_from_slice(&inode.owner_uid.to_le_bytes());
    output[40..44].copy_from_slice(&inode.owner_gid.to_le_bytes());
    output[44..46].copy_from_slice(&inode.mode.to_le_bytes());
    output[48..56].copy_from_slice(&inode.data_lba.to_le_bytes());
    output[56..64].copy_from_slice(&inode.size.to_le_bytes());
    output[64..68].copy_from_slice(&inode.data_sectors.to_le_bytes());
    output[68..76].copy_from_slice(&inode.generation.to_le_bytes());
    let checksum = crc32(&output[..76]);
    output[76..80].copy_from_slice(&checksum.to_le_bytes());
}

fn encode_fs_metadata(
    metadata: &RwfsMetadata,
    output: &mut [u8],
) -> Result<usize, CheckpointError> {
    validate_fs_metadata(metadata, true)?;
    let length = fs_metadata_encoded_len(metadata)?;
    if length > output.len() {
        return Err(CheckpointError::MetadataTooLarge);
    }
    output.fill(0);
    let mut header = [0; FS_METADATA_HEADER_BYTES];
    encode_fs_metadata_header(metadata, &mut header);
    output[..FS_METADATA_HEADER_BYTES].copy_from_slice(&header);
    let mut record = [0; FS_INODE_RECORD_BYTES];
    for index in 0..metadata.inode_count {
        encode_fs_inode(&metadata.inodes[index], &mut record);
        let start = FS_METADATA_HEADER_BYTES + index * FS_INODE_RECORD_BYTES;
        output[start..start + FS_INODE_RECORD_BYTES].copy_from_slice(&record);
    }
    Ok(length)
}

fn encode_fs_metadata_range(
    metadata: &RwfsMetadata,
    offset: usize,
    output: &mut [u8],
) -> Result<(), CheckpointError> {
    let metadata_len = fs_metadata_encoded_len(metadata)?;
    let end = offset
        .checked_add(output.len())
        .ok_or(CheckpointError::InvalidMetadata)?;
    if end > metadata_len {
        return Err(CheckpointError::InvalidMetadata);
    }
    output.fill(0);
    let mut header = [0; FS_METADATA_HEADER_BYTES];
    encode_fs_metadata_header(metadata, &mut header);
    let header_start = offset.min(FS_METADATA_HEADER_BYTES);
    let header_end = end.min(FS_METADATA_HEADER_BYTES);
    if header_start < header_end {
        output[header_start - offset..header_end - offset]
            .copy_from_slice(&header[header_start..header_end]);
    }

    let mut record = [0; FS_INODE_RECORD_BYTES];
    for index in 0..metadata.inode_count {
        let record_start = FS_METADATA_HEADER_BYTES + index * FS_INODE_RECORD_BYTES;
        let record_end = record_start + FS_INODE_RECORD_BYTES;
        let copy_start = offset.max(record_start);
        let copy_end = end.min(record_end);
        if copy_start < copy_end {
            encode_fs_inode(&metadata.inodes[index], &mut record);
            output[copy_start - offset..copy_end - offset]
                .copy_from_slice(&record[copy_start - record_start..copy_end - record_start]);
        }
    }
    Ok(())
}

fn decode_fs_metadata(bytes: &[u8], volume_sectors: u64) -> Result<RwfsMetadata, CheckpointError> {
    if bytes.len() < FS_METADATA_HEADER_BYTES || &bytes[..8] != FS_METADATA_MAGIC {
        return Err(CheckpointError::InvalidMetadata);
    }
    let version = read_u16(bytes, 8);
    if !(FS_METADATA_VERSION_INITIAL..=FS_METADATA_VERSION).contains(&version)
        || read_u16(bytes, 12) as usize != FS_INODE_RECORD_BYTES
        || read_u16(bytes, 14) as usize != FS_METADATA_HEADER_BYTES
    {
        return Err(CheckpointError::InvalidMetadata);
    }
    let inode_count = read_u16(bytes, 10) as usize;
    let expected_len = FS_METADATA_HEADER_BYTES
        .checked_add(
            inode_count
                .checked_mul(FS_INODE_RECORD_BYTES)
                .ok_or(CheckpointError::InvalidMetadata)?,
        )
        .ok_or(CheckpointError::InvalidMetadata)?;
    if !(1..=RWFS_MAX_INODES).contains(&inode_count)
        || bytes.len() != expected_len
        || read_u64(bytes, 24) != volume_sectors
    {
        return Err(CheckpointError::InvalidMetadata);
    }
    let mut metadata = RwfsMetadata {
        inodes: [RwfsInode::EMPTY; RWFS_MAX_INODES],
        inode_count,
        next_free_lba: read_u64(bytes, 16),
        volume_sectors,
    };
    for index in 0..inode_count {
        let start = FS_METADATA_HEADER_BYTES + index * FS_INODE_RECORD_BYTES;
        let record = &bytes[start..start + FS_INODE_RECORD_BYTES];
        if record[46..48].iter().any(|byte| *byte != 0)
            || (version < FS_METADATA_VERSION && record[68..76].iter().any(|byte| *byte != 0))
            || crc32(&record[..76]) != read_u32(record, 76)
        {
            return Err(CheckpointError::InvalidMetadata);
        }
        let mut name = [0; 32];
        name.copy_from_slice(&record[4..36]);
        metadata.inodes[index] = RwfsInode {
            kind: record[0],
            name,
            name_len: record[1],
            parent: read_u16(record, 2),
            owner_uid: read_u32(record, 36),
            owner_gid: read_u32(record, 40),
            mode: read_u16(record, 44),
            data_lba: read_u64(record, 48),
            size: read_u64(record, 56),
            data_sectors: read_u32(record, 64),
            generation: if version >= FS_METADATA_VERSION {
                read_u64(record, 68)
            } else {
                1
            },
        };
    }
    validate_fs_metadata(&metadata, version >= FS_METADATA_VERSION_TOMBSTONES)?;
    Ok(metadata)
}

fn validate_fs_metadata(
    metadata: &RwfsMetadata,
    allow_tombstones: bool,
) -> Result<(), CheckpointError> {
    if !(1..=RWFS_MAX_INODES).contains(&metadata.inode_count)
        || metadata.volume_sectors < RWFS_DATA_START_LBA
        || metadata.next_free_lba < RWFS_DATA_START_LBA
        || metadata.next_free_lba > metadata.volume_sectors
    {
        return Err(CheckpointError::InvalidMetadata);
    }
    let root = metadata.inodes[0];
    if root.kind != 1
        || root.generation == 0
        || root.name_len != 1
        || root.name[0] != b'/'
        || root.name[1..].iter().any(|byte| *byte != 0)
        || root.parent != 0
        || root.data_lba != 0
        || root.size != 0
        || root.data_sectors != 0
    {
        return Err(CheckpointError::InvalidMetadata);
    }
    root.identity()?;

    let mut highest_extent_end = RWFS_DATA_START_LBA;
    for index in 1..metadata.inode_count {
        let inode = metadata.inodes[index];
        if inode.kind == 0 {
            if !allow_tombstones || !inode.is_tombstone() {
                return Err(CheckpointError::InvalidMetadata);
            }
            continue;
        }
        let kind = inode.kind()?;
        if inode.generation == 0 {
            return Err(CheckpointError::InvalidMetadata);
        }
        let name_len = inode.name_len as usize;
        if name_len == 0 || name_len > inode.name.len() {
            return Err(CheckpointError::InvalidMetadata);
        }
        validate_component_bytes(&inode.name[..name_len])?;
        if inode.name[name_len..].iter().any(|byte| *byte != 0)
            || usize::from(inode.parent) >= metadata.inode_count
            || metadata.inodes[inode.parent as usize].kind != 1
        {
            return Err(CheckpointError::InvalidMetadata);
        }
        let identity = inode.identity()?;
        if kind == RwfsNodeKind::File && identity.mode.is_sticky() {
            return Err(CheckpointError::InvalidMetadata);
        }
        if kind == RwfsNodeKind::Directory {
            if inode.data_lba != 0 || inode.size != 0 || inode.data_sectors != 0 {
                return Err(CheckpointError::InvalidMetadata);
            }
        } else {
            let expected_sectors = inode
                .size
                .checked_add(RWFS_SECTOR_SIZE as u64 - 1)
                .ok_or(CheckpointError::InvalidMetadata)?
                / RWFS_SECTOR_SIZE as u64;
            if expected_sectors != u64::from(inode.data_sectors)
                || (inode.data_sectors == 0) != (inode.data_lba == 0)
            {
                return Err(CheckpointError::InvalidMetadata);
            }
            if inode.data_sectors != 0 {
                let end = inode
                    .data_lba
                    .checked_add(u64::from(inode.data_sectors))
                    .ok_or(CheckpointError::InvalidMetadata)?;
                if inode.data_lba < RWFS_DATA_START_LBA || end > metadata.next_free_lba {
                    return Err(CheckpointError::InvalidMetadata);
                }
                highest_extent_end = highest_extent_end.max(end);
            }
        }
        for other in metadata.inodes[1..index]
            .iter()
            .filter(|other| other.kind != 0)
        {
            if other.parent == inode.parent
                && other.name_len == inode.name_len
                && other.name[..name_len] == inode.name[..name_len]
            {
                return Err(CheckpointError::InvalidMetadata);
            }
            if inode.data_sectors != 0 && other.data_sectors != 0 {
                let end = inode.data_lba + u64::from(inode.data_sectors);
                let other_end = other.data_lba + u64::from(other.data_sectors);
                if inode.data_lba < other_end && other.data_lba < end {
                    return Err(CheckpointError::InvalidMetadata);
                }
            }
        }
        let mut ancestor = inode.parent as usize;
        for _ in 0..metadata.inode_count {
            if ancestor == 0 {
                break;
            }
            // Ancestors with a higher index than `inode` have not been
            // validated yet, so their parent field is still untrusted.
            if ancestor >= metadata.inode_count {
                return Err(CheckpointError::InvalidMetadata);
            }
            ancestor = metadata.inodes[ancestor].parent as usize;
        }
        if ancestor != 0 {
            return Err(CheckpointError::InvalidMetadata);
        }
    }
    if highest_extent_end > metadata.next_free_lba {
        return Err(CheckpointError::InvalidMetadata);
    }
    Ok(())
}

fn validate_component(name: &str) -> Result<(), CheckpointError> {
    // `validate_component_bytes` already checks empty/length/`.`/`..`/slash/NUL.
    validate_component_bytes(name.as_bytes())
}

fn validate_component_bytes(bytes: &[u8]) -> Result<(), CheckpointError> {
    let name = core::str::from_utf8(bytes).map_err(|_| CheckpointError::InvalidName)?;
    if name.is_empty()
        || name.len() > 32
        || matches!(name, "." | ".." | "/")
        || name.bytes().any(|byte| byte == 0 || byte == b'/')
    {
        return Err(CheckpointError::InvalidName);
    }
    Ok(())
}

pub fn select_recovery_root(
    slot_a: Result<Option<CheckpointRecord>, CheckpointError>,
    slot_b: Result<Option<CheckpointRecord>, CheckpointError>,
) -> Result<RecoverySelection, CheckpointError> {
    match (slot_a, slot_b) {
        (Ok(None), Ok(None)) => Err(CheckpointError::Unformatted),
        (Ok(Some(active)), Ok(None)) | (Ok(None), Ok(Some(active))) => Ok(RecoverySelection {
            active,
            writable: true,
        }),
        (Ok(Some(a)), Ok(Some(b))) if a.generation != b.generation => Ok(RecoverySelection {
            active: if a.generation > b.generation { a } else { b },
            writable: true,
        }),
        (Ok(Some(a)), Ok(Some(_))) => Ok(RecoverySelection {
            active: a,
            writable: false,
        }),
        (Ok(Some(active)), Err(_)) | (Err(_), Ok(Some(active))) => Ok(RecoverySelection {
            active,
            writable: false,
        }),
        (Err(_), Err(_)) | (Ok(None), Err(_)) | (Err(_), Ok(None)) => {
            Err(CheckpointError::CorruptRoots)
        }
    }
}

const fn metadata_lba_for_slot(slot: usize) -> u64 {
    RWFS_METADATA_A_LBA + slot as u64 * RWFS_METADATA_BANK_SECTORS
}

fn read_u16(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([bytes[offset], bytes[offset + 1]])
}

fn read_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

fn read_u64(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
        bytes[offset + 4],
        bytes[offset + 5],
        bytes[offset + 6],
        bytes[offset + 7],
    ])
}

fn crc32(bytes: &[u8]) -> u32 {
    !crc32_extend(!0u32, bytes)
}

fn crc32_extend(mut crc: u32, bytes: &[u8]) -> u32 {
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & (0u32.wrapping_sub(crc & 1)));
        }
    }
    crc
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_DISK_SECTORS: usize = 132;

    struct MemoryDisk {
        sectors: [[u8; RWFS_SECTOR_SIZE]; TEST_DISK_SECTORS],
        stable: [[u8; RWFS_SECTOR_SIZE]; TEST_DISK_SECTORS],
        write_protected: bool,
        flush_supported: bool,
        fail_after: Option<usize>,
        operations: usize,
        fail_read_at: Option<u64>,
    }

    impl BlockDevice for MemoryDisk {
        fn geometry(&self) -> crate::block::BlockGeometry {
            crate::block::BlockGeometry::new(
                RWFS_SECTOR_SIZE as u32,
                TEST_DISK_SECTORS as u64,
                RWFS_SECTOR_SIZE as u32,
            )
            .unwrap()
        }

        unsafe fn read_blocks_unchecked(
            &mut self,
            lba: u64,
            output: &mut [u8],
        ) -> Result<(), BlockIoError> {
            if self.fail_read_at == Some(lba) {
                return Err(BlockIoError::DeviceFailure);
            }
            let start = lba as usize;
            for (index, chunk) in output.chunks_exact_mut(RWFS_SECTOR_SIZE).enumerate() {
                chunk.copy_from_slice(&self.sectors[start + index]);
            }
            Ok(())
        }
    }

    impl crate::block::WritableBlockDevice for MemoryDisk {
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
            if self
                .fail_after
                .is_some_and(|limit| self.operations >= limit)
            {
                return Err(BlockIoError::DeviceFailure);
            }
            let start = lba as usize;
            for (index, chunk) in input.chunks_exact(RWFS_SECTOR_SIZE).enumerate() {
                self.sectors[start + index].copy_from_slice(chunk);
            }
            self.operations += 1;
            Ok(())
        }

        fn flush(&mut self) -> Result<(), BlockIoError> {
            if !self.flush_supported {
                return Err(BlockIoError::FlushUnsupported);
            }
            if self
                .fail_after
                .is_some_and(|limit| self.operations >= limit)
            {
                return Err(BlockIoError::DeviceFailure);
            }
            self.stable = self.sectors;
            self.operations += 1;
            Ok(())
        }
    }

    fn empty_disk() -> MemoryDisk {
        MemoryDisk {
            sectors: [[0; RWFS_SECTOR_SIZE]; TEST_DISK_SECTORS],
            stable: [[0; RWFS_SECTOR_SIZE]; TEST_DISK_SECTORS],
            write_protected: false,
            flush_supported: true,
            fail_after: None,
            operations: 0,
            fail_read_at: None,
        }
    }

    fn disk_with_metadata(metadata: &[u8]) -> MemoryDisk {
        let mut disk = empty_disk();
        encode_root_record(0, 1, metadata, &mut disk.sectors[0]).unwrap();
        for (index, chunk) in metadata.chunks(RWFS_SECTOR_SIZE).enumerate() {
            disk.sectors[2 + index][..chunk.len()].copy_from_slice(chunk);
        }
        disk.stable = disk.sectors;
        disk
    }

    fn set_legacy_metadata_version(bytes: &mut [u8], version: u16) {
        bytes[8..10].copy_from_slice(&version.to_le_bytes());
        let count = read_u16(bytes, 10) as usize;
        for index in 0..count {
            let start = FS_METADATA_HEADER_BYTES + index * FS_INODE_RECORD_BYTES;
            bytes[start + 68..start + 76].fill(0);
            let checksum = crc32(&bytes[start..start + 76]);
            bytes[start + 76..start + 80].copy_from_slice(&checksum.to_le_bytes());
        }
    }

    fn record(slot: usize, generation: u64, metadata: &[u8]) -> CheckpointRecord {
        let mut bytes = [0; RWFS_SECTOR_SIZE];
        encode_root_record(slot, generation, metadata, &mut bytes).unwrap()
    }

    #[test]
    fn encodes_and_decodes_bounded_root_records() {
        let metadata = [0x5a; 513];
        let mut sector = [0; RWFS_SECTOR_SIZE];
        let encoded = encode_root_record(1, 7, &metadata, &mut sector).unwrap();
        assert_eq!(encoded.metadata_lba(), RWFS_METADATA_B_LBA);
        assert_eq!(encoded.metadata_sectors(), 2);
        assert_eq!(decode_root_record(1, &sector, 130).unwrap(), Some(encoded));
        assert_eq!(
            decode_root_record(0, &sector, 130),
            Err(CheckpointError::InvalidRecord)
        );
    }

    #[test]
    fn loads_and_checksums_metadata_snapshot_before_exposing_it() {
        let metadata = [0x3c; 513];
        let checkpoint = record(0, 1, &metadata);
        let mut disk = MemoryDisk {
            sectors: [[0; RWFS_SECTOR_SIZE]; TEST_DISK_SECTORS],
            stable: [[0; RWFS_SECTOR_SIZE]; TEST_DISK_SECTORS],
            write_protected: false,
            flush_supported: true,
            fail_after: None,
            operations: 0,
            fail_read_at: None,
        };
        disk.sectors[2].copy_from_slice(&metadata[..RWFS_SECTOR_SIZE]);
        disk.sectors[3][0] = metadata[RWFS_SECTOR_SIZE];
        encode_root_record(0, 1, &metadata, &mut disk.sectors[0]).unwrap();

        let mut output = [0; 513];
        assert_eq!(
            load_checkpoint_metadata(&mut disk, checkpoint, &mut output),
            Ok(metadata.len())
        );
        assert_eq!(output, metadata);
        let mounted = mount_checkpoint(&mut disk, &mut output).unwrap();
        assert_eq!(mounted.generation(), 1);
        assert!(mounted.writable());
        disk.sectors[1][0] = 1;
        let recovered = mount_checkpoint(&mut disk, &mut output).unwrap();
        assert_eq!(recovered.generation(), 1);
        assert!(!recovered.writable());
        disk.sectors[1] = [0; RWFS_SECTOR_SIZE];
        assert_eq!(
            load_checkpoint_metadata(&mut disk, checkpoint, &mut [0; 512]),
            Err(CheckpointError::BufferTooSmall)
        );
        disk.sectors[3][0] ^= 1;
        assert_eq!(
            load_checkpoint_metadata(&mut disk, checkpoint, &mut output),
            Err(CheckpointError::MetadataChecksumMismatch)
        );
    }

    #[test]
    fn rejects_bad_checksum_reserved_bytes_and_out_of_range_metadata() {
        let metadata = [0x33; 512];
        let mut sector = [0; RWFS_SECTOR_SIZE];
        encode_root_record(0, 1, &metadata, &mut sector).unwrap();
        sector[40] ^= 1;
        assert_eq!(
            decode_root_record(0, &sector, 130),
            Err(CheckpointError::ChecksumMismatch)
        );
        encode_root_record(0, 1, &metadata, &mut sector).unwrap();
        sector[100] = 1;
        let checksum = crc32(&sector[..ROOT_CHECKSUM_OFFSET]);
        sector[ROOT_CHECKSUM_OFFSET..ROOT_CHECKSUM_OFFSET + 4]
            .copy_from_slice(&checksum.to_le_bytes());
        assert_eq!(
            decode_root_record(0, &sector, 130),
            Err(CheckpointError::InvalidRecord)
        );
        encode_root_record(0, 1, &metadata, &mut sector).unwrap();
        assert_eq!(
            decode_root_record(0, &sector, 2),
            Err(CheckpointError::InvalidRecord)
        );
    }

    #[test]
    fn rejects_empty_oversized_and_invalid_generation_inputs() {
        let mut sector = [0; RWFS_SECTOR_SIZE];
        assert_eq!(
            encode_root_record(0, 1, &[], &mut sector),
            Err(CheckpointError::InvalidRecord)
        );
        assert_eq!(
            encode_root_record(0, 0, &[1], &mut sector),
            Err(CheckpointError::InvalidRecord)
        );
        assert_eq!(
            encode_root_record(0, 1, &[0; RWFS_METADATA_MAX_BYTES + 1], &mut sector),
            Err(CheckpointError::MetadataTooLarge)
        );
        assert_eq!(
            encode_root_record(2, 1, &[1], &mut sector),
            Err(CheckpointError::InvalidSlot)
        );
    }

    #[test]
    fn inode_table_grows_past_the_former_64_cap_and_old_shapes_still_decode() {
        // A snapshot encoded with inode_count == 64 (the former cap) has
        // exactly the old byte length and must decode under the 128 cap:
        // the format derives its length from the stored count.
        let mut metadata = RwfsMetadata::empty(TEST_DISK_SECTORS as u64);
        for index in 1..64 {
            let mut inode = RwfsInode::EMPTY;
            inode.kind = 1;
            inode.parent = 0;
            inode.mode = 0o755;
            inode.name[0] = b'd';
            inode.name[1] = b'0' + (index / 10) as u8;
            inode.name[2] = b'0' + (index % 10) as u8;
            inode.name_len = 3;
            inode.generation = 1;
            metadata.inodes[index] = inode;
        }
        metadata.inode_count = 64;
        let mut encoded = [0; RWFS_METADATA_MAX_BYTES];
        let length = encode_fs_metadata(&metadata, &mut encoded).unwrap();
        assert_eq!(
            length,
            FS_METADATA_HEADER_BYTES + 64 * FS_INODE_RECORD_BYTES
        );
        let decoded = decode_fs_metadata(&encoded[..length], TEST_DISK_SECTORS as u64).unwrap();
        assert_eq!(decoded.inode_count, 64);

        // A live volume grows past 64 inodes (directories consume no data
        // sectors, so the small test disk suffices).
        let root_credentials = Credentials {
            uid: 0,
            primary_gid: 0,
        };
        let mut filesystem = format_rwfs(empty_disk()).unwrap();
        let root = filesystem.root_node();
        for index in 0..70usize {
            let mut name = [0u8; 3];
            name[0] = b'd';
            name[1] = b'0' + (index / 10) as u8;
            name[2] = b'0' + (index % 10) as u8;
            let name = core::str::from_utf8(&name).unwrap();
            filesystem
                .create_directory(root, name, root_credentials, 0o022)
                .unwrap();
        }
        assert_eq!(
            filesystem.lookup(root, "d69", root_credentials).is_ok(),
            true
        );
    }

    #[test]
    fn metadata_v3_reads_v1_and_v2_images_and_v1_rejects_tombstones() {
        let mut metadata = RwfsMetadata::empty(TEST_DISK_SECTORS as u64);
        let mut encoded = [0; RWFS_METADATA_MAX_BYTES];
        let length = encode_fs_metadata(&metadata, &mut encoded).unwrap();
        set_legacy_metadata_version(&mut encoded[..length], FS_METADATA_VERSION_INITIAL);
        let decoded = decode_fs_metadata(&encoded[..length], TEST_DISK_SECTORS as u64).unwrap();
        assert_eq!(decoded.inode_count, 1);
        assert_eq!(decoded.inodes[0].kind, 1);
        assert_eq!(decoded.inodes[0].generation, 1);

        metadata.inode_count = 2;
        metadata.inodes[1] = RwfsInode::tombstone(1);
        let length = encode_fs_metadata(&metadata, &mut encoded).unwrap();
        set_legacy_metadata_version(&mut encoded[..length], FS_METADATA_VERSION_TOMBSTONES);
        let decoded = decode_fs_metadata(&encoded[..length], TEST_DISK_SECTORS as u64).unwrap();
        assert!(decoded.inodes[1].is_tombstone());
        assert_eq!(decoded.inodes[1].generation, 1);

        set_legacy_metadata_version(&mut encoded[..length], FS_METADATA_VERSION_INITIAL);
        assert!(matches!(
            decode_fs_metadata(&encoded[..length], TEST_DISK_SECTORS as u64),
            Err(CheckpointError::InvalidMetadata)
        ));
    }

    #[test]
    fn rejects_malformed_persistent_inode_records_without_panicking() {
        let mut metadata = RwfsMetadata::empty(TEST_DISK_SECTORS as u64);
        let mut child_name = [0; 32];
        child_name[0] = b'x';
        metadata.inodes[1] = RwfsInode {
            kind: 1,
            name: child_name,
            name_len: 1,
            parent: 0,
            owner_uid: 0,
            owner_gid: 0,
            mode: 0o755,
            generation: 1,
            ..RwfsInode::EMPTY
        };
        metadata.inode_count = 2;
        let mut encoded = [0; RWFS_METADATA_MAX_BYTES];
        let length = encode_fs_metadata(&metadata, &mut encoded).unwrap();
        let record_start = FS_METADATA_HEADER_BYTES + FS_INODE_RECORD_BYTES;
        encoded[record_start + 1] = u8::MAX;
        let checksum = crc32(&encoded[record_start..record_start + 76]);
        encoded[record_start + 76..record_start + 80].copy_from_slice(&checksum.to_le_bytes());
        assert!(matches!(
            decode_fs_metadata(&encoded[..length], TEST_DISK_SECTORS as u64),
            Err(CheckpointError::InvalidMetadata)
        ));
    }

    #[test]
    fn rejects_zero_live_and_tombstone_generations_in_v3_metadata() {
        let root = Credentials {
            uid: 0,
            primary_gid: 0,
        };
        let mut filesystem = format_rwfs(empty_disk()).unwrap();
        let file = filesystem
            .create_file(filesystem.root_node(), "entry", root, 0, b"x")
            .unwrap();
        let mut encoded = [0; RWFS_METADATA_MAX_BYTES];
        let length = encode_fs_metadata(&filesystem.metadata, &mut encoded).unwrap();
        let record_start = FS_METADATA_HEADER_BYTES + file.index() * FS_INODE_RECORD_BYTES;
        encoded[record_start + 68..record_start + 76].fill(0);
        let checksum = crc32(&encoded[record_start..record_start + 76]);
        encoded[record_start + 76..record_start + 80].copy_from_slice(&checksum.to_le_bytes());
        assert!(matches!(
            decode_fs_metadata(&encoded[..length], TEST_DISK_SECTORS as u64),
            Err(CheckpointError::InvalidMetadata)
        ));

        filesystem.remove(file, root).unwrap();
        let length = encode_fs_metadata(&filesystem.metadata, &mut encoded).unwrap();
        encoded[record_start + 68..record_start + 76].fill(0);
        let checksum = crc32(&encoded[record_start..record_start + 76]);
        encoded[record_start + 76..record_start + 80].copy_from_slice(&checksum.to_le_bytes());
        assert!(matches!(
            decode_fs_metadata(&encoded[..length], TEST_DISK_SECTORS as u64),
            Err(CheckpointError::InvalidMetadata)
        ));
    }

    #[test]
    fn rejects_out_of_range_ancestor_chain_without_panicking() {
        let mut metadata = RwfsMetadata::empty(TEST_DISK_SECTORS as u64);
        // Inode 1's parent is the higher-index inode 2, whose own parent is out
        // of range. Inode 2 has not been validated yet when inode 1's ancestor
        // chain is walked, so the walk must bounds-check every hop.
        metadata.inodes[1] = RwfsInode {
            kind: 1,
            name_len: 1,
            parent: 2,
            mode: 0o755,
            generation: 1,
            ..RwfsInode::EMPTY
        };
        metadata.inodes[1].name[0] = b'a';
        metadata.inodes[2] = RwfsInode {
            kind: 1,
            name_len: 1,
            parent: u16::MAX,
            mode: 0o755,
            generation: 1,
            ..RwfsInode::EMPTY
        };
        metadata.inodes[2].name[0] = b'b';
        metadata.inode_count = 3;
        assert_eq!(
            validate_fs_metadata(&metadata, true),
            Err(CheckpointError::InvalidMetadata)
        );
    }

    #[test]
    fn file_replacement_recovers_from_simulated_power_loss_at_every_boundary() {
        let root_credentials = Credentials {
            uid: 0,
            primary_gid: 0,
        };
        // `replace_file` costs this many counted device operations (writes
        // plus flushes); the sweep cuts after each prefix of them. If the
        // write sequence changes, update this — the boundary assertions
        // below fail loudly rather than silently flipping.
        const REPLACE_FILE_OPERATIONS: usize = 8;

        for cut_after in 0..=REPLACE_FILE_OPERATIONS {
            let mut filesystem = format_rwfs(empty_disk()).unwrap();
            filesystem
                .create_file(
                    filesystem.root_node(),
                    "shadow",
                    root_credentials,
                    0o077,
                    b"old credentials",
                )
                .unwrap();
            filesystem.device.operations = 0;
            filesystem.device.fail_after = Some(cut_after);
            let node = filesystem
                .lookup(filesystem.root_node(), "shadow", root_credentials)
                .unwrap();
            let result = filesystem.replace_file(node, root_credentials, b"new credentials");
            if cut_after < REPLACE_FILE_OPERATIONS {
                assert!(result.is_err(), "cut after operation {cut_after}");
                assert!(!filesystem.writable());
                assert_eq!(
                    filesystem.lookup(filesystem.root_node(), "shadow", root_credentials),
                    Err(CheckpointError::StaleCheckpoint)
                );
            } else {
                result.unwrap();
            }

            let mut disk = filesystem.into_device();
            disk.sectors = disk.stable;
            disk.fail_after = None;
            disk.operations = 0;
            let mut recovered = mount_rwfs(disk).unwrap();
            let node = recovered
                .lookup(recovered.root_node(), "shadow", root_credentials)
                .unwrap();
            let mut contents = [0; 32];
            let read = recovered
                .read_file(node, root_credentials, 0, &mut contents)
                .unwrap();
            let expected = if cut_after < REPLACE_FILE_OPERATIONS {
                b"old credentials".as_slice()
            } else {
                b"new credentials".as_slice()
            };
            let expected_generation = if cut_after < REPLACE_FILE_OPERATIONS {
                2
            } else {
                3
            };
            assert_eq!(recovered.generation(), expected_generation);
            assert_eq!(
                &contents[..read],
                expected,
                "cut after operation {cut_after}"
            );
        }
    }

    #[test]
    fn file_space_exhaustion_does_not_issue_any_writes() {
        let root_credentials = Credentials {
            uid: 0,
            primary_gid: 0,
        };
        let filesystem = format_rwfs(empty_disk()).unwrap();
        let mut disk = filesystem.into_device();
        disk.operations = 0;
        let mut filesystem = mount_rwfs(disk).unwrap();
        let too_large =
            [0x5a; (TEST_DISK_SECTORS - RWFS_DATA_START_LBA as usize + 1) * RWFS_SECTOR_SIZE];
        assert_eq!(
            filesystem.create_file(
                filesystem.root_node(),
                "too-large",
                root_credentials,
                0,
                &too_large,
            ),
            Err(CheckpointError::NoSpace)
        );
        let disk = filesystem.into_device();
        assert_eq!(disk.operations, 0);
    }

    #[test]
    fn append_no_space_is_all_or_error_and_issues_no_device_operations() {
        let root = Credentials {
            uid: 0,
            primary_gid: 0,
        };
        let mut filesystem = format_rwfs(empty_disk()).unwrap();
        let node = filesystem
            .create_file(filesystem.root_node(), "empty", root, 0, b"")
            .unwrap();

        // An empty file at the high-water frontier with no sectors remaining.
        // This can result after earlier allocations and removals; holes below
        // the frontier are not multi-extent append capacity.
        filesystem.metadata.next_free_lba = TEST_DISK_SECTORS as u64;
        filesystem.device.operations = 0;

        assert_eq!(
            filesystem.append_file_data(node, root, b"one byte"),
            Err(CheckpointError::NoSpace)
        );
        assert_eq!(filesystem.metadata.next_free_lba, TEST_DISK_SECTORS as u64);
        assert_eq!(filesystem.metadata(node).unwrap().size, 0);
        assert_eq!(filesystem.device.operations, 0);
        assert!(filesystem.writable());
    }

    #[test]
    fn deleted_inode_slot_reuse_rejects_the_old_node_generation() {
        let root = Credentials {
            uid: 0,
            primary_gid: 0,
        };
        let mut filesystem = format_rwfs(empty_disk()).unwrap();
        let parent = filesystem.root_node();
        let old = filesystem
            .create_file(parent, "entry", root, 0, b"old")
            .unwrap();
        filesystem.remove(old, root).unwrap();
        filesystem = mount_rwfs(filesystem.into_device()).unwrap();
        let new = filesystem
            .create_file(parent, "entry", root, 0, b"new")
            .unwrap();

        assert_eq!(new.index(), old.index());
        assert_ne!(new.generation(), old.generation());
        assert_eq!(filesystem.metadata(old), Err(CheckpointError::NotFound));
        assert_eq!(filesystem.remove(old, root), Err(CheckpointError::NotFound));
        let mut contents = [0; 3];
        assert_eq!(filesystem.read_file(new, root, 0, &mut contents), Ok(3));
        assert_eq!(&contents, b"new");
    }

    #[inline(never)]
    fn disk_with_deleted_file(root: Credentials) -> MemoryDisk {
        let mut filesystem = format_rwfs(empty_disk()).unwrap();
        let old = filesystem
            .create_file(
                filesystem.root_node(),
                "old",
                root,
                0,
                &[0x31; RWFS_SECTOR_SIZE],
            )
            .unwrap();
        filesystem.remove(old, root).unwrap();
        filesystem.into_device()
    }

    #[inline(never)]
    fn allocate_after_remount(disk: MemoryDisk, root: Credentials) -> MemoryDisk {
        // After mount the fallback root's extent set is unknown. Allocation
        // must republish current metadata before writing into that old extent.
        let mut filesystem = mount_rwfs(disk).unwrap();
        let contents = [0x72; 2 * RWFS_SECTOR_SIZE];
        let replacement = filesystem
            .create_file(filesystem.root_node(), "replacement", root, 0, &contents)
            .unwrap();
        let mut readback = [0; 2 * RWFS_SECTOR_SIZE];
        assert_eq!(
            filesystem.read_file(replacement, root, 0, &mut readback),
            Ok(contents.len())
        );
        assert_eq!(readback, contents);
        filesystem.into_device()
    }

    #[inline(never)]
    fn verify_reclaimed_file_after_remount(disk: MemoryDisk, root: Credentials) {
        let mut filesystem = mount_rwfs(disk).unwrap();
        let replacement = filesystem
            .lookup(filesystem.root_node(), "replacement", root)
            .unwrap();
        let mut readback = [0; 2 * RWFS_SECTOR_SIZE];
        assert_eq!(
            filesystem.read_file(replacement, root, 0, &mut readback),
            Ok(readback.len())
        );
        assert!(readback.iter().all(|byte| *byte == 0x72));
    }

    #[test]
    fn deleted_file_extents_are_reused_after_checkpoint_reclamation() {
        let root = Credentials {
            uid: 0,
            primary_gid: 0,
        };
        let disk = disk_with_deleted_file(root);
        let disk = allocate_after_remount(disk, root);
        verify_reclaimed_file_after_remount(disk, root);
    }

    #[test]
    fn reclaim_failure_at_each_checkpoint_boundary_remounts_safely() {
        let root = Credentials {
            uid: 0,
            primary_gid: 0,
        };
        for cut_after in 0..=12 {
            let mut filesystem = format_rwfs(empty_disk()).unwrap();
            let old = filesystem
                .create_file(filesystem.root_node(), "old", root, 0, b"retained")
                .unwrap();
            filesystem.remove(old, root).unwrap();
            filesystem.device.operations = 0;
            filesystem.device.fail_after = Some(cut_after);

            let result = filesystem.reclaim();
            if cut_after < 12 {
                assert!(result.is_err(), "cut after operation {cut_after}");
                assert!(filesystem.stale());
            } else {
                result.unwrap();
                assert!(!filesystem.stale());
            }

            let mut disk = filesystem.into_device();
            disk.sectors = disk.stable;
            disk.fail_after = None;
            disk.operations = 0;
            let mut recovered = mount_rwfs(disk).unwrap();
            match recovered.lookup(recovered.root_node(), "old", root) {
                Ok(node) => {
                    let mut contents = [0; 8];
                    assert_eq!(recovered.read_file(node, root, 0, &mut contents), Ok(8));
                    assert_eq!(&contents, b"retained");
                }
                Err(CheckpointError::NotFound) => {}
                Err(error) => panic!("unexpected recovery error at cut {cut_after}: {error:?}"),
            }
        }
    }

    #[test]
    fn enumerates_directory_entries_with_access_checks() {
        let root = Credentials {
            uid: 0,
            primary_gid: 0,
        };
        let user = Credentials {
            uid: 1000,
            primary_gid: 1000,
        };
        let mut filesystem = format_rwfs(empty_disk()).unwrap();
        filesystem
            .create_file(filesystem.root_node(), "note", root, 0o022, b"data")
            .unwrap();
        filesystem
            .create_directory(filesystem.root_node(), "docs", root, 0o022)
            .unwrap();
        filesystem
            .set_mode(filesystem.root_node(), root, FileMode::new(0o700).unwrap())
            .unwrap();
        let first = filesystem
            .directory_entry(filesystem.root_node(), 0, root)
            .unwrap()
            .unwrap();
        assert_eq!(&first.name[..first.name_len], b"note");
        assert_eq!(first.metadata.kind, RwfsNodeKind::File);
        let second = filesystem
            .directory_entry(filesystem.root_node(), 1, root)
            .unwrap()
            .unwrap();
        assert_eq!(&second.name[..second.name_len], b"docs");
        assert_eq!(second.metadata.kind, RwfsNodeKind::Directory);
        assert_eq!(
            filesystem.directory_entry(filesystem.root_node(), 2, root),
            Ok(None)
        );
        assert_eq!(
            filesystem.directory_entry(filesystem.root_node(), 0, user),
            Err(CheckpointError::PermissionDenied)
        );
    }

    #[test]
    fn formats_replaces_reads_and_remounts_permissioned_files() {
        let root_credentials = Credentials {
            uid: 0,
            primary_gid: 0,
        };
        let user_credentials = Credentials {
            uid: 1000,
            primary_gid: 1000,
        };
        let mut filesystem = format_rwfs(empty_disk()).unwrap();
        let etc = filesystem
            .create_directory(filesystem.root_node(), "etc", root_credentials, 0o022)
            .unwrap();
        let shadow = filesystem
            .create_file(
                etc,
                "shadow",
                root_credentials,
                0o077,
                b"old credential data",
            )
            .unwrap();
        let before = filesystem.metadata(shadow).unwrap();
        assert_eq!(before.identity.owner_uid, 0);
        assert_eq!(before.identity.mode.bits(), 0o600);
        assert_eq!(
            filesystem.read_file(shadow, user_credentials, 0, &mut [0; 8]),
            Err(CheckpointError::PermissionDenied)
        );

        filesystem
            .replace_file(shadow, root_credentials, b"new credential data")
            .unwrap();
        let mut disk = filesystem.into_device();
        disk.sectors = disk.stable;
        let mut filesystem = mount_rwfs(disk).unwrap();
        let etc = filesystem
            .lookup(filesystem.root_node(), "etc", root_credentials)
            .unwrap();
        let shadow = filesystem.lookup(etc, "shadow", root_credentials).unwrap();
        let persisted = filesystem.metadata(shadow).unwrap();
        assert_eq!(persisted.identity.owner_uid, 0);
        assert_eq!(persisted.identity.mode.bits(), 0o600);
        assert_eq!(
            filesystem.read_file(shadow, user_credentials, 0, &mut [0; 8]),
            Err(CheckpointError::PermissionDenied)
        );
        let mut contents = [0; 32];
        let read = filesystem
            .read_file(shadow, root_credentials, 0, &mut contents)
            .unwrap();
        assert_eq!(&contents[..read], b"new credential data");
        assert_eq!(filesystem.generation(), 4);
    }

    #[test]
    fn resolve_path_handles_absolute_relative_dot_and_errors() {
        let root = Credentials {
            uid: 0,
            primary_gid: 0,
        };
        let alice = Credentials {
            uid: 1000,
            primary_gid: 1000,
        };
        let mut filesystem = format_rwfs(empty_disk()).unwrap();
        let root_node = filesystem.root_node();
        let etc = filesystem
            .create_directory(root_node, "etc", root, 0o022)
            .unwrap();
        let shadow = filesystem
            .create_file(etc, "shadow", root, 0o077, b"")
            .unwrap();
        let home = filesystem
            .create_directory(root_node, "home", root, 0o022)
            .unwrap();
        let note = filesystem
            .create_file(home, "note", root, 0o022, b"")
            .unwrap();
        let private = filesystem
            .create_directory(root_node, "private", root, 0o077)
            .unwrap();
        let hidden = filesystem
            .create_file(private, "hidden", root, 0o077, b"")
            .unwrap();

        assert_eq!(filesystem.resolve_path("/", "/", root), Ok(root_node));
        assert_eq!(
            filesystem.resolve_path("/", "/etc/shadow", root),
            Ok(shadow)
        );
        assert_eq!(filesystem.resolve_path("/home", "note", root), Ok(note));
        assert_eq!(
            filesystem.resolve_path("/home", "../etc/./shadow", root),
            Ok(shadow)
        );
        assert_eq!(
            filesystem.resolve_path("/home", "/etc/../home/note", root),
            Ok(note)
        );
        assert_eq!(filesystem.resolve_path("/", "..", root), Ok(root_node));
        assert_eq!(filesystem.resolve_path("/", "/etc/", root), Ok(etc));
        assert_eq!(
            filesystem.resolve_path("/", "/etc/shadow/", root),
            Err(CheckpointError::NotDirectory)
        );
        assert_eq!(
            filesystem.resolve_path("/", "/etc/shadow/child", root),
            Err(CheckpointError::NotDirectory)
        );
        assert_eq!(
            filesystem.resolve_path("/", "/missing", root),
            Err(CheckpointError::NotFound)
        );
        assert_eq!(
            filesystem.resolve_path("/", "", root),
            Err(CheckpointError::InvalidName)
        );
        assert_eq!(
            filesystem.resolve_path("relative", "shadow", root),
            Err(CheckpointError::InvalidName)
        );
        // Execute permission on traversed directories is enforced.
        assert_eq!(
            filesystem.resolve_path("/", "/private/hidden", alice),
            Err(CheckpointError::PermissionDenied)
        );
        assert_eq!(
            filesystem.resolve_path("/", "/private/hidden", root),
            Ok(hidden)
        );
    }

    #[test]
    fn resolve_parent_splits_final_component_for_creates() {
        let root = Credentials {
            uid: 0,
            primary_gid: 0,
        };
        let mut filesystem = format_rwfs(empty_disk()).unwrap();
        let root_node = filesystem.root_node();
        let etc = filesystem
            .create_directory(root_node, "etc", root, 0o022)
            .unwrap();
        let home = filesystem
            .create_directory(root_node, "home", root, 0o022)
            .unwrap();

        assert_eq!(
            filesystem.resolve_parent("/", "/etc/shadow", root),
            Ok((etc, "shadow"))
        );
        assert_eq!(
            filesystem.resolve_parent("/", "/newfile", root),
            Ok((root_node, "newfile"))
        );
        assert_eq!(
            filesystem.resolve_parent("/home", "newfile", root),
            Ok((home, "newfile"))
        );
        assert_eq!(
            filesystem.resolve_parent("/home", "../etc/shadow", root),
            Ok((etc, "shadow"))
        );
        for invalid in ["", "/", "/etc/", ".", "..", "/etc/.", "/etc/.."] {
            assert_eq!(
                filesystem.resolve_parent("/", invalid, root),
                Err(CheckpointError::InvalidName),
                "path {invalid:?} must be rejected"
            );
        }
        assert_eq!(
            filesystem.resolve_parent("/", "/missing/file", root),
            Err(CheckpointError::NotFound)
        );
    }

    #[test]
    fn rwfs_sticky_mutations_enforce_owners_and_persist_without_reusing_nodes() {
        let root = Credentials {
            uid: 0,
            primary_gid: 0,
        };
        let alice = Credentials {
            uid: 1000,
            primary_gid: 1000,
        };
        let bob = Credentials {
            uid: 2000,
            primary_gid: 2000,
        };
        let mallory = Credentials {
            uid: 3000,
            primary_gid: 3000,
        };
        let mut filesystem = format_rwfs(empty_disk()).unwrap();
        let tmp = filesystem
            .create_directory(filesystem.root_node(), "tmp", root, 0)
            .unwrap();
        filesystem
            .set_mode(tmp, root, FileMode::new(0o1777).unwrap())
            .unwrap();
        let alice_file = filesystem.create_file(tmp, "alice", alice, 0, b"").unwrap();
        let bob_file = filesystem.create_file(tmp, "bob", bob, 0, b"").unwrap();

        assert_eq!(
            filesystem.remove(bob_file, mallory),
            Err(CheckpointError::PermissionDenied)
        );
        assert_eq!(
            filesystem.rename(bob_file, tmp, "stolen", mallory),
            Err(CheckpointError::PermissionDenied)
        );
        assert_eq!(
            filesystem.set_mode(tmp, bob, FileMode::new(0o700).unwrap()),
            Err(CheckpointError::PermissionDenied)
        );
        assert_eq!(
            filesystem.set_mode(bob_file, bob, FileMode::new(0o1000).unwrap()),
            Err(CheckpointError::InvalidMode)
        );

        filesystem.rename(bob_file, tmp, "renamed", bob).unwrap();
        assert_eq!(
            filesystem.lookup(tmp, "bob", root),
            Err(CheckpointError::NotFound)
        );
        assert_eq!(filesystem.lookup(tmp, "renamed", root), Ok(bob_file));
        assert_eq!(
            filesystem.remove(alice_file, bob),
            Err(CheckpointError::PermissionDenied)
        );
        filesystem.remove(alice_file, alice).unwrap();
        assert_eq!(
            filesystem.metadata(alice_file),
            Err(CheckpointError::NotFound)
        );

        let disk = filesystem.into_device();
        let mut filesystem = mount_rwfs(disk).unwrap();
        let tmp = filesystem
            .lookup(filesystem.root_node(), "tmp", root)
            .unwrap();
        assert_eq!(
            filesystem.metadata(tmp).unwrap().identity.mode.bits(),
            0o1777
        );
        let renamed = filesystem.lookup(tmp, "renamed", mallory).unwrap();
        assert_eq!(
            filesystem.metadata(renamed).unwrap().identity.owner_uid,
            bob.uid
        );
        assert_eq!(filesystem.remove(renamed, root), Ok(()));
        assert_eq!(
            filesystem.remove(renamed, bob),
            Err(CheckpointError::NotFound)
        );
        let replacement = filesystem
            .create_file(tmp, "renamed", bob, 0, b"new")
            .unwrap();
        assert_ne!(replacement, renamed);
        assert_eq!(filesystem.metadata(renamed), Err(CheckpointError::NotFound));
        assert_eq!(filesystem.lookup(tmp, "renamed", root), Ok(replacement));
    }

    #[test]
    fn rwfs_mutations_require_directory_access_and_sticky_directory_owner_can_remove() {
        let root = Credentials {
            uid: 0,
            primary_gid: 0,
        };
        let alice = Credentials {
            uid: 1000,
            primary_gid: 1000,
        };
        let bob = Credentials {
            uid: 2000,
            primary_gid: 2000,
        };
        let mut filesystem = format_rwfs(empty_disk()).unwrap();
        let root_directory = filesystem.root_node();
        filesystem
            .set_mode(root_directory, root, FileMode::new(0o777).unwrap())
            .unwrap();
        let public = filesystem
            .create_directory(root_directory, "public", alice, 0)
            .unwrap();
        filesystem
            .set_mode(root_directory, root, FileMode::new(0o755).unwrap())
            .unwrap();
        filesystem
            .set_mode(public, alice, FileMode::new(0o1777).unwrap())
            .unwrap();
        let bob_file = filesystem
            .create_file(public, "bob-file", bob, 0, b"")
            .unwrap();
        let executable = filesystem
            .create_file(public, "tool", alice, 0, b"")
            .unwrap();
        filesystem
            .set_mode(executable, alice, FileMode::new(0o750).unwrap())
            .unwrap();
        assert_eq!(
            filesystem.check_access(executable, alice, Access::Execute),
            Ok(())
        );
        assert_eq!(
            filesystem.check_access(
                executable,
                Credentials {
                    uid: 3000,
                    primary_gid: alice.primary_gid,
                },
                Access::Execute,
            ),
            Ok(())
        );
        assert_eq!(
            filesystem.check_access(executable, bob, Access::Execute),
            Err(CheckpointError::PermissionDenied)
        );
        filesystem.remove(bob_file, alice).unwrap();
        assert_eq!(
            filesystem.metadata(bob_file),
            Err(CheckpointError::NotFound)
        );

        let protected = filesystem
            .create_directory(root_directory, "protected", root, 0o022)
            .unwrap();
        let protected_file = filesystem
            .create_file(protected, "file", root, 0o077, b"")
            .unwrap();
        assert_eq!(
            filesystem.remove(protected_file, bob),
            Err(CheckpointError::PermissionDenied)
        );
        assert_eq!(
            filesystem.rename(protected_file, public, "moved", bob),
            Err(CheckpointError::PermissionDenied)
        );
    }

    #[test]
    fn append_extends_the_frontier_extent_and_reports_noncontiguous_otherwise() {
        let root = Credentials {
            uid: 0,
            primary_gid: 0,
        };
        let bob = Credentials {
            uid: 1000,
            primary_gid: 1000,
        };
        let mut filesystem = format_rwfs(empty_disk()).unwrap();
        let root_node = filesystem.root_node();
        // World-writable scratch directory so bob can create files.
        let scratch = filesystem
            .create_directory(root_node, "tmp", root, 0)
            .unwrap();
        let read_back = |filesystem: &mut Rwfs<MemoryDisk>| {
            let node = filesystem.lookup(scratch, "data", root).unwrap();
            let mut contents = [0u8; 600];
            let read = filesystem.read_file(node, root, 0, &mut contents).unwrap();
            contents[..read].to_vec()
        };
        // Empty file: first append allocates at the frontier.
        let node = filesystem
            .create_file(scratch, "data", bob, 0, b"")
            .unwrap();
        filesystem.append_file_data(node, bob, b"abc").unwrap();
        assert_eq!(read_back(&mut filesystem), b"abc");
        // Partial-sector append merges into the tail sector.
        filesystem.append_file_data(node, bob, b"defgh").unwrap();
        assert_eq!(read_back(&mut filesystem), b"abcdefgh");
        // Permission: another user cannot append (file tightened to 0600).
        filesystem
            .set_mode(node, bob, FileMode::new(0o600).unwrap())
            .unwrap();
        let mallory = Credentials {
            uid: 1001,
            primary_gid: 1001,
        };
        assert_eq!(
            filesystem.append_file_data(node, mallory, b"x"),
            Err(CheckpointError::PermissionDenied)
        );
        // Directories cannot be appended to.
        assert_eq!(
            filesystem.append_file_data(root_node, bob, b"x"),
            Err(CheckpointError::IsDirectory)
        );
        // Once another file allocates past this extent, appends report
        // non-contiguous (the caller falls back to whole replacement)
        // and the file is unchanged.
        let _other = filesystem
            .create_file(scratch, "other", bob, 0, b"z")
            .unwrap();
        assert_eq!(
            filesystem.append_file_data(node, bob, b"!"),
            Err(CheckpointError::ExtentNotContiguous)
        );
        assert_eq!(read_back(&mut filesystem), b"abcdefgh");
        // The frontier file itself still appends in place.
        let other_node = filesystem.lookup(scratch, "other", root).unwrap();
        filesystem.append_file_data(other_node, bob, b"w").unwrap();
        let mut contents = [0u8; 8];
        let read = filesystem
            .read_file(other_node, root, 0, &mut contents)
            .unwrap();
        assert_eq!(&contents[..read], b"zw");
        // Everything survives a remount.
        let mut recovered = mount_rwfs(filesystem.into_device()).unwrap();
        let scratch = recovered.lookup(root_node, "tmp", root).unwrap();
        let node = recovered.lookup(scratch, "data", root).unwrap();
        let mut contents = [0u8; 600];
        let read = recovered.read_file(node, root, 0, &mut contents).unwrap();
        assert_eq!(read, 8);
        assert_eq!(&contents[..read], b"abcdefgh");
    }

    #[test]
    fn append_crosses_sector_boundaries_and_persists() {
        let bob = Credentials {
            uid: 0,
            primary_gid: 0,
        };
        let mut filesystem = format_rwfs(empty_disk()).unwrap();
        let root_node = filesystem.root_node();
        let node = filesystem
            .create_file(root_node, "data", bob, 0, &[b'x'; 510])
            .unwrap();
        // Cross the 512-byte sector boundary with the appended tail.
        filesystem.append_file_data(node, bob, b"YZ").unwrap();
        let mut contents = [0u8; 600];
        let read = filesystem.read_file(node, bob, 0, &mut contents).unwrap();
        assert_eq!(read, 512);
        assert_eq!(&contents[510..512], b"YZ");
        // The rewritten tail sector merges with the preserved prefix.
        filesystem.append_file_data(node, bob, b"34").unwrap();
        let read = filesystem.read_file(node, bob, 0, &mut contents).unwrap();
        assert_eq!(read, 514);
        assert_eq!(&contents[510..514], b"YZ34");
        assert!(contents[..510].iter().all(|byte| *byte == b'x'));
        // Remount persistence of the boundary-crossed content.
        let mut recovered = mount_rwfs(filesystem.into_device()).unwrap();
        let node = recovered.lookup(root_node, "data", bob).unwrap();
        let read = recovered.read_file(node, bob, 0, &mut contents).unwrap();
        assert_eq!(read, 514);
        assert_eq!(&contents[510..514], b"YZ34");
    }

    #[test]
    fn rwfs_removal_requires_empty_directories_and_rename_prevents_cycles() {
        let root = Credentials {
            uid: 0,
            primary_gid: 0,
        };
        let mut filesystem = format_rwfs(empty_disk()).unwrap();
        let parent = filesystem
            .create_directory(filesystem.root_node(), "parent", root, 0o022)
            .unwrap();
        let child = filesystem
            .create_directory(parent, "child", root, 0o022)
            .unwrap();
        let file = filesystem
            .create_file(child, "file", root, 0o077, b"x")
            .unwrap();

        assert_eq!(
            filesystem.remove(filesystem.root_node(), root),
            Err(CheckpointError::IsRoot)
        );
        assert_eq!(
            filesystem.rename(filesystem.root_node(), parent, "root", root),
            Err(CheckpointError::IsRoot)
        );
        assert_eq!(
            filesystem.remove(child, root),
            Err(CheckpointError::DirectoryNotEmpty)
        );
        assert_eq!(
            filesystem.rename(parent, child, "parent", root),
            Err(CheckpointError::RenameCycle)
        );
        assert_eq!(
            filesystem.rename(parent, file, "parent", root),
            Err(CheckpointError::NotDirectory)
        );

        filesystem.remove(file, root).unwrap();
        filesystem.remove(child, root).unwrap();
        filesystem
            .rename(parent, filesystem.root_node(), "moved", root)
            .unwrap();
        assert_eq!(
            filesystem.lookup(filesystem.root_node(), "moved", root),
            Ok(parent)
        );
        assert_eq!(
            filesystem.lookup(parent, "child", root),
            Err(CheckpointError::NotFound)
        );
    }

    #[test]
    fn mount_falls_back_read_only_on_metadata_corruption_and_propagates_io_errors() {
        let old_metadata = b"previous snapshot";
        let new_metadata = b"current snapshot";
        let mut disk = disk_with_metadata(old_metadata);
        encode_root_record(1, 2, new_metadata, &mut disk.sectors[1]).unwrap();
        disk.sectors[RWFS_METADATA_B_LBA as usize][..new_metadata.len()]
            .copy_from_slice(new_metadata);
        disk.sectors[RWFS_METADATA_B_LBA as usize][0] ^= 1;
        disk.stable = disk.sectors;

        let mut output = [0; RWFS_METADATA_MAX_BYTES];
        let recovered = mount_checkpoint(&mut disk, &mut output).unwrap();
        assert_eq!(recovered.generation(), 1);
        assert!(!recovered.writable());
        assert_eq!(&output[..old_metadata.len()], old_metadata);
        assert_eq!(disk.operations, 0);

        let mut corrupt_only_root = disk_with_metadata(new_metadata);
        corrupt_only_root.sectors[RWFS_METADATA_A_LBA as usize][0] ^= 1;
        assert_eq!(
            mount_checkpoint(&mut corrupt_only_root, &mut output),
            Err(CheckpointError::MetadataChecksumMismatch)
        );
        assert_eq!(corrupt_only_root.operations, 0);

        disk.fail_read_at = Some(RWFS_METADATA_B_LBA);
        assert_eq!(
            mount_checkpoint(&mut disk, &mut output),
            Err(CheckpointError::BlockIo(BlockIoError::DeviceFailure))
        );
    }

    #[test]
    fn semantically_invalid_newest_snapshot_falls_back_readonly_to_older() {
        let credentials = Credentials {
            uid: 0,
            primary_gid: 0,
        };
        let mut filesystem = format_rwfs(empty_disk()).unwrap();
        let root = filesystem.root_node();
        let keep = filesystem
            .create_file(root, "keep", credentials, 0o022, b"old")
            .unwrap();
        filesystem.replace_file(keep, credentials, b"new").unwrap();
        let mut disk = filesystem.into_device();
        disk.sectors = disk.stable;

        // Corrupt the newest snapshot semantically (zero inode_count in the
        // header) but keep every checkpoint CRC valid by re-encoding its
        // root record over the corrupted bytes.
        let mut newest_bytes = [0; RWFS_METADATA_MAX_BYTES];
        let newest = mount_checkpoint(&mut disk, &mut newest_bytes).unwrap();
        let len = newest.metadata_len();
        let mut corrupted = newest_bytes[..len].to_vec();
        corrupted[10] = 0;
        corrupted[11] = 0;
        let slot = newest.active.slot;
        let generation = newest.generation();
        let record = record(slot, generation, &corrupted);
        encode_root_record(slot, generation, &corrupted, &mut disk.sectors[slot]).unwrap();
        for (index, chunk) in corrupted.chunks(RWFS_SECTOR_SIZE).enumerate() {
            let sector = &mut disk.sectors[(metadata_lba_for_slot(slot) as usize) + index];
            sector[..chunk.len()].copy_from_slice(chunk);
        }
        disk.stable = disk.sectors;
        // The checkpoint layer alone accepts it: CRCs are all valid now.
        let mut probe = [0; RWFS_METADATA_MAX_BYTES];
        assert!(load_checkpoint_metadata(&mut disk, record, &mut probe).is_ok());

        // mount_rwfs must recover the older snapshot read-only instead of
        // failing the whole mount on decode.
        let mut recovered = mount_rwfs(disk).unwrap();
        assert_eq!(recovered.generation(), generation - 1);
        assert!(!recovered.writable());
        let keep = recovered
            .lookup(recovered.root_node(), "keep", credentials)
            .unwrap();
        let mut contents = [0; 3];
        assert_eq!(
            recovered.read_file(keep, credentials, 0, &mut contents),
            Ok(3)
        );
        assert_eq!(&contents, b"old");
    }

    #[test]
    fn stale_handle_recovers_by_remounting_in_place() {
        let credentials = Credentials {
            uid: 0,
            primary_gid: 0,
        };
        let mut filesystem = format_rwfs(empty_disk()).unwrap();
        let root = filesystem.root_node();
        let note = filesystem
            .create_file(root, "note", credentials, 0o022, b"data")
            .unwrap();
        // Simulate a latched commit error without disturbing the disk.
        filesystem.stale = true;
        assert!(filesystem.stale());
        assert!(!filesystem.writable());
        assert_eq!(
            filesystem.read_file(note, credentials, 0, &mut [0; 4]),
            Err(CheckpointError::StaleCheckpoint)
        );

        filesystem.try_remount().unwrap();
        assert!(!filesystem.stale());
        assert!(filesystem.writable());
        let mut contents = [0; 4];
        assert_eq!(
            filesystem.read_file(note, credentials, 0, &mut contents),
            Ok(4)
        );
        assert_eq!(&contents, b"data");
    }

    #[test]
    fn metadata_commit_recovers_old_or_new_snapshot_at_each_io_boundary() {
        let old_metadata = [0x11; 7];
        let new_metadata = [0x22; 513];
        for cut_after in 0..=7 {
            let mut disk = disk_with_metadata(&old_metadata);
            disk.fail_after = Some(cut_after);
            let mut initial_metadata = [0; RWFS_METADATA_MAX_BYTES];
            let mounted = mount_checkpoint(&mut disk, &mut initial_metadata).unwrap();
            let result = commit_checkpoint(&mut disk, mounted, &new_metadata);
            if cut_after < 7 {
                assert!(result.is_err(), "cut after operation {cut_after}");
            } else {
                assert_eq!(result.unwrap().generation(), 2);
            }

            disk.sectors = disk.stable;
            disk.fail_after = None;
            disk.operations = 0;
            let mut recovered_metadata = [0; RWFS_METADATA_MAX_BYTES];
            let recovered = mount_checkpoint(&mut disk, &mut recovered_metadata).unwrap();
            if cut_after < 7 {
                assert_eq!(recovered.generation(), 1);
                assert_eq!(&recovered_metadata[..old_metadata.len()], &old_metadata);
            } else {
                assert_eq!(recovered.generation(), 2);
                assert_eq!(&recovered_metadata[..new_metadata.len()], &new_metadata);
            }
        }
    }

    #[test]
    fn no_space_is_reported_before_any_checkpoint_write() {
        let mut disk = disk_with_metadata(b"old");
        let mut metadata = [0; RWFS_METADATA_MAX_BYTES];
        let mounted = mount_checkpoint(&mut disk, &mut metadata).unwrap();
        let too_large = [0; RWFS_METADATA_MAX_BYTES + 1];
        assert_eq!(
            commit_checkpoint(&mut disk, mounted, &too_large),
            Err(CheckpointError::NoSpace)
        );
        assert_eq!(disk.operations, 0);
        assert_eq!(disk.sectors, disk.stable);
    }

    #[test]
    fn selects_newest_valid_root_and_disables_writes_on_corruption() {
        let a = record(0, 3, b"old");
        let b = record(1, 4, b"new");
        let newest = select_recovery_root(Ok(Some(a)), Ok(Some(b))).unwrap();
        assert_eq!(newest.active, b);
        assert!(newest.writable);

        let fallback =
            select_recovery_root(Ok(Some(a)), Err(CheckpointError::ChecksumMismatch)).unwrap();
        assert_eq!(fallback.active, a);
        assert!(!fallback.writable);
        assert_eq!(
            select_recovery_root(Ok(None), Ok(None)),
            Err(CheckpointError::Unformatted)
        );
        assert_eq!(
            select_recovery_root(Err(CheckpointError::BadMagic), Ok(None)),
            Err(CheckpointError::CorruptRoots)
        );
    }
}

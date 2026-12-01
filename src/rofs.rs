//! Bounded read-only Rustix filesystem for 512-byte block devices.
//!
//! The mount is immutable after validation. The block device is retained behind
//! a `RefCell` so the shared VFS read interface can issue synchronous reads.

use core::cell::RefCell;

use crate::block::{read_blocks_checked, BlockDevice, BlockIoError};
use crate::vfs::{
    BackendDirectoryEntry, BackendNodeId, EntryKind, FsError, ReadOnlyFilesystem, VfsMetadata,
};

pub const ROFS_MAGIC: [u8; 8] = *b"RUSTIXFS";
pub const ROFS_VERSION: u16 = 1;
pub const ROFS_SECTOR_SIZE: usize = 512;
pub const ROFS_INODE_SIZE: usize = 64;
pub const ROFS_MAX_INODES: usize = 128;
pub const ROFS_MAX_INODE_TABLE_SECTORS: usize = 16;
pub const ROFS_INODE_TABLE_LBA: u64 = 1;

const INODE_TABLE_BYTES: usize = ROFS_MAX_INODE_TABLE_SECTORS * ROFS_SECTOR_SIZE;
const MAX_NAME_BYTES: usize = 32;

/// Why a device could not be mounted as a valid Rustix filesystem.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RofsError {
    BlockIo(BlockIoError),
    InvalidGeometry,
    BadMagic,
    UnsupportedVersion,
    InvalidSectorSize,
    InvalidSuperblock,
    InvalidInodeCount,
    InvalidInodeTable,
    SuperblockChecksum,
    InodeTableChecksum,
    InodeChecksum,
    InvalidInode,
    InvalidName,
    InvalidParent,
    DuplicateName,
    UnreachableInode,
    OverlappingExtents,
    InvalidExtent,
}

#[derive(Clone, Copy)]
struct Inode {
    kind: u8,
    parent: u16,
    name: [u8; MAX_NAME_BYTES],
    name_len: u8,
    data_start_lba: u64,
    size: u64,
    data_blocks: u32,
}

impl Inode {
    const EMPTY: Self = Self {
        kind: 0,
        parent: 0,
        name: [0; MAX_NAME_BYTES],
        name_len: 0,
        data_start_lba: 0,
        size: 0,
        data_blocks: 0,
    };

    fn kind(&self) -> Option<EntryKind> {
        match self.kind {
            1 => Some(EntryKind::Directory),
            2 => Some(EntryKind::File),
            _ => None,
        }
    }

    fn name(&self) -> &str {
        core::str::from_utf8(&self.name[..usize::from(self.name_len)]).unwrap_or("")
    }
}

/// A validated, fixed-capacity read-only filesystem.
///
/// Node IDs are inode indexes and are valid only with this mounted instance.
pub struct Rofs<D> {
    device: RefCell<D>,
    total_sectors: u64,
    inode_count: usize,
    inodes: [Inode; ROFS_MAX_INODES],
}

/// Read, validate, and retain a block device containing a Rustix filesystem.
pub fn mount_checked<D: BlockDevice>(device: D) -> Result<Rofs<D>, RofsError> {
    Rofs::mount_checked(device)
}

impl<D: BlockDevice> Rofs<D> {
    pub fn mount_checked(mut device: D) -> Result<Self, RofsError> {
        let geometry = device.geometry();
        if geometry.block_size() != ROFS_SECTOR_SIZE as u32 {
            return Err(RofsError::InvalidGeometry);
        }

        let mut superblock = [0u8; ROFS_SECTOR_SIZE];
        read_blocks_checked(&mut device, 0, &mut superblock).map_err(RofsError::BlockIo)?;
        if superblock[..8] != ROFS_MAGIC {
            return Err(RofsError::BadMagic);
        }
        if read_u16(&superblock, 8) != ROFS_VERSION {
            return Err(RofsError::UnsupportedVersion);
        }
        if read_u16(&superblock, 10) != ROFS_SECTOR_SIZE as u16 {
            return Err(RofsError::InvalidSectorSize);
        }
        if superblock[12..16].iter().any(|byte| *byte != 0)
            || superblock[48..].iter().any(|byte| *byte != 0)
        {
            return Err(RofsError::InvalidSuperblock);
        }
        if crc32(&superblock[..44]) != read_u32(&superblock, 44) {
            return Err(RofsError::SuperblockChecksum);
        }

        let total_sectors = read_u64(&superblock, 16);
        let table_lba = read_u64(&superblock, 24);
        let inode_count = read_u32(&superblock, 32) as usize;
        let inode_size = read_u32(&superblock, 36) as usize;
        if !(1..=ROFS_MAX_INODES).contains(&inode_count) {
            return Err(RofsError::InvalidInodeCount);
        }
        if table_lba != ROFS_INODE_TABLE_LBA || inode_size != ROFS_INODE_SIZE {
            return Err(RofsError::InvalidInodeTable);
        }

        let used_table_bytes = inode_count
            .checked_mul(ROFS_INODE_SIZE)
            .ok_or(RofsError::InvalidInodeTable)?;
        let table_sectors = used_table_bytes
            .checked_add(ROFS_SECTOR_SIZE - 1)
            .ok_or(RofsError::InvalidInodeTable)?
            / ROFS_SECTOR_SIZE;
        if table_sectors == 0 || table_sectors > ROFS_MAX_INODE_TABLE_SECTORS {
            return Err(RofsError::InvalidInodeTable);
        }
        let metadata_end = table_lba
            .checked_add(table_sectors as u64)
            .ok_or(RofsError::InvalidInodeTable)?;
        if total_sectors < metadata_end || total_sectors > geometry.block_count() {
            return Err(RofsError::InvalidInodeTable);
        }

        let mut table = [0u8; INODE_TABLE_BYTES];
        for sector in 0..table_sectors {
            let start = sector * ROFS_SECTOR_SIZE;
            let end = start + ROFS_SECTOR_SIZE;
            read_blocks_checked(
                &mut device,
                table_lba + sector as u64,
                &mut table[start..end],
            )
            .map_err(RofsError::BlockIo)?;
        }
        if crc32(&table[..used_table_bytes]) != read_u32(&superblock, 40) {
            return Err(RofsError::InodeTableChecksum);
        }

        let mut inodes = [Inode::EMPTY; ROFS_MAX_INODES];
        for (index, inode) in inodes.iter_mut().enumerate().take(inode_count) {
            let start = index * ROFS_INODE_SIZE;
            let bytes = &table[start..start + ROFS_INODE_SIZE];
            if crc32(&bytes[..60]) != read_u32(bytes, 60) {
                return Err(RofsError::InodeChecksum);
            }
            *inode = decode_inode(bytes)?;
        }

        validate_inodes(&inodes, inode_count, total_sectors, metadata_end)?;
        Ok(Self {
            device: RefCell::new(device),
            total_sectors,
            inode_count,
            inodes,
        })
    }

    pub const fn total_sectors(&self) -> u64 {
        self.total_sectors
    }

    /// Consume the mounted filesystem and return its block device.
    pub fn into_device(self) -> D {
        self.device.into_inner()
    }

    fn inode(&self, node: BackendNodeId) -> Result<&Inode, FsError> {
        let index = usize::try_from(node).map_err(|_| FsError::NotFound)?;
        if index >= self.inode_count || self.inodes[index].kind == 0 {
            return Err(FsError::NotFound);
        }
        Ok(&self.inodes[index])
    }

    fn read_file_at(
        &self,
        inode: &Inode,
        offset: usize,
        destination: &mut [u8],
    ) -> Result<usize, FsError> {
        let file_size = usize::try_from(inode.size).map_err(|_| FsError::InvalidBackendResponse)?;
        if offset >= file_size || destination.is_empty() {
            return Ok(0);
        }
        let count = destination.len().min(file_size - offset);
        let mut device = self
            .device
            .try_borrow_mut()
            .map_err(|_| FsError::InvalidBackendResponse)?;
        let mut sector = [0u8; ROFS_SECTOR_SIZE];
        let mut copied = 0usize;

        while copied < count {
            let file_offset = offset.checked_add(copied).ok_or(FsError::OffsetOverflow)?;
            let sector_index = (file_offset / ROFS_SECTOR_SIZE) as u64;
            let in_sector = file_offset % ROFS_SECTOR_SIZE;
            let lba = inode
                .data_start_lba
                .checked_add(sector_index)
                .ok_or(FsError::InvalidBackendResponse)?;
            if lba >= self.total_sectors {
                return Err(FsError::InvalidBackendResponse);
            }
            read_blocks_checked(&mut *device, lba, &mut sector).map_err(|_| FsError::Io)?;
            let chunk = (ROFS_SECTOR_SIZE - in_sector).min(count - copied);
            destination[copied..copied + chunk]
                .copy_from_slice(&sector[in_sector..in_sector + chunk]);
            copied += chunk;
        }
        Ok(copied)
    }
}

impl<D: BlockDevice> ReadOnlyFilesystem for Rofs<D> {
    fn root_node(&self) -> BackendNodeId {
        0
    }

    fn lookup(&self, directory: BackendNodeId, name: &str) -> Result<BackendNodeId, FsError> {
        let directory_index = usize::try_from(directory).map_err(|_| FsError::NotFound)?;
        let parent = self.inode(directory)?;
        if parent.kind != 1 {
            return Err(FsError::NotDirectory);
        }
        if !valid_component(name.as_bytes()) {
            return Err(FsError::InvalidName);
        }
        for (index, inode) in self.inodes.iter().enumerate().take(self.inode_count) {
            if inode.kind != 0
                && usize::from(inode.parent) == directory_index
                && inode.name() == name
            {
                return Ok(index as BackendNodeId);
            }
        }
        Err(FsError::NotFound)
    }

    fn metadata(&self, node: BackendNodeId) -> Result<VfsMetadata, FsError> {
        let inode = self.inode(node)?;
        let kind = inode.kind().ok_or(FsError::InvalidBackendResponse)?;
        let size = usize::try_from(inode.size).map_err(|_| FsError::InvalidBackendResponse)?;
        Ok(VfsMetadata { kind, size })
    }

    fn read_at(
        &self,
        node: BackendNodeId,
        offset: usize,
        destination: &mut [u8],
    ) -> Result<usize, FsError> {
        let inode = self.inode(node)?;
        if inode.kind == 1 {
            return Err(FsError::IsDirectory);
        }
        self.read_file_at(inode, offset, destination)
    }

    fn read_dir(
        &self,
        directory: BackendNodeId,
        first_entry: usize,
        destination: &mut [BackendDirectoryEntry],
    ) -> Result<usize, FsError> {
        let directory_index = usize::try_from(directory).map_err(|_| FsError::NotFound)?;
        if self.inode(directory)?.kind != 1 {
            return Err(FsError::NotDirectory);
        }
        if destination.is_empty() {
            return Ok(0);
        }

        let mut ordinal = 0usize;
        let mut written = 0usize;
        for (index, inode) in self.inodes.iter().enumerate().take(self.inode_count) {
            if index == 0 || inode.kind == 0 || usize::from(inode.parent) != directory_index {
                continue;
            }
            if ordinal >= first_entry {
                let kind = inode.kind().ok_or(FsError::InvalidBackendResponse)?;
                let size =
                    usize::try_from(inode.size).map_err(|_| FsError::InvalidBackendResponse)?;
                destination[written] =
                    BackendDirectoryEntry::new(index as BackendNodeId, kind, size, inode.name())?;
                written += 1;
                if written == destination.len() {
                    break;
                }
            }
            ordinal += 1;
        }
        Ok(written)
    }
}

fn decode_inode(bytes: &[u8]) -> Result<Inode, RofsError> {
    let kind = bytes[0];
    let name_len = bytes[1];
    let mut name = [0u8; MAX_NAME_BYTES];
    name.copy_from_slice(&bytes[4..36]);

    if bytes[56..60].iter().any(|byte| *byte != 0) {
        return Err(RofsError::InvalidInode);
    }
    if usize::from(name_len) > MAX_NAME_BYTES
        || name[usize::from(name_len)..].iter().any(|byte| *byte != 0)
    {
        return Err(RofsError::InvalidName);
    }

    Ok(Inode {
        kind,
        parent: read_u16(bytes, 2),
        name,
        name_len,
        data_start_lba: read_u64(bytes, 36),
        size: read_u64(bytes, 44),
        data_blocks: read_u32(bytes, 52),
    })
}

fn validate_inodes(
    inodes: &[Inode; ROFS_MAX_INODES],
    inode_count: usize,
    total_sectors: u64,
    metadata_end: u64,
) -> Result<(), RofsError> {
    let root = inodes[0];
    if root.kind != 1
        || root.parent != 0
        || root.name() != "/"
        || root.data_start_lba != 0
        || root.size != 0
        || root.data_blocks != 0
    {
        return Err(RofsError::InvalidInode);
    }

    for (index, inode) in inodes.iter().enumerate().take(inode_count) {
        match inode.kind {
            0 => {
                if index == 0
                    || inode.parent != 0
                    || inode.name_len != 0
                    || inode.name.iter().any(|byte| *byte != 0)
                    || inode.data_start_lba != 0
                    || inode.size != 0
                    || inode.data_blocks != 0
                {
                    return Err(RofsError::InvalidInode);
                }
            }
            1 | 2 => {
                if index != 0 {
                    let parent = usize::from(inode.parent);
                    if parent >= inode_count || parent == index || inodes[parent].kind != 1 {
                        return Err(RofsError::InvalidParent);
                    }
                    if !valid_component(&inode.name[..usize::from(inode.name_len)]) {
                        return Err(RofsError::InvalidName);
                    }
                }
                if inode.kind == 1 {
                    if inode.data_start_lba != 0 || inode.size != 0 || inode.data_blocks != 0 {
                        return Err(RofsError::InvalidInode);
                    }
                } else if inode.size == 0 {
                    if inode.data_start_lba != 0 || inode.data_blocks != 0 {
                        return Err(RofsError::InvalidExtent);
                    }
                } else {
                    if inode.data_blocks == 0 || inode.data_start_lba < metadata_end {
                        return Err(RofsError::InvalidExtent);
                    }
                    let extent_end = inode
                        .data_start_lba
                        .checked_add(u64::from(inode.data_blocks))
                        .ok_or(RofsError::InvalidExtent)?;
                    let extent_bytes = u64::from(inode.data_blocks)
                        .checked_mul(ROFS_SECTOR_SIZE as u64)
                        .ok_or(RofsError::InvalidExtent)?;
                    if extent_end > total_sectors || inode.size > extent_bytes {
                        return Err(RofsError::InvalidExtent);
                    }
                }
            }
            _ => return Err(RofsError::InvalidInode),
        }
    }

    for index in 1..inode_count {
        let inode = inodes[index];
        if inode.kind == 0 {
            continue;
        }
        for sibling in inodes.iter().take(index) {
            if sibling.kind != 0
                && sibling.parent == inode.parent
                && sibling.name_len == inode.name_len
                && sibling.name[..usize::from(inode.name_len)]
                    == inode.name[..usize::from(inode.name_len)]
            {
                return Err(RofsError::DuplicateName);
            }
            if inode.kind == 2 && sibling.kind == 2 && inode.data_blocks != 0 {
                let inode_end = inode
                    .data_start_lba
                    .checked_add(u64::from(inode.data_blocks))
                    .ok_or(RofsError::InvalidExtent)?;
                let sibling_end = sibling
                    .data_start_lba
                    .checked_add(u64::from(sibling.data_blocks))
                    .ok_or(RofsError::InvalidExtent)?;
                if sibling.data_blocks != 0
                    && inode.data_start_lba < sibling_end
                    && sibling.data_start_lba < inode_end
                {
                    return Err(RofsError::OverlappingExtents);
                }
            }
        }

        let mut cursor = index;
        let mut steps = 0usize;
        while cursor != 0 {
            if steps >= inode_count {
                return Err(RofsError::UnreachableInode);
            }
            let parent = usize::from(inodes[cursor].parent);
            if parent >= inode_count || inodes[parent].kind != 1 {
                return Err(RofsError::InvalidParent);
            }
            cursor = parent;
            steps += 1;
        }
    }
    Ok(())
}

fn valid_component(bytes: &[u8]) -> bool {
    if bytes.is_empty()
        || bytes.len() > MAX_NAME_BYTES
        || bytes.contains(&b'/')
        || bytes.contains(&0)
    {
        return false;
    }
    if bytes == b"." || bytes == b".." {
        return false;
    }
    core::str::from_utf8(bytes).is_ok()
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
    let mut crc = !0u32;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            let mask = 0u32.wrapping_sub(crc & 1);
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::block::BlockGeometry;

    const TEST_SECTORS: usize = 8;
    const TEST_BYTES: usize = TEST_SECTORS * ROFS_SECTOR_SIZE;

    struct FakeBlockDevice {
        bytes: [u8; TEST_BYTES],
        failure: Option<BlockIoError>,
        block_count: u64,
    }

    impl BlockDevice for FakeBlockDevice {
        fn geometry(&self) -> BlockGeometry {
            BlockGeometry::new(512, self.block_count, 512).unwrap()
        }

        unsafe fn read_blocks_unchecked(
            &mut self,
            lba: u64,
            output: &mut [u8],
        ) -> Result<(), BlockIoError> {
            if let Some(error) = self.failure {
                return Err(error);
            }
            let start = usize::try_from(lba).unwrap() * ROFS_SECTOR_SIZE;
            output.copy_from_slice(&self.bytes[start..start + output.len()]);
            Ok(())
        }
    }

    fn build_image() -> FakeBlockDevice {
        let mut device = FakeBlockDevice {
            bytes: [0; TEST_BYTES],
            failure: None,
            block_count: TEST_SECTORS as u64,
        };
        write_inode(&mut device.bytes, 0, 1, 0, b"/", 0, 0, 0);
        write_inode(&mut device.bytes, 1, 1, 0, b"docs", 0, 0, 0);
        write_inode(&mut device.bytes, 2, 2, 1, b"note", 2, 600, 2);
        write_inode(&mut device.bytes, 3, 0, 0, b"", 0, 0, 0);
        device.bytes[2 * ROFS_SECTOR_SIZE..3 * ROFS_SECTOR_SIZE].fill(b'a');
        device.bytes[3 * ROFS_SECTOR_SIZE..4 * ROFS_SECTOR_SIZE].fill(b'b');
        refresh_checksums(&mut device.bytes, 4);
        device
    }

    #[allow(clippy::too_many_arguments)]
    fn write_inode(
        image: &mut [u8; TEST_BYTES],
        index: usize,
        kind: u8,
        parent: u16,
        name: &[u8],
        data_start_lba: u64,
        size: u64,
        data_blocks: u32,
    ) {
        let start = ROFS_SECTOR_SIZE + index * ROFS_INODE_SIZE;
        let inode = &mut image[start..start + ROFS_INODE_SIZE];
        inode.fill(0);
        inode[0] = kind;
        inode[1] = name.len() as u8;
        inode[2..4].copy_from_slice(&parent.to_le_bytes());
        inode[4..4 + name.len()].copy_from_slice(name);
        inode[36..44].copy_from_slice(&data_start_lba.to_le_bytes());
        inode[44..52].copy_from_slice(&size.to_le_bytes());
        inode[52..56].copy_from_slice(&data_blocks.to_le_bytes());
        let checksum = crc32(&inode[..60]);
        inode[60..64].copy_from_slice(&checksum.to_le_bytes());
    }

    fn refresh_checksums(image: &mut [u8; TEST_BYTES], inode_count: usize) {
        for index in 0..inode_count {
            let start = ROFS_SECTOR_SIZE + index * ROFS_INODE_SIZE;
            let checksum = crc32(&image[start..start + 60]);
            image[start + 60..start + 64].copy_from_slice(&checksum.to_le_bytes());
        }
        let table_bytes = inode_count * ROFS_INODE_SIZE;
        let table_checksum = crc32(&image[ROFS_SECTOR_SIZE..ROFS_SECTOR_SIZE + table_bytes]);
        let superblock = &mut image[..ROFS_SECTOR_SIZE];
        superblock.fill(0);
        superblock[..8].copy_from_slice(&ROFS_MAGIC);
        superblock[8..10].copy_from_slice(&ROFS_VERSION.to_le_bytes());
        superblock[10..12].copy_from_slice(&(ROFS_SECTOR_SIZE as u16).to_le_bytes());
        superblock[16..24].copy_from_slice(&(TEST_SECTORS as u64).to_le_bytes());
        superblock[24..32].copy_from_slice(&ROFS_INODE_TABLE_LBA.to_le_bytes());
        superblock[32..36].copy_from_slice(&(inode_count as u32).to_le_bytes());
        superblock[36..40].copy_from_slice(&(ROFS_INODE_SIZE as u32).to_le_bytes());
        superblock[40..44].copy_from_slice(&table_checksum.to_le_bytes());
        let super_checksum = crc32(&superblock[..44]);
        superblock[44..48].copy_from_slice(&super_checksum.to_le_bytes());
    }

    fn remount_error(device: FakeBlockDevice) -> RofsError {
        Rofs::mount_checked(device).err().unwrap()
    }

    #[test]
    fn mounts_lookup_metadata_and_enumerates_by_parent() {
        let fs = mount_checked(build_image()).unwrap();
        assert_eq!(fs.total_sectors(), TEST_SECTORS as u64);
        let docs = fs.lookup(fs.root_node(), "docs").unwrap();
        let note = fs.lookup(docs, "note").unwrap();
        assert_eq!(fs.lookup(fs.root_node(), "missing"), Err(FsError::NotFound));
        assert_eq!(
            fs.metadata(note),
            Ok(VfsMetadata {
                kind: EntryKind::File,
                size: 600,
            })
        );

        let mut entries = [BackendDirectoryEntry::EMPTY; 2];
        assert_eq!(fs.read_dir(fs.root_node(), 0, &mut entries), Ok(1));
        assert_eq!(entries[0].name(), "docs");
        assert_eq!(fs.read_dir(docs, 0, &mut entries), Ok(1));
        assert_eq!(entries[0].name(), "note");
        assert_eq!(fs.read_dir(docs, 1, &mut entries), Ok(0));
        assert_eq!(
            fs.read_dir(note, 0, &mut entries),
            Err(FsError::NotDirectory)
        );
        assert_eq!(fs.read_at(docs, 0, &mut [0; 1]), Err(FsError::IsDirectory));
    }

    #[test]
    fn reads_unaligned_offsets_across_sectors_and_stops_at_eof() {
        let fs = mount_checked(build_image()).unwrap();
        let note = fs.lookup(1, "note").unwrap();
        let mut output = [0u8; 8];
        assert_eq!(fs.read_at(note, 510, &mut output), Ok(8));
        assert_eq!(&output[..2], b"aa");
        assert_eq!(&output[2..], b"bbbbbb");
        assert_eq!(fs.read_at(note, 600, &mut output), Ok(0));
        assert_eq!(fs.read_at(note, 0, &mut []), Ok(0));
    }

    #[test]
    fn preserves_block_io_failures_as_io_errors() {
        let mut device = build_image();
        device.failure = Some(BlockIoError::TimedOut);
        assert_eq!(
            remount_error(device),
            RofsError::BlockIo(BlockIoError::TimedOut)
        );

        let mut fs = mount_checked(build_image()).unwrap();
        let note = fs.lookup(1, "note").unwrap();
        let borrowed = fs.device.borrow_mut();
        assert_eq!(
            fs.read_at(note, 0, &mut [0; 4]),
            Err(FsError::InvalidBackendResponse)
        );
        drop(borrowed);
        fs.device.get_mut().failure = Some(BlockIoError::DeviceFailure);
        assert_eq!(fs.read_at(note, 0, &mut [0; 4]), Err(FsError::Io));
    }

    #[test]
    fn rejects_bad_superblock_fields_checksums_and_geometry() {
        let mut image = build_image();
        image.bytes[0] ^= 1;
        assert_eq!(remount_error(image), RofsError::BadMagic);

        let mut image = build_image();
        image.bytes[100] = 1;
        assert_eq!(remount_error(image), RofsError::InvalidSuperblock);

        let mut image = build_image();
        image.bytes[44] ^= 1;
        assert_eq!(remount_error(image), RofsError::SuperblockChecksum);

        let mut image = build_image();
        image.bytes[32..36].copy_from_slice(&0u32.to_le_bytes());
        refresh_superblock_checksum_without_table_change(&mut image.bytes);
        assert_eq!(remount_error(image), RofsError::InvalidInodeCount);

        let mut image = build_image();
        image.block_count = 7;
        assert_eq!(remount_error(image), RofsError::InvalidInodeTable);

        let mut image = build_image();
        image.bytes[ROFS_SECTOR_SIZE + 60] ^= 1;
        refresh_outer_checksums(&mut image.bytes, 4);
        assert_eq!(remount_error(image), RofsError::InodeChecksum);
    }

    #[test]
    fn rejects_invalid_names_parents_and_duplicate_siblings() {
        let mut image = build_image();
        set_inode_name(&mut image.bytes, 2, &[0xff]);
        refresh_checksums(&mut image.bytes, 4);
        assert_eq!(remount_error(image), RofsError::InvalidName);

        let mut image = build_image();
        set_inode_name(&mut image.bytes, 2, b"bad/name");
        refresh_checksums(&mut image.bytes, 4);
        assert_eq!(remount_error(image), RofsError::InvalidName);

        let mut image = build_image();
        set_inode_parent(&mut image.bytes, 2, 3);
        refresh_checksums(&mut image.bytes, 4);
        assert_eq!(remount_error(image), RofsError::InvalidParent);

        let mut image = build_image();
        write_inode(&mut image.bytes, 3, 2, 0, b"docs", 0, 0, 0);
        refresh_checksums(&mut image.bytes, 4);
        assert_eq!(remount_error(image), RofsError::DuplicateName);
    }

    #[test]
    fn rejects_bad_file_extents_and_directory_data_fields() {
        let mut image = build_image();
        set_inode_data(&mut image.bytes, 2, 1, 600, 2);
        refresh_checksums(&mut image.bytes, 4);
        assert_eq!(remount_error(image), RofsError::InvalidExtent);

        let mut image = build_image();
        set_inode_data(&mut image.bytes, 2, 7, 600, 2);
        refresh_checksums(&mut image.bytes, 4);
        assert_eq!(remount_error(image), RofsError::InvalidExtent);

        let mut image = build_image();
        set_inode_data(&mut image.bytes, 2, 2, 1025, 2);
        refresh_checksums(&mut image.bytes, 4);
        assert_eq!(remount_error(image), RofsError::InvalidExtent);

        let mut image = build_image();
        set_inode_data(&mut image.bytes, 1, 0, 1, 0);
        refresh_checksums(&mut image.bytes, 4);
        assert_eq!(remount_error(image), RofsError::InvalidInode);
    }

    #[test]
    fn rejects_overlapping_extents_cycles_and_invalid_free_records() {
        let mut image = build_image();
        write_inode(&mut image.bytes, 3, 2, 0, b"other", 3, 100, 1);
        refresh_checksums(&mut image.bytes, 4);
        assert_eq!(remount_error(image), RofsError::OverlappingExtents);

        let mut image = build_image();
        set_inode_parent(&mut image.bytes, 1, 1);
        refresh_checksums(&mut image.bytes, 4);
        assert_eq!(remount_error(image), RofsError::InvalidParent);

        let mut image = build_image();
        set_inode_parent(&mut image.bytes, 1, 2);
        write_inode(&mut image.bytes, 2, 1, 1, b"inner", 0, 0, 0);
        refresh_checksums(&mut image.bytes, 4);
        assert_eq!(remount_error(image), RofsError::UnreachableInode);

        let mut image = build_image();
        let free = ROFS_SECTOR_SIZE + 3 * ROFS_INODE_SIZE;
        image.bytes[free + 4] = 1;
        refresh_checksums(&mut image.bytes, 4);
        assert_eq!(remount_error(image), RofsError::InvalidName);
    }

    fn set_inode_name(image: &mut [u8; TEST_BYTES], index: usize, name: &[u8]) {
        let start = ROFS_SECTOR_SIZE + index * ROFS_INODE_SIZE;
        image[start + 4..start + 36].fill(0);
        image[start + 1] = name.len() as u8;
        image[start + 4..start + 4 + name.len()].copy_from_slice(name);
    }

    fn set_inode_parent(image: &mut [u8; TEST_BYTES], index: usize, parent: u16) {
        let start = ROFS_SECTOR_SIZE + index * ROFS_INODE_SIZE;
        image[start + 2..start + 4].copy_from_slice(&parent.to_le_bytes());
    }

    fn set_inode_data(
        image: &mut [u8; TEST_BYTES],
        index: usize,
        data_start_lba: u64,
        size: u64,
        data_blocks: u32,
    ) {
        let start = ROFS_SECTOR_SIZE + index * ROFS_INODE_SIZE;
        image[start + 36..start + 44].copy_from_slice(&data_start_lba.to_le_bytes());
        image[start + 44..start + 52].copy_from_slice(&size.to_le_bytes());
        image[start + 52..start + 56].copy_from_slice(&data_blocks.to_le_bytes());
    }

    fn refresh_outer_checksums(image: &mut [u8; TEST_BYTES], inode_count: usize) {
        let table_bytes = inode_count * ROFS_INODE_SIZE;
        let table_checksum = crc32(&image[ROFS_SECTOR_SIZE..ROFS_SECTOR_SIZE + table_bytes]);
        image[40..44].copy_from_slice(&table_checksum.to_le_bytes());
        refresh_superblock_checksum_without_table_change(image);
    }

    fn refresh_superblock_checksum_without_table_change(image: &mut [u8; TEST_BYTES]) {
        let checksum = crc32(&image[..44]);
        image[44..48].copy_from_slice(&checksum.to_le_bytes());
    }
}

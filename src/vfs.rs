//! Fixed-capacity volatile filesystem for the early kernel shell.
//!
//! This is an in-memory namespace only: it has no disk driver, persistence,
//! permissions, timestamps, links, or concurrent access support.

#![allow(clippy::large_stack_arrays)]

/// Root directory node identifier.
pub const ROOT_NODE: usize = 0;
/// Maximum number of nodes, including the root directory.
pub const MAX_NODES: usize = 32;
/// Maximum UTF-8 bytes in one path component.
pub const NAME_CAPACITY: usize = 31;
/// Maximum bytes in one file.
pub const FILE_CAPACITY: usize = 1024;
/// Maximum byte length of an absolute path in this filesystem.
pub const MAX_PATH_CAPACITY: usize = MAX_NODES * (NAME_CAPACITY + 1) + 1;
/// Maximum byte length of a normalized path in the mount router.
pub const MAX_VFS_PATH_CAPACITY: usize = 256;
/// Maximum UTF-8 bytes in one generic VFS directory-entry name.
pub const MAX_VFS_NAME_CAPACITY: usize = 255;
/// Maximum mounted filesystems in one VFS instance.
pub const MAX_VFS_MOUNTS: usize = 8;
/// Maximum backend entries copied by one mounted-directory read.
pub const MAX_VFS_DIRECTORY_BATCH: usize = 8;
/// Fixed descriptor slots, including the reserved standard-stream range 0–2.
pub const MAX_VFS_DESCRIPTORS: usize = 16;
const FIRST_VFS_FILE_DESCRIPTOR: usize = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryKind {
    Directory,
    File,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FsError {
    InvalidPath,
    InvalidName,
    NameTooLong,
    AlreadyExists,
    NotFound,
    NotDirectory,
    IsDirectory,
    DirectoryNotEmpty,
    NoSpace,
    FileTooLarge,
    RootOperation,
    BufferTooSmall,
    NodeIdExhausted,
    PathTooLong,
    MountTableFull,
    BadFileDescriptor,
    DescriptorTableFull,
    OffsetOverflow,
    Io,
    InvalidBackendResponse,
}

/// Opaque identifier understood only by the filesystem that produced it.
pub type BackendNodeId = u64;

/// Format-independent metadata for a filesystem node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VfsMetadata {
    pub kind: EntryKind,
    pub size: usize,
}

/// Backend-local directory result with a node ID scoped to its filesystem.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BackendDirectoryEntry {
    pub node: BackendNodeId,
    pub kind: EntryKind,
    pub size: usize,
    name: [u8; MAX_VFS_NAME_CAPACITY],
    name_len: u8,
}

impl BackendDirectoryEntry {
    /// Construct a directory result after validating its component name.
    pub fn new(
        node: BackendNodeId,
        kind: EntryKind,
        size: usize,
        name: &str,
    ) -> Result<Self, FsError> {
        validate_vfs_name(name)?;
        let mut name_bytes = [0; MAX_VFS_NAME_CAPACITY];
        name_bytes[..name.len()].copy_from_slice(name.as_bytes());
        Ok(Self {
            node,
            kind,
            size,
            name: name_bytes,
            name_len: name.len() as u8,
        })
    }

    /// Empty output slot for backend directory buffers.
    pub const EMPTY: Self = Self {
        node: 0,
        kind: EntryKind::File,
        size: 0,
        name: [0; MAX_VFS_NAME_CAPACITY],
        name_len: 0,
    };

    /// Return the valid UTF-8 name bytes for this entry.
    pub fn name(&self) -> &str {
        core::str::from_utf8(&self.name[..usize::from(self.name_len)]).unwrap_or("")
    }
}

/// Node handle scoped to one [`Vfs`] mount table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VfsNode {
    mount_index: usize,
    backend_node: BackendNodeId,
}

/// One bounded directory result with a mount-table-scoped node handle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VfsDirectoryEntry {
    pub node: VfsNode,
    pub kind: EntryKind,
    pub size: usize,
    name: [u8; MAX_VFS_NAME_CAPACITY],
    name_len: u8,
}

impl VfsDirectoryEntry {
    /// Empty output slot for caller-provided directory buffers.
    pub const EMPTY: Self = Self {
        node: VfsNode {
            mount_index: usize::MAX,
            backend_node: 0,
        },
        kind: EntryKind::File,
        size: 0,
        name: [0; MAX_VFS_NAME_CAPACITY],
        name_len: 0,
    };

    /// Return the valid UTF-8 name bytes for this entry.
    pub fn name(&self) -> &str {
        core::str::from_utf8(&self.name[..usize::from(self.name_len)]).unwrap_or("")
    }
}

/// Read-only, allocation-free filesystem operations independent of disk format.
///
/// `read_at` and `read_dir` may return fewer results than requested. For a
/// non-empty output buffer, zero means EOF; an empty output buffer is a no-op.
/// `read_dir` uses an ordinal cursor that the caller advances by the returned
/// count. Node IDs are scoped to the backend that produced them and must be
/// paired with that backend by the caller. Implementations should reject stale
/// IDs. The caller owns all output buffers.
pub trait ReadOnlyFilesystem {
    fn root_node(&self) -> BackendNodeId;
    fn lookup(&self, directory: BackendNodeId, name: &str) -> Result<BackendNodeId, FsError>;
    fn metadata(&self, node: BackendNodeId) -> Result<VfsMetadata, FsError>;
    fn read_at(
        &self,
        node: BackendNodeId,
        offset: usize,
        destination: &mut [u8],
    ) -> Result<usize, FsError>;
    fn read_dir(
        &self,
        directory: BackendNodeId,
        first_entry: usize,
        destination: &mut [BackendDirectoryEntry],
    ) -> Result<usize, FsError>;
}

#[derive(Clone, Copy)]
struct Mount<'fs> {
    path: [u8; MAX_VFS_PATH_CAPACITY],
    path_len: usize,
    filesystem: &'fs dyn ReadOnlyFilesystem,
}

/// Fixed-capacity absolute-path router over read-only filesystem backends.
///
/// Mounts borrow their backends immutably for this table's lifetime. There is no
/// unmount operation, so returned node handles cannot be retargeted by slot reuse.
pub struct Vfs<'fs> {
    mounts: [Option<Mount<'fs>>; MAX_VFS_MOUNTS],
}

impl<'fs> Vfs<'fs> {
    pub const fn new() -> Self {
        Self {
            mounts: [None; MAX_VFS_MOUNTS],
        }
    }

    /// Mount a backend at an absolute directory path.
    ///
    /// The root mount must be installed first. Non-root mountpoints must already
    /// resolve to directories. Duplicate mount paths and fixed-table exhaustion
    /// are explicit errors.
    pub fn mount(
        &mut self,
        path: &str,
        filesystem: &'fs dyn ReadOnlyFilesystem,
    ) -> Result<(), FsError> {
        let (path, path_len) = canonical_mount_path(path)?;
        if self
            .mounts
            .iter()
            .flatten()
            .any(|mount| mount.path_len == path_len && mount.path[..path_len] == path[..path_len])
        {
            return Err(FsError::AlreadyExists);
        }
        let slot = self
            .mounts
            .iter()
            .position(Option::is_none)
            .ok_or(FsError::MountTableFull)?;
        if filesystem.metadata(filesystem.root_node())?.kind != EntryKind::Directory {
            return Err(FsError::NotDirectory);
        }
        if path_len > 1 {
            let mount_path =
                core::str::from_utf8(&path[..path_len]).map_err(|_| FsError::InvalidPath)?;
            let mountpoint = self.resolve(mount_path)?;
            if self.metadata(mountpoint)?.kind != EntryKind::Directory {
                return Err(FsError::NotDirectory);
            }
        }
        self.mounts[slot] = Some(Mount {
            path,
            path_len,
            filesystem,
        });
        Ok(())
    }

    /// Resolve an absolute path, supporting repeated `/`, `.` and `..`.
    /// Traversal through a non-directory and a trailing slash on a file fail.
    pub fn resolve(&self, path: &str) -> Result<VfsNode, FsError> {
        if path.is_empty() || !path.starts_with('/') {
            return Err(FsError::InvalidPath);
        }
        if path.len() > MAX_VFS_PATH_CAPACITY {
            return Err(FsError::PathTooLong);
        }

        let mut canonical = [0; MAX_VFS_PATH_CAPACITY];
        canonical[0] = b'/';
        let mut canonical_len = 1;
        for component in path.split('/') {
            if component.is_empty() {
                continue;
            }
            let prefix = core::str::from_utf8(&canonical[..canonical_len])
                .map_err(|_| FsError::InvalidPath)?;
            let current = self.resolve_canonical(prefix)?;
            if self.metadata(current)?.kind != EntryKind::Directory {
                return Err(FsError::NotDirectory);
            }
            match component {
                "." => {}
                ".." => pop_path_component(&mut canonical, &mut canonical_len),
                name if name.contains('\0') => return Err(FsError::InvalidPath),
                name => append_path_component(&mut canonical, &mut canonical_len, name)?,
            }
        }

        let canonical =
            core::str::from_utf8(&canonical[..canonical_len]).map_err(|_| FsError::InvalidPath)?;
        let node = self.resolve_canonical(canonical)?;
        if path.ends_with('/') && self.metadata(node)?.kind != EntryKind::Directory {
            return Err(FsError::NotDirectory);
        }
        Ok(node)
    }

    pub fn metadata(&self, node: VfsNode) -> Result<VfsMetadata, FsError> {
        self.mount_at(node.mount_index)?
            .filesystem
            .metadata(node.backend_node)
    }

    pub fn read_at(
        &self,
        node: VfsNode,
        offset: usize,
        destination: &mut [u8],
    ) -> Result<usize, FsError> {
        let count = self.mount_at(node.mount_index)?.filesystem.read_at(
            node.backend_node,
            offset,
            destination,
        )?;
        if count > destination.len() {
            return Err(FsError::InvalidBackendResponse);
        }
        Ok(count)
    }

    pub fn read_dir(
        &self,
        node: VfsNode,
        first_entry: usize,
        destination: &mut [VfsDirectoryEntry],
    ) -> Result<usize, FsError> {
        if self.metadata(node)?.kind != EntryKind::Directory {
            return Err(FsError::NotDirectory);
        }
        let batch_len = destination.len().min(MAX_VFS_DIRECTORY_BATCH);
        if batch_len == 0 {
            return Ok(0);
        }
        let mount = self.mount_at(node.mount_index)?;
        let mut backend_entries = [BackendDirectoryEntry::EMPTY; MAX_VFS_DIRECTORY_BATCH];
        let count = mount.filesystem.read_dir(
            node.backend_node,
            first_entry,
            &mut backend_entries[..batch_len],
        )?;
        if count > batch_len {
            return Err(FsError::InvalidBackendResponse);
        }
        for (output, input) in destination
            .iter_mut()
            .zip(backend_entries.iter())
            .take(count)
        {
            let mut name = [0; MAX_VFS_NAME_CAPACITY];
            let entry_name = input.name();
            if validate_vfs_name(entry_name).is_err() {
                return Err(FsError::InvalidBackendResponse);
            }
            let name_len = entry_name.len();
            name[..name_len].copy_from_slice(entry_name.as_bytes());
            *output = VfsDirectoryEntry {
                node: VfsNode {
                    mount_index: node.mount_index,
                    backend_node: input.node,
                },
                kind: input.kind,
                size: input.size,
                name,
                name_len: name_len as u8,
            };
        }
        Ok(count)
    }

    fn mount_at(&self, index: usize) -> Result<Mount<'fs>, FsError> {
        self.mounts
            .get(index)
            .copied()
            .flatten()
            .ok_or(FsError::NotFound)
    }

    fn resolve_canonical(&self, path: &str) -> Result<VfsNode, FsError> {
        let (mount_index, mount) = self
            .mounts
            .iter()
            .enumerate()
            .filter_map(|(index, mount)| mount.map(|mount| (index, mount)))
            .filter(|(_, mount)| mount_matches(*mount, path))
            .max_by_key(|(_, mount)| mount.path_len)
            .ok_or(FsError::NotFound)?;
        let suffix_start = if mount.path_len == 1 {
            1
        } else if path.len() == mount.path_len {
            path.len()
        } else {
            mount.path_len + 1
        };
        let mut backend_node = mount.filesystem.root_node();
        for component in path[suffix_start..]
            .split('/')
            .filter(|part| !part.is_empty())
        {
            if mount.filesystem.metadata(backend_node)?.kind != EntryKind::Directory {
                return Err(FsError::NotDirectory);
            }
            backend_node = mount.filesystem.lookup(backend_node, component)?;
        }
        Ok(VfsNode {
            mount_index,
            backend_node,
        })
    }
}

fn mount_matches(mount: Mount<'_>, path: &str) -> bool {
    if mount.path_len == 1 {
        return true;
    }
    let path = path.as_bytes();
    path.len() >= mount.path_len
        && path[..mount.path_len] == mount.path[..mount.path_len]
        && (path.len() == mount.path_len || path[mount.path_len] == b'/')
}

fn canonical_mount_path(path: &str) -> Result<([u8; MAX_VFS_PATH_CAPACITY], usize), FsError> {
    if path.is_empty() || !path.starts_with('/') {
        return Err(FsError::InvalidPath);
    }
    if path.len() > MAX_VFS_PATH_CAPACITY {
        return Err(FsError::PathTooLong);
    }
    let mut canonical = [0; MAX_VFS_PATH_CAPACITY];
    canonical[0] = b'/';
    let mut len = 1;
    for component in path.split('/').filter(|part| !part.is_empty()) {
        if component == "." || component == ".." || component.contains('\0') {
            return Err(FsError::InvalidPath);
        }
        append_path_component(&mut canonical, &mut len, component)?;
    }
    Ok((canonical, len))
}

fn append_path_component(
    path: &mut [u8; MAX_VFS_PATH_CAPACITY],
    len: &mut usize,
    component: &str,
) -> Result<(), FsError> {
    let separator = usize::from(*len > 1);
    let new_len = len
        .checked_add(separator)
        .and_then(|length| length.checked_add(component.len()))
        .filter(|length| *length <= path.len())
        .ok_or(FsError::PathTooLong)?;
    if separator != 0 {
        path[*len] = b'/';
    }
    let start = *len + separator;
    path[start..new_len].copy_from_slice(component.as_bytes());
    *len = new_len;
    Ok(())
}

fn pop_path_component(path: &mut [u8; MAX_VFS_PATH_CAPACITY], len: &mut usize) {
    if *len <= 1 {
        return;
    }
    let previous_separator = path[..*len]
        .iter()
        .rposition(|byte| *byte == b'/')
        .unwrap_or(0);
    *len = previous_separator.max(1);
}

/// Descriptor numbers are fixed table indices; slots 0–2 are reserved.
pub type VfsFileDescriptor = usize;

#[derive(Clone, Copy)]
struct OpenDescription {
    node: VfsNode,
    offset: usize,
    references: usize,
}

/// Bounded, read-only open-file table for VFS-level semantics.
///
/// `dup` shares the open-file description and therefore its byte offset. This
/// table is not wired into process syscalls or console descriptors.
pub struct ReadOnlyDescriptorTable<'vfs, 'fs> {
    vfs: &'vfs Vfs<'fs>,
    descriptors: [Option<usize>; MAX_VFS_DESCRIPTORS],
    descriptions: [Option<OpenDescription>; MAX_VFS_DESCRIPTORS],
}

impl<'vfs, 'fs> ReadOnlyDescriptorTable<'vfs, 'fs> {
    pub fn new(vfs: &'vfs Vfs<'fs>) -> Self {
        Self {
            vfs,
            descriptors: [None; MAX_VFS_DESCRIPTORS],
            descriptions: [None; MAX_VFS_DESCRIPTORS],
        }
    }

    /// Open an absolute file path read-only, starting at offset zero.
    pub fn open(&mut self, path: &str) -> Result<VfsFileDescriptor, FsError> {
        let node = self.vfs.resolve(path)?;
        if self.vfs.metadata(node)?.kind == EntryKind::Directory {
            return Err(FsError::IsDirectory);
        }
        let descriptor = self.free_descriptor()?;
        let description = self
            .descriptions
            .iter()
            .position(Option::is_none)
            .ok_or(FsError::DescriptorTableFull)?;
        self.descriptions[description] = Some(OpenDescription {
            node,
            offset: 0,
            references: 1,
        });
        self.descriptors[descriptor] = Some(description);
        Ok(descriptor)
    }

    /// Duplicate a descriptor; both descriptors share the same file offset.
    pub fn duplicate(
        &mut self,
        descriptor: VfsFileDescriptor,
    ) -> Result<VfsFileDescriptor, FsError> {
        let description = self.description_index(descriptor)?;
        let duplicate = self.free_descriptor()?;
        let open = self.descriptions[description]
            .as_mut()
            .ok_or(FsError::BadFileDescriptor)?;
        open.references = open
            .references
            .checked_add(1)
            .ok_or(FsError::DescriptorTableFull)?;
        self.descriptors[duplicate] = Some(description);
        Ok(duplicate)
    }

    /// Read from the current offset and advance it by the returned byte count.
    pub fn read(
        &mut self,
        descriptor: VfsFileDescriptor,
        destination: &mut [u8],
    ) -> Result<usize, FsError> {
        let description = self.description_index(descriptor)?;
        let open = self.descriptions[description].ok_or(FsError::BadFileDescriptor)?;
        let count = self.vfs.read_at(open.node, open.offset, destination)?;
        let new_offset = open
            .offset
            .checked_add(count)
            .ok_or(FsError::OffsetOverflow)?;
        self.descriptions[description]
            .as_mut()
            .ok_or(FsError::BadFileDescriptor)?
            .offset = new_offset;
        Ok(count)
    }

    /// Close one descriptor; duplicated handles remain valid until each closes.
    pub fn close(&mut self, descriptor: VfsFileDescriptor) -> Result<(), FsError> {
        let description = self.description_index(descriptor)?;
        let release_description = {
            let open = self.descriptions[description]
                .as_mut()
                .ok_or(FsError::BadFileDescriptor)?;
            if open.references == 0 {
                return Err(FsError::BadFileDescriptor);
            }
            open.references -= 1;
            open.references == 0
        };
        self.descriptors[descriptor] = None;
        if release_description {
            self.descriptions[description] = None;
        }
        Ok(())
    }

    fn free_descriptor(&self) -> Result<usize, FsError> {
        self.descriptors
            .iter()
            .enumerate()
            .skip(FIRST_VFS_FILE_DESCRIPTOR)
            .find_map(|(index, slot)| slot.is_none().then_some(index))
            .ok_or(FsError::DescriptorTableFull)
    }

    fn description_index(&self, descriptor: VfsFileDescriptor) -> Result<usize, FsError> {
        self.descriptors
            .get(descriptor)
            .copied()
            .flatten()
            .ok_or(FsError::BadFileDescriptor)
    }
}

impl Default for Vfs<'_> {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry<'a> {
    pub name: &'a str,
    pub kind: EntryKind,
    pub size: usize,
}

#[derive(Clone, Copy)]
struct Node {
    used: bool,
    generation: u32,
    kind: EntryKind,
    parent: usize,
    name: [u8; NAME_CAPACITY],
    name_len: u8,
    data: [u8; FILE_CAPACITY],
    data_len: usize,
}

impl Node {
    const EMPTY: Self = Self::empty(1);

    const fn empty(generation: u32) -> Self {
        Self {
            used: false,
            generation,
            kind: EntryKind::File,
            parent: ROOT_NODE,
            name: [0; NAME_CAPACITY],
            name_len: 0,
            data: [0; FILE_CAPACITY],
            data_len: 0,
        }
    }

    fn name(&self) -> &str {
        core::str::from_utf8(&self.name[..usize::from(self.name_len)]).unwrap_or("")
    }
}

/// A small fixed-capacity filesystem suitable for the pre-allocator shell.
///
/// Backend node IDs embed a per-slot generation that increments on removal.
/// After `u32::MAX` removals of one slot, `remove_file`/`remove_dir` fail with
/// `NodeIdExhausted` rather than reuse an ID that could alias a stale handle.
pub struct RamFs {
    nodes: [Node; MAX_NODES],
}

impl RamFs {
    /// Construct a filesystem containing only its root directory.
    pub const fn new() -> Self {
        let mut nodes = [Node::EMPTY; MAX_NODES];
        nodes[ROOT_NODE] = Node {
            used: true,
            generation: 1,
            kind: EntryKind::Directory,
            parent: ROOT_NODE,
            name: [0; NAME_CAPACITY],
            name_len: 0,
            data: [0; FILE_CAPACITY],
            data_len: 0,
        };
        Self { nodes }
    }

    /// Create a starter Unix-like directory tree and return `/home/rustix`.
    pub fn seed_defaults(&mut self) -> Result<usize, FsError> {
        self.create_dir(ROOT_NODE, "bin")?;
        self.create_dir(ROOT_NODE, "dev")?;
        self.create_dir(ROOT_NODE, "etc")?;
        let home = self.create_dir(ROOT_NODE, "home")?;
        self.create_dir(ROOT_NODE, "tmp")?;
        self.create_dir(ROOT_NODE, "var")?;
        let user_home = self.create_dir(home, "rustix")?;
        let motd = self.create_file_path(ROOT_NODE, "/etc/motd")?;
        self.write_file(
            motd,
            b"Welcome to Rustix. Standard paths and commands use persistent storage when a disk is attached (otherwise volatile RAM). Use `ramfs` commands for volatile RAM files.\n",
        )?;
        Ok(user_home)
    }

    /// Resolve a path from a working directory. `/`, repeated separators, `.`
    /// and `..` are handled; every intermediate component must be a directory.
    pub fn resolve(&self, cwd: usize, path: &str) -> Result<usize, FsError> {
        if path.is_empty() {
            return Err(FsError::InvalidPath);
        }
        let mut current = if path.starts_with('/') {
            ROOT_NODE
        } else {
            cwd
        };
        let start = self.node(current)?;
        if start.kind != EntryKind::Directory {
            return Err(FsError::NotDirectory);
        }

        for component in path.split('/') {
            if component.is_empty() {
                continue;
            }
            if self.node(current)?.kind != EntryKind::Directory {
                return Err(FsError::NotDirectory);
            }
            match component {
                "." => {}
                ".." => current = self.node(current)?.parent,
                name => {
                    current = self.find_child(current, name).ok_or(FsError::NotFound)?;
                }
            }
        }
        // A trailing separator demands a directory (POSIX ENOTDIR semantics):
        // silently resolving `file/` to the file would let `rm file/` delete it.
        if path.ends_with('/') && self.node(current)?.kind != EntryKind::Directory {
            return Err(FsError::NotDirectory);
        }
        Ok(current)
    }

    pub fn create_dir(&mut self, parent: usize, name: &str) -> Result<usize, FsError> {
        self.create_node(parent, name, EntryKind::Directory)
    }

    pub fn create_file(&mut self, parent: usize, name: &str) -> Result<usize, FsError> {
        self.create_node(parent, name, EntryKind::File)
    }

    pub fn create_dir_path(&mut self, cwd: usize, path: &str) -> Result<usize, FsError> {
        let (parent_path, name) = split_parent(path)?;
        let parent = self.resolve(cwd, parent_path)?;
        self.create_dir(parent, name)
    }

    pub fn create_file_path(&mut self, cwd: usize, path: &str) -> Result<usize, FsError> {
        let (parent_path, name) = split_parent(path)?;
        let parent = self.resolve(cwd, parent_path)?;
        self.create_file(parent, name)
    }

    /// Return an existing file node or create it if its path does not exist.
    pub fn open_or_create_file(&mut self, cwd: usize, path: &str) -> Result<usize, FsError> {
        match self.resolve(cwd, path) {
            Ok(node) => {
                if self.node(node)?.kind == EntryKind::Directory {
                    Err(FsError::IsDirectory)
                } else {
                    Ok(node)
                }
            }
            Err(FsError::NotFound) if path.ends_with('/') => Err(FsError::NotDirectory),
            Err(FsError::NotFound) => self.create_file_path(cwd, path),
            Err(error) => Err(error),
        }
    }

    pub fn kind(&self, node: usize) -> Result<EntryKind, FsError> {
        Ok(self.node(node)?.kind)
    }

    pub fn read_file(&self, node: usize) -> Result<&[u8], FsError> {
        let node = self.node(node)?;
        if node.kind == EntryKind::Directory {
            return Err(FsError::IsDirectory);
        }
        Ok(&node.data[..node.data_len])
    }

    pub fn write_file(&mut self, node: usize, contents: &[u8]) -> Result<(), FsError> {
        if contents.len() > FILE_CAPACITY {
            return Err(FsError::FileTooLarge);
        }
        let node = self.node_mut(node)?;
        if node.kind == EntryKind::Directory {
            return Err(FsError::IsDirectory);
        }
        node.data[..contents.len()].copy_from_slice(contents);
        node.data[contents.len()..].fill(0);
        node.data_len = contents.len();
        Ok(())
    }

    pub fn write_file_path(
        &mut self,
        cwd: usize,
        path: &str,
        contents: &[u8],
    ) -> Result<(), FsError> {
        if contents.len() > FILE_CAPACITY {
            return Err(FsError::FileTooLarge);
        }
        let node = self.open_or_create_file(cwd, path)?;
        self.write_file(node, contents)
    }

    pub fn append_file(&mut self, node: usize, contents: &[u8]) -> Result<(), FsError> {
        let node = self.node_mut(node)?;
        if node.kind == EntryKind::Directory {
            return Err(FsError::IsDirectory);
        }
        let new_len = node
            .data_len
            .checked_add(contents.len())
            .filter(|length| *length <= FILE_CAPACITY)
            .ok_or(FsError::FileTooLarge)?;
        node.data[node.data_len..new_len].copy_from_slice(contents);
        node.data_len = new_len;
        Ok(())
    }

    pub fn append_file_path(
        &mut self,
        cwd: usize,
        path: &str,
        contents: &[u8],
    ) -> Result<(), FsError> {
        if contents.len() > FILE_CAPACITY {
            return Err(FsError::FileTooLarge);
        }
        // Pre-check the cumulative bound so a failing append neither creates a
        // node nor leaves a file in a surprising state.
        if let Ok(node) = self.resolve(cwd, path) {
            if self.node(node)?.kind == EntryKind::Directory {
                return Err(FsError::IsDirectory);
            }
            let data_len = self.node(node)?.data_len;
            data_len
                .checked_add(contents.len())
                .filter(|length| *length <= FILE_CAPACITY)
                .ok_or(FsError::FileTooLarge)?;
        }
        let node = self.open_or_create_file(cwd, path)?;
        self.append_file(node, contents)
    }

    /// Copy a file to a destination path, replacing an existing destination
    /// file. If the destination resolves to an existing directory, the file is
    /// copied into it under the source's base name.
    pub fn copy_file_path(
        &mut self,
        cwd: usize,
        source_path: &str,
        destination_path: &str,
    ) -> Result<(), FsError> {
        let source = self.resolve(cwd, source_path)?;
        let mut contents = [0u8; FILE_CAPACITY];
        let length = {
            let source_contents = self.read_file(source)?;
            contents[..source_contents.len()].copy_from_slice(source_contents);
            source_contents.len()
        };
        let destination = match self.resolve(cwd, destination_path) {
            Ok(node) if self.node(node)?.kind == EntryKind::Directory => {
                let base = split_parent(source_path)?.1;
                self.open_or_create_file(node, base)?
            }
            // A trailing separator on a nonexistent destination is an error
            // (POSIX ENOTDIR), not a create-at-path.
            Err(FsError::NotFound) if destination_path.ends_with('/') => {
                return Err(FsError::NotDirectory)
            }
            Ok(_) | Err(FsError::NotFound) => self.open_or_create_file(cwd, destination_path)?,
            Err(error) => return Err(error),
        };
        self.write_file(destination, &contents[..length])
    }

    /// Move or rename a file. Existing destinations are never overwritten. If
    /// the destination resolves to an existing directory, the file is moved
    /// into it under the source's base name.
    pub fn move_file_path(
        &mut self,
        cwd: usize,
        source_path: &str,
        destination_path: &str,
    ) -> Result<(), FsError> {
        let source = self.resolve(cwd, source_path)?;
        if source == ROOT_NODE {
            return Err(FsError::RootOperation);
        }
        if self.kind(source)? == EntryKind::Directory {
            return Err(FsError::IsDirectory);
        }

        // The destination may name a file path or an existing directory to move
        // into; both reuse the never-overwrite logic below.
        let (parent, name) = match self.resolve(cwd, destination_path) {
            Ok(node) if self.node(node)?.kind == EntryKind::Directory => {
                (node, split_parent(source_path)?.1)
            }
            // A trailing separator on a nonexistent destination is an error
            // (POSIX ENOTDIR), not a move-at-path.
            Err(FsError::NotFound) if destination_path.ends_with('/') => {
                return Err(FsError::NotDirectory)
            }
            Ok(_) | Err(FsError::NotFound) => {
                let (parent_path, name) = split_parent(destination_path)?;
                let parent = self.resolve(cwd, parent_path)?;
                if self.node(parent)?.kind != EntryKind::Directory {
                    return Err(FsError::NotDirectory);
                }
                (parent, name)
            }
            Err(error) => return Err(error),
        };
        validate_name(name)?;
        if let Some(existing) = self.find_child(parent, name) {
            return if existing == source {
                Ok(())
            } else {
                Err(FsError::AlreadyExists)
            };
        }

        let node = self.node_mut(source)?;
        node.parent = parent;
        node.name.fill(0);
        node.name[..name.len()].copy_from_slice(name.as_bytes());
        node.name_len = name.len() as u8;
        Ok(())
    }

    pub fn remove_file(&mut self, node: usize) -> Result<(), FsError> {
        if node == ROOT_NODE {
            return Err(FsError::RootOperation);
        }
        let generation = {
            let entry = self.node(node)?;
            if entry.kind == EntryKind::Directory {
                return Err(FsError::IsDirectory);
            }
            entry
                .generation
                .checked_add(1)
                .ok_or(FsError::NodeIdExhausted)?
        };
        self.nodes[node] = Node::empty(generation);
        Ok(())
    }

    pub fn remove_dir(&mut self, node: usize) -> Result<(), FsError> {
        if node == ROOT_NODE {
            return Err(FsError::RootOperation);
        }
        let generation = {
            let entry = self.node(node)?;
            if entry.kind != EntryKind::Directory {
                return Err(FsError::NotDirectory);
            }
            if self
                .nodes
                .iter()
                .any(|child| child.used && child.parent == node)
            {
                return Err(FsError::DirectoryNotEmpty);
            }
            entry
                .generation
                .checked_add(1)
                .ok_or(FsError::NodeIdExhausted)?
        };
        self.nodes[node] = Node::empty(generation);
        Ok(())
    }

    pub fn remove_file_path(&mut self, cwd: usize, path: &str) -> Result<(), FsError> {
        let node = self.resolve(cwd, path)?;
        self.remove_file(node)
    }

    pub fn remove_dir_path(&mut self, cwd: usize, path: &str) -> Result<(), FsError> {
        let node = self.resolve(cwd, path)?;
        self.remove_dir(node)
    }

    pub fn entry(&self, node: usize) -> Result<Entry<'_>, FsError> {
        let node = self.node(node)?;
        Ok(Entry {
            name: node.name(),
            kind: node.kind,
            size: node.data_len,
        })
    }

    pub fn child_count(&self, directory: usize) -> Result<usize, FsError> {
        if self.node(directory)?.kind != EntryKind::Directory {
            return Err(FsError::NotDirectory);
        }
        Ok(self
            .nodes
            .iter()
            .filter(|node| {
                node.used
                    && node.parent == directory
                    && !(directory == ROOT_NODE && node.name_len == 0)
            })
            .count())
    }

    pub fn child_at(&self, directory: usize, ordinal: usize) -> Option<Entry<'_>> {
        if self.node(directory).ok()?.kind != EntryKind::Directory {
            return None;
        }
        self.nodes
            .iter()
            .filter(|node| {
                node.used
                    && node.parent == directory
                    && !(directory == ROOT_NODE && node.name_len == 0)
            })
            .nth(ordinal)
            .map(|node| Entry {
                name: node.name(),
                kind: node.kind,
                size: node.data_len,
            })
    }

    /// Write an absolute path into caller-provided storage and return its length.
    pub fn write_path(&self, node: usize, output: &mut [u8]) -> Result<usize, FsError> {
        self.node(node)?;
        let mut ancestors = [ROOT_NODE; MAX_NODES];
        let mut depth = 0;
        let mut current = node;
        while current != ROOT_NODE {
            if depth == MAX_NODES {
                return Err(FsError::InvalidPath);
            }
            ancestors[depth] = current;
            depth += 1;
            current = self.node(current)?.parent;
        }

        let component_bytes = (0..depth)
            .map(|index| usize::from(self.nodes[ancestors[index]].name_len))
            .sum::<usize>();
        let required = 1 + component_bytes + depth.saturating_sub(1);
        if output.len() < required {
            return Err(FsError::BufferTooSmall);
        }

        output[0] = b'/';
        let mut length = 1;
        for index in (0..depth).rev() {
            if length > 1 {
                output[length] = b'/';
                length += 1;
            }
            let name = self.nodes[ancestors[index]].name();
            output[length..length + name.len()].copy_from_slice(name.as_bytes());
            length += name.len();
        }
        Ok(length)
    }

    fn create_node(
        &mut self,
        parent: usize,
        name: &str,
        kind: EntryKind,
    ) -> Result<usize, FsError> {
        let parent_node = self.node(parent)?;
        if parent_node.kind != EntryKind::Directory {
            return Err(FsError::NotDirectory);
        }
        validate_name(name)?;
        if self.find_child(parent, name).is_some() {
            return Err(FsError::AlreadyExists);
        }
        let index = self
            .nodes
            .iter()
            .position(|node| !node.used)
            .ok_or(FsError::NoSpace)?;
        let mut node = Node::empty(self.nodes[index].generation);
        node.used = true;
        node.kind = kind;
        node.parent = parent;
        node.name[..name.len()].copy_from_slice(name.as_bytes());
        node.name_len = name.len() as u8;
        self.nodes[index] = node;
        Ok(index)
    }

    fn find_child(&self, parent: usize, name: &str) -> Option<usize> {
        self.nodes.iter().position(|node| {
            node.used && node.parent == parent && node.name_len != 0 && node.name() == name
        })
    }

    fn node(&self, index: usize) -> Result<&Node, FsError> {
        self.nodes
            .get(index)
            .filter(|node| node.used)
            .ok_or(FsError::NotFound)
    }

    fn node_mut(&mut self, index: usize) -> Result<&mut Node, FsError> {
        self.nodes
            .get_mut(index)
            .filter(|node| node.used)
            .ok_or(FsError::NotFound)
    }

    fn backend_node_index(&self, id: BackendNodeId) -> Result<usize, FsError> {
        let index = (id & u64::from(u32::MAX)) as usize;
        let generation = (id >> 32) as u32;
        let node = self.node(index)?;
        if node.generation != generation {
            return Err(FsError::NotFound);
        }
        Ok(index)
    }
}

impl ReadOnlyFilesystem for RamFs {
    fn root_node(&self) -> BackendNodeId {
        backend_node_id(ROOT_NODE, self.nodes[ROOT_NODE].generation)
    }

    fn lookup(&self, directory: BackendNodeId, name: &str) -> Result<BackendNodeId, FsError> {
        validate_name(name)?;
        let directory = self.backend_node_index(directory)?;
        if self.node(directory)?.kind != EntryKind::Directory {
            return Err(FsError::NotDirectory);
        }
        let child = self.find_child(directory, name).ok_or(FsError::NotFound)?;
        Ok(backend_node_id(child, self.nodes[child].generation))
    }

    fn metadata(&self, node: BackendNodeId) -> Result<VfsMetadata, FsError> {
        let node = self.node(self.backend_node_index(node)?)?;
        Ok(VfsMetadata {
            kind: node.kind,
            size: node.data_len,
        })
    }

    fn read_at(
        &self,
        node: BackendNodeId,
        offset: usize,
        destination: &mut [u8],
    ) -> Result<usize, FsError> {
        let node = self.node(self.backend_node_index(node)?)?;
        if node.kind == EntryKind::Directory {
            return Err(FsError::IsDirectory);
        }
        if offset >= node.data_len || destination.is_empty() {
            return Ok(0);
        }
        let count = destination.len().min(node.data_len - offset);
        destination[..count].copy_from_slice(&node.data[offset..offset + count]);
        Ok(count)
    }

    fn read_dir(
        &self,
        directory: BackendNodeId,
        first_entry: usize,
        destination: &mut [BackendDirectoryEntry],
    ) -> Result<usize, FsError> {
        let directory = self.backend_node_index(directory)?;
        if self.node(directory)?.kind != EntryKind::Directory {
            return Err(FsError::NotDirectory);
        }

        let mut written = 0;
        for (index, node) in self
            .nodes
            .iter()
            .enumerate()
            .filter(|(_, node)| {
                node.used
                    && node.parent == directory
                    && !(directory == ROOT_NODE && node.name_len == 0)
            })
            .skip(first_entry)
            .take(destination.len())
        {
            let mut name = [0; MAX_VFS_NAME_CAPACITY];
            let name_len = usize::from(node.name_len);
            name[..name_len].copy_from_slice(&node.name[..name_len]);
            destination[written] = BackendDirectoryEntry {
                node: backend_node_id(index, node.generation),
                kind: node.kind,
                size: node.data_len,
                name,
                name_len: node.name_len,
            };
            written += 1;
        }
        Ok(written)
    }
}

fn backend_node_id(index: usize, generation: u32) -> BackendNodeId {
    (u64::from(generation) << 32) | index as u64
}

impl Default for RamFs {
    fn default() -> Self {
        Self::new()
    }
}

fn validate_name(name: &str) -> Result<(), FsError> {
    if name.is_empty() || name == "." || name == ".." || name.contains('/') || name.contains('\0') {
        return Err(FsError::InvalidName);
    }
    if name.len() > NAME_CAPACITY {
        return Err(FsError::NameTooLong);
    }
    Ok(())
}

fn validate_vfs_name(name: &str) -> Result<(), FsError> {
    if name.is_empty() || name == "." || name == ".." || name.contains('/') || name.contains('\0') {
        return Err(FsError::InvalidName);
    }
    if name.len() > MAX_VFS_NAME_CAPACITY {
        return Err(FsError::NameTooLong);
    }
    Ok(())
}

fn split_parent(path: &str) -> Result<(&str, &str), FsError> {
    let path = path.trim_end_matches('/');
    if path.is_empty() {
        return Err(FsError::RootOperation);
    }
    match path.rsplit_once('/') {
        Some(("", name)) => Ok(("/", name)),
        Some((parent, name)) if !name.is_empty() => Ok((parent, name)),
        Some(_) => Err(FsError::InvalidPath),
        None => Ok((".", path)),
    }
}

#[cfg(test)]
mod tests {
    use core::assert_eq;

    use super::{
        BackendDirectoryEntry, EntryKind, FsError, RamFs, ReadOnlyDescriptorTable,
        ReadOnlyFilesystem, Vfs, VfsDirectoryEntry, FILE_CAPACITY, MAX_NODES, MAX_VFS_DESCRIPTORS,
        MAX_VFS_MOUNTS, ROOT_NODE,
    };

    #[test]
    fn resolves_absolute_relative_and_parent_components() {
        let mut fs = RamFs::new();
        let home = fs.create_dir(ROOT_NODE, "home").unwrap();
        let user = fs.create_dir(home, "rustix").unwrap();
        let notes = fs.create_dir(user, "notes").unwrap();

        assert_eq!(fs.resolve(user, ".").unwrap(), user);
        assert_eq!(fs.resolve(notes, "../..").unwrap(), home);
        assert_eq!(fs.resolve(ROOT_NODE, "/home/rustix/notes/").unwrap(), notes);
    }

    #[test]
    fn creates_reads_appends_and_removes_files() {
        let mut fs = RamFs::new();
        fs.write_file_path(ROOT_NODE, "/note.txt", b"hello")
            .unwrap();
        fs.append_file_path(ROOT_NODE, "/note.txt", b" rustix")
            .unwrap();
        let file = fs.resolve(ROOT_NODE, "/note.txt").unwrap();
        assert_eq!(fs.read_file(file).unwrap(), b"hello rustix");
        fs.remove_file_path(ROOT_NODE, "/note.txt").unwrap();
        assert_eq!(fs.resolve(ROOT_NODE, "/note.txt"), Err(FsError::NotFound));
    }

    #[test]
    fn oversized_path_writes_and_appends_do_not_create_files_or_consume_nodes() {
        let mut fs = RamFs::new();
        let oversized = [0u8; FILE_CAPACITY + 1];

        for _ in 0..3 {
            assert_eq!(
                fs.write_file_path(ROOT_NODE, "/oversized-write", &oversized),
                Err(FsError::FileTooLarge)
            );
            assert_eq!(
                fs.append_file_path(ROOT_NODE, "/oversized-append", &oversized),
                Err(FsError::FileTooLarge)
            );
        }
        assert_eq!(
            fs.resolve(ROOT_NODE, "/oversized-write"),
            Err(FsError::NotFound)
        );
        assert_eq!(
            fs.resolve(ROOT_NODE, "/oversized-append"),
            Err(FsError::NotFound)
        );

        let names = [
            "entry-00", "entry-01", "entry-02", "entry-03", "entry-04", "entry-05", "entry-06",
            "entry-07", "entry-08", "entry-09", "entry-10", "entry-11", "entry-12", "entry-13",
            "entry-14", "entry-15", "entry-16", "entry-17", "entry-18", "entry-19", "entry-20",
            "entry-21", "entry-22", "entry-23", "entry-24", "entry-25", "entry-26", "entry-27",
            "entry-28", "entry-29", "entry-30",
        ];
        assert_eq!(names.len(), MAX_NODES - 1);
        for name in names {
            fs.create_file(ROOT_NODE, name).unwrap();
        }
        assert_eq!(fs.create_file(ROOT_NODE, "full"), Err(FsError::NoSpace));
    }

    #[test]
    fn path_write_and_append_preserve_existing_file_on_capacity_failure() {
        let mut fs = RamFs::new();
        let file = fs.create_file_path(ROOT_NODE, "/saved").unwrap();
        fs.write_file(file, b"kept").unwrap();
        let oversized = [0u8; FILE_CAPACITY + 1];
        assert_eq!(
            fs.write_file_path(ROOT_NODE, "/saved", &oversized),
            Err(FsError::FileTooLarge)
        );
        assert_eq!(
            fs.append_file_path(ROOT_NODE, "/saved", &oversized),
            Err(FsError::FileTooLarge)
        );
        assert_eq!(fs.read_file(file), Ok(&b"kept"[..]));
    }

    #[test]
    fn copy_replaces_destination_while_move_refuses_to_overwrite() {
        let mut fs = RamFs::new();
        let source = fs.create_file_path(ROOT_NODE, "/source.txt").unwrap();
        fs.write_file(source, b"data").unwrap();

        fs.copy_file_path(ROOT_NODE, "/source.txt", "/copy.txt")
            .unwrap();
        assert_eq!(
            fs.read_file(fs.resolve(ROOT_NODE, "/copy.txt").unwrap()),
            Ok(&b"data"[..])
        );

        let existing = fs.create_file_path(ROOT_NODE, "/existing.txt").unwrap();
        fs.write_file(existing, b"old contents").unwrap();
        fs.copy_file_path(ROOT_NODE, "/source.txt", "/existing.txt")
            .unwrap();
        assert_eq!(fs.read_file(existing), Ok(&b"data"[..]));

        fs.move_file_path(ROOT_NODE, "/copy.txt", "/saved.txt")
            .unwrap();
        assert_eq!(fs.resolve(ROOT_NODE, "/copy.txt"), Err(FsError::NotFound));
        assert_eq!(
            fs.read_file(fs.resolve(ROOT_NODE, "/saved.txt").unwrap()),
            Ok(&b"data"[..])
        );
        assert_eq!(
            fs.move_file_path(ROOT_NODE, "/source.txt", "/saved.txt"),
            Err(FsError::AlreadyExists)
        );
    }

    #[test]
    fn refuses_to_remove_nonempty_directories() {
        let mut fs = RamFs::new();
        let directory = fs.create_dir(ROOT_NODE, "work").unwrap();
        fs.create_file(directory, "note").unwrap();
        assert_eq!(fs.remove_dir(directory), Err(FsError::DirectoryNotEmpty));
    }

    #[test]
    fn trailing_separator_requires_a_directory() {
        let mut fs = RamFs::new();
        fs.write_file_path(ROOT_NODE, "/note.txt", b"data").unwrap();

        assert_eq!(
            fs.resolve(ROOT_NODE, "/note.txt/"),
            Err(FsError::NotDirectory)
        );
        assert_eq!(
            fs.remove_file_path(ROOT_NODE, "/note.txt/"),
            Err(FsError::NotDirectory)
        );
        assert_eq!(
            fs.write_file_path(ROOT_NODE, "/note.txt/", b"clobber"),
            Err(FsError::NotDirectory)
        );
        assert_eq!(
            fs.write_file_path(ROOT_NODE, "/new-file/", b"data"),
            Err(FsError::NotDirectory)
        );
        assert_eq!(fs.resolve(ROOT_NODE, "/new-file"), Err(FsError::NotFound));
        // Existing file contents must be preserved.
        let file = fs.resolve(ROOT_NODE, "/note.txt").unwrap();
        assert_eq!(fs.read_file(file).unwrap(), b"data");

        let directory = fs.create_dir(ROOT_NODE, "work").unwrap();
        assert_eq!(fs.resolve(ROOT_NODE, "/work/").unwrap(), directory);

        // A trailing separator on a nonexistent destination is ENOTDIR, not a
        // create at the trimmed path.
        assert_eq!(
            fs.copy_file_path(ROOT_NODE, "/note.txt", "/missing/"),
            Err(FsError::NotDirectory)
        );
        assert_eq!(
            fs.move_file_path(ROOT_NODE, "/note.txt", "/missing/"),
            Err(FsError::NotDirectory)
        );
    }

    #[test]
    fn copy_and_move_into_an_existing_directory() {
        let mut fs = RamFs::new();
        let source = fs.create_file_path(ROOT_NODE, "/source.txt").unwrap();
        fs.write_file(source, b"data").unwrap();
        let dest_dir = fs.create_dir(ROOT_NODE, "destdir").unwrap();

        fs.copy_file_path(ROOT_NODE, "/source.txt", "/destdir")
            .unwrap();
        let copied = fs.resolve(dest_dir, "source.txt").unwrap();
        assert_eq!(fs.read_file(copied).unwrap(), b"data");
        // copy with a trailing separator also lands inside the directory
        fs.copy_file_path(ROOT_NODE, "/source.txt", "/destdir/")
            .unwrap();
        assert_eq!(fs.read_file(copied).unwrap(), b"data");

        // mv never overwrites an existing target, even inside a directory
        assert_eq!(
            fs.move_file_path(ROOT_NODE, "/source.txt", "/destdir/"),
            Err(FsError::AlreadyExists)
        );

        // mv succeeds into a directory when the target name is free
        let incoming = fs.create_dir(ROOT_NODE, "incoming").unwrap();
        fs.move_file_path(ROOT_NODE, "/source.txt", "/incoming/")
            .unwrap();
        assert_eq!(fs.resolve(ROOT_NODE, "/source.txt"), Err(FsError::NotFound));
        assert_eq!(
            fs.read_file(fs.resolve(incoming, "source.txt").unwrap())
                .unwrap(),
            b"data"
        );

        // mv a file onto itself is a no-op
        let moved = fs.resolve(incoming, "source.txt").unwrap();
        fs.move_file_path(ROOT_NODE, "/incoming/source.txt", "/incoming/source.txt")
            .unwrap();
        assert_eq!(fs.kind(moved), Ok(EntryKind::File));
    }

    #[test]
    fn append_prechecks_cumulative_capacity_before_touching_nodes() {
        let mut fs = RamFs::new();
        let file = fs.create_file_path(ROOT_NODE, "/fill").unwrap();
        fs.write_file(file, &[b'x'; FILE_CAPACITY]).unwrap();
        // Filling the file must not accept a single extra byte.
        assert_eq!(
            fs.append_file_path(ROOT_NODE, "/fill", b"y"),
            Err(FsError::FileTooLarge)
        );
        assert_eq!(fs.read_file(file).unwrap().len(), FILE_CAPACITY);

        // Fill a file to exactly the limit, then overflow it via the path API;
        // the pre-check must reject before the append mutates anything.
        fs.write_file(file, &[b'z'; FILE_CAPACITY - 4]).unwrap();
        assert_eq!(
            fs.append_file_path(ROOT_NODE, "/fill", b"12345"),
            Err(FsError::FileTooLarge)
        );
        assert_eq!(fs.read_file(file).unwrap(), &[b'z'; FILE_CAPACITY - 4][..]);
    }

    #[test]
    fn path_output_and_kinds_are_consistent() {
        let mut fs = RamFs::new();
        let docs = fs.create_dir_path(ROOT_NODE, "/home").unwrap();
        let file = fs.create_file(docs, "readme").unwrap();
        let mut path = [0; 64];
        let length = fs.write_path(file, &mut path).unwrap();
        assert_eq!(&path[..length], b"/home/readme");
        assert_eq!(fs.kind(docs), Ok(EntryKind::Directory));
        assert_eq!(fs.kind(file), Ok(EntryKind::File));
    }

    #[test]
    fn read_only_backend_supports_lookup_metadata_partial_reads_and_directory_batches() {
        let mut fs = RamFs::new();
        let docs = fs.create_dir(ROOT_NODE, "docs").unwrap();
        let readme = fs.create_file(docs, "readme").unwrap();
        fs.write_file(readme, b"abcdef").unwrap();

        let root = fs.root_node();
        let docs_id = fs.lookup(root, "docs").unwrap();
        let readme_id = fs.lookup(docs_id, "readme").unwrap();
        assert_eq!(fs.metadata(readme_id).unwrap().kind, EntryKind::File);
        assert_eq!(fs.metadata(readme_id).unwrap().size, 6);
        assert_eq!(fs.lookup(root, "missing"), Err(FsError::NotFound));
        assert_eq!(fs.lookup(readme_id, "child"), Err(FsError::NotDirectory));

        let mut bytes = [0; 8];
        assert_eq!(fs.read_at(readme_id, 2, &mut bytes), Ok(4));
        assert_eq!(&bytes[..4], b"cdef");
        assert_eq!(fs.read_at(readme_id, 6, &mut bytes), Ok(0));
        assert_eq!(fs.read_at(readme_id, 0, &mut []), Ok(0));
        assert_eq!(
            fs.read_at(docs_id, 0, &mut bytes),
            Err(FsError::IsDirectory)
        );

        let mut entries = [BackendDirectoryEntry::EMPTY; 1];
        assert_eq!(fs.read_dir(docs_id, 0, &mut entries), Ok(1));
        assert_eq!(entries[0].name(), "readme");
        assert_eq!(entries[0].size, 6);
        assert_eq!(fs.read_dir(docs_id, 1, &mut entries), Ok(0));
        assert_eq!(
            fs.read_dir(readme_id, 0, &mut entries),
            Err(FsError::NotDirectory)
        );
    }

    #[test]
    fn backend_node_ids_become_stale_when_slots_are_reused() {
        let mut fs = RamFs::new();
        let old_slot = fs.create_file(ROOT_NODE, "old").unwrap();
        let old_id = fs.lookup(fs.root_node(), "old").unwrap();
        fs.remove_file(old_slot).unwrap();

        let replacement_slot = fs.create_file(ROOT_NODE, "replacement").unwrap();
        assert_eq!(replacement_slot, old_slot);
        let replacement_id = fs.lookup(fs.root_node(), "replacement").unwrap();
        assert_ne!(replacement_id, old_id);
        assert_eq!(fs.metadata(old_id), Err(FsError::NotFound));
        assert_eq!(fs.metadata(replacement_id).unwrap().kind, EntryKind::File);
    }

    #[test]
    fn mounts_route_longest_prefix_and_resolve_normalized_absolute_paths() {
        let mut root_fs = RamFs::new();
        let mountpoint = root_fs.create_dir(ROOT_NODE, "mnt").unwrap();
        let mntx = root_fs.create_dir(ROOT_NODE, "mntx").unwrap();
        let root_marker = root_fs.create_file(mntx, "root-only").unwrap();
        root_fs.write_file(root_marker, b"root").unwrap();
        let root_shadow = root_fs.create_file(mountpoint, "shadow").unwrap();
        root_fs.write_file(root_shadow, b"root").unwrap();

        let mut mounted_fs = RamFs::new();
        let nested_mountpoint = mounted_fs.create_dir(ROOT_NODE, "nested").unwrap();
        let mounted_data = mounted_fs.create_file(ROOT_NODE, "data").unwrap();
        mounted_fs.write_file(mounted_data, b"mounted").unwrap();

        let mut nested_fs = RamFs::new();
        let deep_file = nested_fs.create_file(ROOT_NODE, "deep").unwrap();
        nested_fs.write_file(deep_file, b"nested").unwrap();

        let mut vfs = Vfs::new();
        assert_eq!(vfs.resolve("/"), Err(FsError::NotFound));
        vfs.mount("/", &root_fs).unwrap();
        vfs.mount("//mnt/", &mounted_fs).unwrap();
        vfs.mount("/mnt/nested", &nested_fs).unwrap();

        let mounted_node = vfs.resolve("/mnt/data").unwrap();
        let nested_node = vfs.resolve("/mnt/nested/deep").unwrap();
        let root_node = vfs.resolve("/mntx").unwrap();
        assert_eq!(vfs.metadata(mounted_node).unwrap().size, 7);
        assert_eq!(vfs.metadata(nested_node).unwrap().size, 6);
        assert_eq!(vfs.metadata(root_node).unwrap().kind, EntryKind::Directory);
        let root_only = vfs.resolve("/mntx/root-only").unwrap();
        assert_eq!(vfs.metadata(root_only).unwrap().size, 4);

        let mut directory_entries = [VfsDirectoryEntry::EMPTY; 1];
        let mounted_root = vfs.resolve("/mnt").unwrap();
        assert_eq!(vfs.read_dir(mounted_root, 0, &mut directory_entries), Ok(1));
        assert_eq!(directory_entries[0].name(), "nested");
        assert_eq!(
            vfs.metadata(directory_entries[0].node).unwrap().kind,
            EntryKind::Directory
        );

        let normalized = vfs.resolve("/mnt//nested/../data").unwrap();
        assert_eq!(normalized, mounted_node);
        assert_eq!(
            vfs.resolve("/mnt/nested/./").unwrap(),
            vfs.resolve("/mnt/nested").unwrap()
        );
        assert_eq!(vfs.resolve("mnt/data"), Err(FsError::InvalidPath));
        assert_eq!(vfs.resolve("/mnt/data/"), Err(FsError::NotDirectory));
        assert_eq!(vfs.resolve("/mnt/data/child"), Err(FsError::NotDirectory));
        assert_eq!(vfs.mount("/mnt", &nested_fs), Err(FsError::AlreadyExists));
        assert_eq!(vfs.resolve("/mnt/shadow"), Err(FsError::NotFound));
        assert_eq!(nested_mountpoint, 1);
    }

    #[test]
    fn mount_table_rejects_missing_or_non_directory_mountpoints_and_capacity_exhaustion() {
        let mut root_fs = RamFs::new();
        let file = root_fs.create_file(ROOT_NODE, "file").unwrap();
        root_fs.create_dir(ROOT_NODE, "m0").unwrap();
        root_fs.create_dir(ROOT_NODE, "m1").unwrap();
        root_fs.create_dir(ROOT_NODE, "m2").unwrap();
        root_fs.create_dir(ROOT_NODE, "m3").unwrap();
        root_fs.create_dir(ROOT_NODE, "m4").unwrap();
        root_fs.create_dir(ROOT_NODE, "m5").unwrap();
        root_fs.create_dir(ROOT_NODE, "m6").unwrap();
        root_fs.create_dir(ROOT_NODE, "m7").unwrap();

        let mut vfs = Vfs::new();
        assert_eq!(vfs.mount("/missing", &root_fs), Err(FsError::NotFound));
        vfs.mount("/", &root_fs).unwrap();
        assert_eq!(vfs.mount("/file", &root_fs), Err(FsError::NotDirectory));
        for path in ["/m0", "/m1", "/m2", "/m3", "/m4", "/m5", "/m6"] {
            vfs.mount(path, &root_fs).unwrap();
        }
        assert_eq!(MAX_VFS_MOUNTS, 8);
        assert_eq!(vfs.mount("/m7", &root_fs), Err(FsError::MountTableFull));
        assert_eq!(vfs.mount("/bad/..", &root_fs), Err(FsError::InvalidPath));
        assert_eq!(file, 1);
    }

    #[test]
    fn read_only_descriptors_share_duplicate_offsets_and_release_slots_on_close() {
        let mut fs = RamFs::new();
        let file = fs.create_file(ROOT_NODE, "data").unwrap();
        fs.write_file(file, b"abcdef").unwrap();
        let mut vfs = Vfs::new();
        vfs.mount("/", &fs).unwrap();

        let mut descriptors = ReadOnlyDescriptorTable::new(&vfs);
        let fd = descriptors.open("/data").unwrap();
        let duplicate = descriptors.duplicate(fd).unwrap();
        assert_eq!(fd, 3);
        assert_eq!(duplicate, 4);

        let mut bytes = [0; 2];
        assert_eq!(descriptors.read(fd, &mut bytes), Ok(2));
        assert_eq!(&bytes, b"ab");
        assert_eq!(descriptors.read(duplicate, &mut bytes), Ok(2));
        assert_eq!(&bytes, b"cd");

        assert_eq!(descriptors.close(fd), Ok(()));
        assert_eq!(
            descriptors.read(fd, &mut bytes),
            Err(FsError::BadFileDescriptor)
        );
        assert_eq!(descriptors.read(duplicate, &mut bytes), Ok(2));
        assert_eq!(&bytes, b"ef");
        assert_eq!(descriptors.read(duplicate, &mut bytes), Ok(0));
        descriptors.close(duplicate).unwrap();

        let reopened = descriptors.open("/data").unwrap();
        assert_eq!(reopened, fd);
        assert_eq!(descriptors.read(reopened, &mut bytes), Ok(2));
        assert_eq!(&bytes, b"ab");
        assert_eq!(descriptors.open("/"), Err(FsError::IsDirectory));
        assert_eq!(descriptors.open("/missing"), Err(FsError::NotFound));
        assert_eq!(descriptors.close(0), Err(FsError::BadFileDescriptor));
    }

    #[test]
    fn descriptor_table_has_bounded_capacity_and_independent_open_offsets() {
        let mut fs = RamFs::new();
        let file = fs.create_file(ROOT_NODE, "data").unwrap();
        fs.write_file(file, b"abcdef").unwrap();
        let mut vfs = Vfs::new();
        vfs.mount("/", &fs).unwrap();
        let mut descriptors = ReadOnlyDescriptorTable::new(&vfs);

        let first = descriptors.open("/data").unwrap();
        let second = descriptors.open("/data").unwrap();
        let mut bytes = [0; 2];
        assert_eq!(descriptors.read(first, &mut bytes), Ok(2));
        assert_eq!(descriptors.read(second, &mut bytes), Ok(2));
        assert_eq!(&bytes, b"ab");
        for _ in 2..(MAX_VFS_DESCRIPTORS - 3) {
            descriptors.open("/data").unwrap();
        }
        assert_eq!(descriptors.open("/data"), Err(FsError::DescriptorTableFull));
    }
}

//! Fixed-capacity process identity and parent/child exit-state policy.
//!
//! This module does not own address spaces or block in the scheduler. Callers
//! must pair each process ID with its root and retry `try_wait` after a child
//! state change; a `Running` result means a syscall caller still has to block.

pub const MAX_PROCESSES: usize = 4;
pub const MAX_PROCESS_DESCRIPTORS: usize = 16;

/// ID zero belongs to the kernel supervisor and is never assigned to userspace.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct ProcessId(u64);

impl ProcessId {
    pub const fn as_u64(self) -> u64 {
        self.0
    }

    /// Rebuild an ID from a raw syscall argument. Zero is the kernel
    /// supervisor and never resolves to a user process record.
    pub const fn from_raw(value: u64) -> Self {
        Self(value)
    }
}

pub const KERNEL_PROCESS_ID: ProcessId = ProcessId(0);

/// The whole v1 signal set accepted by `kill`. Every signal defaults to
/// terminating the target; there are no handlers or masks yet. Mirrors
/// the userspace `Signal` in `rustix-user` across the ABI boundary; the
/// syscall decoder is the authority for which raw values arrive here.
#[repr(u32)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Signal {
    Interrupt = 2,
    Kill = 9,
    Terminate = 15,
}

impl Signal {
    pub fn from_raw(value: u32) -> Option<Self> {
        match value {
            2 => Some(Self::Interrupt),
            9 => Some(Self::Kill),
            15 => Some(Self::Terminate),
            _ => None,
        }
    }

    pub const fn number(self) -> u32 {
        self as u32
    }
}

/// Authorization for `kill`: root may signal anyone; anyone else may
/// signal only a process running under their own uid.
pub fn can_signal(
    caller: crate::permissions::Credentials,
    target: crate::permissions::Credentials,
) -> bool {
    caller.uid == 0 || caller.uid == target.uid
}

/// Join `dir` and `name` with a single `/` into `buffer`, returning the
/// joined length. Pure byte arithmetic (host-testable); the caller owns
/// the search policy (which directories, what counts as a match).
pub fn join_path_into(dir: &[u8], name: &[u8], buffer: &mut [u8]) -> Option<usize> {
    let slash = usize::from(!dir.is_empty() && dir[dir.len() - 1] != b'/');
    let needed = dir.len() + slash + name.len();
    if needed > buffer.len() {
        return None;
    }
    buffer[..dir.len()].copy_from_slice(dir);
    if slash == 1 {
        buffer[dir.len()] = b'/';
    }
    buffer[dir.len() + slash..needed].copy_from_slice(name);
    Some(needed)
}

pub const MAX_USER_REGIONS: usize = 32;
pub const USER_ANONYMOUS_MAP_START: u64 = 0x0000_4000_0000_0000;
pub const USER_ANONYMOUS_MAP_END: u64 = 0x0000_4000_0100_0000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UserRegionKind {
    Image,
    Stack,
    Guard,
    Anonymous,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UserRegion {
    start: u64,
    end: u64,
    kind: UserRegionKind,
}

impl UserRegion {
    pub const fn start(self) -> u64 {
        self.start
    }

    pub const fn end(self) -> u64 {
        self.end
    }

    pub const fn length(self) -> u64 {
        self.end - self.start
    }

    pub const fn kind(self) -> UserRegionKind {
        self.kind
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UserStackLayout {
    stack_region: UserRegion,
    guard_region: UserRegion,
    stack_pointer: u64,
}

impl UserStackLayout {
    pub const fn stack_region(self) -> UserRegion {
        self.stack_region
    }

    pub const fn guard_region(self) -> UserRegion {
        self.guard_region
    }

    pub const fn stack_pointer(self) -> u64 {
        self.stack_pointer
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UserRegionError {
    InvalidAddressWidth,
    EmptyRange,
    UnalignedRange,
    AddressOverflow,
    NonCanonicalRange,
    Overlap,
    Capacity,
    AnonymousAddressSpaceExhausted,
    NotAnonymousRegion,
}

/// Bounded user virtual-region reservations for one address space.
///
/// Region reservations are metadata only: page ownership and page-table changes
/// remain the responsibility of the process-root mapping APIs. Guard regions are
/// reserved here but intentionally have no backing mapping.
#[derive(Clone, Copy)]
pub struct UserRegionTable {
    regions: [Option<UserRegion>; MAX_USER_REGIONS],
}

impl UserRegionTable {
    pub const fn new() -> Self {
        Self {
            regions: [None; MAX_USER_REGIONS],
        }
    }

    /// Reserve a page-aligned lower-half range, including an unmapped guard range.
    pub fn reserve(
        &mut self,
        start: u64,
        length: u64,
        kind: UserRegionKind,
        virtual_address_bits: u8,
    ) -> Result<UserRegion, UserRegionError> {
        validate_user_region_range(start, length, virtual_address_bits)?;
        let end = start
            .checked_add(length)
            .ok_or(UserRegionError::AddressOverflow)?;
        if self
            .regions
            .iter()
            .flatten()
            .any(|region| start < region.end && region.start < end)
        {
            return Err(UserRegionError::Overlap);
        }
        let slot = self
            .regions
            .iter()
            .position(Option::is_none)
            .ok_or(UserRegionError::Capacity)?;
        let region = UserRegion { start, end, kind };
        self.regions[slot] = Some(region);
        Ok(region)
    }

    /// Transactionally reserve validated ELF load pages, a stack, and its guard.
    ///
    /// `stack_base` is the low address of the mapped stack. The initial stack
    /// pointer is the one-past end address. No page tables or backing frames are
    /// changed; the caller remains responsible for loading the image and mapping
    /// the stack. At least one stack and one guard page are required.
    pub fn reserve_elf_layout(
        &mut self,
        image: &crate::elf::Elf64Image<'_>,
        stack_base: u64,
        stack_pages: u64,
        guard_pages: u64,
        virtual_address_bits: u8,
    ) -> Result<UserStackLayout, UserRegionError> {
        if stack_pages == 0 || guard_pages == 0 {
            return Err(UserRegionError::EmptyRange);
        }
        let page_size = crate::paging::PAGE_SIZE;
        let stack_length = stack_pages
            .checked_mul(page_size)
            .ok_or(UserRegionError::AddressOverflow)?;
        let guard_length = guard_pages
            .checked_mul(page_size)
            .ok_or(UserRegionError::AddressOverflow)?;
        let guard_base = stack_base
            .checked_sub(guard_length)
            .ok_or(UserRegionError::AddressOverflow)?;
        let stack_pointer = stack_base
            .checked_add(stack_length)
            .ok_or(UserRegionError::AddressOverflow)?;

        let mut staged = *self;
        for segment in image.segments() {
            let page_count = u64::try_from(segment.page_count())
                .map_err(|_| UserRegionError::AddressOverflow)?;
            let length = page_count
                .checked_mul(page_size)
                .ok_or(UserRegionError::AddressOverflow)?;
            staged.reserve(
                segment.virtual_start(),
                length,
                UserRegionKind::Image,
                virtual_address_bits,
            )?;
        }
        let guard_region = staged.reserve(
            guard_base,
            guard_length,
            UserRegionKind::Guard,
            virtual_address_bits,
        )?;
        let stack_region = staged.reserve(
            stack_base,
            stack_length,
            UserRegionKind::Stack,
            virtual_address_bits,
        )?;
        *self = staged;
        Ok(UserStackLayout {
            stack_region,
            guard_region,
            stack_pointer,
        })
    }

    /// Reserve the first free range in the bounded anonymous-map window.
    ///
    /// The requested byte length is rounded up to a page. Allocations are
    /// read/write, non-executable by policy; this table does not install PTEs.
    pub fn allocate_anonymous(
        &mut self,
        requested_length: u64,
        virtual_address_bits: u8,
    ) -> Result<UserRegion, UserRegionError> {
        if requested_length == 0 {
            return Err(UserRegionError::EmptyRange);
        }
        if !matches!(virtual_address_bits, 48 | 57) {
            return Err(UserRegionError::InvalidAddressWidth);
        }
        if self.regions.iter().all(Option::is_some) {
            return Err(UserRegionError::Capacity);
        }
        let page_size = crate::paging::PAGE_SIZE;
        let length = requested_length
            .checked_add(page_size - 1)
            .ok_or(UserRegionError::AddressOverflow)?
            & !(page_size - 1);
        let mut candidate = USER_ANONYMOUS_MAP_START;
        loop {
            let end = candidate
                .checked_add(length)
                .ok_or(UserRegionError::AddressOverflow)?;
            if end > USER_ANONYMOUS_MAP_END {
                return Err(UserRegionError::AnonymousAddressSpaceExhausted);
            }
            let overlap = self
                .regions
                .iter()
                .flatten()
                .filter(|region| candidate < region.end && region.start < end)
                .min_by_key(|region| region.end);
            if let Some(region) = overlap {
                candidate = region.end;
                continue;
            }
            return self.reserve(
                candidate,
                length,
                UserRegionKind::Anonymous,
                virtual_address_bits,
            );
        }
    }

    /// Release only an exact anonymous reservation; image, stack, and guard
    /// regions cannot be released through this operation.
    pub fn release_anonymous(
        &mut self,
        start: u64,
        length: u64,
    ) -> Result<UserRegion, UserRegionError> {
        if length == 0 {
            return Err(UserRegionError::EmptyRange);
        }
        if (start | length) & (crate::paging::PAGE_SIZE - 1) != 0 {
            return Err(UserRegionError::UnalignedRange);
        }
        let end = start
            .checked_add(length)
            .ok_or(UserRegionError::AddressOverflow)?;
        let slot = self.regions.iter().position(|region| {
            region.is_some_and(|region| {
                region.start == start
                    && region.end == end
                    && region.kind == UserRegionKind::Anonymous
            })
        });
        let Some(slot) = slot else {
            return Err(UserRegionError::NotAnonymousRegion);
        };
        Ok(self.regions[slot]
            .take()
            .expect("matching anonymous reservation remains present"))
    }

    pub fn regions(&self) -> impl Iterator<Item = UserRegion> + '_ {
        self.regions.iter().flatten().copied()
    }
}

impl Default for UserRegionTable {
    fn default() -> Self {
        Self::new()
    }
}

/// Maximum number of pages accepted for a process's initial user stack.
pub const MAX_INITIAL_USER_STACK_PAGES: u64 = 32;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UserProgramPrepareErrorKind {
    InvalidElf,
    RootCreation,
    RegionReservation,
    ElfLoad,
    StackGuard,
    StackAllocation,
    StackInitialization,
    InitialStackLayout,
    StackMapping,
    InvalidInitialState,
    InvalidIretFrame,
    CachePolicy(&'static str),
}

impl UserProgramPrepareErrorKind {
    pub const fn message(self) -> &'static str {
        match self {
            Self::InvalidElf => "ELF image validation failed",
            Self::RootCreation => "process root creation failed",
            Self::RegionReservation => "ELF, stack, or guard reservation failed",
            Self::ElfLoad => "ELF image could not be loaded",
            Self::StackGuard => "stack guard is not unmapped",
            Self::StackAllocation => "no frame available for the user stack",
            Self::StackInitialization => "user stack frame could not be zeroed",
            Self::InitialStackLayout => "initial stack argument layout failed",
            Self::StackMapping => "user stack page could not be mapped",
            Self::InvalidInitialState => "ELF entry or user stack failed validation",
            Self::InvalidIretFrame => "initial user IRET frame was rejected",
            Self::CachePolicy(message) => message,
        }
    }
}

/// Resources that a caller must retry cleaning up when preparation fails.
/// `process` remains owned by `roots`; `frame` is an allocated frame that was
/// not installed in that process root.
#[must_use = "retry cleanup for any process root or frame retained by this error"]
pub struct UserProgramPrepareError {
    pub kind: UserProgramPrepareErrorKind,
    pub process: Option<crate::paging::ProcessAddressSpaceHandle>,
    pub frame: Option<crate::frame::Frame>,
}

impl UserProgramPrepareError {
    /// Retry reclaiming every resource retained by this failure.
    pub fn cleanup<M: crate::paging::CandidatePageTableMemory>(
        mut self,
        roots: &mut crate::paging::ProcessAddressSpaceRoots<'_, '_, '_, M>,
        allocator: &mut crate::frame::FrameAllocator,
    ) -> Result<(), Self> {
        if let Some(process) = self.process.take()
            && roots.destroy(allocator, process).is_err()
        {
            self.process = Some(process);
            return Err(self);
        }
        if let Some(frame) = self.frame.take()
            && let Err(error) = allocator.deallocate(frame)
        {
            self.frame = Some(error.frame);
            return Err(self);
        }
        Ok(())
    }
}

impl core::fmt::Debug for UserProgramPrepareError {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("UserProgramPrepareError")
            .field("kind", &self.kind)
            .field("process_retained", &self.process.is_some())
            .field("frame_retained", &self.frame.is_some())
            .finish()
    }
}

/// A loaded ELF image and its validated initial Ring 3 entry state.
pub struct PreparedUserProgram {
    pub process: crate::paging::ProcessAddressSpaceHandle,
    pub regions: UserRegionTable,
    pub user_frame: crate::syscall::ValidatedUserIretFrame,
}

fn cleanup_failed_user_program<M: crate::paging::CandidatePageTableMemory>(
    roots: &mut crate::paging::ProcessAddressSpaceRoots<'_, '_, '_, M>,
    allocator: &mut crate::frame::FrameAllocator,
    process: crate::paging::ProcessAddressSpaceHandle,
    kind: UserProgramPrepareErrorKind,
    frame: Option<crate::frame::Frame>,
) -> UserProgramPrepareError {
    let retained_process = roots.destroy(allocator, process).err().map(|_| process);
    let retained_frame = frame.and_then(|frame| match allocator.deallocate(frame) {
        Ok(()) => None,
        Err(error) => Some(error.frame),
    });
    UserProgramPrepareError {
        kind,
        process: retained_process,
        frame: retained_frame,
    }
}

/// Maximum argument/environment entries on the initial stack.
pub const MAX_INITIAL_ARGS: usize = 16;
/// Maximum bytes in one argument/environment string, excluding NUL.
pub const MAX_INITIAL_ARG_BYTES: usize = 255;

/// Computed initial-stack layout for argv/environment placement. Pure
/// arithmetic over the stack extent; see `layout_initial_stack`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InitialStackLayout {
    pub rsp: u64,
    pub argv_ptrs: [u64; MAX_INITIAL_ARGS],
    pub argc: usize,
    pub env_ptrs: [u64; MAX_INITIAL_ARGS],
    pub envc: usize,
}

/// Lay out `argc`, argv pointers, NULL, envp pointers, NULL, and the empty
/// auxv terminator below NUL-terminated strings packed from the stack top
/// (argv strings first, then environment strings). The returned `rsp` is
/// 16-byte aligned and at least `stack_base`. Empty inputs still produce
/// the four-word header so entry code can always parse the layout.
pub fn layout_initial_stack(
    stack_base: u64,
    stack_top: u64,
    argv: &[&[u8]],
    envp: &[&[u8]],
) -> Result<InitialStackLayout, crate::syscall::SyscallError> {
    use crate::syscall::SyscallError;

    if argv.len() > MAX_INITIAL_ARGS || envp.len() > MAX_INITIAL_ARGS {
        return Err(SyscallError::TooBig);
    }
    if stack_top < stack_base || !stack_top.is_multiple_of(16) {
        return Err(SyscallError::InvalidArgument);
    }
    let mut layout = InitialStackLayout {
        rsp: 0,
        argv_ptrs: [0; MAX_INITIAL_ARGS],
        argc: argv.len(),
        env_ptrs: [0; MAX_INITIAL_ARGS],
        envc: envp.len(),
    };
    let mut cursor = stack_top;
    for (index, text) in argv.iter().enumerate() {
        layout.argv_ptrs[index] = place_stack_string(&mut cursor, text)?;
    }
    for (index, text) in envp.iter().enumerate() {
        layout.env_ptrs[index] = place_stack_string(&mut cursor, text)?;
    }
    let header_words = 1 + layout.argc + 1 + layout.envc + 1 + 1;
    let header_bytes = (header_words * 8) as u64;
    let header_start = cursor
        .checked_sub(header_bytes)
        .ok_or(SyscallError::TooBig)?;
    let rsp = header_start & !15;
    if rsp < stack_base {
        return Err(SyscallError::TooBig);
    }
    layout.rsp = rsp;
    Ok(layout)
}

fn place_stack_string(cursor: &mut u64, text: &[u8]) -> Result<u64, crate::syscall::SyscallError> {
    use crate::syscall::SyscallError;

    if text.len() > MAX_INITIAL_ARG_BYTES || text.contains(&0) {
        return Err(SyscallError::InvalidArgument);
    }
    *cursor = cursor
        .checked_sub(text.len() as u64 + 1)
        .ok_or(SyscallError::TooBig)?;
    Ok(*cursor)
}

/// Write a computed layout into the new process stack through checked
/// frame-token copies. Returns `Err` on any copy failure.
#[allow(clippy::too_many_arguments)]
fn write_initial_stack<M, U>(
    roots: &mut crate::paging::ProcessAddressSpaceRoots<'_, '_, '_, M>,
    process: crate::paging::ProcessAddressSpaceHandle,
    layout: &InitialStackLayout,
    argv: &[&[u8]],
    envp: &[&[u8]],
    user_memory: &mut U,
) -> Result<(), ()>
where
    M: crate::paging::CandidatePageTableMemory,
    U: crate::paging::UserFrameMemory,
{
    for (text, address) in argv
        .iter()
        .zip(layout.argv_ptrs.iter().take(layout.argc))
        .chain(envp.iter().zip(layout.env_ptrs.iter().take(layout.envc)))
    {
        let mut buffer = [0u8; MAX_INITIAL_ARG_BYTES + 1];
        buffer[..text.len()].copy_from_slice(text);
        // SAFETY: Destination lies inside the freshly mapped stack of the
        // new process root; copy_to_user preflights range and writability.
        match unsafe {
            roots.copy_to_user(process, *address, &buffer[..text.len() + 1], user_memory)
        } {
            Ok(copied) if copied == text.len() + 1 => {}
            _ => return Err(()),
        }
    }
    let mut words = [0u64; 1 + MAX_INITIAL_ARGS + 1 + MAX_INITIAL_ARGS + 1 + 1];
    words[0] = layout.argc as u64;
    words[1..1 + layout.argc].copy_from_slice(&layout.argv_ptrs[..layout.argc]);
    let env_start = 1 + layout.argc + 1;
    words[env_start..env_start + layout.envc].copy_from_slice(&layout.env_ptrs[..layout.envc]);
    let word_count = env_start + layout.envc + 1 + 1;
    for (index, word) in words[..word_count].iter().enumerate() {
        let address = layout.rsp + (index as u64) * 8;
        // SAFETY: Header words lie inside the mapped stack below the strings.
        match unsafe { roots.copy_to_user(process, address, &word.to_le_bytes(), user_memory) } {
            Ok(8) => {}
            _ => return Err(()),
        }
    }
    Ok(())
}

/// Load a static ELF image into a fresh process root and prepare its guarded,
/// zero-filled initial user stack. All limits are explicit and failures return
/// any root or frame whose ownership could not be reclaimed. The initial
/// stack carries an empty argv/environment layout (argc = envc = 0).
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn prepare_user_program<M, U, F>(
    roots: &mut crate::paging::ProcessAddressSpaceRoots<'_, '_, '_, M>,
    allocator: &mut crate::frame::FrameAllocator,
    user_memory: &mut U,
    image_bytes: &[u8],
    stack_base: u64,
    stack_pages: u64,
    guard_pages: u64,
    physical_address_bits: u8,
    virtual_address_bits: u8,
    user_code_selector: u16,
    user_data_selector: u16,
    select_cache: &mut F,
) -> Result<PreparedUserProgram, UserProgramPrepareError>
where
    M: crate::paging::CandidatePageTableMemory,
    U: crate::paging::UserFrameMemory,
    F: FnMut(
        crate::paging::ValidatedMappingRange,
    ) -> Result<crate::paging::SelectedCacheAttributes, &'static str>,
{
    prepare_user_program_with_args(
        roots,
        allocator,
        user_memory,
        image_bytes,
        stack_base,
        stack_pages,
        guard_pages,
        physical_address_bits,
        virtual_address_bits,
        user_code_selector,
        user_data_selector,
        select_cache,
        &[],
        &[],
    )
}

/// Like [`prepare_user_program`], but also writes `argv`/`environment`
/// strings and the header layout described in `layout_initial_stack`.
/// Strings are copied by value semantics: callers pass owned slices that
/// outlive the call (the dispatch staging buffers).
#[allow(clippy::too_many_arguments)]
pub fn prepare_user_program_with_args<M, U, F>(
    roots: &mut crate::paging::ProcessAddressSpaceRoots<'_, '_, '_, M>,
    allocator: &mut crate::frame::FrameAllocator,
    user_memory: &mut U,
    image_bytes: &[u8],
    stack_base: u64,
    stack_pages: u64,
    guard_pages: u64,
    physical_address_bits: u8,
    virtual_address_bits: u8,
    user_code_selector: u16,
    user_data_selector: u16,
    select_cache: &mut F,
    argv: &[&[u8]],
    envp: &[&[u8]],
) -> Result<PreparedUserProgram, UserProgramPrepareError>
where
    M: crate::paging::CandidatePageTableMemory,
    U: crate::paging::UserFrameMemory,
    F: FnMut(
        crate::paging::ValidatedMappingRange,
    ) -> Result<crate::paging::SelectedCacheAttributes, &'static str>,
{
    use crate::paging::{validate_mapping_range, PagePermissions, PAGE_SIZE};

    let image = crate::elf::Elf64Image::parse(image_bytes, virtual_address_bits).map_err(|_| {
        UserProgramPrepareError {
            kind: UserProgramPrepareErrorKind::InvalidElf,
            process: None,
            frame: None,
        }
    })?;
    if stack_pages == 0 || stack_pages > MAX_INITIAL_USER_STACK_PAGES || guard_pages == 0 {
        return Err(UserProgramPrepareError {
            kind: UserProgramPrepareErrorKind::RegionReservation,
            process: None,
            frame: None,
        });
    }
    let process = match roots.create(allocator) {
        Ok(process) => process,
        Err(failure) => {
            let frame = failure.frame;
            let frame = frame.and_then(|frame| match allocator.deallocate(frame) {
                Ok(()) => None,
                Err(error) => Some(error.frame),
            });
            return Err(UserProgramPrepareError {
                kind: UserProgramPrepareErrorKind::RootCreation,
                process: None,
                frame,
            });
        }
    };
    let mut regions = UserRegionTable::new();
    let stack_layout = match regions.reserve_elf_layout(
        &image,
        stack_base,
        stack_pages,
        guard_pages,
        virtual_address_bits,
    ) {
        Ok(layout) => layout,
        Err(_) => {
            return Err(cleanup_failed_user_program(
                roots,
                allocator,
                process,
                UserProgramPrepareErrorKind::RegionReservation,
                None,
            ));
        }
    };
    if let Err(failure) =
        image.load_into_process_root(roots, allocator, process, user_memory, &mut *select_cache)
    {
        return Err(cleanup_failed_user_program(
            roots,
            allocator,
            process,
            UserProgramPrepareErrorKind::ElfLoad,
            failure.frame,
        ));
    }

    let mut guard_probe = [0u8; 1];
    // SAFETY: The scratch byte is kernel stack storage, disjoint from user frames.
    // The reserved guard range must have no mapped user backing.
    match unsafe {
        roots.copy_from_user(
            process,
            stack_layout.guard_region().start(),
            &mut guard_probe,
            user_memory,
        )
    } {
        Err(failure) if matches!(failure.cause, crate::paging::ProcessUserCopyError::Unmapped) => {}
        _ => {
            return Err(cleanup_failed_user_program(
                roots,
                allocator,
                process,
                UserProgramPrepareErrorKind::StackGuard,
                None,
            ));
        }
    }

    for offset in (0..stack_layout.stack_region().length()).step_by(PAGE_SIZE as usize) {
        let frame = match allocator.allocate() {
            Some(frame) => frame,
            None => {
                return Err(cleanup_failed_user_program(
                    roots,
                    allocator,
                    process,
                    UserProgramPrepareErrorKind::StackAllocation,
                    None,
                ));
            }
        };
        let zero_result = crate::paging::zero_user_frame(&frame, user_memory);
        if zero_result.is_err() {
            return Err(cleanup_failed_user_program(
                roots,
                allocator,
                process,
                UserProgramPrepareErrorKind::StackInitialization,
                Some(frame),
            ));
        }
        let Some(virtual_address) = stack_layout.stack_region().start().checked_add(offset) else {
            return Err(cleanup_failed_user_program(
                roots,
                allocator,
                process,
                UserProgramPrepareErrorKind::StackMapping,
                Some(frame),
            ));
        };
        let mapping = match validate_mapping_range(
            virtual_address,
            frame.address(),
            PAGE_SIZE,
            PagePermissions {
                writable: true,
                executable: false,
                user_accessible: true,
            },
            Some(physical_address_bits),
            virtual_address_bits,
        ) {
            Ok(mapping) => mapping,
            Err(_) => {
                return Err(cleanup_failed_user_program(
                    roots,
                    allocator,
                    process,
                    UserProgramPrepareErrorKind::StackMapping,
                    Some(frame),
                ));
            }
        };
        let cache_attributes = match select_cache(mapping) {
            Ok(attributes) => attributes,
            Err(message) => {
                return Err(cleanup_failed_user_program(
                    roots,
                    allocator,
                    process,
                    UserProgramPrepareErrorKind::CachePolicy(message),
                    Some(frame),
                ));
            }
        };
        let mapping_result =
            roots.map_user_page(allocator, process, frame, mapping, cache_attributes);
        if let Err(failure) = mapping_result {
            return Err(cleanup_failed_user_program(
                roots,
                allocator,
                process,
                UserProgramPrepareErrorKind::StackMapping,
                Some(failure.frame),
            ));
        }
    }

    let initial_stack_pointer = match layout_initial_stack(
        stack_layout.stack_region().start(),
        stack_layout.stack_pointer(),
        argv,
        envp,
    ) {
        Ok(layout) => {
            if write_initial_stack(roots, process, &layout, argv, envp, user_memory).is_err() {
                return Err(cleanup_failed_user_program(
                    roots,
                    allocator,
                    process,
                    UserProgramPrepareErrorKind::InitialStackLayout,
                    None,
                ));
            }
            layout.rsp
        }
        Err(_) => {
            return Err(cleanup_failed_user_program(
                roots,
                allocator,
                process,
                UserProgramPrepareErrorKind::InitialStackLayout,
                None,
            ))
        }
    };

    if roots
        .validate_initial_user_state(process, image.entry_point(), initial_stack_pointer)
        .is_err()
    {
        return Err(cleanup_failed_user_program(
            roots,
            allocator,
            process,
            UserProgramPrepareErrorKind::InvalidInitialState,
            None,
        ));
    }
    let raw_frame = crate::syscall::UserIretFrame {
        instruction_pointer: image.entry_point(),
        code_selector: u64::from(user_code_selector),
        flags: crate::syscall::SAFE_USER_RFLAGS,
        stack_pointer: initial_stack_pointer,
        stack_selector: u64::from(user_data_selector),
    };
    let user_frame = match crate::syscall::sanitize_user_iret_frame(raw_frame, virtual_address_bits)
    {
        Ok(frame) => frame,
        Err(_) => {
            return Err(cleanup_failed_user_program(
                roots,
                allocator,
                process,
                UserProgramPrepareErrorKind::InvalidIretFrame,
                None,
            ));
        }
    };

    Ok(PreparedUserProgram {
        process,
        regions,
        user_frame,
    })
}

fn validate_user_region_range(
    start: u64,
    length: u64,
    virtual_address_bits: u8,
) -> Result<(), UserRegionError> {
    if !matches!(virtual_address_bits, 48 | 57) {
        return Err(UserRegionError::InvalidAddressWidth);
    }
    if length == 0 {
        return Err(UserRegionError::EmptyRange);
    }
    let page_size = crate::paging::PAGE_SIZE;
    if (start | length) & (page_size - 1) != 0 {
        return Err(UserRegionError::UnalignedRange);
    }
    let end = start
        .checked_add(length)
        .ok_or(UserRegionError::AddressOverflow)?;
    let lower_half_end = 1u64 << (virtual_address_bits - 1);
    if start >= lower_half_end
        || end > lower_half_end
        || !crate::memory::is_canonical_virtual_address(start, virtual_address_bits)
        || !crate::memory::is_canonical_virtual_address(end - 1, virtual_address_bits)
    {
        return Err(UserRegionError::NonCanonicalRange);
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProcessState {
    Running,
    Exited(i32),
}

/// A nonblocking observation of a child. `try_wait` reaps an exited child; `peek_wait` does not.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WaitResult {
    Running { pid: ProcessId },
    Exited { pid: ProcessId, status: i32 },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProcessTableError {
    Capacity,
    InitialProcessAlreadyExists,
    InvalidProcess,
    InvalidParent,
    ParentExited,
    AlreadyExited,
    NoChild,
    ChildStillRunning,
    BadFileDescriptor,
    DescriptorTableFull,
    ProcessIdExhausted,
    InvalidFileMode,
    FileOffsetOverflow,
    InvalidCwdPath,
    InvalidSignal,
    PipeTableFull,
    /// The named process group does not exist or is not led by the
    /// named leader process.
    InvalidProcessGroup,
    /// The caller may not act on the target (not a child/self, or may
    /// not signal any member of the group).
    PermissionDenied,
    /// A pipe read found the ring empty while write descriptions
    /// remain: data may arrive later (maps to `-EAGAIN`).
    PipeEmpty,
    /// A pipe write found no ring space while read descriptions
    /// remain: space may free later (maps to `-EAGAIN`).
    PipeFull,
    /// A pipe write found no read descriptions remain (maps to
    /// `-EPIPE`).
    PipeClosed,
}

/// Storage backend an open file description refers to. Node IDs are opaque
/// backend-local values (an RWFS inode index or a RamFs node index); this
/// table tracks identity and offset only and never interprets the node.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FileBackend {
    Rwfs,
    RamFs,
    /// Read end of a kernel pipe; `node` is the pipe slot index.
    PipeRead,
    /// Write end of a kernel pipe; `node` is the pipe slot index.
    PipeWrite,
}

/// Backend-local identity resolved for a new open file description.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FileIdentity {
    pub backend: FileBackend,
    pub node: u64,
    pub node_generation: u64,
    /// Managed disk slot for RWFS; zero for other backends.
    pub volume: u32,
}

/// Maximum simultaneously live kernel pipes across all processes.
pub const MAX_PIPES: usize = 8;
/// Byte capacity of one pipe ring buffer. Nonblocking semantics: reads
/// return currently buffered bytes, `0` only at true EOF (every write
/// description closed), and `PipeEmpty` while writers remain;
/// writes accept what fits, `PipeFull` when the ring has no space,
/// and `PipeClosed` once no read descriptions remain.
pub const PIPE_CAPACITY: usize = 4096;

const _: () = assert!(PIPE_CAPACITY.is_power_of_two());

/// One bounded kernel pipe: a byte ring plus live-description counts per
/// end. A slot is freed when both counts reach zero (every write/read
/// description closed, duplicated, inherited, or process-exited).
#[derive(Clone, Copy)]
struct PipeState {
    buffer: [u8; PIPE_CAPACITY],
    read_pos: usize,
    len: usize,
    read_refs: usize,
    write_refs: usize,
}

impl PipeState {
    const EMPTY: Self = Self {
        buffer: [0; PIPE_CAPACITY],
        read_pos: 0,
        len: 0,
        read_refs: 0,
        write_refs: 0,
    };
}

/// Snapshot of one open file description: the shared state behind every
/// descriptor duplicated or inherited from the same `open`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OpenFileDescription {
    pub backend: FileBackend,
    pub node: u64,
    pub node_generation: u64,
    /// Managed disk slot owning the RWFS volume for `FileBackend::Rwfs`
    /// descriptions (mount routing identity; survives `dup`/inheritance).
    /// Zero for non-RWFS backends, which never route by volume.
    pub volume: u32,
    pub offset: u64,
    pub readable: bool,
    pub writable: bool,
}

/// Maximum simultaneously live open file descriptions across all processes.
/// Descriptors are capped at `MAX_PROCESSES * MAX_PROCESS_DESCRIPTORS`, so
/// this bound can only be hit through a reference leak, never legitimately.
pub const MAX_OPEN_FILE_DESCRIPTIONS: usize = 64;

/// Maximum byte length of a per-process current-directory path, excluding NUL.
pub const MAX_PROCESS_CWD_BYTES: usize = 255;

#[derive(Clone, Copy)]
struct OpenDescriptionRecord {
    description: OpenFileDescription,
    references: usize,
}

/// One per-process descriptor slot. File slots hold an index into the
/// table-owned open-description array, so `dup` and spawn inheritance share
/// offset and mode while closing one handle only drops its reference.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ProcessDescriptor {
    Console(crate::syscall::ConsoleStream),
    File(usize),
}

/// Normalized absolute current-directory path owned by one process record.
/// Stored as bytes (not a backend node ID) so resolution stays
/// backend-neutral; dispatchers resolve it against the default root
/// filesystem at each relative-path syscall.
#[derive(Clone, Copy)]
struct ProcessCwd {
    path: [u8; MAX_PROCESS_CWD_BYTES + 1],
    len: usize,
}

impl ProcessCwd {
    const ROOT: Self = Self {
        path: [0; MAX_PROCESS_CWD_BYTES + 1],
        len: 1,
    };

    fn new() -> Self {
        let mut cwd = Self::ROOT;
        cwd.path[0] = b'/';
        cwd
    }

    fn as_slice(&self) -> &[u8] {
        &self.path[..self.len]
    }

    /// Accept only an already-normalized absolute path: leading `/`, no NUL,
    /// no empty/`.`/`..` components, and no trailing slash except for `/`.
    /// The `chdir` dispatcher normalizes user input before calling this.
    fn set(&mut self, path: &[u8]) -> Result<(), ProcessTableError> {
        validate_cwd_path(path)?;
        self.set_normalized(path);
        Ok(())
    }

    /// Store a path whose normalization `normalize_cwd` has already
    /// post-validated, skipping the identical re-validation `set` runs.
    fn set_normalized(&mut self, path: &[u8]) {
        debug_assert!(validate_cwd_path(path).is_ok());
        let mut next = ProcessCwd {
            path: [0; MAX_PROCESS_CWD_BYTES + 1],
            len: path.len(),
        };
        next.path[..path.len()].copy_from_slice(path);
        *self = next;
    }
}

/// Normalize `path` against a normalized absolute `cwd` into an absolute
/// path satisfying `validate_cwd_path`. Relative paths start from `cwd`;
/// `.` and empty components are dropped, `..` pops one component (staying
/// at root when empty). Pure byte arithmetic — no filesystem access; the
/// caller resolves the result to prove it names a directory.
pub fn normalize_cwd(
    cwd: &[u8],
    path: &[u8],
) -> Result<([u8; MAX_PROCESS_CWD_BYTES + 1], usize), ProcessTableError> {
    validate_cwd_path(cwd)?;
    if path.is_empty() || path.contains(&0) {
        return Err(ProcessTableError::InvalidCwdPath);
    }
    let mut out = [0u8; MAX_PROCESS_CWD_BYTES + 1];
    let mut out_len = 0usize;
    // Seed with cwd components for relative paths.
    let sources: [&[u8]; 2] = if path.starts_with(b"/") {
        [b"", path]
    } else {
        [cwd, path]
    };
    for source in sources {
        for component in source.split(|byte| *byte == b'/') {
            if component.is_empty() || component == b"." {
                continue;
            }
            if component == b".." {
                // Pop to the previous slash; root stays root.
                if out_len > 1 {
                    let mut cut = out_len - 1;
                    while cut > 0 && out[cut] != b'/' {
                        cut -= 1;
                    }
                    out_len = if cut == 0 { 1 } else { cut };
                    if out_len == 1 {
                        out[0] = b'/';
                    }
                }
                continue;
            }
            if out_len == 0 {
                out[0] = b'/';
                out_len = 1;
            }
            let needed = out_len + usize::from(out_len > 1) + component.len();
            if needed > MAX_PROCESS_CWD_BYTES {
                return Err(ProcessTableError::InvalidCwdPath);
            }
            if out_len > 1 {
                out[out_len] = b'/';
                out_len += 1;
            }
            out[out_len..out_len + component.len()].copy_from_slice(component);
            out_len += component.len();
        }
    }
    if out_len == 0 {
        out[0] = b'/';
        out_len = 1;
    }
    validate_cwd_path(&out[..out_len])?;
    Ok((out, out_len))
}

/// Shared rule for normalized absolute paths: non-empty, at most
/// `max_len` bytes, leading `/`, no trailing slash except for `/`, and no
/// empty/`.`/`..`/NUL components. Used for process cwds and account homes.
pub(crate) fn validate_absolute_normalized_path(path: &[u8], max_len: usize) -> bool {
    if path.is_empty() || path.len() > max_len || path[0] != b'/' {
        return false;
    }
    if path == b"/" {
        return true;
    }
    if path.len() > 1 && path[path.len() - 1] == b'/' {
        return false;
    }
    for component in path[1..].split(|byte| *byte == b'/') {
        if component.is_empty() || component == b"." || component == b".." || component.contains(&0)
        {
            return false;
        }
    }
    true
}

fn validate_cwd_path(path: &[u8]) -> Result<(), ProcessTableError> {
    if validate_absolute_normalized_path(path, MAX_PROCESS_CWD_BYTES) {
        Ok(())
    } else {
        Err(ProcessTableError::InvalidCwdPath)
    }
}

/// One live process record as reported by [`ProcessTable::snapshot`]
/// (the `list_processes` syscall surface).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ProcessSnapshot {
    pub pid: ProcessId,
    pub parent: ProcessId,
    pub state: ProcessState,
}

/// Root credentials assigned to the kernel-created initial process until
/// login/`sudo` dispatch reassigns a verified identity. Re-export of the
/// single definition in `permissions`.
pub use crate::permissions::ROOT_CREDENTIALS;

#[derive(Clone, Copy)]
struct ProcessRecord {
    pid: ProcessId,
    parent: ProcessId,
    state: ProcessState,
    descriptors: [Option<ProcessDescriptor>; MAX_PROCESS_DESCRIPTORS],
    cwd: ProcessCwd,
    credentials: crate::permissions::Credentials,
    /// Pending-signal bitmask (bit `s` = signal `s` awaiting delivery at
    /// the process's next syscall boundary). All v1 signals default to
    /// termination; there are no handlers or masks yet.
    pending_signals: u32,
    /// Process-group leader's pid. Spawn inherits the parent's group;
    /// a process leads its own group when this equals its pid.
    process_group: u64,
}

fn initial_console_descriptors() -> [Option<ProcessDescriptor>; MAX_PROCESS_DESCRIPTORS] {
    let mut descriptors = [None; MAX_PROCESS_DESCRIPTORS];
    descriptors[1] = Some(ProcessDescriptor::Console(
        crate::syscall::ConsoleStream::Stdout,
    ));
    descriptors[2] = Some(ProcessDescriptor::Console(
        crate::syscall::ConsoleStream::Stderr,
    ));
    descriptors
}

/// Bounded, allocation-free process lifecycle records for the first user slice.
///
/// Exited records remain waitable zombies until their parent calls `try_wait`.
/// If a parent exits first, its children are reparented to the kernel supervisor,
/// which must release task and address-space resources before reaping adopted
/// zombies. This table owns per-process descriptors (console streams and shared
/// open file descriptions), each process's current directory and credentials,
/// and descriptor reference counts; storage contents and address spaces live
/// elsewhere. Callers opening files must have already resolved and validated the
/// backend node — this layer tracks identity, mode, and offset only.
pub struct ProcessTable {
    records: [Option<ProcessRecord>; MAX_PROCESSES],
    descriptions: [Option<OpenDescriptionRecord>; MAX_OPEN_FILE_DESCRIPTIONS],
    pipes: [Option<PipeState>; MAX_PIPES],
    next_pid: Option<u64>,
}

impl ProcessTable {
    pub const fn new() -> Self {
        Self {
            records: [None; MAX_PROCESSES],
            descriptions: [None; MAX_OPEN_FILE_DESCRIPTIONS],
            pipes: [None; MAX_PIPES],
            next_pid: Some(1),
        }
    }

    /// Register the one boot-created process under the kernel supervisor.
    pub fn create_initial(&mut self) -> Result<ProcessId, ProcessTableError> {
        if self
            .records
            .iter()
            .flatten()
            .any(|record| record.parent == KERNEL_PROCESS_ID)
        {
            return Err(ProcessTableError::InitialProcessAlreadyExists);
        }
        self.insert(
            KERNEL_PROCESS_ID,
            initial_console_descriptors(),
            ProcessCwd::new(),
            ROOT_CREDENTIALS,
            None,
        )
    }

    /// Register a child of a currently running process.
    pub fn spawn(&mut self, parent: ProcessId) -> Result<ProcessId, ProcessTableError> {
        let parent_record = self
            .record(parent)
            .ok_or(ProcessTableError::InvalidParent)?;
        if parent_record.state != ProcessState::Running {
            return Err(ProcessTableError::ParentExited);
        }
        self.insert(
            parent,
            parent_record.descriptors,
            parent_record.cwd,
            parent_record.credentials,
            Some(parent_record.process_group),
        )
    }

    /// Record an exit status and reparent children to the kernel supervisor.
    /// Adopted zombies remain waitable until the supervisor has released their
    /// task and address-space resources and explicitly reaps them.
    pub fn exit(&mut self, pid: ProcessId, status: i32) -> Result<(), ProcessTableError> {
        let index = self
            .records
            .iter()
            .position(|record| record.is_some_and(|record| record.pid == pid))
            .ok_or(ProcessTableError::InvalidProcess)?;
        let released = {
            let record = self.records[index]
                .as_mut()
                .expect("process slot was found");
            if record.state != ProcessState::Running {
                return Err(ProcessTableError::AlreadyExited);
            }
            record.state = ProcessState::Exited(status);
            let released = record.descriptors;
            record.descriptors = [None; MAX_PROCESS_DESCRIPTORS];
            released
        };
        for child in self.records.iter_mut().flatten() {
            if child.parent == pid {
                child.parent = KERNEL_PROCESS_ID;
            }
        }
        for slot in released.iter().flatten() {
            if let ProcessDescriptor::File(description) = slot {
                self.release_description(*description);
            }
        }
        Ok(())
    }

    /// Inspect a matching child without consuming an exited record.
    ///
    /// `child_pid == 0` selects any child, preferring the lowest-PID exited child.
    /// This split lets callers validate/copy exit status before reaping a zombie.
    pub fn peek_wait(
        &self,
        parent: ProcessId,
        child_pid: u64,
    ) -> Result<WaitResult, ProcessTableError> {
        if parent != KERNEL_PROCESS_ID {
            let parent_record = self
                .record(parent)
                .ok_or(ProcessTableError::InvalidParent)?;
            if parent_record.state != ProcessState::Running {
                return Err(ProcessTableError::ParentExited);
            }
        }

        let mut found_child = false;
        let mut running: Option<ProcessId> = None;
        let mut exited: Option<(ProcessId, i32)> = None;
        for record in self.records.iter().flatten().filter(|record| {
            record.parent == parent && (child_pid == 0 || record.pid.as_u64() == child_pid)
        }) {
            found_child = true;
            match record.state {
                ProcessState::Running => {
                    if running.is_none_or(|pid| record.pid < pid) {
                        running = Some(record.pid);
                    }
                }
                ProcessState::Exited(status) => {
                    if exited.is_none_or(|(pid, _)| record.pid < pid) {
                        exited = Some((record.pid, status));
                    }
                }
            }
        }

        if let Some((pid, status)) = exited {
            return Ok(WaitResult::Exited { pid, status });
        }
        if let Some(pid) = running {
            return Ok(WaitResult::Running { pid });
        }
        if found_child {
            unreachable!("a matching child must be running or exited");
        }
        Err(ProcessTableError::NoChild)
    }

    /// Reap one specific exited child after its status has been consumed.
    pub fn reap_exited(
        &mut self,
        parent: ProcessId,
        child_pid: ProcessId,
    ) -> Result<WaitResult, ProcessTableError> {
        let result = self.peek_wait(parent, child_pid.as_u64())?;
        let WaitResult::Exited { pid, status } = result else {
            return Err(ProcessTableError::ChildStillRunning);
        };
        let index = self
            .records
            .iter()
            .position(|record| {
                record.is_some_and(|record| record.pid == pid && record.parent == parent)
            })
            .ok_or(ProcessTableError::NoChild)?;
        self.records[index] = None;
        Ok(WaitResult::Exited { pid, status })
    }

    /// Inspect or reap a matching child without blocking.
    ///
    /// `child_pid == 0` selects any child, preferring the lowest-PID exited child.
    pub fn try_wait(
        &mut self,
        parent: ProcessId,
        child_pid: u64,
    ) -> Result<WaitResult, ProcessTableError> {
        let result = self.peek_wait(parent, child_pid)?;
        if let WaitResult::Exited { pid, .. } = result {
            let _ = self.reap_exited(parent, pid)?;
        }
        Ok(result)
    }

    pub fn state(&self, pid: ProcessId) -> Option<ProcessState> {
        self.record(pid).map(|record| record.state)
    }

    /// Snapshot every live record (running and exited-but-unreaped) into
    /// `out` in slot order, returning the count written. Kernel `ps`
    /// support: the table is fixed-capacity, so a caller buffer with fewer
    /// than `MAX_PROCESSES` slots sees only the written prefix.
    pub fn snapshot(&self, out: &mut [ProcessSnapshot]) -> usize {
        let mut count = 0usize;
        for record in self.records.iter().flatten() {
            if count >= out.len() {
                break;
            }
            out[count] = ProcessSnapshot {
                pid: record.pid,
                parent: record.parent,
                state: record.state,
            };
            count += 1;
        }
        count
    }

    pub fn live_records(&self) -> usize {
        self.records.iter().flatten().count()
    }

    fn descriptor_entry(&self, pid: ProcessId, descriptor: u64) -> Option<ProcessDescriptor> {
        let descriptor = usize::try_from(descriptor).ok()?;
        self.record(pid)?
            .descriptors
            .get(descriptor)
            .copied()
            .flatten()
    }

    /// Resolve one live descriptor to its bounded console-stream target.
    /// File descriptors return `None` here; use [`Self::file_description`].
    pub fn descriptor_stream(
        &self,
        pid: ProcessId,
        descriptor: u64,
    ) -> Option<crate::syscall::ConsoleStream> {
        match self.descriptor_entry(pid, descriptor) {
            Some(ProcessDescriptor::Console(stream)) => Some(stream),
            _ => None,
        }
    }

    /// Snapshot the shared open file description behind a file descriptor.
    pub fn file_description(&self, pid: ProcessId, descriptor: u64) -> Option<OpenFileDescription> {
        let ProcessDescriptor::File(index) = self.descriptor_entry(pid, descriptor)? else {
            return None;
        };
        self.descriptions
            .get(index)
            .copied()
            .flatten()
            .map(|record| record.description)
    }

    /// Open a validated backend node as a new file descriptor in the lowest
    /// free slot at or above 3, with offset 0. The caller must have resolved
    /// the node and checked its kind/permissions for `readable`/`writable`;
    /// this layer only tracks the resulting shared description.
    pub fn open_file(
        &mut self,
        pid: ProcessId,
        backend: FileBackend,
        node: u64,
        readable: bool,
        writable: bool,
    ) -> Result<u64, ProcessTableError> {
        self.open_file_with_generation(pid, backend, node, 0, readable, writable)
    }

    /// Open a backend node while preserving its generation in the shared
    /// description. Filesystems with reusable node slots use this to prevent
    /// stale descriptors from aliasing a later object at the same index.
    pub fn open_file_with_generation(
        &mut self,
        pid: ProcessId,
        backend: FileBackend,
        node: u64,
        node_generation: u64,
        readable: bool,
        writable: bool,
    ) -> Result<u64, ProcessTableError> {
        self.open_file_with_volume(
            pid,
            FileIdentity {
                backend,
                node,
                node_generation,
                volume: 0,
            },
            readable,
            writable,
        )
    }

    /// Open a backend node using its resolved identity, including its RWFS
    /// volume slot when applicable.
    pub fn open_file_with_volume(
        &mut self,
        pid: ProcessId,
        identity: FileIdentity,
        readable: bool,
        writable: bool,
    ) -> Result<u64, ProcessTableError> {
        if !readable && !writable {
            return Err(ProcessTableError::InvalidFileMode);
        }
        let index = self
            .record_index(pid)
            .ok_or(ProcessTableError::InvalidProcess)?;
        let fd_slot = {
            let record = self.records[index].as_ref().expect("located record");
            if record.state != ProcessState::Running {
                return Err(ProcessTableError::AlreadyExited);
            }
            record
                .descriptors
                .iter()
                .enumerate()
                .skip(3)
                .find_map(|(slot, descriptor)| descriptor.is_none().then_some(slot))
                .ok_or(ProcessTableError::DescriptorTableFull)?
        };
        let description_slot = self
            .descriptions
            .iter()
            .position(Option::is_none)
            .ok_or(ProcessTableError::DescriptorTableFull)?;
        self.descriptions[description_slot] = Some(OpenDescriptionRecord {
            description: OpenFileDescription {
                backend: identity.backend,
                node: identity.node,
                node_generation: identity.node_generation,
                volume: identity.volume,
                offset: 0,
                readable,
                writable,
            },
            references: 1,
        });
        self.records[index]
            .as_mut()
            .expect("located record")
            .descriptors[fd_slot] = Some(ProcessDescriptor::File(description_slot));
        Ok(fd_slot as u64)
    }

    /// Create a kernel pipe as two new descriptors in the lowest free
    /// slots at or above 3: returns `(read_fd, write_fd)`. All capacity
    /// checks (pipe slots, descriptor slots, description slots) happen
    /// before any mutation, so failure leaks nothing.
    pub fn create_pipe(&mut self, pid: ProcessId) -> Result<(u64, u64), ProcessTableError> {
        let index = self
            .record_index(pid)
            .ok_or(ProcessTableError::InvalidProcess)?;
        let pipe_slot = self
            .pipes
            .iter()
            .position(Option::is_none)
            .ok_or(ProcessTableError::PipeTableFull)?;
        let mut fd_slots = [usize::MAX; 2];
        let mut desc_slots = [usize::MAX; 2];
        {
            let record = self.records[index].as_ref().expect("located record");
            if record.state != ProcessState::Running {
                return Err(ProcessTableError::AlreadyExited);
            }
            let mut found = 0usize;
            for (slot, descriptor) in record.descriptors.iter().enumerate().skip(3) {
                if descriptor.is_none() {
                    fd_slots[found] = slot;
                    found += 1;
                    if found == 2 {
                        break;
                    }
                }
            }
            if found < 2 {
                return Err(ProcessTableError::DescriptorTableFull);
            }
        }
        {
            let mut found = 0usize;
            for (slot, description) in self.descriptions.iter().enumerate() {
                if description.is_none() {
                    desc_slots[found] = slot;
                    found += 1;
                    if found == 2 {
                        break;
                    }
                }
            }
            if found < 2 {
                return Err(ProcessTableError::DescriptorTableFull);
            }
        }
        self.pipes[pipe_slot] = Some(PipeState {
            read_refs: 1,
            write_refs: 1,
            ..PipeState::EMPTY
        });
        let node = pipe_slot as u64;
        self.descriptions[desc_slots[0]] = Some(OpenDescriptionRecord {
            description: OpenFileDescription {
                backend: FileBackend::PipeRead,
                node,
                node_generation: 0,
                volume: 0,
                offset: 0,
                readable: true,
                writable: false,
            },
            references: 1,
        });
        self.descriptions[desc_slots[1]] = Some(OpenDescriptionRecord {
            description: OpenFileDescription {
                backend: FileBackend::PipeWrite,
                node,
                node_generation: 0,
                volume: 0,
                offset: 0,
                readable: false,
                writable: true,
            },
            references: 1,
        });
        let record = self.records[index].as_mut().expect("located record");
        record.descriptors[fd_slots[0]] = Some(ProcessDescriptor::File(desc_slots[0]));
        record.descriptors[fd_slots[1]] = Some(ProcessDescriptor::File(desc_slots[1]));
        Ok((fd_slots[0] as u64, fd_slots[1] as u64))
    }

    /// Read up to `buffer.len()` bytes from a pipe read end without
    /// blocking: returns the buffered count, `0` at true EOF (no write
    /// descriptions remain), `PipeEmpty` while writers remain but the
    /// ring is empty. Wrong-end or non-pipe descriptors are
    /// `BadFileDescriptor` at this layer.
    pub fn pipe_read(
        &mut self,
        pid: ProcessId,
        descriptor: u64,
        buffer: &mut [u8],
    ) -> Result<usize, ProcessTableError> {
        let description = self
            .file_description(pid, descriptor)
            .ok_or(ProcessTableError::BadFileDescriptor)?;
        if description.backend != FileBackend::PipeRead {
            return Err(ProcessTableError::BadFileDescriptor);
        }
        if buffer.is_empty() {
            return Ok(0);
        }
        let pipe = self
            .pipes
            .get_mut(description.node as usize)
            .and_then(Option::as_mut)
            .ok_or(ProcessTableError::BadFileDescriptor)?;
        let count = buffer.len().min(pipe.len);
        if count == 0 {
            return if pipe.write_refs == 0 {
                Ok(0)
            } else {
                Err(ProcessTableError::PipeEmpty)
            };
        }
        for (slot, out) in buffer.iter_mut().take(count).enumerate() {
            *out = pipe.buffer[(pipe.read_pos + slot) & (PIPE_CAPACITY - 1)];
        }
        pipe.read_pos = (pipe.read_pos + count) & (PIPE_CAPACITY - 1);
        pipe.len -= count;
        Ok(count)
    }

    /// Write as much of `bytes` as fits in a pipe write end without
    /// blocking: returns the accepted count, `PipeFull` when the ring
    /// has no space, `PipeClosed` once no read descriptions remain.
    /// Wrong-end or non-pipe descriptors are `BadFileDescriptor` at
    /// this layer.
    pub fn pipe_write(
        &mut self,
        pid: ProcessId,
        descriptor: u64,
        bytes: &[u8],
    ) -> Result<usize, ProcessTableError> {
        let description = self
            .file_description(pid, descriptor)
            .ok_or(ProcessTableError::BadFileDescriptor)?;
        if description.backend != FileBackend::PipeWrite {
            return Err(ProcessTableError::BadFileDescriptor);
        }
        if bytes.is_empty() {
            return Ok(0);
        }
        let pipe = self
            .pipes
            .get_mut(description.node as usize)
            .and_then(Option::as_mut)
            .ok_or(ProcessTableError::BadFileDescriptor)?;
        if pipe.read_refs == 0 {
            return Err(ProcessTableError::PipeClosed);
        }
        let count = bytes.len().min(PIPE_CAPACITY - pipe.len);
        if count == 0 {
            return Err(ProcessTableError::PipeFull);
        }
        for (slot, byte) in bytes.iter().take(count).enumerate() {
            pipe.buffer[(pipe.read_pos + pipe.len + slot) & (PIPE_CAPACITY - 1)] = *byte;
        }
        pipe.len += count;
        Ok(count)
    }

    /// Advance the shared offset behind a file descriptor by `bytes` after a
    /// successful partial read/write, returning the new offset. Overflow
    /// fails without mutating the offset.
    pub fn advance_file_offset(
        &mut self,
        pid: ProcessId,
        descriptor: u64,
        bytes: u64,
    ) -> Result<u64, ProcessTableError> {
        let ProcessDescriptor::File(index) = self
            .descriptor_entry(pid, descriptor)
            .ok_or(ProcessTableError::BadFileDescriptor)?
        else {
            return Err(ProcessTableError::BadFileDescriptor);
        };
        let record = self
            .descriptions
            .get_mut(index)
            .and_then(Option::as_mut)
            .ok_or(ProcessTableError::BadFileDescriptor)?;
        let next = record
            .description
            .offset
            .checked_add(bytes)
            .ok_or(ProcessTableError::FileOffsetOverflow)?;
        record.description.offset = next;
        Ok(next)
    }

    /// Set the shared offset behind a file descriptor to an absolute
    /// position (the `seek` syscall computes whence-relative targets and
    /// passes the result here). Returns the new offset.
    pub fn set_file_offset(
        &mut self,
        pid: ProcessId,
        descriptor: u64,
        offset: u64,
    ) -> Result<u64, ProcessTableError> {
        let ProcessDescriptor::File(index) = self
            .descriptor_entry(pid, descriptor)
            .ok_or(ProcessTableError::BadFileDescriptor)?
        else {
            return Err(ProcessTableError::BadFileDescriptor);
        };
        let record = self
            .descriptions
            .get_mut(index)
            .and_then(Option::as_mut)
            .ok_or(ProcessTableError::BadFileDescriptor)?;
        record.description.offset = offset;
        Ok(offset)
    }

    /// Close one descriptor, dropping one reference to its stream or shared
    /// file description without affecting other handles.
    pub fn close_descriptor(
        &mut self,
        pid: ProcessId,
        descriptor: u64,
    ) -> Result<(), ProcessTableError> {
        let descriptor =
            usize::try_from(descriptor).map_err(|_| ProcessTableError::BadFileDescriptor)?;
        let index = self
            .record_index(pid)
            .ok_or(ProcessTableError::InvalidProcess)?;
        let entry = {
            let record = self.records[index].as_mut().expect("located record");
            if record.state != ProcessState::Running {
                return Err(ProcessTableError::AlreadyExited);
            }
            let entry = record
                .descriptors
                .get_mut(descriptor)
                .ok_or(ProcessTableError::BadFileDescriptor)?;
            entry.take().ok_or(ProcessTableError::BadFileDescriptor)?
        };
        if let ProcessDescriptor::File(description) = entry {
            self.release_description(description);
        }
        Ok(())
    }

    /// Duplicate a descriptor into the lowest free slot at or above descriptor 3.
    /// Duplicating a file descriptor shares its open description, including
    /// the offset, exactly like spawn inheritance.
    pub fn duplicate_descriptor(
        &mut self,
        pid: ProcessId,
        descriptor: u64,
    ) -> Result<u64, ProcessTableError> {
        let source = self
            .descriptor_entry(pid, descriptor)
            .ok_or(ProcessTableError::BadFileDescriptor)?;
        let index = self
            .record_index(pid)
            .ok_or(ProcessTableError::InvalidProcess)?;
        let slot = {
            let record = self.records[index].as_ref().expect("located record");
            if record.state != ProcessState::Running {
                return Err(ProcessTableError::AlreadyExited);
            }
            record
                .descriptors
                .iter()
                .enumerate()
                .skip(3)
                .find_map(|(slot, descriptor)| descriptor.is_none().then_some(slot))
                .ok_or(ProcessTableError::DescriptorTableFull)?
        };
        if let ProcessDescriptor::File(description) = source {
            self.acquire_description(description);
        }
        self.records[index]
            .as_mut()
            .expect("located record")
            .descriptors[slot] = Some(source);
        Ok(slot as u64)
    }

    /// The process's normalized absolute current-directory path.
    pub fn cwd(&self, pid: ProcessId) -> Option<&[u8]> {
        self.record(pid).map(|record| record.cwd.as_slice())
    }

    /// Replace the process's current directory with an already-normalized
    /// absolute path (see `ProcessCwd::set`). Spawn copies the parent's cwd;
    /// `exec` keeps the same record, so the cwd survives it unchanged.
    pub fn set_cwd(&mut self, pid: ProcessId, path: &[u8]) -> Result<(), ProcessTableError> {
        let index = self
            .record_index(pid)
            .ok_or(ProcessTableError::InvalidProcess)?;
        let record = self.records[index].as_mut().expect("located record");
        if record.state != ProcessState::Running {
            return Err(ProcessTableError::AlreadyExited);
        }
        record.cwd.set(path)
    }

    /// Replace the process's cwd with `normalize_cwd` output, skipping the
    /// re-validation `set_cwd` runs (the normalizer already post-validates).
    pub fn set_cwd_normalized(
        &mut self,
        pid: ProcessId,
        path: &[u8],
    ) -> Result<(), ProcessTableError> {
        let index = self
            .record_index(pid)
            .ok_or(ProcessTableError::InvalidProcess)?;
        let record = self.records[index].as_mut().expect("located record");
        if record.state != ProcessState::Running {
            return Err(ProcessTableError::AlreadyExited);
        }
        record.cwd.set_normalized(path);
        Ok(())
    }

    fn record_index(&self, pid: ProcessId) -> Option<usize> {
        self.records
            .iter()
            .position(|record| record.is_some_and(|record| record.pid == pid))
    }

    /// Credentials under which the process's filesystem operations run.
    /// Retained for exited (zombie) records until reaped, like the PID
    /// identity itself; `None` only for unknown/reaped PIDs.
    pub fn credentials(&self, pid: ProcessId) -> Option<crate::permissions::Credentials> {
        self.record(pid).map(|record| record.credentials)
    }

    /// Queue a signal for delivery at the target's next syscall boundary.
    /// The caller (kernel dispatch) owns authorization (`can_signal`); this
    /// layer only tracks the pending bit.
    /// Exited targets reject with `AlreadyExited` so dispatch can report
    /// them like missing processes.
    pub fn send_signal(&mut self, pid: ProcessId, signal: Signal) -> Result<(), ProcessTableError> {
        let index = self
            .record_index(pid)
            .ok_or(ProcessTableError::InvalidProcess)?;
        let record = self.records[index].as_mut().expect("located record");
        if record.state != ProcessState::Running {
            return Err(ProcessTableError::AlreadyExited);
        }
        record.pending_signals |= 1u32 << signal.number();
        Ok(())
    }

    /// Whether any signal is queued for `pid` (used by the sleep
    /// dispatch to wake early; delivery still happens only through
    /// `take_pending_signal` at the next syscall boundary).
    pub fn has_pending_signal(&self, pid: ProcessId) -> bool {
        self.record(pid)
            .is_some_and(|record| record.pending_signals != 0)
    }

    /// Take the lowest-numbered pending signal for `pid`, clearing its
    /// bit. `None` when nothing is pending (or the process is unknown or
    /// no longer running). Delivery itself is dispatch's job.
    pub fn take_pending_signal(&mut self, pid: ProcessId) -> Option<u32> {
        let record = self
            .records
            .iter_mut()
            .flatten()
            .find(|record| record.pid == pid)?;
        if record.state != ProcessState::Running || record.pending_signals == 0 {
            return None;
        }
        let signal = record.pending_signals.trailing_zeros();
        record.pending_signals &= !(1u32 << signal);
        Some(signal)
    }

    /// The process group `pid` belongs to (its leader's pid), if the
    /// process record exists.
    pub fn process_group(&self, pid: ProcessId) -> Option<u64> {
        self.record(pid).map(|record| record.process_group)
    }

    /// Move `target` into process group `pgid`, returning the resolved
    /// group. V1 rules, enforced here: the caller may move only itself
    /// or its own children; `pgid == 0` means the target's own pid (it
    /// becomes a group leader); any other `pgid` must name a running
    /// group leader that is also the caller's child (so a shell can
    /// group its pipeline stages under the first stage's group but a
    /// process cannot join a stranger's group). Exited targets reject
    /// with `AlreadyExited`.
    pub fn set_process_group(
        &mut self,
        caller: ProcessId,
        target: ProcessId,
        pgid: u64,
    ) -> Result<u64, ProcessTableError> {
        let caller_record = self
            .record(caller)
            .ok_or(ProcessTableError::InvalidProcess)?;
        if caller_record.state != ProcessState::Running {
            return Err(ProcessTableError::AlreadyExited);
        }
        let target_record = self
            .record(target)
            .ok_or(ProcessTableError::InvalidProcess)?;
        if target_record.state != ProcessState::Running {
            return Err(ProcessTableError::AlreadyExited);
        }
        if target != caller && target_record.parent != caller {
            return Err(ProcessTableError::PermissionDenied);
        }
        let resolved = if pgid == 0 { target.as_u64() } else { pgid };
        if resolved != target.as_u64() {
            let leader = self
                .records
                .iter()
                .flatten()
                .find(|record| record.pid.as_u64() == resolved)
                .ok_or(ProcessTableError::InvalidProcessGroup)?;
            if leader.state != ProcessState::Running
                || leader.process_group != leader.pid.as_u64()
                || leader.parent != caller
            {
                return Err(ProcessTableError::InvalidProcessGroup);
            }
        }
        let record = self
            .records
            .iter_mut()
            .flatten()
            .find(|record| record.pid == target)
            .expect("located target record");
        record.process_group = resolved;
        Ok(resolved)
    }

    /// Queue `signal` for every running member of process group `pgid`
    /// the caller may signal (`can_signal`: root, or same uid). Returns
    /// the number of members signalled. No running members is
    /// `InvalidProcess`; members existing but none permitted is
    /// `PermissionDenied` (and nothing is queued in that case).
    pub fn send_signal_to_group(
        &mut self,
        caller: ProcessId,
        pgid: u64,
        signal: Signal,
    ) -> Result<usize, ProcessTableError> {
        let caller_credentials = self
            .record(caller)
            .ok_or(ProcessTableError::InvalidProcess)?
            .credentials;
        let mut members = 0usize;
        let mut signalled = 0usize;
        for record in self.records.iter().flatten() {
            if record.process_group != pgid || record.state != ProcessState::Running {
                continue;
            }
            members += 1;
            if can_signal(caller_credentials, record.credentials) {
                signalled += 1;
            }
        }
        if members == 0 {
            return Err(ProcessTableError::InvalidProcess);
        }
        if signalled == 0 {
            return Err(ProcessTableError::PermissionDenied);
        }
        for record in self.records.iter_mut().flatten() {
            if record.process_group != pgid || record.state != ProcessState::Running {
                continue;
            }
            if can_signal(caller_credentials, record.credentials) {
                record.pending_signals |= 1u32 << signal.number();
            }
        }
        Ok(signalled)
    }

    /// Maximum source→target descriptor remaps one spawn may apply.
    pub const MAX_FD_REMAPS: usize = 8;

    /// Apply spawn-time descriptor remaps to a freshly spawned child:
    /// each `(source, target)` pair makes the child's `target`
    /// descriptor refer to whatever its inherited `source` descriptor
    /// refers to (releasing the target's previous file description).
    /// All sources are validated before any mutation, so a bad pair
    /// leaves the child unchanged; pairs apply in order, so a later
    /// pair wins when targets repeat. This is the fd-remapping
    /// primitive shell pipelines/redirection build on: the parent's
    /// descriptors are already inherited (and reference-counted) by
    /// the child record this runs on.
    pub fn apply_descriptor_remap(
        &mut self,
        pid: ProcessId,
        remaps: &[(u64, u64)],
    ) -> Result<(), ProcessTableError> {
        let index = self
            .record_index(pid)
            .ok_or(ProcessTableError::InvalidProcess)?;
        {
            let record = self.records[index].as_mut().expect("located record");
            if record.state != ProcessState::Running {
                return Err(ProcessTableError::AlreadyExited);
            }
            for &(source, target) in remaps {
                let source = usize::try_from(source)
                    .ok()
                    .filter(|source| *source < MAX_PROCESS_DESCRIPTORS)
                    .ok_or(ProcessTableError::BadFileDescriptor)?;
                let target = usize::try_from(target)
                    .ok()
                    .filter(|target| *target < MAX_PROCESS_DESCRIPTORS)
                    .ok_or(ProcessTableError::BadFileDescriptor)?;
                if source != target && record.descriptors[source].is_none() {
                    return Err(ProcessTableError::BadFileDescriptor);
                }
            }
        }
        for &(source, target) in remaps {
            let (source, target) = (source as usize, target as usize);
            if source == target {
                continue;
            }
            let source_descriptor = self.records[index]
                .as_ref()
                .expect("located record")
                .descriptors[source];
            if let Some(ProcessDescriptor::File(previous)) = self.records[index]
                .as_ref()
                .expect("located record")
                .descriptors[target]
            {
                self.release_description(previous);
            }
            if let Some(ProcessDescriptor::File(description)) = source_descriptor {
                self.acquire_description(description);
            }
            self.records[index]
                .as_mut()
                .expect("located record")
                .descriptors[target] = source_descriptor;
        }
        Ok(())
    }

    /// Apply spawn-time remaps, then close inherited descriptors above 2
    /// unless the descriptor is an explicit remap target. This prevents
    /// unrelated pipe ends from keeping a pipe readable or writable after
    /// its intended consumer or producer exits.
    pub fn apply_descriptor_remap_close_unmapped(
        &mut self,
        pid: ProcessId,
        remaps: &[(u64, u64)],
    ) -> Result<(), ProcessTableError> {
        self.apply_descriptor_remap(pid, remaps)?;
        for descriptor in 3..MAX_PROCESS_DESCRIPTORS {
            let descriptor = descriptor as u64;
            if remaps.iter().any(|&(_, target)| target == descriptor) {
                continue;
            }
            match self.close_descriptor(pid, descriptor) {
                Ok(()) | Err(ProcessTableError::BadFileDescriptor) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    /// Replace a running process's credentials. Kernel-dispatch use only
    /// (login `verify_credentials`/`sudo_exec` establishment): there is deliberately
    /// no syscall that lets a process change its own identity. Spawn copies
    /// the parent's credentials; `exec` keeps the same record, so identity
    /// survives image replacement unchanged.
    pub fn set_credentials(
        &mut self,
        pid: ProcessId,
        credentials: crate::permissions::Credentials,
    ) -> Result<(), ProcessTableError> {
        let index = self
            .record_index(pid)
            .ok_or(ProcessTableError::InvalidProcess)?;
        let record = self.records[index].as_mut().expect("located record");
        if record.state != ProcessState::Running {
            return Err(ProcessTableError::AlreadyExited);
        }
        record.credentials = credentials;
        Ok(())
    }

    fn insert(
        &mut self,
        parent: ProcessId,
        descriptors: [Option<ProcessDescriptor>; MAX_PROCESS_DESCRIPTORS],
        cwd: ProcessCwd,
        credentials: crate::permissions::Credentials,
        process_group: Option<u64>,
    ) -> Result<ProcessId, ProcessTableError> {
        let slot = self
            .records
            .iter()
            .position(Option::is_none)
            .ok_or(ProcessTableError::Capacity)?;
        let pid = self.next_pid.ok_or(ProcessTableError::ProcessIdExhausted)?;
        self.next_pid = pid.checked_add(1);
        let pid = ProcessId(pid);
        // Acquire inherited file references only after every allocation
        // above succeeded, so a failed spawn never inflates a count.
        for descriptor in descriptors.iter().flatten() {
            if let ProcessDescriptor::File(description) = descriptor {
                self.acquire_description(*description);
            }
        }
        self.records[slot] = Some(ProcessRecord {
            pid,
            parent,
            state: ProcessState::Running,
            descriptors,
            cwd,
            credentials,
            pending_signals: 0,
            process_group: process_group.unwrap_or(pid.as_u64()),
        });
        Ok(pid)
    }

    fn acquire_description(&mut self, description: usize) {
        if let Some(record) = self
            .descriptions
            .get_mut(description)
            .and_then(Option::as_mut)
        {
            record.references += 1;
        }
    }

    fn release_description(&mut self, description: usize) {
        let Some(slot) = self
            .descriptions
            .get_mut(description)
            .and_then(Option::as_mut)
        else {
            return;
        };
        slot.references = slot.references.saturating_sub(1);
        if slot.references == 0 {
            let finished = slot.description;
            *self
                .descriptions
                .get_mut(description)
                .expect("checked slot") = None;
            // A pipe end stays live while any description for it exists
            // (dup/spawn share the description and its reference count);
            // when the last description for both ends is gone the pipe
            // slot is freed for reuse.
            let pipe_slot = match finished.backend {
                FileBackend::PipeRead | FileBackend::PipeWrite => Some(finished.node as usize),
                _ => None,
            };
            if let Some(pipe_slot) = pipe_slot {
                let free_pipe = {
                    let Some(pipe) = self.pipes.get_mut(pipe_slot).and_then(Option::as_mut) else {
                        return;
                    };
                    match finished.backend {
                        FileBackend::PipeRead => pipe.read_refs = pipe.read_refs.saturating_sub(1),
                        _ => pipe.write_refs = pipe.write_refs.saturating_sub(1),
                    }
                    pipe.read_refs == 0 && pipe.write_refs == 0
                };
                if free_pipe && let Some(slot) = self.pipes.get_mut(pipe_slot) {
                    *slot = None;
                }
            }
        }
    }

    fn record(&self, pid: ProcessId) -> Option<&ProcessRecord> {
        self.records
            .iter()
            .flatten()
            .find(|record| record.pid == pid)
    }
}

impl Default for ProcessTable {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::{
        can_signal, join_path_into, FileBackend, FileIdentity, OpenFileDescription, ProcessId,
        ProcessState, ProcessTable, ProcessTableError, Signal, UserRegionError, UserRegionKind,
        UserRegionTable, WaitResult, KERNEL_PROCESS_ID, MAX_PROCESSES, MAX_PROCESS_CWD_BYTES,
        MAX_PROCESS_DESCRIPTORS, USER_ANONYMOUS_MAP_START,
    };

    #[test]
    fn child_exit_status_is_retained_until_exact_wait_reaps_it() {
        let mut processes = ProcessTable::new();
        let init = processes.create_initial().unwrap();
        let child = processes.spawn(init).unwrap();

        assert_eq!(
            processes.try_wait(init, child.as_u64()),
            Ok(WaitResult::Running { pid: child })
        );
        processes.exit(child, -17).unwrap();
        assert_eq!(processes.state(child), Some(ProcessState::Exited(-17)));
        assert_eq!(
            processes.try_wait(init, child.as_u64()),
            Ok(WaitResult::Exited {
                pid: child,
                status: -17,
            })
        );
        assert_eq!(processes.state(child), None);
        assert_eq!(
            processes.try_wait(init, child.as_u64()),
            Err(ProcessTableError::NoChild)
        );
    }

    #[test]
    fn peek_wait_keeps_a_zombie_until_status_consumption_succeeds() {
        let mut processes = ProcessTable::new();
        let parent = processes.create_initial().unwrap();
        let child = processes.spawn(parent).unwrap();
        processes.exit(child, 41).unwrap();

        assert_eq!(
            processes.peek_wait(parent, child.as_u64()),
            Ok(WaitResult::Exited {
                pid: child,
                status: 41,
            })
        );
        assert_eq!(processes.state(child), Some(ProcessState::Exited(41)));
        assert_eq!(
            processes.reap_exited(parent, child),
            Ok(WaitResult::Exited {
                pid: child,
                status: 41,
            })
        );
        assert_eq!(processes.state(child), None);
        assert_eq!(
            processes.reap_exited(parent, child),
            Err(ProcessTableError::NoChild)
        );
    }

    #[test]
    fn reaping_a_running_child_is_rejected_without_mutation() {
        let mut processes = ProcessTable::new();
        let parent = processes.create_initial().unwrap();
        let child = processes.spawn(parent).unwrap();

        assert_eq!(
            processes.reap_exited(parent, child),
            Err(ProcessTableError::ChildStillRunning)
        );
        assert_eq!(processes.state(child), Some(ProcessState::Running));
    }

    #[test]
    fn wait_any_prefers_the_lowest_pid_zombie_and_keeps_running_children() {
        let mut processes = ProcessTable::new();
        let init = processes.create_initial().unwrap();
        let first = processes.spawn(init).unwrap();
        let second = processes.spawn(init).unwrap();
        processes.exit(second, 23).unwrap();

        assert_eq!(
            processes.try_wait(init, 0),
            Ok(WaitResult::Exited {
                pid: second,
                status: 23,
            })
        );
        assert_eq!(
            processes.try_wait(init, 0),
            Ok(WaitResult::Running { pid: first })
        );
    }

    #[test]
    fn exiting_parent_reparents_exited_orphans_and_keeps_initial_waitable() {
        let mut processes = ProcessTable::new();
        let init = processes.create_initial().unwrap();
        let child = processes.spawn(init).unwrap();
        processes.exit(child, 7).unwrap();
        processes.exit(init, 0).unwrap();

        assert_eq!(processes.state(child), Some(ProcessState::Exited(7)));
        assert_eq!(
            processes.try_wait(KERNEL_PROCESS_ID, init.as_u64()),
            Ok(WaitResult::Exited {
                pid: init,
                status: 0,
            })
        );
        assert_eq!(processes.state(init), None);
        assert_eq!(
            processes.try_wait(KERNEL_PROCESS_ID, child.as_u64()),
            Ok(WaitResult::Exited {
                pid: child,
                status: 7,
            })
        );
        assert_eq!(processes.state(child), None);
    }

    #[test]
    fn running_orphan_remains_waitable_when_it_exits_after_parent() {
        let mut processes = ProcessTable::new();
        let init = processes.create_initial().unwrap();
        let child = processes.spawn(init).unwrap();
        processes.exit(init, 0).unwrap();

        assert_eq!(
            processes.try_wait(KERNEL_PROCESS_ID, init.as_u64()),
            Ok(WaitResult::Exited {
                pid: init,
                status: 0,
            })
        );
        assert_eq!(processes.state(child), Some(ProcessState::Running));

        processes.exit(child, 7).unwrap();

        assert_eq!(processes.state(child), Some(ProcessState::Exited(7)));
        assert_eq!(
            processes.try_wait(KERNEL_PROCESS_ID, child.as_u64()),
            Ok(WaitResult::Exited {
                pid: child,
                status: 7,
            })
        );
        assert_eq!(processes.state(child), None);
    }

    #[test]
    fn capacity_and_invalid_lifecycle_operations_are_explicit() {
        let mut processes = ProcessTable::new();
        assert_eq!(
            processes.spawn(KERNEL_PROCESS_ID),
            Err(ProcessTableError::InvalidParent)
        );
        let init = processes.create_initial().unwrap();
        assert_eq!(
            processes.create_initial(),
            Err(ProcessTableError::InitialProcessAlreadyExists)
        );
        let children: [Option<super::ProcessId>; MAX_PROCESSES - 1] =
            core::array::from_fn(|_| None);
        let mut children = children;
        for child in &mut children {
            *child = Some(processes.spawn(init).unwrap());
        }
        assert_eq!(processes.live_records(), MAX_PROCESSES);
        assert_eq!(processes.spawn(init), Err(ProcessTableError::Capacity));

        let child = children[0].unwrap();
        processes.exit(child, 1).unwrap();
        assert_eq!(
            processes.exit(child, 2),
            Err(ProcessTableError::AlreadyExited)
        );
        assert_eq!(processes.spawn(child), Err(ProcessTableError::ParentExited));
    }

    #[test]
    fn descriptors_start_with_console_streams_and_are_inherited_by_children() {
        use crate::syscall::ConsoleStream;

        let mut processes = ProcessTable::new();
        let parent = processes.create_initial().unwrap();
        assert_eq!(processes.descriptor_stream(parent, 0), None);
        assert_eq!(
            processes.descriptor_stream(parent, 1),
            Some(ConsoleStream::Stdout)
        );
        assert_eq!(
            processes.descriptor_stream(parent, 2),
            Some(ConsoleStream::Stderr)
        );

        let duplicate = processes.duplicate_descriptor(parent, 1).unwrap();
        assert_eq!(duplicate, 3);
        let child = processes.spawn(parent).unwrap();
        assert_eq!(
            processes.descriptor_stream(child, 1),
            Some(ConsoleStream::Stdout)
        );
        assert_eq!(
            processes.descriptor_stream(child, 3),
            Some(ConsoleStream::Stdout)
        );

        processes.close_descriptor(parent, 1).unwrap();
        assert_eq!(processes.descriptor_stream(parent, 1), None);
        assert_eq!(
            processes.descriptor_stream(parent, 3),
            Some(ConsoleStream::Stdout)
        );
        assert_eq!(
            processes.descriptor_stream(child, 1),
            Some(ConsoleStream::Stdout)
        );
    }

    #[test]
    fn descriptor_operations_reject_invalid_entries_reuse_slots_and_report_capacity() {
        let mut processes = ProcessTable::new();
        let process = processes.create_initial().unwrap();
        assert_eq!(processes.descriptor_stream(process, u64::MAX), None);
        assert_eq!(
            processes.close_descriptor(process, 0),
            Err(ProcessTableError::BadFileDescriptor)
        );
        assert_eq!(
            processes.duplicate_descriptor(process, 0),
            Err(ProcessTableError::BadFileDescriptor)
        );

        let first = processes.duplicate_descriptor(process, 1).unwrap();
        processes.close_descriptor(process, first).unwrap();
        assert_eq!(processes.descriptor_stream(process, first), None);
        assert_eq!(processes.duplicate_descriptor(process, 2), Ok(first));
        for descriptor in 4..MAX_PROCESS_DESCRIPTORS as u64 {
            assert_eq!(processes.duplicate_descriptor(process, 1), Ok(descriptor));
        }
        assert_eq!(
            processes.duplicate_descriptor(process, 1),
            Err(ProcessTableError::DescriptorTableFull)
        );
        assert_eq!(
            processes.close_descriptor(process, u64::MAX),
            Err(ProcessTableError::BadFileDescriptor)
        );
    }

    #[test]
    fn pipe_round_trips_bytes_wraps_and_frees_its_slot() {
        let mut processes = ProcessTable::new();
        let process = processes.create_initial().unwrap();
        let (read_fd, write_fd) = processes.create_pipe(process).unwrap();
        assert_eq!((read_fd, write_fd), (3, 4));

        // Empty read with a live writer is PipeEmpty (would-block), not
        // EOF; wrong ends are rejected.
        let mut out = [0u8; 16];
        assert_eq!(
            processes.pipe_read(process, read_fd, &mut out),
            Err(ProcessTableError::PipeEmpty)
        );
        assert_eq!(
            processes.pipe_read(process, write_fd, &mut out),
            Err(ProcessTableError::BadFileDescriptor)
        );
        assert_eq!(
            processes.pipe_write(process, read_fd, b"x"),
            Err(ProcessTableError::BadFileDescriptor)
        );

        // Fill nearly the whole ring, drain part, then write across the
        // wrap boundary and verify every byte comes back in order.
        let chunk_a = [b'a'; 4000];
        assert_eq!(processes.pipe_write(process, write_fd, &chunk_a), Ok(4000));
        let mut drain = [0u8; 3000];
        assert_eq!(processes.pipe_read(process, read_fd, &mut drain), Ok(3000));
        assert!(drain.iter().all(|byte| *byte == b'a'));
        let chunk_b = [b'b'; 3000];
        assert_eq!(processes.pipe_write(process, write_fd, &chunk_b), Ok(3000));
        // 1000 a's + 3000 b's buffered; 96 bytes of ring space remain.
        let chunk_c = [b'c'; 96];
        assert_eq!(processes.pipe_write(process, write_fd, &chunk_c), Ok(96));
        // Ring full: a nonblocking write accepts nothing.
        assert_eq!(
            processes.pipe_write(process, write_fd, b"z"),
            Err(ProcessTableError::PipeFull)
        );
        let mut rest = [0u8; 4096];
        assert_eq!(processes.pipe_read(process, read_fd, &mut rest), Ok(4096));
        assert!(rest[..1000].iter().all(|byte| *byte == b'a'));
        assert!(rest[1000..4000].iter().all(|byte| *byte == b'b'));
        assert!(rest[4000..].iter().all(|byte| *byte == b'c'));
        // Drained but the write end is still open: still PipeEmpty,
        // not EOF. Closing the write end makes the next read return 0.
        assert_eq!(
            processes.pipe_read(process, read_fd, &mut rest),
            Err(ProcessTableError::PipeEmpty)
        );
        processes.close_descriptor(process, write_fd).unwrap();
        assert_eq!(processes.pipe_read(process, read_fd, &mut rest), Ok(0));

        // Closing both ends frees the pipe slot for reuse.
        processes.close_descriptor(process, read_fd).unwrap();
        assert_eq!(processes.create_pipe(process), Ok((3, 4)));
    }

    #[test]
    fn pipe_write_fails_once_no_read_end_remains() {
        let mut processes = ProcessTable::new();
        let process = processes.create_initial().unwrap();
        let (read_fd, write_fd) = processes.create_pipe(process).unwrap();
        processes.close_descriptor(process, read_fd).unwrap();
        // The write end alone keeps the slot alive, but writes fail
        // instead of buffering into the void.
        assert_eq!(
            processes.pipe_write(process, write_fd, b"x"),
            Err(ProcessTableError::PipeClosed)
        );
        processes.close_descriptor(process, write_fd).unwrap();
        assert_eq!(processes.create_pipe(process), Ok((3, 4)));
    }

    #[test]
    fn pipe_survives_parent_close_via_inherited_description() {
        let mut processes = ProcessTable::new();
        let parent = processes.create_initial().unwrap();
        let (read_fd, write_fd) = processes.create_pipe(parent).unwrap();
        let child = processes.spawn(parent).unwrap();
        // Parent drops both ends; the child's inherited descriptions keep
        // the pipe (and its buffered byte) alive.
        processes.close_descriptor(parent, write_fd).unwrap();
        processes.pipe_write(child, write_fd, b"xy").unwrap();
        let mut out = [0u8; 4];
        assert_eq!(processes.pipe_read(child, read_fd, &mut out), Ok(2));
        assert_eq!(&out[..2], b"xy");
        // Child exit releases its copies; parent's read end is closed, so
        // the slot frees and a fresh pipe reuses fds 3/4 there.
        processes.exit(child, 0).unwrap();
        processes.close_descriptor(parent, read_fd).unwrap();
        assert_eq!(processes.create_pipe(parent), Ok((3, 4)));
    }

    #[test]
    fn signals_queue_lowest_first_and_reject_exited_targets() {
        let mut processes = ProcessTable::new();
        let parent = processes.create_initial().unwrap();
        let child = processes.spawn(parent).unwrap();

        assert_eq!(processes.take_pending_signal(child), None);
        processes.send_signal(child, Signal::Terminate).unwrap();
        processes.send_signal(child, Signal::Interrupt).unwrap();
        // Lowest-numbered signal is delivered first.
        assert_eq!(processes.take_pending_signal(child), Some(2));
        assert_eq!(processes.take_pending_signal(child), Some(15));
        assert_eq!(processes.take_pending_signal(child), None);

        assert_eq!(Signal::from_raw(32), None);
        assert_eq!(Signal::from_raw(2), Some(Signal::Interrupt));
        assert_eq!(
            processes.send_signal(ProcessId(999), Signal::Terminate),
            Err(ProcessTableError::InvalidProcess)
        );
        processes.exit(child, 0).unwrap();
        assert_eq!(
            processes.send_signal(child, Signal::Terminate),
            Err(ProcessTableError::AlreadyExited)
        );
        assert_eq!(processes.take_pending_signal(child), None);
    }

    #[test]
    fn can_signal_allows_root_and_same_uid_only() {
        let root = crate::permissions::Credentials {
            uid: 0,
            primary_gid: 0,
        };
        let alice = crate::permissions::Credentials {
            uid: 1000,
            primary_gid: 1000,
        };
        let bob = crate::permissions::Credentials {
            uid: 1001,
            primary_gid: 1001,
        };
        assert!(can_signal(root, bob));
        assert!(can_signal(alice, alice));
        assert!(!can_signal(alice, bob));
        assert!(!can_signal(alice, root));
    }

    #[test]
    fn join_path_into_handles_slashes_and_overflow() {
        let mut buffer = [0u8; 32];
        let len = join_path_into(b"/usr/bin", b"cat", &mut buffer).unwrap();
        assert_eq!(&buffer[..len], b"/usr/bin/cat");
        let len = join_path_into(b"/usr/bin/", b"cat", &mut buffer).unwrap();
        assert_eq!(&buffer[..len], b"/usr/bin/cat");
        let len = join_path_into(b"", b"cat", &mut buffer).unwrap();
        assert_eq!(&buffer[..len], b"cat");
        assert_eq!(
            join_path_into(b"/very/long/directory", b"cat", &mut [0u8; 8]),
            None
        );
    }

    #[test]
    fn exiting_process_closes_all_descriptors_and_children_keep_their_copies() {
        let mut processes = ProcessTable::new();
        let parent = processes.create_initial().unwrap();
        let child = processes.spawn(parent).unwrap();
        processes.duplicate_descriptor(parent, 1).unwrap();

        processes.exit(parent, 0).unwrap();
        for descriptor in 0..MAX_PROCESS_DESCRIPTORS as u64 {
            assert_eq!(processes.descriptor_stream(parent, descriptor), None);
        }
        assert_eq!(
            processes.descriptor_stream(child, 1),
            Some(crate::syscall::ConsoleStream::Stdout)
        );
    }

    #[test]
    fn file_descriptors_share_offset_across_dup_and_spawn_inheritance() {
        let mut processes = ProcessTable::new();
        let parent = processes.create_initial().unwrap();
        let fd = processes
            .open_file_with_generation(parent, FileBackend::Rwfs, 7, 42, true, true)
            .unwrap();
        assert_eq!(fd, 3);
        assert_eq!(
            processes.file_description(parent, fd),
            Some(OpenFileDescription {
                backend: FileBackend::Rwfs,
                node: 7,
                node_generation: 42,
                volume: 0,
                offset: 0,
                readable: true,
                writable: true,
            })
        );
        // Console resolution must not mistake a file descriptor for a stream.
        assert_eq!(processes.descriptor_stream(parent, fd), None);

        let duplicate = processes.duplicate_descriptor(parent, fd).unwrap();
        assert_eq!(duplicate, 4);
        assert_eq!(processes.advance_file_offset(parent, duplicate, 5), Ok(5));
        assert_eq!(processes.file_description(parent, fd).unwrap().offset, 5);

        let child = processes.spawn(parent).unwrap();
        assert_eq!(processes.file_description(child, fd).unwrap().offset, 5);
        assert_eq!(processes.advance_file_offset(child, fd, 3), Ok(8));
        assert_eq!(processes.file_description(parent, fd).unwrap().offset, 8);
        assert_eq!(
            processes
                .file_description(parent, duplicate)
                .unwrap()
                .offset,
            8
        );
    }

    #[test]
    fn open_file_with_volume_preserves_resolved_identity() {
        let mut processes = ProcessTable::new();
        let process = processes.create_initial().unwrap();
        let fd = processes
            .open_file_with_volume(
                process,
                FileIdentity {
                    backend: FileBackend::Rwfs,
                    node: 9,
                    node_generation: 13,
                    volume: 2,
                },
                true,
                false,
            )
            .unwrap();

        assert_eq!(
            processes.file_description(process, fd),
            Some(OpenFileDescription {
                backend: FileBackend::Rwfs,
                node: 9,
                node_generation: 13,
                volume: 2,
                offset: 0,
                readable: true,
                writable: false,
            })
        );
    }

    #[test]
    fn closing_one_file_handle_keeps_the_description_until_the_last_close() {
        let mut processes = ProcessTable::new();
        let parent = processes.create_initial().unwrap();
        let fd = processes
            .open_file(parent, FileBackend::RamFs, 2, true, false)
            .unwrap();
        let duplicate = processes.duplicate_descriptor(parent, fd).unwrap();
        processes.advance_file_offset(parent, fd, 4).unwrap();

        processes.close_descriptor(parent, duplicate).unwrap();
        assert_eq!(processes.file_description(parent, duplicate), None);
        assert_eq!(processes.file_description(parent, fd).unwrap().offset, 4);

        processes.close_descriptor(parent, fd).unwrap();
        assert_eq!(processes.file_description(parent, fd), None);
        assert_eq!(
            processes.advance_file_offset(parent, fd, 1),
            Err(ProcessTableError::BadFileDescriptor)
        );

        // Both the descriptor slot and the description slot are reusable.
        let reopened = processes
            .open_file(parent, FileBackend::Rwfs, 9, true, false)
            .unwrap();
        assert_eq!(reopened, fd);
        assert_eq!(
            processes.file_description(parent, reopened),
            Some(OpenFileDescription {
                backend: FileBackend::Rwfs,
                node: 9,
                node_generation: 0,
                volume: 0,
                offset: 0,
                readable: true,
                writable: false,
            })
        );
    }

    #[test]
    fn exiting_process_releases_only_its_own_file_references() {
        let mut processes = ProcessTable::new();
        let parent = processes.create_initial().unwrap();
        let fd = processes
            .open_file(parent, FileBackend::Rwfs, 3, true, false)
            .unwrap();
        let child = processes.spawn(parent).unwrap();

        processes.exit(parent, 0).unwrap();
        assert_eq!(processes.file_description(parent, fd), None);
        assert!(processes.file_description(child, fd).is_some());
        assert_eq!(processes.advance_file_offset(child, fd, 2), Ok(2));

        processes.exit(child, 0).unwrap();
        // The description slot was freed with the last reference: the parent
        // record is a zombie, so only a fresh table check can observe reuse
        // indirectly — a new process must not see the stale description.
        assert_eq!(processes.file_description(child, fd), None);
    }

    #[test]
    fn open_file_rejects_invalid_mode_and_full_tables_without_leaking() {
        let mut processes = ProcessTable::new();
        let parent = processes.create_initial().unwrap();
        assert_eq!(
            processes.open_file(parent, FileBackend::Rwfs, 1, false, false),
            Err(ProcessTableError::InvalidFileMode)
        );
        // Advancing a console descriptor is not a file operation.
        assert_eq!(
            processes.advance_file_offset(parent, 1, 1),
            Err(ProcessTableError::BadFileDescriptor)
        );

        let first = processes
            .open_file(parent, FileBackend::Rwfs, 1, true, false)
            .unwrap();
        // Offset overflow fails without mutating the shared offset.
        assert_eq!(
            processes.advance_file_offset(parent, first, u64::MAX),
            Ok(u64::MAX)
        );
        assert_eq!(
            processes.advance_file_offset(parent, first, 1),
            Err(ProcessTableError::FileOffsetOverflow)
        );
        assert_eq!(
            processes.file_description(parent, first).unwrap().offset,
            u64::MAX
        );

        // Fill descriptors 4..MAX_PROCESS_DESCRIPTORS, then dup and open
        // both report EMFILE-class exhaustion; closing one slot must make
        // open succeed again, proving the failed attempts leaked no
        // description slot.
        for _ in 0..(MAX_PROCESS_DESCRIPTORS - 4) {
            processes.duplicate_descriptor(parent, 1).unwrap();
        }
        assert_eq!(
            processes.duplicate_descriptor(parent, 1),
            Err(ProcessTableError::DescriptorTableFull)
        );
        assert_eq!(
            processes.open_file(parent, FileBackend::Rwfs, 2, true, false),
            Err(ProcessTableError::DescriptorTableFull)
        );
        let last = MAX_PROCESS_DESCRIPTORS as u64 - 1;
        processes.close_descriptor(parent, last).unwrap();
        assert_eq!(
            processes.open_file(parent, FileBackend::Rwfs, 2, true, false),
            Ok(last)
        );
    }

    #[test]
    fn process_groups_inherit_set_and_signal_by_group() {
        let mut processes = ProcessTable::new();
        let root = processes.create_initial().unwrap();
        let first_stage = processes.spawn(root).unwrap();
        let second_stage = processes.spawn(root).unwrap();
        // Spawn inherits the parent's group (the initial process leads its own).
        assert_eq!(processes.process_group(first_stage), Some(root.as_u64()));
        // First stage becomes its own group leader.
        assert_eq!(
            processes.set_process_group(first_stage, first_stage, 0),
            Ok(first_stage.as_u64())
        );
        // A sibling may not move another process that is not its child.
        assert_eq!(
            processes.set_process_group(second_stage, first_stage, 0),
            Err(ProcessTableError::PermissionDenied)
        );
        // The common parent groups the second stage under the first.
        assert_eq!(
            processes.set_process_group(root, second_stage, first_stage.as_u64()),
            Ok(first_stage.as_u64())
        );
        assert_eq!(
            processes.process_group(second_stage),
            Some(first_stage.as_u64())
        );
        // Joining a group led outside the caller's children, or a
        // missing group, is rejected.
        assert_eq!(
            processes.set_process_group(root, second_stage, root.as_u64()),
            Err(ProcessTableError::InvalidProcessGroup)
        );
        assert_eq!(
            processes.set_process_group(root, second_stage, 9999),
            Err(ProcessTableError::InvalidProcessGroup)
        );
        // Group signalling queues the signal for every permitted member.
        assert_eq!(
            processes.send_signal_to_group(root, first_stage.as_u64(), Signal::Interrupt),
            Ok(2)
        );
        for pid in [first_stage, second_stage] {
            assert_eq!(processes.take_pending_signal(pid), Some(2));
        }
        // Unknown group has no members.
        assert_eq!(
            processes.send_signal_to_group(root, 4242, Signal::Kill),
            Err(ProcessTableError::InvalidProcess)
        );
        // A non-root outsider may signal nobody in a root-owned group.
        let outsider = processes.spawn(root).unwrap();
        processes
            .set_credentials(
                outsider,
                crate::permissions::Credentials {
                    uid: 1000,
                    primary_gid: 1000,
                },
            )
            .unwrap();
        assert_eq!(
            processes.send_signal_to_group(outsider, first_stage.as_u64(), Signal::Kill),
            Err(ProcessTableError::PermissionDenied)
        );
        assert_eq!(processes.take_pending_signal(first_stage), None);
    }

    #[test]
    fn descriptor_remap_redirects_child_streams_and_validates_first() {
        let mut processes = ProcessTable::new();
        let parent = processes.create_initial().unwrap();
        let file_fd = processes
            .open_file(parent, FileBackend::Rwfs, 7, true, true)
            .unwrap();
        assert_eq!(file_fd, 3);
        let (pipe_read, pipe_write) = processes.create_pipe(parent).unwrap();
        assert_eq!((pipe_read, pipe_write), (4, 5));
        let child = processes.spawn(parent).unwrap();

        // Bad sources validate before mutation: child fd 1 stays stdout.
        assert_eq!(
            processes.apply_descriptor_remap(child, &[(9, 1)]),
            Err(ProcessTableError::BadFileDescriptor)
        );
        assert_eq!(
            processes.descriptor_stream(child, 1),
            Some(crate::syscall::ConsoleStream::Stdout)
        );

        // File -> stdin, pipe write end -> stdout. The shared offset is
        // the inherited description's, so child writes advance the
        // parent's view of the same file.
        processes
            .apply_descriptor_remap(child, &[(file_fd, 0), (pipe_write, 1)])
            .unwrap();
        processes.advance_file_offset(child, 0, 5).unwrap();
        assert_eq!(
            processes.file_description(parent, file_fd).unwrap().offset,
            5
        );
        processes.pipe_write(child, 1, b"via-pipe").unwrap();
        let mut out = [0u8; 8];
        assert_eq!(processes.pipe_read(parent, pipe_read, &mut out), Ok(8));
        assert_eq!(&out, b"via-pipe");

        // Remapping away from an inherited file releases only the
        // child's reference; the parent keeps its description live.
        processes
            .apply_descriptor_remap(child, &[(pipe_read, file_fd)])
            .unwrap();
        assert!(processes.file_description(parent, file_fd).is_some());
        let mut out = [0u8; 4];
        // The remapped pipe read end is empty but writers remain, so
        // this is PipeEmpty (would-block), not EOF.
        assert_eq!(
            processes.pipe_read(child, file_fd, &mut out),
            Err(ProcessTableError::PipeEmpty)
        );
    }

    #[test]
    fn remap_spawn_can_explicitly_close_unmapped_pipe_ends() {
        let mut processes = ProcessTable::new();
        let parent = processes.create_initial().unwrap();
        let file_fd = processes
            .open_file(parent, FileBackend::Rwfs, 7, true, true)
            .unwrap();
        let (pipe_read, pipe_write) = processes.create_pipe(parent).unwrap();
        let child = processes.spawn(parent).unwrap();

        processes
            .apply_descriptor_remap_close_unmapped(child, &[(pipe_write, 1), (file_fd, 6)])
            .unwrap();

        assert!(processes.file_description(child, file_fd).is_none());
        assert!(processes.file_description(child, pipe_read).is_none());
        assert!(processes.file_description(child, pipe_write).is_none());
        assert!(processes.file_description(child, 1).is_some());
        assert!(processes.file_description(child, 6).is_some());
        assert!(processes.file_description(parent, file_fd).is_some());

        processes.close_descriptor(parent, pipe_read).unwrap();
        assert_eq!(
            processes.pipe_write(child, 1, b"x"),
            Err(ProcessTableError::PipeClosed)
        );
    }

    #[test]
    fn remap_spawn_preserves_other_inherited_descriptors() {
        let mut processes = ProcessTable::new();
        let parent = processes.create_initial().unwrap();
        let file_fd = processes
            .open_file(parent, FileBackend::Rwfs, 7, true, true)
            .unwrap();
        let (pipe_read, pipe_write) = processes.create_pipe(parent).unwrap();
        let child = processes.spawn(parent).unwrap();

        processes
            .apply_descriptor_remap(child, &[(pipe_write, 1)])
            .unwrap();

        assert!(processes.file_description(child, file_fd).is_some());
        assert_eq!(processes.pipe_write(child, pipe_write, b"x"), Ok(1));
        let mut byte = [0];
        assert_eq!(processes.pipe_read(child, pipe_read, &mut byte), Ok(1));
        assert_eq!(byte, [b'x']);
        assert_eq!(processes.pipe_write(child, 1, b"y"), Ok(1));
    }

    #[test]
    fn close_unmapped_without_remaps_closes_all_nonstandard_descriptors() {
        let mut processes = ProcessTable::new();
        let parent = processes.create_initial().unwrap();
        let inherited_file = processes
            .open_file(parent, FileBackend::Rwfs, 11, true, true)
            .unwrap();
        let (pipe_read, pipe_write) = processes.create_pipe(parent).unwrap();
        let child = processes.spawn(parent).unwrap();

        processes
            .apply_descriptor_remap_close_unmapped(child, &[])
            .unwrap();

        assert!(processes.file_description(child, inherited_file).is_none());
        let mut byte = [0];
        assert_eq!(
            processes.pipe_read(child, pipe_read, &mut byte),
            Err(ProcessTableError::BadFileDescriptor)
        );
        assert_eq!(
            processes.pipe_write(child, pipe_write, b"x"),
            Err(ProcessTableError::BadFileDescriptor)
        );
    }

    #[test]
    fn cwd_starts_at_root_is_inherited_by_spawn_and_validates_paths() {
        let mut processes = ProcessTable::new();
        let parent = processes.create_initial().unwrap();
        assert_eq!(processes.cwd(parent), Some(b"/".as_slice()));

        processes.set_cwd(parent, b"/home/rustix").unwrap();
        let child = processes.spawn(parent).unwrap();
        assert_eq!(processes.cwd(child), Some(b"/home/rustix".as_slice()));

        // Child and parent cwds diverge independently after spawn.
        processes.set_cwd(child, b"/tmp").unwrap();
        assert_eq!(processes.cwd(parent), Some(b"/home/rustix".as_slice()));
        assert_eq!(processes.cwd(child), Some(b"/tmp".as_slice()));

        for invalid in [
            b"".as_slice(),
            b"relative".as_slice(),
            b"/a//b".as_slice(),
            b"/a/./b".as_slice(),
            b"/a/../b".as_slice(),
            b"/a/".as_slice(),
            b"/a\0b".as_slice(),
        ] {
            assert_eq!(
                processes.set_cwd(parent, invalid),
                Err(ProcessTableError::InvalidCwdPath),
                "path {invalid:?} must be rejected"
            );
        }
        let too_long = [b'a'; MAX_PROCESS_CWD_BYTES + 1];
        assert_eq!(
            processes.set_cwd(parent, &too_long),
            Err(ProcessTableError::InvalidCwdPath)
        );
        // Rejected updates leave the previous cwd intact.
        assert_eq!(processes.cwd(parent), Some(b"/home/rustix".as_slice()));
        assert_eq!(processes.cwd(ProcessId(u64::MAX)), None);
    }

    #[test]
    fn set_file_offset_moves_shared_offset_and_rejects_console() {
        let mut processes = ProcessTable::new();
        let parent = processes.create_initial().unwrap();
        let fd = processes
            .open_file(parent, FileBackend::Rwfs, 4, true, true)
            .unwrap();
        let duplicate = processes.duplicate_descriptor(parent, fd).unwrap();
        assert_eq!(processes.set_file_offset(parent, duplicate, 42), Ok(42));
        assert_eq!(processes.file_description(parent, fd).unwrap().offset, 42);
        assert_eq!(
            processes.set_file_offset(parent, 1, 0),
            Err(ProcessTableError::BadFileDescriptor)
        );
        assert_eq!(
            processes.set_file_offset(parent, 99, 0),
            Err(ProcessTableError::BadFileDescriptor)
        );
    }

    #[test]
    fn credentials_start_as_root_inherit_on_spawn_and_set_only_while_running() {
        use crate::permissions::Credentials;

        let alice = Credentials {
            uid: 1000,
            primary_gid: 1000,
        };
        let mut processes = ProcessTable::new();
        let parent = processes.create_initial().unwrap();
        assert_eq!(processes.credentials(parent), Some(super::ROOT_CREDENTIALS));

        processes.set_credentials(parent, alice).unwrap();
        assert_eq!(processes.credentials(parent), Some(alice));

        // Children spawned afterwards inherit the parent's new identity;
        // earlier siblings would keep the identity they were spawned with.
        let child = processes.spawn(parent).unwrap();
        assert_eq!(processes.credentials(child), Some(alice));

        // Setting one process does not affect the other.
        processes
            .set_credentials(
                child,
                Credentials {
                    uid: 1001,
                    primary_gid: 1001,
                },
            )
            .unwrap();
        assert_eq!(processes.credentials(parent), Some(alice));

        // Exited records keep their identity until reaped, but can no
        // longer be changed; reaped PIDs forget it entirely.
        processes.exit(child, 3).unwrap();
        assert_eq!(
            processes.credentials(child),
            Some(Credentials {
                uid: 1001,
                primary_gid: 1001,
            })
        );
        assert_eq!(
            processes.set_credentials(child, alice),
            Err(ProcessTableError::AlreadyExited)
        );
        processes.try_wait(parent, child.as_u64()).unwrap();
        assert_eq!(processes.credentials(child), None);
        assert_eq!(processes.credentials(ProcessId(u64::MAX)), None);
    }

    #[test]
    fn snapshot_reports_running_and_exited_records_in_slot_order() {
        use super::{ProcessSnapshot, ProcessState};
        let mut processes = ProcessTable::new();
        let parent = processes.create_initial().unwrap();
        let child = processes.spawn(parent).unwrap();
        let grandchild = processes.spawn(child).unwrap();
        processes.exit(grandchild, 7).unwrap();
        // The exited grandchild is reparented to the kernel supervisor.
        let mut out = [ProcessSnapshot {
            pid: ProcessId(0),
            parent: ProcessId(0),
            state: ProcessState::Running,
        }; super::MAX_PROCESSES];
        assert_eq!(processes.snapshot(&mut out), 3);
        assert_eq!(
            out[0],
            ProcessSnapshot {
                pid: parent,
                parent: super::KERNEL_PROCESS_ID,
                state: ProcessState::Running,
            }
        );
        assert_eq!(out[1].pid, child);
        assert_eq!(out[1].parent, parent);
        assert_eq!(out[1].state, ProcessState::Running);
        assert_eq!(out[2].pid, grandchild);
        // Exiting reparents the grandchild's own children, not the
        // grandchild: its parent stays the (running) child until reaped.
        assert_eq!(out[2].parent, child);
        assert_eq!(out[2].state, ProcessState::Exited(7));
        // A short buffer sees only the written prefix.
        assert_eq!(processes.snapshot(&mut out[..1]), 1);
        assert_eq!(processes.snapshot(&mut []), 0);
        // Reaped records disappear from later snapshots.
        processes.reap_exited(child, grandchild).unwrap();
        assert_eq!(processes.snapshot(&mut out), 2);
    }

    #[test]
    fn normalize_cwd_resolves_relative_absolute_and_dotdot() {
        use super::normalize_cwd;
        let cases: [(&[u8], &[u8], &[u8]); 8] = [
            (b"/", b"home", b"/home"),
            (b"/home/rustix", b"docs", b"/home/rustix/docs"),
            (b"/home/rustix", b"../etc", b"/home/etc"),
            (b"/home/rustix", b"../../etc", b"/etc"),
            (b"/home", b"../../../etc", b"/etc"),
            (b"/home", b"/var/log", b"/var/log"),
            (b"/home", b"./x//y/", b"/home/x/y"),
            (b"/", b"..", b"/"),
        ];
        for (cwd, path, expected) in cases {
            let (buffer, len) = normalize_cwd(cwd, path).unwrap();
            assert_eq!(
                &buffer[..len],
                expected,
                "cwd={cwd:?} path={path:?} must normalize to {expected:?}"
            );
        }
        assert_eq!(
            normalize_cwd(b"relative", b"x"),
            Err(ProcessTableError::InvalidCwdPath)
        );
        assert_eq!(
            normalize_cwd(b"/", b""),
            Err(ProcessTableError::InvalidCwdPath)
        );
        assert_eq!(
            normalize_cwd(b"/", b"a\0b"),
            Err(ProcessTableError::InvalidCwdPath)
        );
        // A component fits only with its leading slash inside the cap.
        let fits = [b'a'; MAX_PROCESS_CWD_BYTES - 1];
        assert!(normalize_cwd(b"/", &fits).is_ok());
        let long = [b'a'; MAX_PROCESS_CWD_BYTES];
        assert_eq!(
            normalize_cwd(b"/", &long),
            Err(ProcessTableError::InvalidCwdPath)
        );
        let mut too_long = [b'a'; MAX_PROCESS_CWD_BYTES];
        too_long[MAX_PROCESS_CWD_BYTES - 1] = b'/';
        assert_eq!(
            normalize_cwd(b"/x", &too_long),
            Err(ProcessTableError::InvalidCwdPath)
        );
    }

    #[test]
    fn initial_stack_layout_places_strings_then_aligned_header() {
        use super::{layout_initial_stack, MAX_INITIAL_ARGS};
        use crate::syscall::SyscallError;

        let base = 0x7000_0000u64;
        let top = base + 2 * crate::paging::PAGE_SIZE;
        let layout = layout_initial_stack(
            base,
            top,
            &[b"rustix-hello".as_slice(), b"from-path".as_slice()],
            &[b"HELLO_FS=1".as_slice()],
        )
        .unwrap();
        assert_eq!(layout.argc, 2);
        assert_eq!(layout.envc, 1);
        assert_eq!(layout.rsp % 16, 0);
        // Strings pack downward from the top: argv[0] highest, then
        // argv[1], then env[0] lowest, with the header below them.
        let expected_argv0 = top - (b"rustix-hello".len() as u64 + 1);
        let expected_argv1 = expected_argv0 - (b"from-path".len() as u64 + 1);
        let expected_env = expected_argv1 - (b"HELLO_FS=1".len() as u64 + 1);
        assert_eq!(layout.argv_ptrs[0], expected_argv0);
        assert_eq!(layout.argv_ptrs[1], expected_argv1);
        assert_eq!(layout.env_ptrs[0], expected_env);
        // Header is [argc][argv0][argv1][NULL][env0][NULL][NULL] = 7 words.
        assert_eq!(layout.rsp, (expected_env - 7 * 8) & !15);
        assert!(layout.rsp >= base);

        // Empty inputs still yield the four-word header.
        let empty = layout_initial_stack(base, top, &[], &[]).unwrap();
        assert_eq!(empty.rsp, top - 32);

        // One-page stack cannot hold the max-size layout.
        static BIG: [u8; 255] = [b'x'; 255];
        let many: [&[u8]; MAX_INITIAL_ARGS] = core::array::from_fn(|_| &BIG[..]);
        assert_eq!(
            layout_initial_stack(base, base + crate::paging::PAGE_SIZE, &many, &many),
            Err(SyscallError::TooBig)
        );
        // Too many entries and embedded NULs are rejected distinctly.
        let too_many: [&[u8]; MAX_INITIAL_ARGS + 1] = core::array::from_fn(|_| b"a".as_slice());
        assert_eq!(
            layout_initial_stack(base, top, &too_many, &[]),
            Err(SyscallError::TooBig)
        );
        assert_eq!(
            layout_initial_stack(base, top, &[b"a\0b".as_slice()], &[]),
            Err(SyscallError::InvalidArgument)
        );
    }

    #[test]
    fn anonymous_regions_round_up_skip_reserved_ranges_and_reuse_after_release() {
        let mut regions = UserRegionTable::new();
        regions
            .reserve(
                USER_ANONYMOUS_MAP_START,
                crate::paging::PAGE_SIZE,
                UserRegionKind::Guard,
                48,
            )
            .unwrap();

        let anonymous = regions.allocate_anonymous(1, 48).unwrap();
        assert_eq!(
            anonymous.start(),
            USER_ANONYMOUS_MAP_START + crate::paging::PAGE_SIZE
        );
        assert_eq!(anonymous.length(), crate::paging::PAGE_SIZE);
        assert_eq!(anonymous.kind(), UserRegionKind::Anonymous);
        assert_eq!(
            regions.release_anonymous(anonymous.start(), anonymous.length()),
            Ok(anonymous)
        );

        let reused = regions
            .allocate_anonymous(crate::paging::PAGE_SIZE, 48)
            .unwrap();
        assert_eq!(reused.start(), anonymous.start());
    }

    #[test]
    fn anonymous_regions_cannot_overlap_reserved_or_release_nonanonymous_ranges() {
        let mut regions = UserRegionTable::new();
        let stack = regions
            .reserve(
                0x7000_0000,
                crate::paging::PAGE_SIZE,
                UserRegionKind::Stack,
                48,
            )
            .unwrap();
        assert_eq!(
            regions.reserve(stack.start(), stack.length(), UserRegionKind::Anonymous, 48),
            Err(UserRegionError::Overlap)
        );
        assert_eq!(
            regions.release_anonymous(stack.start(), stack.length()),
            Err(UserRegionError::NotAnonymousRegion)
        );
    }

    #[test]
    fn user_regions_reject_invalid_width_alignment_overflow_and_upper_half() {
        let mut regions = UserRegionTable::new();
        assert_eq!(
            regions.reserve(0x1000, crate::paging::PAGE_SIZE, UserRegionKind::Image, 47),
            Err(UserRegionError::InvalidAddressWidth)
        );
        assert_eq!(
            regions.reserve(0x1001, crate::paging::PAGE_SIZE, UserRegionKind::Image, 48),
            Err(UserRegionError::UnalignedRange)
        );
        assert_eq!(
            regions.reserve(
                u64::MAX - (crate::paging::PAGE_SIZE - 1),
                crate::paging::PAGE_SIZE,
                UserRegionKind::Image,
                48
            ),
            Err(UserRegionError::AddressOverflow)
        );
        assert_eq!(
            regions.reserve(
                0x0000_8000_0000_0000,
                crate::paging::PAGE_SIZE,
                UserRegionKind::Image,
                48
            ),
            Err(UserRegionError::NonCanonicalRange)
        );
        assert_eq!(
            regions.allocate_anonymous(0, 48),
            Err(UserRegionError::EmptyRange)
        );
    }

    #[test]
    fn anonymous_region_capacity_and_window_exhaustion_are_explicit() {
        let mut regions = UserRegionTable::new();
        for slot in 0..super::MAX_USER_REGIONS {
            regions
                .reserve(
                    0x1000_0000 + slot as u64 * crate::paging::PAGE_SIZE,
                    crate::paging::PAGE_SIZE,
                    UserRegionKind::Image,
                    48,
                )
                .unwrap();
        }
        assert_eq!(
            regions.allocate_anonymous(crate::paging::PAGE_SIZE, 48),
            Err(UserRegionError::Capacity)
        );

        let mut full_window = UserRegionTable::new();
        full_window
            .reserve(
                USER_ANONYMOUS_MAP_START,
                super::USER_ANONYMOUS_MAP_END - USER_ANONYMOUS_MAP_START,
                UserRegionKind::Guard,
                48,
            )
            .unwrap();
        assert_eq!(
            full_window.allocate_anonymous(crate::paging::PAGE_SIZE, 48),
            Err(UserRegionError::AnonymousAddressSpaceExhausted)
        );
    }
}

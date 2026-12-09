//! Stable, host-testable decoding for the initial Rustix syscall ABI.
//!
//! This module defines ABI values, validates register-level request shape,
//! sanitizes user return frames, and provides a host-testable bounded write
//! service. The x86_64 interrupt layer (`arch::x86_64::interrupts`) installs
//! the `0x80` entry gate and dispatches hardware requests using these helpers;
//! this module itself stays free of entry/dispatch machinery so the decoding
//! and copy policy can be host-tested.

pub const ABI_MAJOR: u16 = 1;
/// Minor 2 adds the implemented ABI v1.2 filesystem calls (12–15) and errors
/// 13–17; minor 3 adds chdir/getcwd (16–17), argv launch (18–19), mkdir (20),
/// and error 18. Earlier callers keep working because no meaning changed.
pub const ABI_MINOR: u16 = 3;
pub const ABI_VERSION: u64 = (ABI_MAJOR as u64) << 16 | ABI_MINOR as u64;
pub const MAX_WRITE_BYTES: u64 = 4096;
/// Maximum bytes one `read` (syscall 13) accepts, mirroring `write`.
pub const MAX_READ_BYTES: u64 = 4096;
/// Maximum path bytes (excluding NUL) for the ABI v1.2 path syscalls.
pub const MAX_PATH_BYTES: usize = 255;
/// `open` flag: open for writing (default is read-only).
pub const OPEN_FLAG_WRITE: u64 = 1 << 0;
/// `open` flag: create the file if it does not exist.
pub const OPEN_FLAG_CREATE: u64 = 1 << 1;
/// `open` flag: truncate an existing file (requires `OPEN_FLAG_WRITE`).
pub const OPEN_FLAG_TRUNCATE: u64 = 1 << 2;
pub const OPEN_FLAGS_MASK: u64 = OPEN_FLAG_WRITE | OPEN_FLAG_CREATE | OPEN_FLAG_TRUNCATE;
pub const USER_ANONYMOUS_PAGE_BYTES: u64 = crate::paging::PAGE_SIZE;
pub const MAX_USER_ANONYMOUS_REGION_BYTES: u64 = 1 << 20;
pub const MAX_SPAWN_IMAGE_BYTES: u64 = 1 << 20;
pub const MAX_SPAWN_STACK_PAGES: u64 = 16;
pub const USER_SYSCALL_VECTOR: u8 = 0x80;
pub const USER_DATA_SELECTOR: u16 = 0x2b;
pub const USER_CODE_SELECTOR: u16 = 0x33;
pub const SAFE_USER_RFLAGS: u64 = 1 << 1;

const RFLAGS_IOPL: u64 = 3 << 12;
const RFLAGS_NESTED_TASK: u64 = 1 << 14;
const RFLAGS_VIRTUAL_8086: u64 = 1 << 17;

pub mod number {
    pub const ABI_VERSION: u64 = 0;
    pub const EXIT: u64 = 1;
    pub const WRITE: u64 = 2;
    pub const WAIT: u64 = 3;
    pub const MMAP: u64 = 4;
    pub const MUNMAP: u64 = 5;
    pub const CLOSE: u64 = 6;
    pub const DUP: u64 = 7;
    pub const MMAP_REGION: u64 = 8;
    pub const MUNMAP_REGION: u64 = 9;
    pub const SPAWN: u64 = 10;
    pub const EXEC: u64 = 11;
    // ABI v1.2 filesystem numbers. Decoding recognizes them now; the
    // dispatcher returns `-ENOSYS` until the RWFS implementation lands and
    // `ABI_MINOR` is bumped — they must never be repurposed meanwhile.
    pub const OPEN: u64 = 12;
    pub const READ: u64 = 13;
    pub const SPAWN_PATH: u64 = 14;
    pub const EXEC_PATH: u64 = 15;
    pub const CHDIR: u64 = 16;
    pub const GETCWD: u64 = 17;
    pub const SPAWN_PATH_ARGV: u64 = 18;
    pub const EXEC_PATH_ARGV: u64 = 19;
    pub const MKDIR: u64 = 20;
}

/// Stable v1 error numbers. Syscall returns encode these as negative `i64`s.
#[repr(i64)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SyscallError {
    InvalidArgument = 1,
    BadFileDescriptor = 2,
    Fault = 3,
    OutOfMemory = 4,
    NoChild = 5,
    Interrupted = 6,
    Io = 7,
    NoSys = 8,
    TooBig = 9,
    Overflow = 10,
    NotSupported = 11,
    TooManyOpenFiles = 12,
    // Appended for ABI v1.2 filesystem calls; stable and never reused.
    NoSuchFileOrDirectory = 13,
    IsDirectory = 14,
    PermissionDenied = 15,
    NoSpace = 16,
    NotDirectory = 17,
    AlreadyExists = 18,
}

impl SyscallError {
    pub const fn return_value(self) -> i64 {
        -(self as i64)
    }
}

/// The six argument registers reserved by the x86_64 v1 calling convention.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SyscallArguments {
    pub rdi: u64,
    pub rsi: u64,
    pub rdx: u64,
    pub r10: u64,
    pub r8: u64,
    pub r9: u64,
}

/// Register and privilege frame saved by the dedicated `int 0x80` entry stub.
///
/// The field order matches the assembly push sequence, followed by the five-word
/// hardware frame created by a CPL3-to-CPL0 interrupt transition.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SyscallContext {
    pub r15: u64,
    pub r14: u64,
    pub r13: u64,
    pub r12: u64,
    pub r11: u64,
    pub r10: u64,
    pub r9: u64,
    pub r8: u64,
    pub rbp: u64,
    pub rdi: u64,
    pub rsi: u64,
    pub rdx: u64,
    pub rcx: u64,
    pub rbx: u64,
    pub rax: u64,
    pub instruction_pointer: u64,
    pub code_selector: u64,
    pub flags: u64,
    pub stack_pointer: u64,
    pub stack_selector: u64,
}

const _: [(); 160] = [(); core::mem::size_of::<SyscallContext>()];
const _: [(); 0] = [(); core::mem::offset_of!(SyscallContext, r15)];
const _: [(); 112] = [(); core::mem::offset_of!(SyscallContext, rax)];
const _: [(); 120] = [(); core::mem::offset_of!(SyscallContext, instruction_pointer)];
const _: [(); 128] = [(); core::mem::offset_of!(SyscallContext, code_selector)];
const _: [(); 136] = [(); core::mem::offset_of!(SyscallContext, flags)];
const _: [(); 144] = [(); core::mem::offset_of!(SyscallContext, stack_pointer)];
const _: [(); 152] = [(); core::mem::offset_of!(SyscallContext, stack_selector)];

/// The five-word privilege-return frame consumed by `IRETQ` in long mode.
#[repr(C)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UserIretFrame {
    pub instruction_pointer: u64,
    pub code_selector: u64,
    pub flags: u64,
    pub stack_pointer: u64,
    pub stack_selector: u64,
}

/// A user return frame with validated selectors/addresses and kernel-chosen flags.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ValidatedUserIretFrame(UserIretFrame);

impl ValidatedUserIretFrame {
    pub const fn into_raw(self) -> UserIretFrame {
        self.0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UserIretFrameError {
    InvalidAddressWidth,
    InvalidSelectors,
    InvalidFlags,
    InvalidInstructionPointer,
    InvalidStackPointer,
}

/// Validate the initial privilege-return frame, including the required 16-byte
/// stack alignment, and replace user flags with a conservative kernel value.
///
/// The safe flags deliberately leave IF clear until a process-aware interrupt
/// scheduler is installed. The caller must separately verify that RIP names an
/// executable process mapping and RSP names a writable stack mapping.
pub fn sanitize_user_iret_frame(
    frame: UserIretFrame,
    virtual_address_bits: u8,
) -> Result<ValidatedUserIretFrame, UserIretFrameError> {
    sanitize_user_frame(frame, virtual_address_bits, true)
}

/// Sanitize a syscall's saved user return frame without imposing a new stack
/// alignment on an in-function RSP. SysV permits transient stack alignment while
/// executing a function; the active process root must still validate its mapping.
pub fn sanitize_user_syscall_return_frame(
    frame: UserIretFrame,
    virtual_address_bits: u8,
) -> Result<ValidatedUserIretFrame, UserIretFrameError> {
    sanitize_user_frame(frame, virtual_address_bits, false)
}

fn sanitize_user_frame(
    frame: UserIretFrame,
    virtual_address_bits: u8,
    require_aligned_stack: bool,
) -> Result<ValidatedUserIretFrame, UserIretFrameError> {
    if !matches!(virtual_address_bits, 48 | 57) {
        return Err(UserIretFrameError::InvalidAddressWidth);
    }
    if frame.code_selector != u64::from(USER_CODE_SELECTOR)
        || frame.stack_selector != u64::from(USER_DATA_SELECTOR)
    {
        return Err(UserIretFrameError::InvalidSelectors);
    }
    if frame.flags & (1 << 1) == 0
        || frame.flags & (RFLAGS_IOPL | RFLAGS_NESTED_TASK | RFLAGS_VIRTUAL_8086) != 0
    {
        return Err(UserIretFrameError::InvalidFlags);
    }

    let lower_half_end = 1u64 << (virtual_address_bits - 1);
    if frame.instruction_pointer >= lower_half_end
        || !crate::memory::is_canonical_virtual_address(
            frame.instruction_pointer,
            virtual_address_bits,
        )
    {
        return Err(UserIretFrameError::InvalidInstructionPointer);
    }
    let stack_last = frame
        .stack_pointer
        .checked_sub(1)
        .filter(|address| *address < lower_half_end)
        .filter(|address| {
            crate::memory::is_canonical_virtual_address(*address, virtual_address_bits)
        });
    if stack_last.is_none() || (require_aligned_stack && frame.stack_pointer & 0xf != 0) {
        return Err(UserIretFrameError::InvalidStackPointer);
    }

    Ok(ValidatedUserIretFrame(UserIretFrame {
        instruction_pointer: frame.instruction_pointer,
        code_selector: u64::from(USER_CODE_SELECTOR),
        flags: SAFE_USER_RFLAGS,
        stack_pointer: frame.stack_pointer,
        stack_selector: u64::from(USER_DATA_SELECTOR),
    }))
}

/// A syscall whose number and register-level arguments have been decoded.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SyscallRequest {
    AbiVersion,
    Exit {
        status: i32,
    },
    Write {
        fd: u64,
        user_buffer: u64,
        length: usize,
    },
    Wait {
        child_pid: u64,
        status_address: Option<u64>,
    },
    Spawn {
        image_address: u64,
        image_length: usize,
        stack_pages: usize,
    },
    Exec {
        image_address: u64,
        image_length: usize,
        stack_pages: usize,
    },
    Mmap {
        length: u64,
    },
    Munmap {
        address: u64,
    },
    MmapRegion {
        length: u64,
    },
    MunmapRegion {
        address: u64,
        length: u64,
    },
    Close {
        fd: u64,
    },
    Duplicate {
        fd: u64,
    },
    Open {
        path_address: u64,
        flags: u64,
    },
    Read {
        fd: u64,
        user_buffer: u64,
        length: usize,
    },
    SpawnPath {
        path_address: u64,
        stack_pages: usize,
    },
    ExecPath {
        path_address: u64,
        stack_pages: usize,
    },
    Chdir {
        path_address: u64,
    },
    Getcwd {
        user_buffer: u64,
        capacity: usize,
    },
    SpawnPathArgv {
        path_address: u64,
        stack_pages: usize,
        argv_address: u64,
        envp_address: u64,
    },
    ExecPathArgv {
        path_address: u64,
        stack_pages: usize,
        argv_address: u64,
        envp_address: u64,
    },
    Mkdir {
        path_address: u64,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConsoleStream {
    Stdout,
    Stderr,
}

/// The kernel-side sink for the v1 console descriptors.
pub trait ConsoleOutput {
    type Error;

    fn write(&mut self, stream: ConsoleStream, bytes: &[u8]) -> Result<usize, Self::Error>;
}

/// Copy and write one bounded user buffer to an already-authorized console stream.
///
/// The complete user range is preflighted by `copy_from_user` before output.
/// If the frame backend faults after copying a prefix, that prefix is still
/// offered to the console and a positive short write is returned when accepted.
///
/// There is deliberately no raw-fd variant: resolving a descriptor to a
/// stream (and rejecting closed/invalid descriptors) is the dispatcher's
/// job, so a caller cannot accidentally write to a closed stdout by treating
/// fd numbers as streams.
///
/// # Safety
/// The current kernel stack, including the fixed scratch buffer, must not be
/// mapped as a user frame in `process`. The caller must authorize `stream` for
/// this process before calling; this function does not validate descriptor state.
pub unsafe fn write_user_buffer_to_stream<M, U, O>(
    roots: &crate::paging::ProcessAddressSpaceRoots<'_, '_, '_, M>,
    process: crate::paging::ProcessAddressSpaceHandle,
    stream: ConsoleStream,
    user_buffer: u64,
    length: usize,
    user_memory: &mut U,
    output: &mut O,
) -> Result<usize, SyscallError>
where
    M: crate::paging::CandidatePageTableMemory,
    U: crate::paging::UserFrameMemory,
    O: ConsoleOutput,
{
    use crate::paging::{ProcessUserCopyError, MAX_PROCESS_USER_COPY_BYTES};

    if length > MAX_WRITE_BYTES as usize {
        return Err(SyscallError::TooBig);
    }
    if length == 0 {
        return Ok(0);
    }

    let mut scratch = [0; MAX_PROCESS_USER_COPY_BYTES];
    let copied = match unsafe {
        roots.copy_from_user(process, user_buffer, &mut scratch[..length], user_memory)
    } {
        Ok(copied) if copied <= length => copied,
        Ok(_) => return Err(SyscallError::Fault),
        Err(failure) if failure.transferred > 0 && failure.transferred <= length => {
            failure.transferred
        }
        Err(failure) => {
            return Err(match failure.cause {
                ProcessUserCopyError::LengthTooLarge => SyscallError::TooBig,
                ProcessUserCopyError::Memory(_) => SyscallError::Io,
                ProcessUserCopyError::InvalidHandle
                | ProcessUserCopyError::Releasing
                | ProcessUserCopyError::InvalidRange
                | ProcessUserCopyError::Unmapped
                | ProcessUserCopyError::PermissionDenied => SyscallError::Fault,
            });
        }
    };
    if copied == 0 {
        return Err(SyscallError::Io);
    }

    let written = output
        .write(stream, &scratch[..copied])
        .map_err(|_| SyscallError::Io)?;
    if written == 0 || written > copied {
        return Err(SyscallError::Io);
    }
    Ok(written)
}

/// Map a process-table/descriptor failure to its stable v1 syscall error.
pub fn descriptor_error_to_syscall(error: crate::process::ProcessTableError) -> SyscallError {
    use crate::process::ProcessTableError;

    match error {
        ProcessTableError::BadFileDescriptor => SyscallError::BadFileDescriptor,
        ProcessTableError::DescriptorTableFull => SyscallError::TooManyOpenFiles,
        _ => SyscallError::InvalidArgument,
    }
}

/// Map an RWFS failure to its stable v1 syscall error. Corruption and
/// device failures collapse to `EIO` (the caller must not distinguish them
/// into user-visible detail); read-only recovery mounts report `ENOTSUP`
/// for mutation attempts instead of pretending success.
pub fn rwfs_error_to_syscall(error: crate::rwfs::CheckpointError) -> SyscallError {
    use crate::rwfs::CheckpointError;

    match error {
        CheckpointError::NotFound => SyscallError::NoSuchFileOrDirectory,
        CheckpointError::IsDirectory => SyscallError::IsDirectory,
        CheckpointError::PermissionDenied => SyscallError::PermissionDenied,
        CheckpointError::NoSpace | CheckpointError::InodeTableFull => SyscallError::NoSpace,
        CheckpointError::NotDirectory => SyscallError::NotDirectory,
        CheckpointError::AlreadyExists => SyscallError::AlreadyExists,
        CheckpointError::ReadOnly => SyscallError::NotSupported,
        CheckpointError::InvalidName
        | CheckpointError::InvalidMode
        | CheckpointError::InvalidSlot
        | CheckpointError::OutOfRange
        | CheckpointError::BufferTooSmall
        | CheckpointError::MetadataTooLarge
        | CheckpointError::DirectoryNotEmpty
        | CheckpointError::IsRoot
        | CheckpointError::RenameCycle => SyscallError::InvalidArgument,
        _ => SyscallError::Io,
    }
}

/// Map a user-region reservation failure to its stable v1 syscall error.
pub fn user_region_error_to_syscall(error: crate::process::UserRegionError) -> SyscallError {
    use crate::process::UserRegionError;

    match error {
        UserRegionError::Capacity | UserRegionError::AnonymousAddressSpaceExhausted => {
            SyscallError::OutOfMemory
        }
        UserRegionError::AddressOverflow => SyscallError::Overflow,
        _ => SyscallError::InvalidArgument,
    }
}

/// Map a process page-mapping failure to its stable v1 syscall error.
pub fn page_map_error_to_syscall<E>(error: crate::paging::ProcessPageMapError<E>) -> SyscallError {
    use crate::paging::{CandidateMapErrorKind, ProcessPageMapError};

    match error {
        ProcessPageMapError::Candidate(
            CandidateMapErrorKind::OutOfFrames
            | CandidateMapErrorKind::MappingCapacity
            | CandidateMapErrorKind::TableCapacity,
        ) => SyscallError::OutOfMemory,
        ProcessPageMapError::Candidate(CandidateMapErrorKind::TableMemory(_)) => SyscallError::Io,
        ProcessPageMapError::Candidate(CandidateMapErrorKind::Mapping(_)) => {
            SyscallError::InvalidArgument
        }
        _ => SyscallError::InvalidArgument,
    }
}

/// Compute the initial user stack base just below the lower-half canonical end
/// for the given active linear address width and stack size in pages.
pub fn initial_user_stack_base(
    virtual_address_bits: u8,
    stack_pages: usize,
) -> Result<u64, SyscallError> {
    let stack_bytes = (stack_pages as u64)
        .checked_mul(crate::paging::PAGE_SIZE)
        .ok_or(SyscallError::Overflow)?;
    let lower_half_shift = u32::from(
        virtual_address_bits
            .checked_sub(1)
            .ok_or(SyscallError::InvalidArgument)?,
    );
    let stack_top = 1u64
        .checked_shl(lower_half_shift)
        .ok_or(SyscallError::InvalidArgument)?;
    stack_top
        .checked_sub(stack_bytes)
        .ok_or(SyscallError::InvalidArgument)
}

/// Decode a v1 syscall number and its register arguments without touching user memory.
///
/// The exit status uses the low 32 bits of RDI, interpreted as a signed value.
/// A zero-length write preserves the supplied pointer without validating it; the
/// eventual syscall implementation must return zero before inspecting that pointer.
pub const fn decode_syscall(
    syscall_number: u64,
    arguments: SyscallArguments,
) -> Result<SyscallRequest, SyscallError> {
    match syscall_number {
        number::ABI_VERSION => Ok(SyscallRequest::AbiVersion),
        number::EXIT => Ok(SyscallRequest::Exit {
            status: arguments.rdi as u32 as i32,
        }),
        number::WRITE => {
            if arguments.rdx > MAX_WRITE_BYTES {
                return Err(SyscallError::TooBig);
            }
            Ok(SyscallRequest::Write {
                fd: arguments.rdi,
                user_buffer: arguments.rsi,
                length: arguments.rdx as usize,
            })
        }
        number::WAIT => Ok(SyscallRequest::Wait {
            child_pid: arguments.rdi,
            status_address: if arguments.rsi == 0 {
                None
            } else {
                Some(arguments.rsi)
            },
        }),
        number::SPAWN => {
            if arguments.rsi == 0 {
                return Err(SyscallError::InvalidArgument);
            }
            if arguments.rsi > MAX_SPAWN_IMAGE_BYTES {
                return Err(SyscallError::TooBig);
            }
            if arguments.rdx == 0 || arguments.rdx > MAX_SPAWN_STACK_PAGES {
                return Err(SyscallError::InvalidArgument);
            }
            Ok(SyscallRequest::Spawn {
                image_address: arguments.rdi,
                image_length: arguments.rsi as usize,
                stack_pages: arguments.rdx as usize,
            })
        }
        number::EXEC => {
            if arguments.rsi == 0 {
                return Err(SyscallError::InvalidArgument);
            }
            if arguments.rsi > MAX_SPAWN_IMAGE_BYTES {
                return Err(SyscallError::TooBig);
            }
            if arguments.rdx == 0 || arguments.rdx > MAX_SPAWN_STACK_PAGES {
                return Err(SyscallError::InvalidArgument);
            }
            Ok(SyscallRequest::Exec {
                image_address: arguments.rdi,
                image_length: arguments.rsi as usize,
                stack_pages: arguments.rdx as usize,
            })
        }
        number::MMAP => {
            if arguments.rdi == 0 {
                return Err(SyscallError::InvalidArgument);
            }
            if arguments.rdi > USER_ANONYMOUS_PAGE_BYTES {
                return Err(SyscallError::TooBig);
            }
            Ok(SyscallRequest::Mmap {
                length: arguments.rdi,
            })
        }
        number::MUNMAP => {
            if arguments.rsi != USER_ANONYMOUS_PAGE_BYTES
                || arguments.rdi & (crate::paging::PAGE_SIZE - 1) != 0
            {
                return Err(SyscallError::InvalidArgument);
            }
            Ok(SyscallRequest::Munmap {
                address: arguments.rdi,
            })
        }
        number::MMAP_REGION => {
            if arguments.rdi == 0 {
                return Err(SyscallError::InvalidArgument);
            }
            if arguments.rdi > MAX_USER_ANONYMOUS_REGION_BYTES {
                return Err(SyscallError::TooBig);
            }
            Ok(SyscallRequest::MmapRegion {
                length: arguments.rdi,
            })
        }
        number::MUNMAP_REGION => {
            if arguments.rsi > MAX_USER_ANONYMOUS_REGION_BYTES {
                return Err(SyscallError::TooBig);
            }
            if arguments.rsi == 0
                || arguments.rdi & (crate::paging::PAGE_SIZE - 1) != 0
                || arguments.rsi & (crate::paging::PAGE_SIZE - 1) != 0
            {
                return Err(SyscallError::InvalidArgument);
            }
            Ok(SyscallRequest::MunmapRegion {
                address: arguments.rdi,
                length: arguments.rsi,
            })
        }
        number::CLOSE => Ok(SyscallRequest::Close { fd: arguments.rdi }),
        number::DUP => Ok(SyscallRequest::Duplicate { fd: arguments.rdi }),
        number::OPEN => {
            if arguments.rdi == 0
                || arguments.rsi & !OPEN_FLAGS_MASK != 0
                || (arguments.rsi & OPEN_FLAG_TRUNCATE != 0 && arguments.rsi & OPEN_FLAG_WRITE == 0)
            {
                return Err(SyscallError::InvalidArgument);
            }
            Ok(SyscallRequest::Open {
                path_address: arguments.rdi,
                flags: arguments.rsi,
            })
        }
        number::READ => {
            if arguments.rdx > MAX_READ_BYTES {
                return Err(SyscallError::TooBig);
            }
            Ok(SyscallRequest::Read {
                fd: arguments.rdi,
                user_buffer: arguments.rsi,
                length: arguments.rdx as usize,
            })
        }
        number::SPAWN_PATH => {
            if arguments.rdi == 0 || arguments.rsi == 0 || arguments.rsi > MAX_SPAWN_STACK_PAGES {
                return Err(SyscallError::InvalidArgument);
            }
            Ok(SyscallRequest::SpawnPath {
                path_address: arguments.rdi,
                stack_pages: arguments.rsi as usize,
            })
        }
        number::EXEC_PATH => {
            if arguments.rdi == 0 || arguments.rsi == 0 || arguments.rsi > MAX_SPAWN_STACK_PAGES {
                return Err(SyscallError::InvalidArgument);
            }
            Ok(SyscallRequest::ExecPath {
                path_address: arguments.rdi,
                stack_pages: arguments.rsi as usize,
            })
        }
        number::CHDIR => {
            if arguments.rdi == 0 {
                return Err(SyscallError::InvalidArgument);
            }
            Ok(SyscallRequest::Chdir {
                path_address: arguments.rdi,
            })
        }
        number::GETCWD => {
            if arguments.rsi == 0 {
                return Err(SyscallError::InvalidArgument);
            }
            if arguments.rsi > (MAX_PATH_BYTES + 1) as u64 {
                return Err(SyscallError::TooBig);
            }
            Ok(SyscallRequest::Getcwd {
                user_buffer: arguments.rdi,
                capacity: arguments.rsi as usize,
            })
        }
        number::SPAWN_PATH_ARGV => {
            if arguments.rdi == 0 || arguments.rsi == 0 || arguments.rsi > MAX_SPAWN_STACK_PAGES {
                return Err(SyscallError::InvalidArgument);
            }
            Ok(SyscallRequest::SpawnPathArgv {
                path_address: arguments.rdi,
                stack_pages: arguments.rsi as usize,
                argv_address: arguments.r10,
                envp_address: arguments.r8,
            })
        }
        number::EXEC_PATH_ARGV => {
            if arguments.rdi == 0 || arguments.rsi == 0 || arguments.rsi > MAX_SPAWN_STACK_PAGES {
                return Err(SyscallError::InvalidArgument);
            }
            Ok(SyscallRequest::ExecPathArgv {
                path_address: arguments.rdi,
                stack_pages: arguments.rsi as usize,
                argv_address: arguments.r10,
                envp_address: arguments.r8,
            })
        }
        number::MKDIR => {
            if arguments.rdi == 0 {
                return Err(SyscallError::InvalidArgument);
            }
            Ok(SyscallRequest::Mkdir {
                path_address: arguments.rdi,
            })
        }
        _ => Err(SyscallError::NoSys),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        decode_syscall, descriptor_error_to_syscall, initial_user_stack_base, number,
        page_map_error_to_syscall, sanitize_user_iret_frame, sanitize_user_syscall_return_frame,
        user_region_error_to_syscall, SyscallArguments, SyscallError, SyscallRequest,
        UserIretFrame, UserIretFrameError, ABI_VERSION, MAX_SPAWN_IMAGE_BYTES,
        MAX_SPAWN_STACK_PAGES, MAX_USER_ANONYMOUS_REGION_BYTES, MAX_WRITE_BYTES, SAFE_USER_RFLAGS,
        USER_ANONYMOUS_PAGE_BYTES, USER_CODE_SELECTOR, USER_DATA_SELECTOR,
    };

    const EMPTY_ARGUMENTS: SyscallArguments = SyscallArguments {
        rdi: 0,
        rsi: 0,
        rdx: 0,
        r10: 0,
        r8: 0,
        r9: 0,
    };

    fn valid_iret_frame() -> UserIretFrame {
        UserIretFrame {
            instruction_pointer: 0x4000_0000,
            code_selector: u64::from(USER_CODE_SELECTOR),
            flags: 0x202,
            stack_pointer: 0x7fff_fff0,
            stack_selector: u64::from(USER_DATA_SELECTOR),
        }
    }

    #[test]
    fn error_mapping_helpers_preserve_stable_syscall_errors() {
        use crate::paging::{CandidateMapErrorKind, ProcessPageMapError};
        use crate::process::{ProcessTableError, UserRegionError};

        assert_eq!(
            descriptor_error_to_syscall(ProcessTableError::BadFileDescriptor),
            SyscallError::BadFileDescriptor
        );
        assert_eq!(
            descriptor_error_to_syscall(ProcessTableError::DescriptorTableFull),
            SyscallError::TooManyOpenFiles
        );
        assert_eq!(
            descriptor_error_to_syscall(ProcessTableError::NoChild),
            SyscallError::InvalidArgument
        );

        assert_eq!(
            user_region_error_to_syscall(UserRegionError::Capacity),
            SyscallError::OutOfMemory
        );
        assert_eq!(
            user_region_error_to_syscall(UserRegionError::AnonymousAddressSpaceExhausted),
            SyscallError::OutOfMemory
        );
        assert_eq!(
            user_region_error_to_syscall(UserRegionError::AddressOverflow),
            SyscallError::Overflow
        );
        assert_eq!(
            user_region_error_to_syscall(UserRegionError::Overlap),
            SyscallError::InvalidArgument
        );

        assert_eq!(
            page_map_error_to_syscall::<()>(ProcessPageMapError::<()>::Candidate(
                CandidateMapErrorKind::OutOfFrames
            )),
            SyscallError::OutOfMemory
        );
        assert_eq!(
            page_map_error_to_syscall::<()>(ProcessPageMapError::<()>::Candidate(
                CandidateMapErrorKind::TableMemory(())
            )),
            SyscallError::Io
        );
        assert_eq!(
            page_map_error_to_syscall::<()>(ProcessPageMapError::<()>::Candidate(
                CandidateMapErrorKind::MappingAlreadyPresent
            )),
            SyscallError::InvalidArgument
        );
    }

    #[test]
    fn rwfs_errors_map_to_stable_filesystem_syscall_errors() {
        use crate::block::BlockIoError;
        use crate::rwfs::CheckpointError;

        for (error, expected) in [
            (
                CheckpointError::NotFound,
                SyscallError::NoSuchFileOrDirectory,
            ),
            (CheckpointError::IsDirectory, SyscallError::IsDirectory),
            (
                CheckpointError::PermissionDenied,
                SyscallError::PermissionDenied,
            ),
            (CheckpointError::NoSpace, SyscallError::NoSpace),
            (CheckpointError::InodeTableFull, SyscallError::NoSpace),
            (CheckpointError::NotDirectory, SyscallError::NotDirectory),
            (CheckpointError::ReadOnly, SyscallError::NotSupported),
            (CheckpointError::InvalidName, SyscallError::InvalidArgument),
            (CheckpointError::AlreadyExists, SyscallError::AlreadyExists),
            (
                CheckpointError::BlockIo(BlockIoError::DeviceFailure),
                SyscallError::Io,
            ),
            (CheckpointError::StaleCheckpoint, SyscallError::Io),
            (CheckpointError::CorruptRoots, SyscallError::Io),
            (CheckpointError::ChecksumMismatch, SyscallError::Io),
        ] {
            assert_eq!(
                super::rwfs_error_to_syscall(error),
                expected,
                "{error:?} must map stably"
            );
        }
    }

    #[test]
    fn initial_user_stack_base_is_below_the_lower_half_end() {
        assert_eq!(
            initial_user_stack_base(48, 2),
            Ok((1u64 << 47) - 2 * crate::paging::PAGE_SIZE)
        );
        assert_eq!(
            initial_user_stack_base(0, 2),
            Err(SyscallError::InvalidArgument)
        );
        assert_eq!(
            initial_user_stack_base(48, usize::MAX),
            Err(SyscallError::Overflow)
        );
    }

    #[test]
    fn abi_version_and_syscall_numbers_are_stable() {
        assert_eq!(ABI_VERSION, 0x0001_0003);
        assert_eq!(number::ABI_VERSION, 0);
        assert_eq!(number::EXIT, 1);
        assert_eq!(number::WRITE, 2);
        assert_eq!(number::WAIT, 3);
        assert_eq!(number::MMAP, 4);
        assert_eq!(number::MUNMAP, 5);
        assert_eq!(number::CLOSE, 6);
        assert_eq!(number::DUP, 7);
        assert_eq!(number::MMAP_REGION, 8);
        assert_eq!(number::MUNMAP_REGION, 9);
        assert_eq!(number::SPAWN, 10);
        assert_eq!(number::EXEC, 11);
        assert_eq!(number::OPEN, 12);
        assert_eq!(number::READ, 13);
        assert_eq!(number::SPAWN_PATH, 14);
        assert_eq!(number::EXEC_PATH, 15);
        assert_eq!(number::CHDIR, 16);
        assert_eq!(number::GETCWD, 17);
        assert_eq!(number::SPAWN_PATH_ARGV, 18);
        assert_eq!(number::EXEC_PATH_ARGV, 19);
        assert_eq!(number::MKDIR, 20);
        assert_eq!(
            decode_syscall(number::ABI_VERSION, EMPTY_ARGUMENTS),
            Ok(SyscallRequest::AbiVersion)
        );
    }

    #[test]
    fn exec_decodes_like_spawn_and_rejects_invalid_bounds() {
        let arguments = SyscallArguments {
            rdi: 0x4000,
            rsi: MAX_SPAWN_IMAGE_BYTES,
            rdx: MAX_SPAWN_STACK_PAGES,
            ..EMPTY_ARGUMENTS
        };
        assert_eq!(
            decode_syscall(number::EXEC, arguments),
            Ok(SyscallRequest::Exec {
                image_address: 0x4000,
                image_length: MAX_SPAWN_IMAGE_BYTES as usize,
                stack_pages: MAX_SPAWN_STACK_PAGES as usize,
            })
        );
        for (image_length, stack_pages, expected) in [
            (0, 1, SyscallError::InvalidArgument),
            (MAX_SPAWN_IMAGE_BYTES + 1, 1, SyscallError::TooBig),
            (1, 0, SyscallError::InvalidArgument),
            (1, MAX_SPAWN_STACK_PAGES + 1, SyscallError::InvalidArgument),
        ] {
            let arguments = SyscallArguments {
                rsi: image_length,
                rdx: stack_pages,
                ..EMPTY_ARGUMENTS
            };
            assert_eq!(decode_syscall(number::EXEC, arguments), Err(expected));
        }
    }

    #[test]
    fn error_numbers_encode_as_negative_i64_results() {
        assert_eq!(SyscallError::InvalidArgument.return_value(), -1);
        assert_eq!(SyscallError::BadFileDescriptor.return_value(), -2);
        assert_eq!(SyscallError::Fault.return_value(), -3);
        assert_eq!(SyscallError::OutOfMemory.return_value(), -4);
        assert_eq!(SyscallError::NoChild.return_value(), -5);
        assert_eq!(SyscallError::Interrupted.return_value(), -6);
        assert_eq!(SyscallError::Io.return_value(), -7);
        assert_eq!(SyscallError::NoSys.return_value(), -8);
        assert_eq!(SyscallError::TooBig.return_value(), -9);
        assert_eq!(SyscallError::Overflow.return_value(), -10);
        assert_eq!(SyscallError::NotSupported.return_value(), -11);
        assert_eq!(SyscallError::TooManyOpenFiles.return_value(), -12);
        assert_eq!(SyscallError::NoSuchFileOrDirectory.return_value(), -13);
        assert_eq!(SyscallError::IsDirectory.return_value(), -14);
        assert_eq!(SyscallError::PermissionDenied.return_value(), -15);
        assert_eq!(SyscallError::NoSpace.return_value(), -16);
        assert_eq!(SyscallError::NotDirectory.return_value(), -17);
    }

    #[test]
    fn open_decoding_validates_flags_and_path_pointer() {
        use super::{OPEN_FLAG_CREATE, OPEN_FLAG_TRUNCATE, OPEN_FLAG_WRITE};
        for flags in [
            0,
            OPEN_FLAG_WRITE,
            OPEN_FLAG_CREATE,
            OPEN_FLAG_WRITE | OPEN_FLAG_CREATE | OPEN_FLAG_TRUNCATE,
        ] {
            let arguments = SyscallArguments {
                rdi: 0x4000,
                rsi: flags,
                ..EMPTY_ARGUMENTS
            };
            assert_eq!(
                decode_syscall(number::OPEN, arguments),
                Ok(SyscallRequest::Open {
                    path_address: 0x4000,
                    flags,
                })
            );
        }
        for (path, flags) in [
            (0, 0),
            (0x4000, OPEN_FLAG_TRUNCATE),
            (0x4000, OPEN_FLAG_CREATE | OPEN_FLAG_TRUNCATE),
            (0x4000, 1 << 3),
            (0x4000, u64::MAX),
        ] {
            let arguments = SyscallArguments {
                rdi: path,
                rsi: flags,
                ..EMPTY_ARGUMENTS
            };
            assert_eq!(
                decode_syscall(number::OPEN, arguments),
                Err(SyscallError::InvalidArgument),
                "path={path:#x} flags={flags:#x} must be rejected"
            );
        }
    }

    #[test]
    fn read_decoding_mirrors_write_bounds() {
        let zero_length = SyscallArguments {
            rdi: 0,
            rsi: u64::MAX,
            ..EMPTY_ARGUMENTS
        };
        assert_eq!(
            decode_syscall(number::READ, zero_length),
            Ok(SyscallRequest::Read {
                fd: 0,
                user_buffer: u64::MAX,
                length: 0,
            })
        );
        let maximum = SyscallArguments {
            rdi: 3,
            rsi: 0x4000,
            rdx: super::MAX_READ_BYTES,
            ..EMPTY_ARGUMENTS
        };
        assert_eq!(
            decode_syscall(number::READ, maximum),
            Ok(SyscallRequest::Read {
                fd: 3,
                user_buffer: 0x4000,
                length: super::MAX_READ_BYTES as usize,
            })
        );
        let oversized = SyscallArguments {
            rdx: super::MAX_READ_BYTES + 1,
            ..EMPTY_ARGUMENTS
        };
        assert_eq!(
            decode_syscall(number::READ, oversized),
            Err(SyscallError::TooBig)
        );
    }

    #[test]
    fn path_spawn_and_exec_decoding_validate_pointer_and_stack_pages() {
        for number in [number::SPAWN_PATH, number::EXEC_PATH] {
            let arguments = SyscallArguments {
                rdi: 0x4000,
                rsi: MAX_SPAWN_STACK_PAGES,
                ..EMPTY_ARGUMENTS
            };
            let decoded = decode_syscall(number, arguments).unwrap();
            match (number, decoded) {
                (
                    number::SPAWN_PATH,
                    SyscallRequest::SpawnPath {
                        path_address,
                        stack_pages,
                    },
                ) => {
                    assert_eq!(
                        (path_address, stack_pages),
                        (0x4000, MAX_SPAWN_STACK_PAGES as usize)
                    );
                }
                (
                    number::EXEC_PATH,
                    SyscallRequest::ExecPath {
                        path_address,
                        stack_pages,
                    },
                ) => {
                    assert_eq!(
                        (path_address, stack_pages),
                        (0x4000, MAX_SPAWN_STACK_PAGES as usize)
                    );
                }
                _ => panic!("path launch decoded to the wrong request shape"),
            }
            for (path, stack_pages) in [(0, 1), (0x4000, 0), (0x4000, MAX_SPAWN_STACK_PAGES + 1)] {
                let arguments = SyscallArguments {
                    rdi: path,
                    rsi: stack_pages,
                    ..EMPTY_ARGUMENTS
                };
                assert_eq!(
                    decode_syscall(number, arguments),
                    Err(SyscallError::InvalidArgument)
                );
            }
        }
    }

    #[test]
    fn close_and_duplicate_decode_the_descriptor_argument() {
        let arguments = SyscallArguments {
            rdi: 3,
            ..EMPTY_ARGUMENTS
        };
        assert_eq!(
            decode_syscall(number::CLOSE, arguments),
            Ok(SyscallRequest::Close { fd: 3 })
        );
        assert_eq!(
            decode_syscall(number::DUP, arguments),
            Ok(SyscallRequest::Duplicate { fd: 3 })
        );
    }

    #[test]
    fn exit_status_is_the_signed_low_32_bits_of_rdi() {
        let arguments = SyscallArguments {
            rdi: 0xfeed_beef_ffff_fffe,
            ..EMPTY_ARGUMENTS
        };
        assert_eq!(
            decode_syscall(number::EXIT, arguments),
            Ok(SyscallRequest::Exit { status: -2 })
        );
    }

    #[test]
    fn write_decoding_accepts_zero_and_maximum_lengths_without_pointer_access() {
        let zero_length = SyscallArguments {
            rdi: 1,
            rsi: u64::MAX,
            ..EMPTY_ARGUMENTS
        };
        assert_eq!(
            decode_syscall(number::WRITE, zero_length),
            Ok(SyscallRequest::Write {
                fd: 1,
                user_buffer: u64::MAX,
                length: 0,
            })
        );

        let maximum = SyscallArguments {
            rdi: 2,
            rsi: 0x4000,
            rdx: MAX_WRITE_BYTES,
            ..EMPTY_ARGUMENTS
        };
        assert_eq!(
            decode_syscall(number::WRITE, maximum),
            Ok(SyscallRequest::Write {
                fd: 2,
                user_buffer: 0x4000,
                length: MAX_WRITE_BYTES as usize,
            })
        );
    }

    #[test]
    fn write_larger_than_the_v1_limit_is_rejected() {
        let arguments = SyscallArguments {
            rdx: MAX_WRITE_BYTES + 1,
            ..EMPTY_ARGUMENTS
        };
        assert_eq!(
            decode_syscall(number::WRITE, arguments),
            Err(SyscallError::TooBig)
        );
    }

    #[test]
    fn spawn_decoding_accepts_bounded_image_and_stack_page_limits() {
        for (image_length, stack_pages) in [(1, 1), (MAX_SPAWN_IMAGE_BYTES, MAX_SPAWN_STACK_PAGES)]
        {
            let arguments = SyscallArguments {
                rdi: 0x4000,
                rsi: image_length,
                rdx: stack_pages,
                ..EMPTY_ARGUMENTS
            };
            assert_eq!(
                decode_syscall(number::SPAWN, arguments),
                Ok(SyscallRequest::Spawn {
                    image_address: 0x4000,
                    image_length: image_length as usize,
                    stack_pages: stack_pages as usize,
                })
            );
        }
    }

    #[test]
    fn spawn_decoding_rejects_empty_or_oversized_images_and_invalid_stack_pages() {
        let empty_image = SyscallArguments {
            rsi: 0,
            rdx: 1,
            ..EMPTY_ARGUMENTS
        };
        assert_eq!(
            decode_syscall(number::SPAWN, empty_image),
            Err(SyscallError::InvalidArgument)
        );

        let oversized_image = SyscallArguments {
            rsi: MAX_SPAWN_IMAGE_BYTES + 1,
            rdx: 1,
            ..EMPTY_ARGUMENTS
        };
        assert_eq!(
            decode_syscall(number::SPAWN, oversized_image),
            Err(SyscallError::TooBig)
        );

        for stack_pages in [0, MAX_SPAWN_STACK_PAGES + 1] {
            let invalid_stack = SyscallArguments {
                rsi: 1,
                rdx: stack_pages,
                ..EMPTY_ARGUMENTS
            };
            assert_eq!(
                decode_syscall(number::SPAWN, invalid_stack),
                Err(SyscallError::InvalidArgument)
            );
        }
    }

    #[test]
    fn wait_decoding_distinguishes_optional_status_pointer() {
        assert_eq!(
            decode_syscall(number::WAIT, EMPTY_ARGUMENTS),
            Ok(SyscallRequest::Wait {
                child_pid: 0,
                status_address: None,
            })
        );

        let arguments = SyscallArguments {
            rdi: 42,
            rsi: 0x7000,
            ..EMPTY_ARGUMENTS
        };
        assert_eq!(
            decode_syscall(number::WAIT, arguments),
            Ok(SyscallRequest::Wait {
                child_pid: 42,
                status_address: Some(0x7000),
            })
        );
    }

    #[test]
    fn anonymous_mapping_requests_are_page_bounded_and_unmap_is_exactly_one_page() {
        assert_eq!(
            decode_syscall(
                number::MMAP,
                SyscallArguments {
                    rdi: 1,
                    ..EMPTY_ARGUMENTS
                }
            ),
            Ok(SyscallRequest::Mmap { length: 1 })
        );
        assert_eq!(
            decode_syscall(
                number::MMAP,
                SyscallArguments {
                    rdi: USER_ANONYMOUS_PAGE_BYTES,
                    ..EMPTY_ARGUMENTS
                }
            ),
            Ok(SyscallRequest::Mmap {
                length: USER_ANONYMOUS_PAGE_BYTES
            })
        );
        assert_eq!(
            decode_syscall(number::MMAP, EMPTY_ARGUMENTS),
            Err(SyscallError::InvalidArgument)
        );
        assert_eq!(
            decode_syscall(
                number::MMAP,
                SyscallArguments {
                    rdi: USER_ANONYMOUS_PAGE_BYTES + 1,
                    ..EMPTY_ARGUMENTS
                }
            ),
            Err(SyscallError::TooBig)
        );
        assert_eq!(
            decode_syscall(
                number::MUNMAP,
                SyscallArguments {
                    rdi: 0x4000,
                    rsi: USER_ANONYMOUS_PAGE_BYTES,
                    ..EMPTY_ARGUMENTS
                }
            ),
            Ok(SyscallRequest::Munmap { address: 0x4000 })
        );
        assert_eq!(
            decode_syscall(
                number::MUNMAP,
                SyscallArguments {
                    rdi: 0x4001,
                    rsi: USER_ANONYMOUS_PAGE_BYTES,
                    ..EMPTY_ARGUMENTS
                }
            ),
            Err(SyscallError::InvalidArgument)
        );
        assert_eq!(
            decode_syscall(
                number::MUNMAP,
                SyscallArguments {
                    rdi: 0x4000,
                    rsi: USER_ANONYMOUS_PAGE_BYTES * 2,
                    ..EMPTY_ARGUMENTS
                }
            ),
            Err(SyscallError::InvalidArgument)
        );
    }

    #[test]
    fn multi_page_mapping_requests_are_bounded_and_exactly_unmapped() {
        assert_eq!(
            decode_syscall(
                number::MMAP_REGION,
                SyscallArguments {
                    rdi: USER_ANONYMOUS_PAGE_BYTES + 1,
                    ..EMPTY_ARGUMENTS
                }
            ),
            Ok(SyscallRequest::MmapRegion {
                length: USER_ANONYMOUS_PAGE_BYTES + 1,
            })
        );
        assert_eq!(
            decode_syscall(
                number::MMAP_REGION,
                SyscallArguments {
                    rdi: MAX_USER_ANONYMOUS_REGION_BYTES,
                    ..EMPTY_ARGUMENTS
                }
            ),
            Ok(SyscallRequest::MmapRegion {
                length: MAX_USER_ANONYMOUS_REGION_BYTES,
            })
        );
        assert_eq!(
            decode_syscall(number::MMAP_REGION, EMPTY_ARGUMENTS),
            Err(SyscallError::InvalidArgument)
        );
        assert_eq!(
            decode_syscall(
                number::MMAP_REGION,
                SyscallArguments {
                    rdi: MAX_USER_ANONYMOUS_REGION_BYTES + 1,
                    ..EMPTY_ARGUMENTS
                }
            ),
            Err(SyscallError::TooBig)
        );
        assert_eq!(
            decode_syscall(
                number::MUNMAP_REGION,
                SyscallArguments {
                    rdi: 0x4000,
                    rsi: USER_ANONYMOUS_PAGE_BYTES * 2,
                    ..EMPTY_ARGUMENTS
                }
            ),
            Ok(SyscallRequest::MunmapRegion {
                address: 0x4000,
                length: USER_ANONYMOUS_PAGE_BYTES * 2,
            })
        );
        assert_eq!(
            decode_syscall(
                number::MUNMAP_REGION,
                SyscallArguments {
                    rdi: 0x4001,
                    rsi: USER_ANONYMOUS_PAGE_BYTES,
                    ..EMPTY_ARGUMENTS
                }
            ),
            Err(SyscallError::InvalidArgument)
        );
        assert_eq!(
            decode_syscall(
                number::MUNMAP_REGION,
                SyscallArguments {
                    rdi: 0x4000,
                    rsi: 0,
                    ..EMPTY_ARGUMENTS
                }
            ),
            Err(SyscallError::InvalidArgument)
        );
        assert_eq!(
            decode_syscall(
                number::MUNMAP_REGION,
                SyscallArguments {
                    rdi: 0x4000,
                    rsi: MAX_USER_ANONYMOUS_REGION_BYTES + 1,
                    ..EMPTY_ARGUMENTS
                }
            ),
            Err(SyscallError::TooBig)
        );
    }

    #[test]
    fn v13_calls_decode_with_bounded_arguments() {
        for number in [number::CHDIR, number::MKDIR] {
            assert_eq!(
                decode_syscall(
                    number,
                    SyscallArguments {
                        rdi: 0x4000,
                        ..EMPTY_ARGUMENTS
                    }
                ),
                Ok(match number {
                    number::CHDIR => SyscallRequest::Chdir {
                        path_address: 0x4000
                    },
                    _ => SyscallRequest::Mkdir {
                        path_address: 0x4000
                    },
                })
            );
            assert_eq!(
                decode_syscall(number, EMPTY_ARGUMENTS),
                Err(SyscallError::InvalidArgument)
            );
        }
        // getcwd capacity bounds.
        assert_eq!(
            decode_syscall(
                number::GETCWD,
                SyscallArguments {
                    rdi: 0x4000,
                    rsi: super::MAX_PATH_BYTES as u64 + 1,
                    ..EMPTY_ARGUMENTS
                }
            ),
            Ok(SyscallRequest::Getcwd {
                user_buffer: 0x4000,
                capacity: super::MAX_PATH_BYTES + 1,
            })
        );
        assert_eq!(
            decode_syscall(number::GETCWD, EMPTY_ARGUMENTS),
            Err(SyscallError::InvalidArgument)
        );
        assert_eq!(
            decode_syscall(
                number::GETCWD,
                SyscallArguments {
                    rsi: super::MAX_PATH_BYTES as u64 + 2,
                    ..EMPTY_ARGUMENTS
                }
            ),
            Err(SyscallError::TooBig)
        );
        // argv launch: r10/r8 pass through unchecked (kernel copies bounds
        // them); null pointers and stack bounds still decode-reject.
        for number in [number::SPAWN_PATH_ARGV, number::EXEC_PATH_ARGV] {
            let arguments = SyscallArguments {
                rdi: 0x4000,
                rsi: 2,
                r10: 0x5000,
                r8: 0,
                ..EMPTY_ARGUMENTS
            };
            let decoded = decode_syscall(number, arguments).unwrap();
            let (path, pages, argv, envp) = match decoded {
                SyscallRequest::SpawnPathArgv {
                    path_address,
                    stack_pages,
                    argv_address,
                    envp_address,
                }
                | SyscallRequest::ExecPathArgv {
                    path_address,
                    stack_pages,
                    argv_address,
                    envp_address,
                } => (path_address, stack_pages, argv_address, envp_address),
                _ => panic!("argv launch decoded to the wrong request shape"),
            };
            assert_eq!((path, pages, argv, envp), (0x4000, 2, 0x5000, 0));
            assert_eq!(
                decode_syscall(
                    number,
                    SyscallArguments {
                        rsi: 1,
                        ..EMPTY_ARGUMENTS
                    }
                ),
                Err(SyscallError::InvalidArgument)
            );
        }
    }

    #[test]
    fn user_iret_frame_checks_selectors_addresses_alignment_and_sanitizes_flags() {
        let mut frame = valid_iret_frame();
        let sanitized = sanitize_user_iret_frame(frame, 48).unwrap().into_raw();
        assert_eq!(sanitized.instruction_pointer, frame.instruction_pointer);
        assert_eq!(sanitized.code_selector, u64::from(USER_CODE_SELECTOR));
        assert_eq!(sanitized.stack_selector, u64::from(USER_DATA_SELECTOR));
        assert_eq!(sanitized.flags, SAFE_USER_RFLAGS);
        assert_eq!(sanitized.stack_pointer, frame.stack_pointer);

        frame.code_selector = 0x08;
        assert_eq!(
            sanitize_user_iret_frame(frame, 48),
            Err(UserIretFrameError::InvalidSelectors)
        );
        frame = valid_iret_frame();
        frame.stack_selector = 0x10;
        assert_eq!(
            sanitize_user_iret_frame(frame, 48),
            Err(UserIretFrameError::InvalidSelectors)
        );
    }

    #[test]
    fn syscall_return_frame_preserves_valid_in_function_stack_alignment() {
        let mut frame = valid_iret_frame();
        frame.stack_pointer = 0x7fff_fff8;
        let sanitized = sanitize_user_syscall_return_frame(frame, 48)
            .unwrap()
            .into_raw();
        assert_eq!(sanitized.stack_pointer, 0x7fff_fff8);
        assert_eq!(sanitized.flags, SAFE_USER_RFLAGS);
    }

    #[test]
    fn user_iret_frame_rejects_bad_flags_and_non_user_addresses() {
        let mut frame = valid_iret_frame();
        frame.flags |= 3 << 12;
        assert_eq!(
            sanitize_user_iret_frame(frame, 48),
            Err(UserIretFrameError::InvalidFlags)
        );
        frame = valid_iret_frame();
        frame.flags &= !(1 << 1);
        assert_eq!(
            sanitize_user_iret_frame(frame, 48),
            Err(UserIretFrameError::InvalidFlags)
        );
        frame = valid_iret_frame();
        frame.instruction_pointer = 1 << 47;
        assert_eq!(
            sanitize_user_iret_frame(frame, 48),
            Err(UserIretFrameError::InvalidInstructionPointer)
        );
        frame = valid_iret_frame();
        frame.stack_pointer = 0x7fff_fff8;
        assert_eq!(
            sanitize_user_iret_frame(frame, 48),
            Err(UserIretFrameError::InvalidStackPointer)
        );
        frame = valid_iret_frame();
        frame.stack_pointer = 0x0000_8000_0000_0000;
        assert!(sanitize_user_iret_frame(frame, 48).is_ok());
        frame.stack_pointer += 16;
        assert_eq!(
            sanitize_user_iret_frame(frame, 48),
            Err(UserIretFrameError::InvalidStackPointer)
        );
        assert_eq!(
            sanitize_user_iret_frame(valid_iret_frame(), 52),
            Err(UserIretFrameError::InvalidAddressWidth)
        );
    }

    #[test]
    fn unassigned_numbers_return_enosys() {
        // 12–20 are assigned ABI v1.2/v1.3 numbers; 21 is unassigned.
        assert_eq!(
            decode_syscall(21, EMPTY_ARGUMENTS),
            Err(SyscallError::NoSys)
        );
        assert_eq!(
            decode_syscall(u64::MAX, EMPTY_ARGUMENTS),
            Err(SyscallError::NoSys)
        );
    }
}

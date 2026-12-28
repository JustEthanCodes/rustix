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
/// and error 18; minor 4 adds kernel-mediated credential verification
/// (21–22); minor 5 adds account management and sudo (23–26); minor 6 adds
/// unlink/rmdir/list_directory/stat/seek (27–31); minor 7 adds root-only
/// power_control (32); minor 8 adds pipe/kill/try_wait (33–35); minor 9
/// adds account_info (36); minor 10 adds rename/chmod/getpid/get_credentials/
/// metadata/clock_time/list_processes/sleep/list_directory_from (37–45) for
/// the expanded command-utility set; minor 11 adds
/// set_process_group/get_process_group (46–47), spawn_path_argv_remap
/// (48), terminal_ctrl_c_pending (49), kill targeting a process group via a
/// negative pid, and the `open` append flag. Syscall 50 adds
/// spawn_path_argv_remap_close_unmapped as an additive extension under
/// reported ABI 1.11; ABI minor 12 adds the bounded disk-management calls
/// (51–54); see `docs/architecture/syscall-abi.md`.
pub const ABI_MINOR: u16 = 12;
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
/// `open` flag: position at end-of-file and keep writes there (requires
/// `OPEN_FLAG_WRITE`; combined with `OPEN_FLAG_TRUNCATE` is invalid).
pub const OPEN_FLAG_APPEND: u64 = 1 << 3;
pub const OPEN_FLAGS_MASK: u64 =
    OPEN_FLAG_WRITE | OPEN_FLAG_CREATE | OPEN_FLAG_TRUNCATE | OPEN_FLAG_APPEND;
/// Maximum `(source fd, target fd)` pairs `spawn_path_argv_remap`
/// applies to the child. Mirrors `ProcessTable::MAX_FD_REMAPS`.
pub const MAX_FD_REMAPS: usize = crate::process::ProcessTable::MAX_FD_REMAPS;
pub const USER_ANONYMOUS_PAGE_BYTES: u64 = crate::paging::PAGE_SIZE;
pub const MAX_USER_ANONYMOUS_REGION_BYTES: u64 = 1 << 20;
pub const MAX_SPAWN_IMAGE_BYTES: u64 = 1 << 21;
pub const MAX_SPAWN_STACK_PAGES: u64 = 32;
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
    // ABI v1.2 filesystem numbers, implemented since v1.2. Unassigned
    // future numbers return `-ENOSYS` and must never be repurposed.
    pub const OPEN: u64 = 12;
    pub const READ: u64 = 13;
    pub const SPAWN_PATH: u64 = 14;
    pub const EXEC_PATH: u64 = 15;
    pub const CHDIR: u64 = 16;
    pub const GETCWD: u64 = 17;
    pub const SPAWN_PATH_ARGV: u64 = 18;
    pub const EXEC_PATH_ARGV: u64 = 19;
    pub const MKDIR: u64 = 20;
    pub const VERIFY_CREDENTIALS: u64 = 21;
    pub const SET_PASSWORD: u64 = 22;
    pub const CREATE_ACCOUNT: u64 = 23;
    pub const REMOVE_ACCOUNT: u64 = 24;
    pub const SET_ACCOUNT_ADMIN: u64 = 25;
    pub const SUDO_EXEC: u64 = 26;
    pub const UNLINK: u64 = 27;
    pub const RMDIR: u64 = 28;
    pub const LIST_DIRECTORY: u64 = 29;
    pub const STAT: u64 = 30;
    pub const SEEK: u64 = 31;
    pub const POWER_CONTROL: u64 = 32;
    pub const PIPE: u64 = 33;
    pub const KILL: u64 = 34;
    pub const TRY_WAIT: u64 = 35;
    pub const ACCOUNT_INFO: u64 = 36;
    // ABI v1.10 additions for the command-utility set. Unassigned future
    // numbers return `-ENOSYS` and must never be repurposed.
    pub const RENAME: u64 = 37;
    pub const CHMOD: u64 = 38;
    pub const GETPID: u64 = 39;
    pub const GET_CREDENTIALS: u64 = 40;
    pub const METADATA: u64 = 41;
    pub const CLOCK_TIME: u64 = 42;
    pub const LIST_PROCESSES: u64 = 43;
    pub const SLEEP: u64 = 44;
    pub const LIST_DIRECTORY_FROM: u64 = 45;
    // ABI v1.11 process-group / pipeline additions.
    pub const SET_PROCESS_GROUP: u64 = 46;
    pub const GET_PROCESS_GROUP: u64 = 47;
    pub const SPAWN_PATH_ARGV_REMAP: u64 = 48;
    pub const TERMINAL_CTRL_C_PENDING: u64 = 49;
    pub const SPAWN_PATH_ARGV_REMAP_CLOSE_UNMAPPED: u64 = 50;
    // ABI v1.12 disk-management additions (`diskutil` backing calls).
    pub const DISK_LIST: u64 = 51;
    pub const DISK_INFO: u64 = 52;
    pub const DISK_MOUNT: u64 = 53;
    pub const DISK_FORMAT: u64 = 54;
}

/// Bytes per `list_directory` record: name[32], kind u8, reserved[7], size u64 LE.
pub const DIRECTORY_RECORD_BYTES: usize = 48;
/// Maximum `list_directory` buffer capacity.
pub const MAX_DIRECTORY_BUFFER_BYTES: u64 = 8192;
/// Bytes written by `stat`: size u64 LE, kind u8, reserved[7].
pub const STAT_RESULT_BYTES: usize = 16;
/// `seek` whences.
pub const SEEK_SET: u64 = 0;
pub const SEEK_CUR: u64 = 1;
pub const SEEK_END: u64 = 2;
/// `power_control` action: flush writable mounts, then ACPI S5 shutdown.
pub const POWER_SHUTDOWN: u64 = 0;
/// `power_control` action: flush writable mounts, then FADT reset reboot.
pub const POWER_REBOOT: u64 = 1;
/// Signals accepted by `kill` (the whole v1 signal set; every one defaults
/// to terminating the target — there are no handlers or masks yet).
pub const SIGINT: u64 = 2;
pub const SIGKILL: u64 = 9;
pub const SIGTERM: u64 = 15;
/// Bytes written by `get_credentials`: uid u32 LE, primary gid u32 LE.
pub const CREDENTIALS_RESULT_BYTES: usize = 8;
/// Bytes written by `metadata`: size u64 LE, mode u16 LE, kind u8
/// (0 = file, 1 = directory), reserved[5], owner uid u32 LE, owner gid
/// u32 LE, reserved[6]. (The v1.6 `stat` 16-byte result is unchanged.)
pub const METADATA_RESULT_BYTES: usize = 32;
/// `metadata` kind byte for a regular file.
pub const METADATA_KIND_FILE: u8 = 0;
/// `metadata` kind byte for a directory.
pub const METADATA_KIND_DIRECTORY: u8 = 1;
/// Bytes per `disk_info`/`disk_list` record (fixed 304-byte wire record;
/// see `docs/architecture/syscall-abi.md`).
pub const DISK_INFO_BYTES: usize = 304;
/// Maximum disks reported by `disk_list` (managed + unmanaged slots).
pub const MAX_DISKS: usize = crate::storage::MAX_REPORTED_DISKS;
/// Maximum `disk_list` result capacity in bytes.
pub const MAX_DISK_LIST_BYTES: u64 = (MAX_DISKS * DISK_INFO_BYTES) as u64;
/// Explicit confirmation value required by `disk_format` (ASCII `RDSKFMAT`
/// little-endian). Passing anything else fails decode with `InvalidArgument`
/// before any device access.
pub const DISK_FORMAT_CONFIRM: u64 = u64::from_le_bytes(*b"RDSKFMAT");
/// `disk_info` flag bit: the device accepts writes.
pub const DISK_FLAG_WRITABLE: u32 = 1 << 0;
/// `disk_info` flag bit: the device supports flush.
pub const DISK_FLAG_FLUSH: u32 = 1 << 1;
/// `disk_info` flag bit: this volume is the boot root mounted at `/`.
pub const DISK_FLAG_BOOT_ROOT: u32 = 1 << 2;
/// `disk_info` filesystem kind: no filesystem detected.
pub const DISK_FS_NONE: u32 = 0;
/// `disk_info` filesystem kind: RWFS checkpoint volume.
pub const DISK_FS_RWFS: u32 = 1;
/// `disk_info` filesystem kind: non-blank device with unrecognized data.
pub const DISK_FS_FOREIGN: u32 = 2;
/// `disk_info` state: device present, no filesystem (format-eligible).
pub const DISK_STATE_UNFORMATTED: u32 = 0;
/// `disk_info` state: RWFS volume present, not mounted.
pub const DISK_STATE_FORMATTED_UNMOUNTED: u32 = 1;
/// `disk_info` state: RWFS volume mounted at a directory.
pub const DISK_STATE_MOUNTED: u32 = 2;
/// `disk_info` state: detected but unusable (init failed, read-only, or no
/// flush support).
pub const DISK_STATE_UNSUPPORTED: u32 = 3;
/// `disk_info` state: excess device beyond the managed capacity; reported
/// but never driven by the kernel.
pub const DISK_STATE_UNMANAGED: u32 = 4;
/// Bytes per `list_processes` record: pid u64 LE, parent pid u64 LE,
/// state u8 (0 = running, 1 = exited), reserved[7].
pub const PROCESS_RECORD_BYTES: usize = 24;
/// Maximum `list_processes` result capacity (one record per process slot).
pub const MAX_PROCESS_LIST_BYTES: u64 =
    (crate::process::MAX_PROCESSES * PROCESS_RECORD_BYTES) as u64;
/// `list_processes` state byte: the process is running.
pub const PROCESS_STATE_RUNNING: u8 = 0;
/// `list_processes` state byte: the process exited and awaits reaping.
pub const PROCESS_STATE_EXITED: u8 = 1;
/// `clock_time` kind: monotonic nanoseconds since the PIT tick origin
/// (nominal 100 Hz ticks; see `time::elapsed_nanos_for_ticks`).
pub const CLOCK_MONOTONIC: u64 = 0;
/// `clock_time` kind: CMOS RTC wall-clock Unix seconds (UTC assumed).
pub const CLOCK_WALL: u64 = 1;
/// Maximum one `sleep` request may park the caller (24 hours).
pub const MAX_SLEEP_NANOS: u64 = 86_400_000_000_000;
/// Maximum `chmod` mode bits accepted at decode (rwx + sticky + the
/// unsupported setuid/setgid bits, which `FileMode` then rejects).
pub const MAX_CHMOD_MODE: u64 = 0o7777;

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
    // Appended for ABI v1.11 pipe semantics; stable and never reused.
    WouldBlock = 19,
    BrokenPipe = 20,
    // Appended for ABI v1.12 disk management; stable and never reused.
    /// Disk already mounted elsewhere / format target is mounted.
    DeviceBusy = 21,
    /// Mount target carries no RWFS filesystem.
    NotFormatted = 22,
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
    VerifyCredentials {
        username_address: u64,
        password_address: u64,
        result_address: u64,
    },
    SetPassword {
        username_address: u64,
        password_address: u64,
    },
    CreateAccount {
        username_address: u64,
        password_address: u64,
        uid: u64,
        administrator: u64,
    },
    RemoveAccount {
        username_address: u64,
    },
    SetAccountAdmin {
        username_address: u64,
        administrator: u64,
    },
    SudoExec {
        password_address: u64,
        path_address: u64,
        stack_pages: usize,
        argv_address: u64,
        envp_address: u64,
    },
    Unlink {
        path_address: u64,
    },
    Rmdir {
        path_address: u64,
    },
    ListDirectory {
        path_address: u64,
        user_buffer: u64,
        capacity: usize,
    },
    Stat {
        path_address: u64,
        result_address: u64,
    },
    Seek {
        fd: u64,
        offset: i64,
        whence: u64,
    },
    PowerControl {
        action: u64,
    },
    Pipe,
    /// Raw signed target: positive is a pid, negative (two's complement
    /// in the u64 register) is a process-group id (`-pgid`), zero is
    /// rejected at decode.
    Kill {
        pid: u64,
        signal: u64,
    },
    TryWait {
        child_pid: u64,
        status_address: Option<u64>,
    },
    AccountInfo {
        username_address: u64,
        result_address: u64,
        capacity: usize,
    },
    Rename {
        old_path_address: u64,
        new_path_address: u64,
    },
    Chmod {
        path_address: u64,
        mode: u64,
    },
    Getpid,
    GetCredentials {
        result_address: u64,
    },
    Metadata {
        path_address: u64,
        result_address: u64,
    },
    ClockTime {
        kind: u64,
    },
    ListProcesses {
        user_buffer: u64,
        capacity: usize,
    },
    Sleep {
        nanos: u64,
    },
    ListDirectoryFrom {
        path_address: u64,
        user_buffer: u64,
        capacity: usize,
        offset_records: u64,
    },
    SetProcessGroup {
        pid: u64,
        pgid: u64,
    },
    GetProcessGroup {
        pid: u64,
    },
    SpawnPathArgvRemap {
        path_address: u64,
        stack_pages: usize,
        argv_address: u64,
        envp_address: u64,
        remap_address: u64,
        remap_count: usize,
        close_unmapped: bool,
    },
    TerminalCtrlCPending,
    /// `disk_list`: copy up to `capacity` bytes of fixed disk records into
    /// the caller buffer; returns the record byte count written.
    DiskList {
        user_buffer: u64,
        capacity: usize,
    },
    /// `disk_info`: write one fixed record for disk `index`.
    DiskInfo {
        index: u64,
        result_address: u64,
    },
    /// `disk_mount`: mount formatted disk `index` at the NUL-terminated
    /// absolute path `mountpoint_address`.
    DiskMount {
        index: u64,
        mountpoint_address: u64,
    },
    /// `disk_format`: destructively format disk `index` as RWFS. Decode
    /// already enforced the explicit confirmation value.
    DiskFormat {
        index: u64,
    },
}

/// Wire layout written by `verify_credentials` on success (12 bytes).
pub const CREDENTIAL_RESULT_BYTES: usize = 12;
/// Maximum `account_info` result capacity: 12-byte credential prefix plus
/// the longest home (128 + NUL) and shell (64 + NUL) strings, rounded up.
pub const ACCOUNT_INFO_MAX_BYTES: u64 = 512;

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
        ProcessTableError::PipeTableFull => SyscallError::NoSpace,
        ProcessTableError::PipeEmpty | ProcessTableError::PipeFull => SyscallError::WouldBlock,
        ProcessTableError::PipeClosed => SyscallError::BrokenPipe,
        ProcessTableError::AlreadyExited | ProcessTableError::InvalidProcess => {
            SyscallError::NoChild
        }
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

/// Map an account-store failure to its stable v1 syscall error.
pub fn accounts_error_to_syscall(error: crate::accounts::AccountsError) -> SyscallError {
    use crate::accounts::AccountsError;

    match error {
        AccountsError::Filesystem(error) => rwfs_error_to_syscall(error),
        AccountsError::NoSuchAccount => SyscallError::NoSuchFileOrDirectory,
        AccountsError::PermissionDenied => SyscallError::PermissionDenied,
        AccountsError::InvalidPassword => SyscallError::InvalidArgument,
        AccountsError::DuplicateAccount => SyscallError::AlreadyExists,
        AccountsError::InvalidId => SyscallError::InvalidArgument,
        AccountsError::BufferTooSmall => SyscallError::TooBig,
        AccountsError::StoreTooLarge => SyscallError::Io,
        AccountsError::AccountsFull => SyscallError::NoSpace,
        AccountsError::InvalidPasswd | AccountsError::InvalidShadow => SyscallError::Io,
        AccountsError::EntropyUnavailable => SyscallError::Io,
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
                || (arguments.rsi & OPEN_FLAG_APPEND != 0
                    && (arguments.rsi & OPEN_FLAG_WRITE == 0
                        || arguments.rsi & OPEN_FLAG_TRUNCATE != 0))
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
        number::VERIFY_CREDENTIALS => {
            if arguments.rdi == 0 || arguments.rsi == 0 || arguments.rdx == 0 {
                return Err(SyscallError::InvalidArgument);
            }
            Ok(SyscallRequest::VerifyCredentials {
                username_address: arguments.rdi,
                password_address: arguments.rsi,
                result_address: arguments.rdx,
            })
        }
        number::SET_PASSWORD => {
            if arguments.rdi == 0 || arguments.rsi == 0 {
                return Err(SyscallError::InvalidArgument);
            }
            Ok(SyscallRequest::SetPassword {
                username_address: arguments.rdi,
                password_address: arguments.rsi,
            })
        }
        number::CREATE_ACCOUNT => {
            if arguments.rdi == 0 || arguments.r10 > 1 {
                return Err(SyscallError::InvalidArgument);
            }
            Ok(SyscallRequest::CreateAccount {
                username_address: arguments.rdi,
                password_address: arguments.rsi,
                uid: arguments.rdx,
                administrator: arguments.r10,
            })
        }
        number::REMOVE_ACCOUNT => {
            if arguments.rdi == 0 {
                return Err(SyscallError::InvalidArgument);
            }
            Ok(SyscallRequest::RemoveAccount {
                username_address: arguments.rdi,
            })
        }
        number::SET_ACCOUNT_ADMIN => {
            if arguments.rdi == 0 || arguments.rsi > 1 {
                return Err(SyscallError::InvalidArgument);
            }
            Ok(SyscallRequest::SetAccountAdmin {
                username_address: arguments.rdi,
                administrator: arguments.rsi,
            })
        }
        number::SUDO_EXEC => {
            if arguments.rdi == 0
                || arguments.rsi == 0
                || arguments.rdx == 0
                || arguments.rdx > MAX_SPAWN_STACK_PAGES
            {
                return Err(SyscallError::InvalidArgument);
            }
            Ok(SyscallRequest::SudoExec {
                password_address: arguments.rdi,
                path_address: arguments.rsi,
                stack_pages: arguments.rdx as usize,
                argv_address: arguments.r10,
                envp_address: arguments.r8,
            })
        }
        number::UNLINK | number::RMDIR => {
            if arguments.rdi == 0 {
                return Err(SyscallError::InvalidArgument);
            }
            Ok(if syscall_number == number::UNLINK {
                SyscallRequest::Unlink {
                    path_address: arguments.rdi,
                }
            } else {
                SyscallRequest::Rmdir {
                    path_address: arguments.rdi,
                }
            })
        }
        number::LIST_DIRECTORY => {
            if arguments.rdi == 0 || arguments.rsi == 0 || arguments.rdx == 0 {
                return Err(SyscallError::InvalidArgument);
            }
            if arguments.rdx > MAX_DIRECTORY_BUFFER_BYTES {
                return Err(SyscallError::TooBig);
            }
            Ok(SyscallRequest::ListDirectory {
                path_address: arguments.rdi,
                user_buffer: arguments.rsi,
                capacity: arguments.rdx as usize,
            })
        }
        number::STAT => {
            if arguments.rdi == 0 || arguments.rsi == 0 {
                return Err(SyscallError::InvalidArgument);
            }
            Ok(SyscallRequest::Stat {
                path_address: arguments.rdi,
                result_address: arguments.rsi,
            })
        }
        number::SEEK => {
            if arguments.rdx > SEEK_END {
                return Err(SyscallError::InvalidArgument);
            }
            Ok(SyscallRequest::Seek {
                fd: arguments.rdi,
                offset: arguments.rsi as i64,
                whence: arguments.rdx,
            })
        }
        number::POWER_CONTROL => {
            if arguments.rdi > POWER_REBOOT {
                return Err(SyscallError::InvalidArgument);
            }
            Ok(SyscallRequest::PowerControl {
                action: arguments.rdi,
            })
        }
        number::PIPE => Ok(SyscallRequest::Pipe),
        number::KILL => {
            // Negative targets name a process group; i64::MIN has no
            // representable positive magnitude and is rejected here.
            let signed_target = arguments.rdi as i64;
            if arguments.rdi == 0
                || signed_target == i64::MIN
                || !matches!(arguments.rsi, SIGINT | SIGKILL | SIGTERM)
            {
                return Err(SyscallError::InvalidArgument);
            }
            Ok(SyscallRequest::Kill {
                pid: arguments.rdi,
                signal: arguments.rsi,
            })
        }
        number::TRY_WAIT => Ok(SyscallRequest::TryWait {
            child_pid: arguments.rdi,
            status_address: if arguments.rsi == 0 {
                None
            } else {
                Some(arguments.rsi)
            },
        }),
        number::ACCOUNT_INFO => {
            if arguments.rdi == 0 || arguments.rsi == 0 || arguments.rdx == 0 {
                return Err(SyscallError::InvalidArgument);
            }
            if arguments.rdx > ACCOUNT_INFO_MAX_BYTES {
                return Err(SyscallError::TooBig);
            }
            Ok(SyscallRequest::AccountInfo {
                username_address: arguments.rdi,
                result_address: arguments.rsi,
                capacity: arguments.rdx as usize,
            })
        }
        number::RENAME => {
            if arguments.rdi == 0 || arguments.rsi == 0 {
                return Err(SyscallError::InvalidArgument);
            }
            Ok(SyscallRequest::Rename {
                old_path_address: arguments.rdi,
                new_path_address: arguments.rsi,
            })
        }
        number::CHMOD => {
            if arguments.rdi == 0 {
                return Err(SyscallError::InvalidArgument);
            }
            if arguments.rsi > MAX_CHMOD_MODE {
                return Err(SyscallError::InvalidArgument);
            }
            Ok(SyscallRequest::Chmod {
                path_address: arguments.rdi,
                mode: arguments.rsi,
            })
        }
        number::GETPID => Ok(SyscallRequest::Getpid),
        number::GET_CREDENTIALS => {
            if arguments.rdi == 0 {
                return Err(SyscallError::InvalidArgument);
            }
            Ok(SyscallRequest::GetCredentials {
                result_address: arguments.rdi,
            })
        }
        number::METADATA => {
            if arguments.rdi == 0 || arguments.rsi == 0 {
                return Err(SyscallError::InvalidArgument);
            }
            Ok(SyscallRequest::Metadata {
                path_address: arguments.rdi,
                result_address: arguments.rsi,
            })
        }
        number::CLOCK_TIME => {
            if arguments.rdi > CLOCK_WALL {
                return Err(SyscallError::InvalidArgument);
            }
            Ok(SyscallRequest::ClockTime {
                kind: arguments.rdi,
            })
        }
        number::LIST_PROCESSES => {
            if arguments.rdi == 0 || arguments.rdx == 0 {
                return Err(SyscallError::InvalidArgument);
            }
            if arguments.rdx > MAX_PROCESS_LIST_BYTES
                || !(arguments.rdx as usize).is_multiple_of(PROCESS_RECORD_BYTES)
            {
                return Err(SyscallError::InvalidArgument);
            }
            Ok(SyscallRequest::ListProcesses {
                user_buffer: arguments.rdi,
                capacity: arguments.rdx as usize,
            })
        }
        number::SLEEP => {
            if arguments.rdi > MAX_SLEEP_NANOS {
                return Err(SyscallError::TooBig);
            }
            Ok(SyscallRequest::Sleep {
                nanos: arguments.rdi,
            })
        }
        number::LIST_DIRECTORY_FROM => {
            if arguments.rdi == 0 || arguments.rsi == 0 || arguments.rdx == 0 {
                return Err(SyscallError::InvalidArgument);
            }
            if arguments.rdx > MAX_DIRECTORY_BUFFER_BYTES {
                return Err(SyscallError::TooBig);
            }
            Ok(SyscallRequest::ListDirectoryFrom {
                path_address: arguments.rdi,
                user_buffer: arguments.rsi,
                capacity: arguments.rdx as usize,
                offset_records: arguments.r10,
            })
        }
        number::SET_PROCESS_GROUP => Ok(SyscallRequest::SetProcessGroup {
            pid: arguments.rdi,
            pgid: arguments.rsi,
        }),
        number::GET_PROCESS_GROUP => Ok(SyscallRequest::GetProcessGroup { pid: arguments.rdi }),
        number::SPAWN_PATH_ARGV_REMAP | number::SPAWN_PATH_ARGV_REMAP_CLOSE_UNMAPPED => {
            if arguments.rdi == 0 || arguments.rsi == 0 || arguments.rsi > MAX_SPAWN_STACK_PAGES {
                return Err(SyscallError::InvalidArgument);
            }
            if arguments.r9 > MAX_FD_REMAPS as u64 {
                return Err(SyscallError::TooBig);
            }
            if arguments.r9 > 0 && arguments.rdx == 0 {
                return Err(SyscallError::InvalidArgument);
            }
            Ok(SyscallRequest::SpawnPathArgvRemap {
                path_address: arguments.rdi,
                stack_pages: arguments.rsi as usize,
                argv_address: arguments.r10,
                envp_address: arguments.r8,
                remap_address: arguments.rdx,
                remap_count: arguments.r9 as usize,
                close_unmapped: syscall_number == number::SPAWN_PATH_ARGV_REMAP_CLOSE_UNMAPPED,
            })
        }
        number::TERMINAL_CTRL_C_PENDING => Ok(SyscallRequest::TerminalCtrlCPending),
        number::DISK_LIST => {
            let capacity = arguments.rsi as usize;
            if arguments.rdi == 0
                || capacity == 0
                || capacity > MAX_DISK_LIST_BYTES as usize
                || !capacity.is_multiple_of(DISK_INFO_BYTES)
            {
                return Err(SyscallError::InvalidArgument);
            }
            Ok(SyscallRequest::DiskList {
                user_buffer: arguments.rdi,
                capacity,
            })
        }
        number::DISK_INFO => {
            if arguments.rsi == 0 {
                return Err(SyscallError::InvalidArgument);
            }
            Ok(SyscallRequest::DiskInfo {
                index: arguments.rdi,
                result_address: arguments.rsi,
            })
        }
        number::DISK_MOUNT => {
            if arguments.rsi == 0 {
                return Err(SyscallError::InvalidArgument);
            }
            Ok(SyscallRequest::DiskMount {
                index: arguments.rdi,
                mountpoint_address: arguments.rsi,
            })
        }
        number::DISK_FORMAT => {
            if arguments.rsi != DISK_FORMAT_CONFIRM {
                return Err(SyscallError::InvalidArgument);
            }
            Ok(SyscallRequest::DiskFormat {
                index: arguments.rdi,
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
        assert_eq!(ABI_VERSION, 0x0001_000c);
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
        assert_eq!(number::VERIFY_CREDENTIALS, 21);
        assert_eq!(number::SET_PASSWORD, 22);
        assert_eq!(number::CREATE_ACCOUNT, 23);
        assert_eq!(number::REMOVE_ACCOUNT, 24);
        assert_eq!(number::SET_ACCOUNT_ADMIN, 25);
        assert_eq!(number::SUDO_EXEC, 26);
        assert_eq!(number::UNLINK, 27);
        assert_eq!(number::RMDIR, 28);
        assert_eq!(number::LIST_DIRECTORY, 29);
        assert_eq!(number::STAT, 30);
        assert_eq!(number::SEEK, 31);
        assert_eq!(number::POWER_CONTROL, 32);
        assert_eq!(number::PIPE, 33);
        assert_eq!(number::KILL, 34);
        assert_eq!(number::TRY_WAIT, 35);
        assert_eq!(number::ACCOUNT_INFO, 36);
        assert_eq!(number::RENAME, 37);
        assert_eq!(number::CHMOD, 38);
        assert_eq!(number::GETPID, 39);
        assert_eq!(number::GET_CREDENTIALS, 40);
        assert_eq!(number::METADATA, 41);
        assert_eq!(number::CLOCK_TIME, 42);
        assert_eq!(number::LIST_PROCESSES, 43);
        assert_eq!(number::SLEEP, 44);
        assert_eq!(number::LIST_DIRECTORY_FROM, 45);
        assert_eq!(number::SET_PROCESS_GROUP, 46);
        assert_eq!(number::GET_PROCESS_GROUP, 47);
        assert_eq!(number::SPAWN_PATH_ARGV_REMAP, 48);
        assert_eq!(number::TERMINAL_CTRL_C_PENDING, 49);
        assert_eq!(number::SPAWN_PATH_ARGV_REMAP_CLOSE_UNMAPPED, 50);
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
        use super::{OPEN_FLAG_APPEND, OPEN_FLAG_CREATE, OPEN_FLAG_TRUNCATE, OPEN_FLAG_WRITE};
        for flags in [
            0,
            OPEN_FLAG_WRITE,
            OPEN_FLAG_CREATE,
            OPEN_FLAG_WRITE | OPEN_FLAG_CREATE | OPEN_FLAG_TRUNCATE,
            OPEN_FLAG_WRITE | OPEN_FLAG_APPEND,
            OPEN_FLAG_WRITE | OPEN_FLAG_CREATE | OPEN_FLAG_APPEND,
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
            (0x4000, OPEN_FLAG_APPEND),
            (
                0x4000,
                OPEN_FLAG_WRITE | OPEN_FLAG_APPEND | OPEN_FLAG_TRUNCATE,
            ),
            (0x4000, 1 << 4),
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
    fn credential_calls_decode_and_account_errors_map_stably() {
        use crate::accounts::AccountsError;

        assert_eq!(
            decode_syscall(
                number::VERIFY_CREDENTIALS,
                SyscallArguments {
                    rdi: 0x4000,
                    rsi: 0x5000,
                    rdx: 0x6000,
                    ..EMPTY_ARGUMENTS
                }
            ),
            Ok(SyscallRequest::VerifyCredentials {
                username_address: 0x4000,
                password_address: 0x5000,
                result_address: 0x6000,
            })
        );
        for arguments in [
            SyscallArguments {
                rsi: 0x5000,
                rdx: 0x6000,
                ..EMPTY_ARGUMENTS
            },
            SyscallArguments {
                rdi: 0x4000,
                rdx: 0x6000,
                ..EMPTY_ARGUMENTS
            },
            SyscallArguments {
                rdi: 0x4000,
                rsi: 0x5000,
                ..EMPTY_ARGUMENTS
            },
        ] {
            assert_eq!(
                decode_syscall(number::VERIFY_CREDENTIALS, arguments),
                Err(SyscallError::InvalidArgument)
            );
        }
        assert_eq!(
            decode_syscall(
                number::SET_PASSWORD,
                SyscallArguments {
                    rdi: 0x4000,
                    rsi: 0x5000,
                    ..EMPTY_ARGUMENTS
                }
            ),
            Ok(SyscallRequest::SetPassword {
                username_address: 0x4000,
                password_address: 0x5000,
            })
        );
        for (error, expected) in [
            (
                AccountsError::NoSuchAccount,
                SyscallError::NoSuchFileOrDirectory,
            ),
            (
                AccountsError::InvalidPassword,
                SyscallError::InvalidArgument,
            ),
            (AccountsError::BufferTooSmall, SyscallError::TooBig),
            (AccountsError::InvalidShadow, SyscallError::Io),
            (AccountsError::EntropyUnavailable, SyscallError::Io),
            (AccountsError::DuplicateAccount, SyscallError::AlreadyExists),
            (AccountsError::InvalidId, SyscallError::InvalidArgument),
            (AccountsError::StoreTooLarge, SyscallError::Io),
            (AccountsError::AccountsFull, SyscallError::NoSpace),
            (AccountsError::InvalidPasswd, SyscallError::Io),
        ] {
            assert_eq!(super::accounts_error_to_syscall(error), expected);
        }
    }

    #[test]
    fn account_management_and_sudo_decode_with_bounds() {
        assert_eq!(
            decode_syscall(
                number::CREATE_ACCOUNT,
                SyscallArguments {
                    rdi: 0x4000,
                    rsi: 0,
                    rdx: 0,
                    r10: 1,
                    ..EMPTY_ARGUMENTS
                }
            ),
            Ok(SyscallRequest::CreateAccount {
                username_address: 0x4000,
                password_address: 0,
                uid: 0,
                administrator: 1,
            })
        );
        assert_eq!(
            decode_syscall(
                number::CREATE_ACCOUNT,
                SyscallArguments {
                    rdi: 0x4000,
                    r10: 2,
                    ..EMPTY_ARGUMENTS
                }
            ),
            Err(SyscallError::InvalidArgument)
        );
        assert_eq!(
            decode_syscall(
                number::SET_ACCOUNT_ADMIN,
                SyscallArguments {
                    rdi: 0x4000,
                    rsi: 2,
                    ..EMPTY_ARGUMENTS
                }
            ),
            Err(SyscallError::InvalidArgument)
        );
        assert_eq!(
            decode_syscall(
                number::SUDO_EXEC,
                SyscallArguments {
                    rdi: 0x4000,
                    rsi: 0x5000,
                    rdx: 2,
                    r10: 0x6000,
                    r8: 0,
                    ..EMPTY_ARGUMENTS
                }
            ),
            Ok(SyscallRequest::SudoExec {
                password_address: 0x4000,
                path_address: 0x5000,
                stack_pages: 2,
                argv_address: 0x6000,
                envp_address: 0,
            })
        );
        assert_eq!(
            decode_syscall(
                number::SUDO_EXEC,
                SyscallArguments {
                    rdi: 0x4000,
                    rsi: 0x5000,
                    rdx: 0,
                    ..EMPTY_ARGUMENTS
                }
            ),
            Err(SyscallError::InvalidArgument)
        );
        assert_eq!(
            super::accounts_error_to_syscall(crate::accounts::AccountsError::PermissionDenied),
            SyscallError::PermissionDenied
        );
    }

    #[test]
    fn shell_syscalls_decode_with_bounds() {
        assert_eq!(
            decode_syscall(
                number::UNLINK,
                SyscallArguments {
                    rdi: 0x4000,
                    ..EMPTY_ARGUMENTS
                }
            ),
            Ok(SyscallRequest::Unlink {
                path_address: 0x4000
            })
        );
        assert_eq!(
            decode_syscall(
                number::LIST_DIRECTORY,
                SyscallArguments {
                    rdi: 0x4000,
                    rsi: 0x5000,
                    rdx: super::MAX_DIRECTORY_BUFFER_BYTES,
                    ..EMPTY_ARGUMENTS
                }
            ),
            Ok(SyscallRequest::ListDirectory {
                path_address: 0x4000,
                user_buffer: 0x5000,
                capacity: super::MAX_DIRECTORY_BUFFER_BYTES as usize,
            })
        );
        assert_eq!(
            decode_syscall(
                number::LIST_DIRECTORY,
                SyscallArguments {
                    rdi: 0x4000,
                    rsi: 0x5000,
                    rdx: super::MAX_DIRECTORY_BUFFER_BYTES + 1,
                    ..EMPTY_ARGUMENTS
                }
            ),
            Err(SyscallError::TooBig)
        );
        assert_eq!(
            decode_syscall(
                number::SEEK,
                SyscallArguments {
                    rdi: 3,
                    rsi: u64::MAX,
                    rdx: super::SEEK_CUR,
                    ..EMPTY_ARGUMENTS
                }
            ),
            Ok(SyscallRequest::Seek {
                fd: 3,
                offset: -1,
                whence: super::SEEK_CUR,
            })
        );
        assert_eq!(
            decode_syscall(
                number::SEEK,
                SyscallArguments {
                    rdx: 3,
                    ..EMPTY_ARGUMENTS
                }
            ),
            Err(SyscallError::InvalidArgument)
        );
        assert_eq!(
            decode_syscall(
                number::POWER_CONTROL,
                SyscallArguments {
                    rdi: super::POWER_SHUTDOWN,
                    ..EMPTY_ARGUMENTS
                }
            ),
            Ok(SyscallRequest::PowerControl {
                action: super::POWER_SHUTDOWN,
            })
        );
        assert_eq!(
            decode_syscall(
                number::POWER_CONTROL,
                SyscallArguments {
                    rdi: super::POWER_REBOOT,
                    ..EMPTY_ARGUMENTS
                }
            ),
            Ok(SyscallRequest::PowerControl {
                action: super::POWER_REBOOT,
            })
        );
        assert_eq!(
            decode_syscall(
                number::POWER_CONTROL,
                SyscallArguments {
                    rdi: super::POWER_REBOOT + 1,
                    ..EMPTY_ARGUMENTS
                }
            ),
            Err(SyscallError::InvalidArgument)
        );
        assert_eq!(
            decode_syscall(number::PIPE, EMPTY_ARGUMENTS),
            Ok(SyscallRequest::Pipe)
        );
        assert_eq!(
            decode_syscall(
                number::KILL,
                SyscallArguments {
                    rdi: 7,
                    rsi: super::SIGTERM,
                    ..EMPTY_ARGUMENTS
                }
            ),
            Ok(SyscallRequest::Kill {
                pid: 7,
                signal: super::SIGTERM,
            })
        );
        // Negative targets are process groups (raw two's complement).
        assert_eq!(
            decode_syscall(
                number::KILL,
                SyscallArguments {
                    rdi: (-9i64) as u64,
                    rsi: super::SIGINT,
                    ..EMPTY_ARGUMENTS
                }
            ),
            Ok(SyscallRequest::Kill {
                pid: (-9i64) as u64,
                signal: super::SIGINT,
            })
        );
        assert_eq!(
            decode_syscall(
                number::KILL,
                SyscallArguments {
                    rdi: i64::MIN as u64,
                    rsi: super::SIGINT,
                    ..EMPTY_ARGUMENTS
                }
            ),
            Err(SyscallError::InvalidArgument)
        );
        // ABI 1.11 additions decode with their register layouts.
        assert_eq!(
            decode_syscall(
                number::SET_PROCESS_GROUP,
                SyscallArguments {
                    rdi: 3,
                    rsi: 0,
                    ..EMPTY_ARGUMENTS
                }
            ),
            Ok(SyscallRequest::SetProcessGroup { pid: 3, pgid: 0 })
        );
        assert_eq!(
            decode_syscall(
                number::GET_PROCESS_GROUP,
                SyscallArguments {
                    rdi: 0,
                    ..EMPTY_ARGUMENTS
                }
            ),
            Ok(SyscallRequest::GetProcessGroup { pid: 0 })
        );
        assert_eq!(
            decode_syscall(
                number::SPAWN_PATH_ARGV_REMAP,
                SyscallArguments {
                    rdi: 0x4000,
                    rsi: 4,
                    rdx: 0x6000,
                    r10: 0x5000,
                    r8: 0,
                    r9: super::MAX_FD_REMAPS as u64,
                }
            ),
            Ok(SyscallRequest::SpawnPathArgvRemap {
                path_address: 0x4000,
                stack_pages: 4,
                argv_address: 0x5000,
                envp_address: 0,
                remap_address: 0x6000,
                remap_count: super::MAX_FD_REMAPS,
                close_unmapped: false,
            })
        );
        assert_eq!(
            decode_syscall(
                number::SPAWN_PATH_ARGV_REMAP_CLOSE_UNMAPPED,
                SyscallArguments {
                    rdi: 0x4000,
                    rsi: 4,
                    rdx: 0x6000,
                    r10: 0x5000,
                    r8: 0,
                    r9: 2,
                }
            ),
            Ok(SyscallRequest::SpawnPathArgvRemap {
                path_address: 0x4000,
                stack_pages: 4,
                argv_address: 0x5000,
                envp_address: 0,
                remap_address: 0x6000,
                remap_count: 2,
                close_unmapped: true,
            })
        );
        for (arguments, expected) in [
            (
                SyscallArguments {
                    rdi: 0x4000,
                    rsi: 4,
                    rdx: 0x6000,
                    r9: super::MAX_FD_REMAPS as u64 + 1,
                    ..EMPTY_ARGUMENTS
                },
                Err(SyscallError::TooBig),
            ),
            (
                SyscallArguments {
                    rdi: 0x4000,
                    rsi: 4,
                    rdx: 0,
                    r9: 1,
                    ..EMPTY_ARGUMENTS
                },
                Err(SyscallError::InvalidArgument),
            ),
            (
                SyscallArguments {
                    rdi: 0x4000,
                    rsi: super::MAX_SPAWN_STACK_PAGES + 1,
                    rdx: 0x6000,
                    r9: 0,
                    ..EMPTY_ARGUMENTS
                },
                Err(SyscallError::InvalidArgument),
            ),
        ] {
            assert_eq!(
                decode_syscall(number::SPAWN_PATH_ARGV_REMAP, arguments),
                expected
            );
        }
        assert_eq!(
            decode_syscall(number::TERMINAL_CTRL_C_PENDING, EMPTY_ARGUMENTS),
            Ok(SyscallRequest::TerminalCtrlCPending)
        );
        for bad in [
            SyscallArguments {
                rdi: 0,
                rsi: super::SIGTERM,
                ..EMPTY_ARGUMENTS
            },
            SyscallArguments {
                rdi: 7,
                rsi: 1,
                ..EMPTY_ARGUMENTS
            },
            SyscallArguments {
                rdi: 7,
                rsi: 16,
                ..EMPTY_ARGUMENTS
            },
        ] {
            assert_eq!(
                decode_syscall(number::KILL, bad),
                Err(SyscallError::InvalidArgument)
            );
        }
        assert_eq!(
            decode_syscall(
                number::TRY_WAIT,
                SyscallArguments {
                    rdi: 3,
                    rsi: 0x5000,
                    ..EMPTY_ARGUMENTS
                }
            ),
            Ok(SyscallRequest::TryWait {
                child_pid: 3,
                status_address: Some(0x5000),
            })
        );
        assert_eq!(
            decode_syscall(
                number::TRY_WAIT,
                SyscallArguments {
                    rdi: 0,
                    rsi: 0,
                    ..EMPTY_ARGUMENTS
                }
            ),
            Ok(SyscallRequest::TryWait {
                child_pid: 0,
                status_address: None,
            })
        );
        assert_eq!(
            decode_syscall(
                number::ACCOUNT_INFO,
                SyscallArguments {
                    rdi: 0x4000,
                    rsi: 0x5000,
                    rdx: 256,
                    ..EMPTY_ARGUMENTS
                }
            ),
            Ok(SyscallRequest::AccountInfo {
                username_address: 0x4000,
                result_address: 0x5000,
                capacity: 256,
            })
        );
        for bad in [
            SyscallArguments {
                rdi: 0,
                rsi: 0x5000,
                rdx: 256,
                ..EMPTY_ARGUMENTS
            },
            SyscallArguments {
                rdi: 0x4000,
                rsi: 0,
                rdx: 256,
                ..EMPTY_ARGUMENTS
            },
            SyscallArguments {
                rdi: 0x4000,
                rsi: 0x5000,
                rdx: 0,
                ..EMPTY_ARGUMENTS
            },
        ] {
            assert_eq!(
                decode_syscall(number::ACCOUNT_INFO, bad),
                Err(SyscallError::InvalidArgument)
            );
        }
        assert_eq!(
            decode_syscall(
                number::ACCOUNT_INFO,
                SyscallArguments {
                    rdi: 0x4000,
                    rsi: 0x5000,
                    rdx: super::ACCOUNT_INFO_MAX_BYTES + 1,
                    ..EMPTY_ARGUMENTS
                }
            ),
            Err(SyscallError::TooBig)
        );
        assert_eq!(
            decode_syscall(number::DISK_FORMAT + 1, EMPTY_ARGUMENTS),
            Err(SyscallError::NoSys)
        );
    }

    #[test]
    fn v110_utility_calls_decode_with_bounds() {
        use super::{
            CLOCK_WALL, MAX_CHMOD_MODE, MAX_DIRECTORY_BUFFER_BYTES, MAX_PROCESS_LIST_BYTES,
            MAX_SLEEP_NANOS, PROCESS_RECORD_BYTES,
        };
        let path_args = SyscallArguments {
            rdi: 0x4000,
            rsi: 0x5000,
            ..EMPTY_ARGUMENTS
        };
        assert_eq!(
            decode_syscall(number::RENAME, path_args),
            Ok(SyscallRequest::Rename {
                old_path_address: 0x4000,
                new_path_address: 0x5000,
            })
        );
        assert_eq!(
            decode_syscall(
                number::RENAME,
                SyscallArguments {
                    rdi: 0x4000,
                    ..EMPTY_ARGUMENTS
                }
            ),
            Err(SyscallError::InvalidArgument)
        );
        assert_eq!(
            decode_syscall(
                number::CHMOD,
                SyscallArguments {
                    rdi: 0x4000,
                    rsi: MAX_CHMOD_MODE,
                    ..EMPTY_ARGUMENTS
                }
            ),
            Ok(SyscallRequest::Chmod {
                path_address: 0x4000,
                mode: MAX_CHMOD_MODE,
            })
        );
        for mode in [MAX_CHMOD_MODE + 1, u64::MAX] {
            assert_eq!(
                decode_syscall(
                    number::CHMOD,
                    SyscallArguments {
                        rdi: 0x4000,
                        rsi: mode,
                        ..EMPTY_ARGUMENTS
                    }
                ),
                Err(SyscallError::InvalidArgument)
            );
        }
        assert_eq!(
            decode_syscall(number::GETPID, EMPTY_ARGUMENTS),
            Ok(SyscallRequest::Getpid)
        );
        assert_eq!(
            decode_syscall(number::GET_CREDENTIALS, EMPTY_ARGUMENTS),
            Err(SyscallError::InvalidArgument)
        );
        assert_eq!(
            decode_syscall(
                number::GET_CREDENTIALS,
                SyscallArguments {
                    rdi: 0x4000,
                    ..EMPTY_ARGUMENTS
                }
            ),
            Ok(SyscallRequest::GetCredentials {
                result_address: 0x4000
            })
        );
        assert_eq!(
            decode_syscall(number::METADATA, path_args),
            Ok(SyscallRequest::Metadata {
                path_address: 0x4000,
                result_address: 0x5000,
            })
        );
        assert_eq!(
            decode_syscall(
                number::CLOCK_TIME,
                SyscallArguments {
                    rdi: CLOCK_WALL,
                    ..EMPTY_ARGUMENTS
                }
            ),
            Ok(SyscallRequest::ClockTime { kind: CLOCK_WALL })
        );
        assert_eq!(
            decode_syscall(
                number::CLOCK_TIME,
                SyscallArguments {
                    rdi: CLOCK_WALL + 1,
                    ..EMPTY_ARGUMENTS
                }
            ),
            Err(SyscallError::InvalidArgument)
        );
        assert_eq!(
            decode_syscall(
                number::LIST_PROCESSES,
                SyscallArguments {
                    rdi: 0x4000,
                    rdx: MAX_PROCESS_LIST_BYTES,
                    ..EMPTY_ARGUMENTS
                }
            ),
            Ok(SyscallRequest::ListProcesses {
                user_buffer: 0x4000,
                capacity: MAX_PROCESS_LIST_BYTES as usize,
            })
        );
        // Capacities must be a whole number of 24-byte records.
        for capacity in [
            0,
            1,
            PROCESS_RECORD_BYTES as u64 - 1,
            MAX_PROCESS_LIST_BYTES + 24,
        ] {
            assert_eq!(
                decode_syscall(
                    number::LIST_PROCESSES,
                    SyscallArguments {
                        rdi: 0x4000,
                        rdx: capacity,
                        ..EMPTY_ARGUMENTS
                    }
                ),
                Err(SyscallError::InvalidArgument),
                "capacity {capacity} must be rejected"
            );
        }
        assert_eq!(
            decode_syscall(
                number::SLEEP,
                SyscallArguments {
                    rdi: MAX_SLEEP_NANOS,
                    ..EMPTY_ARGUMENTS
                }
            ),
            Ok(SyscallRequest::Sleep {
                nanos: MAX_SLEEP_NANOS
            })
        );
        assert_eq!(
            decode_syscall(
                number::SLEEP,
                SyscallArguments {
                    rdi: MAX_SLEEP_NANOS + 1,
                    ..EMPTY_ARGUMENTS
                }
            ),
            Err(SyscallError::TooBig)
        );
        assert_eq!(
            decode_syscall(
                number::LIST_DIRECTORY_FROM,
                SyscallArguments {
                    rdi: 0x4000,
                    rsi: 0x5000,
                    rdx: MAX_DIRECTORY_BUFFER_BYTES,
                    r10: 41,
                    ..EMPTY_ARGUMENTS
                }
            ),
            Ok(SyscallRequest::ListDirectoryFrom {
                path_address: 0x4000,
                user_buffer: 0x5000,
                capacity: MAX_DIRECTORY_BUFFER_BYTES as usize,
                offset_records: 41,
            })
        );
        assert_eq!(
            decode_syscall(
                number::LIST_DIRECTORY_FROM,
                SyscallArguments {
                    rdi: 0x4000,
                    rsi: 0x5000,
                    rdx: MAX_DIRECTORY_BUFFER_BYTES + 1,
                    ..EMPTY_ARGUMENTS
                }
            ),
            Err(SyscallError::TooBig)
        );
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
        // 12–54 are assigned ABI v1.2–v1.12 numbers; 55 is unassigned.
        assert_eq!(
            decode_syscall(55, EMPTY_ARGUMENTS),
            Err(SyscallError::NoSys)
        );
        assert_eq!(
            decode_syscall(u64::MAX, EMPTY_ARGUMENTS),
            Err(SyscallError::NoSys)
        );
    }
}

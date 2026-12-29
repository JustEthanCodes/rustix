#![no_std]

//! Small `no_std` wrappers for the stable Rustix syscall ABI v1.
//!
//! The raw syscall entry accepts register-sized values and never dereferences
//! them in Rust; the kernel validates all user pointers before access. Prefer
//! the typed wrappers when they match the operation being performed.

use core::alloc::{GlobalAlloc, Layout};
use core::arch::asm;
use core::cell::UnsafeCell;
use core::ptr::{null_mut, NonNull};
use core::sync::atomic::{AtomicBool, Ordering};

#[cfg(not(target_arch = "x86_64"))]
compile_error!("rustix-user currently supports x86_64 only");

pub const ABI_VERSION: u64 = 0x0001_000c;
pub const SYS_ABI_VERSION: u64 = 0;
pub const SYS_EXIT: u64 = 1;
pub const SYS_WRITE: u64 = 2;
pub const SYS_WAIT: u64 = 3;
pub const SYS_MMAP: u64 = 4;
pub const SYS_MUNMAP: u64 = 5;
pub const SYS_CLOSE: u64 = 6;
pub const SYS_DUP: u64 = 7;
pub const SYS_MMAP_REGION: u64 = 8;
pub const SYS_MUNMAP_REGION: u64 = 9;
pub const SYS_SPAWN: u64 = 10;
pub const SYS_EXEC: u64 = 11;
pub const SYS_OPEN: u64 = 12;
pub const SYS_READ: u64 = 13;
pub const SYS_SPAWN_PATH: u64 = 14;
pub const SYS_EXEC_PATH: u64 = 15;
pub const SYS_CHDIR: u64 = 16;
pub const SYS_GETCWD: u64 = 17;
pub const SYS_SPAWN_PATH_ARGV: u64 = 18;
pub const SYS_EXEC_PATH_ARGV: u64 = 19;
pub const SYS_MKDIR: u64 = 20;
pub const SYS_VERIFY_CREDENTIALS: u64 = 21;
pub const SYS_SET_PASSWORD: u64 = 22;
pub const SYS_CREATE_ACCOUNT: u64 = 23;
pub const SYS_REMOVE_ACCOUNT: u64 = 24;
pub const SYS_SET_ACCOUNT_ADMIN: u64 = 25;
pub const SYS_SUDO_EXEC: u64 = 26;
pub const SYS_UNLINK: u64 = 27;
pub const SYS_RMDIR: u64 = 28;
pub const SYS_LIST_DIRECTORY: u64 = 29;
pub const SYS_STAT: u64 = 30;
pub const SYS_SEEK: u64 = 31;
pub const SYS_POWER_CONTROL: u64 = 32;
pub const SYS_PIPE: u64 = 33;
pub const SYS_KILL: u64 = 34;
pub const SYS_TRY_WAIT: u64 = 35;
pub const SYS_ACCOUNT_INFO: u64 = 36;
pub const SYS_RENAME: u64 = 37;
pub const SYS_CHMOD: u64 = 38;
pub const SYS_GETPID: u64 = 39;
pub const SYS_GET_CREDENTIALS: u64 = 40;
pub const SYS_METADATA: u64 = 41;
pub const SYS_CLOCK_TIME: u64 = 42;
pub const SYS_LIST_PROCESSES: u64 = 43;
pub const SYS_SLEEP: u64 = 44;
pub const SYS_LIST_DIRECTORY_FROM: u64 = 45;
pub const SYS_SET_PROCESS_GROUP: u64 = 46;
pub const SYS_GET_PROCESS_GROUP: u64 = 47;
pub const SYS_SPAWN_PATH_ARGV_REMAP: u64 = 48;
pub const SYS_TERMINAL_CTRL_C_PENDING: u64 = 49;
pub const SYS_SPAWN_PATH_ARGV_REMAP_CLOSE_UNMAPPED: u64 = 50;
// ABI v1.12 disk-management additions (`diskutil` backing calls).
pub const SYS_DISK_LIST: u64 = 51;
pub const SYS_DISK_INFO: u64 = 52;
pub const SYS_DISK_MOUNT: u64 = 53;
pub const SYS_DISK_FORMAT: u64 = 54;
/// Maximum `(source fd, target fd)` remap pairs accepted by
/// [`spawn_path_argv_remap`]; mirrors the kernel bound.
pub const MAX_FD_REMAPS: usize = 8;
/// Bytes per `list_processes` record (pid, parent, state, padding).
pub const PROCESS_RECORD_BYTES: usize = 24;
/// `list_processes` state byte values.
pub const PROCESS_STATE_RUNNING: u8 = 0;
pub const PROCESS_STATE_EXITED: u8 = 1;
/// Maximum `list_processes` buffer (four process slots × 24 bytes).
pub const MAX_PROCESS_LIST_BYTES: usize = 96;
/// Bytes written by `get_credentials` and by `metadata` respectively.
pub const CREDENTIALS_RESULT_BYTES: usize = 8;
pub const METADATA_RESULT_BYTES: usize = 32;
/// `clock_time` kinds.
pub const CLOCK_MONOTONIC: u64 = 0;
pub const CLOCK_WALL: u64 = 1;
/// Maximum `sleep` duration accepted by the kernel (24 hours).
pub const MAX_SLEEP_NANOS: u64 = 86_400_000_000_000;
/// Maximum raw `chmod` mode accepted at decode (rwx + sticky + setid bits;
/// the kernel's `FileMode` rejects the setid bits).
pub const MAX_CHMOD_MODE: u64 = 0o7777;
/// Bytes per `list_directory` record.
pub const DIRECTORY_RECORD_BYTES: usize = 48;
/// Maximum `list_directory` buffer capacity.
pub const MAX_DIRECTORY_BUFFER_BYTES: usize = 8192;
pub const SEEK_SET: u64 = 0;
pub const SEEK_CUR: u64 = 1;
pub const SEEK_END: u64 = 2;
/// `power_control` action: flush, then ACPI S5 shutdown.
pub const POWER_SHUTDOWN: u64 = 0;
/// `power_control` action: flush, then FADT reset reboot.
pub const POWER_REBOOT: u64 = 1;
/// The whole v1 signal set accepted by [`kill`]; all default to
/// termination in v1 (no handlers or masks yet). Mirrors the kernel's
/// `process::Signal` across the ABI boundary.
#[repr(u64)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Signal {
    Interrupt = 2,
    Kill = 9,
    Terminate = 15,
}

impl Signal {
    pub fn from_raw(value: u64) -> Option<Self> {
        match value {
            2 => Some(Self::Interrupt),
            9 => Some(Self::Kill),
            15 => Some(Self::Terminate),
            _ => None,
        }
    }

    pub const fn number(self) -> u64 {
        self as u64
    }
}
/// Maximum password byte length accepted by the credential syscalls.
pub const MAX_PASSWORD_BYTES: usize = 128;
/// Maximum argv/environment entries accepted by the argv launch syscalls.
pub const MAX_INITIAL_ARGS: usize = 16;
/// `open` flag: open for writing (default read-only).
pub const OPEN_FLAG_WRITE: u64 = 1 << 0;
/// `open` flag: create the file if missing.
pub const OPEN_FLAG_CREATE: u64 = 1 << 1;
/// `open` flag: truncate an existing file (requires `OPEN_FLAG_WRITE`).
pub const OPEN_FLAG_TRUNCATE: u64 = 1 << 2;
/// `open` flag: start the offset at end-of-file (requires
/// `OPEN_FLAG_WRITE`; a later `seek` can move it — no `O_APPEND`
/// enforcement).
pub const OPEN_FLAG_APPEND: u64 = 1 << 3;
pub const OPEN_FLAGS_MASK: u64 =
    OPEN_FLAG_WRITE | OPEN_FLAG_CREATE | OPEN_FLAG_TRUNCATE | OPEN_FLAG_APPEND;
/// Maximum path bytes (excluding NUL) accepted by the path syscalls.
pub const MAX_PATH_BYTES: usize = 255;
pub const USER_ANONYMOUS_PAGE_BYTES: usize = 4096;
pub const MAX_USER_ANONYMOUS_REGION_BYTES: usize = 1024 * 1024;
pub const MAX_SPAWN_IMAGE_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_SPAWN_STACK_PAGES: usize = 32;
/// Largest buffer a single v1 `SYS_WRITE` accepts; larger requests fail with
/// [`SyscallError::TooBig`] before any byte is written.
/// [`write_all`] chunks down to this bound.
pub const MAX_WRITE_BYTES: usize = 4096;
/// Largest buffer a single v1 `SYS_READ` accepts; larger requests fail with
/// [`SyscallError::TooBig`] before any byte is read.
pub const MAX_READ_BYTES: usize = 4096;
/// Bytes per `disk_list`/`disk_info` fixed record (ABI v1.12 wire layout;
/// see `docs/architecture/syscall-abi.md`).
pub const DISK_INFO_BYTES: usize = 304;
/// Maximum disks reported by `disk_list` (managed + unmanaged slots).
pub const MAX_DISKS: usize = 8;
/// Maximum `disk_list` buffer capacity in bytes.
pub const MAX_DISK_LIST_BYTES: usize = MAX_DISKS * DISK_INFO_BYTES;
/// Bytes available for the mountpoint inside one disk record.
pub const DISK_MOUNTPOINT_CAPACITY: usize = DISK_INFO_BYTES - 40;
/// Explicit confirmation value required by [`disk_format`] (ASCII
/// `RDSKFMAT` little-endian). The kernel rejects any other value before
/// touching a device.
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
/// `disk_info` state: detected but unusable.
pub const DISK_STATE_UNSUPPORTED: u32 = 3;
/// `disk_info` state: excess device beyond the managed capacity.
pub const DISK_STATE_UNMANAGED: u32 = 4;

pub const STDOUT: u64 = 1;
pub const STDERR: u64 = 2;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SyscallError {
    InvalidArgument,
    BadFileDescriptor,
    Fault,
    OutOfMemory,
    NoChild,
    Interrupted,
    Io,
    NoSys,
    TooBig,
    Overflow,
    NotSupported,
    TooManyOpenFiles,
    NoSuchFileOrDirectory,
    IsDirectory,
    PermissionDenied,
    NoSpace,
    NotDirectory,
    AlreadyExists,
    WouldBlock,
    BrokenPipe,
    /// Disk is already mounted elsewhere / format target is mounted.
    DeviceBusy,
    /// Mount target carries no RWFS filesystem.
    NotFormatted,
    ResultOutOfRange,
    Unknown(i64),
    /// Local-only sentinel: a never-returning syscall (exec/sudo_exec)
    /// returned success, which the kernel ABI contract forbids. Never
    /// produced by `decode_result` from a wire error code.
    ExecReturned,
}

/// Invoke one v1 syscall using the documented x86_64 register convention.
///
/// This low-level entry is safe because pointer values are passed opaquely to
/// the kernel, which validates ranges and permissions before dereferencing.
/// Prefer [`write`], [`wait`], and [`exit`] when possible.
#[inline]
pub fn syscall(number: u64, arguments: [u64; 6]) -> i64 {
    let [first, second, third, fourth, fifth, sixth] = arguments;
    let result: u64;
    // SAFETY: The v1 ABI assigns RAX and the six argument registers exactly as
    // declared here. Rustix's DPL-3 gate and entry stub preserve Rust's memory
    // validity invariants by treating user pointers as integers in the kernel.
    unsafe {
        asm!(
            "int 0x80",
            inlateout("rax") number => result,
            in("rdi") first,
            in("rsi") second,
            in("rdx") third,
            in("r10") fourth,
            in("r8") fifth,
            in("r9") sixth,
            lateout("rcx") _,
            lateout("r11") _,
        );
    }
    result as i64
}

pub fn abi_version() -> Result<u64, SyscallError> {
    decode_result(syscall(SYS_ABI_VERSION, [0; 6]))
}

/// Write one buffer to a v1 file descriptor. A successful short write is valid.
/// Buffers longer than [`MAX_WRITE_BYTES`] are rejected by the kernel; use
/// [`write_all`] for complete writes of arbitrary length.
pub fn write(file_descriptor: u64, bytes: &[u8]) -> Result<usize, SyscallError> {
    let result = decode_result(syscall(
        SYS_WRITE,
        [
            file_descriptor,
            bytes.as_ptr() as u64,
            bytes.len() as u64,
            0,
            0,
            0,
        ],
    ))?;
    usize::try_from(result).map_err(|_| SyscallError::ResultOutOfRange)
}

/// Close a process-local descriptor.
pub fn close(file_descriptor: u64) -> Result<(), SyscallError> {
    match decode_result(syscall(SYS_CLOSE, [file_descriptor, 0, 0, 0, 0, 0]))? {
        0 => Ok(()),
        _ => Err(SyscallError::ResultOutOfRange),
    }
}

/// Duplicate a descriptor into the lowest available descriptor slot.
pub fn dup(file_descriptor: u64) -> Result<u64, SyscallError> {
    decode_result(syscall(SYS_DUP, [file_descriptor, 0, 0, 0, 0, 0]))
}

/// Open a file by NUL-terminated path (syscall 12, ABI v1.2).
///
/// Returns the new descriptor. `flags` combines `OPEN_FLAG_*` bits; invalid
/// combinations are rejected before invoking the syscall. The kernel serves
/// paths from the default persistent RWFS root and returns `-ENOTSUP` when
/// no volume is mounted.
pub fn open(path: &core::ffi::CStr, flags: u64) -> Result<u64, SyscallError> {
    open_with(path.as_ptr() as u64, path.to_bytes().len(), flags, syscall)
}

fn open_with(
    path_address: u64,
    path_len: usize,
    flags: u64,
    invoke: impl FnOnce(u64, [u64; 6]) -> i64,
) -> Result<u64, SyscallError> {
    if path_len == 0
        || path_len > MAX_PATH_BYTES
        || flags & !OPEN_FLAGS_MASK != 0
        || (flags & OPEN_FLAG_TRUNCATE != 0 && flags & OPEN_FLAG_WRITE == 0)
        || (flags & OPEN_FLAG_APPEND != 0
            && (flags & OPEN_FLAG_WRITE == 0 || flags & OPEN_FLAG_TRUNCATE != 0))
    {
        return Err(SyscallError::InvalidArgument);
    }
    decode_result(invoke(SYS_OPEN, [path_address, flags, 0, 0, 0, 0]))
}

/// Read up to `buffer.len()` bytes from a descriptor (syscall 13, ABI v1.2).
///
/// A short read is valid; `0` means EOF for files. Buffers larger than
/// `MAX_READ_BYTES` are rejected before invoking the syscall.
pub fn read(file_descriptor: u64, buffer: &mut [u8]) -> Result<usize, SyscallError> {
    read_with(
        file_descriptor,
        buffer.as_mut_ptr() as u64,
        buffer.len(),
        syscall,
    )
}

fn read_with(
    file_descriptor: u64,
    buffer_address: u64,
    length: usize,
    invoke: impl FnOnce(u64, [u64; 6]) -> i64,
) -> Result<usize, SyscallError> {
    if length > MAX_READ_BYTES {
        return Err(SyscallError::TooBig);
    }
    let result = decode_result(invoke(
        SYS_READ,
        [file_descriptor, buffer_address, length as u64, 0, 0, 0],
    ))?;
    usize::try_from(result).map_err(|_| SyscallError::ResultOutOfRange)
}

/// Spawn a child process from a static ELF image with a bounded initial stack.
pub fn spawn(image: &[u8], stack_pages: usize) -> Result<u64, SyscallError> {
    spawn_with(image.as_ptr() as u64, image.len(), stack_pages, syscall)
}

fn spawn_with(
    image_address: u64,
    image_length: usize,
    stack_pages: usize,
    invoke: impl FnOnce(u64, [u64; 6]) -> i64,
) -> Result<u64, SyscallError> {
    if image_length == 0 || !(1..=MAX_SPAWN_STACK_PAGES).contains(&stack_pages) {
        return Err(SyscallError::InvalidArgument);
    }
    if image_length > MAX_SPAWN_IMAGE_BYTES {
        return Err(SyscallError::TooBig);
    }

    decode_result(invoke(
        SYS_SPAWN,
        [
            image_address,
            image_length as u64,
            stack_pages as u64,
            0,
            0,
            0,
        ],
    ))
}

/// Replace the calling process's image with a static ELF (syscall 11).
///
/// On success this call never returns: the process resumes Ring 3 at the
/// replacement image's entry with a fresh zero-filled stack, keeping its PID,
/// descriptors, parent, and children. The returned `Ok` value is uninhabited.
/// On failure the original image continues and the error is returned. The
/// kernel preserves the user x87/SSE state across a successful exec.
pub fn exec(image: &[u8], stack_pages: usize) -> Result<core::convert::Infallible, SyscallError> {
    exec_with(image.as_ptr() as u64, image.len(), stack_pages, syscall)
}

fn exec_with(
    image_address: u64,
    image_length: usize,
    stack_pages: usize,
    invoke: impl FnOnce(u64, [u64; 6]) -> i64,
) -> Result<core::convert::Infallible, SyscallError> {
    if image_length == 0 || !(1..=MAX_SPAWN_STACK_PAGES).contains(&stack_pages) {
        return Err(SyscallError::InvalidArgument);
    }
    if image_length > MAX_SPAWN_IMAGE_BYTES {
        return Err(SyscallError::TooBig);
    }
    let result = invoke(
        SYS_EXEC,
        [
            image_address,
            image_length as u64,
            stack_pages as u64,
            0,
            0,
            0,
        ],
    );
    // A successful exec replaces the process and never returns here; any
    // nonnegative result would be a kernel contract violation.
    match decode_result(result) {
        Err(error) => Err(error),
        Ok(_) => Err(SyscallError::ExecReturned),
    }
}

/// Spawn a child from a static ELF file at a NUL-terminated path (syscall 14,
/// ABI v1.2), resolved against the default RWFS root and the process cwd.
pub fn spawn_path(path: &core::ffi::CStr, stack_pages: usize) -> Result<u64, SyscallError> {
    spawn_path_with(
        path.as_ptr() as u64,
        path.to_bytes().len(),
        stack_pages,
        syscall,
    )
}

fn spawn_path_with(
    path_address: u64,
    path_len: usize,
    stack_pages: usize,
    invoke: impl FnOnce(u64, [u64; 6]) -> i64,
) -> Result<u64, SyscallError> {
    validate_path_launch(path_len, stack_pages)?;
    decode_result(invoke(
        SYS_SPAWN_PATH,
        [path_address, stack_pages as u64, 0, 0, 0, 0],
    ))
}

/// Replace the calling process's image with a static ELF file at a
/// NUL-terminated path (syscall 15, ABI v1.2). Like [`exec`], success never
/// returns; on failure the original image keeps running.
pub fn exec_path(
    path: &core::ffi::CStr,
    stack_pages: usize,
) -> Result<core::convert::Infallible, SyscallError> {
    exec_path_with(
        path.as_ptr() as u64,
        path.to_bytes().len(),
        stack_pages,
        syscall,
    )
}

fn exec_path_with(
    path_address: u64,
    path_len: usize,
    stack_pages: usize,
    invoke: impl FnOnce(u64, [u64; 6]) -> i64,
) -> Result<core::convert::Infallible, SyscallError> {
    validate_path_launch(path_len, stack_pages)?;
    match decode_result(invoke(
        SYS_EXEC_PATH,
        [path_address, stack_pages as u64, 0, 0, 0, 0],
    )) {
        Err(error) => Err(error),
        Ok(_) => Err(SyscallError::ExecReturned),
    }
}

/// Change the process current directory (syscall 16).
pub fn chdir(path: &core::ffi::CStr) -> Result<(), SyscallError> {
    match chdir_with(path.as_ptr() as u64, path.to_bytes().len(), syscall)? {
        0 => Ok(()),
        _ => Err(SyscallError::ResultOutOfRange),
    }
}

fn chdir_with(
    path_address: u64,
    path_len: usize,
    invoke: impl FnOnce(u64, [u64; 6]) -> i64,
) -> Result<u64, SyscallError> {
    if path_len == 0 || path_len > MAX_PATH_BYTES {
        return Err(SyscallError::InvalidArgument);
    }
    decode_result(invoke(SYS_CHDIR, [path_address, 0, 0, 0, 0, 0]))
}

/// Create one directory (syscall 20). The mode argument is reserved.
pub fn mkdir(path: &core::ffi::CStr) -> Result<(), SyscallError> {
    match mkdir_with(path.as_ptr() as u64, path.to_bytes().len(), syscall)? {
        0 => Ok(()),
        _ => Err(SyscallError::ResultOutOfRange),
    }
}

fn mkdir_with(
    path_address: u64,
    path_len: usize,
    invoke: impl FnOnce(u64, [u64; 6]) -> i64,
) -> Result<u64, SyscallError> {
    if path_len == 0 || path_len > MAX_PATH_BYTES {
        return Err(SyscallError::InvalidArgument);
    }
    decode_result(invoke(SYS_MKDIR, [path_address, 0, 0, 0, 0, 0]))
}

/// Copy the process current directory plus NUL into `buffer` (syscall 17),
/// returning its length excluding NUL.
pub fn getcwd(buffer: &mut [u8]) -> Result<usize, SyscallError> {
    getcwd_with(buffer.as_mut_ptr() as u64, buffer.len(), syscall)
}

fn getcwd_with(
    buffer_address: u64,
    capacity: usize,
    invoke: impl FnOnce(u64, [u64; 6]) -> i64,
) -> Result<usize, SyscallError> {
    if capacity == 0 {
        return Err(SyscallError::InvalidArgument);
    }
    if capacity > MAX_PATH_BYTES + 1 {
        return Err(SyscallError::TooBig);
    }
    let result = decode_result(invoke(
        SYS_GETCWD,
        [buffer_address, capacity as u64, 0, 0, 0, 0],
    ))?;
    usize::try_from(result).map_err(|_| SyscallError::ResultOutOfRange)
}

/// Fill kernel-bound string buffers and a NULL-terminated pointer array for
/// the argv launch syscalls. `ptrs` must have `MAX_INITIAL_ARGS + 1` slots.
fn fill_string_array(
    entries: &[&str],
    storage: &mut [[u8; MAX_PATH_BYTES + 1]; MAX_INITIAL_ARGS],
    ptrs: &mut [*const u8; MAX_INITIAL_ARGS + 1],
) -> Result<(), SyscallError> {
    if entries.len() > MAX_INITIAL_ARGS {
        return Err(SyscallError::TooBig);
    }
    for (index, entry) in entries.iter().enumerate() {
        let bytes = entry.as_bytes();
        if bytes.len() > MAX_PATH_BYTES || bytes.contains(&0) {
            return Err(SyscallError::InvalidArgument);
        }
        storage[index][..bytes.len()].copy_from_slice(bytes);
        // Statics are reused across calls: terminate explicitly so stale
        // bytes from a previous longer string cannot leak through.
        storage[index][bytes.len()] = 0;
        ptrs[index] = storage[index].as_ptr();
    }
    ptrs[entries.len()] = core::ptr::null();
    Ok(())
}

/// String staging for argv launch calls. Statics (not stack buffers) because
/// callers may have only one stack page; processes are single-threaded and
/// the launch syscall is synchronous, so the buffers cannot be reentered.
static mut ARGV_STORAGE: [[u8; MAX_PATH_BYTES + 1]; MAX_INITIAL_ARGS] =
    [[0; MAX_PATH_BYTES + 1]; MAX_INITIAL_ARGS];
static mut ENV_STORAGE: [[u8; MAX_PATH_BYTES + 1]; MAX_INITIAL_ARGS] =
    [[0; MAX_PATH_BYTES + 1]; MAX_INITIAL_ARGS];

/// Spawn a child from a file by path with an argv/environment initial stack
/// (syscall 18). Strings are copied into bounded staging buffers for the call.
pub fn spawn_path_argv(
    path: &core::ffi::CStr,
    argv: &[&str],
    envp: &[&str],
    stack_pages: usize,
) -> Result<u64, SyscallError> {
    let mut argv_ptrs = [core::ptr::null(); MAX_INITIAL_ARGS + 1];
    // SAFETY: Statics above are only touched here, synchronously, on this
    // single-threaded process stack.
    fill_string_array(
        argv,
        unsafe { &mut *core::ptr::addr_of_mut!(ARGV_STORAGE) },
        &mut argv_ptrs,
    )?;
    let mut env_ptrs = [core::ptr::null(); MAX_INITIAL_ARGS + 1];
    fill_string_array(
        envp,
        unsafe { &mut *core::ptr::addr_of_mut!(ENV_STORAGE) },
        &mut env_ptrs,
    )?;
    spawn_path_argv_with(
        path.as_ptr() as u64,
        path.to_bytes().len(),
        argv_ptrs.as_ptr() as u64,
        env_ptrs.as_ptr() as u64,
        stack_pages,
        syscall,
    )
}

fn spawn_path_argv_with(
    path_address: u64,
    path_len: usize,
    argv_address: u64,
    envp_address: u64,
    stack_pages: usize,
    invoke: impl FnOnce(u64, [u64; 6]) -> i64,
) -> Result<u64, SyscallError> {
    validate_path_launch(path_len, stack_pages)?;
    decode_result(invoke(
        SYS_SPAWN_PATH_ARGV,
        [
            path_address,
            stack_pages as u64,
            0,
            argv_address,
            envp_address,
            0,
        ],
    ))
}

/// Spawn a child from a file by path with argv/env and spawn-time
/// descriptor remaps (syscall 48). Each `(source, target)` pair makes
/// the child's `target` descriptor refer to the caller's `source`
/// descriptor. Unrelated inherited descriptors are preserved.
pub fn spawn_path_argv_remap(
    path: &core::ffi::CStr,
    argv: &[&str],
    envp: &[&str],
    stack_pages: usize,
    remaps: &[(u64, u64)],
) -> Result<u64, SyscallError> {
    spawn_path_argv_remap_number(
        path,
        argv,
        envp,
        stack_pages,
        remaps,
        SYS_SPAWN_PATH_ARGV_REMAP,
    )
}

/// Spawn with descriptor remaps and close inherited descriptors above fd 2
/// that are not remap targets (syscall 50). This is intended for pipeline
/// callers that must release unused pipe ends.
pub fn spawn_path_argv_remap_close_unmapped(
    path: &core::ffi::CStr,
    argv: &[&str],
    envp: &[&str],
    stack_pages: usize,
    remaps: &[(u64, u64)],
) -> Result<u64, SyscallError> {
    spawn_path_argv_remap_number(
        path,
        argv,
        envp,
        stack_pages,
        remaps,
        SYS_SPAWN_PATH_ARGV_REMAP_CLOSE_UNMAPPED,
    )
}

fn spawn_path_argv_remap_number(
    path: &core::ffi::CStr,
    argv: &[&str],
    envp: &[&str],
    stack_pages: usize,
    remaps: &[(u64, u64)],
    syscall_number: u64,
) -> Result<u64, SyscallError> {
    if remaps.len() > MAX_FD_REMAPS {
        return Err(SyscallError::TooBig);
    }
    let mut pair_storage = [[0u64; 2]; MAX_FD_REMAPS];
    for (index, &(source, target)) in remaps.iter().enumerate() {
        pair_storage[index] = [source, target];
    }
    let mut argv_ptrs = [core::ptr::null(); MAX_INITIAL_ARGS + 1];
    // SAFETY: Statics above are only touched here, synchronously, on this
    // single-threaded process stack.
    fill_string_array(
        argv,
        unsafe { &mut *core::ptr::addr_of_mut!(ARGV_STORAGE) },
        &mut argv_ptrs,
    )?;
    let mut env_ptrs = [core::ptr::null(); MAX_INITIAL_ARGS + 1];
    fill_string_array(
        envp,
        unsafe { &mut *core::ptr::addr_of_mut!(ENV_STORAGE) },
        &mut env_ptrs,
    )?;
    spawn_path_argv_remap_with(
        syscall_number,
        path.as_ptr() as u64,
        path.to_bytes().len(),
        argv_ptrs.as_ptr() as u64,
        env_ptrs.as_ptr() as u64,
        stack_pages,
        pair_storage.as_ptr() as u64,
        remaps.len(),
        syscall,
    )
}

#[allow(clippy::too_many_arguments)]
fn spawn_path_argv_remap_with(
    syscall_number: u64,
    path_address: u64,
    path_len: usize,
    argv_address: u64,
    envp_address: u64,
    stack_pages: usize,
    remap_address: u64,
    remap_count: usize,
    invoke: impl FnOnce(u64, [u64; 6]) -> i64,
) -> Result<u64, SyscallError> {
    validate_path_launch(path_len, stack_pages)?;
    if remap_count > MAX_FD_REMAPS {
        return Err(SyscallError::TooBig);
    }
    if remap_count > 0 && remap_address == 0 {
        return Err(SyscallError::InvalidArgument);
    }
    decode_result(invoke(
        syscall_number,
        [
            path_address,
            stack_pages as u64,
            remap_address,
            argv_address,
            envp_address,
            remap_count as u64,
        ],
    ))
}

/// Replace the calling process's image with a file by path with an
/// argv/environment initial stack (syscall 19). Success never returns.
pub fn exec_path_argv(
    path: &core::ffi::CStr,
    argv: &[&str],
    envp: &[&str],
    stack_pages: usize,
) -> Result<core::convert::Infallible, SyscallError> {
    let mut argv_ptrs = [core::ptr::null(); MAX_INITIAL_ARGS + 1];
    // SAFETY: See spawn_path_argv; statics are used synchronously.
    fill_string_array(
        argv,
        unsafe { &mut *core::ptr::addr_of_mut!(ARGV_STORAGE) },
        &mut argv_ptrs,
    )?;
    let mut env_ptrs = [core::ptr::null(); MAX_INITIAL_ARGS + 1];
    fill_string_array(
        envp,
        unsafe { &mut *core::ptr::addr_of_mut!(ENV_STORAGE) },
        &mut env_ptrs,
    )?;
    exec_path_argv_with(
        path.as_ptr() as u64,
        path.to_bytes().len(),
        argv_ptrs.as_ptr() as u64,
        env_ptrs.as_ptr() as u64,
        stack_pages,
        syscall,
    )
}

fn exec_path_argv_with(
    path_address: u64,
    path_len: usize,
    argv_address: u64,
    envp_address: u64,
    stack_pages: usize,
    invoke: impl FnOnce(u64, [u64; 6]) -> i64,
) -> Result<core::convert::Infallible, SyscallError> {
    validate_path_launch(path_len, stack_pages)?;
    match decode_result(invoke(
        SYS_EXEC_PATH_ARGV,
        [
            path_address,
            stack_pages as u64,
            0,
            argv_address,
            envp_address,
            0,
        ],
    )) {
        Err(error) => Err(error),
        Ok(_) => Err(SyscallError::ExecReturned),
    }
}

/// Read the initial-stack argument layout documented in the ABI contract
/// from the entry stack pointer captured at `_start` (before any call has
/// pushed a return address): `(argc, argv_ptr, envp_ptr)` where `argv_ptr`
/// points at the NULL-terminated pointer array and `envp_ptr` just past
/// its NULL.
///
/// # Safety
/// `entry_rsp` must be the stack pointer value observed as the very first
/// action in `_start` (before any function call), pointing at the kernel
/// layout `[argc][argv...][NULL][envp...][NULL][NULL]`. The returned
/// pointers reference this process's own initial stack; the strings stay
/// valid for the process lifetime unless the memory is reused.
pub unsafe fn initial_stack_args_at(
    entry_rsp: *const usize,
) -> (usize, *const *const u8, *const *const u8) {
    // SAFETY: Per the safety contract the kernel layout starts at entry_rsp.
    unsafe {
        let argc = entry_rsp.read();
        let argv = entry_rsp.add(1) as *const *const u8;
        let envp = argv.add(argc + 1);
        (argc, argv, envp)
    }
}

/// Verified identity written by [`login`] (12 bytes on the wire).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CredentialResult {
    pub uid: u32,
    pub primary_gid: u32,
    pub administrator: bool,
    reserved: [u8; 3],
}

const _: [(); 12] = [(); core::mem::size_of::<CredentialResult>()];

/// Log in with `name`/`password` (syscall 21, `verify_credentials` on
/// the wire). This is not a pure check: on success the kernel adopts the
/// verified identity as this process's credentials. The kernel reads the
/// shadow store itself; passwords never appear in user memory beyond the
/// caller-supplied buffer.
pub fn login(
    name: &core::ffi::CStr,
    password: &core::ffi::CStr,
    result: &mut CredentialResult,
) -> Result<(), SyscallError> {
    match login_with(
        name.as_ptr() as u64,
        name.to_bytes().len(),
        password.as_ptr() as u64,
        password.to_bytes().len(),
        result as *mut CredentialResult as u64,
        syscall,
    )? {
        0 => Ok(()),
        _ => Err(SyscallError::ResultOutOfRange),
    }
}

fn login_with(
    name_address: u64,
    name_len: usize,
    password_address: u64,
    password_len: usize,
    result_address: u64,
    invoke: impl FnOnce(u64, [u64; 6]) -> i64,
) -> Result<u64, SyscallError> {
    if name_len == 0 || name_len > MAX_PATH_BYTES || password_len == 0 {
        return Err(SyscallError::InvalidArgument);
    }
    if password_len > MAX_PASSWORD_BYTES {
        return Err(SyscallError::TooBig);
    }
    decode_result(invoke(
        SYS_VERIFY_CREDENTIALS,
        [name_address, password_address, result_address, 0, 0, 0],
    ))
}

/// Set `name`'s password (syscall 22). Root callers only (kernel-enforced);
/// the kernel generates the salt and replaces the shadow entry atomically.
pub fn set_password(
    name: &core::ffi::CStr,
    password: &core::ffi::CStr,
) -> Result<(), SyscallError> {
    match set_password_with(
        name.as_ptr() as u64,
        name.to_bytes().len(),
        password.as_ptr() as u64,
        password.to_bytes().len(),
        syscall,
    )? {
        0 => Ok(()),
        _ => Err(SyscallError::ResultOutOfRange),
    }
}

fn set_password_with(
    name_address: u64,
    name_len: usize,
    password_address: u64,
    password_len: usize,
    invoke: impl FnOnce(u64, [u64; 6]) -> i64,
) -> Result<u64, SyscallError> {
    if name_len == 0 || name_len > MAX_PATH_BYTES || password_len == 0 {
        return Err(SyscallError::InvalidArgument);
    }
    if password_len > MAX_PASSWORD_BYTES {
        return Err(SyscallError::TooBig);
    }
    decode_result(invoke(
        SYS_SET_PASSWORD,
        [name_address, password_address, 0, 0, 0, 0],
    ))
}

/// Create an account (syscall 23, root callers only). `password == None`
/// creates a disabled account; `uid == 0` auto-allocates.
pub fn create_account(
    name: &core::ffi::CStr,
    password: Option<&core::ffi::CStr>,
    uid: u32,
    administrator: bool,
) -> Result<(), SyscallError> {
    match create_account_with(
        name.as_ptr() as u64,
        name.to_bytes().len(),
        password.map_or(0, |password| password.as_ptr() as u64),
        password.map_or(0, |password| password.to_bytes().len()),
        u64::from(uid),
        u64::from(administrator),
        syscall,
    )? {
        0 => Ok(()),
        _ => Err(SyscallError::ResultOutOfRange),
    }
}

fn create_account_with(
    name_address: u64,
    name_len: usize,
    password_address: u64,
    password_len: usize,
    uid: u64,
    administrator: u64,
    invoke: impl FnOnce(u64, [u64; 6]) -> i64,
) -> Result<u64, SyscallError> {
    if name_len == 0 || name_len > MAX_PATH_BYTES || administrator > 1 {
        return Err(SyscallError::InvalidArgument);
    }
    if password_address != 0 && password_len > MAX_PASSWORD_BYTES {
        return Err(SyscallError::TooBig);
    }
    decode_result(invoke(
        SYS_CREATE_ACCOUNT,
        [name_address, password_address, uid, administrator, 0, 0],
    ))
}

/// Remove an account's passwd/shadow entries (syscall 24, root only).
/// The home directory is preserved.
pub fn remove_account(name: &core::ffi::CStr) -> Result<(), SyscallError> {
    match remove_account_with(name.as_ptr() as u64, name.to_bytes().len(), syscall)? {
        0 => Ok(()),
        _ => Err(SyscallError::ResultOutOfRange),
    }
}

fn remove_account_with(
    name_address: u64,
    name_len: usize,
    invoke: impl FnOnce(u64, [u64; 6]) -> i64,
) -> Result<u64, SyscallError> {
    if name_len == 0 || name_len > MAX_PATH_BYTES {
        return Err(SyscallError::InvalidArgument);
    }
    decode_result(invoke(SYS_REMOVE_ACCOUNT, [name_address, 0, 0, 0, 0, 0]))
}

/// Grant or revoke administrator status (syscall 25, root only).
pub fn set_account_admin(name: &core::ffi::CStr, administrator: bool) -> Result<(), SyscallError> {
    match set_account_admin_with(
        name.as_ptr() as u64,
        name.to_bytes().len(),
        u64::from(administrator),
        syscall,
    )? {
        0 => Ok(()),
        _ => Err(SyscallError::ResultOutOfRange),
    }
}

fn set_account_admin_with(
    name_address: u64,
    name_len: usize,
    administrator: u64,
    invoke: impl FnOnce(u64, [u64; 6]) -> i64,
) -> Result<u64, SyscallError> {
    if name_len == 0 || name_len > MAX_PATH_BYTES || administrator > 1 {
        return Err(SyscallError::InvalidArgument);
    }
    decode_result(invoke(
        SYS_SET_ACCOUNT_ADMIN,
        [name_address, administrator, 0, 0, 0, 0],
    ))
}

/// Elevated exec (syscall 26): re-verify the caller's own administrator
/// password in-kernel, audit, then exec an absolute trusted path
/// (`/usr/bin/...` or `/bin/...`) with root credentials. Success never
/// returns; on failure credentials are restored by the kernel.
pub fn sudo_exec(
    password: &core::ffi::CStr,
    path: &core::ffi::CStr,
    argv: &[&str],
    envp: &[&str],
    stack_pages: usize,
) -> Result<core::convert::Infallible, SyscallError> {
    let mut argv_ptrs = [core::ptr::null(); MAX_INITIAL_ARGS + 1];
    // SAFETY: Statics above are only touched here, synchronously.
    fill_string_array(
        argv,
        unsafe { &mut *core::ptr::addr_of_mut!(ARGV_STORAGE) },
        &mut argv_ptrs,
    )?;
    let mut env_ptrs = [core::ptr::null(); MAX_INITIAL_ARGS + 1];
    fill_string_array(
        envp,
        unsafe { &mut *core::ptr::addr_of_mut!(ENV_STORAGE) },
        &mut env_ptrs,
    )?;
    sudo_exec_with(
        password.as_ptr() as u64,
        password.to_bytes().len(),
        path.as_ptr() as u64,
        path.to_bytes().len(),
        argv_ptrs.as_ptr() as u64,
        env_ptrs.as_ptr() as u64,
        stack_pages,
        syscall,
    )
}

#[allow(clippy::too_many_arguments)]
fn sudo_exec_with(
    password_address: u64,
    password_len: usize,
    path_address: u64,
    path_len: usize,
    argv_address: u64,
    envp_address: u64,
    stack_pages: usize,
    invoke: impl FnOnce(u64, [u64; 6]) -> i64,
) -> Result<core::convert::Infallible, SyscallError> {
    if password_len == 0 || path_len == 0 || path_len > MAX_PATH_BYTES {
        return Err(SyscallError::InvalidArgument);
    }
    if password_len > MAX_PASSWORD_BYTES {
        return Err(SyscallError::TooBig);
    }
    if !(1..=MAX_SPAWN_STACK_PAGES).contains(&stack_pages) {
        return Err(SyscallError::InvalidArgument);
    }
    match decode_result(invoke(
        SYS_SUDO_EXEC,
        [
            password_address,
            path_address,
            stack_pages as u64,
            argv_address,
            envp_address,
            0,
        ],
    )) {
        Err(error) => Err(error),
        Ok(_) => Err(SyscallError::ExecReturned),
    }
}

/// Remove a regular file by path (syscall 27).
pub fn unlink(path: &core::ffi::CStr) -> Result<(), SyscallError> {
    match unlink_with(path.as_ptr() as u64, path.to_bytes().len(), syscall)? {
        0 => Ok(()),
        _ => Err(SyscallError::ResultOutOfRange),
    }
}

fn unlink_with(
    path_address: u64,
    path_len: usize,
    invoke: impl FnOnce(u64, [u64; 6]) -> i64,
) -> Result<u64, SyscallError> {
    if path_len == 0 || path_len > MAX_PATH_BYTES {
        return Err(SyscallError::InvalidArgument);
    }
    decode_result(invoke(SYS_UNLINK, [path_address, 0, 0, 0, 0, 0]))
}

/// Remove an empty directory by path (syscall 28).
pub fn rmdir(path: &core::ffi::CStr) -> Result<(), SyscallError> {
    match rmdir_with(path.as_ptr() as u64, path.to_bytes().len(), syscall)? {
        0 => Ok(()),
        _ => Err(SyscallError::ResultOutOfRange),
    }
}

fn rmdir_with(
    path_address: u64,
    path_len: usize,
    invoke: impl FnOnce(u64, [u64; 6]) -> i64,
) -> Result<u64, SyscallError> {
    if path_len == 0 || path_len > MAX_PATH_BYTES {
        return Err(SyscallError::InvalidArgument);
    }
    decode_result(invoke(SYS_RMDIR, [path_address, 0, 0, 0, 0, 0]))
}

/// List a directory into fixed 48-byte records (syscall 29), returning the
/// entry count written. See the ABI doc for the record layout.
pub fn list_directory(path: &core::ffi::CStr, buffer: &mut [u8]) -> Result<usize, SyscallError> {
    list_directory_with(
        path.as_ptr() as u64,
        path.to_bytes().len(),
        buffer.as_mut_ptr() as u64,
        buffer.len(),
        syscall,
    )
}

fn list_directory_with(
    path_address: u64,
    path_len: usize,
    buffer_address: u64,
    capacity: usize,
    invoke: impl FnOnce(u64, [u64; 6]) -> i64,
) -> Result<usize, SyscallError> {
    if path_len == 0 || path_len > MAX_PATH_BYTES || capacity == 0 {
        return Err(SyscallError::InvalidArgument);
    }
    if capacity > MAX_DIRECTORY_BUFFER_BYTES {
        return Err(SyscallError::TooBig);
    }
    let result = decode_result(invoke(
        SYS_LIST_DIRECTORY,
        [path_address, buffer_address, capacity as u64, 0, 0, 0],
    ))?;
    usize::try_from(result).map_err(|_| SyscallError::ResultOutOfRange)
}

/// Result of [`stat`] (16 bytes on the wire).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FileStat {
    pub size: u64,
    pub is_directory: bool,
    reserved: [u8; 7],
}

const _: [(); 16] = [(); core::mem::size_of::<FileStat>()];

/// Stat a path (syscall 30).
pub fn stat(path: &core::ffi::CStr, result: &mut FileStat) -> Result<(), SyscallError> {
    match stat_with(
        path.as_ptr() as u64,
        path.to_bytes().len(),
        result as *mut FileStat as u64,
        syscall,
    )? {
        0 => Ok(()),
        _ => Err(SyscallError::ResultOutOfRange),
    }
}

fn stat_with(
    path_address: u64,
    path_len: usize,
    result_address: u64,
    invoke: impl FnOnce(u64, [u64; 6]) -> i64,
) -> Result<u64, SyscallError> {
    if path_len == 0 || path_len > MAX_PATH_BYTES {
        return Err(SyscallError::InvalidArgument);
    }
    decode_result(invoke(SYS_STAT, [path_address, result_address, 0, 0, 0, 0]))
}

/// Seek a file descriptor's shared offset (syscall 31), returning the new
/// absolute offset.
pub fn seek(file_descriptor: u64, offset: i64, whence: u64) -> Result<u64, SyscallError> {
    seek_with(file_descriptor, offset, whence, syscall)
}

fn seek_with(
    file_descriptor: u64,
    offset: i64,
    whence: u64,
    invoke: impl FnOnce(u64, [u64; 6]) -> i64,
) -> Result<u64, SyscallError> {
    if whence > SEEK_END {
        return Err(SyscallError::InvalidArgument);
    }
    decode_result(invoke(
        SYS_SEEK,
        [file_descriptor, offset as u64, whence, 0, 0, 0],
    ))
}

/// Request a platform power transition (syscall 32, root only). On
/// success the machine is off, rebooted, or halted: this call never
/// returns, like `exec`/`sudo_exec`, hence `Result<Infallible, _>`.
pub fn power_control(action: u64) -> Result<core::convert::Infallible, SyscallError> {
    power_control_with(action, syscall)
}

fn power_control_with(
    action: u64,
    invoke: impl FnOnce(u64, [u64; 6]) -> i64,
) -> Result<core::convert::Infallible, SyscallError> {
    if action > POWER_REBOOT {
        return Err(SyscallError::InvalidArgument);
    }
    match decode_result(invoke(SYS_POWER_CONTROL, [action, 0, 0, 0, 0, 0])) {
        Err(error) => Err(error),
        Ok(_) => Err(SyscallError::ExecReturned),
    }
}

/// Create a nonblocking kernel pipe (syscall 33), returning
/// `(read_fd, write_fd)`. The kernel returns both packed into one result;
/// this wrapper unpacks them.
pub fn pipe() -> Result<(u64, u64), SyscallError> {
    pipe_with(syscall)
}

fn pipe_with(invoke: impl FnOnce(u64, [u64; 6]) -> i64) -> Result<(u64, u64), SyscallError> {
    let packed = decode_result(invoke(SYS_PIPE, [0; 6]))?;
    Ok((packed & 0xffff_ffff, (packed >> 32) & 0xffff_ffff))
}

/// Queue `signal` for `pid` (syscall 34); delivery is default
/// termination at the target's next syscall boundary. `pid` is the raw
/// signed target: a negative value (pass `(-pgid) as u64`) signals the
/// whole process group, or use [`kill_process_group`].
pub fn kill(pid: u64, signal: Signal) -> Result<(), SyscallError> {
    kill_with(pid, signal, syscall)
}

/// Queue `signal` for every member of process group `pgid` the caller
/// may signal (syscall 34 with a negative pid).
pub fn kill_process_group(pgid: u64, signal: Signal) -> Result<(), SyscallError> {
    kill_process_group_with(pgid, signal, syscall)
}

fn kill_process_group_with(
    pgid: u64,
    signal: Signal,
    invoke: impl FnOnce(u64, [u64; 6]) -> i64,
) -> Result<(), SyscallError> {
    if pgid == 0 || pgid > i64::MAX as u64 {
        return Err(SyscallError::InvalidArgument);
    }
    // Two's-complement negative pid names the group.
    kill_with(0u64.wrapping_sub(pgid), signal, invoke)
}

/// Move `pid` into process group `pgid` (syscall 46), returning the
/// resolved group. `pid == 0` is the caller; `pgid == 0` makes the
/// target its own group leader.
pub fn set_process_group(pid: u64, pgid: u64) -> Result<u64, SyscallError> {
    set_process_group_with(pid, pgid, syscall)
}

fn set_process_group_with(
    pid: u64,
    pgid: u64,
    invoke: impl FnOnce(u64, [u64; 6]) -> i64,
) -> Result<u64, SyscallError> {
    decode_result(invoke(SYS_SET_PROCESS_GROUP, [pid, pgid, 0, 0, 0, 0]))
}

/// Report `pid`'s process group (syscall 47); `pid == 0` is the caller.
pub fn get_process_group(pid: u64) -> Result<u64, SyscallError> {
    get_process_group_with(pid, syscall)
}

fn get_process_group_with(
    pid: u64,
    invoke: impl FnOnce(u64, [u64; 6]) -> i64,
) -> Result<u64, SyscallError> {
    decode_result(invoke(SYS_GET_PROCESS_GROUP, [pid, 0, 0, 0, 0, 0]))
}

/// Consume one queued terminal `^C` byte if present (syscall 49),
/// returning whether one was taken. Other queued input is untouched.
pub fn terminal_ctrl_c_pending() -> Result<bool, SyscallError> {
    terminal_ctrl_c_pending_with(syscall)
}

fn terminal_ctrl_c_pending_with(
    invoke: impl FnOnce(u64, [u64; 6]) -> i64,
) -> Result<bool, SyscallError> {
    match decode_result(invoke(SYS_TERMINAL_CTRL_C_PENDING, [0; 6]))? {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(SyscallError::ResultOutOfRange),
    }
}

fn kill_with(
    pid: u64,
    signal: Signal,
    invoke: impl FnOnce(u64, [u64; 6]) -> i64,
) -> Result<(), SyscallError> {
    if pid == 0 {
        return Err(SyscallError::InvalidArgument);
    }
    decode_result(invoke(SYS_KILL, [pid, signal.number(), 0, 0, 0, 0])).map(|_| ())
}

fn validate_path_launch(path_len: usize, stack_pages: usize) -> Result<(), SyscallError> {
    if path_len == 0
        || path_len > MAX_PATH_BYTES
        || !(1..=MAX_SPAWN_STACK_PAGES).contains(&stack_pages)
    {
        return Err(SyscallError::InvalidArgument);
    }
    Ok(())
}

/// A single page returned by the anonymous mapping syscall.
///
/// The pointer is raw: callers must not dereference it unless they uphold the
/// normal pointer validity and aliasing requirements. `munmap` consumes the
/// handle so safe code cannot accidentally release the same mapping twice.
pub struct MappedRegion {
    address: u64,
}

impl MappedRegion {
    pub const fn address(&self) -> u64 {
        self.address
    }

    pub const fn length(&self) -> usize {
        USER_ANONYMOUS_PAGE_BYTES
    }

    pub const fn as_mut_ptr(&self) -> *mut u8 {
        self.address as *mut u8
    }
}

/// Map one zero-filled read/write, non-executable anonymous user page.
///
/// `requested_length` must be in `1..=USER_ANONYMOUS_PAGE_BYTES`; the kernel maps one page
/// and returns a `MappedRegion` whose length is exactly one page.
pub fn mmap(requested_length: usize) -> Result<MappedRegion, SyscallError> {
    let address = decode_result(syscall(SYS_MMAP, [requested_length as u64, 0, 0, 0, 0, 0]))?;
    Ok(MappedRegion { address })
}

/// Unmap one page previously returned by [`mmap`].
pub fn munmap(region: MappedRegion) -> Result<(), SyscallError> {
    match decode_result(syscall(
        SYS_MUNMAP,
        [region.address, USER_ANONYMOUS_PAGE_BYTES as u64, 0, 0, 0, 0],
    ))? {
        0 => Ok(()),
        _ => Err(SyscallError::ResultOutOfRange),
    }
}

/// A bounded multi-page anonymous mapping returned by [`mmap_region`].
pub struct MappedPages {
    address: u64,
    length: usize,
}

impl MappedPages {
    pub const fn address(&self) -> u64 {
        self.address
    }

    pub const fn length(&self) -> usize {
        self.length
    }

    pub const fn as_mut_ptr(&self) -> *mut u8 {
        self.address as *mut u8
    }
}

/// Map a zero-filled read/write, non-executable anonymous region.
///
/// The requested size is rounded up to a 4096-byte page. The current bounded
/// ABI supports regions up to [`MAX_USER_ANONYMOUS_REGION_BYTES`] bytes.
pub fn mmap_region(requested_length: usize) -> Result<MappedPages, SyscallError> {
    let address = decode_result(syscall(
        SYS_MMAP_REGION,
        [requested_length as u64, 0, 0, 0, 0, 0],
    ))?;
    let rounded_length = requested_length
        .checked_add(USER_ANONYMOUS_PAGE_BYTES - 1)
        .ok_or(SyscallError::Overflow)?
        & !(USER_ANONYMOUS_PAGE_BYTES - 1);
    Ok(MappedPages {
        address,
        length: rounded_length,
    })
}

/// Unmap an exact region returned by [`mmap_region`].
pub fn munmap_region(region: MappedPages) -> Result<(), SyscallError> {
    match decode_result(syscall(
        SYS_MUNMAP_REGION,
        [region.address, region.length as u64, 0, 0, 0, 0],
    ))? {
        0 => Ok(()),
        _ => Err(SyscallError::ResultOutOfRange),
    }
}

/// Write all bytes, retrying successful short writes.
///
/// A zero-length write before the buffer is complete is reported as [`SyscallError::Io`]
/// to avoid an infinite loop.
pub fn write_all(file_descriptor: u64, bytes: &[u8]) -> Result<(), SyscallError> {
    write_all_with(bytes, |remaining| write(file_descriptor, remaining))
}

/// Format directly to a file descriptor without allocating.
///
/// Formatting stops at the first write failure and returns its syscall error.
pub fn write_fmt(
    file_descriptor: u64,
    arguments: core::fmt::Arguments<'_>,
) -> Result<(), SyscallError> {
    write_fmt_with(arguments, |bytes| write(file_descriptor, bytes))
}

/// Best-effort panic reporting to stderr followed by process exit status 127.
pub fn panic_exit(info: &core::panic::PanicInfo<'_>) -> ! {
    let _ = write_fmt(STDERR, format_args!("rustix: panic: {info}\n"));
    exit(127)
}

fn write_all_with<W>(mut remaining: &[u8], mut write: W) -> Result<(), SyscallError>
where
    W: FnMut(&[u8]) -> Result<usize, SyscallError>,
{
    while !remaining.is_empty() {
        // The kernel rejects a single write larger than MAX_WRITE_BYTES
        // before touching the buffer, so chunk first; retrying the whole
        // remainder would fail on the first iteration having written nothing.
        let chunk = &remaining[..remaining.len().min(MAX_WRITE_BYTES)];
        let written = write(chunk)?;
        if written == 0 {
            return Err(SyscallError::Io);
        }
        if written > remaining.len() {
            return Err(SyscallError::ResultOutOfRange);
        }
        remaining = &remaining[written..];
    }
    Ok(())
}

fn write_fmt_with<W>(arguments: core::fmt::Arguments<'_>, write: W) -> Result<(), SyscallError>
where
    W: FnMut(&[u8]) -> Result<usize, SyscallError>,
{
    let mut output = SyscallFormatter { write, error: None };
    match core::fmt::write(&mut output, arguments) {
        Ok(()) => Ok(()),
        Err(_) => Err(output.error.unwrap_or(SyscallError::Io)),
    }
}

struct SyscallFormatter<W> {
    write: W,
    error: Option<SyscallError>,
}

impl<W> core::fmt::Write for SyscallFormatter<W>
where
    W: FnMut(&[u8]) -> Result<usize, SyscallError>,
{
    fn write_str(&mut self, text: &str) -> core::fmt::Result {
        match write_all_with(text.as_bytes(), |remaining| (self.write)(remaining)) {
            Ok(()) => Ok(()),
            Err(error) => {
                self.error = Some(error);
                Err(core::fmt::Error)
            }
        }
    }
}

/// Wait for a child and optionally copy its signed 32-bit status to `status`.
///
/// The kernel blocks until a matching child in the bounded task set exits
/// (see the syscall ABI doc). [`SyscallError::NotSupported`] is returned only
/// for a pid not represented in that set, never merely because the child is
/// still running.
pub fn wait(child_pid: u64, status: Option<&mut i32>) -> Result<u64, SyscallError> {
    let status_address = status.map_or(0, |status| status as *mut i32 as u64);
    decode_result(syscall(SYS_WAIT, [child_pid, status_address, 0, 0, 0, 0]))
}

/// Nonblocking `wait` (syscall 35): returns the reaped PID exactly like
/// [`wait`] when a matching child has exited, or `0` while it is still
/// running (real PIDs are never zero). Errors match `wait`.
pub fn try_wait(child_pid: u64, status: Option<&mut i32>) -> Result<u64, SyscallError> {
    let status_address = status.map_or(0, |status| status as *mut i32 as u64);
    try_wait_with(child_pid, status_address, syscall)
}

fn try_wait_with(
    child_pid: u64,
    status_address: u64,
    invoke: impl FnOnce(u64, [u64; 6]) -> i64,
) -> Result<u64, SyscallError> {
    decode_result(invoke(
        SYS_TRY_WAIT,
        [child_pid, status_address, 0, 0, 0, 0],
    ))
}

/// Largest result buffer `account_info` accepts (mirrors the kernel cap:
/// 12-byte credential prefix plus maximum home/shell strings).
pub const ACCOUNT_INFO_MAX_BYTES: usize = 512;

/// Look up account metadata (syscall 36, ABI 1.9) into `result`:
/// `[uid u32][gid u32][administrator u8][3 pad][home NUL][shell NUL]`.
/// Returns the byte length written. The metadata is world-readable, so
/// any caller may query it; unknown users fail with
/// [`SyscallError::NoSuchFileOrDirectory`].
pub fn account_info(username: &core::ffi::CStr, result: &mut [u8]) -> Result<u64, SyscallError> {
    if result.is_empty() {
        return Err(SyscallError::InvalidArgument);
    }
    if result.len() > ACCOUNT_INFO_MAX_BYTES {
        return Err(SyscallError::TooBig);
    }
    account_info_with(
        username.as_ptr() as u64,
        result.as_mut_ptr() as u64,
        result.len() as u64,
        syscall,
    )
}

fn account_info_with(
    username_address: u64,
    result_address: u64,
    capacity: u64,
    invoke: impl FnOnce(u64, [u64; 6]) -> i64,
) -> Result<u64, SyscallError> {
    if capacity == 0 {
        return Err(SyscallError::InvalidArgument);
    }
    if capacity > ACCOUNT_INFO_MAX_BYTES as u64 {
        return Err(SyscallError::TooBig);
    }
    decode_result(invoke(
        SYS_ACCOUNT_INFO,
        [username_address, result_address, capacity, 0, 0, 0],
    ))
}

/// Rename `old_path` to `new_path` (syscall 37, ABI 1.10). Non-replacing:
/// an existing destination fails with [`SyscallError::AlreadyExists`].
pub fn rename(old_path: &core::ffi::CStr, new_path: &core::ffi::CStr) -> Result<(), SyscallError> {
    match rename_with(
        old_path.as_ptr() as u64,
        old_path.to_bytes().len(),
        new_path.as_ptr() as u64,
        new_path.to_bytes().len(),
        syscall,
    )? {
        0 => Ok(()),
        _ => Err(SyscallError::ResultOutOfRange),
    }
}

fn rename_with(
    old_address: u64,
    old_len: usize,
    new_address: u64,
    new_len: usize,
    invoke: impl FnOnce(u64, [u64; 6]) -> i64,
) -> Result<u64, SyscallError> {
    if old_len == 0 || old_len > MAX_PATH_BYTES || new_len == 0 || new_len > MAX_PATH_BYTES {
        return Err(SyscallError::InvalidArgument);
    }
    decode_result(invoke(SYS_RENAME, [old_address, new_address, 0, 0, 0, 0]))
}

/// Change a path's mode bits (syscall 38, ABI 1.10).
pub fn chmod(path: &core::ffi::CStr, mode: u64) -> Result<(), SyscallError> {
    match chmod_with(path.as_ptr() as u64, path.to_bytes().len(), mode, syscall)? {
        0 => Ok(()),
        _ => Err(SyscallError::ResultOutOfRange),
    }
}

fn chmod_with(
    path_address: u64,
    path_len: usize,
    mode: u64,
    invoke: impl FnOnce(u64, [u64; 6]) -> i64,
) -> Result<u64, SyscallError> {
    if path_len == 0 || path_len > MAX_PATH_BYTES || mode > MAX_CHMOD_MODE {
        return Err(SyscallError::InvalidArgument);
    }
    decode_result(invoke(SYS_CHMOD, [path_address, mode, 0, 0, 0, 0]))
}

/// The calling process's kernel-assigned PID (syscall 39, ABI 1.10 is a
/// plain number; this wrapper keeps the raw form). Zero is never returned
/// for a user process.
pub fn getpid() -> Result<u64, SyscallError> {
    decode_result(syscall(SYS_GETPID, [0; 6]))
}

/// The calling process's uid/primary gid (syscall 40, ABI 1.10), 8 bytes.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CurrentCredentials {
    pub uid: u32,
    pub primary_gid: u32,
}

const _: [(); 8] = [(); core::mem::size_of::<CurrentCredentials>()];

/// Read `get_credentials` into `result`.
pub fn get_credentials(result: &mut CurrentCredentials) -> Result<(), SyscallError> {
    match get_credentials_with(result as *mut CurrentCredentials as u64, syscall)? {
        0 => Ok(()),
        _ => Err(SyscallError::ResultOutOfRange),
    }
}

fn get_credentials_with(
    result_address: u64,
    invoke: impl FnOnce(u64, [u64; 6]) -> i64,
) -> Result<u64, SyscallError> {
    if result_address == 0 {
        return Err(SyscallError::InvalidArgument);
    }
    decode_result(invoke(SYS_GET_CREDENTIALS, [result_address, 0, 0, 0, 0, 0]))
}

/// Full metadata written by `metadata` (syscall 41, ABI 1.10), decoded
/// from the 32-byte wire result by [`FileMetadataFull::from_wire`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FileMetadataFull {
    pub size: u64,
    pub mode: u16,
    pub is_directory: bool,
    pub owner_uid: u32,
    pub owner_gid: u32,
}

impl FileMetadataFull {
    fn from_wire(bytes: &[u8; METADATA_RESULT_BYTES]) -> Result<Self, SyscallError> {
        let size = u64::from_le_bytes(bytes[0..8].try_into().unwrap());
        let mode = u16::from_le_bytes(bytes[8..10].try_into().unwrap());
        let is_directory = match bytes[10] {
            0 => false,
            1 => true,
            _ => return Err(SyscallError::ResultOutOfRange),
        };
        let owner_uid = u32::from_le_bytes(bytes[16..20].try_into().unwrap());
        let owner_gid = u32::from_le_bytes(bytes[20..24].try_into().unwrap());
        Ok(Self {
            size,
            mode,
            is_directory,
            owner_uid,
            owner_gid,
        })
    }
}

/// Stat a path into full metadata (syscall 41).
pub fn metadata(path: &core::ffi::CStr, result: &mut FileMetadataFull) -> Result<(), SyscallError> {
    let mut wire = [0u8; METADATA_RESULT_BYTES];
    metadata_with(
        path.as_ptr() as u64,
        path.to_bytes().len(),
        wire.as_mut_ptr() as u64,
        syscall,
    )?;
    *result = FileMetadataFull::from_wire(&wire)?;
    Ok(())
}

fn metadata_with(
    path_address: u64,
    path_len: usize,
    result_address: u64,
    invoke: impl FnOnce(u64, [u64; 6]) -> i64,
) -> Result<u64, SyscallError> {
    if path_len == 0 || path_len > MAX_PATH_BYTES || result_address == 0 {
        return Err(SyscallError::InvalidArgument);
    }
    decode_result(invoke(
        SYS_METADATA,
        [path_address, result_address, 0, 0, 0, 0],
    ))
}

/// Read one clock (syscall 42, ABI 1.10): `kind` is [`CLOCK_MONOTONIC`]
/// (nanoseconds since the tick origin) or [`CLOCK_WALL`] (Unix seconds).
pub fn clock_time(kind: u64) -> Result<u64, SyscallError> {
    clock_time_with(kind, syscall)
}

fn clock_time_with(
    kind: u64,
    invoke: impl FnOnce(u64, [u64; 6]) -> i64,
) -> Result<u64, SyscallError> {
    if kind > CLOCK_WALL {
        return Err(SyscallError::InvalidArgument);
    }
    decode_result(invoke(SYS_CLOCK_TIME, [kind, 0, 0, 0, 0, 0]))
}

/// Monotonic nanoseconds since the kernel tick origin (nominal PIT rate;
/// ticks only advance while the kernel schedules, which is exactly when
/// cooperative processes are parked).
pub fn monotonic_nanos() -> Result<u64, SyscallError> {
    clock_time(CLOCK_MONOTONIC)
}

/// Wall-clock Unix seconds from the CMOS RTC (UTC assumed).
pub fn wall_unix_seconds() -> Result<u64, SyscallError> {
    clock_time(CLOCK_WALL)
}

/// Snapshot live processes into fixed 24-byte records (syscall 43, ABI
/// 1.10), returning the record count written. `buffer.len()` must be a
/// nonzero whole number of records up to [`MAX_PROCESS_LIST_BYTES`].
pub fn list_processes(buffer: &mut [u8]) -> Result<usize, SyscallError> {
    list_processes_with(buffer.as_mut_ptr() as u64, buffer.len(), syscall)
}

fn list_processes_with(
    buffer_address: u64,
    capacity: usize,
    invoke: impl FnOnce(u64, [u64; 6]) -> i64,
) -> Result<usize, SyscallError> {
    if capacity == 0
        || capacity > MAX_PROCESS_LIST_BYTES
        || !capacity.is_multiple_of(PROCESS_RECORD_BYTES)
    {
        return Err(SyscallError::InvalidArgument);
    }
    let result = decode_result(invoke(
        SYS_LIST_PROCESSES,
        [buffer_address, 0, capacity as u64, 0, 0, 0],
    ))?;
    usize::try_from(result).map_err(|_| SyscallError::ResultOutOfRange)
}

/// Park the calling process for `nanos` (syscall 44, ABI 1.10). The
/// kernel rounds up to whole PIT ticks; pending signals deliver at the
/// following syscall entry.
pub fn sleep(nanos: u64) -> Result<(), SyscallError> {
    match sleep_with(nanos, syscall)? {
        0 => Ok(()),
        _ => Err(SyscallError::ResultOutOfRange),
    }
}

fn sleep_with(nanos: u64, invoke: impl FnOnce(u64, [u64; 6]) -> i64) -> Result<u64, SyscallError> {
    if nanos > MAX_SLEEP_NANOS {
        return Err(SyscallError::TooBig);
    }
    decode_result(invoke(SYS_SLEEP, [nanos, 0, 0, 0, 0, 0]))
}

/// List a directory starting at record `offset_records` (syscall 45, ABI
/// 1.10): like [`list_directory`] but skips that many complete records,
/// enabling paging through directories larger than one buffer.
pub fn list_directory_from(
    path: &core::ffi::CStr,
    buffer: &mut [u8],
    offset_records: u64,
) -> Result<usize, SyscallError> {
    list_directory_from_with(
        path.as_ptr() as u64,
        path.to_bytes().len(),
        buffer.as_mut_ptr() as u64,
        buffer.len(),
        offset_records,
        syscall,
    )
}

fn list_directory_from_with(
    path_address: u64,
    path_len: usize,
    buffer_address: u64,
    capacity: usize,
    offset_records: u64,
    invoke: impl FnOnce(u64, [u64; 6]) -> i64,
) -> Result<usize, SyscallError> {
    if path_len == 0 || path_len > MAX_PATH_BYTES || capacity == 0 {
        return Err(SyscallError::InvalidArgument);
    }
    if capacity > MAX_DIRECTORY_BUFFER_BYTES {
        return Err(SyscallError::TooBig);
    }
    let result = decode_result(invoke(
        SYS_LIST_DIRECTORY_FROM,
        [
            path_address,
            buffer_address,
            capacity as u64,
            offset_records,
            0,
            0,
        ],
    ))?;
    usize::try_from(result).map_err(|_| SyscallError::ResultOutOfRange)
}

/// Decoded `disk_info` record (ABI v1.12, 304-byte wire format). Mountpoint
/// bytes are stored without a NUL terminator; use [`DiskInfo::mountpoint`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DiskInfo {
    pub index: u32,
    pub segment_group: u16,
    pub bus: u8,
    pub device: u8,
    pub function: u8,
    pub capacity_sectors: u64,
    pub sector_size: u32,
    pub flags: u32,
    pub fs_kind: u32,
    pub state: u32,
    mountpoint_len: u8,
    mountpoint: [u8; DISK_MOUNTPOINT_CAPACITY],
}

impl Default for DiskInfo {
    fn default() -> Self {
        Self {
            index: 0,
            segment_group: 0,
            bus: 0,
            device: 0,
            function: 0,
            capacity_sectors: 0,
            sector_size: 0,
            flags: 0,
            fs_kind: 0,
            state: 0,
            mountpoint_len: 0,
            mountpoint: [0; DISK_MOUNTPOINT_CAPACITY],
        }
    }
}

impl DiskInfo {
    /// Decode one fixed-size record produced by `disk_info`/`disk_list`.
    /// Reserved bytes must be zero, matching the kernel encoder.
    pub fn decode(record: &[u8]) -> Result<Self, SyscallError> {
        if record.len() < DISK_INFO_BYTES {
            return Err(SyscallError::InvalidArgument);
        }
        let record = &record[..DISK_INFO_BYTES];
        if record[9..12].iter().any(|byte| *byte != 0) {
            return Err(SyscallError::InvalidArgument);
        }
        let mountpoint_len = u32::from_le_bytes(record[36..40].try_into().unwrap());
        if mountpoint_len as usize > DISK_MOUNTPOINT_CAPACITY {
            return Err(SyscallError::InvalidArgument);
        }
        let mountpoint_len = mountpoint_len as usize;
        let mount_end = 40 + mountpoint_len;
        if record[mount_end..].iter().any(|byte| *byte != 0) {
            return Err(SyscallError::InvalidArgument);
        }
        let mut mountpoint = [0u8; DISK_MOUNTPOINT_CAPACITY];
        mountpoint[..mountpoint_len].copy_from_slice(&record[40..mount_end]);
        Ok(Self {
            index: u32::from_le_bytes(record[0..4].try_into().unwrap()),
            segment_group: u16::from_le_bytes(record[4..6].try_into().unwrap()),
            bus: record[6],
            device: record[7],
            function: record[8],
            capacity_sectors: u64::from_le_bytes(record[12..20].try_into().unwrap()),
            sector_size: u32::from_le_bytes(record[20..24].try_into().unwrap()),
            flags: u32::from_le_bytes(record[24..28].try_into().unwrap()),
            fs_kind: u32::from_le_bytes(record[28..32].try_into().unwrap()),
            state: u32::from_le_bytes(record[32..36].try_into().unwrap()),
            mountpoint_len: mountpoint_len as u8,
            mountpoint,
        })
    }

    /// Mountpoint path bytes when the disk is mounted, else `None`.
    pub fn mountpoint(&self) -> Option<&[u8]> {
        if self.mountpoint_len == 0 {
            None
        } else {
            Some(&self.mountpoint[..self.mountpoint_len as usize])
        }
    }

    pub fn writable(&self) -> bool {
        self.flags & DISK_FLAG_WRITABLE != 0
    }

    pub fn flush(&self) -> bool {
        self.flags & DISK_FLAG_FLUSH != 0
    }

    pub fn boot_root(&self) -> bool {
        self.flags & DISK_FLAG_BOOT_ROOT != 0
    }
}

/// List disks into `buffer` (syscall 51, ABI 1.12). `buffer` must hold a
/// nonzero multiple of [`DISK_INFO_BYTES`] up to [`MAX_DISK_LIST_BYTES`];
/// returns the number of complete records written. Open to all users.
pub fn disk_list(buffer: &mut [u8]) -> Result<usize, SyscallError> {
    disk_list_with(buffer.as_mut_ptr() as u64, buffer.len(), syscall)
}

fn disk_list_with(
    buffer_address: u64,
    capacity: usize,
    invoke: impl FnOnce(u64, [u64; 6]) -> i64,
) -> Result<usize, SyscallError> {
    if capacity == 0 || capacity > MAX_DISK_LIST_BYTES || !capacity.is_multiple_of(DISK_INFO_BYTES)
    {
        return Err(SyscallError::InvalidArgument);
    }
    let result = decode_result(invoke(
        SYS_DISK_LIST,
        [buffer_address, capacity as u64, 0, 0, 0, 0],
    ))?;
    usize::try_from(result).map_err(|_| SyscallError::ResultOutOfRange)
}

/// Describe disk `index` (syscall 52, ABI 1.12) into `record`, returning
/// the decoded [`DiskInfo`]. Open to all users.
pub fn disk_info(index: u32, record: &mut [u8; DISK_INFO_BYTES]) -> Result<DiskInfo, SyscallError> {
    disk_info_with(index, record.as_mut_ptr() as u64, syscall)?;
    DiskInfo::decode(record)
}

fn disk_info_with(
    index: u32,
    result_address: u64,
    invoke: impl FnOnce(u64, [u64; 6]) -> i64,
) -> Result<(), SyscallError> {
    match decode_result(invoke(
        SYS_DISK_INFO,
        [index as u64, result_address, 0, 0, 0, 0],
    ))? {
        0 => Ok(()),
        _ => Err(SyscallError::ResultOutOfRange),
    }
}

/// Mount the formatted-but-unmounted disk `index` at `mountpoint` (syscall
/// 53, ABI 1.12). Root-only kernel-side; `mountpoint` must be an absolute
/// NUL-terminated path naming an existing directory.
pub fn disk_mount(index: u32, mountpoint: &core::ffi::CStr) -> Result<(), SyscallError> {
    let path_len = mountpoint.to_bytes().len();
    if path_len == 0 || path_len > MAX_PATH_BYTES {
        return Err(SyscallError::InvalidArgument);
    }
    match decode_result(syscall(
        SYS_DISK_MOUNT,
        [index as u64, mountpoint.as_ptr() as u64, 0, 0, 0, 0],
    ))? {
        0 => Ok(()),
        _ => Err(SyscallError::ResultOutOfRange),
    }
}

/// Destructively format disk `index` as RWFS (syscall 54, ABI 1.12).
/// Root-only kernel-side; mounted and already-formatted disks are rejected
/// before any device write. There is no unmount: a mounted disk cannot be
/// reformatted until reboot.
pub fn disk_format(index: u32) -> Result<(), SyscallError> {
    match decode_result(syscall(
        SYS_DISK_FORMAT,
        [index as u64, DISK_FORMAT_CONFIRM, 0, 0, 0, 0],
    ))? {
        0 => Ok(()),
        _ => Err(SyscallError::ResultOutOfRange),
    }
}

/// Exit the current process. The kernel ABI does not return from a successful exit.
pub fn exit(status: i32) -> ! {
    let _ = syscall(SYS_EXIT, [status as u32 as u64, 0, 0, 0, 0, 0]);
    // Unreachable under the ABI contract. Trap instead of spinning: user mode
    // runs with interrupts disabled under cooperative scheduling, so a spin
    // here would hang the whole machine rather than just this process,
    // whereas #UD routes through the kernel's CPL3-fault termination path.
    unsafe { core::arch::asm!("ud2", options(noreturn)) }
}

/// Run a process `main` and exit with its status.
///
/// Applications define `_start` as a call to this helper so `main` can return
/// normally instead of managing the exit syscall itself.
pub fn run_main(main: fn() -> i32) -> ! {
    exit(main())
}

pub const HEAP_PAGE_SIZE: usize = USER_ANONYMOUS_PAGE_BYTES;
const HEAP_MIN_BLOCK: usize = 16;
const HEAP_MAX_BLOCK: usize = 2048;
const HEAP_CLASS_COUNT: usize = 8;

/// Source of page-sized, page-aligned, zeroed read/write memory for the heap.
///
/// # Safety
/// `allocate_page` must return an exclusively owned, writable region of at least
/// `HEAP_PAGE_SIZE` bytes aligned to `HEAP_PAGE_SIZE`, or return `None`.
pub unsafe trait PageSource {
    fn allocate_page(&mut self) -> Option<NonNull<u8>>;
}

/// Page source backed by one `mmap` syscall per page. Pages are never returned.
pub struct MmapPages;

// SAFETY: `mmap(1)` returns a page-sized mapping and this implementation
// validates the required page alignment before handing it to the heap.
unsafe impl PageSource for MmapPages {
    fn allocate_page(&mut self) -> Option<NonNull<u8>> {
        let region = mmap(1).ok()?;
        if region.address() % HEAP_PAGE_SIZE as u64 != 0 {
            let _ = munmap(region);
            return None;
        }
        NonNull::new(region.as_mut_ptr())
    }
}

/// Power-of-two size-class allocator for requests up to 2048 bytes.
///
/// Each class keeps an intrusive free list. Blocks are carved from whole pages,
/// so a block whose size is at least its alignment is naturally aligned. Freed
/// blocks are reused by their class; pages are never returned to the kernel.
/// Requests larger than 2048 bytes or requiring alignment above 2048 bytes return null.
pub struct SizeClassHeap<P> {
    pages: P,
    free: [Option<NonNull<FreeBlock>>; HEAP_CLASS_COUNT],
}

struct FreeBlock {
    next: Option<NonNull<FreeBlock>>,
}

impl<P: PageSource> SizeClassHeap<P> {
    pub const fn new(pages: P) -> Self {
        Self {
            pages,
            free: [None; HEAP_CLASS_COUNT],
        }
    }

    /// Return a block satisfying `layout`, or null when the request is out of
    /// range or no page can be obtained.
    pub fn allocate(&mut self, layout: Layout) -> *mut u8 {
        let Some(class) = size_class(layout) else {
            return null_mut();
        };
        if self.free[class].is_none() && !self.refill(class) {
            return null_mut();
        }
        let Some(block) = self.free[class] else {
            return null_mut();
        };
        // SAFETY: Every node on a free list was written by `refill` or
        // `deallocate` as an unused, exclusively owned block of this heap.
        self.free[class] = unsafe { block.as_ref().next };
        block.cast::<u8>().as_ptr()
    }

    /// Return a block to its size class.
    /// # Safety
    /// `pointer` must be a live block returned by this heap with the same
    /// `layout`, and it must not be used after this call.
    pub unsafe fn deallocate(&mut self, pointer: NonNull<u8>, layout: Layout) {
        let Some(class) = size_class(layout) else {
            return;
        };
        let node = pointer.cast::<FreeBlock>();
        // SAFETY: The caller returns a block previously handed out for this
        // class, so it is at least `HEAP_MIN_BLOCK` bytes, suitably aligned,
        // and no longer in use.
        unsafe {
            node.as_ptr().write(FreeBlock {
                next: self.free[class],
            });
        }
        self.free[class] = Some(node);
    }

    fn refill(&mut self, class: usize) -> bool {
        let Some(page) = self.pages.allocate_page() else {
            return false;
        };
        let block_size = HEAP_MIN_BLOCK << class;
        for index in (0..HEAP_PAGE_SIZE / block_size).rev() {
            // SAFETY: `page` is an owned, page-sized mapping and `index` keeps
            // `offset + block_size` within it. Page alignment and the power-of-two
            // block size make the node aligned for `FreeBlock`.
            let node = unsafe { page.as_ptr().add(index * block_size) }.cast::<FreeBlock>();
            // SAFETY: `node` is inside the page and is not yet visible to any user.
            unsafe {
                node.write(FreeBlock {
                    next: self.free[class],
                });
            }
            self.free[class] = NonNull::new(node);
        }
        true
    }
}

fn size_class(layout: Layout) -> Option<usize> {
    if layout.align() > HEAP_PAGE_SIZE {
        return None;
    }
    let block = layout
        .size()
        .max(layout.align())
        .max(HEAP_MIN_BLOCK)
        .checked_next_power_of_two()?;
    if block > HEAP_MAX_BLOCK {
        return None;
    }
    Some((block / HEAP_MIN_BLOCK).trailing_zeros() as usize)
}

/// Global allocator for Rustix user processes.
///
/// Declare one with `#[global_allocator]` in an application that uses `alloc`.
/// Access is serialized by a spin lock, so the type may be shared safely.
pub struct UserAllocator {
    locked: AtomicBool,
    heap: UnsafeCell<SizeClassHeap<MmapPages>>,
}

// SAFETY: `heap` is only accessed inside `with_heap`, which holds `locked` for the
// full duration of the access, so there is never more than one live `&mut` to it.
unsafe impl Sync for UserAllocator {}

impl UserAllocator {
    pub const fn new() -> Self {
        Self {
            locked: AtomicBool::new(false),
            heap: UnsafeCell::new(SizeClassHeap::new(MmapPages)),
        }
    }

    fn with_heap<R>(&self, operation: impl FnOnce(&mut SizeClassHeap<MmapPages>) -> R) -> R {
        while self
            .locked
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        // SAFETY: The acquired `locked` flag grants exclusive access until the
        // release store below, and the reference does not escape `operation`.
        let result = operation(unsafe { &mut *self.heap.get() });
        self.locked.store(false, Ordering::Release);
        result
    }
}

impl Default for UserAllocator {
    fn default() -> Self {
        Self::new()
    }
}

// SAFETY: Allocation and deallocation follow the `GlobalAlloc` contract: blocks
// returned by `alloc` satisfy `layout`, and `dealloc` is only given blocks from
// the same size class.
unsafe impl GlobalAlloc for UserAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        self.with_heap(|heap| heap.allocate(layout))
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        if let Some(pointer) = NonNull::new(pointer) {
            // SAFETY: `GlobalAlloc::dealloc` requires the caller to pass the
            // pointer and layout returned by this allocator.
            self.with_heap(|heap| unsafe { heap.deallocate(pointer, layout) });
        }
    }
}

fn decode_result(result: i64) -> Result<u64, SyscallError> {
    if result >= 0 {
        return Ok(result as u64);
    }
    match result.checked_neg() {
        Some(1) => Err(SyscallError::InvalidArgument),
        Some(2) => Err(SyscallError::BadFileDescriptor),
        Some(3) => Err(SyscallError::Fault),
        Some(4) => Err(SyscallError::OutOfMemory),
        Some(5) => Err(SyscallError::NoChild),
        Some(6) => Err(SyscallError::Interrupted),
        Some(7) => Err(SyscallError::Io),
        Some(8) => Err(SyscallError::NoSys),
        Some(9) => Err(SyscallError::TooBig),
        Some(10) => Err(SyscallError::Overflow),
        Some(11) => Err(SyscallError::NotSupported),
        Some(12) => Err(SyscallError::TooManyOpenFiles),
        Some(13) => Err(SyscallError::NoSuchFileOrDirectory),
        Some(14) => Err(SyscallError::IsDirectory),
        Some(15) => Err(SyscallError::PermissionDenied),
        Some(16) => Err(SyscallError::NoSpace),
        Some(17) => Err(SyscallError::NotDirectory),
        Some(18) => Err(SyscallError::AlreadyExists),
        Some(19) => Err(SyscallError::WouldBlock),
        Some(20) => Err(SyscallError::BrokenPipe),
        Some(21) => Err(SyscallError::DeviceBusy),
        Some(22) => Err(SyscallError::NotFormatted),
        _ => Err(SyscallError::Unknown(result)),
    }
}

#[cfg(test)]
mod heap_tests {
    use super::{PageSource, SizeClassHeap, HEAP_PAGE_SIZE};
    use core::alloc::Layout;
    use core::ptr::NonNull;

    #[repr(align(4096))]
    struct Page([u8; HEAP_PAGE_SIZE]);

    struct Arena<'a> {
        pages: &'a mut [Page],
        next: usize,
    }

    // SAFETY: Every returned arena page is uniquely borrowed, page-aligned,
    // page-sized, and writable for the lifetime of the test heap.
    unsafe impl PageSource for Arena<'_> {
        fn allocate_page(&mut self) -> Option<NonNull<u8>> {
            let page = self.pages.get_mut(self.next)?;
            self.next += 1;
            NonNull::new(page.0.as_mut_ptr())
        }
    }

    fn arena(pages: &mut [Page]) -> SizeClassHeap<Arena<'_>> {
        SizeClassHeap::new(Arena { pages, next: 0 })
    }

    #[test]
    fn rounds_to_aligned_blocks_and_reuses_freed_blocks() {
        let mut storage: [Page; 2] = core::array::from_fn(|_| Page([0; HEAP_PAGE_SIZE]));
        let mut heap = arena(&mut storage);
        let layout = Layout::from_size_align(40, 8).unwrap();
        let first = heap.allocate(layout);
        assert!(!first.is_null());
        assert_eq!(first as usize % 64, 0);
        unsafe { heap.deallocate(NonNull::new(first).unwrap(), layout) };
        assert_eq!(heap.allocate(layout), first);
    }

    #[test]
    fn honors_large_alignment_within_a_page() {
        let mut storage: [Page; 1] = core::array::from_fn(|_| Page([0; HEAP_PAGE_SIZE]));
        let mut heap = arena(&mut storage);
        let layout = Layout::from_size_align(16, 1024).unwrap();
        let block = heap.allocate(layout);
        assert!(!block.is_null());
        assert_eq!(block as usize % 1024, 0);
    }

    #[test]
    fn rejects_oversized_overaligned_and_exhausted_requests() {
        let mut storage: [Page; 1] = core::array::from_fn(|_| Page([0; HEAP_PAGE_SIZE]));
        let mut heap = arena(&mut storage);
        assert!(heap
            .allocate(Layout::from_size_align(2049, 8).unwrap())
            .is_null());
        assert!(heap
            .allocate(Layout::from_size_align(8, 8192).unwrap())
            .is_null());
        // One page holds two 2048-byte blocks; the third needs a page the arena lacks.
        let max = Layout::from_size_align(2048, 8).unwrap();
        assert!(!heap.allocate(max).is_null());
        assert!(!heap.allocate(max).is_null());
        assert!(heap.allocate(max).is_null());
    }

    #[test]
    fn keeps_size_classes_separate() {
        let mut storage: [Page; 2] = core::array::from_fn(|_| Page([0; HEAP_PAGE_SIZE]));
        let mut heap = arena(&mut storage);
        let small = Layout::from_size_align(16, 16).unwrap();
        let large = Layout::from_size_align(512, 16).unwrap();
        let small_block = heap.allocate(small);
        unsafe { heap.deallocate(NonNull::new(small_block).unwrap(), small) };
        let large_block = heap.allocate(large);
        assert_ne!(large_block, small_block);
        assert!(!large_block.is_null());
    }
}

#[cfg(test)]
mod tests {
    use super::fill_string_array;
    use super::{
        account_info_with, chdir_with, create_account_with, decode_result, exec_path_argv_with,
        exec_path_with, exec_with, get_process_group_with, getcwd_with, kill_process_group_with,
        kill_with, list_directory_with, login_with, mkdir_with, open_with, pipe_with,
        power_control_with, read_with, remove_account_with, rmdir_with, seek_with,
        set_account_admin_with, set_password_with, set_process_group_with,
        spawn_path_argv_remap_with, spawn_path_argv_with, spawn_path_with, spawn_with, stat_with,
        sudo_exec_with, terminal_ctrl_c_pending_with, try_wait_with, unlink_with, write_all_with,
        write_fmt_with, Signal, SyscallError, ABI_VERSION, MAX_FD_REMAPS, MAX_INITIAL_ARGS,
        MAX_PASSWORD_BYTES, MAX_PATH_BYTES, MAX_READ_BYTES, MAX_SPAWN_IMAGE_BYTES,
        MAX_SPAWN_STACK_PAGES, MAX_WRITE_BYTES, OPEN_FLAG_CREATE, OPEN_FLAG_TRUNCATE,
        OPEN_FLAG_WRITE, POWER_REBOOT, SEEK_CUR, SEEK_END, SYS_ACCOUNT_INFO, SYS_CHDIR,
        SYS_CREATE_ACCOUNT, SYS_EXEC, SYS_EXEC_PATH, SYS_EXEC_PATH_ARGV, SYS_GETCWD,
        SYS_GET_PROCESS_GROUP, SYS_KILL, SYS_LIST_DIRECTORY, SYS_MKDIR, SYS_OPEN, SYS_PIPE,
        SYS_POWER_CONTROL, SYS_READ, SYS_REMOVE_ACCOUNT, SYS_RMDIR, SYS_SEEK,
        SYS_SET_ACCOUNT_ADMIN, SYS_SET_PASSWORD, SYS_SET_PROCESS_GROUP, SYS_SPAWN, SYS_SPAWN_PATH,
        SYS_SPAWN_PATH_ARGV, SYS_SPAWN_PATH_ARGV_REMAP, SYS_SPAWN_PATH_ARGV_REMAP_CLOSE_UNMAPPED,
        SYS_STAT, SYS_SUDO_EXEC, SYS_TERMINAL_CTRL_C_PENDING, SYS_TRY_WAIT, SYS_UNLINK,
        SYS_VERIFY_CREDENTIALS,
    };

    #[test]
    fn decodes_nonnegative_results_and_stable_v1_errors() {
        assert_eq!(decode_result(ABI_VERSION as i64), Ok(ABI_VERSION));
        assert_eq!(decode_result(0), Ok(0));
        assert_eq!(decode_result(-3), Err(SyscallError::Fault));
        assert_eq!(decode_result(-5), Err(SyscallError::NoChild));
        assert_eq!(decode_result(-11), Err(SyscallError::NotSupported));
        assert_eq!(decode_result(-12), Err(SyscallError::TooManyOpenFiles));
        assert_eq!(decode_result(-13), Err(SyscallError::NoSuchFileOrDirectory));
        assert_eq!(decode_result(-14), Err(SyscallError::IsDirectory));
        assert_eq!(decode_result(-15), Err(SyscallError::PermissionDenied));
        assert_eq!(decode_result(-16), Err(SyscallError::NoSpace));
        assert_eq!(decode_result(-17), Err(SyscallError::NotDirectory));
        assert_eq!(decode_result(-18), Err(SyscallError::AlreadyExists));
        assert_eq!(decode_result(-99), Err(SyscallError::Unknown(-99)));
        assert_eq!(
            decode_result(i64::MIN),
            Err(SyscallError::Unknown(i64::MIN))
        );
    }

    #[test]
    fn spawn_encodes_the_image_and_stack_arguments() {
        let image_address = 0x4000;
        let image_length = MAX_SPAWN_IMAGE_BYTES;
        let stack_pages = MAX_SPAWN_STACK_PAGES;
        let result = spawn_with(
            image_address,
            image_length,
            stack_pages,
            |number, arguments| {
                assert_eq!(number, SYS_SPAWN);
                assert_eq!(
                    arguments,
                    [
                        image_address,
                        image_length as u64,
                        stack_pages as u64,
                        0,
                        0,
                        0
                    ]
                );
                42
            },
        );
        assert_eq!(result, Ok(42));
    }

    #[test]
    fn spawn_rejects_invalid_bounds_before_invoking_the_syscall() {
        for (image_address, image_length, stack_pages, expected) in [
            (0x4000, 0, 1, SyscallError::InvalidArgument),
            (0x4000, MAX_SPAWN_IMAGE_BYTES + 1, 1, SyscallError::TooBig),
            (0x4000, 1, 0, SyscallError::InvalidArgument),
            (
                0x4000,
                1,
                MAX_SPAWN_STACK_PAGES + 1,
                SyscallError::InvalidArgument,
            ),
        ] {
            let result = spawn_with(image_address, image_length, stack_pages, |_, _| {
                panic!("invalid spawn arguments must not invoke the syscall")
            });
            assert_eq!(result, Err(expected));
        }
    }

    #[test]
    fn spawn_decodes_syscall_success_and_existing_error_numbers() {
        assert_eq!(spawn_with(0x4000, 1, 1, |_, _| 7), Ok(7));
        assert_eq!(
            spawn_with(0x4000, 1, 1, |_, _| -9),
            Err(SyscallError::TooBig)
        );
        assert_eq!(
            spawn_with(0x4000, 1, 1, |_, _| -3),
            Err(SyscallError::Fault)
        );
    }

    #[test]
    fn exec_encodes_the_image_and_stack_arguments_and_reports_failures() {
        let image_address = 0x4000;
        let image_length = MAX_SPAWN_IMAGE_BYTES;
        let stack_pages = MAX_SPAWN_STACK_PAGES;
        let result = exec_with(
            image_address,
            image_length,
            stack_pages,
            |number, arguments| {
                assert_eq!(number, SYS_EXEC);
                assert_eq!(
                    arguments,
                    [
                        image_address,
                        image_length as u64,
                        stack_pages as u64,
                        0,
                        0,
                        0
                    ]
                );
                -3
            },
        );
        assert_eq!(result, Err(SyscallError::Fault));
        assert_eq!(
            exec_with(0x4000, 1, 1, |_, _| -1),
            Err(SyscallError::InvalidArgument)
        );
        assert_eq!(
            exec_with(0x4000, 1, 1, |_, _| -4),
            Err(SyscallError::OutOfMemory)
        );
    }

    #[test]
    fn exec_rejects_invalid_bounds_before_invoking_the_syscall() {
        for (image_length, stack_pages, expected) in [
            (0, 1, SyscallError::InvalidArgument),
            (MAX_SPAWN_IMAGE_BYTES + 1, 1, SyscallError::TooBig),
            (1, 0, SyscallError::InvalidArgument),
            (1, MAX_SPAWN_STACK_PAGES + 1, SyscallError::InvalidArgument),
        ] {
            let result = exec_with(0x4000, image_length, stack_pages, |_, _| {
                panic!("invalid exec arguments must not invoke the syscall")
            });
            assert_eq!(result, Err(expected));
        }
    }

    #[test]
    fn open_encodes_path_and_flags_and_rejects_invalid_combinations() {
        let flags = OPEN_FLAG_WRITE | OPEN_FLAG_CREATE;
        let result = open_with(0x4000, 5, flags, |number, arguments| {
            assert_eq!(number, SYS_OPEN);
            assert_eq!(arguments, [0x4000, flags, 0, 0, 0, 0]);
            3
        });
        assert_eq!(result, Ok(3));
        for (path_len, flags) in [
            (0, 0),
            (MAX_PATH_BYTES + 1, 0),
            (1, OPEN_FLAG_TRUNCATE),
            (1, OPEN_FLAG_CREATE | OPEN_FLAG_TRUNCATE),
            (1, 1 << 3),
        ] {
            let result = open_with(0x4000, path_len, flags, |_, _| {
                panic!("invalid open arguments must not invoke the syscall")
            });
            assert_eq!(result, Err(SyscallError::InvalidArgument));
        }
        assert_eq!(
            open_with(0x4000, 1, 0, |_, _| -13),
            Err(SyscallError::NoSuchFileOrDirectory)
        );
    }

    #[test]
    fn read_encodes_arguments_and_rejects_oversized_buffers() {
        let result = read_with(3, 0x4000, MAX_READ_BYTES, |number, arguments| {
            assert_eq!(number, SYS_READ);
            assert_eq!(arguments, [3, 0x4000, MAX_READ_BYTES as u64, 0, 0, 0]);
            7
        });
        assert_eq!(result, Ok(7));
        let result = read_with(3, 0x4000, MAX_READ_BYTES + 1, |_, _| {
            panic!("oversized read must not invoke the syscall")
        });
        assert_eq!(result, Err(SyscallError::TooBig));
        assert_eq!(
            read_with(9, 0x4000, 1, |_, _| -2),
            Err(SyscallError::BadFileDescriptor)
        );
    }

    #[test]
    fn path_launch_encodes_and_validates_path_and_stack() {
        let result = spawn_path_with(0x4000, 4, 2, |number, arguments| {
            assert_eq!(number, SYS_SPAWN_PATH);
            assert_eq!(arguments, [0x4000, 2, 0, 0, 0, 0]);
            9
        });
        assert_eq!(result, Ok(9));
        let result = exec_path_with(0x4000, 4, 2, |number, arguments| {
            assert_eq!(number, SYS_EXEC_PATH);
            assert_eq!(arguments, [0x4000, 2, 0, 0, 0, 0]);
            -14
        });
        assert_eq!(result, Err(SyscallError::IsDirectory));
        // A nonnegative exec_path result would be a kernel contract violation.
        assert_eq!(
            exec_path_with(0x4000, 4, 2, |_, _| 0),
            Err(SyscallError::ExecReturned)
        );
        for (path_len, stack_pages) in [
            (0, 1),
            (MAX_PATH_BYTES + 1, 1),
            (1, 0),
            (1, MAX_SPAWN_STACK_PAGES + 1),
        ] {
            let spawn_result = spawn_path_with(0x4000, path_len, stack_pages, |_, _| {
                panic!("invalid spawn_path arguments must not invoke the syscall")
            });
            assert_eq!(spawn_result, Err(SyscallError::InvalidArgument));
            let exec_result = exec_path_with(0x4000, path_len, stack_pages, |_, _| {
                panic!("invalid exec_path arguments must not invoke the syscall")
            });
            assert_eq!(exec_result, Err(SyscallError::InvalidArgument));
        }
    }

    #[test]
    fn chdir_mkdir_and_getcwd_encode_and_validate() {
        assert_eq!(
            chdir_with(0x4000, 5, |number, arguments| {
                assert_eq!(number, SYS_CHDIR);
                assert_eq!(arguments, [0x4000, 0, 0, 0, 0, 0]);
                0
            }),
            Ok(0)
        );
        assert_eq!(
            chdir_with(0x4000, 0, |_, _| panic!("empty chdir must not invoke")),
            Err(SyscallError::InvalidArgument)
        );
        assert_eq!(
            mkdir_with(0x4000, 5, |number, arguments| {
                assert_eq!(number, SYS_MKDIR);
                assert_eq!(arguments, [0x4000, 0, 0, 0, 0, 0]);
                -18
            }),
            Err(SyscallError::AlreadyExists)
        );
        assert_eq!(
            getcwd_with(0x4000, 256, |number, arguments| {
                assert_eq!(number, SYS_GETCWD);
                assert_eq!(arguments, [0x4000, 256, 0, 0, 0, 0]);
                5
            }),
            Ok(5)
        );
        assert_eq!(
            getcwd_with(0x4000, 0, |_, _| panic!(
                "zero-capacity getcwd must not invoke"
            )),
            Err(SyscallError::InvalidArgument)
        );
        assert_eq!(
            getcwd_with(0x4000, 257, |_, _| panic!(
                "oversized getcwd must not invoke"
            )),
            Err(SyscallError::TooBig)
        );
    }

    #[test]
    fn argv_launch_encodes_register_layout_and_buffers() {
        let mut storage = [[0u8; MAX_PATH_BYTES + 1]; MAX_INITIAL_ARGS];
        let mut ptrs = [core::ptr::null(); MAX_INITIAL_ARGS + 1];
        assert_eq!(
            fill_string_array(&["prog", "a=b"], &mut storage, &mut ptrs),
            Ok(())
        );
        assert_eq!(ptrs[2], core::ptr::null());
        assert!(fill_string_array(&["x\0y"], &mut storage, &mut ptrs).is_err());

        let result = spawn_path_argv_with(0x4000, 4, 0x5000, 0x6000, 2, |number, arguments| {
            assert_eq!(number, SYS_SPAWN_PATH_ARGV);
            assert_eq!(arguments, [0x4000, 2, 0, 0x5000, 0x6000, 0]);
            11
        });
        assert_eq!(result, Ok(11));
        let result = exec_path_argv_with(0x4000, 4, 0x5000, 0, 2, |number, arguments| {
            assert_eq!(number, SYS_EXEC_PATH_ARGV);
            assert_eq!(arguments, [0x4000, 2, 0, 0x5000, 0, 0]);
            -15
        });
        assert_eq!(result, Err(SyscallError::PermissionDenied));
        assert_eq!(
            spawn_path_argv_with(0x4000, 0, 0, 0, 1, |_, _| panic!(
                "empty path must not invoke"
            )),
            Err(SyscallError::InvalidArgument)
        );
    }

    #[test]
    fn credential_calls_encode_and_validate_bounds() {
        assert_eq!(
            login_with(0x4000, 6, 0x5000, 8, 0x6000, |number, arguments| {
                assert_eq!(number, SYS_VERIFY_CREDENTIALS);
                assert_eq!(arguments, [0x4000, 0x5000, 0x6000, 0, 0, 0]);
                0
            }),
            Ok(0)
        );
        assert_eq!(
            login_with(0x4000, 6, 0x5000, 8, 0x6000, |_, _| -15),
            Err(SyscallError::PermissionDenied)
        );
        assert_eq!(
            login_with(0x4000, 6, 0x5000, MAX_PASSWORD_BYTES + 1, 0x6000, |_, _| {
                panic!("oversized password must not invoke")
            }),
            Err(SyscallError::TooBig)
        );
        assert_eq!(
            set_password_with(0x4000, 6, 0x5000, 8, |number, arguments| {
                assert_eq!(number, SYS_SET_PASSWORD);
                assert_eq!(arguments, [0x4000, 0x5000, 0, 0, 0, 0]);
                0
            }),
            Ok(0)
        );
        assert_eq!(
            set_password_with(0x4000, 0, 0x5000, 8, |_, _| panic!(
                "empty name must not invoke"
            )),
            Err(SyscallError::InvalidArgument)
        );
    }

    #[test]
    fn account_management_and_sudo_encode_arguments() {
        assert_eq!(
            create_account_with(0x4000, 5, 0x5000, 8, 0, 1, |number, arguments| {
                assert_eq!(number, SYS_CREATE_ACCOUNT);
                assert_eq!(arguments, [0x4000, 0x5000, 0, 1, 0, 0]);
                0
            }),
            Ok(0)
        );
        assert_eq!(
            create_account_with(0x4000, 5, 0, 0, 1000, 0, |number, arguments| {
                assert_eq!(number, SYS_CREATE_ACCOUNT);
                assert_eq!(arguments, [0x4000, 0, 1000, 0, 0, 0]);
                -18
            }),
            Err(SyscallError::AlreadyExists)
        );
        assert_eq!(
            remove_account_with(0x4000, 5, |number, arguments| {
                assert_eq!(number, SYS_REMOVE_ACCOUNT);
                assert_eq!(arguments, [0x4000, 0, 0, 0, 0, 0]);
                0
            }),
            Ok(0)
        );
        assert_eq!(
            set_account_admin_with(0x4000, 5, 2, |_, _| panic!("admin >1 must not invoke")),
            Err(SyscallError::InvalidArgument)
        );
        assert_eq!(
            set_account_admin_with(0x4000, 5, 1, |number, arguments| {
                assert_eq!(number, SYS_SET_ACCOUNT_ADMIN);
                assert_eq!(arguments, [0x4000, 1, 0, 0, 0, 0]);
                0
            }),
            Ok(0)
        );
        assert_eq!(
            sudo_exec_with(0x4000, 8, 0x5000, 12, 0x6000, 0, 2, |number, arguments| {
                assert_eq!(number, SYS_SUDO_EXEC);
                assert_eq!(arguments, [0x4000, 0x5000, 2, 0x6000, 0, 0]);
                -15
            }),
            Err(SyscallError::PermissionDenied)
        );
        assert_eq!(
            sudo_exec_with(0x4000, 129, 0x5000, 12, 0, 0, 2, |_, _| {
                panic!("oversized sudo password must not invoke")
            }),
            Err(SyscallError::TooBig)
        );
    }

    #[test]
    fn string_array_reuse_terminates_shorter_strings() {
        // Regression: reused staging buffers kept stale tail bytes from a
        // previous longer string ("userctl" over "rustix-hello" read back
        // as "userctlhello") when no explicit NUL was written.
        let mut storage = [[0u8; MAX_PATH_BYTES + 1]; MAX_INITIAL_ARGS];
        let mut ptrs = [core::ptr::null(); MAX_INITIAL_ARGS + 1];
        fill_string_array(&["rustix-hello", "from-path"], &mut storage, &mut ptrs).unwrap();
        fill_string_array(&["userctl", "remove"], &mut storage, &mut ptrs).unwrap();
        let first = unsafe { core::ffi::CStr::from_ptr(ptrs[0].cast::<core::ffi::c_char>()) };
        let second = unsafe { core::ffi::CStr::from_ptr(ptrs[1].cast::<core::ffi::c_char>()) };
        assert_eq!(first.to_str().unwrap(), "userctl");
        assert_eq!(second.to_str().unwrap(), "remove");
        assert!(ptrs[2].is_null());
    }

    #[test]
    fn process_group_and_remap_wrappers_encode() {
        assert_eq!(ABI_VERSION, 0x0001_000c);
        assert_eq!(
            kill_process_group_with(9, Signal::Interrupt, |number, arguments| {
                assert_eq!(number, SYS_KILL);
                assert_eq!(
                    arguments,
                    [(-9i64) as u64, Signal::Interrupt.number(), 0, 0, 0, 0]
                );
                0
            }),
            Ok(())
        );
        assert_eq!(
            kill_process_group_with(0, Signal::Interrupt, |_, _| panic!(
                "bad pgid must not invoke"
            )),
            Err(SyscallError::InvalidArgument)
        );
        assert_eq!(
            set_process_group_with(3, 0, |number, arguments| {
                assert_eq!(number, SYS_SET_PROCESS_GROUP);
                assert_eq!(arguments, [3, 0, 0, 0, 0, 0]);
                3
            }),
            Ok(3)
        );
        assert_eq!(
            get_process_group_with(0, |number, arguments| {
                assert_eq!(number, SYS_GET_PROCESS_GROUP);
                assert_eq!(arguments, [0; 6]);
                7
            }),
            Ok(7)
        );
        assert_eq!(
            terminal_ctrl_c_pending_with(|number, arguments| {
                assert_eq!(number, SYS_TERMINAL_CTRL_C_PENDING);
                assert_eq!(arguments, [0; 6]);
                1
            }),
            Ok(true)
        );
        assert_eq!(terminal_ctrl_c_pending_with(|_, _| 0), Ok(false));
        assert_eq!(
            terminal_ctrl_c_pending_with(|_, _| 2),
            Err(SyscallError::ResultOutOfRange)
        );
        assert_eq!(
            spawn_path_argv_remap_with(
                SYS_SPAWN_PATH_ARGV_REMAP,
                0x4000,
                4,
                0x5000,
                0x6000,
                2,
                0x7000,
                2,
                |number, arguments| {
                    assert_eq!(number, SYS_SPAWN_PATH_ARGV_REMAP);
                    assert_eq!(arguments, [0x4000, 2, 0x7000, 0x5000, 0x6000, 2]);
                    11
                }
            ),
            Ok(11)
        );
        assert_eq!(
            spawn_path_argv_remap_with(
                SYS_SPAWN_PATH_ARGV_REMAP,
                0x4000,
                4,
                0x5000,
                0x6000,
                2,
                0x7000,
                MAX_FD_REMAPS + 1,
                |_, _| panic!("oversized remap must not invoke")
            ),
            Err(SyscallError::TooBig)
        );
        assert_eq!(
            spawn_path_argv_remap_with(
                SYS_SPAWN_PATH_ARGV_REMAP,
                0x4000,
                4,
                0x5000,
                0x6000,
                2,
                0,
                1,
                |_, _| panic!("null remap array must not invoke")
            ),
            Err(SyscallError::InvalidArgument)
        );
        assert_eq!(
            spawn_path_argv_remap_with(
                SYS_SPAWN_PATH_ARGV_REMAP_CLOSE_UNMAPPED,
                0x4000,
                4,
                0x5000,
                0x6000,
                2,
                0x7000,
                2,
                |number, arguments| {
                    assert_eq!(number, SYS_SPAWN_PATH_ARGV_REMAP_CLOSE_UNMAPPED);
                    assert_eq!(arguments, [0x4000, 2, 0x7000, 0x5000, 0x6000, 2]);
                    12
                }
            ),
            Ok(12)
        );
    }

    #[test]
    fn shell_syscalls_encode_and_validate() {
        assert_eq!(
            unlink_with(0x4000, 5, |number, arguments| {
                assert_eq!(number, SYS_UNLINK);
                assert_eq!(arguments, [0x4000, 0, 0, 0, 0, 0]);
                0
            }),
            Ok(0)
        );
        assert_eq!(
            rmdir_with(0x4000, 5, |number, _| {
                assert_eq!(number, SYS_RMDIR);
                -14
            }),
            Err(SyscallError::IsDirectory)
        );
        assert_eq!(
            list_directory_with(0x4000, 1, 0x5000, 48 * 4, |number, arguments| {
                assert_eq!(number, SYS_LIST_DIRECTORY);
                assert_eq!(arguments, [0x4000, 0x5000, 192, 0, 0, 0]);
                3
            }),
            Ok(3)
        );
        assert_eq!(
            list_directory_with(0x4000, 1, 0x5000, 8193, |_, _| panic!(
                "oversized must not invoke"
            )),
            Err(SyscallError::TooBig)
        );
        assert_eq!(
            stat_with(0x4000, 5, 0x5000, |number, arguments| {
                assert_eq!(number, SYS_STAT);
                assert_eq!(arguments, [0x4000, 0x5000, 0, 0, 0, 0]);
                0
            }),
            Ok(0)
        );
        assert_eq!(
            seek_with(3, -5, SEEK_END, |number, arguments| {
                assert_eq!(number, SYS_SEEK);
                assert_eq!(arguments, [3, (-5i64) as u64, SEEK_END, 0, 0, 0]);
                42
            }),
            Ok(42)
        );
        assert_eq!(
            seek_with(3, 0, 3, |_, _| panic!("bad whence must not invoke")),
            Err(SyscallError::InvalidArgument)
        );
        // A nonnegative kernel result is a contract violation sentinel:
        // success never returns (Ok is uninhabited).
        assert_eq!(
            power_control_with(POWER_REBOOT, |number, arguments| {
                assert_eq!(number, SYS_POWER_CONTROL);
                assert_eq!(arguments, [POWER_REBOOT, 0, 0, 0, 0, 0]);
                0
            }),
            Err(SyscallError::ExecReturned)
        );
        assert_eq!(
            power_control_with(POWER_REBOOT + 1, |_, _| {
                panic!("bad action must not invoke")
            }),
            Err(SyscallError::InvalidArgument)
        );
        assert_eq!(
            pipe_with(|number, arguments| {
                assert_eq!(number, SYS_PIPE);
                assert_eq!(arguments, [0; 6]);
                (4i64 << 32) | 3
            }),
            Ok((3, 4))
        );
        assert_eq!(
            kill_with(9, Signal::Terminate, |number, arguments| {
                assert_eq!(number, SYS_KILL);
                assert_eq!(arguments, [9, Signal::Terminate.number(), 0, 0, 0, 0]);
                0
            }),
            Ok(())
        );
        assert_eq!(
            kill_with(0, Signal::Terminate, |_, _| panic!(
                "bad kill must not invoke"
            )),
            Err(SyscallError::InvalidArgument)
        );
        assert_eq!(
            try_wait_with(9, 0x5000, |number, arguments| {
                assert_eq!(number, SYS_TRY_WAIT);
                assert_eq!(arguments, [9, 0x5000, 0, 0, 0, 0]);
                9
            }),
            Ok(9)
        );
        assert_eq!(try_wait_with(9, 0, |_, _| 0), Ok(0));
        assert_eq!(
            account_info_with(0x4000, 0x5000, 256, |number, arguments| {
                assert_eq!(number, SYS_ACCOUNT_INFO);
                assert_eq!(arguments, [0x4000, 0x5000, 256, 0, 0, 0]);
                42
            }),
            Ok(42)
        );
        assert_eq!(
            account_info_with(0x4000, 0x5000, 0, |_, _| panic!("must not invoke")),
            Err(SyscallError::InvalidArgument)
        );
        assert_eq!(
            account_info_with(0x4000, 0x5000, 513, |_, _| panic!("must not invoke")),
            Err(SyscallError::TooBig)
        );
        let _ = SEEK_CUR;
    }

    #[test]
    fn write_all_retries_short_writes_until_complete() {
        let mut output = [0; 5];
        let mut output_length = 0;
        let result = write_all_with(b"hello", |remaining| {
            let count = remaining.len().min(2);
            output[output_length..output_length + count].copy_from_slice(&remaining[..count]);
            output_length += count;
            Ok(count)
        });
        assert_eq!(result, Ok(()));
        assert_eq!(&output[..output_length], b"hello");
    }

    #[test]
    fn write_all_chunks_requests_to_the_kernel_write_maximum() {
        // The kernel rejects a single write over MAX_WRITE_BYTES before
        // touching the buffer; write_all must chunk so that a >4 KiB buffer
        // is written completely instead of failing on the first iteration.
        let input = [b'x'; MAX_WRITE_BYTES * 2 + 123];
        let mut output = [0u8; MAX_WRITE_BYTES * 2 + 123];
        let mut output_length = 0usize;
        let mut max_chunk = 0usize;
        let result = write_all_with(&input, |remaining| {
            max_chunk = max_chunk.max(remaining.len());
            // Simulate the kernel short-write behaviour as well.
            let count = remaining.len().min(1000);
            output[output_length..output_length + count].copy_from_slice(&remaining[..count]);
            output_length += count;
            Ok(count)
        });
        assert_eq!(result, Ok(()));
        assert!(max_chunk <= MAX_WRITE_BYTES);
        assert_eq!(output_length, input.len());
        assert_eq!(&output, &input);
    }

    #[test]
    fn write_all_rejects_zero_and_impossible_write_counts() {
        assert_eq!(write_all_with(b"x", |_| Ok(0)), Err(SyscallError::Io));
        assert_eq!(
            write_all_with(b"x", |_| Ok(2)),
            Err(SyscallError::ResultOutOfRange)
        );
        assert_eq!(
            write_all_with(b"x", |_| Err(SyscallError::Fault)),
            Err(SyscallError::Fault)
        );
    }

    #[test]
    fn formatting_is_allocation_free_and_preserves_write_errors() {
        let mut output = [0; 8];
        let mut output_length = 0;
        let result = write_fmt_with(format_args!("value={}", 42), |remaining| {
            let count = remaining.len().min(3);
            output[output_length..output_length + count].copy_from_slice(&remaining[..count]);
            output_length += count;
            Ok(count)
        });
        assert_eq!(result, Ok(()));
        assert_eq!(&output[..output_length], b"value=42");

        assert_eq!(
            write_fmt_with(format_args!("failure"), |_| Err(SyscallError::Fault)),
            Err(SyscallError::Fault)
        );
    }

    #[test]
    fn v110_utility_wrappers_encode_arguments_and_bounds() {
        use super::{
            chmod_with, clock_time_with, get_credentials_with, list_directory_from_with,
            list_processes_with, metadata_with, rename_with, sleep_with, FileMetadataFull,
            CLOCK_WALL, MAX_CHMOD_MODE, MAX_PROCESS_LIST_BYTES, MAX_SLEEP_NANOS,
            PROCESS_RECORD_BYTES, SYS_CHMOD, SYS_CLOCK_TIME, SYS_GET_CREDENTIALS,
            SYS_LIST_DIRECTORY_FROM, SYS_LIST_PROCESSES, SYS_METADATA, SYS_RENAME, SYS_SLEEP,
        };
        assert_eq!(
            rename_with(0x4000, 3, 0x5000, 4, |number, args| {
                assert_eq!(number, SYS_RENAME);
                assert_eq!(args, [0x4000, 0x5000, 0, 0, 0, 0]);
                0
            }),
            Ok(0)
        );
        assert_eq!(
            rename_with(0x4000, 0, 0x5000, 4, |_, _| 0),
            Err(SyscallError::InvalidArgument)
        );
        assert_eq!(
            chmod_with(0x4000, 3, MAX_CHMOD_MODE, |number, args| {
                assert_eq!(number, SYS_CHMOD);
                assert_eq!(args[1], MAX_CHMOD_MODE);
                -15
            }),
            Err(SyscallError::PermissionDenied)
        );
        assert_eq!(
            chmod_with(0x4000, 3, MAX_CHMOD_MODE + 1, |_, _| 0),
            Err(SyscallError::InvalidArgument)
        );
        assert_eq!(
            get_credentials_with(0x4000, |number, args| {
                assert_eq!(number, SYS_GET_CREDENTIALS);
                assert_eq!(args[0], 0x4000);
                0
            }),
            Ok(0)
        );
        assert_eq!(
            get_credentials_with(0, |_, _| 0),
            Err(SyscallError::InvalidArgument)
        );
        assert_eq!(
            metadata_with(0x4000, 3, 0x5000, |number, args| {
                assert_eq!(number, SYS_METADATA);
                assert_eq!(args, [0x4000, 0x5000, 0, 0, 0, 0]);
                0
            }),
            Ok(0)
        );
        assert_eq!(
            clock_time_with(CLOCK_WALL, |number, args| {
                assert_eq!(number, SYS_CLOCK_TIME);
                assert_eq!(args[0], CLOCK_WALL);
                1_709_251_199
            }),
            Ok(1_709_251_199)
        );
        assert_eq!(
            clock_time_with(CLOCK_WALL + 1, |_, _| 0),
            Err(SyscallError::InvalidArgument)
        );
        assert_eq!(
            list_processes_with(0x4000, MAX_PROCESS_LIST_BYTES, |number, args| {
                assert_eq!(number, SYS_LIST_PROCESSES);
                assert_eq!(args[2], MAX_PROCESS_LIST_BYTES as u64);
                2
            }),
            Ok(2)
        );
        for capacity in [0, 1, PROCESS_RECORD_BYTES - 1, MAX_PROCESS_LIST_BYTES + 24] {
            assert_eq!(
                list_processes_with(0x4000, capacity, |_, _| 0),
                Err(SyscallError::InvalidArgument),
                "capacity {capacity} must be rejected"
            );
        }
        assert_eq!(
            sleep_with(MAX_SLEEP_NANOS, |number, args| {
                assert_eq!(number, SYS_SLEEP);
                assert_eq!(args[0], MAX_SLEEP_NANOS);
                0
            }),
            Ok(0)
        );
        assert_eq!(
            sleep_with(MAX_SLEEP_NANOS + 1, |_, _| 0),
            Err(SyscallError::TooBig)
        );
        assert_eq!(
            list_directory_from_with(0x4000, 3, 0x5000, 48, 7, |number, args| {
                assert_eq!(number, SYS_LIST_DIRECTORY_FROM);
                assert_eq!(args, [0x4000, 0x5000, 48, 7, 0, 0]);
                1
            }),
            Ok(1)
        );
        // The metadata wire layout decodes size/mode/kind/owner fields.
        let mut wire = [0u8; 32];
        wire[..8].copy_from_slice(&12345u64.to_le_bytes());
        wire[8..10].copy_from_slice(&0o640u16.to_le_bytes());
        wire[10] = 1;
        wire[16..20].copy_from_slice(&1000u32.to_le_bytes());
        wire[20..24].copy_from_slice(&1000u32.to_le_bytes());
        assert_eq!(
            FileMetadataFull::from_wire(&wire),
            Ok(FileMetadataFull {
                size: 12345,
                mode: 0o640,
                is_directory: true,
                owner_uid: 1000,
                owner_gid: 1000,
            })
        );
        wire[10] = 9;
        assert_eq!(
            FileMetadataFull::from_wire(&wire),
            Err(SyscallError::ResultOutOfRange)
        );
    }

    #[test]
    fn v112_disk_wrappers_encode_arguments_and_decode_records() {
        use super::{
            disk_info_with, disk_list_with, DiskInfo, DISK_FS_RWFS, DISK_INFO_BYTES,
            DISK_STATE_FORMATTED_UNMOUNTED, DISK_STATE_MOUNTED, MAX_DISK_LIST_BYTES, SYS_DISK_INFO,
            SYS_DISK_LIST,
        };
        assert_eq!(
            disk_list_with(0x4000, DISK_INFO_BYTES, |number, args| {
                assert_eq!(number, SYS_DISK_LIST);
                assert_eq!(args, [0x4000, DISK_INFO_BYTES as u64, 0, 0, 0, 0]);
                1
            }),
            Ok(1)
        );
        for capacity in [
            0,
            1,
            DISK_INFO_BYTES - 1,
            MAX_DISK_LIST_BYTES + DISK_INFO_BYTES,
        ] {
            assert_eq!(
                disk_list_with(0x4000, capacity, |_, _| 0),
                Err(SyscallError::InvalidArgument),
                "capacity {capacity} must be rejected"
            );
        }
        assert_eq!(
            disk_info_with(2, 0x5000, |number, args| {
                assert_eq!(number, SYS_DISK_INFO);
                assert_eq!(args, [2, 0x5000, 0, 0, 0, 0]);
                0
            }),
            Ok(())
        );
        assert_eq!(
            disk_info_with(2, 0x5000, |_, _| -21),
            Err(SyscallError::DeviceBusy)
        );

        // Encode a mounted RWFS record by hand and decode it.
        let mut record = [0u8; DISK_INFO_BYTES];
        record[0..4].copy_from_slice(&1u32.to_le_bytes());
        record[4..6].copy_from_slice(&0u16.to_le_bytes());
        record[6] = 0;
        record[7] = 4;
        record[8] = 1;
        record[12..20].copy_from_slice(&2048u64.to_le_bytes());
        record[20..24].copy_from_slice(&512u32.to_le_bytes());
        record[24..28].copy_from_slice(&3u32.to_le_bytes()); // writable | flush
        record[28..32].copy_from_slice(&DISK_FS_RWFS.to_le_bytes());
        record[32..36].copy_from_slice(&DISK_STATE_MOUNTED.to_le_bytes());
        let mountpoint = b"/mnt/data";
        record[36..40].copy_from_slice(&(mountpoint.len() as u32).to_le_bytes());
        record[40..40 + mountpoint.len()].copy_from_slice(mountpoint);
        let info = DiskInfo::decode(&record).unwrap();
        assert_eq!(info.index, 1);
        assert_eq!(info.bus, 0);
        assert_eq!(info.device, 4);
        assert_eq!(info.function, 1);
        assert_eq!(info.capacity_sectors, 2048);
        assert_eq!(info.sector_size, 512);
        assert!(info.writable());
        assert!(info.flush());
        assert!(!info.boot_root());
        assert_eq!(info.fs_kind, DISK_FS_RWFS);
        assert_eq!(info.state, DISK_STATE_MOUNTED);
        assert_eq!(info.mountpoint(), Some(&mountpoint[..]));

        // Reserved and trailing bytes must be zero.
        record[9] = 1;
        assert_eq!(
            DiskInfo::decode(&record),
            Err(SyscallError::InvalidArgument)
        );
        record[9] = 0;
        record[DISK_INFO_BYTES - 1] = 1;
        assert_eq!(
            DiskInfo::decode(&record),
            Err(SyscallError::InvalidArgument)
        );
        // Mountpoint length beyond capacity is rejected.
        let mut bad = [0u8; DISK_INFO_BYTES];
        bad[36..40].copy_from_slice(&300u32.to_le_bytes());
        assert_eq!(DiskInfo::decode(&bad), Err(SyscallError::InvalidArgument));
        // Short buffers are rejected.
        assert_eq!(
            DiskInfo::decode(&record[..DISK_INFO_BYTES - 1]),
            Err(SyscallError::InvalidArgument)
        );
        // An unmounted formatted volume reports no mountpoint.
        let mut plain = [0u8; DISK_INFO_BYTES];
        plain[32..36].copy_from_slice(&DISK_STATE_FORMATTED_UNMOUNTED.to_le_bytes());
        let info = DiskInfo::decode(&plain).unwrap();
        assert_eq!(info.mountpoint(), None);
        assert_eq!(info.state, DISK_STATE_FORMATTED_UNMOUNTED);
    }
}

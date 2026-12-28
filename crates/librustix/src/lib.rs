#![no_std]

//! Rustix SDK: the application-facing userspace surface for Rustix.
//!
//! `librustix` is the Milestone 6 SDK crate. It is a separate `no_std`
//! workspace crate, independent of kernel internals, and builds on the
//! lower-level `rustix-user` syscall wrappers. It exposes only services the
//! kernel actually implements today:
//!
//! - ABI discovery and a checked process-entry helper ([`process::run_app`]);
//! - console output to descriptors 1 and 2 ([`io`], plus `print!`-style
//!   macros) with complete-write semantics;
//! - process exit, spawn-from-memory, `exec`, and child `wait`
//!   ([`process`]);
//! - identity, rename/chmod, sleep, and process listing ([`process`]),
//!   full file metadata and tree walking ([`io`]), wall/monotonic clocks
//!   and civil-calendar conversion ([`time`]), small pure helpers for the
//!   command utilities ([`parse`], [`hash`]), and large anonymous-region
//!   buffers ([`mem`]);
//! - the opt-in mmap-backed global allocator ([`UserAllocator`]).
//!
//! ## Startup contract for applications
//!
//! An application binary provides its own entry point, panic handler, and
//! (optionally) global allocator:
//!
//! ```ignore
//! #![no_std]
//! #![no_main]
//! extern crate alloc; // only when using the allocator below
//!
//! #[global_allocator]
//! static ALLOCATOR: librustix::UserAllocator = librustix::UserAllocator::new();
//!
//! #[unsafe(no_mangle)]
//! #[unsafe(naked)]
//! pub unsafe extern "C" fn _start() -> ! {
//!     // Capture entry rsp before any call clobbers the argv layout.
//!     core::arch::naked_asm!("mov rdi, rsp", "call {start}", "ud2",
//!                            start = sym app_start)
//! }
//!
//! #[no_mangle]
//! pub extern "C" fn app_start(entry_rsp: *const usize) -> ! {
//!     // SAFETY: entry_rsp is the untouched stack pointer from the stub.
//!     unsafe { librustix::process::run_app_with_args_at(entry_rsp, app_main) }
//! }
//!
//! fn app_main(args: librustix::process::InitialArgs<'_>) -> i32 {
//!     if let Some(value) = args.env("HELLO") {
//!         librustix::println!("hello from rustix: {value}");
//!     }
//!     0
//! }
//!
//! #[panic_handler]
//! fn panic(info: &core::panic::PanicInfo<'_>) -> ! {
//!     librustix::process::panic_exit(info)
//! }
//! ```
//!
//! The binary must link as a static, non-interpreted ELF64 executable whose
//! entry point is `_start`, with read/execute text and read/write data load
//! segments and no TLS or dynamic segment; see
//! `crates/rustix-hello/linker.ld` for the supported linker script and
//! `docs/development/userspace.md` for the standalone build recipe. The kernel
//! enters `_start` on a zero-filled stack of 1–16 pages with an unmapped guard
//! page, with the argv/environment layout from `docs/architecture/syscall-abi.md`
//! at the stack top and the inherited current directory as process state
//! (there is no `auxv` content yet). Filesystem-backed launch and file
//! descriptors are implemented for ABI v1.2/v1.3 against the default RWFS
//! root, and descriptor 0 reads serial terminal input nonblocking (see
//! `io::read_terminal`); file operations still require a mounted volume.

/// Re-export of the `rustix-user` version this SDK was built against.
pub const ABI_VERSION: u64 = rustix_user::ABI_VERSION;

/// Initial stack size used by the bundled sample and process smokes, in pages.
pub const DEFAULT_STACK_PAGES: usize = 2;

/// Reserved terminal-input descriptor (serial console, nonblocking reads).
pub const STDIN: u64 = 0;

/// Size-class global allocator backed by anonymous mappings.
///
/// Applications opt in with `#[global_allocator]`; see the crate-level startup
/// contract. Requests are limited to 2048 bytes with alignment no greater than
/// 2048, and mapped pages are retained until process teardown.
pub use rustix_user::UserAllocator;

/// Application-facing syscall error.
///
/// Every variant maps to one stable v1 ABI error number; see
/// `docs/architecture/syscall-abi.md`. File, path, and permission
/// failures have dedicated variants since the ABI v1.2 filesystem calls.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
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
    Unknown(i64),
    /// Local-only sentinel: a never-returning operation (exec, power)
    /// returned success, violating the kernel ABI contract.
    ExecReturned,
}

/// Copy a user path into a NUL-terminated stack buffer for the path syscalls.
/// Paths must be non-empty, at most 255 bytes, and contain no interior NUL;
/// no normalization happens here (the kernel resolves `.`/`..`/cwd later).
fn path_buffer(path: &str) -> Result<([u8; rustix_user::MAX_PATH_BYTES + 1], usize), Error> {
    let bytes = path.as_bytes();
    if bytes.is_empty() || bytes.len() > rustix_user::MAX_PATH_BYTES || bytes.contains(&0) {
        return Err(Error::InvalidArgument);
    }
    let mut buffer = [0u8; rustix_user::MAX_PATH_BYTES + 1];
    buffer[..bytes.len()].copy_from_slice(bytes);
    Ok((buffer, bytes.len()))
}

/// View a NUL-terminated slice produced by [`path_buffer`] as a `CStr`.
fn cstr(bytes: &[u8]) -> Result<&core::ffi::CStr, Error> {
    core::ffi::CStr::from_bytes_with_nul(bytes).map_err(|_| Error::InvalidArgument)
}

impl From<rustix_user::SyscallError> for Error {
    fn from(error: rustix_user::SyscallError) -> Self {
        match error {
            rustix_user::SyscallError::InvalidArgument => Error::InvalidArgument,
            rustix_user::SyscallError::BadFileDescriptor => Error::BadFileDescriptor,
            rustix_user::SyscallError::Fault => Error::Fault,
            rustix_user::SyscallError::OutOfMemory => Error::OutOfMemory,
            rustix_user::SyscallError::NoChild => Error::NoChild,
            rustix_user::SyscallError::Interrupted => Error::Interrupted,
            rustix_user::SyscallError::Io => Error::Io,
            rustix_user::SyscallError::NoSys => Error::NoSys,
            rustix_user::SyscallError::TooBig => Error::TooBig,
            rustix_user::SyscallError::Overflow => Error::Overflow,
            rustix_user::SyscallError::NotSupported => Error::NotSupported,
            rustix_user::SyscallError::TooManyOpenFiles => Error::TooManyOpenFiles,
            rustix_user::SyscallError::NoSuchFileOrDirectory => Error::NoSuchFileOrDirectory,
            rustix_user::SyscallError::IsDirectory => Error::IsDirectory,
            rustix_user::SyscallError::PermissionDenied => Error::PermissionDenied,
            rustix_user::SyscallError::NoSpace => Error::NoSpace,
            rustix_user::SyscallError::NotDirectory => Error::NotDirectory,
            rustix_user::SyscallError::AlreadyExists => Error::AlreadyExists,
            rustix_user::SyscallError::WouldBlock => Error::WouldBlock,
            rustix_user::SyscallError::BrokenPipe => Error::BrokenPipe,
            rustix_user::SyscallError::DeviceBusy => Error::DeviceBusy,
            rustix_user::SyscallError::NotFormatted => Error::NotFormatted,
            rustix_user::SyscallError::ResultOutOfRange => Error::Unknown(-1),
            rustix_user::SyscallError::Unknown(code) => Error::Unknown(code),
            rustix_user::SyscallError::ExecReturned => Error::ExecReturned,
        }
    }
}

impl core::fmt::Display for Error {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter.write_str(match self {
            Error::InvalidArgument => "invalid argument",
            Error::BadFileDescriptor => "bad file descriptor",
            Error::Fault => "fault",
            Error::OutOfMemory => "out of memory",
            Error::NoChild => "no child process",
            Error::Interrupted => "interrupted",
            Error::Io => "I/O error",
            Error::NoSys => "function not implemented",
            Error::TooBig => "argument list too long",
            Error::Overflow => "overflow",
            Error::NotSupported => "not supported",
            Error::TooManyOpenFiles => "too many open files",
            Error::NoSuchFileOrDirectory => "no such file or directory",
            Error::IsDirectory => "is a directory",
            Error::PermissionDenied => "permission denied",
            Error::NoSpace => "no space left on device",
            Error::NotDirectory => "not a directory",
            Error::AlreadyExists => "file already exists",
            Error::WouldBlock => "operation would block",
            Error::BrokenPipe => "broken pipe",
            Error::DeviceBusy => "device busy",
            Error::NotFormatted => "filesystem not found",
            Error::Unknown(_) => "unknown syscall error",
            Error::ExecReturned => "operation returned unexpectedly",
        })
    }
}

/// Query the kernel ABI version (syscall 0).
pub fn abi_version() -> Result<u64, Error> {
    rustix_user::abi_version().map_err(Error::from)
}

/// Console output to descriptors 1 (stdout) and 2 (stderr), nonblocking
/// terminal input on descriptor 0, and file open/read/write on the default
/// RWFS root. Formatting is allocation-free.
pub mod io {
    use super::Error;
    use core::fmt::Write as _;

    /// Write all of `bytes` to stdout (descriptor 1), retrying short writes.
    pub fn write_stdout(bytes: &[u8]) -> Result<(), Error> {
        rustix_user::write_all(rustix_user::STDOUT, bytes).map_err(Error::from)
    }

    /// Write all of `bytes` to stdout, yielding and retrying when a pipe is
    /// full. Successful partial writes advance the remaining slice so retries
    /// never duplicate bytes.
    pub fn write_stdout_retry(bytes: &[u8]) -> Result<(), Error> {
        write_stdout_retry_with(
            bytes,
            |chunk| rustix_user::write(rustix_user::STDOUT, chunk),
            || super::process::sleep_nanos(10_000_000),
        )
    }

    fn write_stdout_retry_with(
        mut bytes: &[u8],
        mut write: impl FnMut(&[u8]) -> Result<usize, rustix_user::SyscallError>,
        mut wait: impl FnMut() -> Result<(), Error>,
    ) -> Result<(), Error> {
        while !bytes.is_empty() {
            let chunk_len = bytes.len().min(rustix_user::MAX_WRITE_BYTES);
            let chunk = &bytes[..chunk_len];
            match write(chunk) {
                Ok(0) => return Err(Error::Io),
                Ok(written) if written <= chunk.len() => bytes = &bytes[written..],
                Ok(_) => return Err(Error::Unknown(-1)),
                Err(rustix_user::SyscallError::WouldBlock) => wait()?,
                Err(error) => return Err(Error::from(error)),
            }
        }
        Ok(())
    }

    /// Read descriptor 0 without blocking; see [`read_terminal`] for the
    /// input contract.
    #[doc(hidden)]
    pub fn read_stdin(buffer: &mut [u8]) -> Result<usize, Error> {
        rustix_user::read(super::STDIN, buffer).map_err(Error::from)
    }

    /// Read from standard input (descriptor 0) without blocking. For terminal
    /// input, `0` means no bytes are currently queued; for a pipe, `0` means
    /// EOF. Pipe reads may return [`Error::WouldBlock`] while a writer remains
    /// but the buffer is empty.
    pub fn read_terminal(buffer: &mut [u8]) -> Result<usize, Error> {
        read_stdin(buffer)
    }

    /// Consume one queued terminal `^C` byte if present (syscall 49),
    /// returning whether one was taken. Other queued terminal input is
    /// untouched, so a foreground child's stdin is not stolen — this is
    /// the foreground shell's Ctrl+C poll (see the shell).
    pub fn terminal_ctrl_c_pending() -> Result<bool, Error> {
        rustix_user::terminal_ctrl_c_pending().map_err(Error::from)
    }

    /// Create a nonblocking kernel pipe (syscall 33) as `(read, write)`
    /// files. Reads return buffered bytes, `0` only at EOF (every write
    /// end closed), and [`Error::WouldBlock`] while writers remain but
    /// the ring is empty. Writes accept what fits, returning
    /// [`Error::WouldBlock`] when full and [`Error::BrokenPipe`] once no
    /// read ends remain.
    pub fn pipe() -> Result<(File, File), Error> {
        let (read_fd, write_fd) = rustix_user::pipe().map_err(Error::from)?;
        Ok((
            File::from_descriptor(read_fd),
            File::from_descriptor(write_fd),
        ))
    }

    /// Block until one terminal byte is available and return it. Spins on
    /// the nonblocking descriptor (user tasks are not preempted while
    /// spinning in syscalls, so callers must be sure input will arrive —
    /// interactive prompts are the intended use).
    pub fn read_terminal_byte_blocking() -> u8 {
        let mut byte = [0u8; 1];
        loop {
            match read_stdin(&mut byte) {
                Ok(1) => return byte[0],
                _ => core::hint::spin_loop(),
            }
        }
    }

    /// Read one terminal line into `buffer` (without the newline), handling
    /// backspace/delete. With `echo`, typed bytes echo and backspace emits
    /// the erase sequence; password prompts pass `echo: false`. Bytes past
    /// capacity are dropped. Returns the stored length.
    pub fn read_terminal_line(buffer: &mut [u8], echo: bool) -> usize {
        let mut len = 0usize;
        loop {
            match read_terminal_byte_blocking() {
                b'\n' | b'\r' => {
                    if echo {
                        let _ = write_stdout(b"\n");
                    }
                    return len;
                }
                0x7f | 0x08 => {
                    if len > 0 {
                        len -= 1;
                        if echo {
                            let _ = write_stdout(b"\x08 \x08");
                        }
                    }
                }
                byte => {
                    if len < buffer.len() {
                        buffer[len] = byte;
                        len += 1;
                        if echo {
                            let _ = write_stdout(&[byte]);
                        }
                    }
                }
            }
        }
    }

    /// Final path component (after the last `/`), or the whole path.
    pub fn basename(path: &str) -> &str {
        path.rsplit('/').next().unwrap_or(path)
    }

    /// Write `text` to stdout with control characters replaced by `.`
    /// (terminal-injection defence for untrusted names; tab is preserved,
    /// matching the previous per-app helpers).
    pub fn write_sanitized_stdout(text: &str) -> Result<(), Error> {
        for ch in text.chars() {
            if ch.is_control() && ch != '\t' {
                write_stdout(b".")?;
            } else {
                let mut buf = [0u8; 4];
                write_stdout(ch.encode_utf8(&mut buf).as_bytes())?;
            }
        }
        Ok(())
    }

    /// Join `dir` and `name` with a single `/` into `buffer`.
    pub fn join_path_into<'a>(dir: &str, name: &str, buffer: &'a mut [u8]) -> Option<&'a str> {
        let bytes = buffer;
        let slash = usize::from(!dir.is_empty() && !dir.ends_with('/'));
        if dir.len() + slash + name.len() > bytes.len() {
            return None;
        }
        bytes[..dir.len()].copy_from_slice(dir.as_bytes());
        if slash == 1 {
            bytes[dir.len()] = b'/';
        }
        bytes[dir.len() + slash..dir.len() + slash + name.len()].copy_from_slice(name.as_bytes());
        core::str::from_utf8(&bytes[..dir.len() + slash + name.len()]).ok()
    }

    /// Options for [`copy_file`].
    #[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
    pub struct CopyOptions {
        /// Refuse to replace an existing destination file.
        pub refuse_existing: bool,
    }

    /// Copy a regular file, streaming in 1024-byte chunks. If `dest` is an
    /// existing directory, the file lands inside it under its basename.
    pub fn copy_file(source: &str, dest: &str, options: CopyOptions) -> Result<(), Error> {
        if stat(source)?.is_directory {
            return Err(Error::IsDirectory);
        }
        let mut joined = [0u8; 512];
        let effective: &str = match stat(dest) {
            Ok(metadata) if metadata.is_directory => {
                join_path_into(dest, basename(source), &mut joined).ok_or(Error::InvalidArgument)?
            }
            _ => dest,
        };
        if effective == source {
            return Err(Error::InvalidArgument);
        }
        if options.refuse_existing && stat(effective).is_ok() {
            return Err(Error::AlreadyExists);
        }
        let input = open(source, OpenOptions::new())?;
        let output = open(
            effective,
            OpenOptions::new()
                .writable(true)
                .create(true)
                .truncate(true),
        )?;
        let result = (|| {
            let mut chunk = [0u8; 1024];
            loop {
                let read = input.read(&mut chunk)?;
                if read == 0 {
                    return Ok(());
                }
                output.write_all(&chunk[..read])?;
            }
        })();
        let _ = input.close();
        let _ = output.close();
        result
    }

    /// Stream the file at `path` to stdout in 1024-byte chunks.
    pub fn copy_to_stdout(path: &str) -> Result<(), Error> {
        let input = open(path, OpenOptions::new())?;
        let result = (|| {
            let mut chunk = [0u8; 1024];
            loop {
                let read = input.read(&mut chunk)?;
                if read == 0 {
                    return Ok(());
                }
                write_stdout_retry(&chunk[..read])?;
            }
        })();
        let _ = input.close();
        result
    }

    /// Write all of `bytes` to stderr (descriptor 2), retrying short writes.
    pub fn write_stderr(bytes: &[u8]) -> Result<(), Error> {
        rustix_user::write_all(rustix_user::STDERR, bytes).map_err(Error::from)
    }

    /// Format directly to stdout without allocating.
    pub fn print_to_stdout(arguments: core::fmt::Arguments<'_>) -> Result<(), Error> {
        fmt_to(arguments, write_stdout)
    }

    /// Format directly to stderr without allocating.
    pub fn print_to_stderr(arguments: core::fmt::Arguments<'_>) -> Result<(), Error> {
        fmt_to(arguments, write_stderr)
    }

    /// Options for [`open`], mirroring the ABI v1.2 `open` flags. The default
    /// is read-only; `truncate` and `append` require `writable`, and
    /// `append` cannot combine with `truncate`.
    #[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
    pub struct OpenOptions {
        writable: bool,
        create: bool,
        truncate: bool,
        append: bool,
    }

    impl OpenOptions {
        pub const fn new() -> Self {
            Self {
                writable: false,
                create: false,
                truncate: false,
                append: false,
            }
        }

        pub const fn writable(mut self, value: bool) -> Self {
            self.writable = value;
            self
        }

        pub const fn create(mut self, value: bool) -> Self {
            self.create = value;
            self
        }

        pub const fn truncate(mut self, value: bool) -> Self {
            self.truncate = value;
            self
        }

        pub const fn append(mut self, value: bool) -> Self {
            self.append = value;
            self
        }

        pub(crate) fn flags(self) -> u64 {
            (self.writable as u64 * rustix_user::OPEN_FLAG_WRITE)
                | (self.create as u64 * rustix_user::OPEN_FLAG_CREATE)
                | (self.truncate as u64 * rustix_user::OPEN_FLAG_TRUNCATE)
                | (self.append as u64 * rustix_user::OPEN_FLAG_APPEND)
        }

        pub(crate) fn validate(self) -> Result<(), Error> {
            if self.truncate && !self.writable {
                return Err(Error::InvalidArgument);
            }
            if self.append && (!self.writable || self.truncate) {
                return Err(Error::InvalidArgument);
            }
            Ok(())
        }
    }

    /// An open file descriptor. The kernel-side description (offset, mode)
    /// is shared with duplicated/inherited handles; closing one handle in
    /// `close` drops only this process's reference.
    pub struct File {
        descriptor: u64,
    }

    impl File {
        /// Wrap a raw descriptor obtained from a creating syscall (`pipe`).
        pub(crate) const fn from_descriptor(descriptor: u64) -> Self {
            Self { descriptor }
        }

        /// The raw descriptor number (for `dup` through `rustix-user` or the
        /// process module's inheritance rules).
        pub const fn descriptor(&self) -> u64 {
            self.descriptor
        }

        /// Read up to `buffer.len()` bytes at the shared offset; a short
        /// read is valid and `0` means EOF.
        pub fn read(&self, buffer: &mut [u8]) -> Result<usize, Error> {
            rustix_user::read(self.descriptor, buffer).map_err(Error::from)
        }

        /// Write all of `bytes` at the shared offset, retrying short writes.
        pub fn write_all(&self, bytes: &[u8]) -> Result<(), Error> {
            rustix_user::write_all(self.descriptor, bytes).map_err(Error::from)
        }

        /// Close this handle, consuming it. Process exit closes any handles
        /// left open, so dropping without `close` leaks nothing past exit.
        pub fn close(self) -> Result<(), Error> {
            rustix_user::close(self.descriptor).map_err(Error::from)
        }

        /// Duplicate this handle (syscall 7): the new handle shares the
        /// same kernel-side description (offset and mode).
        pub fn dup(&self) -> Result<File, Error> {
            rustix_user::dup(self.descriptor)
                .map(File::from_descriptor)
                .map_err(Error::from)
        }

        /// Move the shared offset (syscall 31), returning the new position.
        pub fn seek(&self, from: SeekFrom) -> Result<u64, Error> {
            let (offset, whence) = match from {
                SeekFrom::Start(offset) => (offset as i64, rustix_user::SEEK_SET),
                SeekFrom::Current(offset) => (offset, rustix_user::SEEK_CUR),
                SeekFrom::End(offset) => (offset, rustix_user::SEEK_END),
            };
            rustix_user::seek(self.descriptor, offset, whence).map_err(Error::from)
        }
    }

    /// Origin for [`File::seek`].
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub enum SeekFrom {
        Start(u64),
        Current(i64),
        End(i64),
    }

    /// Metadata returned by [`stat`]. (Named `FileMetadata` here vs the
    /// wire `FileStat` in `rustix-user` to keep SDK/wire types distinct.)
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub struct FileMetadata {
        pub size: u64,
        pub is_directory: bool,
    }

    /// One parsed directory record from [`list_directory`].
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub struct DirectoryEntry<'a> {
        pub name: &'a str,
        pub is_directory: bool,
        pub size: u64,
    }

    fn c_path(buffer: &[u8]) -> Result<&core::ffi::CStr, Error> {
        core::ffi::CStr::from_bytes_with_nul(buffer).map_err(|_| Error::InvalidArgument)
    }

    /// Remove a regular file (syscall 27).
    pub fn unlink(path: &str) -> Result<(), Error> {
        let (buffer, len) = super::path_buffer(path)?;
        rustix_user::unlink(c_path(&buffer[..len + 1])?).map_err(Error::from)
    }

    /// Remove an empty directory (syscall 28).
    pub fn rmdir(path: &str) -> Result<(), Error> {
        let (buffer, len) = super::path_buffer(path)?;
        rustix_user::rmdir(c_path(&buffer[..len + 1])?).map_err(Error::from)
    }

    /// Full metadata from [`metadata`] (syscall 41, ABI 1.10): everything
    /// [`stat`] reports plus the persisted mode and owner identity.
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub struct Metadata {
        pub size: u64,
        pub mode: u16,
        pub is_directory: bool,
        pub owner_uid: u32,
        pub owner_gid: u32,
    }

    /// Fetch full metadata for a path (syscall 41).
    pub fn metadata(path: &str) -> Result<Metadata, Error> {
        let (buffer, len) = super::path_buffer(path)?;
        let mut raw = rustix_user::FileMetadataFull::default();
        rustix_user::metadata(super::cstr(&buffer[..len + 1])?, &mut raw)?;
        Ok(Metadata {
            size: raw.size,
            mode: raw.mode,
            is_directory: raw.is_directory,
            owner_uid: raw.owner_uid,
            owner_gid: raw.owner_gid,
        })
    }

    /// Stat a path (syscall 30).
    pub fn stat(path: &str) -> Result<FileMetadata, Error> {
        let (buffer, len) = super::path_buffer(path)?;
        let mut raw = rustix_user::FileStat::default();
        rustix_user::stat(c_path(&buffer[..len + 1])?, &mut raw)?;
        Ok(FileMetadata {
            size: raw.size,
            is_directory: raw.is_directory,
        })
    }

    /// List a directory (syscall 29) into caller-provided storage.
    /// Returns `(count, truncated)`: the number of entries written into
    /// `entries` (borrowed from `buffer`), and whether more records
    /// existed than fit. A too-small `buffer` yields a truncated prefix
    /// per the ABI contract.
    pub fn list_directory<'a>(
        path: &str,
        buffer: &'a mut [u8],
        entries: &mut [DirectoryEntry<'a>],
    ) -> Result<(usize, bool), Error> {
        list_directory_from(path, buffer, entries, 0)
    }

    /// List a directory starting at record `offset_records` (syscall 45,
    /// ABI 1.10), paging past the first bufferful: same return contract
    /// as [`list_directory`], with `truncated` reporting whether the
    /// returned page filled `entries`/`buffer` completely.
    pub fn list_directory_from<'a>(
        path: &str,
        buffer: &'a mut [u8],
        entries: &mut [DirectoryEntry<'a>],
        offset_records: u64,
    ) -> Result<(usize, bool), Error> {
        let (path_buffer, path_len) = super::path_buffer(path)?;
        let count = rustix_user::list_directory_from(
            c_path(&path_buffer[..path_len + 1])?,
            buffer,
            offset_records,
        )?;
        parse_directory_records(
            &buffer[..count * rustix_user::DIRECTORY_RECORD_BYTES],
            entries,
        )
    }

    /// Maximum directory depth [`walk_tree`] descends.
    pub const WALK_MAX_DEPTH: usize = 16;

    /// One owned directory entry copied out of a listing page.
    struct WalkEntry {
        name: [u8; 32],
        name_len: usize,
        is_directory: bool,
        size: u64,
    }

    #[derive(Clone, Copy)]
    struct WalkFrame {
        path: [u8; 256],
        len: usize,
        next_record: u64,
    }

    /// Depth-first walk of the tree at `root` (inclusive): `visit` runs
    /// for the root first, then for every entry below it in directory
    /// order, with `(path, is_directory, size)`. Directories are entered
    /// between their parent's entry visit and the parent's next sibling.
    ///
    /// Bounded: at most [`WALK_MAX_DEPTH`] nested directories (deeper
    /// trees fail with [`Error::TooBig`]), paths fit the 255-byte kernel
    /// path limit, and each directory is paged through the caller buffer
    /// one record at a time (re-listing after each descent, which the
    /// cooperative runtime keeps consistent). The first visitor error
    /// stops the walk and is returned. `buffer` is caller scratch of at
    /// least one 48-byte record.
    pub fn walk_tree(
        root: &str,
        buffer: &mut [u8],
        visit: &mut dyn FnMut(&str, bool, u64) -> Result<(), Error>,
    ) -> Result<(), Error> {
        if buffer.len() < rustix_user::DIRECTORY_RECORD_BYTES {
            return Err(Error::InvalidArgument);
        }
        let root_metadata = stat(root)?;
        visit(root, root_metadata.is_directory, root_metadata.size)?;
        if !root_metadata.is_directory {
            return Ok(());
        }
        let mut stack = [WalkFrame {
            path: [0; 256],
            len: 0,
            next_record: 0,
        }; WALK_MAX_DEPTH];
        let mut depth = 0usize;
        push_walk_frame(&mut stack, &mut depth, root)?;
        let mut child_path = [0u8; 256];
        while depth > 0 {
            let parent_len = stack[depth - 1].len;
            let parent = core::str::from_utf8(&stack[depth - 1].path[..parent_len])
                .map_err(|_| Error::InvalidArgument)?;
            let offset = stack[depth - 1].next_record;
            // The helper returns owned copies, so its `entries`/`buffer`
            // borrows end at the call: descending and re-listing can then
            // reuse both scratch buffers.
            enum Next {
                Pop,
                Entry(WalkEntry),
            }
            let next = match next_walk_entry(parent, buffer, offset)? {
                None => Next::Pop,
                Some(entry) => Next::Entry(entry),
            };
            match next {
                Next::Pop => {
                    depth -= 1;
                }
                Next::Entry(entry) => {
                    let name = entry.name;
                    let name_len = entry.name_len;
                    let is_directory = entry.is_directory;
                    let size = entry.size;
                    stack[depth - 1].next_record += 1;
                    let parent = core::str::from_utf8(&stack[depth - 1].path[..parent_len])
                        .map_err(|_| Error::InvalidArgument)?;
                    let child_name = core::str::from_utf8(&name[..name_len])
                        .map_err(|_| Error::InvalidArgument)?;
                    let child =
                        join_path_into(parent, child_name, &mut child_path).ok_or(Error::TooBig)?;
                    visit(child, is_directory, size)?;
                    if is_directory {
                        // Copy the child path into its own frame before the
                        // next listing overwrites the shared scratch buffer.
                        let child_len = child.len();
                        let mut frame_path = [0u8; 256];
                        frame_path[..child_len].copy_from_slice(child.as_bytes());
                        push_walk_frame_bytes(&mut stack, &mut depth, &frame_path, child_len)?;
                    }
                }
            }
        }
        Ok(())
    }

    /// List one page at `offset` and copy out its first entry, or `None`
    /// when the directory is exhausted at that offset. The parsed-entry
    /// scratch lives only for the call, so the returned name bytes are
    /// fully owned.
    fn next_walk_entry(
        parent: &str,
        buffer: &mut [u8],
        offset: u64,
    ) -> Result<Option<WalkEntry>, Error> {
        let mut entries = [DirectoryEntry {
            name: "",
            is_directory: false,
            size: 0,
        }; 16];
        let (count, _truncated) = list_directory_from(parent, buffer, &mut entries, offset)?;
        if count == 0 {
            return Ok(None);
        }
        let entry = entries[0];
        let mut name = [0u8; 32];
        name[..entry.name.len()].copy_from_slice(entry.name.as_bytes());
        Ok(Some(WalkEntry {
            name,
            name_len: entry.name.len(),
            is_directory: entry.is_directory,
            size: entry.size,
        }))
    }

    fn push_walk_frame(
        stack: &mut [WalkFrame; WALK_MAX_DEPTH],
        depth: &mut usize,
        path: &str,
    ) -> Result<(), Error> {
        if path.len() > 256 {
            return Err(Error::TooBig);
        }
        let mut frame_path = [0u8; 256];
        frame_path[..path.len()].copy_from_slice(path.as_bytes());
        push_walk_frame_bytes(stack, depth, &frame_path, path.len())
    }

    fn push_walk_frame_bytes(
        stack: &mut [WalkFrame; WALK_MAX_DEPTH],
        depth: &mut usize,
        path: &[u8; 256],
        len: usize,
    ) -> Result<(), Error> {
        if *depth >= WALK_MAX_DEPTH {
            return Err(Error::TooBig);
        }
        stack[*depth] = WalkFrame {
            path: *path,
            len,
            next_record: 0,
        };
        *depth += 1;
        Ok(())
    }

    fn parse_directory_records<'a>(
        bytes: &'a [u8],
        entries: &mut [DirectoryEntry<'a>],
    ) -> Result<(usize, bool), Error> {
        if !bytes
            .len()
            .is_multiple_of(rustix_user::DIRECTORY_RECORD_BYTES)
        {
            return Err(Error::InvalidArgument);
        }
        let mut count = 0usize;
        for record in bytes
            .as_chunks::<{ rustix_user::DIRECTORY_RECORD_BYTES }>()
            .0
        {
            if count >= entries.len() {
                return Ok((count, true));
            }
            let name_bytes = &record[..32];
            let name_len = name_bytes.iter().position(|byte| *byte == 0).unwrap_or(32);
            let name = core::str::from_utf8(&name_bytes[..name_len])
                .map_err(|_| Error::InvalidArgument)?;
            let is_directory = match record[32] {
                1 => false,
                2 => true,
                _ => return Err(Error::InvalidArgument),
            };
            let size = u64::from_le_bytes(record[40..48].try_into().unwrap());
            entries[count] = DirectoryEntry {
                name,
                is_directory,
                size,
            };
            count += 1;
        }
        Ok((count, false))
    }

    /// Open the file at `path` (syscall 12). The path is copied into a
    /// bounded stack buffer and presented NUL-terminated; relative paths
    /// resolve against the process current directory in the kernel.
    ///
    /// Without a mounted persistent volume the kernel returns `-ENOTSUP`,
    /// surfacing here as [`Error::NotSupported`].
    pub fn open(path: &str, options: OpenOptions) -> Result<File, Error> {
        options.validate()?;
        let (buffer, len) = super::path_buffer(path)?;
        let c_path = core::ffi::CStr::from_bytes_with_nul(&buffer[..len + 1])
            .map_err(|_| Error::InvalidArgument)?;
        let descriptor = rustix_user::open(c_path, options.flags())?;
        Ok(File { descriptor })
    }

    fn fmt_to<W>(arguments: core::fmt::Arguments<'_>, mut write: W) -> Result<(), Error>
    where
        W: FnMut(&[u8]) -> Result<(), Error>,
    {
        struct FmtDest<'a, W> {
            write: &'a mut W,
            error: Option<Error>,
        }

        impl<W> core::fmt::Write for FmtDest<'_, W>
        where
            W: FnMut(&[u8]) -> Result<(), Error>,
        {
            fn write_str(&mut self, text: &str) -> core::fmt::Result {
                match (self.write)(text.as_bytes()) {
                    Ok(()) => Ok(()),
                    Err(error) => {
                        self.error = Some(error);
                        Err(core::fmt::Error)
                    }
                }
            }
        }

        let mut destination = FmtDest {
            write: &mut write,
            error: None,
        };
        match destination.write_fmt(arguments) {
            Ok(()) => Ok(()),
            Err(_) => Err(destination.error.unwrap_or(Error::Io)),
        }
    }

    #[cfg(test)]
    mod tests {
        use super::{fmt_to, parse_directory_records, write_stdout_retry_with, DirectoryEntry};
        extern crate alloc;

        use crate::Error;
        use alloc::vec::Vec;
        use rustix_user::{SyscallError, MAX_WRITE_BYTES};

        #[test]
        fn retrying_stdout_chunks_large_input_and_handles_short_writes() {
            let input: Vec<u8> = (0..MAX_WRITE_BYTES as usize * 2 + 13)
                .map(|index| (index % 251) as u8)
                .collect();
            let mut output = Vec::new();
            let mut offered_lengths = Vec::new();
            let result = write_stdout_retry_with(
                &input,
                |chunk| {
                    offered_lengths.push(chunk.len());
                    let written = chunk.len().min(1500);
                    output.extend_from_slice(&chunk[..written]);
                    Ok::<usize, SyscallError>(written)
                },
                || Ok(()),
            );
            assert_eq!(result, Ok(()));
            assert_eq!(output, input);
            assert!(offered_lengths.len() > 3);
            assert!(offered_lengths
                .iter()
                .all(|&length| length <= MAX_WRITE_BYTES as usize));
            assert_eq!(offered_lengths[0], MAX_WRITE_BYTES as usize);
        }

        #[test]
        fn formatting_preserves_the_first_write_error() {
            let result = fmt_to(format_args!("value={}", 42), |_| Err(Error::Fault));
            assert_eq!(result, Err(Error::Fault));
        }

        #[test]
        fn formatting_is_allocation_free_and_complete() {
            let mut output = [0u8; 9];
            let mut length = 0usize;
            let result = fmt_to(format_args!("value={}", 42), |bytes| {
                output[length..length + bytes.len()].copy_from_slice(bytes);
                length += bytes.len();
                Ok(())
            });
            assert_eq!(result, Ok(()));
            assert_eq!(&output[..length], b"value=42");
        }

        #[test]
        fn directory_records_parse_names_kinds_and_sizes() {
            let mut records = [0u8; 96];
            records[..4].copy_from_slice(b"docs");
            records[32] = 2;
            records[40..48].copy_from_slice(&0u64.to_le_bytes());
            records[48..53].copy_from_slice(b"a.txt");
            records[48 + 32] = 1;
            records[48 + 40..48 + 48].copy_from_slice(&123u64.to_le_bytes());
            let mut entries = [DirectoryEntry {
                name: "",
                is_directory: false,
                size: 0,
            }; 4];
            let (count, truncated) = parse_directory_records(&records, &mut entries).unwrap();
            assert_eq!(count, 2);
            assert!(!truncated);
            assert_eq!(entries[0].name, "docs");
            assert!(entries[0].is_directory);
            assert_eq!(entries[1].name, "a.txt");
            assert!(!entries[1].is_directory);
            assert_eq!(entries[1].size, 123);
            assert!(parse_directory_records(&records[..47], &mut entries).is_err());
            let mut bad = records;
            bad[32] = 9;
            assert!(parse_directory_records(&bad, &mut entries).is_err());
            // A full output slice reports truncation on further records.
            let (count, truncated) = parse_directory_records(&records, &mut entries[..1]).unwrap();
            assert_eq!((count, truncated), (1, true));
        }
    }
}

/// Write formatted text to stdout; panics if the write fails.
///
/// The panic is reported through the application's panic handler, so redirect
/// failures become process exit status 127 rather than silent truncation.
#[macro_export]
macro_rules! print {
    ($($arg:tt)*) => {
        $crate::io::print_to_stdout(format_args!($($arg)*))
            .expect("librustix: failed to write to stdout")
    };
}

/// Write formatted text and a newline to stdout; panics if a write fails.
#[macro_export]
macro_rules! println {
    () => {
        $crate::io::write_stdout(b"\n").expect("librustix: failed to write to stdout")
    };
    ($($arg:tt)*) => {
        $crate::io::print_to_stdout(format_args!("{}\n", format_args!($($arg)*)))
            .expect("librustix: failed to write to stdout")
    };
}

/// Write formatted text to stderr; panics if the write fails.
#[macro_export]
macro_rules! eprint {
    ($($arg:tt)*) => {
        $crate::io::print_to_stderr(format_args!($($arg)*))
            .expect("librustix: failed to write to stderr")
    };
}

/// Write formatted text and a newline to stderr; panics if a write fails.
#[macro_export]
macro_rules! eprintln {
    () => {
        $crate::io::write_stderr(b"\n").expect("librustix: failed to write to stderr")
    };
    ($($arg:tt)*) => {
        $crate::io::print_to_stderr(format_args!("{}\n", format_args!($($arg)*)))
            .expect("librustix: failed to write to stderr")
    };
}

/// Define a standalone app's `_start` naked stub and named entry wrapper.
///
/// The app defines `fn app_main(args: InitialArgs<'_>) -> i32` and invokes
/// `librustix::app_entry!(rustix_<name>_start);`. The `#[panic_handler]`
/// stays per-crate (one per executable, as Rust requires).
#[macro_export]
macro_rules! app_entry {
    ($start:ident) => {
        #[unsafe(no_mangle)]
        #[unsafe(naked)]
        pub unsafe extern "C" fn _start() -> ! {
            core::arch::naked_asm!("mov rdi, rsp", "call {entry}", "ud2", entry = sym $start)
        }

        #[unsafe(no_mangle)]
        pub extern "C" fn $start(entry_rsp: *const usize) -> ! {
            // SAFETY: entry_rsp is the untouched stack pointer from the naked stub.
            unsafe { $crate::process::run_app_with_args_at(entry_rsp, app_main) }
        }
    };
}

/// Process entry, exit, and child-process operations backed by implemented
/// kernel services.
pub mod process {
    use super::{Error, ABI_VERSION};

    /// A process identifier assigned by the kernel. Zero is never a user PID.
    #[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
    pub struct ProcessId(u64);

    impl ProcessId {
        /// Wildcard child selector for `wait` (pid 0 = any child).
        pub const ANY: Self = Self(0);

        pub const fn from_raw(value: u64) -> Self {
            Self(value)
        }

        pub const fn as_u64(self) -> u64 {
            self.0
        }
    }

    /// Exit the current process with `status`. This function never returns.
    pub fn exit(status: i32) -> ! {
        rustix_user::exit(status)
    }

    /// Run `main` with the kernel-provided argv/environment slices.
    ///
    /// Processes launched without argv (the legacy spawn calls) parse as
    /// empty slices; see `docs/architecture/syscall-abi.md` for the layout.
    ///
    /// # Safety
    /// `entry_rsp` must be the stack pointer captured as the first action
    /// in `_start`, before any function call (for example with
    /// `mov {}, rsp` inline assembly), so it still points at the kernel
    /// argv layout rather than at a return address.
    pub unsafe fn run_app_with_args_at(
        entry_rsp: *const usize,
        main: fn(InitialArgs<'_>) -> i32,
    ) -> ! {
        check_abi_or_exit();
        // Caller guarantees entry_rsp is the unclobbered entry stack.
        let args = parse_initial_args(entry_rsp);
        exit(main(args))
    }

    fn check_abi_or_exit() {
        match super::abi_version() {
            Ok(version) if version == ABI_VERSION => {}
            _ => exit(126),
        }
    }

    /// Parsed initial-stack arguments. Arrays are fixed-capacity by value;
    /// access them through the slice accessors.
    #[derive(Clone, Copy, Debug)]
    pub struct InitialArgs<'a> {
        argv: [core::mem::MaybeUninit<&'a str>; rustix_user::MAX_INITIAL_ARGS],
        argc: usize,
        envp: [core::mem::MaybeUninit<&'a str>; rustix_user::MAX_INITIAL_ARGS],
        envc: usize,
    }

    impl<'a> InitialArgs<'a> {
        pub fn argv(&self) -> &[&'a str] {
            // SAFETY: parse_initial_args initializes exactly the `argc` prefix
            // before constructing this value; the fields are private, so that
            // invariant holds for every safe caller.
            unsafe { core::slice::from_raw_parts(self.argv.as_ptr().cast(), self.argc) }
        }

        pub fn envp(&self) -> &[&'a str] {
            // SAFETY: parse_initial_args initializes exactly the `envc` prefix
            // before constructing this value; the fields are private, so that
            // invariant holds for every safe caller.
            unsafe { core::slice::from_raw_parts(self.envp.as_ptr().cast(), self.envc) }
        }

        /// Command operands: argv without the program name.
        pub fn operands(&self) -> &[&'a str] {
            if self.argc > 1 {
                &self.argv()[1..]
            } else {
                &[]
            }
        }

        /// Value of the first `KEY=value` environment entry, if present.
        pub fn env(&self, key: &str) -> Option<&'a str> {
            self.envp().iter().find_map(|entry| {
                entry
                    .strip_prefix(key)
                    .and_then(|rest| rest.strip_prefix('='))
            })
        }
    }

    fn parse_initial_args<'a>(entry_rsp: *const usize) -> InitialArgs<'a> {
        let (argc, argv_ptr, envp_ptr) = unsafe { rustix_user::initial_stack_args_at(entry_rsp) };
        let argc = argc.min(rustix_user::MAX_INITIAL_ARGS);
        let mut argv = [const { core::mem::MaybeUninit::uninit() }; rustix_user::MAX_INITIAL_ARGS];
        for (slot, entry) in argv.iter_mut().take(argc).enumerate() {
            // SAFETY: Kernel layout guarantees argv_ptr[i] is a valid
            // NUL-terminated string in this process's own stack.
            let pointer = unsafe { argv_ptr.add(slot).read() };
            entry.write(unsafe { stack_string(pointer) });
        }
        let mut envp = [const { core::mem::MaybeUninit::uninit() }; rustix_user::MAX_INITIAL_ARGS];
        let mut envc = 0usize;
        while envc < rustix_user::MAX_INITIAL_ARGS {
            // SAFETY: Env array is NULL-terminated by the kernel layout.
            let pointer = unsafe { envp_ptr.add(envc).read() };
            if pointer.is_null() {
                break;
            }
            envp[envc].write(unsafe { stack_string(pointer) });
            envc += 1;
        }
        InitialArgs {
            argv,
            argc,
            envp,
            envc,
        }
    }

    /// # Safety
    /// `pointer` must reference a NUL-terminated string valid for `'a` in
    /// this process (the kernel initial-stack strings satisfy this).
    unsafe fn stack_string<'a>(pointer: *const u8) -> &'a str {
        if pointer.is_null() {
            return "";
        }
        let mut len = 0usize;
        while len < 4096 && unsafe { pointer.add(len).read() } != 0 {
            len += 1;
        }
        let bytes = unsafe { core::slice::from_raw_parts(pointer, len) };
        core::str::from_utf8(bytes).unwrap_or("")
    }

    /// Best-effort panic reporting to stderr followed by exit status 127.
    ///
    /// Call this from the application's `#[panic_handler]`.
    pub fn panic_exit(info: &core::panic::PanicInfo<'_>) -> ! {
        rustix_user::panic_exit(info)
    }

    /// Spawn a child from a static ELF file at `path` (syscall 14, ABI v1.2).
    /// Relative paths resolve against the process current directory.
    pub fn spawn_path(path: &str, stack_pages: usize) -> Result<ProcessId, Error> {
        let (buffer, len) = super::path_buffer(path)?;
        let c_path = core::ffi::CStr::from_bytes_with_nul(&buffer[..len + 1])
            .map_err(|_| Error::InvalidArgument)?;
        rustix_user::spawn_path(c_path, stack_pages)
            .map(ProcessId)
            .map_err(Error::from)
    }

    /// Replace the calling process's image with an ELF file at `path`
    /// (syscall 15, ABI v1.2). On success this never returns, like
    /// (never returns on success).
    pub fn exec_path(path: &str, stack_pages: usize) -> Result<core::convert::Infallible, Error> {
        let (buffer, len) = super::path_buffer(path)?;
        let c_path = core::ffi::CStr::from_bytes_with_nul(&buffer[..len + 1])
            .map_err(|_| Error::InvalidArgument)?;
        rustix_user::exec_path(c_path, stack_pages).map_err(Error::from)
    }

    /// Change the process current directory (syscall 16). Relative paths
    /// resolve against the current directory; the target must be an
    /// existing directory on the default RWFS root.
    pub fn chdir(path: &str) -> Result<(), Error> {
        let (buffer, len) = super::path_buffer(path)?;
        let c_path = core::ffi::CStr::from_bytes_with_nul(&buffer[..len + 1])
            .map_err(|_| Error::InvalidArgument)?;
        rustix_user::chdir(c_path).map_err(Error::from)
    }

    /// Copy the process current directory plus NUL into `buffer`, returning
    /// its length excluding NUL (syscall 17).
    pub fn current_dir(buffer: &mut [u8]) -> Result<usize, Error> {
        rustix_user::getcwd(buffer).map_err(Error::from)
    }

    /// Create one directory on the default RWFS root (syscall 20) whose
    /// parent must already exist.
    pub fn mkdir(path: &str) -> Result<(), Error> {
        let (buffer, len) = super::path_buffer(path)?;
        let c_path = core::ffi::CStr::from_bytes_with_nul(&buffer[..len + 1])
            .map_err(|_| Error::InvalidArgument)?;
        rustix_user::mkdir(c_path).map_err(Error::from)
    }

    /// Spawn a child from a file by path with an argv/environment initial
    /// stack (syscall 18). At most 16 entries per array, 255 bytes each.
    pub fn spawn_path_argv(
        path: &str,
        argv: &[&str],
        envp: &[&str],
        stack_pages: usize,
    ) -> Result<ProcessId, Error> {
        let (buffer, len) = super::path_buffer(path)?;
        let c_path = core::ffi::CStr::from_bytes_with_nul(&buffer[..len + 1])
            .map_err(|_| Error::InvalidArgument)?;
        rustix_user::spawn_path_argv(c_path, argv, envp, stack_pages)
            .map(ProcessId)
            .map_err(Error::from)
    }

    /// Spawn a child from a file by path with an argv/environment
    /// initial stack and spawn-time descriptor remaps (syscall 48).
    /// Each `(source, target)` pair makes the child's `target`
    /// descriptor refer to the caller's `source` descriptor; unrelated
    /// inherited descriptors are preserved. At most
    /// [`rustix_user::MAX_FD_REMAPS`] pairs.
    pub fn spawn_path_argv_remap(
        path: &str,
        argv: &[&str],
        envp: &[&str],
        stack_pages: usize,
        remaps: &[(u64, u64)],
    ) -> Result<ProcessId, Error> {
        let (buffer, len) = super::path_buffer(path)?;
        let c_path = core::ffi::CStr::from_bytes_with_nul(&buffer[..len + 1])
            .map_err(|_| Error::InvalidArgument)?;
        rustix_user::spawn_path_argv_remap(c_path, argv, envp, stack_pages, remaps)
            .map(ProcessId)
            .map_err(Error::from)
    }

    /// Like [`spawn_path_argv_remap`], but additionally closes inherited
    /// descriptors above 2 that are not remap targets (syscall 50). Use this
    /// for pipeline stages that must release unused pipe ends.
    pub fn spawn_path_argv_remap_close_unmapped(
        path: &str,
        argv: &[&str],
        envp: &[&str],
        stack_pages: usize,
        remaps: &[(u64, u64)],
    ) -> Result<ProcessId, Error> {
        let (buffer, len) = super::path_buffer(path)?;
        let c_path = core::ffi::CStr::from_bytes_with_nul(&buffer[..len + 1])
            .map_err(|_| Error::InvalidArgument)?;
        rustix_user::spawn_path_argv_remap_close_unmapped(c_path, argv, envp, stack_pages, remaps)
            .map(ProcessId)
            .map_err(Error::from)
    }

    /// Replace the calling process's image with a file by path with an
    /// argv/environment initial stack (syscall 19). Success never returns.
    pub fn exec_path_argv(
        path: &str,
        argv: &[&str],
        envp: &[&str],
        stack_pages: usize,
    ) -> Result<core::convert::Infallible, Error> {
        let (buffer, len) = super::path_buffer(path)?;
        let c_path = core::ffi::CStr::from_bytes_with_nul(&buffer[..len + 1])
            .map_err(|_| Error::InvalidArgument)?;
        rustix_user::exec_path_argv(c_path, argv, envp, stack_pages).map_err(Error::from)
    }

    /// Identity returned by a successful kernel credential verification.
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub struct AccountCredentials {
        pub uid: u32,
        pub primary_gid: u32,
        pub administrator: bool,
    }

    impl From<rustix_user::CredentialResult> for AccountCredentials {
        fn from(result: rustix_user::CredentialResult) -> Self {
            Self {
                uid: result.uid,
                primary_gid: result.primary_gid,
                administrator: result.administrator,
            }
        }
    }

    fn credential_buffers<'a>(
        name: &'a str,
        password: &'a str,
    ) -> Result<
        (
            [u8; rustix_user::MAX_PATH_BYTES + 1],
            usize,
            [u8; rustix_user::MAX_PATH_BYTES + 1],
            usize,
        ),
        Error,
    > {
        // No password-length pre-check here: `rustix_user`'s `*_with`
        // encoders re-validate (single user-side check), and `path_buffer`
        // bounds the buffer this fn constructs.
        let (name_buffer, name_len) = super::path_buffer(name)?;
        let (password_buffer, password_len) = super::path_buffer(password)?;
        Ok((name_buffer, name_len, password_buffer, password_len))
    }

    /// Log in with `name`/`password` through the kernel (syscall 21). Not
    /// a pure check: on success the kernel adopts the verified identity
    /// as this process's credentials.
    pub fn login(name: &str, password: &str) -> Result<AccountCredentials, Error> {
        let (name_buffer, name_len, password_buffer, password_len) =
            credential_buffers(name, password)?;
        let name_c = core::ffi::CStr::from_bytes_with_nul(&name_buffer[..name_len + 1])
            .map_err(|_| Error::InvalidArgument)?;
        let password_c = core::ffi::CStr::from_bytes_with_nul(&password_buffer[..password_len + 1])
            .map_err(|_| Error::InvalidArgument)?;
        let mut result = rustix_user::CredentialResult::default();
        rustix_user::login(name_c, password_c, &mut result)?;
        Ok(AccountCredentials::from(result))
    }

    /// Set `name`'s password (syscall 22, root callers only, enforced by
    /// the kernel). The kernel generates the salt and replaces the shadow
    /// entry atomically.
    pub fn set_password(name: &str, password: &str) -> Result<(), Error> {
        let (name_buffer, name_len, password_buffer, password_len) =
            credential_buffers(name, password)?;
        let name_c = core::ffi::CStr::from_bytes_with_nul(&name_buffer[..name_len + 1])
            .map_err(|_| Error::InvalidArgument)?;
        let password_c = core::ffi::CStr::from_bytes_with_nul(&password_buffer[..password_len + 1])
            .map_err(|_| Error::InvalidArgument)?;
        rustix_user::set_password(name_c, password_c).map_err(Error::from)
    }

    /// Create an account (syscall 23, root callers only). `password: None`
    /// creates a disabled account; `uid: 0` auto-allocates.
    pub fn create_account(
        name: &str,
        password: Option<&str>,
        uid: u32,
        administrator: bool,
    ) -> Result<(), Error> {
        let (name_buffer, name_len) = super::path_buffer(name)?;
        let name_c = core::ffi::CStr::from_bytes_with_nul(&name_buffer[..name_len + 1])
            .map_err(|_| Error::InvalidArgument)?;
        match password {
            None => {
                rustix_user::create_account(name_c, None, uid, administrator).map_err(Error::from)
            }
            Some(password) => {
                let (password_buffer, password_len) = super::path_buffer(password)?;
                let password_c =
                    core::ffi::CStr::from_bytes_with_nul(&password_buffer[..password_len + 1])
                        .map_err(|_| Error::InvalidArgument)?;
                rustix_user::create_account(name_c, Some(password_c), uid, administrator)
                    .map_err(Error::from)
            }
        }
    }

    /// Remove an account (syscall 24, root only). Home is preserved.
    pub fn remove_account(name: &str) -> Result<(), Error> {
        let (buffer, len) = super::path_buffer(name)?;
        let c_path = core::ffi::CStr::from_bytes_with_nul(&buffer[..len + 1])
            .map_err(|_| Error::InvalidArgument)?;
        rustix_user::remove_account(c_path).map_err(Error::from)
    }

    /// Grant/revoke administrator status (syscall 25, root only).
    pub fn set_account_admin(name: &str, administrator: bool) -> Result<(), Error> {
        let (buffer, len) = super::path_buffer(name)?;
        let c_path = core::ffi::CStr::from_bytes_with_nul(&buffer[..len + 1])
            .map_err(|_| Error::InvalidArgument)?;
        rustix_user::set_account_admin(c_path, administrator).map_err(Error::from)
    }

    /// Elevated exec (syscall 26): verify this administrator caller's
    /// password in-kernel, audit, then exec an absolute trusted path
    /// (`/usr/bin/...` or `/bin/...`) with root credentials. Success never
    /// returns. On failure the caller's credentials are unchanged.
    pub fn sudo_exec(
        password: &str,
        path: &str,
        argv: &[&str],
        envp: &[&str],
        stack_pages: usize,
    ) -> Result<core::convert::Infallible, Error> {
        let (password_buffer, password_len) = super::path_buffer(password)?;
        let password_c = core::ffi::CStr::from_bytes_with_nul(&password_buffer[..password_len + 1])
            .map_err(|_| Error::InvalidArgument)?;
        let (path_buffer, path_len) = super::path_buffer(path)?;
        let path_c = core::ffi::CStr::from_bytes_with_nul(&path_buffer[..path_len + 1])
            .map_err(|_| Error::InvalidArgument)?;
        rustix_user::sudo_exec(password_c, path_c, argv, envp, stack_pages).map_err(Error::from)
    }

    /// Run `op` for each operand, printing `{cmd}: {operand}: {error}` per
    /// failure. Exit-code convention shared by the command utilities:
    /// 2 for a usage error (no operands; `missing` is printed after
    /// `{cmd}: `), 1 if any operand failed, else 0.
    pub fn for_each_operand(
        cmd: &str,
        operands: &[&str],
        missing: &str,
        mut op: impl FnMut(&str) -> Result<(), Error>,
    ) -> i32 {
        if operands.is_empty() {
            crate::eprintln!("{cmd}: {missing}");
            return 2;
        }
        let mut status = 0;
        for operand in operands {
            if let Err(error) = op(operand) {
                crate::eprintln!("{cmd}: {operand}: {error}");
                status = 1;
            }
        }
        status
    }

    /// Search `path_env` (colon-separated, at most 8 directories) for
    /// `program`, calling `probe` with each candidate path until it
    /// accepts. On acceptance returns the candidate byte length; the
    /// accepted path itself is in `storage[..len]` (the probe typically
    /// acts on it during the call, e.g. a spawn attempt).
    pub fn search_path(
        program: &str,
        path_env: &str,
        storage: &mut [u8],
        probe: &mut dyn FnMut(&str) -> bool,
    ) -> Option<usize> {
        for dir in path_env.split(':').take(8) {
            if dir.is_empty() {
                continue;
            }
            if let Some(candidate) = super::io::join_path_into(dir, program, storage)
                && probe(candidate)
            {
                return Some(candidate.len());
            }
        }
        None
    }

    /// Account metadata from `account_info` (syscall 36, ABI 1.9).
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub struct AccountInfo<'a> {
        pub uid: u32,
        pub primary_gid: u32,
        pub administrator: bool,
        pub home: &'a str,
        pub shell: &'a str,
    }

    /// Look up `name`'s uid/gid/admin/home/shell into `buffer`
    /// (`[uid][gid][admin][pad][home NUL][shell NUL]`). Unknown users
    /// fail with [`Error::NoSuchFileOrDirectory`].
    pub fn account_info<'a>(name: &str, buffer: &'a mut [u8]) -> Result<AccountInfo<'a>, Error> {
        let (name_buffer, name_len) = super::path_buffer(name)?;
        let name_c = core::ffi::CStr::from_bytes_with_nul(&name_buffer[..name_len + 1])
            .map_err(|_| Error::InvalidArgument)?;
        let len = rustix_user::account_info(name_c, buffer)? as usize;
        if len < 12 || len > buffer.len() {
            return Err(Error::InvalidArgument);
        }
        let uid = u32::from_le_bytes(buffer[0..4].try_into().unwrap());
        let primary_gid = u32::from_le_bytes(buffer[4..8].try_into().unwrap());
        let administrator = buffer[8] != 0;
        let rest = &buffer[12..len];
        let home_end = rest
            .iter()
            .position(|byte| *byte == 0)
            .ok_or(Error::InvalidArgument)?;
        let home = core::str::from_utf8(&rest[..home_end]).map_err(|_| Error::InvalidArgument)?;
        let shell_bytes = &rest[home_end + 1..];
        let shell_end = shell_bytes
            .iter()
            .position(|byte| *byte == 0)
            .ok_or(Error::InvalidArgument)?;
        let shell =
            core::str::from_utf8(&shell_bytes[..shell_end]).map_err(|_| Error::InvalidArgument)?;
        Ok(AccountInfo {
            uid,
            primary_gid,
            administrator,
            home,
            shell,
        })
    }

    /// This process's kernel-assigned PID (syscall 39, ABI 1.10).
    pub fn getpid() -> Result<ProcessId, Error> {
        rustix_user::getpid().map(ProcessId).map_err(Error::from)
    }

    /// The calling process's uid and primary gid (syscall 40, ABI 1.10).
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub struct CurrentCredentials {
        pub uid: u32,
        pub primary_gid: u32,
    }

    /// Read the calling process's recorded credentials.
    pub fn current_credentials() -> Result<CurrentCredentials, Error> {
        let mut raw = rustix_user::CurrentCredentials::default();
        rustix_user::get_credentials(&mut raw)?;
        Ok(CurrentCredentials {
            uid: raw.uid,
            primary_gid: raw.primary_gid,
        })
    }

    /// Rename `old_path` to `new_path` (syscall 37, ABI 1.10).
    /// Non-replacing: an existing destination fails with
    /// [`Error::AlreadyExists`]; renaming onto itself is a no-op.
    pub fn rename(old_path: &str, new_path: &str) -> Result<(), Error> {
        let (old_buffer, old_len) = super::path_buffer(old_path)?;
        let (new_buffer, new_len) = super::path_buffer(new_path)?;
        rustix_user::rename(
            super::cstr(&old_buffer[..old_len + 1])?,
            super::cstr(&new_buffer[..new_len + 1])?,
        )
        .map_err(Error::from)
    }

    /// Change `path`'s mode bits (syscall 38, ABI 1.10). RWFS supports
    /// rwx plus the sticky bit (directories only); setuid/setgid bits
    /// are rejected by the kernel.
    pub fn chmod(path: &str, mode: u16) -> Result<(), Error> {
        let (buffer, len) = super::path_buffer(path)?;
        rustix_user::chmod(super::cstr(&buffer[..len + 1])?, u64::from(mode)).map_err(Error::from)
    }

    /// Park the calling process for `nanos` (syscall 44, ABI 1.10),
    /// rounded up to whole PIT ticks by the kernel.
    pub fn sleep_nanos(nanos: u64) -> Result<(), Error> {
        rustix_user::sleep(nanos).map_err(Error::from)
    }

    /// Maximum `list_processes` buffer size (four records).
    pub use rustix_user::MAX_PROCESS_LIST_BYTES;

    /// One process record from [`list_processes`] (syscall 43, ABI 1.10).
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub struct ProcessInfo {
        pub pid: ProcessId,
        pub parent: ProcessId,
        pub exited: bool,
    }

    /// Snapshot live processes into caller storage. Returns
    /// `(count, truncated)`: records written into `out`, and whether the
    /// kernel had more records than `buffer`/`out` could hold.
    pub fn list_processes(
        buffer: &mut [u8],
        out: &mut [ProcessInfo],
    ) -> Result<(usize, bool), Error> {
        let count = rustix_user::list_processes(buffer)?;
        parse_process_records(&buffer[..count * rustix_user::PROCESS_RECORD_BYTES], out)
    }

    fn parse_process_records(
        bytes: &[u8],
        out: &mut [ProcessInfo],
    ) -> Result<(usize, bool), Error> {
        if !bytes
            .len()
            .is_multiple_of(rustix_user::PROCESS_RECORD_BYTES)
        {
            return Err(Error::InvalidArgument);
        }
        let mut count = 0usize;
        for record in bytes.as_chunks::<{ rustix_user::PROCESS_RECORD_BYTES }>().0 {
            if count >= out.len() {
                return Ok((count, true));
            }
            let exited = match record[16] {
                rustix_user::PROCESS_STATE_RUNNING => false,
                rustix_user::PROCESS_STATE_EXITED => true,
                _ => return Err(Error::InvalidArgument),
            };
            out[count] = ProcessInfo {
                pid: ProcessId(u64::from_le_bytes(record[0..8].try_into().unwrap())),
                parent: ProcessId(u64::from_le_bytes(record[8..16].try_into().unwrap())),
                exited,
            };
            count += 1;
        }
        Ok((count, false))
    }

    /// Power off through the validated ACPI S5 transition (syscall 32,
    /// root only). The kernel flushes writable mounts first; on success
    /// the machine powers off and this call never returns.
    pub fn shutdown() -> Result<core::convert::Infallible, Error> {
        rustix_user::power_control(rustix_user::POWER_SHUTDOWN).map_err(Error::from)
    }

    /// Reboot through the validated FADT reset register (syscall 32, root
    /// only). Same flush-then-transition contract as [`shutdown`]; fails
    /// with [`Error::NotSupported`] when the platform exposes no supported
    /// reset register. Success never returns.
    pub fn reboot() -> Result<core::convert::Infallible, Error> {
        rustix_user::power_control(rustix_user::POWER_REBOOT).map_err(Error::from)
    }

    /// The v1 signal set accepted by [`kill`] (every signal defaults to
    /// terminating the target; there are no handlers yet).
    pub use rustix_user::Signal;

    /// Queue `signal` for `pid` (syscall 34). The caller must be root or
    /// share the target's uid (kernel-enforced).
    pub fn kill(pid: ProcessId, signal: Signal) -> Result<(), Error> {
        rustix_user::kill(pid.as_u64(), signal).map_err(Error::from)
    }

    /// Queue `signal` for every member of process group `pgid` the
    /// caller may signal (syscall 34 with a negative pid). Returns
    /// [`Error::NoChild`] when no such process group is running and
    /// [`Error::PermissionDenied`] when the caller may signal none of
    /// its members.
    pub fn kill_process_group(pgid: ProcessId, signal: Signal) -> Result<(), Error> {
        rustix_user::kill_process_group(pgid.as_u64(), signal).map_err(Error::from)
    }

    /// Move `pid` into process group `pgid` (syscall 46), returning the
    /// resolved group leader. [`ProcessId::ANY`] (0) as `pid` is the
    /// caller; as `pgid` it makes the target its own group leader. The
    /// caller may move only itself or its own children, and (except
    /// becoming a leader) may only join a group led by one of its own
    /// children — the shell's foreground pipeline groups.
    pub fn set_process_group(pid: ProcessId, pgid: ProcessId) -> Result<ProcessId, Error> {
        rustix_user::set_process_group(pid.as_u64(), pgid.as_u64())
            .map(ProcessId)
            .map_err(Error::from)
    }

    /// Report `pid`'s process group (syscall 47); [`ProcessId::ANY`]
    /// (0) is the caller.
    pub fn get_process_group(pid: ProcessId) -> Result<ProcessId, Error> {
        rustix_user::get_process_group(pid.as_u64())
            .map(ProcessId)
            .map_err(Error::from)
    }

    /// Nonblocking wait (syscall 35): `Ok(Some((pid, status)))` when a
    /// matching child has exited and been reaped, `Ok(None)` while a
    /// matching child is still running.
    pub fn try_wait(child: ProcessId) -> Result<Option<(ProcessId, i32)>, Error> {
        let mut status = 0i32;
        let waited = rustix_user::try_wait(child.as_u64(), Some(&mut status))?;
        if waited == 0 {
            Ok(None)
        } else {
            Ok(Some((ProcessId(waited), status)))
        }
    }

    /// Wait for `child`, returning its PID and signed 32-bit exit status.
    ///
    /// The kernel blocks until a matching child in the bounded task set exits
    /// and copies the status out before reaping the child. `child` may be
    /// [`ProcessId::ANY`] to wait for any child.
    pub fn wait(child: ProcessId) -> Result<(ProcessId, i32), Error> {
        let mut status = 0i32;
        let waited = rustix_user::wait(child.as_u64(), Some(&mut status))?;
        Ok((ProcessId(waited), status))
    }

    /// Wait for any child ([`ProcessId::ANY`]); see [`wait`].
    pub fn wait_any_child() -> Result<(ProcessId, i32), Error> {
        wait(ProcessId::ANY)
    }

    #[cfg(test)]
    mod tests {
        use super::{InitialArgs, ProcessId};

        #[test]
        fn process_id_preserves_the_kernel_value() {
            assert_eq!(ProcessId(42).as_u64(), 42);
        }

        #[test]
        fn initial_args_expose_argv_and_env_lookup() {
            let mut argv =
                [const { core::mem::MaybeUninit::uninit() }; rustix_user::MAX_INITIAL_ARGS];
            argv[0].write("rustix-hello");
            argv[1].write("from-path");
            let mut envp =
                [const { core::mem::MaybeUninit::uninit() }; rustix_user::MAX_INITIAL_ARGS];
            envp[0].write("HELLO_FS=1");
            envp[1].write("PATH=/usr/bin");
            let args = InitialArgs {
                argv,
                argc: 2,
                envp,
                envc: 2,
            };
            assert_eq!(args.argv(), &["rustix-hello", "from-path"]);
            assert_eq!(args.env("HELLO_FS"), Some("1"));
            assert_eq!(args.env("PATH"), Some("/usr/bin"));
            assert_eq!(args.env("MISSING"), None);
            assert_eq!(args.envp().len(), 2);
        }

        #[test]
        fn process_records_parse_pid_parent_and_state() {
            use super::{parse_process_records, ProcessId, ProcessInfo};
            let mut records = [0u8; 48];
            records[0..8].copy_from_slice(&7u64.to_le_bytes());
            records[8..16].copy_from_slice(&3u64.to_le_bytes());
            records[16] = rustix_user::PROCESS_STATE_RUNNING;
            records[24..32].copy_from_slice(&9u64.to_le_bytes());
            records[24 + 8..24 + 16].copy_from_slice(&7u64.to_le_bytes());
            records[24 + 16] = rustix_user::PROCESS_STATE_EXITED;
            let mut out = [ProcessInfo {
                pid: ProcessId(0),
                parent: ProcessId(0),
                exited: false,
            }; 4];
            let (count, truncated) = parse_process_records(&records, &mut out).unwrap();
            assert_eq!(count, 2);
            assert!(!truncated);
            assert_eq!(
                out[0],
                ProcessInfo {
                    pid: ProcessId(7),
                    parent: ProcessId(3),
                    exited: false,
                }
            );
            assert_eq!(
                out[1],
                ProcessInfo {
                    pid: ProcessId(9),
                    parent: ProcessId(7),
                    exited: true,
                }
            );
            assert!(parse_process_records(&records[..47], &mut out).is_err());
            let mut bad = records;
            bad[16] = 9;
            assert!(parse_process_records(&bad, &mut out).is_err());
            let (count, truncated) = parse_process_records(&records, &mut out[..1]).unwrap();
            assert_eq!((count, truncated), (1, true));
        }
    }
}

/// Disk management (syscalls 51–54, ABI 1.12). Scope is QEMU transitional
/// virtio-blk whole-disk devices only: there is no partition table, no
/// partition support, and no physical-hardware claim. `list`/`info` are
/// open to all users; `mount` and `format` are root-authorized kernel-side.
pub mod disk {
    use super::Error;
    use rustix_user;
    pub use rustix_user::DiskInfo;

    pub use rustix_user::{
        DISK_FS_FOREIGN, DISK_FS_NONE, DISK_FS_RWFS, DISK_INFO_BYTES,
        DISK_STATE_FORMATTED_UNMOUNTED, DISK_STATE_MOUNTED, DISK_STATE_UNFORMATTED,
        DISK_STATE_UNMANAGED, DISK_STATE_UNSUPPORTED, MAX_DISKS,
    };

    /// List every reported disk (managed and unmanaged) into `disks`,
    /// returning the number of records written. `disks` may be shorter
    /// than [`MAX_DISKS`]; pass a full slice for the complete inventory.
    pub fn list(disks: &mut [DiskInfo]) -> Result<usize, Error> {
        if disks.is_empty() {
            return Ok(0);
        }
        if disks.len() > MAX_DISKS {
            return Err(Error::InvalidArgument);
        }
        let mut wire = [0u8; rustix_user::MAX_DISK_LIST_BYTES];
        let capacity = disks.len() * DISK_INFO_BYTES;
        let count = rustix_user::disk_list(&mut wire[..capacity])?;
        for (index, disk) in disks.iter_mut().enumerate().take(count) {
            *disk = DiskInfo::decode(&wire[index * DISK_INFO_BYTES..]).map_err(Error::from)?;
        }
        Ok(count)
    }

    /// Describe disk `index` (a stable per-boot `diskN` number).
    pub fn info(index: u32) -> Result<DiskInfo, Error> {
        let mut record = [0u8; DISK_INFO_BYTES];
        rustix_user::disk_info(index, &mut record).map_err(Error::from)
    }

    /// Mount the formatted-but-unmounted disk `index` at `mountpoint`,
    /// which must be an absolute path naming an existing directory. There
    /// is no unmount in this ABI version.
    pub fn mount(index: u32, mountpoint: &str) -> Result<(), Error> {
        let (buffer, len) = super::path_buffer(mountpoint)?;
        let path = core::ffi::CStr::from_bytes_with_nul(&buffer[..len + 1])
            .map_err(|_| Error::InvalidArgument)?;
        rustix_user::disk_mount(index, path).map_err(Error::from)
    }

    /// Destructively format disk `index` as RWFS. Root-only; mounted and
    /// already-formatted disks are rejected before any device write. The
    /// format is non-atomic on I/O failure.
    pub fn format(index: u32) -> Result<(), Error> {
        rustix_user::disk_format(index).map_err(Error::from)
    }
}

/// Clock reads (syscall 42, ABI 1.10) and pure civil-calendar conversion
/// for formatting wall-clock timestamps in UTC.
pub mod time {
    use super::Error;

    /// Broken-down UTC date/time from [`civil_from_unix`].
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub struct DateTime {
        pub year: i64,
        pub month: u32,
        pub day: u32,
        pub hour: u32,
        pub minute: u32,
        pub second: u32,
    }

    /// Monotonic nanoseconds since the kernel tick origin. Ticks advance
    /// only while the kernel schedules (cooperative parks), so this clock
    /// measures scheduled time, not spinning-user time.
    pub fn monotonic_nanos() -> Result<u64, Error> {
        rustix_user::monotonic_nanos().map_err(Error::from)
    }

    /// Wall-clock Unix seconds from the CMOS RTC (UTC assumed; the RTC is
    /// sampled fresh per call).
    pub fn wall_unix_seconds() -> Result<u64, Error> {
        rustix_user::wall_unix_seconds().map_err(Error::from)
    }

    /// Convert Unix seconds to a broken-down UTC date/time (proleptic
    /// Gregorian calendar, Howard Hinnant's civil-from-days algorithm).
    /// Pure and allocation-free; valid for any `u64` second count whose
    /// year fits `i64` (every realistic RTC reading).
    pub fn civil_from_unix(unix_seconds: u64) -> DateTime {
        let days = (unix_seconds / 86_400) as i64;
        let secs_of_day = unix_seconds % 86_400;
        let z = days + 719_468;
        let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
        let doe = z - era * 146_097;
        let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
        let mut year = yoe + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let day = doy - (153 * mp + 2) / 5 + 1;
        let month = if mp < 10 { mp + 3 } else { mp - 9 };
        if month <= 2 {
            year += 1;
        }
        DateTime {
            year,
            month: month as u32,
            day: day as u32,
            hour: (secs_of_day / 3_600) as u32,
            minute: ((secs_of_day % 3_600) / 60) as u32,
            second: (secs_of_day % 60) as u32,
        }
    }

    #[cfg(test)]
    mod tests {
        use super::civil_from_unix;

        #[test]
        fn civil_conversion_matches_known_timestamps() {
            let epoch = civil_from_unix(0);
            assert_eq!(
                epoch,
                super::DateTime {
                    year: 1970,
                    month: 1,
                    day: 1,
                    hour: 0,
                    minute: 0,
                    second: 0,
                }
            );
            let y2k = civil_from_unix(946_684_800);
            assert_eq!((y2k.year, y2k.month, y2k.day), (2000, 1, 1));
            // 2024-02-29 23:59:59 UTC (leap day), then the rollover.
            let leap = civil_from_unix(1_709_251_199);
            assert_eq!(
                (
                    leap.year,
                    leap.month,
                    leap.day,
                    leap.hour,
                    leap.minute,
                    leap.second
                ),
                (2024, 2, 29, 23, 59, 59)
            );
            let march = civil_from_unix(1_709_251_200);
            assert_eq!(
                (march.year, march.month, march.day, march.hour),
                (2024, 3, 1, 0)
            );
        }
    }
}

/// Small allocation-free parsers shared by the command utilities.
pub mod parse {
    /// Parse an unsigned integer in `radix` (2..=36). Rejects empty input,
    /// signs, whitespace, prefixes (`0x`), and overflow.
    pub fn parse_u64_radix(text: &str, radix: u32) -> Option<u64> {
        if !(2..=36).contains(&radix) || text.is_empty() {
            return None;
        }
        let mut value: u64 = 0;
        for digit in text.bytes() {
            let digit = char::from(digit).to_digit(radix)? as u64;
            value = value.checked_mul(radix as u64)?.checked_add(digit)?;
        }
        Some(value)
    }

    /// Parse a decimal unsigned integer.
    pub fn parse_decimal(text: &str) -> Option<u64> {
        parse_u64_radix(text, 10)
    }

    /// Parse an octal unsigned integer (the `chmod` operand form).
    pub fn parse_octal(text: &str) -> Option<u64> {
        parse_u64_radix(text, 8)
    }

    /// Parse a decimal-seconds duration (`"3"`, `"1.5"`) into nanoseconds.
    /// At most nine fractional digits (nanosecond resolution); overflow
    /// and malformed forms return `None`. The 24-hour kernel cap is the
    /// caller's (or kernel's) rejection, not applied here.
    pub fn parse_duration_nanos(text: &str) -> Option<u64> {
        let (whole_text, fraction_text) = match text.split_once('.') {
            Some((whole, fraction)) => (whole, Some(fraction)),
            None => (text, None),
        };
        let seconds = parse_decimal(whole_text)?;
        let mut nanos = seconds.checked_mul(1_000_000_000)?;
        if let Some(fraction) = fraction_text {
            if fraction.is_empty() || fraction.len() > 9 {
                return None;
            }
            let mut scale = 100_000_000u64;
            for digit in fraction.bytes() {
                if !digit.is_ascii_digit() {
                    return None;
                }
                nanos = nanos.checked_add(u64::from(digit - b'0') * scale)?;
                scale /= 10;
            }
        }
        Some(nanos)
    }

    #[cfg(test)]
    mod tests {
        use super::{parse_decimal, parse_duration_nanos, parse_octal, parse_u64_radix};

        #[test]
        fn radix_parsing_accepts_digits_and_rejects_junk() {
            assert_eq!(parse_decimal("0"), Some(0));
            assert_eq!(parse_decimal("12345"), Some(12345));
            assert_eq!(parse_octal("755"), Some(0o755));
            assert_eq!(parse_octal("1777"), Some(0o1777));
            assert_eq!(parse_u64_radix("ff", 16), Some(255));
            assert_eq!(parse_decimal(""), None);
            assert_eq!(parse_decimal("-1"), None);
            assert_eq!(parse_decimal("+1"), None);
            assert_eq!(parse_decimal(" 1"), None);
            assert_eq!(parse_decimal("1 "), None);
            assert_eq!(parse_decimal("0x10"), None);
            assert_eq!(parse_decimal("12a3"), None);
            assert_eq!(parse_octal("8"), None);
            assert_eq!(parse_decimal("18446744073709551615"), Some(u64::MAX));
            assert_eq!(parse_decimal("18446744073709551616"), None);
        }

        #[test]
        fn duration_parsing_handles_fractions_and_bounds() {
            assert_eq!(parse_duration_nanos("0"), Some(0));
            assert_eq!(parse_duration_nanos("3"), Some(3_000_000_000));
            assert_eq!(parse_duration_nanos("1.5"), Some(1_500_000_000));
            assert_eq!(parse_duration_nanos("0.25"), Some(250_000_000));
            assert_eq!(parse_duration_nanos("0.000000001"), Some(1));
            assert_eq!(parse_duration_nanos("1."), None);
            assert_eq!(parse_duration_nanos(".5"), None);
            assert_eq!(parse_duration_nanos("1.5.2"), None);
            assert_eq!(parse_duration_nanos("1.0000000001"), None);
            assert_eq!(parse_duration_nanos("abc"), None);
            assert_eq!(parse_duration_nanos("18446744074"), None);
        }
    }
}

/// Pure hash/checksum primitives for the command utilities: SHA-256
/// (FIPS 180-4) and the two CRC-32 forms (`cksum` uses the POSIX
/// MSB-first variant with a length suffix; [`crc32_ieee`] is the usual
/// reflected zlib CRC). Bitwise implementations keep the SDK free of
/// large tables; inputs here are bounded files.
pub mod hash {
    const SHA256_K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    /// Incremental SHA-256 hasher.
    #[derive(Clone)]
    pub struct Sha256 {
        state: [u32; 8],
        buffer: [u8; 64],
        buffer_len: usize,
        total_len: u64,
    }

    impl Sha256 {
        /// Create a hasher fed with no input yet.
        pub fn new() -> Self {
            Self {
                state: [
                    0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c,
                    0x1f83d9ab, 0x5be0cd19,
                ],
                buffer: [0; 64],
                buffer_len: 0,
                total_len: 0,
            }
        }

        /// Feed one chunk of input.
        pub fn update(&mut self, mut data: &[u8]) {
            self.total_len = self.total_len.wrapping_add(data.len() as u64);
            if self.buffer_len > 0 {
                let take = (64 - self.buffer_len).min(data.len());
                self.buffer[self.buffer_len..self.buffer_len + take].copy_from_slice(&data[..take]);
                self.buffer_len += take;
                data = &data[take..];
                if self.buffer_len == 64 {
                    let block = self.buffer;
                    self.compress(&block);
                    self.buffer_len = 0;
                }
            }
            while data.len() >= 64 {
                let (block, rest) = data.split_at(64);
                let mut block_array = [0u8; 64];
                block_array.copy_from_slice(block);
                self.compress(&block_array);
                data = rest;
            }
            if !data.is_empty() {
                self.buffer[..data.len()].copy_from_slice(data);
                self.buffer_len = data.len();
            }
        }

        /// Finish and return the 32-byte digest.
        pub fn finish(mut self) -> [u8; 32] {
            let bit_len = self.total_len.wrapping_mul(8);
            self.update(&[0x80]);
            while self.buffer_len != 56 {
                self.update(&[0]);
                // `update` grows total_len; the loop keys on buffer_len
                // only, and the appended length below uses the snapshot.
            }
            // Append the length without feeding it through `update`
            // (which would count it as message bytes).
            self.buffer[56..64].copy_from_slice(&bit_len.to_be_bytes());
            let block = self.buffer;
            self.compress(&block);
            let mut digest = [0u8; 32];
            for (index, word) in self.state.iter().enumerate() {
                digest[index * 4..index * 4 + 4].copy_from_slice(&word.to_be_bytes());
            }
            digest
        }

        fn compress(&mut self, block: &[u8; 64]) {
            let mut w = [0u32; 64];
            for index in 0..16 {
                w[index] = u32::from_be_bytes([
                    block[index * 4],
                    block[index * 4 + 1],
                    block[index * 4 + 2],
                    block[index * 4 + 3],
                ]);
            }
            for index in 16..64 {
                let s0 = w[index - 15].rotate_right(7)
                    ^ w[index - 15].rotate_right(18)
                    ^ (w[index - 15] >> 3);
                let s1 = w[index - 2].rotate_right(17)
                    ^ w[index - 2].rotate_right(19)
                    ^ (w[index - 2] >> 10);
                w[index] = w[index - 16]
                    .wrapping_add(s0)
                    .wrapping_add(w[index - 7])
                    .wrapping_add(s1);
            }
            let (mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h) = (
                self.state[0],
                self.state[1],
                self.state[2],
                self.state[3],
                self.state[4],
                self.state[5],
                self.state[6],
                self.state[7],
            );
            for index in 0..64 {
                let big_s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
                let ch = (e & f) ^ ((!e) & g);
                let temp1 = h
                    .wrapping_add(big_s1)
                    .wrapping_add(ch)
                    .wrapping_add(SHA256_K[index])
                    .wrapping_add(w[index]);
                let big_s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
                let maj = (a & b) ^ (a & c) ^ (b & c);
                let temp2 = big_s0.wrapping_add(maj);
                h = g;
                g = f;
                f = e;
                e = d.wrapping_add(temp1);
                d = c;
                c = b;
                b = a;
                a = temp1.wrapping_add(temp2);
            }
            self.state[0] = self.state[0].wrapping_add(a);
            self.state[1] = self.state[1].wrapping_add(b);
            self.state[2] = self.state[2].wrapping_add(c);
            self.state[3] = self.state[3].wrapping_add(d);
            self.state[4] = self.state[4].wrapping_add(e);
            self.state[5] = self.state[5].wrapping_add(f);
            self.state[6] = self.state[6].wrapping_add(g);
            self.state[7] = self.state[7].wrapping_add(h);
        }
    }

    impl Default for Sha256 {
        fn default() -> Self {
            Self::new()
        }
    }

    /// One-shot SHA-256 of a complete buffer.
    pub fn sha256(data: &[u8]) -> [u8; 32] {
        let mut hasher = Sha256::new();
        hasher.update(data);
        hasher.finish()
    }

    fn crc32_step_reflected(crc: u32, byte: u8) -> u32 {
        let mut value = crc ^ u32::from(byte);
        for _ in 0..8 {
            value = if value & 1 != 0 {
                (value >> 1) ^ 0xedb8_8320
            } else {
                value >> 1
            };
        }
        value
    }

    /// Standard reflected CRC-32 (zlib form) of a complete buffer.
    pub fn crc32_ieee(data: &[u8]) -> u32 {
        let mut crc = !0u32;
        for byte in data {
            crc = crc32_step_reflected(crc, *byte);
        }
        !crc
    }

    fn crc32_step_forward(crc: u32, byte: u8) -> u32 {
        let mut value = crc ^ (u32::from(byte) << 24);
        for _ in 0..8 {
            value = if value & 0x8000_0000 != 0 {
                (value << 1) ^ 0x04c1_1db7
            } else {
                value << 1
            };
        }
        value
    }

    /// Incremental POSIX `cksum` CRC: MSB-first CRC-32 (initial 0), with
    /// the byte length fed in little-endian minimal form at [`Self::finish`]
    /// and the result inverted, matching coreutils `cksum`.
    #[derive(Clone, Default)]
    pub struct Cksum {
        crc: u32,
        len: u64,
    }

    impl Cksum {
        /// Create a hasher fed with no input yet.
        pub fn new() -> Self {
            Self::default()
        }

        /// Feed one chunk of input.
        pub fn update(&mut self, data: &[u8]) {
            for byte in data {
                self.crc = crc32_step_forward(self.crc, *byte);
            }
            self.len = self.len.wrapping_add(data.len() as u64);
        }

        /// Finish with the length suffix applied and the result inverted.
        pub fn finish(mut self) -> u32 {
            let mut len = self.len;
            while len > 0 {
                self.crc = crc32_step_forward(self.crc, (len & 0xff) as u8);
                len >>= 8;
            }
            !self.crc
        }
    }

    /// One-shot POSIX `cksum` CRC of a complete buffer.
    pub fn cksum(data: &[u8]) -> u32 {
        let mut hasher = Cksum::new();
        hasher.update(data);
        hasher.finish()
    }

    #[cfg(test)]
    mod tests {
        use super::{cksum, crc32_ieee, sha256, Sha256};

        fn hex(bytes: &[u8]) -> [u8; 64] {
            const DIGITS: &[u8; 16] = b"0123456789abcdef";
            let mut out = [0u8; 64];
            for (index, byte) in bytes.iter().enumerate() {
                out[index * 2] = DIGITS[(byte >> 4) as usize];
                out[index * 2 + 1] = DIGITS[(byte & 0xf) as usize];
            }
            out
        }

        #[test]
        fn sha256_matches_fips_180_4_vectors() {
            assert_eq!(
                &hex(&sha256(b"")),
                b"e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
            );
            assert_eq!(
                &hex(&sha256(b"abc")),
                b"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
            );
            assert_eq!(
                &hex(&sha256(
                    b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
                )),
                b"248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
            );
        }

        #[test]
        fn sha256_streaming_matches_one_shot_across_block_boundaries() {
            let data = [b'a'; 1000];
            let expected = sha256(&data);
            let mut hasher = Sha256::new();
            for chunk in data.chunks(7) {
                hasher.update(chunk);
            }
            assert_eq!(hasher.finish(), expected);
            // Padding-boundary lengths (55/56/64 bytes) agree one-shot vs
            // streamed, covering the two-block padding path.
            for len in [55usize, 56, 57, 63, 64, 65, 119, 120] {
                let data: alloc::vec::Vec<u8> = (0..len).map(|i| i as u8).collect();
                let mut hasher = Sha256::new();
                hasher.update(&data[..len / 2]);
                hasher.update(&data[len / 2..]);
                assert_eq!(hasher.finish(), sha256(&data), "len {len}");
            }
        }

        extern crate alloc;

        #[test]
        fn crc_variants_match_known_answers() {
            // zlib CRC-32 check value for "123456789".
            assert_eq!(crc32_ieee(b"123456789"), 0xcbf4_3926);
            assert_eq!(crc32_ieee(b""), 0);
            // POSIX cksum: empty input inverts the initial 0.
            assert_eq!(cksum(b""), 0xffff_ffff);
            // coreutils `cksum` of "hello\n" (verified against the tool).
            assert_eq!(cksum(b"hello\n"), 3_015_617_425);
        }
    }
}

/// Large anonymous regions for buffers that exceed the size-class
/// allocator's 2048-byte block cap (editor buffers, file staging).
pub mod mem {
    use super::Error;

    /// A zero-filled RW/NX anonymous region (up to the kernel's 1 MiB
    /// bound). Unmaps on drop; process exit reclaims regardless.
    pub struct Region {
        pages: Option<rustix_user::MappedPages>,
    }

    impl Region {
        /// Allocate a zero-filled region holding at least `requested`
        /// bytes (rounded up to whole pages by the kernel).
        pub fn allocate(requested: usize) -> Result<Self, Error> {
            rustix_user::mmap_region(requested)
                .map(|pages| Self { pages: Some(pages) })
                .map_err(Error::from)
        }

        /// The mapped byte length (page-rounded).
        pub fn len(&self) -> usize {
            self.pages.as_ref().map_or(0, |pages| pages.length())
        }

        /// Whether the region holds zero bytes (never after `allocate`).
        pub fn is_empty(&self) -> bool {
            self.len() == 0
        }

        /// Mutable view of the whole region. Rustix processes are
        /// single-threaded and the mapping is exclusively owned, so the
        /// slice cannot alias.
        pub fn as_mut_slice(&mut self) -> &mut [u8] {
            match &mut self.pages {
                Some(pages) => {
                    // SAFETY: `pages` is a live kernel mapping of exactly
                    // `pages.length()` writable bytes owned by this Region.
                    unsafe { core::slice::from_raw_parts_mut(pages.as_mut_ptr(), pages.length()) }
                }
                None => &mut [],
            }
        }
    }

    impl Drop for Region {
        fn drop(&mut self) {
            if let Some(pages) = self.pages.take() {
                let _ = rustix_user::munmap_region(pages);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Error, ABI_VERSION};

    #[test]
    fn abi_version_matches_the_lower_level_runtime() {
        assert_eq!(ABI_VERSION, rustix_user::ABI_VERSION);
        assert_eq!(ABI_VERSION, 0x0001_000c);
    }

    #[test]
    fn every_lower_level_error_maps_to_a_stable_sdk_error() {
        use rustix_user::SyscallError;

        let cases = [
            (SyscallError::InvalidArgument, Error::InvalidArgument),
            (SyscallError::BadFileDescriptor, Error::BadFileDescriptor),
            (SyscallError::Fault, Error::Fault),
            (SyscallError::OutOfMemory, Error::OutOfMemory),
            (SyscallError::NoChild, Error::NoChild),
            (SyscallError::Interrupted, Error::Interrupted),
            (SyscallError::Io, Error::Io),
            (SyscallError::NoSys, Error::NoSys),
            (SyscallError::TooBig, Error::TooBig),
            (SyscallError::ExecReturned, Error::ExecReturned),
            (SyscallError::Overflow, Error::Overflow),
            (SyscallError::NotSupported, Error::NotSupported),
            (SyscallError::TooManyOpenFiles, Error::TooManyOpenFiles),
            (
                SyscallError::NoSuchFileOrDirectory,
                Error::NoSuchFileOrDirectory,
            ),
            (SyscallError::IsDirectory, Error::IsDirectory),
            (SyscallError::PermissionDenied, Error::PermissionDenied),
            (SyscallError::NoSpace, Error::NoSpace),
            (SyscallError::NotDirectory, Error::NotDirectory),
            (SyscallError::AlreadyExists, Error::AlreadyExists),
            (SyscallError::WouldBlock, Error::WouldBlock),
            (SyscallError::BrokenPipe, Error::BrokenPipe),
            (SyscallError::DeviceBusy, Error::DeviceBusy),
            (SyscallError::NotFormatted, Error::NotFormatted),
            (SyscallError::Unknown(-42), Error::Unknown(-42)),
        ];
        for (lower, expected) in cases {
            assert_eq!(Error::from(lower), expected);
        }
        // `ResultOutOfRange` is a client-side decode failure, never a kernel
        // result; it must not accidentally alias a stable kernel error.
        assert_eq!(
            Error::from(SyscallError::ResultOutOfRange),
            Error::Unknown(-1)
        );
    }

    #[test]
    fn open_options_encode_the_abi_flag_bits() {
        use crate::io::OpenOptions;
        assert_eq!(OpenOptions::new().flags(), 0);
        assert_eq!(
            OpenOptions::new().writable(true).flags(),
            rustix_user::OPEN_FLAG_WRITE
        );
        assert_eq!(
            OpenOptions::new()
                .writable(true)
                .create(true)
                .truncate(true)
                .flags(),
            rustix_user::OPEN_FLAG_WRITE
                | rustix_user::OPEN_FLAG_CREATE
                | rustix_user::OPEN_FLAG_TRUNCATE
        );
        assert_eq!(
            OpenOptions::new().truncate(true).validate(),
            Err(Error::InvalidArgument)
        );
        assert!(OpenOptions::new()
            .writable(true)
            .truncate(true)
            .validate()
            .is_ok());
        assert_eq!(
            OpenOptions::new()
                .writable(true)
                .create(true)
                .append(true)
                .flags(),
            rustix_user::OPEN_FLAG_WRITE
                | rustix_user::OPEN_FLAG_CREATE
                | rustix_user::OPEN_FLAG_APPEND
        );
        assert_eq!(
            OpenOptions::new().append(true).validate(),
            Err(Error::InvalidArgument)
        );
        assert_eq!(
            OpenOptions::new()
                .writable(true)
                .truncate(true)
                .append(true)
                .validate(),
            Err(Error::InvalidArgument)
        );
    }

    #[test]
    fn path_buffer_bounds_and_terminates_paths() {
        use super::path_buffer;
        let (buffer, len) = path_buffer("/home/rustix/notes.txt").unwrap();
        assert_eq!(len, 22);
        assert_eq!(&buffer[..len + 1], b"/home/rustix/notes.txt\0");
        assert_eq!(path_buffer(""), Err(Error::InvalidArgument));
        assert_eq!(path_buffer("a\0b"), Err(Error::InvalidArgument));
        let too_long = [b'a'; rustix_user::MAX_PATH_BYTES + 1];
        let too_long = core::str::from_utf8(&too_long).unwrap();
        assert_eq!(path_buffer(too_long), Err(Error::InvalidArgument));
        let at_limit = [b'a'; rustix_user::MAX_PATH_BYTES];
        let at_limit = core::str::from_utf8(&at_limit).unwrap();
        assert!(path_buffer(at_limit).is_ok());
    }

    #[test]
    fn error_display_never_panics() {
        let mut output = [0u8; 32];
        struct Buffer<'a> {
            bytes: &'a mut [u8],
            length: usize,
        }
        impl core::fmt::Write for Buffer<'_> {
            fn write_str(&mut self, text: &str) -> core::fmt::Result {
                self.bytes[self.length..self.length + text.len()].copy_from_slice(text.as_bytes());
                self.length += text.len();
                Ok(())
            }
        }
        for error in [
            Error::InvalidArgument,
            Error::Fault,
            Error::Unknown(i64::MIN),
        ] {
            let mut buffer = Buffer {
                bytes: &mut output,
                length: 0,
            };
            let rendered = core::fmt::write(&mut buffer, format_args!("{error}"));
            assert!(rendered.is_ok());
            assert!(buffer.length > 0);
        }
    }
}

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
/// `docs/architecture/syscall-abi.md`. This type deliberately has no file,
/// path, or permission variants yet because the kernel ABI has no file calls.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    InvalidArgument,
    BadFileDescriptor,
    Fault,
    OutOfMemory,
    NoChild,
    Interrupted,
    Io,
    NotImplemented,
    ArgumentListTooLong,
    Overflow,
    NotSupported,
    TooManyOpenFiles,
    NotFound,
    IsDirectory,
    PermissionDenied,
    NoSpace,
    NotDirectory,
    AlreadyExists,
    Unknown(i64),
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
            rustix_user::SyscallError::NotImplemented => Error::NotImplemented,
            rustix_user::SyscallError::ArgumentListTooLong => Error::ArgumentListTooLong,
            rustix_user::SyscallError::Overflow => Error::Overflow,
            rustix_user::SyscallError::NotSupported => Error::NotSupported,
            rustix_user::SyscallError::TooManyOpenFiles => Error::TooManyOpenFiles,
            rustix_user::SyscallError::NotFound => Error::NotFound,
            rustix_user::SyscallError::IsDirectory => Error::IsDirectory,
            rustix_user::SyscallError::PermissionDenied => Error::PermissionDenied,
            rustix_user::SyscallError::NoSpace => Error::NoSpace,
            rustix_user::SyscallError::NotDirectory => Error::NotDirectory,
            rustix_user::SyscallError::AlreadyExists => Error::AlreadyExists,
            rustix_user::SyscallError::ResultOutOfRange => Error::Unknown(-1),
            rustix_user::SyscallError::Unknown(code) => Error::Unknown(code),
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
            Error::NotImplemented => "not implemented",
            Error::ArgumentListTooLong => "argument list too long",
            Error::Overflow => "overflow",
            Error::NotSupported => "not supported",
            Error::TooManyOpenFiles => "too many open files",
            Error::NotFound => "no such file or directory",
            Error::IsDirectory => "is a directory",
            Error::PermissionDenied => "permission denied",
            Error::NoSpace => "no space left on device",
            Error::NotDirectory => "not a directory",
            Error::AlreadyExists => "file already exists",
            Error::Unknown(_) => "unknown syscall error",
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

    /// Read currently available terminal input from descriptor 0 without
    /// blocking: returns the queued serial bytes (possibly `0`), never
    /// waiting for future input.
    pub fn read_terminal(buffer: &mut [u8]) -> Result<usize, Error> {
        rustix_user::read(super::STDIN, buffer).map_err(Error::from)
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
    /// is read-only; `truncate` requires `writable`.
    #[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
    pub struct OpenOptions {
        writable: bool,
        create: bool,
        truncate: bool,
    }

    impl OpenOptions {
        pub const fn new() -> Self {
            Self {
                writable: false,
                create: false,
                truncate: false,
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

        pub(crate) fn flags(self) -> u64 {
            (self.writable as u64 * rustix_user::OPEN_FLAG_WRITE)
                | (self.create as u64 * rustix_user::OPEN_FLAG_CREATE)
                | (self.truncate as u64 * rustix_user::OPEN_FLAG_TRUNCATE)
        }

        pub(crate) fn validate(self) -> Result<(), Error> {
            if self.truncate && !self.writable {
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
        use super::fmt_to;
        use crate::Error;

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

/// Process entry, exit, and child-process operations backed by implemented
/// kernel services.
pub mod process {
    use super::{Error, ABI_VERSION, DEFAULT_STACK_PAGES};

    /// A process identifier assigned by the kernel. Zero is never a user PID.
    #[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
    pub struct ProcessId(u64);

    impl ProcessId {
        pub const fn get(self) -> u64 {
            self.0
        }
    }

    /// Exit the current process with `status`. This function never returns.
    pub fn exit(status: i32) -> ! {
        rustix_user::exit(status)
    }

    /// Run `main`, exiting with its return value as the process status.
    ///
    /// The kernel ABI version is checked first. If discovery fails or the
    /// version does not match the `rustix-user` version this SDK was built
    /// against, the process exits with status 126 without running `main`, so
    /// an application never executes against an unknown ABI.
    pub fn run_app(main: fn() -> i32) -> ! {
        check_abi_or_exit();
        exit(main())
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
        argv: [&'a str; rustix_user::MAX_INITIAL_ARGS],
        argc: usize,
        envp: [&'a str; rustix_user::MAX_INITIAL_ARGS],
        envc: usize,
    }

    impl<'a> InitialArgs<'a> {
        pub fn argv(&self) -> &[&'a str] {
            &self.argv[..self.argc]
        }

        pub fn envp(&self) -> &[&'a str] {
            &self.envp[..self.envc]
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
        let mut argv = [""; rustix_user::MAX_INITIAL_ARGS];
        for (slot, entry) in argv.iter_mut().take(argc).enumerate() {
            // SAFETY: Kernel layout guarantees argv_ptr[i] is a valid
            // NUL-terminated string in this process's own stack.
            let pointer = unsafe { argv_ptr.add(slot).read() };
            *entry = unsafe { stack_string(pointer) };
        }
        let mut envp = [""; rustix_user::MAX_INITIAL_ARGS];
        let mut envc = 0usize;
        while envc < rustix_user::MAX_INITIAL_ARGS {
            // SAFETY: Env array is NULL-terminated by the kernel layout.
            let pointer = unsafe { envp_ptr.add(envc).read() };
            if pointer.is_null() {
                break;
            }
            envp[envc] = unsafe { stack_string(pointer) };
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

    /// Spawn a child from a complete static ELF image held in user memory.
    ///
    /// The kernel copies and validates the image before returning, so the
    /// caller may unmap its buffer immediately. `stack_pages` must be in
    /// `1..=16`. Filesystem-backed spawn by path is not implemented yet and is
    /// deliberately not exposed here.
    pub fn spawn_image(image: &[u8], stack_pages: usize) -> Result<ProcessId, Error> {
        rustix_user::spawn(image, stack_pages)
            .map(ProcessId)
            .map_err(Error::from)
    }

    /// Spawn an image with [`DEFAULT_STACK_PAGES`] initial stack pages.
    pub fn spawn_image_default_stack(image: &[u8]) -> Result<ProcessId, Error> {
        spawn_image(image, DEFAULT_STACK_PAGES)
    }

    /// Replace the calling process's image with a static ELF from user memory.
    ///
    /// On success this call never returns; the same PID, descriptors, and
    /// parent continue in the new image with a fresh zero-filled stack. On
    /// failure the original image keeps running and the error is returned.
    pub fn exec_image(
        image: &[u8],
        stack_pages: usize,
    ) -> Result<core::convert::Infallible, Error> {
        rustix_user::exec(image, stack_pages).map_err(Error::from)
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

    /// Spawn a file with [`DEFAULT_STACK_PAGES`] initial stack pages.
    pub fn spawn_path_default_stack(path: &str) -> Result<ProcessId, Error> {
        spawn_path(path, DEFAULT_STACK_PAGES)
    }

    /// Replace the calling process's image with an ELF file at `path`
    /// (syscall 15, ABI v1.2). On success this never returns, like
    /// [`Self::exec_image`].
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

    /// Wait for `child`, returning its PID and signed 32-bit exit status.
    ///
    /// The kernel blocks until a matching child in the bounded task set exits
    /// and copies the status out before reaping the child.
    pub fn wait_child(child: ProcessId) -> Result<(ProcessId, i32), Error> {
        let mut status = 0i32;
        let waited = rustix_user::wait(child.get(), Some(&mut status))?;
        Ok((ProcessId(waited), status))
    }

    #[cfg(test)]
    mod tests {
        use super::{InitialArgs, ProcessId};

        #[test]
        fn process_id_preserves_the_kernel_value() {
            assert_eq!(ProcessId(42).get(), 42);
        }

        #[test]
        fn initial_args_expose_argv_and_env_lookup() {
            let args = InitialArgs {
                argv: [
                    "rustix-hello",
                    "from-path",
                    "",
                    "",
                    "",
                    "",
                    "",
                    "",
                    "",
                    "",
                    "",
                    "",
                    "",
                    "",
                    "",
                    "",
                ],
                argc: 2,
                envp: [
                    "HELLO_FS=1",
                    "PATH=/usr/bin",
                    "",
                    "",
                    "",
                    "",
                    "",
                    "",
                    "",
                    "",
                    "",
                    "",
                    "",
                    "",
                    "",
                    "",
                ],
                envc: 2,
            };
            assert_eq!(args.argv(), &["rustix-hello", "from-path"]);
            assert_eq!(args.env("HELLO_FS"), Some("1"));
            assert_eq!(args.env("PATH"), Some("/usr/bin"));
            assert_eq!(args.env("MISSING"), None);
            assert_eq!(args.envp().len(), 2);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Error, ABI_VERSION};

    #[test]
    fn abi_version_matches_the_lower_level_runtime() {
        assert_eq!(ABI_VERSION, rustix_user::ABI_VERSION);
        assert_eq!(ABI_VERSION, 0x0001_0003);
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
            (SyscallError::NotImplemented, Error::NotImplemented),
            (
                SyscallError::ArgumentListTooLong,
                Error::ArgumentListTooLong,
            ),
            (SyscallError::Overflow, Error::Overflow),
            (SyscallError::NotSupported, Error::NotSupported),
            (SyscallError::TooManyOpenFiles, Error::TooManyOpenFiles),
            (SyscallError::NotFound, Error::NotFound),
            (SyscallError::IsDirectory, Error::IsDirectory),
            (SyscallError::PermissionDenied, Error::PermissionDenied),
            (SyscallError::NoSpace, Error::NoSpace),
            (SyscallError::NotDirectory, Error::NotDirectory),
            (SyscallError::AlreadyExists, Error::AlreadyExists),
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

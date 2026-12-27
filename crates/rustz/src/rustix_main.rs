#![no_std]
#![no_main]

//! Rustix-targeted, no_std `rustz` binary.
//!
//! This is the same compiler pipeline and command-line driver as the hosted
//! CLI (`rustz <input.rs> [-o <output>]`), but every file and console
//! operation goes through the versioned Rustix `int 0x80` syscall ABI via
//! `rustix_user`: `open` (12), `read` (13), `write` (2), and `close` (6).
//! The compiler core and `rustz::cli` contain no `std`; only the hosted
//! `driver.rs` shim does.
//!
//! Compiled by the kernel build script against the target-built `rustz` and
//! `rustix_user` rlibs and embedded by the opt-in `probe-rustz` init.

extern crate alloc;

mod rustix_allocator;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::ffi::{c_char, CStr};
use core::panic::PanicInfo;

use rustix_allocator::RustixBumpAllocator;
use rustz::cli::{run, DriverIo};

#[global_allocator]
static ALLOCATOR: RustixBumpAllocator = RustixBumpAllocator::new();

#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    rustix_user::panic_exit(info)
}

#[unsafe(no_mangle)]
#[unsafe(naked)]
pub unsafe extern "C" fn _start() -> ! {
    core::arch::naked_asm!("mov rdi, rsp", "call {entry}", "ud2", entry = sym rustz_rustix_entry)
}

#[unsafe(no_mangle)]
pub extern "C" fn rustz_rustix_entry(entry_rsp: *const usize) -> ! {
    match rustix_user::abi_version() {
        Ok(version) if version == rustix_user::ABI_VERSION => {}
        _ => rustix_user::exit(126),
    }
    // SAFETY: entry_rsp is the untouched entry stack pointer captured in
    // `_start` before any call pushed a return address.
    let (argc, argv, _envp) = unsafe { rustix_user::initial_stack_args_at(entry_rsp) };
    let argc = argc.min(rustix_user::MAX_INITIAL_ARGS);
    let mut argv_storage: [&'static str; rustix_user::MAX_INITIAL_ARGS] =
        [""; rustix_user::MAX_INITIAL_ARGS];
    for (slot, storage) in argv_storage.iter_mut().take(argc).enumerate() {
        // SAFETY: the kernel argv layout guarantees argv[slot] is a
        // NUL-terminated string in this process's own initial stack, which
        // stays valid for the process lifetime.
        let bytes: &'static CStr =
            unsafe { CStr::from_ptr(argv.add(slot).read() as *const c_char) };
        match bytes.to_str() {
            Ok(text) => *storage = text,
            Err(_) => {
                let _ = rustix_user::write_all(
                    rustix_user::STDERR,
                    b"error: arguments are not valid UTF-8\n",
                );
                rustix_user::exit(2);
            }
        }
    }
    let arguments: &[&str] = if argc > 1 {
        &argv_storage[1..argc]
    } else {
        &[]
    };
    let mut io = RustixIo;
    let status = run(arguments, &mut io);
    rustix_user::exit(status);
}

/// A NUL-terminated path buffer bounded by `rustix_user::MAX_PATH_BYTES`.
struct PathBuffer {
    bytes: [u8; rustix_user::MAX_PATH_BYTES + 1],
    length: usize,
}

impl PathBuffer {
    fn from_path(path: &str) -> Result<Self, String> {
        let path_bytes = path.as_bytes();
        if path_bytes.is_empty() {
            return Err(String::from("empty path"));
        }
        if path_bytes.len() > rustix_user::MAX_PATH_BYTES {
            return Err(String::from("path is too long"));
        }
        if path_bytes.contains(&0) {
            return Err(String::from("path contains a NUL byte"));
        }
        let mut buffer = Self {
            bytes: [0u8; rustix_user::MAX_PATH_BYTES + 1],
            length: path_bytes.len(),
        };
        buffer.bytes[..path_bytes.len()].copy_from_slice(path_bytes);
        Ok(buffer)
    }

    fn as_c_str(&self) -> &CStr {
        CStr::from_bytes_with_nul(&self.bytes[..self.length + 1])
            .expect("path buffer is NUL-terminated")
    }
}

/// Largest single source/module file the on-Rustix driver will read. The
/// bump allocator retains every mapping until exit, so unbounded reads could
/// exhaust the process address space; source files are far smaller in practice.
const MAX_FILE_BYTES: usize = 8 * 1024 * 1024;

/// `DriverIo` over the Rustix syscall ABI (`open`/`read`/`write`/`close`).
struct RustixIo;

impl DriverIo for RustixIo {
    fn read_file(&mut self, path: &str, out: &mut Vec<u8>) -> Result<(), String> {
        let path = PathBuffer::from_path(path)?;
        let descriptor =
            rustix_user::open(path.as_c_str(), 0).map_err(|error| format!("{error:?}"))?;
        let mut buffer = [0u8; rustix_user::MAX_READ_BYTES];
        let base = out.len();
        loop {
            match rustix_user::read(descriptor, &mut buffer) {
                Ok(0) => break,
                Ok(count) => {
                    out.extend_from_slice(&buffer[..count]);
                    if out.len() - base > MAX_FILE_BYTES {
                        let _ = rustix_user::close(descriptor);
                        return Err(String::from("file is too large"));
                    }
                }
                Err(error) => {
                    let _ = rustix_user::close(descriptor);
                    return Err(format!("{error:?}"));
                }
            }
        }
        rustix_user::close(descriptor).map_err(|error| format!("{error:?}"))?;
        Ok(())
    }

    fn write_file(&mut self, path: &str, bytes: &[u8]) -> Result<(), String> {
        let path = PathBuffer::from_path(path)?;
        let flags = rustix_user::OPEN_FLAG_WRITE
            | rustix_user::OPEN_FLAG_CREATE
            | rustix_user::OPEN_FLAG_TRUNCATE;
        let descriptor =
            rustix_user::open(path.as_c_str(), flags).map_err(|error| format!("{error:?}"))?;
        let write_result =
            rustix_user::write_all(descriptor, bytes).map_err(|error| format!("{error:?}"));
        let close_result = rustix_user::close(descriptor).map_err(|error| format!("{error:?}"));
        write_result?;
        close_result
    }

    fn write_stdout(&mut self, text: &str) {
        let _ = rustix_user::write_all(rustix_user::STDOUT, text.as_bytes());
    }

    fn write_stderr(&mut self, text: &str) {
        let _ = rustix_user::write_all(rustix_user::STDERR, text.as_bytes());
    }
}

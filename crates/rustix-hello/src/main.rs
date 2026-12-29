#![no_std]
#![no_main]

//! Standalone `librustix` sample application (Milestone 6 groundwork).
//!
//! This crate is the reproducible standalone-app example: it depends only on
//! the `librustix` SDK crate (which in turn depends on the lower-level
//! `rustix-user` wrappers), never on kernel internals, and it builds outside
//! the kernel build with `just sdk-build` from the repository root. The
//! recipe sets `RUSTFLAGS` explicitly because the repository-root cargo
//! config carries kernel-only flags that must not apply to Ring 3 images;
//! see `docs/development/userspace.md` for the full command.
//!
//! The kernel's `build.rs` also compiles this same source as QEMU payloads
//! (including an exec-by-path variant), so the artifacts exercised in QEMU
//! and the standalone cargo artifact share one source, entry contract, and
//! linker layout. Launch paths exercised from init include spawn from
//! memory, spawn by path with argv/environment, executable search, and
//! exec-by-path replacement.

extern crate alloc;

use alloc::boxed::Box;
use alloc::vec::Vec;
#[cfg(not(test))]
use core::panic::PanicInfo;

#[global_allocator]
static ALLOCATOR: librustix::UserAllocator = librustix::UserAllocator::new();

/// Entry stub: a normal Rust `_start` body runs only after a compiler
/// prologue has already moved `rsp`, which would hide the kernel argv
/// layout. This naked stub captures the untouched entry `rsp` into the
/// first argument register before any call.
#[unsafe(no_mangle)]
#[unsafe(naked)]
pub unsafe extern "C" fn _start() -> ! {
    core::arch::naked_asm!("mov rdi, rsp", "call {start}", "ud2", start = sym rustix_hello_start)
}

#[unsafe(no_mangle)]
pub extern "C" fn rustix_hello_start(entry_rsp: *const usize) -> ! {
    // black_box keeps the exec branch from const-folding the fallback below
    // into unreachable code (which would GC app_main and the data segment).
    if core::hint::black_box(cfg!(rustix_hello_exec_probe)) {
        // Execer variant: replace this image with the installed hello binary
        // by path+argv; success never returns here.
        match librustix::process::exec_path_argv(
            "/usr/bin/rustix-hello",
            &["rustix-hello", "via-exec"],
            &["HELLO_EXEC=1"],
            2,
        ) {
            Ok(infallible) => match infallible {},
            Err(_) => librustix::process::exit(31),
        }
    }
    // SAFETY: entry_rsp is the untouched stack pointer from the naked stub.
    unsafe { librustix::process::run_app_with_args_at(entry_rsp, app_main) }
}

fn app_main(args: librustix::process::InitialArgs<'_>) -> i32 {
    // SDK entry already verified the ABI version before calling us; report it
    // through the SDK surface so the QEMU smoke proves discovery end to end.
    match librustix::abi_version() {
        Ok(version) if version == librustix::ABI_VERSION => {}
        _ => return 21,
    };
    #[cfg(rustix_hello_sudo_probe)]
    if let [username, password] = args.operands() {
        return run_sudo_probe(username, password);
    }
    librustix::println!("rustix-hello: standalone SDK application entered ring 3");
    if args.argv().len() > 1 {
        librustix::println!("rustix-hello: argv1={}", args.argv()[1]);
    }
    if let Some(value) = args.env("HELLO_FS") {
        librustix::println!("rustix-hello: env HELLO_FS={value}");
    }
    if let Some(value) = args.env("HELLO_EXEC") {
        librustix::println!("rustix-hello: env HELLO_EXEC={value}");
    }

    // Exercise the opt-in SDK allocator with allocation-based collection.
    let values: Vec<u32> = (0..32).collect();
    let boxed = Box::new(values.iter().map(|value| u64::from(*value)).sum::<u64>());
    if *boxed != 496 || values.len() != 32 {
        librustix::eprintln!("rustix-hello: allocator round-trip failed");
        return 22;
    }
    drop(values);
    drop(boxed);

    librustix::println!("rustix-hello: SDK print, allocator, and ABI checks passed");
    24
}

#[cfg(rustix_hello_sudo_probe)]
fn run_sudo_probe(username: &str, password: &str) -> i32 {
    if password.is_empty()
        || password.len() > 128
        || !password.bytes().all(|byte| byte.is_ascii_alphanumeric())
    {
        return 52;
    }
    let mut wrong_password = Vec::with_capacity(password.len());
    wrong_password.extend_from_slice(password.as_bytes());
    wrong_password[0] = if wrong_password[0] == b'0' {
        b'1'
    } else {
        b'0'
    };
    let Ok(wrong_password) = core::str::from_utf8(&wrong_password) else {
        return 52;
    };
    match librustix::process::sudo_exec(
        wrong_password,
        "/usr/bin/rustix-hello",
        &["rustix-hello", "via-sudo"],
        &["HELLO_SUDO=1"],
        2,
    ) {
        Err(librustix::Error::PermissionDenied) => {
            let _ = librustix::println!("rustix-hello-sudo: wrong password denied");
        }
        Ok(infallible) => match infallible {},
        Err(_) => return 52,
    }
    if librustix::process::login(username, password).is_err() {
        return 53;
    }
    match librustix::process::sudo_exec(
        password,
        "/usr/bin/rustix-hello",
        &["rustix-hello", "via-sudo"],
        &["HELLO_SUDO=1"],
        2,
    ) {
        Ok(infallible) => match infallible {},
        Err(_) => 54,
    }
}

#[cfg(not(test))]
#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    librustix::process::panic_exit(info)
}

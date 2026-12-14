#![no_std]
#![no_main]

//! `mv` utility (Milestone 6b, rename-based since ABI 1.10): move one
//! file or directory with the kernel `rename` syscall. Semantics: a
//! directory destination joins the source basename, and an existing
//! target is never overwritten (the kernel rename is non-replacing).
//! Installed as `/usr/bin/mv`; exit status is 0 on success, 1 on
//! failure, 2 on usage errors.

#[cfg(not(test))]
use core::panic::PanicInfo;

librustix::app_entry!(rustix_mv_start);

fn app_main(args: librustix::process::InitialArgs<'_>) -> i32 {
    let operands = args.operands();
    if operands.len() != 2 {
        let _ = librustix::eprintln!("mv: usage: mv SOURCE DEST");
        return 2;
    }
    match move_entry(operands[0], operands[1]) {
        Ok(()) => 0,
        Err(error) => {
            let _ = librustix::eprintln!("mv: {}: {error}", operands[0]);
            1
        }
    }
}

/// Rename `source` to `destination` (directory destinations join the
/// source basename). The identical-path spelling is refused before the
/// syscall; aliasing spellings (`./x` vs `x`) resolve inside the kernel
/// rename, which treats a rename onto itself as a no-op.
fn move_entry(source: &str, destination: &str) -> Result<(), librustix::Error> {
    if source == destination {
        return Err(librustix::Error::InvalidArgument);
    }
    // The source must exist; its kind does not matter (files and
    // directories both rename, subject to the kernel's cycle check).
    let _ = librustix::io::stat(source)?;
    let mut joined = [0u8; 512];
    let effective: &str = match librustix::io::stat(destination) {
        Ok(stat) if stat.is_directory => {
            librustix::io::join_path_into(destination, librustix::io::basename(source), &mut joined)
                .ok_or(librustix::Error::TooBig)?
        }
        _ => destination,
    };
    if effective == source {
        return Err(librustix::Error::InvalidArgument);
    }
    librustix::process::rename(source, effective)
}

#[cfg(not(test))]
#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    librustix::process::panic_exit(info)
}

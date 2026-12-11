#![no_std]
#![no_main]

//! `mv` utility (Milestone 6b): move one file by streaming copy + unlink
//! (the kernel has no rename syscall yet). Semantics mirror the former shell
//! builtin: a directory destination joins the source basename, and an
//! existing target is never overwritten. Installed as `/usr/bin/mv`; exit
//! status is 0 on success, 1 on failure, 2 on usage errors.

use core::panic::PanicInfo;

librustix::app_entry!(rustix_mv_start);

fn app_main(args: librustix::process::InitialArgs<'_>) -> i32 {
    let operands = args.operands();
    if operands.len() != 2 {
        let _ = librustix::eprintln!("mv: usage: mv SOURCE DEST");
        return 2;
    }
    match move_file(operands[0], operands[1]) {
        Ok(()) => 0,
        Err(error) => {
            let _ = librustix::eprintln!("mv: {}: {error}", operands[0]);
            1
        }
    }
}

/// Copy `source` to `destination` (directory destinations join the source
/// basename), refusing an existing target, then unlink the source. The
/// identical-path case is refused before truncating anything; aliasing
/// spellings (`./x` vs `x`) are not detected.
fn move_file(source: &str, destination: &str) -> Result<(), librustix::Error> {
    if source == destination {
        return Err(librustix::Error::InvalidArgument);
    }
    let source_stat = librustix::io::stat(source)?;
    if source_stat.is_directory {
        return Err(librustix::Error::IsDirectory);
    }
    // Compute the effective destination here because the source unlink
    // after a successful copy must target the original source path, and
    // a directory destination resolves to the joined path first.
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
    // `copy_file` streams in bounded chunks internally (the userspace
    // shell launches externals with 4 pages).
    librustix::io::copy_file(
        source,
        effective,
        librustix::io::CopyOptions {
            refuse_existing: true,
        },
    )?;
    librustix::io::unlink(source)
}

#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    librustix::process::panic_exit(info)
}

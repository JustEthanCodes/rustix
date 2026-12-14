#![no_std]
#![no_main]

//! `cp` utility (Milestone 6b): copy one file. If the destination operand
//! names an existing directory, the copy lands inside it under the source
//! basename; otherwise the destination is created or truncated. The copy
//! streams in bounded chunks, so files larger than the shell's buffer limit
//! still work. Installed as `/usr/bin/cp`; exit status is 0 on success, 1 on
//! failure, 2 on usage errors.

#[cfg(not(test))]
use core::panic::PanicInfo;

librustix::app_entry!(rustix_cp_start);

fn app_main(args: librustix::process::InitialArgs<'_>) -> i32 {
    let operands = args.operands();
    if operands.len() != 2 {
        let _ = librustix::eprintln!("cp: usage: cp SOURCE DEST");
        return 2;
    }
    // `copy_file` streams in bounded chunks internally (the userspace
    // shell launches externals with 4 pages).
    match librustix::io::copy_file(
        operands[0],
        operands[1],
        librustix::io::CopyOptions {
            refuse_existing: false,
        },
    ) {
        Ok(()) => 0,
        Err(error) => {
            let _ = librustix::eprintln!("cp: {}: {error}", operands[0]);
            1
        }
    }
}

#[cfg(not(test))]
#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    librustix::process::panic_exit(info)
}

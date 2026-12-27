#![no_std]
#![no_main]

//! `rmdir` utility (Milestone 6b): remove each operand empty directory.
//! Installed as `/usr/bin/rmdir`; exit status is 0 on success, 1 if any
//! operand failed, 2 on usage errors.

#[cfg(not(test))]
use core::panic::PanicInfo;

librustix::app_entry!(rustix_rmdir_start);

fn app_main(args: librustix::process::InitialArgs<'_>) -> i32 {
    librustix::process::for_each_operand("rmdir", args.operands(), "missing operand", |path| {
        librustix::io::rmdir(path)
    })
}

#[cfg(not(test))]
#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    librustix::process::panic_exit(info)
}

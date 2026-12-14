#![no_std]
#![no_main]

//! `mkdir` utility (Milestone 6b): create each operand directory. Installed
//! as `/usr/bin/mkdir`; exit status is 0 on success, 1 if any operand
//! failed, 2 on usage errors.

#[cfg(not(test))]
use core::panic::PanicInfo;

librustix::app_entry!(rustix_mkdir_start);

fn app_main(args: librustix::process::InitialArgs<'_>) -> i32 {
    librustix::process::for_each_operand("mkdir", args.operands(), "missing operand", |path| {
        librustix::process::mkdir(path)
    })
}

#[cfg(not(test))]
#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    librustix::process::panic_exit(info)
}

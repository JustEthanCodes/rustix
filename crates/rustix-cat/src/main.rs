#![no_std]
#![no_main]

//! `cat` utility (Milestone 6b): stream each file operand to stdout in
//! bounded chunks. Installed as `/usr/bin/cat`; the userspace shell finds it
//! through `PATH`. Exit status is 0 on success, 1 if any operand failed, 2
//! on usage errors.

#[cfg(not(test))]
use core::panic::PanicInfo;

librustix::app_entry!(rustix_cat_start);

fn app_main(args: librustix::process::InitialArgs<'_>) -> i32 {
    librustix::process::for_each_operand("cat", args.operands(), "missing file operand", |path| {
        if librustix::io::stat(path)?.is_directory {
            return Err(librustix::Error::IsDirectory);
        }
        librustix::io::copy_to_stdout(path)
    })
}

#[cfg(not(test))]
#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    librustix::process::panic_exit(info)
}

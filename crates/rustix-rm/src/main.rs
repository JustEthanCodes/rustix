#![no_std]
#![no_main]

//! `rm` utility (Milestone 6b): remove each operand file. Directories are
//! refused (use `rmdir`); there is no `-r`. Installed as `/usr/bin/rm`;
//! exit status is 0 on success, 1 if any operand failed, 2 on usage errors.

#[cfg(not(test))]
use core::panic::PanicInfo;

librustix::app_entry!(rustix_rm_start);

fn app_main(args: librustix::process::InitialArgs<'_>) -> i32 {
    librustix::process::for_each_operand("rm", args.operands(), "missing operand", |path| {
        librustix::io::unlink(path)
    })
}

#[cfg(not(test))]
#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    librustix::process::panic_exit(info)
}

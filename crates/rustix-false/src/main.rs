#![no_std]
#![no_main]

//! `false` utility: exit with status 1 (operands are ignored, matching the
//! usual shell-script idiom). Installed as `/usr/bin/false`.

#[cfg(not(test))]
use core::panic::PanicInfo;

librustix::app_entry!(rustix_false_start);

fn app_main(_args: librustix::process::InitialArgs<'_>) -> i32 {
    1
}

#[cfg(not(test))]
#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    librustix::process::panic_exit(info)
}

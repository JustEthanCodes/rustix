#![no_std]
#![no_main]

//! `true` utility: exit with status 0 (operands are ignored, matching the
//! usual shell-script idiom). Installed as `/usr/bin/true`.

#[cfg(not(test))]
use core::panic::PanicInfo;

librustix::app_entry!(rustix_true_start);

fn app_main(_args: librustix::process::InitialArgs<'_>) -> i32 {
    0
}

#[cfg(not(test))]
#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    librustix::process::panic_exit(info)
}

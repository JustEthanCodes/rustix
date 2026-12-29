#![no_std]
#![no_main]

//! `reboot` utility (Milestone 6b): ask the kernel to flush writable mounts
//! and reboot via the validated FADT System-I/O reset register. Root
//! callers only — administrators use `sudo reboot`. Installed as
//! `/usr/bin/reboot`; on success the machine resets, so a return here is
//! always an error report.

#[cfg(not(test))]
use core::panic::PanicInfo;

librustix::app_entry!(rustix_reboot_start);

fn app_main(_args: librustix::process::InitialArgs<'_>) -> i32 {
    match librustix::process::reboot() {
        Err(error) => {
            let _ = librustix::eprintln!("reboot: {error}");
            1
        }
        // Success never returns (the machine powers off / resets).
        Ok(infallible) => match infallible {},
    }
}

#[cfg(not(test))]
#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    librustix::process::panic_exit(info)
}

#![no_std]
#![no_main]

//! `shutdown` utility (Milestone 6b): ask the kernel to flush writable
//! mounts and power off via ACPI S5. Root callers only — administrators use
//! `sudo shutdown`. Installed as `/usr/bin/shutdown`; on success the machine
//! powers off (or halts if the platform ignores the request), so a return
//! here is always an error report.

#[cfg(not(test))]
use core::panic::PanicInfo;

librustix::app_entry!(rustix_shutdown_start);

fn app_main(_args: librustix::process::InitialArgs<'_>) -> i32 {
    match librustix::process::shutdown() {
        Err(error) => {
            let _ = librustix::eprintln!("shutdown: {error}");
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

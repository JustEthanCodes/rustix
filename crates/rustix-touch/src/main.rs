#![no_std]
#![no_main]

//! `touch` utility (Milestone 6b): create each operand file if it does not
//! exist (existing files are left untouched; there is no timestamp tracking
//! yet). Installed as `/usr/bin/touch`; exit status is 0 on success, 1 if
//! any operand failed, 2 on usage errors.

#[cfg(not(test))]
use core::panic::PanicInfo;

librustix::app_entry!(rustix_touch_start);

fn app_main(args: librustix::process::InitialArgs<'_>) -> i32 {
    librustix::process::for_each_operand("touch", args.operands(), "missing file operand", |path| {
        let file = librustix::io::open(
            path,
            librustix::io::OpenOptions::new()
                .writable(true)
                .create(true),
        )?;
        let _ = file.close();
        Ok(())
    })
}

#[cfg(not(test))]
#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    librustix::process::panic_exit(info)
}

#![no_std]
#![no_main]

//! `cat` utility (Milestone 6b): stream each file operand to stdout in
//! bounded chunks; `-` reads descriptor 0 until EOF. Because terminal input
//! has no EOF signal, the stdin form is intended for pipes. Installed as
//! `/usr/bin/cat`; the userspace shell finds it through `PATH`. Exit status
//! is 0 on success, 1 if any operand failed, 2 on usage errors.

#[cfg(not(test))]
use core::panic::PanicInfo;

librustix::app_entry!(rustix_cat_start);

fn app_main(args: librustix::process::InitialArgs<'_>) -> i32 {
    librustix::process::for_each_operand("cat", args.operands(), "missing file operand", |path| {
        if path == "-" {
            return copy_stdin_to_stdout();
        }
        if librustix::io::stat(path)?.is_directory {
            return Err(librustix::Error::IsDirectory);
        }
        librustix::io::copy_to_stdout(path)
    })
}

fn copy_stdin_to_stdout() -> Result<(), librustix::Error> {
    let mut chunk = [0u8; 1024];
    loop {
        match librustix::io::read_stdin(&mut chunk) {
            Ok(0) => return Ok(()),
            Ok(count) => librustix::io::write_stdout_retry(&chunk[..count])?,
            Err(librustix::Error::WouldBlock) => {
                librustix::process::sleep_nanos(10_000_000)?;
            }
            Err(error) => return Err(error),
        }
    }
}

#[cfg(not(test))]
#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    librustix::process::panic_exit(info)
}

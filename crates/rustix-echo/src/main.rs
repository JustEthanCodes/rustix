#![no_std]
#![no_main]

//! `echo` utility (Milestone 6b): print operands joined by single spaces
//! (a leading `-n` operand suppresses the trailing newline). Installed as
//! `/usr/bin/echo`; exit status is 0 on success, 1 on output failure.

#[cfg(not(test))]
use core::panic::PanicInfo;

librustix::app_entry!(rustix_echo_start);

fn app_main(args: librustix::process::InitialArgs<'_>) -> i32 {
    let mut operands: &[&str] = args.operands();
    let mut newline = true;
    if operands.first() == Some(&"-n") {
        operands = &operands[1..];
        newline = false;
    }
    let mut result = Ok(());
    for (index, word) in operands.iter().enumerate() {
        if index > 0 {
            result = librustix::io::write_stdout(b" ");
        }
        if result.is_ok() {
            result = librustix::io::write_stdout(word.as_bytes());
        }
        if result.is_err() {
            break;
        }
    }
    if result.is_ok() && newline {
        result = librustix::io::write_stdout(b"\n");
    }
    match result {
        Ok(()) => 0,
        Err(error) => {
            let _ = librustix::eprintln!("echo: {error}");
            1
        }
    }
}

#[cfg(not(test))]
#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    librustix::process::panic_exit(info)
}

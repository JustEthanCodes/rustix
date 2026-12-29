#![no_std]
#![no_main]

//! `printenv` utility: with no operand print the whole environment (like
//! `env`); with one operand print that variable's value, exiting 1
//! without output when it is unset. Installed as `/usr/bin/printenv`;
//! exit status is 0 on success, 1 when the variable is unset, 2 on
//! usage errors.

#[cfg(not(test))]
use core::panic::PanicInfo;

librustix::app_entry!(rustix_printenv_start);

fn app_main(args: librustix::process::InitialArgs<'_>) -> i32 {
    let operands = args.operands();
    match operands {
        [] => {
            for entry in args.envp() {
                let _ = librustix::io::write_sanitized_stdout(entry);
                let _ = librustix::io::write_stdout(b"\n");
            }
            0
        }
        [name] => match args.env(name) {
            Some(value) => {
                let _ = librustix::io::write_sanitized_stdout(value);
                let _ = librustix::io::write_stdout(b"\n");
                0
            }
            None => 1,
        },
        _ => {
            let _ = librustix::eprintln!("printenv: usage: printenv [NAME]");
            2
        }
    }
}

#[cfg(not(test))]
#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    librustix::process::panic_exit(info)
}

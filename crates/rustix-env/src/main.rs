#![no_std]
#![no_main]

//! `env` utility: print the process initial environment, one
//! `KEY=value` entry per line. Running a command under a modified
//! environment is not supported yet (no spawn-with-custom-envp utility
//! form), so operands are a usage error. Installed as `/usr/bin/env`;
//! exit status is 0 on success, 2 on usage errors.

#[cfg(not(test))]
use core::panic::PanicInfo;

librustix::app_entry!(rustix_env_start);

fn app_main(args: librustix::process::InitialArgs<'_>) -> i32 {
    if !args.operands().is_empty() {
        let _ = librustix::eprintln!("env: running a command is not supported");
        return 2;
    }
    for entry in args.envp() {
        let _ = librustix::io::write_sanitized_stdout(entry);
        let _ = librustix::io::write_stdout(b"\n");
    }
    0
}

#[cfg(not(test))]
#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    librustix::process::panic_exit(info)
}

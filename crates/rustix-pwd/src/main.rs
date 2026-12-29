#![no_std]
#![no_main]

//! `pwd` utility: print the process current directory. The userspace
//! shell keeps its own `pwd` builtin; this standalone copy serves
//! qualified-path invocation (`/usr/bin/pwd`) and other parent processes.
//! Installed as `/usr/bin/pwd`; exit status is 0 on success, 1 on failure.

#[cfg(not(test))]
use core::panic::PanicInfo;

librustix::app_entry!(rustix_pwd_start);

fn app_main(_args: librustix::process::InitialArgs<'_>) -> i32 {
    let mut cwd = [0u8; 256];
    match librustix::process::current_dir(&mut cwd) {
        Ok(len) => {
            if let Ok(text) = core::str::from_utf8(&cwd[..len]) {
                let _ = librustix::io::write_sanitized_stdout(text);
                let _ = librustix::io::write_stdout(b"\n");
            }
            0
        }
        Err(error) => {
            let _ = librustix::eprintln!("pwd: {error}");
            1
        }
    }
}

#[cfg(not(test))]
#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    librustix::process::panic_exit(info)
}

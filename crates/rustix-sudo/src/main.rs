#![no_std]
#![no_main]

//! `sudo` utility (Milestone 6b): run a trusted program with root
//! credentials after in-kernel password re-verification (`sudo_exec`,
//! syscall 26). Usage: `sudo PROGRAM [args...]`. Slash-less program names
//! are resolved along `PATH` (default `/usr/bin`); the resolved path must
//! be absolute under `/usr/bin/` or `/bin/` (the kernel enforces the same
//! rule). The password is prompted on stderr and never echoed; the kernel
//! audits every attempt (result=ok and result=fail) to `/var/log/sudo.log`.
//! Installed as `/usr/bin/sudo`. This process is replaced by the target program on
//! success (exec semantics), so exit status comes from the target.

#[cfg(not(test))]
use core::panic::PanicInfo;

librustix::app_entry!(rustix_sudo_start);

fn app_main(args: librustix::process::InitialArgs<'_>) -> i32 {
    let operands: &[&str] = args.operands();
    if operands.is_empty() || operands.len() > 16 {
        let _ = librustix::eprintln!("sudo: usage: sudo PROGRAM [args...]");
        return 2;
    }
    let program = operands[0];
    // Resolve slash-less names along PATH; qualified paths launch as typed.
    let mut storage = [0u8; 256];
    let resolved: &str = if program.contains('/') {
        program
    } else {
        let path_env = args.env("PATH").unwrap_or("/usr/bin");
        let mut probe = |candidate: &str| librustix::io::stat(candidate).is_ok();
        match librustix::process::search_path(program, path_env, &mut storage, &mut probe) {
            Some(len) => match core::str::from_utf8(&storage[..len]) {
                Ok(text) => text,
                Err(_) => return 1,
            },
            None => {
                let _ = librustix::eprintln!("sudo: {program}: command not found");
                return 1;
            }
        }
    };
    if !resolved.starts_with("/usr/bin/") && !resolved.starts_with("/bin/") {
        let _ = librustix::eprintln!("sudo: {resolved}: not a trusted path");
        return 1;
    }
    let user = args.env("USER").unwrap_or("user");
    let _ = librustix::eprint!("[sudo] password for {user}: ");
    let mut password_buffer = [0u8; 128];
    let password_len = librustix::io::read_terminal_line(&mut password_buffer, false);
    let Ok(password) = core::str::from_utf8(&password_buffer[..password_len]) else {
        return 1;
    };
    match librustix::process::sudo_exec(password, resolved, operands, args.envp(), 16) {
        Ok(infallible) => match infallible {},
        Err(error) => {
            let _ = librustix::eprintln!("sudo: {error}");
            1
        }
    }
}

#[cfg(not(test))]
#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    librustix::process::panic_exit(info)
}

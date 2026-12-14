#![no_std]
#![no_main]

//! Rustix login program (Milestone 6b).
//!
//! Prompts for a username and password on the serial terminal, verifies them
//! through the kernel-mediated `login` syscall (the kernel reads
//! `/etc/shadow` itself and adopts the verified identity as this process's
//! credentials on success; this process never opens the shadow file for
//! verification), and on success execs the account's shell by path with the
//! login environment.
//! Password characters are never echoed.

#[cfg(not(test))]
use core::panic::PanicInfo;

librustix::app_entry!(rustix_login_start);

fn app_main(_args: librustix::process::InitialArgs<'_>) -> i32 {
    let mut failures = 0u32;
    loop {
        if librustix::io::write_stdout(b"rustix login: ").is_err() {
            return 40;
        }
        let mut username = [0u8; 128];
        let username_len = librustix::io::read_terminal_line(&mut username, true);
        if username_len == 0 {
            continue;
        }
        if librustix::io::write_stdout(b"Password: ").is_err() {
            return 40;
        }
        let mut password = [0u8; 128];
        let password_len = librustix::io::read_terminal_line(&mut password, false);
        let Ok(name) = core::str::from_utf8(&username[..username_len]) else {
            return 40;
        };
        let Ok(secret) = core::str::from_utf8(&password[..password_len]) else {
            return 40;
        };
        match librustix::process::login(name, secret) {
            Ok(credentials) => {
                let _ = librustix::println!("login: verified uid {}", credentials.uid);
                // The verified identity no longer includes root, so the
                // root-only shadow file must now be denied to this process.
                match librustix::io::open("/etc/shadow", librustix::io::OpenOptions::new()) {
                    Ok(_file) => {
                        let _ = librustix::println!("login: shadow unexpectedly readable");
                        return 43;
                    }
                    Err(librustix::Error::PermissionDenied) => {
                        let _ = librustix::println!(
                            "login: shadow read denied for uid {}",
                            credentials.uid
                        );
                    }
                    Err(_) => return 43,
                }
                // Resolve home/shell through account_info (syscall 36);
                // the buffer is declared here so it lives until the exec
                // below. Failure after a successful login follows the
                // former lookup-failure path (45).
                let mut account_buffer = [0u8; 512];
                let (home, shell) =
                    match librustix::process::account_info(name, &mut account_buffer) {
                        Ok(info) => (info.home, info.shell),
                        Err(_) => return 45,
                    };
                if librustix::process::chdir(home).is_err() {
                    return 46;
                }
                let mut user_env = [0u8; 128];
                let mut home_env = [0u8; 256];
                let mut path_env = [0u8; 256];
                let user_env = match join_env(&mut user_env, "USER=", name) {
                    Some(value) => value,
                    None => return 45,
                };
                let home_env = match join_env(&mut home_env, "HOME=", home) {
                    Some(value) => value,
                    None => return 45,
                };
                let path_env = match join_env_path(&mut path_env, home) {
                    Some(value) => value,
                    None => return 45,
                };
                return match librustix::process::exec_path_argv(
                    shell,
                    &[shell],
                    &[user_env, home_env, path_env],
                    // Shell helpers carry 8 KiB transfer buffers; 2 pages
                    // (the previous sample's size) overflow them.
                    16,
                ) {
                    Ok(infallible) => match infallible {},
                    Err(_) => 44,
                };
            }
            Err(_) => {
                let _ = librustix::println!("login: incorrect password");
                failures += 1;
                if failures >= 3 {
                    return 42;
                }
            }
        }
    }
}

fn join_env<'a>(buffer: &'a mut [u8], prefix: &str, value: &str) -> Option<&'a str> {
    if prefix.len() + value.len() > buffer.len() {
        return None;
    }
    buffer[..prefix.len()].copy_from_slice(prefix.as_bytes());
    buffer[prefix.len()..prefix.len() + value.len()].copy_from_slice(value.as_bytes());
    core::str::from_utf8(&buffer[..prefix.len() + value.len()]).ok()
}

fn join_env_path<'a>(buffer: &'a mut [u8], home: &str) -> Option<&'a str> {
    let mut text = [0u8; 256];
    let mut len = 0usize;
    let mut push = |bytes: &[u8]| {
        if len + bytes.len() > text.len() {
            return false;
        }
        text[len..len + bytes.len()].copy_from_slice(bytes);
        len += bytes.len();
        true
    };
    if !push(b"PATH=") || !push(home.as_bytes()) || !push(b"/.bin:/usr/bin") {
        return None;
    }
    let value = core::str::from_utf8(&text[..len]).ok()?;
    join_env(buffer, "", value)
}

#[cfg(not(test))]
#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    librustix::process::panic_exit(info)
}

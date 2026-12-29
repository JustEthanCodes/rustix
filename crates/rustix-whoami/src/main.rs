#![no_std]
#![no_main]

//! `whoami` utility: print the account name for the calling process's
//! uid, resolved through `/etc/passwd` (falling back to the numeric uid
//! when no entry matches). Uses the `get_credentials` syscall, so it is
//! correct even without a login-provided `USER`. Installed as
//! `/usr/bin/whoami`; exit status is 0 on success, 1 on failure.

#[cfg(not(test))]
use core::panic::PanicInfo;

librustix::app_entry!(rustix_whoami_start);

fn app_main(_args: librustix::process::InitialArgs<'_>) -> i32 {
    let credentials = match librustix::process::current_credentials() {
        Ok(credentials) => credentials,
        Err(error) => {
            let _ = librustix::eprintln!("whoami: {error}");
            return 1;
        }
    };
    let mut name = [0u8; 32];
    match lookup_name(credentials.uid, &mut name) {
        Some(len) => {
            if let Ok(text) = core::str::from_utf8(&name[..len]) {
                let _ = librustix::io::write_sanitized_stdout(text);
                let _ = librustix::io::write_stdout(b"\n");
            }
        }
        None => {
            let _ = librustix::println!("{}", credentials.uid);
        }
    }
    0
}

/// Find the account name whose uid field (third `:`-separated field of
/// `/etc/passwd`) equals `uid`; copies it into `out` and returns its
/// length. Lines longer than the bounded assembly buffer are skipped.
fn lookup_name(uid: u32, out: &mut [u8; 32]) -> Option<usize> {
    let file = librustix::io::open("/etc/passwd", librustix::io::OpenOptions::new()).ok()?;
    let mut line = [0u8; 256];
    let mut len = 0usize;
    let mut overflow = false;
    let mut found = None;
    let mut chunk = [0u8; 512];
    'outer: loop {
        match file.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => {
                for byte in &chunk[..read] {
                    if *byte == b'\n' {
                        if !overflow && let Some(name_len) = line_account(&line[..len], uid, out) {
                            found = Some(name_len);
                            break 'outer;
                        }
                        len = 0;
                        overflow = false;
                    } else if len < line.len() {
                        line[len] = *byte;
                        len += 1;
                    } else {
                        overflow = true;
                    }
                }
            }
            Err(_) => break,
        }
    }
    let _ = file.close();
    found
}

/// If `line` is a passwd record for `uid`, copy its name into `out`.
fn line_account(line: &[u8], uid: u32, out: &mut [u8; 32]) -> Option<usize> {
    let mut fields = line.split(|byte| *byte == b':');
    let name = fields.next()?;
    let _password = fields.next()?;
    let uid_field = fields.next()?;
    let uid_text = core::str::from_utf8(uid_field).ok()?;
    if librustix::parse::parse_decimal(uid_text)? != u64::from(uid) {
        return None;
    }
    if name.is_empty() || name.len() > out.len() {
        return None;
    }
    out[..name.len()].copy_from_slice(name);
    Some(name.len())
}

#[cfg(not(test))]
#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    librustix::process::panic_exit(info)
}

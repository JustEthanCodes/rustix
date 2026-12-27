#![no_std]
#![no_main]

//! `id` utility: print `uid=<uid>(<name>) gid=<gid>(<name>)` for the
//! calling process, or for the named account when one operand is given
//! (resolved through `account_info`). Names come from `/etc/passwd`
//! lookups and are omitted when unknown. Installed as `/usr/bin/id`;
//! exit status is 0 on success, 1 on lookup failure, 2 on usage errors.

#[cfg(not(test))]
use core::panic::PanicInfo;

librustix::app_entry!(rustix_id_start);

fn app_main(args: librustix::process::InitialArgs<'_>) -> i32 {
    let operands = args.operands();
    let (uid, gid, operand_name): (u32, u32, Option<&str>) = match operands {
        [] => match librustix::process::current_credentials() {
            Ok(credentials) => (credentials.uid, credentials.primary_gid, None),
            Err(error) => {
                let _ = librustix::eprintln!("id: {error}");
                return 1;
            }
        },
        [user] => {
            let mut buffer = [0u8; 512];
            match librustix::process::account_info(user, &mut buffer) {
                Ok(info) => (info.uid, info.primary_gid, Some(user)),
                Err(librustix::Error::NoSuchFileOrDirectory) => {
                    let _ = librustix::io::write_sanitized_stdout(user);
                    let _ = librustix::eprintln!(": no such user");
                    return 1;
                }
                Err(error) => {
                    let _ = librustix::eprintln!("id: {user}: {error}");
                    return 1;
                }
            }
        }
        _ => {
            let _ = librustix::eprintln!("id: usage: id [USER]");
            return 2;
        }
    };

    let _ = librustix::io::print_to_stdout(format_args!("uid={uid}"));
    let uid_name = match operand_name {
        Some(name) => {
            let mut bytes = [0u8; 32];
            let len = name.len().min(bytes.len());
            bytes[..len].copy_from_slice(&name.as_bytes()[..len]);
            Some(LookupName { bytes, len })
        }
        None => lookup_name(uid, false),
    };
    print_name(&uid_name);
    let _ = librustix::io::print_to_stdout(format_args!(" gid={gid}"));
    print_name(&lookup_name(gid, true));
    let _ = librustix::io::write_stdout(b"\n");
    0
}

/// Print `(<name>)` when the lookup found one.
fn print_name(found: &Option<LookupName>) {
    if let Some(lookup) = found {
        let _ = librustix::io::write_stdout(b"(");
        if let Ok(text) = core::str::from_utf8(&lookup.bytes[..lookup.len]) {
            let _ = librustix::io::write_sanitized_stdout(text);
        }
        let _ = librustix::io::write_stdout(b")");
    }
}

struct LookupName {
    bytes: [u8; 32],
    len: usize,
}

/// Resolve an account name by uid (`by_gid` = false, third passwd field)
/// or by primary gid (fourth field). Same bounded line assembly as
/// `whoami`; returns `None` on any read/parse failure.
fn lookup_name(id: u32, by_gid: bool) -> Option<LookupName> {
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
                        if !overflow
                            && let Some(name_len) =
                                line_account(&line[..len], id, by_gid, &mut found)
                        {
                            let _ = name_len;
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

fn line_account(
    line: &[u8],
    id: u32,
    by_gid: bool,
    found: &mut Option<LookupName>,
) -> Option<usize> {
    let mut fields = line.split(|byte| *byte == b':');
    let name = fields.next()?;
    let _password = fields.next()?;
    let uid_field = fields.next()?;
    let gid_field = fields.next()?;
    let id_field = if by_gid { gid_field } else { uid_field };
    let id_text = core::str::from_utf8(id_field).ok()?;
    if librustix::parse::parse_decimal(id_text)? != u64::from(id) {
        return None;
    }
    if name.is_empty() || name.len() > 32 {
        return None;
    }
    let mut bytes = [0u8; 32];
    bytes[..name.len()].copy_from_slice(name);
    *found = Some(LookupName {
        bytes,
        len: name.len(),
    });
    Some(name.len())
}

#[cfg(not(test))]
#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    librustix::process::panic_exit(info)
}

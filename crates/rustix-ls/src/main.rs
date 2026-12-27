#![no_std]
#![no_main]

//! `ls` utility (Milestone 6b): with no operand list the current directory;
//! a file operand prints "<name> (<size> bytes)" and a directory operand
//! prints one entry per line (directories suffixed with `/`). With `-l`,
//! entries use the long form `<mode> <uid> <gid> <size> <name>` from the
//! full-metadata syscall (directories keep the `/` suffix). Installed as
//! `/usr/bin/ls`; exit status is 0 on success, 1 if any operand failed.

#[cfg(not(test))]
use core::panic::PanicInfo;

librustix::app_entry!(rustix_ls_start);

fn app_main(args: librustix::process::InitialArgs<'_>) -> i32 {
    let mut operands = args.operands();
    let mut long = false;
    if operands.first() == Some(&"-l") {
        long = true;
        operands = &operands[1..];
    }
    let mut status = 0;
    if operands.is_empty() {
        if let Err(error) = ls(".", long) {
            let _ = librustix::eprintln!("ls: .: {error}");
            status = 1;
        }
    } else {
        for path in operands {
            if let Err(error) = ls(path, long) {
                let _ = librustix::eprintln!("ls: {path}: {error}");
                status = 1;
            }
        }
    }
    status
}

fn ls(path: &str, long: bool) -> Result<(), librustix::Error> {
    if long {
        return ls_long(path);
    }
    if let Ok(stat) = librustix::io::stat(path)
        && !stat.is_directory
    {
        let _ = librustix::io::write_sanitized_stdout(librustix::io::basename(path));
        let _ = librustix::println!(" ({} bytes)", stat.size);
        return Ok(());
    }
    // 1024 bytes holds 21 fixed 48-byte directory records; larger
    // directories yield the documented truncated prefix.
    let mut buffer = [0u8; 1024];
    let mut entries = [librustix::io::DirectoryEntry {
        name: "",
        is_directory: false,
        size: 0,
    }; 64];
    let (count, _truncated) = librustix::io::list_directory(path, &mut buffer, &mut entries)?;
    if count == 0 {
        let _ = librustix::println!("(empty)");
        return Ok(());
    }
    for entry in &entries[..count] {
        let _ = librustix::io::write_sanitized_stdout(entry.name);
        if entry.is_directory {
            let _ = librustix::println!("/");
        } else {
            let _ = librustix::println!("  {} bytes", entry.size);
        }
    }
    Ok(())
}

fn ls_long(path: &str) -> Result<(), librustix::Error> {
    let metadata = librustix::io::metadata(path)?;
    if !metadata.is_directory {
        print_long(path, &metadata, librustix::io::basename(path));
        return Ok(());
    }
    // 1024 bytes holds 21 fixed 48-byte directory records; larger
    // directories yield the documented truncated prefix.
    let mut buffer = [0u8; 1024];
    let mut entries = [librustix::io::DirectoryEntry {
        name: "",
        is_directory: false,
        size: 0,
    }; 64];
    let (count, _truncated) = librustix::io::list_directory(path, &mut buffer, &mut entries)?;
    if count == 0 {
        let _ = librustix::println!("(empty)");
        return Ok(());
    }
    for entry in &entries[..count] {
        // Long form needs per-entry metadata; fall back to the record's
        // kind/size with placeholder identity if it cannot be read.
        let mut joined = [0u8; 512];
        let child_metadata = librustix::io::join_path_into(path, entry.name, &mut joined)
            .and_then(|child| librustix::io::metadata(child).ok());
        match child_metadata {
            Some(child_metadata) => print_long(path, &child_metadata, entry.name),
            None => {
                let fallback = librustix::io::Metadata {
                    size: entry.size,
                    mode: 0,
                    is_directory: entry.is_directory,
                    owner_uid: 0,
                    owner_gid: 0,
                };
                print_long(path, &fallback, entry.name);
            }
        }
    }
    Ok(())
}

fn print_long(_parent: &str, metadata: &librustix::io::Metadata, name: &str) {
    let mode_text = mode_string(metadata.mode, metadata.is_directory);
    let _ = librustix::io::print_to_stdout(format_args!(
        "{} {} {} {} ",
        core::str::from_utf8(&mode_text).unwrap_or("----------"),
        metadata.owner_uid,
        metadata.owner_gid,
        metadata.size
    ));
    let _ = librustix::io::write_sanitized_stdout(name);
    if metadata.is_directory {
        let _ = librustix::io::write_stdout(b"/");
    }
    let _ = librustix::io::write_stdout(b"\n");
}

/// Render mode bits as the familiar ten-character `rwx` string.
fn mode_string(mode: u16, is_directory: bool) -> [u8; 10] {
    let mut out = [b'-'; 10];
    out[0] = if is_directory { b'd' } else { b'-' };
    let bits = [
        (0o400, b'r'),
        (0o200, b'w'),
        (0o100, b'x'),
        (0o040, b'r'),
        (0o020, b'w'),
        (0o010, b'x'),
        (0o004, b'r'),
        (0o002, b'w'),
        (0o001, b'x'),
    ];
    for (position, (bit, ch)) in bits.iter().enumerate() {
        if mode & bit != 0 {
            out[position + 1] = *ch;
        }
    }
    if mode & 0o1000 != 0 {
        out[9] = if mode & 0o001 != 0 { b't' } else { b'T' };
    }
    out
}

#[cfg(not(test))]
#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    librustix::process::panic_exit(info)
}

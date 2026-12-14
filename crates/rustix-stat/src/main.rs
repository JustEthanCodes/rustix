#![no_std]
#![no_main]

//! `stat` utility: show size, mode (octal and `rwx` form), type, and
//! owner uid/gid for each operand via the full-metadata syscall.
//! Installed as `/usr/bin/stat`; exit status is 0 on success, 1 if any
//! operand failed, 2 on usage errors.

#[cfg(not(test))]
use core::panic::PanicInfo;

librustix::app_entry!(rustix_stat_start);

fn app_main(args: librustix::process::InitialArgs<'_>) -> i32 {
    librustix::process::for_each_operand("stat", args.operands(), "missing file operand", |path| {
        let metadata = librustix::io::metadata(path)?;
        let _ = librustix::io::write_sanitized_stdout(path);
        let _ = librustix::io::write_stdout(b"\n");
        let mode_text = mode_string(metadata.mode, metadata.is_directory);
        let _ = librustix::io::print_to_stdout(format_args!(
            "  size: {} bytes\n  mode: {:#o} ({})\n  type: {}\n  owner: {}:{}\n",
            metadata.size,
            metadata.mode,
            core::str::from_utf8(&mode_text).unwrap_or("----------"),
            if metadata.is_directory {
                "directory"
            } else {
                "file"
            },
            metadata.owner_uid,
            metadata.owner_gid,
        ));
        Ok(())
    })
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
        // Sticky: 't' when other-execute is set, 'T' when it is not.
        out[9] = if mode & 0o001 != 0 { b't' } else { b'T' };
    }
    out
}

#[cfg(not(test))]
#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    librustix::process::panic_exit(info)
}

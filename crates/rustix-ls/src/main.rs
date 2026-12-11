#![no_std]
#![no_main]

//! `ls` utility (Milestone 6b): with no operand list the current directory;
//! a file operand prints "<name> (<size> bytes)" and a directory operand
//! prints one entry per line (directories suffixed with `/`). Installed as
//! `/usr/bin/ls`; exit status is 0 on success, 1 if any operand failed.

use core::panic::PanicInfo;

librustix::app_entry!(rustix_ls_start);

fn app_main(args: librustix::process::InitialArgs<'_>) -> i32 {
    let operands = args.operands();
    let mut status = 0;
    if operands.is_empty() {
        if let Err(error) = ls(".") {
            let _ = librustix::eprintln!("ls: .: {error}");
            status = 1;
        }
    } else {
        for path in operands {
            if let Err(error) = ls(path) {
                let _ = librustix::eprintln!("ls: {path}: {error}");
                status = 1;
            }
        }
    }
    status
}

fn ls(path: &str) -> Result<(), librustix::Error> {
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

#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    librustix::process::panic_exit(info)
}

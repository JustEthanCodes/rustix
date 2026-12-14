#![no_std]
#![no_main]

//! `head` utility: print the first `-n` lines (default 10) of each file
//! operand. Multiple files get `==> path <==` headers like coreutils.
//! Reading stops as soon as the requested lines have been printed.
//! Installed as `/usr/bin/head`; exit status is 0 on success, 1 if any
//! operand failed, 2 on usage errors. There is no stdin mode (`-` is a
//! literal path): descriptor 0 has no EOF signal in the current ABI.

#[cfg(not(test))]
use core::panic::PanicInfo;

librustix::app_entry!(rustix_head_start);

fn app_main(args: librustix::process::InitialArgs<'_>) -> i32 {
    let operands = args.operands();
    let mut lines = 10usize;
    let mut index = 0usize;
    while index < operands.len() {
        let operand = operands[index];
        if operand == "--" {
            index += 1;
            break;
        }
        if operand == "-n" {
            index += 1;
            let Some(value) = operands.get(index) else {
                let _ = librustix::eprintln!("head: usage: head [-n LINES] FILE...");
                return 2;
            };
            match librustix::parse::parse_decimal(value) {
                Some(parsed) => lines = usize::try_from(parsed).unwrap_or(usize::MAX),
                None => {
                    let _ = librustix::eprintln!("head: invalid line count '{value}'");
                    return 2;
                }
            }
            index += 1;
        } else if let Some(value) = operand.strip_prefix("-n") {
            match librustix::parse::parse_decimal(value) {
                Some(parsed) => lines = usize::try_from(parsed).unwrap_or(usize::MAX),
                None => {
                    let _ = librustix::eprintln!("head: invalid line count '{value}'");
                    return 2;
                }
            }
            index += 1;
        } else if operand.starts_with('-') && operand.len() > 1 {
            let _ = librustix::eprintln!("head: invalid option '{operand}'");
            return 2;
        } else {
            break;
        }
    }
    let files = &operands[index..];
    if files.is_empty() {
        let _ = librustix::eprintln!("head: usage: head [-n LINES] FILE...");
        return 2;
    }
    let mut status = 0;
    for (position, path) in files.iter().enumerate() {
        if files.len() > 1 {
            if position > 0 {
                let _ = librustix::io::write_stdout(b"\n");
            }
            let _ = librustix::io::print_to_stdout(format_args!("==> "));
            let _ = librustix::io::write_sanitized_stdout(path);
            let _ = librustix::io::write_stdout(b" <==\n");
        }
        if let Err(error) = head_file(path, lines) {
            let _ = librustix::eprintln!("head: {path}: {error}");
            status = 1;
        }
    }
    status
}

fn head_file(path: &str, limit: usize) -> Result<(), librustix::Error> {
    if librustix::io::stat(path)?.is_directory {
        return Err(librustix::Error::IsDirectory);
    }
    let file = librustix::io::open(path, librustix::io::OpenOptions::new())?;
    let result = (|| {
        if limit == 0 {
            return Ok(());
        }
        let mut seen = 0usize;
        let mut chunk = [0u8; 1024];
        loop {
            let read = file.read(&mut chunk)?;
            if read == 0 {
                return Ok(());
            }
            let bytes = &chunk[..read];
            let mut end = bytes.len();
            for (position, byte) in bytes.iter().enumerate() {
                if *byte == b'\n' {
                    seen += 1;
                    if seen == limit {
                        end = position + 1;
                        break;
                    }
                }
            }
            librustix::io::write_stdout(&bytes[..end])?;
            if end < bytes.len() {
                return Ok(());
            }
        }
    })();
    let _ = file.close();
    result
}

#[cfg(not(test))]
#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    librustix::process::panic_exit(info)
}

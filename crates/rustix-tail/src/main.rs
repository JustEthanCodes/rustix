#![no_std]
#![no_main]

//! `tail` utility: print the last `-n` lines (default 10) of each file
//! operand. The start offset is located by scanning backwards from EOF
//! with `seek`, so arbitrarily large files work without buffering them.
//! Multiple files get `==> path <==` headers like coreutils. Installed
//! as `/usr/bin/tail`; exit status is 0 on success, 1 if any operand
//! failed, 2 on usage errors. There is no stdin mode (`-` is a literal
//! path): descriptor 0 has no EOF signal in the current ABI.

#[cfg(not(test))]
use core::panic::PanicInfo;

librustix::app_entry!(rustix_tail_start);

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
                let _ = librustix::eprintln!("tail: usage: tail [-n LINES] FILE...");
                return 2;
            };
            match librustix::parse::parse_decimal(value) {
                Some(parsed) => lines = usize::try_from(parsed).unwrap_or(usize::MAX),
                None => {
                    let _ = librustix::eprintln!("tail: invalid line count '{value}'");
                    return 2;
                }
            }
            index += 1;
        } else if let Some(value) = operand.strip_prefix("-n") {
            match librustix::parse::parse_decimal(value) {
                Some(parsed) => lines = usize::try_from(parsed).unwrap_or(usize::MAX),
                None => {
                    let _ = librustix::eprintln!("tail: invalid line count '{value}'");
                    return 2;
                }
            }
            index += 1;
        } else if operand.starts_with('-') && operand.len() > 1 {
            let _ = librustix::eprintln!("tail: invalid option '{operand}'");
            return 2;
        } else {
            break;
        }
    }
    let files = &operands[index..];
    if files.is_empty() {
        let _ = librustix::eprintln!("tail: usage: tail [-n LINES] FILE...");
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
        if let Err(error) = tail_file(path, lines) {
            let _ = librustix::eprintln!("tail: {path}: {error}");
            status = 1;
        }
    }
    status
}

fn tail_file(path: &str, limit: usize) -> Result<(), librustix::Error> {
    let metadata = librustix::io::stat(path)?;
    if metadata.is_directory {
        return Err(librustix::Error::IsDirectory);
    }
    let file = librustix::io::open(path, librustix::io::OpenOptions::new())?;
    let result = (|| {
        if limit == 0 || metadata.size == 0 {
            return Ok(());
        }
        let start = tail_start(&file, metadata.size, limit)?;
        file.seek(librustix::io::SeekFrom::Start(start))?;
        let mut chunk = [0u8; 1024];
        loop {
            let read = file.read(&mut chunk)?;
            if read == 0 {
                return Ok(());
            }
            librustix::io::write_stdout(&chunk[..read])?;
        }
    })();
    let _ = file.close();
    result
}

/// Offset where the last `limit` lines begin: scan backwards counting
/// newline separators, treating a final newline as a terminator (not a
/// separator before a phantom empty line).
fn tail_start(
    file: &librustix::io::File,
    size: u64,
    limit: usize,
) -> Result<u64, librustix::Error> {
    let mut position = size;
    let mut counted = 0usize;
    let mut first_byte = true;
    let mut chunk = [0u8; 512];
    while position > 0 {
        let read_len = (position.min(chunk.len() as u64)) as usize;
        let start = position - read_len as u64;
        file.seek(librustix::io::SeekFrom::Start(start))?;
        let read = file.read(&mut chunk[..read_len])?;
        if read == 0 {
            return Ok(0);
        }
        for offset in (0..read).rev() {
            if chunk[offset] == b'\n' {
                if first_byte {
                    // The file's final byte: a terminator, not a separator.
                    first_byte = false;
                    continue;
                }
                counted += 1;
                if counted == limit {
                    return Ok(start + offset as u64 + 1);
                }
            } else {
                first_byte = false;
            }
        }
        position = start;
    }
    Ok(0)
}

#[cfg(not(test))]
#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    librustix::process::panic_exit(info)
}

#![no_std]
#![no_main]

//! `wc` utility: count lines, words, and bytes of each file operand
//! (flags `-l`/`-w`/`-c`, combinable; default is all three, always in
//! that order). Words are maximal runs of non-whitespace bytes
//! (space, tab, newline, CR, VT, FF). Multiple files get a `total` line.
//! Installed as `/usr/bin/wc`; exit status is 0 on success, 1 if any
//! operand failed, 2 on usage errors. There is no stdin mode (`-` is a
//! literal path): descriptor 0 has no EOF signal in the current ABI.

#[cfg(not(test))]
use core::panic::PanicInfo;

librustix::app_entry!(rustix_wc_start);

fn app_main(args: librustix::process::InitialArgs<'_>) -> i32 {
    let operands = args.operands();
    let mut show = [false; 3];
    let mut any_flag = false;
    let mut index = 0usize;
    while index < operands.len() {
        let operand = operands[index];
        if operand == "--" {
            index += 1;
            break;
        }
        if operand.starts_with('-') && operand.len() > 1 {
            for flag in operand[1..].chars() {
                any_flag = true;
                match flag {
                    'l' => show[0] = true,
                    'w' => show[1] = true,
                    'c' => show[2] = true,
                    _ => {
                        let _ = librustix::eprintln!("wc: invalid option '{operand}'");
                        return 2;
                    }
                }
            }
            index += 1;
        } else {
            break;
        }
    }
    if !any_flag {
        show = [true; 3];
    }
    let files = &operands[index..];
    if files.is_empty() {
        let _ = librustix::eprintln!("wc: usage: wc [-l] [-w] [-c] FILE...");
        return 2;
    }
    let mut totals = [0u64; 3];
    let mut status = 0;
    for path in files {
        match count_file(path) {
            Ok(counts) => {
                for (slot, count) in totals.iter_mut().zip(&counts) {
                    *slot += *count;
                }
                print_counts(&counts, &show, path);
            }
            Err(error) => {
                let _ = librustix::eprintln!("wc: {path}: {error}");
                status = 1;
            }
        }
    }
    if files.len() > 1 {
        print_counts(&totals, &show, "total");
    }
    status
}

fn print_counts(counts: &[u64; 3], show: &[bool; 3], label: &str) {
    let mut first = true;
    for (count, wanted) in counts.iter().zip(show) {
        if *wanted {
            if !first {
                let _ = librustix::io::write_stdout(b" ");
            }
            first = false;
            let _ = librustix::io::print_to_stdout(format_args!("{count}"));
        }
    }
    let _ = librustix::io::write_stdout(b" ");
    let _ = librustix::io::write_sanitized_stdout(label);
    let _ = librustix::io::write_stdout(b"\n");
}

fn is_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
}

fn count_file(path: &str) -> Result<[u64; 3], librustix::Error> {
    if librustix::io::stat(path)?.is_directory {
        return Err(librustix::Error::IsDirectory);
    }
    let file = librustix::io::open(path, librustix::io::OpenOptions::new())?;
    let result = (|| {
        let mut counts = [0u64; 3];
        let mut in_word = false;
        let mut chunk = [0u8; 1024];
        loop {
            let read = file.read(&mut chunk)?;
            if read == 0 {
                return Ok(counts);
            }
            for byte in &chunk[..read] {
                counts[2] += 1;
                if *byte == b'\n' {
                    counts[0] += 1;
                }
                if is_space(*byte) {
                    in_word = false;
                } else if !in_word {
                    in_word = true;
                    counts[1] += 1;
                }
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

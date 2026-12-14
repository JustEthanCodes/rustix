#![no_std]
#![no_main]

//! `grep` utility: print lines containing a fixed-string pattern.
//! The pattern is a literal substring (not a regex). Flags: `-i` ASCII
//! case-insensitive, `-n` prefix line numbers, `-v` invert the match.
//! With multiple files each match is prefixed with the file path.
//! Lines are matched on at most 1024-byte prefixes (longer lines are
//! truncated for matching and printing); the exit status is 0 when any
//! line was selected, 1 when none was, 2 on usage or file errors.
//! Installed as `/usr/bin/grep`. There is no stdin mode.

#[cfg(not(test))]
use core::panic::PanicInfo;

librustix::app_entry!(rustix_grep_start);

/// Longest line prefix retained for matching/printing.
const MAX_LINE: usize = 1024;

fn app_main(args: librustix::process::InitialArgs<'_>) -> i32 {
    let operands = args.operands();
    let mut ignore_case = false;
    let mut numbers = false;
    let mut invert = false;
    let mut index = 0usize;
    while index < operands.len() {
        let operand = operands[index];
        if operand == "--" {
            index += 1;
            break;
        }
        if operand.starts_with('-') && operand.len() > 1 {
            for flag in operand[1..].chars() {
                match flag {
                    'i' => ignore_case = true,
                    'n' => numbers = true,
                    'v' => invert = true,
                    _ => {
                        let _ = librustix::eprintln!("grep: invalid option '{operand}'");
                        return 2;
                    }
                }
            }
            index += 1;
        } else {
            break;
        }
    }
    let Some(pattern) = operands.get(index).copied() else {
        let _ = librustix::eprintln!("grep: usage: grep [-i] [-n] [-v] PATTERN FILE...");
        return 2;
    };
    let files = &operands[index + 1..];
    if files.is_empty() {
        let _ = librustix::eprintln!("grep: usage: grep [-i] [-n] [-v] PATTERN FILE...");
        return 2;
    }
    let mut any_selected = false;
    let mut any_error = false;
    for path in files {
        let options = Options {
            pattern: pattern.as_bytes(),
            ignore_case,
            numbers,
            invert,
            show_path: files.len() > 1,
        };
        match grep_file(path, &options) {
            Ok(selected) => any_selected |= selected,
            Err(error) => {
                let _ = librustix::eprintln!("grep: {path}: {error}");
                any_error = true;
            }
        }
    }
    if any_error {
        2
    } else if any_selected {
        0
    } else {
        1
    }
}

struct Options<'a> {
    pattern: &'a [u8],
    ignore_case: bool,
    numbers: bool,
    invert: bool,
    show_path: bool,
}

fn grep_file(path: &str, options: &Options<'_>) -> Result<bool, librustix::Error> {
    if librustix::io::stat(path)?.is_directory {
        return Err(librustix::Error::IsDirectory);
    }
    let file = librustix::io::open(path, librustix::io::OpenOptions::new())?;
    let result = (|| {
        let mut selected_any = false;
        let mut line = [0u8; MAX_LINE];
        let mut len = 0usize;
        let mut line_number = 0u64;
        let mut chunk = [0u8; 1024];
        loop {
            let read = file.read(&mut chunk)?;
            if read == 0 {
                break;
            }
            for byte in &chunk[..read] {
                if *byte == b'\n' {
                    line_number += 1;
                    if emit_line(path, options, line_number, &line[..len]) {
                        selected_any = true;
                    }
                    len = 0;
                } else if len < line.len() {
                    line[len] = *byte;
                    len += 1;
                }
                // Bytes past MAX_LINE are skipped (truncated-line bound).
            }
        }
        if len > 0 {
            line_number += 1;
            if emit_line(path, options, line_number, &line[..len]) {
                selected_any = true;
            }
        }
        Ok(selected_any)
    })();
    let _ = file.close();
    result
}

/// Print `line` when its (possibly inverted) match selects it; returns
/// whether it was selected.
fn emit_line(path: &str, options: &Options<'_>, line_number: u64, line: &[u8]) -> bool {
    let found = contains(line, options.pattern, options.ignore_case);
    if found == options.invert {
        return false;
    }
    if options.show_path {
        let _ = librustix::io::write_sanitized_stdout(path);
        let _ = librustix::io::write_stdout(b":");
    }
    if options.numbers {
        let _ = librustix::io::print_to_stdout(format_args!("{line_number}:"));
    }
    let _ = librustix::io::write_stdout(line);
    let _ = librustix::io::write_stdout(b"\n");
    true
}

fn contains(haystack: &[u8], needle: &[u8], ignore_case: bool) -> bool {
    if needle.is_empty() {
        return true;
    }
    if needle.len() > haystack.len() {
        return false;
    }
    haystack.windows(needle.len()).any(|window| {
        window
            .iter()
            .zip(needle)
            .all(|(a, b)| a.eq_ignore_ascii_case(b) && (ignore_case || a == b))
    })
}

#[cfg(not(test))]
#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    librustix::process::panic_exit(info)
}

#![no_std]
#![no_main]

//! `find` utility: walk a directory tree depth-first and print the
//! paths of entries matching the given predicates. Usage:
//! `find [PATH] [-name GLOB] [-type f|d]` (PATH defaults to `.`).
//! `-name` matches the entry basename against a glob with `*` and `?`.
//! The walk itself is bounded by the SDK walker (depth, path length and
//! inode limits apply). Installed as `/usr/bin/find`; exit status is 0
//! on success, 1 on failure, 2 on usage errors.

#[cfg(not(test))]
use core::panic::PanicInfo;

librustix::app_entry!(rustix_find_start);

fn app_main(args: librustix::process::InitialArgs<'_>) -> i32 {
    let operands = args.operands();
    let mut start = ".";
    let mut rest: &[&str] = operands;
    if let Some(first) = operands.first()
        && !first.starts_with('-')
    {
        start = first;
        rest = &operands[1..];
    }
    let mut name_pattern: Option<&str> = None;
    let mut type_filter: Option<bool> = None;
    let mut index = 0usize;
    while index < rest.len() {
        match rest[index] {
            "-name" => {
                let Some(value) = rest.get(index + 1).copied() else {
                    let _ =
                        librustix::eprintln!("find: usage: find [PATH] [-name GLOB] [-type f|d]");
                    return 2;
                };
                name_pattern = Some(value);
                index += 2;
            }
            "-type" => {
                let Some(value) = rest.get(index + 1).copied() else {
                    let _ =
                        librustix::eprintln!("find: usage: find [PATH] [-name GLOB] [-type f|d]");
                    return 2;
                };
                type_filter = Some(match value {
                    "f" => false,
                    "d" => true,
                    _ => {
                        let _ = librustix::eprintln!("find: unknown type '{value}' (want f or d)");
                        return 2;
                    }
                });
                index += 2;
            }
            other => {
                let _ = librustix::eprintln!("find: unknown predicate '{other}'");
                return 2;
            }
        }
    }

    let mut buffer = [0u8; 1024];
    let mut visit = |path: &str, is_directory: bool, _size: u64| -> Result<(), librustix::Error> {
        if type_filter.is_some_and(|want_dir| want_dir != is_directory) {
            return Ok(());
        }
        if let Some(pattern) = name_pattern
            && !glob_match(pattern.as_bytes(), librustix::io::basename(path).as_bytes())
        {
            return Ok(());
        }
        let _ = librustix::io::write_sanitized_stdout(path);
        let _ = librustix::io::write_stdout(b"\n");
        Ok(())
    };
    match librustix::io::walk_tree(start, &mut buffer, &mut visit) {
        Ok(()) => 0,
        Err(error) => {
            let _ = librustix::eprintln!("find: {start}: {error}");
            1
        }
    }
}

/// Glob match with `*` (any run) and `?` (one byte), bytewise.
fn glob_match(pattern: &[u8], text: &[u8]) -> bool {
    let (mut p, mut t) = (0usize, 0usize);
    let mut star: Option<usize> = None;
    let mut star_text = 0usize;
    while t < text.len() {
        if p < pattern.len() && (pattern[p] == b'?' || pattern[p] == text[t]) {
            p += 1;
            t += 1;
        } else if p < pattern.len() && pattern[p] == b'*' {
            star = Some(p);
            star_text = t;
            p += 1;
        } else if let Some(star_p) = star {
            p = star_p + 1;
            star_text += 1;
            t = star_text;
        } else {
            return false;
        }
    }
    while p < pattern.len() && pattern[p] == b'*' {
        p += 1;
    }
    p == pattern.len()
}

#[cfg(not(test))]
#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    librustix::process::panic_exit(info)
}

#![no_std]
#![no_main]

//! `test` utility (also installed as `[`): evaluate a bounded expression
//! grammar and exit 0 (true), 1 (false), or 2 (usage error).
//!
//! Supported forms (after any number of leading `!` negations):
//! - zero operands: false; one operand: true iff non-empty;
//! - unary `-e` exists, `-f` regular file, `-d` directory, `-s` non-empty
//!   file, `-z` empty string, `-n` non-empty string;
//! - binary string `=`/`!=` and integer `-eq`/`-ne`/`-lt`/`-le`/`-gt`/`-ge`.
//!
//! Boolean combinations (`-a`/`-o`, parentheses) are not supported and are
//! a usage error. In `[` mode (argv[0] basename `[`) the last operand must
//! be `]`. Installed as `/usr/bin/test` and `/usr/bin/[`.

#[cfg(not(test))]
use core::panic::PanicInfo;

librustix::app_entry!(rustix_test_start);

fn app_main(args: librustix::process::InitialArgs<'_>) -> i32 {
    let argv0 = args.argv().first().copied().unwrap_or("test");
    let bracket_mode = librustix::io::basename(argv0) == "[";
    let mut operands: &[&str] = args.operands();
    if bracket_mode {
        match operands.last() {
            Some(&"]") => operands = &operands[..operands.len() - 1],
            _ => {
                let _ = librustix::eprintln!("test: missing ']'");
                return 2;
            }
        }
    }
    let mut negate = false;
    while operands.first() == Some(&"!") {
        negate = !negate;
        operands = &operands[1..];
    }
    match evaluate(operands) {
        Ok(result) => {
            if result ^ negate {
                0
            } else {
                1
            }
        }
        Err(message) => {
            let _ = librustix::eprintln!("test: {message}");
            2
        }
    }
}

fn evaluate(operands: &[&str]) -> Result<bool, &'static str> {
    match operands {
        [] => Ok(false),
        [single] => Ok(!single.is_empty()),
        [op, arg] => unary(op, arg).ok_or("unknown unary operator"),
        [left, op, right] => binary(left, op, right).ok_or("unknown binary operator"),
        _ => Err("too many arguments"),
    }
}

fn unary(op: &str, arg: &str) -> Option<bool> {
    match op {
        "-z" => Some(arg.is_empty()),
        "-n" => Some(!arg.is_empty()),
        "-e" => Some(librustix::io::metadata(arg).is_ok()),
        "-f" => Some(
            librustix::io::metadata(arg)
                .map(|metadata| !metadata.is_directory)
                .unwrap_or(false),
        ),
        "-d" => Some(
            librustix::io::metadata(arg)
                .map(|metadata| metadata.is_directory)
                .unwrap_or(false),
        ),
        "-s" => Some(
            librustix::io::metadata(arg)
                .map(|metadata| metadata.size > 0)
                .unwrap_or(false),
        ),
        _ => None,
    }
}

fn binary(left: &str, op: &str, right: &str) -> Option<bool> {
    match op {
        "=" => Some(left == right),
        "!=" => Some(left != right),
        "-eq" | "-ne" | "-lt" | "-le" | "-gt" | "-ge" => {
            let lhs = parse_i64(left)?;
            let rhs = parse_i64(right)?;
            Some(match op {
                "-eq" => lhs == rhs,
                "-ne" => lhs != rhs,
                "-lt" => lhs < rhs,
                "-le" => lhs <= rhs,
                "-gt" => lhs > rhs,
                _ => lhs >= rhs,
            })
        }
        _ => None,
    }
}

fn parse_i64(text: &str) -> Option<i64> {
    let (negative, digits) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text),
    };
    let magnitude = librustix::parse::parse_decimal(digits)?;
    if negative {
        if magnitude == (i64::MAX as u64) + 1 {
            Some(i64::MIN)
        } else {
            i64::try_from(magnitude).ok().map(|value| -value)
        }
    } else {
        i64::try_from(magnitude).ok()
    }
}

#[cfg(not(test))]
#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    librustix::process::panic_exit(info)
}

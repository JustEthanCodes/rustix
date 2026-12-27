#![no_std]
#![no_main]

//! `uname` utility: print system information. Supported fields: `-s`
//! sysname (`Rustix`), `-n` nodename (the fixed name `rustix`; Rustix
//! has no configurable hostname yet), `-r` release (the syscall ABI
//! `major.minor`), `-v` version, `-m` machine (`x86_64`); `-a` prints
//! all of them in that order. With no flags it prints only the sysname.
//! Installed as `/usr/bin/uname`; exit status is 0 on success, 1 on
//! failure, 2 on usage errors.

#[cfg(not(test))]
use core::panic::PanicInfo;

librustix::app_entry!(rustix_uname_start);

fn app_main(args: librustix::process::InitialArgs<'_>) -> i32 {
    let operands = args.operands();
    let version = match librustix::abi_version() {
        Ok(version) => version,
        Err(error) => {
            let _ = librustix::eprintln!("uname: {error}");
            return 1;
        }
    };
    let major = version >> 16;
    let minor = version & 0xffff;
    let mut show = [false; 5];
    let mut any_flag = false;
    for operand in operands {
        if !operand.starts_with('-') || operand.len() < 2 {
            let _ = librustix::eprintln!("uname: usage: uname [-a] [-s] [-n] [-r] [-v] [-m]");
            return 2;
        }
        for flag in operand[1..].chars() {
            any_flag = true;
            match flag {
                'a' => show = [true; 5],
                's' => show[0] = true,
                'n' => show[1] = true,
                'r' => show[2] = true,
                'v' => show[3] = true,
                'm' => show[4] = true,
                _ => {
                    let _ = librustix::eprintln!("uname: invalid option -- '{flag}'");
                    return 2;
                }
            }
        }
    }
    if !any_flag {
        show[0] = true;
    }
    let fields: [(&str, [u8; 32], usize); 5] = [
        ("Rustix", [0; 32], 6),
        ("rustix", [0; 32], 6),
        ("", [0; 32], 0),
        ("", [0; 32], 0),
        ("x86_64", [0; 32], 6),
    ];
    let mut printed = false;
    for (index, (text, _, _)) in fields.iter().enumerate() {
        if !show[index] {
            continue;
        }
        if printed {
            let _ = librustix::io::write_stdout(b" ");
        }
        printed = true;
        match index {
            2 => {
                let _ = librustix::io::print_to_stdout(format_args!("{major}.{minor}"));
            }
            3 => {
                let _ = librustix::io::print_to_stdout(format_args!("cooperative-{major}.{minor}"));
            }
            _ => {
                let _ = librustix::io::write_stdout(text.as_bytes());
            }
        }
    }
    let _ = librustix::io::write_stdout(b"\n");
    0
}

#[cfg(not(test))]
#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    librustix::process::panic_exit(info)
}

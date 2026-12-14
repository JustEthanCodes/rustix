#![no_std]
#![no_main]

//! `du` utility: report the total size of each operand tree in
//! 1024-byte blocks (each regular file rounded up to whole blocks,
//! directories themselves counted as 0, matching the bounded RWFS
//! geometry rather than a host block size). `-s` is accepted and is a
//! no-op because totals are always summarized per operand. Installed
//! as `/usr/bin/du`; exit status is 0 on success, 1 if any operand
//! failed, 2 on usage errors.

#[cfg(not(test))]
use core::panic::PanicInfo;

librustix::app_entry!(rustix_du_start);

fn app_main(args: librustix::process::InitialArgs<'_>) -> i32 {
    let operands = args.operands();
    let mut index = 0usize;
    while index < operands.len() && operands[index].starts_with('-') {
        if operands[index] != "-s" {
            let _ = librustix::eprintln!("du: invalid option '{}'", operands[index]);
            return 2;
        }
        index += 1;
    }
    let paths: &[&str] = if index < operands.len() {
        &operands[index..]
    } else {
        &["."]
    };
    let mut buffer = [0u8; 1024];
    let mut status = 0;
    for path in paths {
        let mut blocks: u64 = 0;
        let mut visit =
            |_entry: &str, is_directory: bool, size: u64| -> Result<(), librustix::Error> {
                if !is_directory {
                    blocks += size.div_ceil(1024);
                }
                Ok(())
            };
        match librustix::io::walk_tree(path, &mut buffer, &mut visit) {
            Ok(()) => {
                let _ = librustix::io::print_to_stdout(format_args!("{blocks} "));
                let _ = librustix::io::write_sanitized_stdout(path);
                let _ = librustix::io::write_stdout(b"\n");
            }
            Err(error) => {
                let _ = librustix::eprintln!("du: {path}: {error}");
                status = 1;
            }
        }
    }
    status
}

#[cfg(not(test))]
#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    librustix::process::panic_exit(info)
}

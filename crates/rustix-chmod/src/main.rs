#![no_std]
#![no_main]

//! `chmod` utility: change file mode bits. Usage: `chmod MODE FILE...`
//! where MODE is octal (rwx bits plus optional sticky `1` prefix for
//! directories). Symbolic modes (`u+x`) are not supported; setuid/setgid
//! bits are rejected by the kernel. Only the owner or root may chmod a
//! file (RWFS-enforced). Installed as `/usr/bin/chmod`; exit status is
//! 0 on success, 1 if any operand failed, 2 on usage errors.

#[cfg(not(test))]
use core::panic::PanicInfo;

librustix::app_entry!(rustix_chmod_start);

fn app_main(args: librustix::process::InitialArgs<'_>) -> i32 {
    let operands = args.operands();
    let Some((mode_text, files)) = operands.split_first() else {
        let _ = librustix::eprintln!("chmod: usage: chmod MODE FILE...");
        return 2;
    };
    if files.is_empty() {
        let _ = librustix::eprintln!("chmod: usage: chmod MODE FILE...");
        return 2;
    }
    let Some(mode) = librustix::parse::parse_octal(mode_text).filter(|mode| *mode <= 0o7777) else {
        let _ = librustix::eprintln!("chmod: invalid mode '{mode_text}'");
        return 2;
    };
    let mode = u16::try_from(mode).unwrap_or(0);
    librustix::process::for_each_operand("chmod", files, "missing file operand", |path| {
        librustix::process::chmod(path, mode)
    })
}

#[cfg(not(test))]
#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    librustix::process::panic_exit(info)
}

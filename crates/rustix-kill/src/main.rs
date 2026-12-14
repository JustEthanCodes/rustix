#![no_std]
#![no_main]

//! `kill` utility: send a signal to processes. The v1 signal set is
//! `TERM` (15, the default), `INT` (2), and `KILL` (9) — see
//! `docs/architecture/syscall-abi.md`; delivery is default termination
//! at the target's next syscall entry, and the caller must be root or
//! share the target's uid (kernel-enforced). Usage:
//! `kill [-TERM|-INT|-KILL] PID...`, or `kill -l` to list signals.
//! Installed as `/usr/bin/kill`; exit status is 0 when every signal was
//! queued, 1 if any failed, 2 on usage errors.

#[cfg(not(test))]
use core::panic::PanicInfo;

librustix::app_entry!(rustix_kill_start);

fn app_main(args: librustix::process::InitialArgs<'_>) -> i32 {
    let mut signal = librustix::process::Signal::Terminate;
    let mut operands: &[&str] = args.operands();
    if operands.first() == Some(&"-l") {
        let _ = librustix::println!("TERM INT KILL");
        return 0;
    }
    if let Some(first) = operands.first()
        && first.starts_with('-')
    {
        match *first {
            "-TERM" | "-15" => signal = librustix::process::Signal::Terminate,
            "-INT" | "-2" => signal = librustix::process::Signal::Interrupt,
            "-KILL" | "-9" => signal = librustix::process::Signal::Kill,
            _ => {
                let _ = librustix::eprintln!("kill: unknown signal: {first}");
                return 2;
            }
        }
        operands = &operands[1..];
    }
    if operands.is_empty() {
        let _ = librustix::eprintln!("kill: usage: kill [-TERM|-INT|-KILL] PID...");
        return 2;
    }
    let mut status = 0;
    for operand in operands {
        let Some(pid) = librustix::parse::parse_decimal(operand).filter(|pid| *pid > 0) else {
            let _ = librustix::eprintln!("kill: {operand}: invalid pid");
            status = 1;
            continue;
        };
        match librustix::process::kill(librustix::process::ProcessId::from_raw(pid), signal) {
            Ok(()) => {}
            Err(error) => {
                let _ = librustix::eprintln!("kill: {operand}: {error}");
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

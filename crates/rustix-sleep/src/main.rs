#![no_std]
#![no_main]

//! `sleep` utility: park the calling process for the sum of its decimal
//! second operands (`sleep 1.5` sleeps one and a half seconds, rounded up
//! to whole kernel ticks). One request may not exceed the kernel's 24-hour
//! cap. `--verbose` emits a startup marker before sleeping. Installed as
//! `/usr/bin/sleep`; exit status is 0 after sleeping, 1 on an
//! invalid/oversized interval or sleep failure, 2 on usage errors.

#[cfg(not(test))]
use core::panic::PanicInfo;

librustix::app_entry!(rustix_sleep_start);

fn app_main(args: librustix::process::InitialArgs<'_>) -> i32 {
    let mut operands = args.operands();
    let verbose = operands.first() == Some(&"--verbose");
    if verbose {
        operands = &operands[1..];
    }
    if operands.is_empty() {
        let _ = librustix::eprintln!("sleep: usage: sleep [--verbose] SECONDS...");
        return 2;
    }
    let mut total: u64 = 0;
    for operand in operands {
        match librustix::parse::parse_duration_nanos(operand)
            .and_then(|nanos| total.checked_add(nanos))
        {
            Some(sum) => total = sum,
            None => {
                let _ = librustix::eprintln!("sleep: invalid time interval '{operand}'");
                return 1;
            }
        }
    }
    if verbose {
        let _ = librustix::println!("sleep: started");
    }
    match librustix::process::sleep_nanos(total) {
        Ok(()) => 0,
        Err(error) => {
            let _ = librustix::eprintln!("sleep: {error}");
            1
        }
    }
}

#[cfg(not(test))]
#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    librustix::process::panic_exit(info)
}

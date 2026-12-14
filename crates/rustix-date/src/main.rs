#![no_std]
#![no_main]

//! `date` utility: print the CMOS RTC wall clock in UTC
//! (`YYYY-MM-DD HH:MM:SS UTC`), or Unix seconds for `+%s`. The `-u` flag
//! is accepted explicitly (UTC is the only supported zone; no timezone
//! database exists yet). Other `+FORMAT` operands are rejected rather
//! than silently misformatted. Installed as `/usr/bin/date`; exit status
//! is 0 on success, 1 when the clock is unavailable, 2 on usage errors.

#[cfg(not(test))]
use core::panic::PanicInfo;

librustix::app_entry!(rustix_date_start);

fn app_main(args: librustix::process::InitialArgs<'_>) -> i32 {
    let mut seconds_only = false;
    for operand in args.operands() {
        match *operand {
            "-u" => {}
            "+%s" => seconds_only = true,
            _ => {
                let _ = librustix::eprintln!("date: usage: date [-u] [+%s]");
                return 2;
            }
        }
    }
    let Ok(unix_seconds) = librustix::time::wall_unix_seconds() else {
        let _ = librustix::eprintln!("date: wall clock unavailable");
        return 1;
    };
    if seconds_only {
        let _ = librustix::println!("{unix_seconds}");
        return 0;
    }
    let time = librustix::time::civil_from_unix(unix_seconds);
    let _ = librustix::io::print_to_stdout(format_args!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02} UTC\n",
        time.year, time.month, time.day, time.hour, time.minute, time.second
    ));
    0
}

#[cfg(not(test))]
#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    librustix::process::panic_exit(info)
}

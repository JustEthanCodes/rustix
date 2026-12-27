#![no_std]
#![no_main]

//! `ps` utility: list live processes (PID, parent PID, state `R` for
//! running or `Z` for exited-but-unreaped) from the bounded kernel
//! process table — at most four records exist today. The kernel
//! supervisor (pid 0) is not listed. Installed as `/usr/bin/ps`; exit
//! status is 0 on success, 1 on failure.

#[cfg(not(test))]
use core::panic::PanicInfo;

librustix::app_entry!(rustix_ps_start);

fn app_main(_args: librustix::process::InitialArgs<'_>) -> i32 {
    let mut buffer = [0u8; librustix::process::MAX_PROCESS_LIST_BYTES];
    let mut processes = [librustix::process::ProcessInfo {
        pid: librustix::process::ProcessId::ANY,
        parent: librustix::process::ProcessId::ANY,
        exited: false,
    }; 4];
    match librustix::process::list_processes(&mut buffer, &mut processes) {
        Ok((count, _truncated)) => {
            let _ = librustix::println!("PID PPID STAT");
            for process in &processes[..count] {
                let state = if process.exited { "Z" } else { "R" };
                let _ = librustix::println!(
                    "{} {} {}",
                    process.pid.as_u64(),
                    process.parent.as_u64(),
                    state
                );
            }
            0
        }
        Err(error) => {
            let _ = librustix::eprintln!("ps: {error}");
            1
        }
    }
}

#[cfg(not(test))]
#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    librustix::process::panic_exit(info)
}

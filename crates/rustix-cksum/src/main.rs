#![no_std]
#![no_main]

//! `cksum` utility: print the POSIX CRC-32 (`<crc> <size> <path>`) of
//! each file operand, streamed in bounded chunks. Installed as
//! `/usr/bin/cksum`; exit status is 0 on success, 1 if any operand
//! failed, 2 on usage errors.

#[cfg(not(test))]
use core::panic::PanicInfo;

librustix::app_entry!(rustix_cksum_start);

fn app_main(args: librustix::process::InitialArgs<'_>) -> i32 {
    librustix::process::for_each_operand("cksum", args.operands(), "missing file operand", |path| {
        if librustix::io::stat(path)?.is_directory {
            return Err(librustix::Error::IsDirectory);
        }
        let file = librustix::io::open(path, librustix::io::OpenOptions::new())?;
        let mut hasher = librustix::hash::Cksum::new();
        let mut size: u64 = 0;
        let mut chunk = [0u8; 1024];
        let result: Result<(), librustix::Error> = (|| {
            loop {
                let read = file.read(&mut chunk)?;
                if read == 0 {
                    break;
                }
                hasher.update(&chunk[..read]);
                size += read as u64;
            }
            Ok(())
        })();
        let _ = file.close();
        result?;
        let _ = librustix::io::print_to_stdout(format_args!("{} {} ", hasher.finish(), size));
        let _ = librustix::io::write_sanitized_stdout(path);
        let _ = librustix::io::write_stdout(b"\n");
        Ok(())
    })
}

#[cfg(not(test))]
#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    librustix::process::panic_exit(info)
}

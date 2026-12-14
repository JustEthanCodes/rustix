#![no_std]
#![no_main]

//! `sha256sum` utility: print the SHA-256 digest (`<hex>  <path>`) of
//! each file operand, streamed in bounded chunks. Checksum verification
//! (`-c`) is not supported yet. Installed as `/usr/bin/sha256sum`; exit
//! status is 0 on success, 1 if any operand failed, 2 on usage errors.

#[cfg(not(test))]
use core::panic::PanicInfo;

librustix::app_entry!(rustix_sha256sum_start);

fn app_main(args: librustix::process::InitialArgs<'_>) -> i32 {
    librustix::process::for_each_operand(
        "sha256sum",
        args.operands(),
        "missing file operand",
        |path| {
            if librustix::io::stat(path)?.is_directory {
                return Err(librustix::Error::IsDirectory);
            }
            let file = librustix::io::open(path, librustix::io::OpenOptions::new())?;
            let mut hasher = librustix::hash::Sha256::new();
            let mut chunk = [0u8; 1024];
            let result: Result<(), librustix::Error> = (|| {
                loop {
                    let read = file.read(&mut chunk)?;
                    if read == 0 {
                        break;
                    }
                    hasher.update(&chunk[..read]);
                }
                Ok(())
            })();
            let _ = file.close();
            result?;
            const DIGITS: &[u8; 16] = b"0123456789abcdef";
            let mut hex = [0u8; 64];
            for (index, byte) in hasher.finish().iter().enumerate() {
                hex[index * 2] = DIGITS[(byte >> 4) as usize];
                hex[index * 2 + 1] = DIGITS[(byte & 0xf) as usize];
            }
            let _ = librustix::io::write_stdout(&hex);
            let _ = librustix::io::write_stdout(b"  ");
            let _ = librustix::io::write_sanitized_stdout(path);
            let _ = librustix::io::write_stdout(b"\n");
            Ok(())
        },
    )
}

#[cfg(not(test))]
#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    librustix::process::panic_exit(info)
}

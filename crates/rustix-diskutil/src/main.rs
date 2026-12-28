#![no_std]
#![no_main]

//! `diskutil` utility (ABI 1.12): inspect, mount, and format the kernel's
//! managed whole-disk QEMU transitional virtio-blk devices.
//!
//! Scope: whole-disk devices only — there is no partition table and no
//! physical-hardware support. `list`/`info` are open to all users; `mount`
//! and `format` are root-authorized by the kernel regardless of CLI checks.
//! `format` requires the explicit `--yes` confirmation and is destructive
//! and non-atomic on I/O failure; a mounted disk cannot be reformatted
//! until reboot (there is no unmount). Installed as `/usr/bin/diskutil`.

#[cfg(not(test))]
use core::panic::PanicInfo;

librustix::app_entry!(rustix_diskutil_start);

fn app_main(args: librustix::process::InitialArgs<'_>) -> i32 {
    let operands = args.operands();
    let Some((&command, rest)) = operands.split_first() else {
        return usage();
    };
    match (command, rest) {
        ("list", []) => cmd_list(),
        ("info", [disk]) => cmd_info(disk),
        ("mount", [disk, mountpoint]) => cmd_mount(disk, mountpoint),
        ("format", [disk, "rwfs", "--yes"]) => cmd_format(disk),
        ("format", [_, _, _]) => {
            let _ = librustix::eprintln!(
                "diskutil: format requires explicit confirmation: diskutil format <disk-id> rwfs --yes"
            );
            2
        }
        ("help" | "-h" | "--help", []) => {
            usage_text();
            0
        }
        _ => usage(),
    }
}

fn usage() -> i32 {
    usage_text();
    2
}

fn usage_text() {
    let _ = librustix::eprintln!("usage: diskutil <command> [args]");
    let _ = librustix::eprintln!("  diskutil list");
    let _ = librustix::eprintln!("  diskutil info <disk-id>");
    let _ = librustix::eprintln!("  diskutil mount <disk-id> <mountpoint>");
    let _ = librustix::eprintln!("  diskutil format <disk-id> rwfs --yes");
    let _ = librustix::eprintln!(
        "scope: QEMU transitional virtio-blk whole disks only; no partitions, no physical devices"
    );
}

/// Parse a disk id: `diskN` or a bare decimal index.
fn parse_disk_id(text: &str) -> Result<u32, ()> {
    let digits = text.strip_prefix("disk").unwrap_or(text);
    if digits.is_empty() || digits.len() > 2 {
        return Err(());
    }
    let mut value = 0u32;
    for byte in digits.bytes() {
        if !byte.is_ascii_digit() {
            return Err(());
        }
        value = value * 10 + u32::from(byte - b'0');
    }
    Ok(value)
}

fn fs_kind_name(kind: u32) -> &'static str {
    match kind {
        librustix::disk::DISK_FS_RWFS => "rwfs",
        librustix::disk::DISK_FS_FOREIGN => "foreign",
        _ => "none",
    }
}

fn state_name(state: u32) -> &'static str {
    match state {
        librustix::disk::DISK_STATE_UNFORMATTED => "unformatted",
        librustix::disk::DISK_STATE_FORMATTED_UNMOUNTED => "formatted-unmounted",
        librustix::disk::DISK_STATE_MOUNTED => "mounted",
        librustix::disk::DISK_STATE_UNSUPPORTED => "unsupported",
        librustix::disk::DISK_STATE_UNMANAGED => "unmanaged",
        _ => "unknown",
    }
}

fn mountpoint_text(info: &librustix::disk::DiskInfo) -> &str {
    match info.mountpoint() {
        Some(bytes) => core::str::from_utf8(bytes).unwrap_or("?"),
        None => "-",
    }
}

fn cmd_list() -> i32 {
    let mut disks = [librustix::disk::DiskInfo::default(); librustix::disk::MAX_DISKS];
    match librustix::disk::list(&mut disks) {
        Err(error) => {
            let _ = librustix::eprintln!("diskutil: list: {error}");
            1
        }
        Ok(count) => {
            for info in &disks[..count] {
                let _ = librustix::println!(
                    "disk{}: pci {:04x}:{:02x}:{:02x}.{:x} capacity {} sectors ({} bytes) sector {} fs {} state {} mount {}",
                    info.index,
                    info.segment_group,
                    info.bus,
                    info.device,
                    info.function,
                    info.capacity_sectors,
                    info.capacity_sectors as u128 * info.sector_size as u128,
                    info.sector_size,
                    fs_kind_name(info.fs_kind),
                    state_name(info.state),
                    mountpoint_text(info),
                );
            }
            0
        }
    }
}

fn cmd_info(text: &str) -> i32 {
    let index = match parse_disk_id(text) {
        Ok(index) => index,
        Err(()) => {
            let _ = librustix::eprintln!("diskutil: invalid disk id: {text}");
            return 2;
        }
    };
    match librustix::disk::info(index) {
        Err(error) => {
            let _ = librustix::eprintln!("diskutil: info disk{index}: {error}");
            1
        }
        Ok(info) => {
            let writable = if info.writable() { "yes" } else { "no" };
            let flush = if info.flush() { "yes" } else { "no" };
            let boot_root = if info.boot_root() { "yes" } else { "no" };
            let _ = librustix::println!(
                "disk{}: pci {:04x}:{:02x}:{:02x}.{:x}",
                info.index,
                info.segment_group,
                info.bus,
                info.device,
                info.function
            );
            let _ = librustix::println!(
                "  capacity: {} sectors, {} bytes/sector",
                info.capacity_sectors,
                info.sector_size
            );
            let _ = librustix::println!(
                "  total: {} bytes",
                info.capacity_sectors as u128 * info.sector_size as u128
            );
            let _ = librustix::println!(
                "  writable: {writable}  flush: {flush}  boot-root: {boot_root}"
            );
            let _ = librustix::println!(
                "  filesystem: {}  state: {}",
                fs_kind_name(info.fs_kind),
                state_name(info.state)
            );
            let _ = librustix::io::write_sanitized_stdout("  mountpoint: ");
            let _ = librustix::io::write_sanitized_stdout(mountpoint_text(&info));
            let _ = librustix::println!();
            0
        }
    }
}

fn cmd_mount(disk_text: &str, mountpoint: &str) -> i32 {
    let index = match parse_disk_id(disk_text) {
        Ok(index) => index,
        Err(()) => {
            let _ = librustix::eprintln!("diskutil: invalid disk id: {disk_text}");
            return 2;
        }
    };
    match librustix::disk::mount(index, mountpoint) {
        Err(error) => {
            let _ = librustix::eprintln!("diskutil: mount disk{index} at {mountpoint}: {error}");
            1
        }
        Ok(()) => {
            let _ = librustix::println!("disk{index} mounted at {mountpoint}");
            0
        }
    }
}

fn cmd_format(disk_text: &str) -> i32 {
    let index = match parse_disk_id(disk_text) {
        Ok(index) => index,
        Err(()) => {
            let _ = librustix::eprintln!("diskutil: invalid disk id: {disk_text}");
            return 2;
        }
    };
    match librustix::disk::format(index) {
        Err(error) => {
            let _ = librustix::eprintln!("diskutil: format disk{index}: {error}");
            1
        }
        Ok(()) => {
            let _ = librustix::println!("disk{index} formatted as rwfs");
            0
        }
    }
}

#[cfg(not(test))]
#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    librustix::process::panic_exit(info)
}

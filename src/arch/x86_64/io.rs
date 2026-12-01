//! Narrow wrappers around x86 port I/O used by legacy platform drivers.

use core::arch::asm;

/// Read one byte from an x86 I/O port.
///
/// # Safety
/// The caller must execute at the intended privilege level and use a valid
/// device register with the access width required by that device.
pub(super) unsafe fn read_u8(port: u16) -> u8 {
    let value: u8;
    // SAFETY: The caller upholds the port and privilege-level requirements.
    unsafe {
        asm!(
            "in al, dx",
            in("dx") port,
            out("al") value,
            options(nomem, nostack, preserves_flags)
        );
    }
    value
}

/// Read one word from an x86 I/O port.
///
/// # Safety
/// The caller must execute at the intended privilege level and use a valid
/// device register with the access width required by that device.
pub(super) unsafe fn read_u16(port: u16) -> u16 {
    let value: u16;
    // SAFETY: The caller upholds the port and privilege-level requirements.
    unsafe {
        asm!(
            "in ax, dx",
            in("dx") port,
            out("ax") value,
            options(nomem, nostack, preserves_flags)
        );
    }
    value
}

/// Read one double word from an x86 I/O port.
///
/// # Safety
/// The caller must execute at the intended privilege level and use a valid
/// device register with the access width required by that device.
pub(super) unsafe fn read_u32(port: u16) -> u32 {
    let value: u32;
    // SAFETY: The caller upholds the port and privilege-level requirements.
    unsafe {
        asm!(
            "in eax, dx",
            in("dx") port,
            out("eax") value,
            options(nomem, nostack, preserves_flags)
        );
    }
    value
}

/// Write one byte to an x86 I/O port.
///
/// # Safety
/// The caller must execute at the intended privilege level and use a valid
/// device register with the access width required by that device.
pub(super) unsafe fn write_u8(port: u16, value: u8) {
    // SAFETY: The caller upholds the port and privilege-level requirements.
    unsafe {
        asm!(
            "out dx, al",
            in("dx") port,
            in("al") value,
            options(nomem, nostack, preserves_flags)
        );
    }
}

/// Write one word to an x86 I/O port.
///
/// # Safety
/// The caller must execute at the intended privilege level and use a valid
/// device register with the access width required by that device.
pub(super) unsafe fn write_u16(port: u16, value: u16) {
    // SAFETY: The caller upholds the port and privilege-level requirements.
    unsafe {
        asm!(
            "out dx, ax",
            in("dx") port,
            in("ax") value,
            options(nomem, nostack, preserves_flags)
        );
    }
}

/// Write one double word to an x86 I/O port.
///
/// # Safety
/// The caller must execute at the intended privilege level and use a valid
/// device register with the access width required by that device.
pub(super) unsafe fn write_u32(port: u16, value: u32) {
    // SAFETY: The caller upholds the port and privilege-level requirements.
    unsafe {
        asm!(
            "out dx, eax",
            in("dx") port,
            in("eax") value,
            options(nomem, nostack, preserves_flags)
        );
    }
}

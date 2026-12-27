//! x86 port-I/O adapter for validated ACPI platform power controls.

use rustix_kernel::acpi::AcpiPowerControl;
use rustix_kernel::power::{FlushBeforePower, PowerOperationError};

use super::io::{
    read_u16 as read_port_u16, write_u16 as write_port_u16, write_u8 as write_port_u8,
};

struct X86PowerIo;

impl rustix_kernel::power::PowerIo for X86PowerIo {
    fn disable_interrupts(&mut self) {
        // SAFETY: This adapter is only used at CPL 0 for a terminal transition.
        unsafe { core::arch::asm!("cli", options(nomem, nostack)) };
    }

    fn read_u16(&mut self, port: u16) -> u16 {
        // SAFETY: Ports originate from validated ACPI System-I/O GAS entries.
        unsafe { read_port_u16(port) }
    }

    fn write_u16(&mut self, port: u16, value: u16) {
        // SAFETY: Ports originate from validated ACPI PM1 control blocks.
        unsafe { write_port_u16(port, value) };
    }

    fn write_u8(&mut self, port: u16, value: u8) {
        // SAFETY: Port/value originate from a validated ACPI reset GAS.
        unsafe { write_port_u8(port, value) };
    }
}

/// Flush writable mounts and request ACPI S5.
///
/// # Safety
/// The caller must run at CPL 0, quiesce concurrent filesystem/device writers
/// through `flush`, and halt if the register request returns successfully.
pub unsafe fn request_shutdown<F: FlushBeforePower>(
    control: AcpiPowerControl,
    flush: &mut F,
) -> Result<(), PowerOperationError<F::Error>> {
    rustix_kernel::power::request_shutdown(control, &mut X86PowerIo, flush)
}

/// Flush writable mounts and request the FADT System-I/O reset value.
///
/// # Safety
/// The caller must run at CPL 0, quiesce concurrent filesystem/device writers
/// through `flush`, and halt if the reset request returns successfully.
pub unsafe fn request_reboot<F: FlushBeforePower>(
    control: AcpiPowerControl,
    flush: &mut F,
) -> Result<(), PowerOperationError<F::Error>> {
    rustix_kernel::power::request_reboot(control, &mut X86PowerIo, flush)
}

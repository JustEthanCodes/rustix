//! Ordered platform power transitions over validated ACPI controls.
//!
//! Callers must quiesce writers and provide a flush implementation that makes
//! every mounted writable device durable before the power-register writes.

use crate::acpi::AcpiPowerControl;

const SLEEP_TYPE_MASK: u16 = 0b111 << 10;
const SLEEP_ENABLE: u16 = 1 << 13;

pub trait FlushBeforePower {
    type Error;

    fn flush_all(&mut self) -> Result<(), Self::Error>;
}

/// Explicit flush implementation for a kernel with no mounted writable volumes.
/// Do not use when a writable filesystem or device is active.
pub struct NoWritableVolumes;

impl FlushBeforePower for NoWritableVolumes {
    type Error = core::convert::Infallible;

    fn flush_all(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }
}

/// Narrow hardware boundary used by the x86 adapter and host tests.
pub trait PowerIo {
    fn disable_interrupts(&mut self);
    fn read_u16(&mut self, port: u16) -> u16;
    fn write_u16(&mut self, port: u16, value: u16);
    fn write_u8(&mut self, port: u16, value: u8);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PowerOperationError<E> {
    FlushFailed(E),
    RebootUnsupported,
}

/// Flush all writable mounts, then request ACPI S5 through PM1 control blocks.
///
/// On return `Ok(())` means the request was written, not that the platform
/// honored it. Callers should halt after a successful request. A flush failure
/// leaves interrupts and power-control registers untouched.
pub fn request_shutdown<I: PowerIo, F: FlushBeforePower>(
    control: AcpiPowerControl,
    io: &mut I,
    flush: &mut F,
) -> Result<(), PowerOperationError<F::Error>> {
    flush
        .flush_all()
        .map_err(PowerOperationError::FlushFailed)?;
    io.disable_interrupts();

    let pm1a_port = control.pm1a_control_port();
    let pm1b_port = control.pm1b_control_port();
    let pm1a_original = io.read_u16(pm1a_port);
    let pm1b_original = pm1b_port.map(|port| io.read_u16(port));
    let sleep_a = (pm1a_original & !(SLEEP_TYPE_MASK | SLEEP_ENABLE))
        | (u16::from(control.sleep_type_a()) << 10);
    let sleep_b = pm1b_original.map(|original| {
        (original & !(SLEEP_TYPE_MASK | SLEEP_ENABLE)) | (u16::from(control.sleep_type_b()) << 10)
    });

    if let (Some(port), Some(value)) = (pm1b_port, sleep_b) {
        io.write_u16(port, value);
    }
    io.write_u16(pm1a_port, sleep_a);
    if let (Some(port), Some(value)) = (pm1b_port, sleep_b) {
        io.write_u16(port, value | SLEEP_ENABLE);
    }
    io.write_u16(pm1a_port, sleep_a | SLEEP_ENABLE);
    Ok(())
}

/// Flush all writable mounts, then request reset through the validated FADT GAS.
///
/// No reset-register fallback is guessed. If FADT has no supported System-I/O
/// reset register, the request fails before flushing or changing hardware state.
pub fn request_reboot<I: PowerIo, F: FlushBeforePower>(
    control: AcpiPowerControl,
    io: &mut I,
    flush: &mut F,
) -> Result<(), PowerOperationError<F::Error>> {
    let reset = control
        .reset_register()
        .ok_or(PowerOperationError::RebootUnsupported)?;
    flush
        .flush_all()
        .map_err(PowerOperationError::FlushFailed)?;
    io.disable_interrupts();
    io.write_u8(reset.port(), reset.value());
    Ok(())
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::{
        request_reboot, request_shutdown, FlushBeforePower, PowerIo, PowerOperationError,
        SLEEP_ENABLE, SLEEP_TYPE_MASK,
    };
    use crate::acpi::{AcpiPowerControl, AcpiResetRegister};
    use core::assert_eq;
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::vec::Vec;

    #[derive(Default)]
    struct MockIo {
        trace: Rc<RefCell<Vec<&'static str>>>,
        writes16: Vec<(u16, u16)>,
        writes8: Vec<(u16, u8)>,
        pm1a: u16,
        pm1b: u16,
    }

    impl PowerIo for MockIo {
        fn disable_interrupts(&mut self) {
            self.trace.borrow_mut().push("cli");
        }

        fn read_u16(&mut self, port: u16) -> u16 {
            self.trace.borrow_mut().push("read");
            if port == 0x404 {
                self.pm1a
            } else {
                self.pm1b
            }
        }

        fn write_u16(&mut self, port: u16, value: u16) {
            self.trace.borrow_mut().push("write16");
            self.writes16.push((port, value));
        }

        fn write_u8(&mut self, port: u16, value: u8) {
            self.trace.borrow_mut().push("write8");
            self.writes8.push((port, value));
        }
    }

    struct MockFlush {
        trace: Rc<RefCell<Vec<&'static str>>>,
        fail: bool,
    }

    impl FlushBeforePower for MockFlush {
        type Error = &'static str;

        fn flush_all(&mut self) -> Result<(), Self::Error> {
            self.trace.borrow_mut().push("flush");
            if self.fail {
                Err("flush failed")
            } else {
                Ok(())
            }
        }
    }

    fn control(pm1b: bool, reset: bool) -> AcpiPowerControl {
        AcpiPowerControl::new_for_test(
            0x404,
            pm1b.then_some(0x408),
            5,
            5,
            reset.then_some(AcpiResetRegister::new_for_test(0xcf9, 0x06)),
        )
    }

    #[test]
    fn shutdown_flushes_first_and_sets_sleep_type_before_enable() {
        let trace = Rc::new(RefCell::new(Vec::new()));
        let mut io = MockIo {
            trace: trace.clone(),
            pm1a: 0xa5a5,
            pm1b: 0x5a5a,
            ..MockIo::default()
        };
        let mut flush = MockFlush {
            trace: trace.clone(),
            fail: false,
        };
        assert_eq!(
            request_shutdown(control(true, false), &mut io, &mut flush),
            Ok(())
        );
        assert_eq!(
            *trace.borrow(),
            ["flush", "cli", "read", "read", "write16", "write16", "write16", "write16"]
        );
        assert_eq!(io.writes16.len(), 4);
        assert_eq!(io.writes16[0].0, 0x408);
        assert_eq!(io.writes16[1].0, 0x404);
        assert_eq!(io.writes16[2].0, 0x408);
        assert_eq!(io.writes16[3].0, 0x404);
        assert_eq!(io.writes16[0].1 & SLEEP_TYPE_MASK, 5 << 10);
        assert_eq!(io.writes16[1].1 & SLEEP_TYPE_MASK, 5 << 10);
        assert_eq!(io.writes16[0].1 & SLEEP_ENABLE, 0);
        assert_eq!(io.writes16[1].1 & SLEEP_ENABLE, 0);
        assert_ne!(io.writes16[2].1 & SLEEP_ENABLE, 0);
        assert_ne!(io.writes16[3].1 & SLEEP_ENABLE, 0);
    }

    #[test]
    fn failed_flush_prevents_all_power_register_access() {
        let trace = Rc::new(RefCell::new(Vec::new()));
        let mut io = MockIo {
            trace: trace.clone(),
            ..MockIo::default()
        };
        let mut flush = MockFlush {
            trace: trace.clone(),
            fail: true,
        };
        assert_eq!(
            request_shutdown(control(true, false), &mut io, &mut flush),
            Err(PowerOperationError::FlushFailed("flush failed"))
        );
        assert_eq!(*trace.borrow(), ["flush"]);
        assert!(io.writes16.is_empty());
    }

    #[test]
    fn reboot_flush_failure_prevents_reset_and_interrupt_change() {
        let trace = Rc::new(RefCell::new(Vec::new()));
        let mut io = MockIo {
            trace: trace.clone(),
            ..MockIo::default()
        };
        let mut flush = MockFlush {
            trace: trace.clone(),
            fail: true,
        };
        assert_eq!(
            request_reboot(control(false, true), &mut io, &mut flush),
            Err(PowerOperationError::FlushFailed("flush failed"))
        );
        assert_eq!(*trace.borrow(), ["flush"]);
        assert!(io.writes8.is_empty());
    }

    #[test]
    fn reboot_requires_validated_reset_register_and_flushes_before_write() {
        let trace = Rc::new(RefCell::new(Vec::new()));
        let mut io = MockIo {
            trace: trace.clone(),
            ..MockIo::default()
        };
        let mut flush = MockFlush {
            trace: trace.clone(),
            fail: false,
        };
        assert_eq!(
            request_reboot(control(false, true), &mut io, &mut flush),
            Ok(())
        );
        assert_eq!(*trace.borrow(), ["flush", "cli", "write8"]);
        assert_eq!(io.writes8, [(0xcf9, 0x06)]);

        let trace = Rc::new(RefCell::new(Vec::new()));
        let mut io = MockIo {
            trace: trace.clone(),
            ..MockIo::default()
        };
        let mut flush = MockFlush {
            trace: trace.clone(),
            fail: false,
        };
        assert_eq!(
            request_reboot(control(false, false), &mut io, &mut flush),
            Err(PowerOperationError::RebootUnsupported)
        );
        assert!(trace.borrow().is_empty());
    }
}

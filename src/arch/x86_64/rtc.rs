//! Bounded CMOS RTC reads for the early-boot UTC wall-clock snapshot.
//!
//! The RTC is sampled only while maskable interrupts are disabled and before
//! any other CMOS owner is installed. Status-D validity is required, so a
//! battery-invalid clock is not exposed as a timestamp. The index register is written with its
//! NMI-enable bit clear, so this path assumes the platform's usual NMI-enabled
//! state and leaves NMI enabled.

use rustix_kernel::time::{unix_seconds_from_cmos, CmosRtcRegisters, RtcTimeError};

use super::io::{read_u8, write_u8};

const CMOS_INDEX_PORT: u16 = 0x70;
const CMOS_DATA_PORT: u16 = 0x71;
const RTC_SECONDS: u8 = 0x00;
const RTC_MINUTES: u8 = 0x02;
const RTC_HOURS: u8 = 0x04;
const RTC_DAY: u8 = 0x07;
const RTC_MONTH: u8 = 0x08;
const RTC_YEAR: u8 = 0x09;
const RTC_STATUS_A: u8 = 0x0a;
const RTC_STATUS_B: u8 = 0x0b;
const RTC_STATUS_D: u8 = 0x0d;
const UPDATE_IN_PROGRESS: u8 = 0x80;
const MAX_SNAPSHOT_ATTEMPTS: usize = 8;
const MAX_UIP_POLLS: usize = 100_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RtcReadError {
    UpdateInProgressTimeout,
    UnstableSnapshot,
    InvalidTime(RtcTimeError),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RegisterSnapshot {
    values: CmosRtcRegisters,
    update_in_progress: bool,
}

unsafe fn read_register(index: u8) -> u8 {
    // SAFETY: Callers guarantee CPL 0, disabled maskable interrupts, and
    // exclusive early-boot ownership of the CMOS address/data register pair.
    unsafe {
        write_u8(CMOS_INDEX_PORT, index & 0x7f);
        read_u8(CMOS_DATA_PORT)
    }
}

unsafe fn read_snapshot() -> RegisterSnapshot {
    // SAFETY: The caller upholds the CMOS port ownership requirements.
    unsafe {
        let status_a_before = read_register(RTC_STATUS_A);
        let values = CmosRtcRegisters {
            second: read_register(RTC_SECONDS),
            minute: read_register(RTC_MINUTES),
            hour: read_register(RTC_HOURS),
            day: read_register(RTC_DAY),
            month: read_register(RTC_MONTH),
            year: read_register(RTC_YEAR),
            status_b: read_register(RTC_STATUS_B),
            status_d: read_register(RTC_STATUS_D),
        };
        let status_a_after = read_register(RTC_STATUS_A);
        RegisterSnapshot {
            values,
            update_in_progress: (status_a_before | status_a_after) & UPDATE_IN_PROGRESS != 0,
        }
    }
}

/// Read a validated UTC Unix timestamp from the legacy CMOS RTC.
///
/// The RTC must be configured to UTC. The source exposes only a two-digit year,
/// interpreted with the fixed 1970–2069 pivot. Reads are bounded and reject
/// update-in-progress, unstable, or malformed snapshots; there is no fallback.
///
/// # Safety
/// Must run at CPL 0 with maskable interrupts disabled and exclusive ownership
/// of CMOS ports 0x70/0x71. This is intended for early boot before interrupts
/// are enabled or any other CMOS user is installed.
pub unsafe fn read_unix_seconds() -> Result<u64, RtcReadError> {
    // SAFETY: The public contract requires the caller to meet the port-I/O
    // ownership and interrupt-state requirements for each bounded sample.
    unsafe {
        for _ in 0..MAX_UIP_POLLS {
            if read_register(RTC_STATUS_A) & UPDATE_IN_PROGRESS == 0 {
                break;
            }
        }
        if read_register(RTC_STATUS_A) & UPDATE_IN_PROGRESS != 0 {
            return Err(RtcReadError::UpdateInProgressTimeout);
        }

        for _ in 0..MAX_SNAPSHOT_ATTEMPTS {
            let first = read_snapshot();
            let second = read_snapshot();
            if !first.update_in_progress
                && !second.update_in_progress
                && first.values == second.values
            {
                return unix_seconds_from_cmos(first.values).map_err(RtcReadError::InvalidTime);
            }
        }
    }
    Err(RtcReadError::UnstableSnapshot)
}

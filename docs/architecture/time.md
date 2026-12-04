# Timekeeping

## Current clocks

`src/time.rs` keeps elapsed-time measurement separate from wall-clock calendar time. `PitRate`, `AtomicTickCounter`, and `MonotonicClock` use the PIT input frequency and checked integer arithmetic for elapsed intervals, deadlines, and timer-driven scheduling. These values do not depend on the calendar clock and remain the source for timeouts and elapsed-time calculations.

`src/arch/x86_64/rtc.rs` provides a bounded early-boot read of the legacy CMOS RTC. It waits a finite number of polls for update-in-progress to clear, reads two matching snapshots, and rejects an invalid Status-D clock-valid bit, update-in-progress, unstable snapshots, and malformed calendar data. The pure `unix_seconds_from_cmos` conversion is host-tested for BCD and binary encodings, 12/24-hour modes, Gregorian leap dates, and invalid fields. A valid read is reported as Unix seconds; no synthetic or monotonic-derived fallback is substituted when the RTC is unavailable or invalid.

The hardware path is intended to run once during early boot with maskable interrupts disabled, after the IDT is installed, and before any other CMOS user. It uses I/O ports `0x70`/`0x71`, leaves the CMOS NMI-enable bit clear (NMI enabled), and assumes the platform entered with NMI enabled. The RTC must be configured to UTC; this is a platform configuration assumption, not something the kernel currently detects. The hardware exposes only a two-digit year here, interpreted with a fixed 1970–2069 pivot. No FADT century-register discovery, runtime clock-setting, timezone database, RTC interrupt, or physical-hardware validation is implemented.

The RTC wall clock is for calendar timestamps. Do not use it for elapsed-time or timeout calculations: it can be unavailable, invalid, or adjusted by platform firmware. Persistent audit-log integration remains future work.

## Validation

`just test` covers pure conversion and validation. `just wall-clock-smoke` boots under OVMF and requires a valid CMOS RTC Unix timestamp to be reported under the documented UTC configuration assumption while the kernel reaches its normal prompt. This tests the configured QEMU RTC path only; it does not establish physical RTC accuracy, timezone correctness, or behavior across a wall-clock adjustment.

//! Host-testable PIT rate selection and monotonic tick accounting.
//!
//! The platform timer owns interrupt delivery. `AtomicTickCounter` is the
//! allocation-free IRQ-facing counter; it does not access hardware or enable
//! interrupts.

/// The fixed input frequency of the legacy 8254 PIT.
pub const PIT_INPUT_HZ: u32 = 1_193_182;
const NANOS_PER_SECOND: u128 = 1_000_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimeError {
    ZeroFrequency,
    FrequencyTooHigh,
    FrequencyTooLow,
    TickCounterOverflow,
    ElapsedTimeOverflow,
}

/// A rounded PIT reload value and its exact input-clock period.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PitRate {
    divisor: u16,
}

impl PitRate {
    /// Select the closest representable PIT frequency for a requested rate.
    ///
    /// The PIT divisor is limited to 1..=65535. Rounding is performed using
    /// integer arithmetic; users should use `divisor()` rather than assuming
    /// the requested rate is exact.
    pub fn for_frequency(requested_hz: u32) -> Result<Self, TimeError> {
        if requested_hz == 0 {
            return Err(TimeError::ZeroFrequency);
        }
        if requested_hz > PIT_INPUT_HZ {
            return Err(TimeError::FrequencyTooHigh);
        }
        let rounded_divisor = PIT_INPUT_HZ
            .checked_add(requested_hz / 2)
            .ok_or(TimeError::FrequencyTooHigh)?
            / requested_hz;
        if rounded_divisor == 0 {
            return Err(TimeError::FrequencyTooHigh);
        }
        if rounded_divisor > u32::from(u16::MAX) {
            return Err(TimeError::FrequencyTooLow);
        }
        Ok(Self {
            divisor: rounded_divisor as u16,
        })
    }

    pub const fn divisor(self) -> u16 {
        self.divisor
    }

    /// Return the realized rate as an exact rational number of interrupts/sec.
    pub const fn frequency_numerator_hz(self) -> u32 {
        PIT_INPUT_HZ
    }

    pub const fn frequency_denominator(self) -> u16 {
        self.divisor
    }
}

/// A lock-free tick counter suitable for a bounded single-instruction timer ISR.
///
/// It saturates rather than wrapping, so elapsed time never moves backwards.
pub struct AtomicTickCounter {
    ticks: core::sync::atomic::AtomicU64,
}

impl AtomicTickCounter {
    pub const fn new() -> Self {
        Self {
            ticks: core::sync::atomic::AtomicU64::new(0),
        }
    }

    /// Record one timer tick without taking a lock or allocating.
    pub fn tick(&self) {
        let _ = self.ticks.try_update(
            core::sync::atomic::Ordering::Relaxed,
            core::sync::atomic::Ordering::Relaxed,
            |ticks| Some(ticks.saturating_add(1)),
        );
    }

    pub fn ticks(&self) -> u64 {
        self.ticks.load(core::sync::atomic::Ordering::Acquire)
    }

    /// Convert a stable tick snapshot to nanoseconds without per-tick drift.
    pub fn elapsed_nanos(&self, rate: PitRate) -> u64 {
        elapsed_nanos_for_ticks(rate, self.ticks()).unwrap_or(u64::MAX)
    }
}

impl Default for AtomicTickCounter {
    fn default() -> Self {
        Self::new()
    }
}

/// Convert a tick snapshot using the exact PIT input-clock divisor.
pub fn elapsed_nanos_for_ticks(rate: PitRate, ticks: u64) -> Result<u64, TimeError> {
    let numerator = u128::from(ticks)
        .checked_mul(u128::from(rate.divisor))
        .and_then(|value| value.checked_mul(NANOS_PER_SECOND))
        .ok_or(TimeError::ElapsedTimeOverflow)?;
    u64::try_from(numerator / u128::from(PIT_INPUT_HZ)).map_err(|_| TimeError::ElapsedTimeOverflow)
}

/// Allocation-free monotonic time accumulated from periodic PIT interrupts.
///
/// The fractional numerator is retained across ticks, preventing per-tick
/// integer truncation from accumulating as clock drift. A caller must serialize
/// writes (normally by invoking this only from one timer handler); readers of a
/// shared clock need a separate synchronization strategy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MonotonicClock {
    ticks: u64,
    elapsed_nanos: u64,
    fractional_numerator: u32,
}

impl MonotonicClock {
    pub const fn new() -> Self {
        Self {
            ticks: 0,
            elapsed_nanos: 0,
            fractional_numerator: 0,
        }
    }

    pub const fn ticks(self) -> u64 {
        self.ticks
    }

    pub const fn elapsed_nanos(self) -> u64 {
        self.elapsed_nanos
    }

    /// Account for exactly one periodic PIT interrupt.
    ///
    /// On overflow the clock is left unchanged. The configured divisor is also
    /// used as the input-cycle count for one interrupt period.
    pub fn advance_pit_tick(&mut self, rate: PitRate) -> Result<(), TimeError> {
        let next_ticks = self
            .ticks
            .checked_add(1)
            .ok_or(TimeError::TickCounterOverflow)?;
        let numerator = u128::from(rate.divisor)
            .checked_mul(NANOS_PER_SECOND)
            .and_then(|value| value.checked_add(u128::from(self.fractional_numerator)))
            .ok_or(TimeError::ElapsedTimeOverflow)?;
        let whole_nanos = numerator / u128::from(PIT_INPUT_HZ);
        let fractional_numerator = (numerator % u128::from(PIT_INPUT_HZ)) as u32;
        let elapsed_nanos = self
            .elapsed_nanos
            .checked_add(u64::try_from(whole_nanos).map_err(|_| TimeError::ElapsedTimeOverflow)?)
            .ok_or(TimeError::ElapsedTimeOverflow)?;

        self.ticks = next_ticks;
        self.elapsed_nanos = elapsed_nanos;
        self.fractional_numerator = fractional_numerator;
        Ok(())
    }
}

/// Raw date/time registers from a stable CMOS RTC snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CmosRtcRegisters {
    pub second: u8,
    pub minute: u8,
    pub hour: u8,
    pub day: u8,
    pub month: u8,
    pub year: u8,
    pub status_b: u8,
    pub status_d: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RtcTimeError {
    UpdateDisabled,
    ClockInvalid,
    InvalidBcd,
    InvalidSecond,
    InvalidMinute,
    InvalidHour,
    InvalidYear,
    InvalidDay,
    InvalidMonth,
    InvalidDate,
}

fn decode_rtc_value(value: u8, binary_mode: bool) -> Result<u8, RtcTimeError> {
    if binary_mode {
        return Ok(value);
    }

    let ones = value & 0x0f;
    let tens = value >> 4;
    if ones > 9 || tens > 9 {
        return Err(RtcTimeError::InvalidBcd);
    }
    Ok(tens * 10 + ones)
}

fn is_leap_year(year: u16) -> bool {
    year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400))
}

/// Convert a stable CMOS register snapshot to seconds since the Unix epoch.
///
/// Status-B selects binary versus BCD values and 24-hour versus 12-hour time.
/// The RTC's two-digit year uses a fixed pivot: 70–99 means 1970–1999 and
/// 00–69 means 2000–2069. The returned value is UTC only if the platform RTC
/// itself is configured to UTC. This conversion does not affect monotonic time.
pub fn unix_seconds_from_cmos(registers: CmosRtcRegisters) -> Result<u64, RtcTimeError> {
    const BINARY_MODE: u8 = 1 << 2;
    const HOUR_24_MODE: u8 = 1 << 1;
    const UPDATE_INHIBIT: u8 = 1 << 7;
    const CLOCK_VALID: u8 = 1 << 7;

    if registers.status_d & CLOCK_VALID == 0 {
        return Err(RtcTimeError::ClockInvalid);
    }
    if registers.status_b & UPDATE_INHIBIT != 0 {
        return Err(RtcTimeError::UpdateDisabled);
    }
    let binary_mode = registers.status_b & BINARY_MODE != 0;
    let hour_24_mode = registers.status_b & HOUR_24_MODE != 0;
    let second = decode_rtc_value(registers.second, binary_mode)?;
    let minute = decode_rtc_value(registers.minute, binary_mode)?;
    let is_pm = registers.hour & 0x80 != 0;
    let raw_hour = if hour_24_mode {
        registers.hour
    } else {
        registers.hour & 0x7f
    };
    let mut hour = decode_rtc_value(raw_hour, binary_mode)?;
    let day = decode_rtc_value(registers.day, binary_mode)?;
    let month = decode_rtc_value(registers.month, binary_mode)?;
    let year = decode_rtc_value(registers.year, binary_mode)?;

    if second > 59 {
        return Err(RtcTimeError::InvalidSecond);
    }
    if minute > 59 {
        return Err(RtcTimeError::InvalidMinute);
    }
    if hour_24_mode {
        if is_pm || hour > 23 {
            return Err(RtcTimeError::InvalidHour);
        }
    } else {
        if !(1..=12).contains(&hour) {
            return Err(RtcTimeError::InvalidHour);
        }
        hour = (hour % 12) + if is_pm { 12 } else { 0 };
    }
    if !(1..=12).contains(&month) {
        return Err(RtcTimeError::InvalidMonth);
    }

    if year > 99 {
        return Err(RtcTimeError::InvalidYear);
    }
    let year = if year >= 70 {
        1_900 + u16::from(year)
    } else {
        2_000 + u16::from(year)
    };
    let days_in_month = match month {
        2 if is_leap_year(year) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    };
    if day == 0 {
        return Err(RtcTimeError::InvalidDay);
    }
    if day > days_in_month {
        return Err(RtcTimeError::InvalidDate);
    }

    let mut days_since_epoch = 0u64;
    for prior_year in 1970..year {
        days_since_epoch += if is_leap_year(prior_year) { 366 } else { 365 };
    }
    for prior_month in 1..month {
        days_since_epoch += match prior_month {
            2 if is_leap_year(year) => 29,
            2 => 28,
            4 | 6 | 9 | 11 => 30,
            _ => 31,
        };
    }
    days_since_epoch += u64::from(day - 1);

    Ok(days_since_epoch * 86_400
        + u64::from(hour) * 3_600
        + u64::from(minute) * 60
        + u64::from(second))
}

/// A monotonic deadline represented in nanoseconds since the clock origin.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Deadline(u64);

impl Deadline {
    pub const fn at_nanos(timestamp: u64) -> Self {
        Self(timestamp)
    }

    pub const fn timestamp_nanos(self) -> u64 {
        self.0
    }

    pub const fn is_reached(self, now_nanos: u64) -> bool {
        now_nanos >= self.0
    }

    pub fn after(now_nanos: u64, delay_nanos: u64) -> Result<Self, TimeError> {
        now_nanos
            .checked_add(delay_nanos)
            .map(Self)
            .ok_or(TimeError::ElapsedTimeOverflow)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        elapsed_nanos_for_ticks, unix_seconds_from_cmos, AtomicTickCounter, CmosRtcRegisters,
        Deadline, MonotonicClock, PitRate, RtcTimeError, TimeError, PIT_INPUT_HZ,
    };
    use core::assert_eq;

    #[test]
    fn selects_rounded_pit_rates_and_rejects_unrepresentable_requests() {
        let rate = PitRate::for_frequency(100).unwrap();
        assert_eq!(rate.divisor(), 11_932);
        assert_eq!(rate.frequency_numerator_hz(), PIT_INPUT_HZ);
        assert_eq!(rate.frequency_denominator(), 11_932);
        assert_eq!(PitRate::for_frequency(0), Err(TimeError::ZeroFrequency));
        assert_eq!(
            PitRate::for_frequency(PIT_INPUT_HZ + 1),
            Err(TimeError::FrequencyTooHigh)
        );
        assert_eq!(PitRate::for_frequency(18), Err(TimeError::FrequencyTooLow));
    }

    #[test]
    fn fractional_tick_time_does_not_accumulate_per_tick_rounding_drift() {
        let rate = PitRate::for_frequency(100).unwrap();
        let mut clock = MonotonicClock::new();
        for _ in 0..100_000 {
            clock.advance_pit_tick(rate).unwrap();
        }

        let expected_numerator = u128::from(rate.divisor()) * 100_000 * 1_000_000_000u128;
        let expected_nanos = expected_numerator / u128::from(PIT_INPUT_HZ);
        assert_eq!(clock.ticks(), 100_000);
        assert_eq!(u128::from(clock.elapsed_nanos()), expected_nanos);
    }

    #[test]
    fn monotonic_clock_handles_deadlines_and_rejects_overflow() {
        assert_eq!(Deadline::after(100, 50), Ok(Deadline::at_nanos(150)));
        assert!(!Deadline::at_nanos(150).is_reached(149));
        assert!(Deadline::at_nanos(150).is_reached(150));
        assert_eq!(
            Deadline::after(u64::MAX, 1),
            Err(TimeError::ElapsedTimeOverflow)
        );
    }

    #[test]
    fn atomic_tick_counter_saturates_and_elapsed_time_uses_exact_divisor() {
        let rate = PitRate::for_frequency(100).unwrap();
        let ticks = AtomicTickCounter::new();
        ticks.tick();
        ticks.tick();
        assert_eq!(ticks.ticks(), 2);
        assert_eq!(
            ticks.elapsed_nanos(rate),
            elapsed_nanos_for_ticks(rate, 2).unwrap()
        );
        assert_eq!(
            elapsed_nanos_for_ticks(rate, 100),
            Ok(
                (u128::from(rate.divisor()) * 100 * 1_000_000_000u128 / u128::from(PIT_INPUT_HZ))
                    as u64
            )
        );
        let saturated = AtomicTickCounter {
            ticks: core::sync::atomic::AtomicU64::new(u64::MAX),
        };
        saturated.tick();
        assert_eq!(saturated.ticks(), u64::MAX);
        assert_eq!(saturated.elapsed_nanos(rate), u64::MAX);
    }

    #[test]
    fn failed_tick_updates_leave_the_monotonic_clock_unchanged() {
        let rate = PitRate::for_frequency(100).unwrap();
        let mut tick_overflow = MonotonicClock {
            ticks: u64::MAX,
            ..MonotonicClock::new()
        };
        let before_tick_overflow = tick_overflow;
        assert_eq!(
            tick_overflow.advance_pit_tick(rate),
            Err(TimeError::TickCounterOverflow)
        );
        assert_eq!(tick_overflow, before_tick_overflow);

        let mut time_overflow = MonotonicClock {
            elapsed_nanos: u64::MAX,
            ..MonotonicClock::new()
        };
        let before_time_overflow = time_overflow;
        assert_eq!(
            time_overflow.advance_pit_tick(rate),
            Err(TimeError::ElapsedTimeOverflow)
        );
        assert_eq!(time_overflow, before_time_overflow);
    }

    #[test]
    fn cmos_bcd_twelve_hour_clock_converts_midnight_and_pm() {
        let midnight = CmosRtcRegisters {
            second: 0,
            minute: 0,
            hour: 0x12,
            day: 0x01,
            month: 0x01,
            year: 0x00,
            status_b: 0,
            status_d: 1 << 7,
        };
        assert_eq!(unix_seconds_from_cmos(midnight), Ok(946_684_800));

        let noon = CmosRtcRegisters {
            hour: 0x92,
            ..midnight
        };
        assert_eq!(unix_seconds_from_cmos(noon), Ok(946_728_000));
    }

    #[test]
    fn cmos_binary_twenty_four_hour_clock_validates_leap_day() {
        let leap_day = CmosRtcRegisters {
            second: 59,
            minute: 59,
            hour: 23,
            day: 29,
            month: 2,
            year: 24,
            status_b: (1 << 2) | (1 << 1),
            status_d: 1 << 7,
        };
        assert_eq!(unix_seconds_from_cmos(leap_day), Ok(1_709_251_199));
        assert_eq!(
            unix_seconds_from_cmos(CmosRtcRegisters {
                day: 29,
                year: 23,
                ..leap_day
            }),
            Err(RtcTimeError::InvalidDate)
        );
    }

    #[test]
    fn cmos_rtc_rejects_bad_bcd_fields_and_disabled_updates() {
        let valid = CmosRtcRegisters {
            second: 0,
            minute: 0,
            hour: 0,
            day: 1,
            month: 1,
            year: 70,
            status_b: (1 << 2) | (1 << 1),
            status_d: 1 << 7,
        };
        assert_eq!(unix_seconds_from_cmos(valid), Ok(0));
        assert_eq!(
            unix_seconds_from_cmos(CmosRtcRegisters {
                status_d: 0,
                ..valid
            }),
            Err(RtcTimeError::ClockInvalid)
        );
        assert_eq!(
            unix_seconds_from_cmos(CmosRtcRegisters {
                second: 0x6a,
                status_b: 0,
                ..valid
            }),
            Err(RtcTimeError::InvalidBcd)
        );
        assert_eq!(
            unix_seconds_from_cmos(CmosRtcRegisters {
                status_b: 1 << 7,
                ..valid
            }),
            Err(RtcTimeError::UpdateDisabled)
        );
        assert_eq!(
            unix_seconds_from_cmos(CmosRtcRegisters { year: 100, ..valid }),
            Err(RtcTimeError::InvalidYear)
        );
    }
}

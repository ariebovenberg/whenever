use super::{
    difference::{self, ExactUnit, ExactUnitSet},
    itemized_delta::ItemizedDelta,
    round,
    scalar::{DeltaField, DeltaNanos, DeltaSeconds, Offset, SubSecNanos},
    units::{NS_PER_HOUR, NS_PER_MINUTE, NS_PER_SECOND},
};
use crate::common::parse::extract_digit;
use std::{fmt, ops::Neg};

/// A duration of time with nanosecond precision.
#[derive(Debug, Eq, PartialEq, Ord, PartialOrd, Copy, Clone)]
pub(crate) struct TimeDelta {
    // Invariant: a TimeDelta is always between TimeDelta::MIN and TimeDelta::MAX, inclusive.
    pub(crate) secs: DeltaSeconds,
    pub(crate) subsec: SubSecNanos,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub(crate) enum ParseError {
    Invalid,
    OutOfRange,
}

impl TimeDelta {
    pub(crate) const MIN: Self = Self {
        secs: DeltaSeconds::MIN,
        subsec: SubSecNanos::MIN,
    };
    pub(crate) const MAX: Self = Self {
        secs: DeltaSeconds::MAX,
        subsec: SubSecNanos::MIN,
    };
    pub(crate) const RESOLUTION: Self = Self {
        secs: DeltaSeconds::ZERO,
        subsec: SubSecNanos::new_unchecked(1),
    };
    pub(crate) const ZERO: Self = Self {
        secs: DeltaSeconds::ZERO,
        subsec: SubSecNanos::MIN,
    };

    pub(crate) fn from_nanos_f64(nanos: f64) -> Option<Self> {
        if nanos.is_nan()
            || !(DeltaNanos::MIN.get() as f64..=DeltaNanos::MAX.get() as f64).contains(&nanos)
        {
            return None;
        }
        let nanos = nanos as i128;
        Some(TimeDelta {
            secs: DeltaSeconds::new_unchecked(nanos.div_euclid(NS_PER_SECOND as i128) as _),
            subsec: SubSecNanos::new_unchecked(nanos.rem_euclid(NS_PER_SECOND as i128) as _),
        })
    }

    /// The ratio of two deltas, as Python's `int / int` computes it.
    pub(crate) fn ratio(self, other: TimeDelta) -> f64 {
        div_nanos(self.total_nanos(), other.total_nanos())
    }

    /// Scale by a float, rounding half-even to the nearest nanosecond.
    /// `None` for `nan` or a result out of range.
    pub(crate) fn scale_f64(self, factor: f64, divide: bool) -> Option<Self> {
        // One correctly rounded conversion, as Python's `int * float` does
        let nanos = self.total_nanos() as f64;
        Self::from_nanos_f64(
            if divide {
                nanos / factor
            } else {
                nanos * factor
            }
            .round_ties_even(),
        )
    }

    /// Divide by a nonzero integer, rounding half-even to the nearest nanosecond.
    pub(crate) fn div_round_half_even(self, divisor: i128) -> Self {
        debug_assert!(divisor != 0);
        let nanos = self.total_nanos();
        let (n_abs, d_abs) = (nanos.unsigned_abs(), divisor.unsigned_abs());
        let (quotient, remainder) = (n_abs / d_abs, n_abs % d_abs);
        // Compare against the half without doubling, so a huge divisor can't overflow.
        let round_up = remainder > d_abs - remainder
            || (remainder == d_abs - remainder && !quotient.is_multiple_of(2));
        let quotient = (quotient + u128::from(round_up)) as i128;
        // SAFETY: the quotient's magnitude never exceeds the dividend's, which is in range.
        Self::from_nanos_unchecked(if (nanos < 0) != (divisor < 0) {
            -quotient
        } else {
            quotient
        })
    }

    pub(crate) const fn from_nanos_unchecked(nanos: i128) -> Self {
        TimeDelta {
            secs: DeltaSeconds::new_unchecked(nanos.div_euclid(NS_PER_SECOND as i128) as _),
            subsec: SubSecNanos::new_unchecked(nanos.rem_euclid(NS_PER_SECOND as i128) as _),
        }
    }

    pub(crate) fn from_nanos(nanos: i128) -> Option<Self> {
        let (secs, subsec) = DeltaNanos::new(nanos)?.sec_subsec();
        Some(Self { secs, subsec })
    }

    pub(crate) const fn total_nanos(self) -> i128 {
        self.secs.get() as i128 * NS_PER_SECOND as i128 + self.subsec.get() as i128
    }

    pub(crate) const fn is_zero(self) -> bool {
        self.secs.get() == 0 && self.subsec.get() == 0
    }

    pub(crate) fn parse_iso(mut s: &[u8]) -> Result<Self, ParseError> {
        let negate = (s.len() >= 4)
            .then(|| parse_prefix(&mut s))
            .flatten()
            .ok_or(ParseError::Invalid)?;
        let (nanos, is_empty) = parse_all_components(&mut s).ok_or(ParseError::Invalid)?;
        if is_empty {
            return Err(ParseError::Invalid);
        }
        Self::from_nanos(i128::try_from(nanos).map_err(|_| ParseError::OutOfRange)?)
            .ok_or(ParseError::OutOfRange)
            .map(|d| d.negate_if(negate))
    }

    pub(crate) fn abs(self) -> Self {
        if self.secs.get() >= 0 { self } else { -self }
    }

    pub(crate) fn add(self, other: Self) -> Option<Self> {
        Self::from_nanos(self.total_nanos() + other.total_nanos())
    }

    pub(crate) fn round(self, increment: DeltaIncrement, mode: round::Mode) -> Option<Self> {
        // Round the magnitude, then restore the sign
        let negative = self.is_negative();
        let increment = increment.total_nanos();
        let magnitude = self.total_nanos().abs();
        let quotient = magnitude / increment;
        let remainder = magnitude % increment;
        let round_up = mode.to_abs(negative).rounds_up(
            remainder > 0,
            remainder.cmp(&(increment - remainder)),
            quotient % 2 != 0,
        );
        let rounded = (quotient + i128::from(round_up)) * increment;
        Self::from_nanos(if negative { -rounded } else { rounded })
    }

    pub(crate) fn fmt_iso(self) -> String {
        if self.is_zero() {
            return "PT0S".to_string();
        }
        let mut result = String::with_capacity(8);
        let absolute = if self.is_negative() {
            result.push('-');
            -self
        } else {
            self
        };
        result.push_str("PT");
        fmt_components_abs(absolute, &mut result);
        result
    }

    pub(crate) fn in_exact_units(
        self,
        units: ExactUnitSet,
        round_increment: difference::DifferenceIncrement,
        round_mode: round::Mode,
    ) -> Option<ItemizedDelta> {
        self.round_in_units(units, round_increment, round_mode)?
            .itemize(units)
    }

    /// Round to a multiple of the increment in the smallest unit. Below a
    /// larger unit, only the component under that unit is rounded, and
    /// rounding up carries into it: the smallest component stays a multiple
    /// of the increment, below the next unit.
    pub(crate) fn round_in_units(
        self,
        units: ExactUnitSet,
        round_increment: difference::DifferenceIncrement,
        round_mode: round::Mode,
    ) -> Option<Self> {
        let increment = (units.smallest().in_nanos() as u64 as u128)
            .checked_mul(round_increment.as_i128() as u128)
            .and_then(DeltaIncrement::from_nanos)?;
        let next = match units.second_smallest() {
            // Where the increment divides the next unit, rounding the
            // component is rounding the total.
            Some(next)
                if !(next.in_nanos() as u128).is_multiple_of(increment.total_nanos() as u128) =>
            {
                next.in_nanos() as i128
            }
            _ => return self.round(increment, round_mode),
        };
        let increment = increment.total_nanos();
        let negative = self.is_negative();
        let magnitude = self.total_nanos().abs();
        let component = magnitude % next;
        let remainder = component % increment;
        let truncated = magnitude - remainder;
        let rounded = if round_mode.to_abs(negative).rounds_up(
            remainder > 0,
            remainder.cmp(&(increment - remainder)),
            (component / increment) % 2 != 0,
        ) {
            let carried = truncated + increment;
            carried - carried % next % increment
        } else {
            truncated
        };
        Self::from_nanos(if negative { -rounded } else { rounded })
    }

    /// Balance over the given units. Whatever is below the smallest is dropped.
    pub(crate) fn itemize(self, units: ExactUnitSet) -> Option<ItemizedDelta> {
        debug_assert!(
            !units.contains(ExactUnit::Milliseconds) && !units.contains(ExactUnit::Microseconds)
        );
        let mut remaining = self.total_nanos();
        let mut target = ItemizedDelta::UNSET;
        type Setter = fn(&mut ItemizedDelta, i128) -> Option<()>;
        let fields: &[(ExactUnit, Setter)] = &[
            (ExactUnit::Weeks, |t, v| {
                t.weeks = DeltaField::new_unchecked(i32::try_from(v).ok()?);
                Some(())
            }),
            (ExactUnit::Days, |t, v| {
                t.days = DeltaField::new_unchecked(i32::try_from(v).ok()?);
                Some(())
            }),
            (ExactUnit::Hours, |t, v| {
                t.hours = DeltaField::new_unchecked(i32::try_from(v).ok()?);
                Some(())
            }),
            (ExactUnit::Minutes, |t, v| {
                t.minutes = DeltaField::new_unchecked(i64::try_from(v).ok()?);
                Some(())
            }),
            (ExactUnit::Seconds, |t, v| {
                t.seconds = DeltaField::new_unchecked(i64::try_from(v).ok()?);
                Some(())
            }),
        ];
        for &(unit, set) in fields {
            if units.contains(unit) {
                let per = unit.in_nanos() as i128;
                let value = remaining / per;
                remaining %= per;
                set(&mut target, value)?;
            }
        }
        if units.contains(ExactUnit::Nanoseconds) {
            target.nanos = DeltaField::new_unchecked(i32::try_from(remaining).ok()?);
        }
        Some(target)
    }

    pub(crate) fn negate_if(self, condition: bool) -> Self {
        if condition { -self } else { self }
    }

    pub(crate) fn is_negative(self) -> bool {
        self.secs.get() < 0
    }
}

impl Neg for TimeDelta {
    type Output = Self;

    fn neg(self) -> TimeDelta {
        TimeDelta::from_nanos_unchecked(-self.total_nanos())
    }
}

impl fmt::Display for TimeDelta {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut isofmt = self.fmt_iso().into_bytes();
        for c in isofmt.iter_mut().skip(3) {
            *c = c.to_ascii_lowercase();
        }
        // SAFETY: ISO formatting only emits ASCII.
        f.write_str(unsafe { std::str::from_utf8_unchecked(&isofmt) })
    }
}

/// Divide two nanosecond counts with a single rounding to the nearest
/// float, as Python's `int / int` does. Converting each count to a float
/// first rounds twice once a count exceeds 2**53 (about 104 days).
pub(crate) fn div_nanos(num: i128, den: i128) -> f64 {
    debug_assert!(den != 0);
    const EXACT: u128 = 1 << f64::MANTISSA_DIGITS;
    let (a, b) = (num.unsigned_abs(), den.unsigned_abs());
    if a == 0 || (a <= EXACT && b <= EXACT) {
        // Both convert exactly, so the division rounds only once
        return num as f64 / den as f64;
    }
    // Scale so the integer quotient has 55 or 56 bits: more than a float
    // holds, leaving room for a sticky bit below the rounding bit.
    // Delta nanoseconds fit in 70 bits, so neither shift overflows.
    let shift = 55 - (a.ilog2() as i32 - b.ilog2() as i32);
    let (a, b) = if shift >= 0 {
        (a << shift, b)
    } else {
        (a, b << -shift)
    };
    // The sticky bit rounds the quotient to odd, so the truncated remainder
    // can't turn into a false tie in the conversion below. Rounding to odd
    // with two spare bits, then to nearest, rounds correctly.
    let q = (a / b) | u128::from(a % b != 0);
    // Rounds once (ties to even); the power of two scales back exactly
    let mag = q as f64 * f64::from_bits(((1023 - shift) as u64) << 52);
    if (num < 0) != (den < 0) { -mag } else { mag }
}

pub(crate) fn fmt_components_abs(delta: TimeDelta, result: &mut String) {
    let TimeDelta { secs, subsec } = delta;
    debug_assert!(secs.get() >= 0);
    let (hours, minutes, seconds) = secs.abs_hms();
    if hours != 0 {
        result.push_str(&format!("{hours}H"));
    }
    if minutes != 0 {
        result.push_str(&format!("{minutes}M"));
    }
    if seconds != 0 || subsec.get() != 0 {
        result.push_str(&format!("{seconds}{subsec}S"));
    }
}

pub(crate) fn parse_prefix(s: &mut &[u8]) -> Option<bool> {
    let negative = match s[0] {
        b'+' => {
            *s = &s[1..];
            false
        }
        b'-' => {
            *s = &s[1..];
            true
        }
        _ => false,
    };
    s[..2].eq_ignore_ascii_case(b"PT").then(|| {
        *s = &s[2..];
        negative
    })
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum TimeUnit {
    Hours,
    Minutes,
    Nanos { has_fraction: bool },
}

fn parse_nano_fractions(s: &[u8]) -> Option<u32> {
    if s.is_empty() {
        return None;
    }
    let mut tally = extract_digit(s, 0)? as u32 * 100_000_000;
    for i in 1..s.len().min(9) {
        match s[i] {
            c if c.is_ascii_digit() => tally += u32::from(c - b'0') * 10_u32.pow(8 - i as u32),
            b'S' | b's' if i + 1 == s.len() => return Some(tally),
            _ => return None,
        }
    }
    (s.len() == 10 && s[9].eq_ignore_ascii_case(&b's')).then_some(tally)
}

pub(crate) fn parse_time_component(s: &mut &[u8]) -> Option<(u128, TimeUnit)> {
    if s.len() < 2 {
        return None;
    }
    let mut tally: u128 = 0;
    // At most 35 digits, then the unit
    for i in 0..s.len().min(36) {
        match s[i] {
            c if c.is_ascii_digit() => tally = tally * 10 + u128::from(c - b'0'),
            b'H' | b'h' if i > 0 => {
                *s = &s[i + 1..];
                return Some((tally, TimeUnit::Hours));
            }
            b'M' | b'm' if i > 0 => {
                *s = &s[i + 1..];
                return Some((tally, TimeUnit::Minutes));
            }
            b'S' | b's' if i > 0 => {
                *s = &s[i + 1..];
                return Some((
                    tally.saturating_mul(NS_PER_SECOND as u128),
                    TimeUnit::Nanos {
                        has_fraction: false,
                    },
                ));
            }
            b'.' | b',' if i > 0 => {
                let result = parse_nano_fractions(&s[i + 1..]).map(|nanos| {
                    (
                        tally
                            .saturating_mul(NS_PER_SECOND as u128)
                            .saturating_add(nanos as u128),
                        TimeUnit::Nanos { has_fraction: true },
                    )
                });
                *s = &[];
                return result;
            }
            _ => break,
        }
    }
    None
}

/// The total in nanoseconds, saturating on overflow, and whether it is empty.
pub(crate) fn parse_all_components(s: &mut &[u8]) -> Option<(u128, bool)> {
    let mut previous = None;
    let mut nanos: u128 = 0;
    while !s.is_empty() {
        let (value, unit) = parse_time_component(s)?;
        match (unit, previous.replace(unit)) {
            (TimeUnit::Hours, None) => {
                nanos = nanos.saturating_add(value.saturating_mul(NS_PER_HOUR as u128));
            }
            (TimeUnit::Minutes, None | Some(TimeUnit::Hours)) => {
                nanos = nanos.saturating_add(value.saturating_mul(NS_PER_MINUTE as u128));
            }
            (TimeUnit::Nanos { .. }, _) => {
                nanos = nanos.saturating_add(value);
                if !s.is_empty() {
                    return None;
                }
                break;
            }
            _ => return None,
        }
    }
    Some((nanos, previous.is_none()))
}

impl Offset {
    pub(crate) const fn to_delta(self) -> TimeDelta {
        TimeDelta {
            secs: DeltaSeconds::new_unchecked(self.get() as _),
            subsec: SubSecNanos::MIN,
        }
    }
}

/// A rounding increment in nanoseconds: positive, and at most `u64::MAX` seconds.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub(crate) struct DeltaIncrement(i128);

impl DeltaIncrement {
    pub(crate) fn from_nanos(nanos: u128) -> Option<Self> {
        (nanos != 0 && nanos / NS_PER_SECOND as u128 <= u64::MAX as u128)
            .then_some(Self(nanos as i128))
    }

    pub(crate) fn total_nanos(self) -> i128 {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn div_nanos_rounds_once() {
        const NS: i128 = 1_000_000_000;
        // Converting 5_053_016_787 * 10**9 to a float first gives ...787.000001
        assert_eq!(div_nanos(5_053_016_787 * NS, NS), 5_053_016_787.0);
        assert_eq!(div_nanos(-5_053_016_787 * NS, NS), -5_053_016_787.0);
        assert_eq!(div_nanos(5_053_016_787 * NS, -NS), -5_053_016_787.0);
        // 150 days and 1 ns: the nanosecond survives
        assert_eq!(div_nanos(12_960_000 * NS + 1, NS), 12_960_000.000_000_002);
        // Small values take the plain float path
        assert_eq!(div_nanos(3 * NS + 1, NS), 3.000_000_001);
        assert_eq!(div_nanos(1, 3), 1.0 / 3.0);
        assert!(div_nanos(0, -(1 << 60)).is_sign_negative());
        // Large divisor
        assert_eq!(div_nanos(1 << 60, 3 << 60), 1.0 / 3.0);
        assert_eq!(div_nanos((1 << 68) + 1, 1 << 68), 1.0);
    }
}

use std::fmt;
use std::str::FromStr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::Invalid;

const NANOS_PER_SECOND: u32 = 1_000_000_000;
const SECONDS_PER_DAY: i64 = 86_400;

/// A UTC timestamp covering all of PostgreSQL's `timestamptz` range, which mainstream Rust
/// date-time types do not. Its text form is ISO-8601 with 0, 3, 6 or 9 fractional digits; cursors
/// and audit payloads persist that text.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Instant {
    seconds: i64,
    nanos: u32,
}

impl Instant {
    pub const MIN: Self = Self { seconds: -31_557_014_167_219_200, nanos: 0 };
    pub const MAX: Self = Self { seconds: 31_556_889_864_403_199, nanos: 999_999_999 };

    pub fn now() -> Self {
        match SystemTime::now().duration_since(UNIX_EPOCH) {
            Ok(elapsed) => Self { seconds: elapsed.as_secs() as i64, nanos: elapsed.subsec_nanos() },
            Err(before) => Self { seconds: 0, nanos: 0 }.saturating_sub(before.duration()),
        }
    }

    pub fn from_epoch_seconds(seconds: i64) -> Self {
        Self { seconds: seconds.clamp(Self::MIN.seconds, Self::MAX.seconds), nanos: 0 }
    }

    pub fn from_epoch_millis(millis: i64) -> Self {
        Self::from_epoch_micros(millis.saturating_mul(1000))
    }

    pub fn from_epoch_micros(micros: i64) -> Self {
        Self { seconds: micros.div_euclid(1_000_000), nanos: micros.rem_euclid(1_000_000) as u32 * 1000 }
    }

    pub fn epoch_seconds(self) -> i64 {
        self.seconds
    }

    pub fn subsec_nanos(self) -> u32 {
        self.nanos
    }

    /// Microseconds since the Unix epoch, rounded towards the past and saturating.
    pub fn epoch_micros(self) -> i64 {
        self.seconds.saturating_mul(1_000_000).saturating_add(i64::from(self.nanos / 1000))
    }

    pub fn epoch_millis(self) -> i64 {
        self.seconds.saturating_mul(1000).saturating_add(i64::from(self.nanos / 1_000_000))
    }

    pub fn truncated_to_micros(self) -> Self {
        Self { nanos: self.nanos / 1000 * 1000, ..self }
    }

    pub fn checked_add(self, duration: Duration) -> Option<Self> {
        let nanos = self.nanos + duration.subsec_nanos();
        let seconds = self
            .seconds
            .checked_add(i64::try_from(duration.as_secs()).ok()?)?
            .checked_add(i64::from(nanos / NANOS_PER_SECOND))?;
        let sum = Self { seconds, nanos: nanos % NANOS_PER_SECOND };
        (sum <= Self::MAX).then_some(sum)
    }

    pub fn saturating_add(self, duration: Duration) -> Self {
        self.checked_add(duration).unwrap_or(Self::MAX)
    }

    pub fn saturating_sub(self, duration: Duration) -> Self {
        let borrow = duration.subsec_nanos() > self.nanos;
        let nanos = self.nanos + if borrow { NANOS_PER_SECOND } else { 0 } - duration.subsec_nanos();
        i64::try_from(duration.as_secs())
            .ok()
            .and_then(|seconds| self.seconds.checked_sub(seconds)?.checked_sub(i64::from(borrow)))
            .map(|seconds| Self { seconds, nanos })
            .filter(|difference| *difference >= Self::MIN)
            .unwrap_or(Self::MIN)
    }

    /// Time elapsed since `earlier`, or zero when `earlier` is in the future.
    pub fn since(self, earlier: Self) -> Duration {
        if earlier >= self {
            return Duration::ZERO;
        }
        let borrow = earlier.nanos > self.nanos;
        Duration::new(
            (self.seconds - earlier.seconds - i64::from(borrow)) as u64,
            self.nanos + if borrow { NANOS_PER_SECOND } else { 0 } - earlier.nanos,
        )
    }
}

impl fmt::Display for Instant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (year, month, day) = civil_from_days(self.seconds.div_euclid(SECONDS_PER_DAY));
        let second = self.seconds.rem_euclid(SECONDS_PER_DAY);
        match year {
            10_000.. => write!(f, "+{year}")?,
            0..=9999 => write!(f, "{year:04}")?,
            _ => write!(f, "-{:04}", -year)?,
        }
        write!(f, "-{month:02}-{day:02}T{:02}:{:02}:{:02}", second / 3600, second / 60 % 60, second % 60)?;
        match self.nanos {
            0 => {}
            nanos if nanos % 1_000_000 == 0 => write!(f, ".{:03}", nanos / 1_000_000)?,
            nanos if nanos % 1000 == 0 => write!(f, ".{:06}", nanos / 1000)?,
            nanos => write!(f, ".{nanos:09}")?,
        }
        f.write_str("Z")
    }
}

impl fmt::Debug for Instant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl FromStr for Instant {
    type Err = Invalid;

    fn from_str(value: &str) -> Result<Self, Invalid> {
        parse(value).ok_or(Invalid("Invalid ISO-8601 timestamp"))
    }
}

fn parse(value: &str) -> Option<Instant> {
    let mut cursor = Cursor(value.as_bytes());
    let sign = cursor.take(|b| matches!(b, b'+' | b'-'));
    let year_digits = cursor.digits(4, 10)?;
    let year: i64 = year_digits.parse().ok()?;
    let extended = year_digits.len() > 4;
    let year = match sign {
        Some(b'-') if year != 0 => -year,
        Some(b'+') if extended => year,
        None if !extended => year,
        _ => return None,
    };
    cursor.expect(b'-')?;
    let month: u32 = cursor.digits(2, 2)?.parse().ok()?;
    cursor.expect(b'-')?;
    let day: u32 = cursor.digits(2, 2)?.parse().ok()?;
    if !(1..=12).contains(&month) || day == 0 || day > days_in_month(year, month) {
        return None;
    }
    cursor.take(|b| matches!(b, b'T' | b't'))?;
    let hour: i64 = cursor.digits(2, 2)?.parse().ok()?;
    cursor.expect(b':')?;
    let minute: i64 = cursor.digits(2, 2)?.parse().ok()?;
    cursor.expect(b':')?;
    let second: i64 = cursor.digits(2, 2)?.parse().ok()?;
    let mut nanos = 0;
    if cursor.take(|b| b == b'.').is_some() {
        let fraction = cursor.digits(0, 9)?;
        nanos = format!("{fraction:0<9}").parse().ok()?;
    }
    let end_of_day = hour == 24 && minute == 0 && second == 0 && nanos == 0;
    if (hour > 23 && !end_of_day) || minute > 59 || second > 59 {
        return None;
    }
    let offset = match cursor.next()? {
        b'Z' | b'z' => 0,
        sign @ (b'+' | b'-') => {
            let hours: i64 = cursor.digits(2, 2)?.parse().ok()?;
            cursor.expect(b':')?;
            let minutes: i64 = cursor.digits(2, 2)?.parse().ok()?;
            if minutes > 59 || hours * 60 + minutes > 18 * 60 {
                return None;
            }
            (hours * 3600 + minutes * 60) * if sign == b'+' { 1 } else { -1 }
        }
        _ => return None,
    };
    if !cursor.0.is_empty() {
        return None;
    }
    let seconds = days_from_civil(year, month, day) * SECONDS_PER_DAY + hour * 3600 + minute * 60 + second - offset;
    let instant = Instant { seconds, nanos };
    (Instant::MIN..=Instant::MAX).contains(&instant).then_some(instant)
}

struct Cursor<'a>(&'a [u8]);

impl<'a> Cursor<'a> {
    fn next(&mut self) -> Option<u8> {
        self.take(|_| true)
    }

    fn take(&mut self, accept: impl Fn(u8) -> bool) -> Option<u8> {
        let (first, rest) = self.0.split_first()?;
        accept(*first).then(|| {
            self.0 = rest;
            *first
        })
    }

    fn expect(&mut self, byte: u8) -> Option<()> {
        self.take(|b| b == byte).map(|_| ())
    }

    fn digits(&mut self, min: usize, max: usize) -> Option<&'a str> {
        let length = self.0.iter().take(max).take_while(|b| b.is_ascii_digit()).count();
        if length < min {
            return None;
        }
        let (digits, rest) = self.0.split_at(length);
        self.0 = rest;
        std::str::from_utf8(digits).ok()
    }
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Proleptic Gregorian conversion, <https://howardhinnant.github.io/date_algorithms.html>.
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let day_of_year = (153 * ((i64::from(month) + 9) % 12) + 2) / 5 + i64::from(day) - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days.rem_euclid(146_097);
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * shifted_month + 2) / 5 + 1) as u32;
    let month = if shifted_month < 10 { shifted_month + 3 } else { shifted_month - 9 } as u32;
    (year_of_era + era * 400 + i64::from(month <= 2), month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_round_trips_across_the_postgres_range() {
        for text in [
            "1970-01-01T00:00:00Z",
            "2026-09-22T00:00:00.120Z",
            "2024-02-29T23:59:59.000001Z",
            "2026-09-22T00:00:00.123456789Z",
            "0000-01-01T00:00:00Z",
            "-4713-11-24T00:00:00Z",
            "+294276-12-31T23:59:59.999999Z",
            "+1000000000-12-31T23:59:59.999999999Z",
        ] {
            assert_eq!(text.parse::<Instant>().unwrap().to_string(), text);
        }
        assert_eq!(Instant::MAX.to_string(), "+1000000000-12-31T23:59:59.999999999Z");
        assert_eq!(Instant::MIN.to_string(), "-1000000000-01-01T00:00:00Z");
    }

    #[test]
    fn parsing_accepts_offsets_and_rejects_malformed_text() {
        let utc: Instant = "2026-09-22T00:00:00Z".parse().unwrap();
        assert_eq!("2026-09-22T09:00:00+09:00".parse::<Instant>().unwrap(), utc);
        assert_eq!("2026-09-21T24:00:00Z".parse::<Instant>().unwrap(), utc);
        for text in [
            "",
            "2026-09-22",
            "2026-09-22T00:00:00",
            "2026-02-29T00:00:00Z",
            "2026-13-01T00:00:00Z",
            "10000-01-01T00:00:00Z",
            "+2026-01-01T00:00:00Z",
            "2026-09-22T25:00:00Z",
            "2026-09-22T00:00:00Zx",
        ] {
            assert!(text.parse::<Instant>().is_err(), "{text}");
        }
    }

    #[test]
    fn arithmetic_borrows_and_saturates() {
        let start = Instant::from_epoch_micros(-1);
        assert_eq!(start.epoch_micros(), -1);
        assert_eq!(start.saturating_add(Duration::from_micros(1)), Instant::from_epoch_seconds(0));
        assert_eq!(start.saturating_sub(Duration::from_millis(1)).epoch_micros(), -1001);
        assert_eq!(Instant::from_epoch_seconds(1).since(start), Duration::from_micros(1_000_001));
        assert_eq!(Instant::MAX.saturating_add(Duration::from_nanos(1)), Instant::MAX);
        assert_eq!(Instant::MIN.saturating_sub(Duration::from_nanos(1)), Instant::MIN);
    }
}

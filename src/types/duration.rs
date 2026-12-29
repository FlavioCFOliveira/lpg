//! Durations (TS-21 Durations, feature GV41; rmp #451).
//!
//! A duration joins four components that are never converted into each
//! other: months, days, seconds and nanoseconds. A month has no fixed
//! number of days and a day no fixed number of seconds, so `P1M` is not
//! `P30D` and `P1D` is not `PT24H`. This is Neo4j's duration, by the user
//! decision of 2026-12-22; GQL has only the two halves, `DURATION(YEAR TO
//! MONTH)` and `DURATION(DAY TO SECOND)`.
//!
//! The rules are those of openCypher's temporal proposal (openCypher @
//! `677cbaf`, `cip/2.testable/CIP2015-08-06-date-time.adoc`, Apache-2.0):
//! arithmetic by component, a fraction carried to the smaller units at
//! their average length, an order by average length, and no `<` between
//! durations. Neo4j 2026.09.0 was studied and its results recorded, no
//! code copied: `src/query/exec/neo4j_durations.tsv` holds the results
//! the tests compare with.

use std::fmt::Write as _;

use super::temporal::{billionths, clock};

/// The seconds of an average month: 365.2425 / 12 days.
const MONTH_SECONDS: i64 = 2_629_746;
/// The seconds of an average day.
const DAY_SECONDS: i64 = 86_400;
const SECOND_NANOS: i64 = 1_000_000_000;

/// A duration of months, days, seconds and nanoseconds (GV41), the
/// components of an ISO 8601 duration.
///
/// The components are independent: no number of days equals a month, and
/// no number of seconds a day. Two durations are equal when their
/// components are. Years are 12 months, weeks 7 days, hours 3 600 seconds
/// and minutes 60 seconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IsoDuration {
    months: i64,
    days: i64,
    seconds: i64,
    /// `0..1_000_000_000`, added to `seconds` whatever its sign.
    nanos: u32,
}

/// The components of a duration's text in their order: the designator,
/// whether it follows `T`, the index of the sum it adds to (months, days,
/// seconds), and its size in that sum's unit.
const UNITS: [(u8, bool, usize, i64); 7] = [
    (b'Y', false, 0, 12),
    (b'M', false, 0, 1),
    (b'W', false, 1, 7),
    (b'D', false, 1, 1),
    (b'H', true, 2, 3_600),
    (b'M', true, 2, 60),
    (b'S', true, 2, 1),
];

impl IsoDuration {
    /// The duration of `months`, `days`, `seconds` and `nanoseconds`,
    /// each of either sign. Whole seconds in the nanoseconds are added to
    /// the seconds; nothing else is converted.
    ///
    /// `None` when its average length, 2 629 746 s for a month and 86 400 s
    /// for a day, is outside the seconds an `i64` holds, or when one of the
    /// terms of that sum is.
    #[must_use]
    pub fn new(months: i64, days: i64, seconds: i64, nanoseconds: i64) -> Option<IsoDuration> {
        let carried = seconds.checked_add(nanoseconds.div_euclid(SECOND_NANOS))?;
        let dated = months
            .checked_mul(MONTH_SECONDS)?
            .checked_add(days.checked_mul(DAY_SECONDS)?)?;
        dated.checked_add(seconds)?;
        dated.checked_add(carried)?;
        Some(IsoDuration {
            months,
            days,
            seconds: carried,
            nanos: nanoseconds.rem_euclid(SECOND_NANOS) as u32,
        })
    }

    /// The stored duration of these components. It may pass the range of
    /// [`IsoDuration::new`]: format version 2 stored months up to
    /// `i64::MAX`. `None` for nanoseconds of a second or more.
    pub(crate) fn stored(months: i64, days: i64, seconds: i64, nanos: u32) -> Option<IsoDuration> {
        (nanos < SECOND_NANOS as u32).then_some(IsoDuration {
            months,
            days,
            seconds,
            nanos,
        })
    }

    /// The months, 12 of them for each year.
    #[must_use]
    pub fn months(&self) -> i64 {
        self.months
    }

    /// The days, 7 of them for each week.
    #[must_use]
    pub fn days(&self) -> i64 {
        self.days
    }

    /// The whole seconds, rounded down: `PT-0.5S` has -1 seconds and
    /// 500 000 000 nanoseconds.
    #[must_use]
    pub fn seconds(&self) -> i64 {
        self.seconds
    }

    /// The nanoseconds to add to the seconds, `0..1_000_000_000`.
    #[must_use]
    pub fn nanos(&self) -> u32 {
        self.nanos
    }

    /// The parts durations are ordered by (TS-21): the average length in
    /// seconds, then the nanoseconds, months, days and seconds.
    pub(crate) fn order_parts(&self) -> (i128, u32, i64, i64, i64) {
        let average = i128::from(self.months) * i128::from(MONTH_SECONDS)
            + i128::from(self.days) * i128::from(DAY_SECONDS)
            + i128::from(self.seconds);
        (average, self.nanos, self.months, self.days, self.seconds)
    }

    /// The duration of these components, whose whole seconds among the
    /// nanoseconds go to the seconds before the range is checked: only the
    /// result must fit, not the terms it is made of.
    fn carried(months: i64, days: i64, seconds: i128, nanos: i128) -> Option<IsoDuration> {
        let second = i128::from(SECOND_NANOS);
        IsoDuration::new(
            months,
            days,
            i64::try_from(seconds + nanos.div_euclid(second)).ok()?,
            nanos.rem_euclid(second) as i64,
        )
    }

    /// The sum by component, exact, `None` out of range.
    pub(crate) fn checked_add(self, o: IsoDuration) -> Option<IsoDuration> {
        IsoDuration::carried(
            self.months.checked_add(o.months)?,
            self.days.checked_add(o.days)?,
            i128::from(self.seconds) + i128::from(o.seconds),
            i128::from(self.nanos) + i128::from(o.nanos),
        )
    }

    /// The difference by component, exact, `None` out of range.
    pub(crate) fn checked_sub(self, o: IsoDuration) -> Option<IsoDuration> {
        IsoDuration::carried(
            self.months.checked_sub(o.months)?,
            self.days.checked_sub(o.days)?,
            i128::from(self.seconds) - i128::from(o.seconds),
            i128::from(self.nanos) - i128::from(o.nanos),
        )
    }

    /// The product by component, exact, `None` out of range.
    pub(crate) fn checked_mul(self, k: i64) -> Option<IsoDuration> {
        let factor = i128::from(k);
        IsoDuration::carried(
            self.months.checked_mul(k)?,
            self.days.checked_mul(k)?,
            i128::from(self.seconds) * factor,
            i128::from(self.nanos) * factor,
        )
    }

    /// The duration with every component negated, `None` out of range.
    pub(crate) fn checked_neg(self) -> Option<IsoDuration> {
        self.checked_mul(-1)
    }

    /// The duration, negated if its average length is below zero; `None`
    /// out of range.
    pub(crate) fn checked_abs(self) -> Option<IsoDuration> {
        if self.order_parts().0 < 0 {
            self.checked_neg()
        } else {
            Some(self)
        }
    }

    /// The components as floats: months, days, seconds, nanoseconds.
    pub(crate) fn as_floats(&self) -> [f64; 4] {
        [
            self.months as f64,
            self.days as f64,
            self.seconds as f64,
            f64::from(self.nanos),
        ]
    }

    /// The duration of these months, days, seconds and nanoseconds. The
    /// fraction of a month goes to the days, that of a day to the seconds
    /// and that of a second to the nanoseconds, each unit at its average
    /// length; every component is then truncated toward zero.
    ///
    /// `None` out of range and for a component that is not a number: the
    /// caller raises 22015 where Neo4j returns zero.
    pub(crate) fn from_floats(parts: [f64; 4]) -> Option<IsoDuration> {
        IsoDuration::from_signed_floats(parts, 1)
    }

    /// [`IsoDuration::from_floats`], each component multiplied by `sign`
    /// after it is truncated.
    fn from_signed_floats(parts: [f64; 4], sign: i64) -> Option<IsoDuration> {
        const NANOS: f64 = SECOND_NANOS as f64;
        const DAY_NANOS: f64 = DAY_SECONDS as f64 * NANOS;
        const MONTH_NANOS: f64 = MONTH_SECONDS as f64 * NANOS;
        let [months, mut days, mut seconds, mut nanos] = parts;
        // Every step of the arithmetic is rounded, so the order of the
        // operations is part of the result.
        let m = truncated(months)?;
        days += MONTH_NANOS * (months - m as f64) / DAY_NANOS;
        let d = truncated(days)?;
        seconds += DAY_NANOS * (days - d as f64) / NANOS;
        let s = truncated(seconds)?;
        nanos += NANOS * (seconds - s as f64);
        let n = truncated(nanos)?;
        IsoDuration::new(
            m.checked_mul(sign)?,
            d.checked_mul(sign)?,
            s.checked_mul(sign)?,
            n.checked_mul(sign)?,
        )
    }

    /// The average of durations whose components average `mean`:
    /// [`IsoDuration::from_floats`], then 86 400 seconds or more carried
    /// to the days. This is the one place where seconds become days, and
    /// only positive ones do, as in Neo4j.
    pub(crate) fn from_mean(mean: [f64; 4]) -> Option<IsoDuration> {
        let d = IsoDuration::from_floats(mean)?;
        if d.seconds < DAY_SECONDS {
            return Some(d);
        }
        IsoDuration::new(
            d.months,
            d.days.checked_add(d.seconds / DAY_SECONDS)?,
            d.seconds % DAY_SECONDS,
            i64::from(d.nanos),
        )
    }

    /// The component `name`, in lower case (TS-21 Temporal components):
    /// `None` for an unknown name, `Some(None)` for a value outside `i64`.
    pub(crate) fn component(&self, name: &str) -> Option<Option<i64>> {
        let (m, d, s) = (self.months, self.days, self.seconds);
        let n = i64::from(self.nanos);
        // `per_second` units of a second in the seconds and nanoseconds.
        let total = |per_second: i64| {
            i64::try_from(
                i128::from(s) * i128::from(per_second)
                    + i128::from(n / (SECOND_NANOS / per_second)),
            )
            .ok()
        };
        Some(match name {
            "years" => Some(m / 12),
            "quarters" => Some(m / 3),
            "months" => Some(m),
            "weeks" => Some(d / 7),
            "days" => Some(d),
            "hours" => Some(s / 3_600),
            "minutes" => Some(s / 60),
            "seconds" => Some(s),
            "milliseconds" => total(1_000),
            "microseconds" => total(1_000_000),
            "nanoseconds" => total(SECOND_NANOS),
            "quartersofyear" => Some(m / 3 % 4),
            "monthsofquarter" => Some(m % 3),
            "monthsofyear" => Some(m % 12),
            "daysofweek" => Some(d % 7),
            "minutesofhour" => Some(s / 60 % 60),
            "secondsofminute" => Some(s % 60),
            "millisecondsofsecond" => Some(n / 1_000_000),
            "microsecondsofsecond" => Some(n / 1_000),
            "nanosecondsofsecond" => Some(n),
            _ => return None,
        })
    }

    /// The lexical form (TS-21): `P`, then the components that are not
    /// zero, `<n>Y<n>M<n>D` and after `T` `<n>H<n>M<n>S`, each with its own
    /// sign; `PT0S` for zero.
    pub(crate) fn text(&self) -> String {
        let mut out = String::from("P");
        // Writing to a string cannot fail.
        for (n, unit) in [
            (self.months / 12, 'Y'),
            (self.months % 12, 'M'),
            (self.days, 'D'),
        ] {
            if n != 0 {
                let _ = write!(out, "{n}{unit}");
            }
        }
        let time = i128::from(self.seconds) * i128::from(SECOND_NANOS) + i128::from(self.nanos);
        if time != 0 {
            out.push('T');
            let sign = if time < 0 { "-" } else { "" };
            let time = time.unsigned_abs();
            let (secs, nanos) = (time / 1_000_000_000, time % 1_000_000_000);
            for (n, unit) in [(secs / 3_600, 'H'), (secs / 60 % 60, 'M')] {
                if n != 0 {
                    let _ = write!(out, "{sign}{n}{unit}");
                }
            }
            if secs % 60 != 0 || nanos != 0 {
                let _ = write!(out, "{sign}{}", secs % 60);
                if nanos != 0 {
                    let frac = format!("{nanos:09}");
                    let _ = write!(out, ".{}", frac.trim_end_matches('0'));
                }
                out.push('S');
            }
        }
        if out.len() == 1 {
            out.push_str("T0S");
        }
        out
    }

    /// A duration from its ISO 8601 text (TS-21): an optional sign, `P`,
    /// then one of
    ///
    /// - at least one of `<n>Y<n>M<n>W<n>D` and, after `T`,
    ///   `<n>H<n>M<n>S`, in this order. Each `<n>` is digits with an
    ///   optional sign of its own. The last one may have a fraction after
    ///   `.` or `,`, of 1 to 9 digits for seconds, which are read exactly;
    ///   that of another unit goes to the smaller ones as
    ///   [`IsoDuration::from_floats`] says;
    /// - a date and a time, `YYYY-MM-DD` or `YYYYMMDD`, then optionally `T`
    ///   and `hh`, `hh:mm`, `hhmm`, `hh:mm:ss[.f]` or `hhmmss[.f]`, with at
    ///   most 12 months, 31 days, 24 hours, 60 minutes and 60 seconds.
    ///
    /// `None` for any other text and for a duration out of range.
    pub(crate) fn parse(text: &str) -> Option<IsoDuration> {
        let sign = if text.starts_with('-') { -1 } else { 1 };
        let body = text
            .strip_prefix(['-', '+'])
            .unwrap_or(text)
            .strip_prefix(['P', 'p'])?;
        IsoDuration::parse_units(body, sign).or_else(|| IsoDuration::parse_date(body, sign))
    }

    /// The first form of [`IsoDuration::parse`].
    fn parse_units(mut rest: &str, sign: i64) -> Option<IsoDuration> {
        let mut sums = [0i64; 3];
        let mut nanos = 0i64;
        // The fraction of a unit other than the second, and its sum.
        let mut fraction: Option<(usize, f64)> = None;
        let (mut time, mut next) = (false, 0);
        if rest.is_empty() {
            return None;
        }
        while !rest.is_empty() {
            if let Some(r) = rest.strip_prefix(['T', 't']).filter(|_| !time) {
                // A component follows `T`: an empty `r` has no digits.
                (rest, time) = (r, true);
            }
            if fraction.is_some() {
                return None;
            }
            let signed = usize::from(rest.starts_with(['-', '+']));
            let digits = |s: &str| s.bytes().take_while(u8::is_ascii_digit).count();
            let whole = signed + digits(&rest[signed..]);
            if whole == signed {
                return None;
            }
            let mut end = whole;
            if rest[whole..].starts_with(['.', ',']) {
                let n = digits(&rest[whole + 1..]);
                if n == 0 {
                    return None;
                }
                end += 1 + n;
            }
            let unit = rest.as_bytes().get(end)?.to_ascii_uppercase();
            let i = next
                + UNITS[next..]
                    .iter()
                    .position(|(u, t, ..)| (*u, *t) == (unit, time))?;
            let (.., sum, size) = UNITS[i];
            if end == whole || unit == b'S' {
                let n: i64 = rest[..whole].parse().ok()?;
                sums[sum] = sums[sum].checked_add(n.checked_mul(size)?)?;
                if end > whole {
                    let n = i64::from(billionths(&rest[whole + 1..end])?);
                    nanos = if rest.starts_with('-') { -n } else { n };
                }
            } else {
                let n: f64 = rest[..end].replace(',', ".").parse().ok()?;
                fraction = Some((sum, n * size as f64));
            }
            next = i + 1;
            // The designator is one ASCII letter.
            rest = &rest[end + 1..];
        }
        if let Some((sum, part)) = fraction {
            // A fraction ends the text, so there are no nanoseconds.
            let mut parts = [sums[0] as f64, sums[1] as f64, sums[2] as f64, 0.0];
            parts[sum] += part;
            return IsoDuration::from_signed_floats(parts, sign);
        }
        IsoDuration::new(
            sums[0].checked_mul(sign)?,
            sums[1].checked_mul(sign)?,
            sums[2].checked_mul(sign)?,
            nanos * sign,
        )
    }

    /// The second form of [`IsoDuration::parse`].
    fn parse_date(body: &str, sign: i64) -> Option<IsoDuration> {
        let (date, time) = match body.split_once(['T', 't']) {
            Some((d, t)) => (d, Some(t)),
            None => (body, None),
        };
        let digits = match date.as_bytes() {
            [y @ .., b'-', a, b, b'-', c, d] if y.len() == 4 => [y, &[*a, *b, *c, *d][..]].concat(),
            all if all.len() == 8 => all.to_vec(),
            _ => return None,
        };
        if !digits.iter().all(u8::is_ascii_digit) {
            return None;
        }
        let number = |b: &[u8]| b.iter().fold(0, |n, d| n * 10 + i64::from(d - b'0'));
        let (year, month, day) = (
            number(&digits[..4]),
            number(&digits[4..6]),
            number(&digits[6..]),
        );
        let (mut h, mut m, mut s, mut nanos) = (0, 0, 0, 0);
        if let Some(t) = time {
            let (whole, frac) = match t.split_once(['.', ',']) {
                Some((w, f)) => (w, Some(billionths(f)?)),
                None => (t, None),
            };
            let (hours, minutes, seconds) = clock(whole)?;
            if frac.is_some() && seconds.is_none() {
                return None;
            }
            h = i64::from(hours);
            m = i64::from(minutes.unwrap_or(0));
            s = i64::from(seconds.unwrap_or(0));
            nanos = i64::from(frac.unwrap_or(0));
        }
        if month > 12 || day > 31 || h > 24 || m > 60 || s > 60 {
            return None;
        }
        IsoDuration::new(
            sign * (year * 12 + month),
            sign * day,
            sign * (h * 3_600 + m * 60 + s),
            sign * nanos,
        )
    }
}

/// `x` truncated toward zero; `None` for NaN and outside `i64`. 2^63 is
/// read as `i64::MAX`, the integer it stands for once rounded to a float.
fn truncated(x: f64) -> Option<i64> {
    const TWO_63: f64 = 9_223_372_036_854_775_808.0;
    (-TWO_63..=TWO_63).contains(&x).then_some(x as i64)
}

pub(crate) mod interval;
#[cfg(test)]
pub(crate) mod tests;

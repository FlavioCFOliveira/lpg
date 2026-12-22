//! Temporal values (TS-21, FR-TYPE-001, FR-TYPE-006, FR-TYPE-007): zones,
//! the system clock and lexical forms.
//!
//! - **Zones** come from the operating system's IANA database through
//!   `jiff` (`/usr/share/zoneinfo`, or `TZDIR`; feature `tzdb-zoneinfo`,
//!   no bundled data): [`zone`]. New sessions use UTC (TS-21; ID048).
//! - **Precision** is nanoseconds and there are no leap seconds, as in
//!   `jiff` (IL024, IA026; user decision 2026-10-07).
//! - **The current time** is read from the system clock: [`now`]
//!   (`jiff::Timestamp::now`, which reads `SystemTime`).
//! - **Zone names in the order.** Zoned date-times with the same instant and
//!   offset are ordered by normalised zone name ([`normalize_zone`]).
//!   TS-21 names Neo4j's `TimeZones.map`, which maps the old names of
//!   renamed zones to their new names from a data file shipped with Neo4j
//!   (R-NEO `storable/TimeZones.java`, resource `TZIDS`). That file is GPL
//!   and is not copied: the same normalisation comes from the IANA link
//!   lines, the database's own record of renamed and merged zones, fixed in
//!   the crate for the format version ([`super::zone_links`]). It is not
//!   read from the host: Debian's `tzdata.zi` (2026c) is built with
//!   `backzone`, where `Europe/Oslo` is a zone, while IANA's default build
//!   links it to `Europe/Berlin`, so a host table would make index keys
//!   depend on the host. `jiff` offers no link resolution: `iana_name`
//!   only canonicalises case (`jiff` 0.2.38 `src/tz/timezone.rs:652-666`).
//! - **Stored zones.** A stored named zone keeps its name and its offset
//!   ([`ZonedDateTime::stored`]): the value reads back the same on a host
//!   that lacks the zone or whose rules give another offset.
//! - **Lexical forms** (TS-21): ISO 8601 text; a named zone in brackets
//!   after the offset (RFC 9557, `jiff`'s format); durations as ISO 8601
//!   durations (`P1Y2M`, `P3DT4H5M6.5S`), negative ones with a leading
//!   minus sign (ISO 8601-2). The readers are written here: jiff's skip the
//!   offset and the zone of a text read as a local value, read second 60 as
//!   59, and accept durations that are not ISO 8601 (rmp #436).

use std::fmt::Write as _;

use jiff::civil::{Date, DateTime, Time};
use jiff::tz::{AmbiguousOffset, Offset, TimeZone};
use jiff::{Timestamp, Unit};

use super::{DayToSecond, Value, ZonedDateTime, ZonedTime};

/// The zone named `name` from the operating system's IANA database
/// (FR-TYPE-007), or `None` if it has no such zone.
pub(crate) fn zone(name: &str) -> Option<TimeZone> {
    TimeZone::get(name).ok()
}

/// The current instant from the system clock (FR-TYPE-006).
pub(crate) fn now() -> Timestamp {
    Timestamp::now()
}

/// The canonical name of zone `name`: the target of its IANA link in the
/// format's fixed table ([`super::zone_links::LINKS`]), or `name` itself.
pub(crate) fn normalize_zone(name: &str) -> &str {
    let links = super::zone_links::LINKS;
    match links.binary_search_by(|(alias, _)| alias.as_bytes().cmp(name.as_bytes())) {
        Ok(i) => links[i].1,
        Err(_) => name,
    }
}

/// The lexical form of a temporal value (TS-21), `None` for any other.
pub(crate) fn format(v: &Value) -> Option<String> {
    Some(match v {
        Value::Date(d) => d.to_string(),
        Value::LocalTime(t) => t.to_string(),
        Value::LocalDateTime(dt) => dt.to_string(),
        Value::ZonedTime(z) => format!("{}{}", z.time, offset_text(z.offset)),
        Value::ZonedDateTime(z) => match z.zone_name() {
            Some(name) if z.kept.is_some() => format!(
                "{}{}[{name}]",
                z.zoned.datetime(),
                offset_text(z.zoned.offset().seconds())
            ),
            Some(_) => z.zoned.to_string(),
            None => format!(
                "{}{}",
                z.zoned.datetime(),
                offset_text(z.zoned.offset().seconds())
            ),
        },
        Value::YearToMonth(m) => {
            let sign = if *m < 0 { "-" } else { "" };
            let m = m.unsigned_abs();
            format!("{sign}P{}Y{}M", m / 12, m % 12)
        }
        Value::DayToSecond(d) => {
            let total = i128::from(d.seconds) * 1_000_000_000 + i128::from(d.nanos);
            let sign = if total < 0 { "-" } else { "" };
            let total = total.unsigned_abs();
            let (secs, nanos) = (total / 1_000_000_000, total % 1_000_000_000);
            let (days, rest) = (secs / 86_400, secs % 86_400);
            let (h, m, s) = (rest / 3600, rest % 3600 / 60, rest % 60);
            let mut out = format!("{sign}P{days}DT{h}H{m}M{s}");
            if nanos != 0 {
                let frac = format!("{nanos:09}");
                let _ = write!(out, ".{}", frac.trim_end_matches('0'));
            }
            out.push('S');
            out
        }
        _ => return None,
    })
}

/// `+hh:mm` or `+hh:mm:ss` for an offset of `seconds`.
fn offset_text(seconds: i32) -> String {
    let sign = if seconds < 0 { '-' } else { '+' };
    let s = seconds.unsigned_abs();
    let (h, m, sec) = (s / 3600, s % 3600 / 60, s % 60);
    if sec == 0 {
        format!("{sign}{h:02}:{m:02}")
    } else {
        format!("{sign}{h:02}:{m:02}:{sec:02}")
    }
}

/// Two ASCII digits as a number.
fn two(b: &[u8]) -> Option<i8> {
    match b {
        [a @ b'0'..=b'9', b @ b'0'..=b'9'] => Some((a - b'0') as i8 * 10 + (b - b'0') as i8),
        _ => None,
    }
}

/// The hours, minutes and seconds of `hh`, `hh:mm`, `hh:mm:ss`, `hhmm` or
/// `hhmmss`, each of two digits, the omitted ones `None`. The ranges are
/// the caller's.
fn clock(text: &str) -> Option<(i8, Option<i8>, Option<i8>)> {
    Some(match text.as_bytes() {
        h @ [_, _] => (two(h)?, None, None),
        [h @ .., b':', a, b] if h.len() == 2 => (two(h)?, Some(two(&[*a, *b])?), None),
        [h @ .., b':', a, b, b':', c, d] if h.len() == 2 => {
            (two(h)?, Some(two(&[*a, *b])?), Some(two(&[*c, *d])?))
        }
        [h @ .., a, b] if h.len() == 2 => (two(h)?, Some(two(&[*a, *b])?), None),
        [h @ .., a, b, c, d] if h.len() == 2 => {
            (two(h)?, Some(two(&[*a, *b])?), Some(two(&[*c, *d])?))
        }
        _ => return None,
    })
}

/// The billionths in the 1 to 9 digits `text` after a decimal mark.
fn billionths(text: &str) -> Option<i32> {
    if !(1..=9).contains(&text.len()) || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    format!("{text:0<9}").parse().ok()
}

/// An offset from UTC: `Z`, `±hh`, `±hh:mm`, `±hhmm`, `±hh:mm:ss` or
/// `±hhmmss` (TS-21). The hours are at most 25 and the minutes and seconds
/// at most 59, as in jiff (0.2.38 `src/fmt/offset.rs:591-623`; jiff-core
/// 0.1.1 `src/bounds.rs:277-281`), so the offset is within ±93 599 s, the
/// range the record decoder accepts.
pub(crate) fn parse_offset(text: &str) -> Option<Offset> {
    let sign = match text.as_bytes().first()? {
        b'Z' | b'z' if text.len() == 1 => return Some(Offset::UTC),
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let (h, m, s) = clock(&text[1..])?;
    let (h, m, s) = (
        i32::from(h),
        i32::from(m.unwrap_or(0)),
        i32::from(s.unwrap_or(0)),
    );
    if h > 25 || m > 59 || s > 59 {
        return None;
    }
    Offset::from_seconds(sign * (h * 3600 + m * 60 + s)).ok()
}

/// A local time and the text after it, which can only be an offset: the
/// forms of [`clock`], the seconds with a fraction of 1 to 9 digits after
/// `.` or `,`. There is no leap second and no hour 24 (IL024).
fn split_time(text: &str) -> Option<(Time, &str)> {
    let end = text.find(['+', '-', 'Z', 'z']).unwrap_or(text.len());
    let (text, offset) = text.split_at(end);
    let (whole, nanos) = match text.split_once(['.', ',']) {
        Some((w, f)) => (w, Some(billionths(f)?)),
        None => (text, None),
    };
    let (h, m, s) = clock(whole)?;
    if nanos.is_some() && s.is_none() {
        return None;
    }
    let t = Time::new(h, m.unwrap_or(0), s.unwrap_or(0), nanos.unwrap_or(0));
    Some((t.ok()?, offset))
}

/// A date from its ISO 8601 text (TS-21): a calendar date (`2015-07-21`,
/// `20150721`, or with the year as a sign and six digits,
/// `-000044-03-15`), a week date (`2015-W30-2`, `2015W302`), an ordinal
/// date (`2015-202`, `2015202`), or a calendar or week date of reduced
/// precision (`2015-07`, `201507`, `2015-W30`, `2015W30`, `2015`), whose
/// omitted components take their lowest value. These are the ISO 8601
/// forms of Neo4j's date strings (Cypher Manual, "Temporal values",
/// "Specifying dates"; openCypher TCK `Temporal2.feature` [1]); Neo4j's
/// quarter dates are not ISO 8601 and are not accepted.
fn parse_date(text: &str) -> Option<Date> {
    let num = |s: &str| -> Option<i16> {
        if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) {
            s.parse().ok()
        } else {
            None
        }
    };
    let signed = text.strip_prefix(['+', '-']);
    let (digits, width) = signed.map_or((text, 4), |t| (t, 6));
    // `get` is `None` inside a multi-byte character (found by the binder
    // fuzz target).
    let mut year = num(digits.get(..width)?)?;
    if text.starts_with('-') {
        if year == 0 {
            return None;
        }
        year = -year;
    }
    let rest = &digits[width..];
    let extended = rest.strip_prefix('-');
    let body = extended.unwrap_or(rest);
    // `MM-DD` or `MMDD`.
    let month_day = match (body.as_bytes(), extended.is_some()) {
        ([a, b, b'-', c, d], true) | ([a, b, c, d], false) if *a != b'W' => {
            Some((two(&[*a, *b])?, two(&[*c, *d])?))
        }
        _ => None,
    };
    if let Some((m, d)) = month_day {
        return Date::new(year, m, d).ok();
    }
    if signed.is_some() {
        return None;
    }
    if let Some(w) = body.strip_prefix('W') {
        // Week date: `Www` then an optional day, `-D` (extended) or `D`.
        let week = two(w.get(..2)?.as_bytes())?;
        let day = match (&w.as_bytes()[2..], extended.is_some()) {
            ([], _) => 1,
            ([b'-', d @ b'1'..=b'7'], true) | ([d @ b'1'..=b'7'], false) => (d - b'0') as i8,
            _ => return None,
        };
        let weekday = jiff::civil::Weekday::from_monday_one_offset(day).ok()?;
        return jiff::civil::ISOWeekDate::new(year, week, weekday)
            .ok()
            .map(jiff::civil::ISOWeekDate::date);
    }
    match body.len() {
        0 if extended.is_none() => Date::new(year, 1, 1).ok(),
        // `YYYY-MM` or `YYYYMM`.
        2 => Date::new(year, two(body.as_bytes())?, 1).ok(),
        // `YYYY-DDD` or `YYYYDDD`.
        3 => Date::new(year, 1, 1)
            .ok()?
            .with()
            .day_of_year(num(body)?)
            .build()
            .ok(),
        _ => None,
    }
}

/// The time that `text` states: a local time, or with an offset a zoned
/// time, after an optional `T` (TS-21). `None` for any other text.
///
/// Every reader of a time takes this value and checks its kind, so no
/// reader can keep the local time and drop an offset (rmp #436).
pub(crate) fn parse_time(text: &str) -> Option<Value> {
    let (time, offset) = split_time(text.strip_prefix(['T', 't']).unwrap_or(text))?;
    Some(if offset.is_empty() {
        Value::LocalTime(time)
    } else {
        Value::ZonedTime(ZonedTime {
            time,
            offset: parse_offset(offset)?.seconds(),
        })
    })
}

/// The date-time that `text` states (TS-21): a date in any form of
/// [`parse_date`], then `T` or a space and a time (midnight if there is
/// none), then an offset, a zone name in brackets, or both; a local
/// date-time without them, else a zoned one. `None` for any other text,
/// among them an unknown zone, an offset that the zone does not have at
/// that local time, as in Neo4j (`DateTimeValue.java:580`, studied only),
/// and an instant outside jiff's range.
///
/// `Z` before a zone name gives the instant in UTC and no local offset
/// (RFC 9557, section 2.2), so the value is that instant in the zone. A
/// local time that the zone skips or repeats, without an offset, is read
/// as jiff's "compatible" rule and RFC 5545 read it: a skipped one with
/// the offset before the change, a repeated one as the earlier.
pub(crate) fn parse_datetime(text: &str) -> Option<Value> {
    let (body, tz) = match text.strip_suffix(']') {
        Some(t) => {
            let (body, name) = t.split_once('[')?;
            let tz = zone(name)?;
            tz.iana_name()?;
            (body, Some(tz))
        }
        None => (text, None),
    };
    let (date, time, offset) = match body.split_once(['T', 't', ' ']) {
        Some((d, t)) => {
            let (time, offset) = split_time(t)?;
            (d, time, offset)
        }
        None => (body, Time::midnight(), ""),
    };
    let dt = parse_date(date)?.to_datetime(time);
    let given = if offset.is_empty() {
        None
    } else {
        Some(parse_offset(offset)?)
    };
    let z = match (tz, given) {
        (None, None) => return Some(Value::LocalDateTime(dt)),
        (None, Some(o)) => ZonedDateTime::with_offset(o.to_timestamp(dt).ok()?, o),
        (Some(tz), None) => ZonedDateTime::new(tz.to_ambiguous_zoned(dt).compatible().ok()?),
        (Some(tz), Some(o)) if offset.eq_ignore_ascii_case("z") => {
            ZonedDateTime::new(o.to_timestamp(dt).ok()?.to_zoned(tz))
        }
        (Some(tz), Some(o)) => {
            let o = zone_offset(&tz, dt, o)?;
            ZonedDateTime::new(o.to_timestamp(dt).ok()?.to_zoned(tz))
        }
    };
    Some(Value::ZonedDateTime(Box::new(z)))
}

/// The offset of `tz` at local time `dt` that `given` names: the same, or,
/// for one with seconds, the same rounded to the minute, as jiff writes it
/// (0.2.38 `src/fmt/temporal/printer.rs:774-788`; [`format`]).
fn zone_offset(tz: &TimeZone, dt: DateTime, given: Offset) -> Option<Offset> {
    let offsets = match tz.to_ambiguous_timestamp(dt).offset() {
        AmbiguousOffset::Unambiguous { offset } => [offset, offset],
        AmbiguousOffset::Fold { before, after } => [before, after],
        // No clock of the zone shows this time.
        AmbiguousOffset::Gap { .. } => return None,
    };
    let rounded = |o: &&Offset| o.round(Unit::Minute).is_ok_and(|r| r == given);
    offsets
        .iter()
        .find(|o| **o == given)
        .or_else(|| offsets.iter().find(rounded))
        .copied()
}

/// The components of a duration in their order: the designator, whether it
/// follows `T`, and its size, in months for the first two and in seconds
/// for the others.
const COMPONENTS: [(u8, bool, i128); 7] = [
    (b'Y', false, 12),
    (b'M', false, 1),
    (b'W', false, 7 * 86_400),
    (b'D', false, 86_400),
    (b'H', true, 3_600),
    (b'M', true, 60),
    (b'S', true, 1),
];

/// A duration from its ISO 8601 text (TS-21): an optional sign, `P`, then
/// at least one of `<n>Y<n>M<n>W<n>D` and, after `T`, `<n>H<n>M<n>S`, in
/// this order. Each `<n>` is digits, with an optional `-` that applies to
/// that component alone (ISO/IEC 39075, `<iso8601 sint>`); the last one,
/// if it is of hours, minutes or seconds, may have a fraction of 1 to 9
/// digits after `.` or `,`, which has the sign of its component.
///
/// Years and months give a `DURATION(YEAR TO MONTH)`, the others a
/// `DURATION(DAY TO SECOND)`. A text with both kinds is `None`, unless one
/// of them is zero; so is one past the range of its type.
pub(crate) fn parse_duration(text: &str) -> Option<Value> {
    let unsigned = text.strip_prefix(['-', '+']).unwrap_or(text);
    let mut rest = unsigned.strip_prefix(['P', 'p'])?;
    let (mut months, mut nanos) = (None::<i128>, None::<i128>);
    let (mut time, mut next, mut last) = (false, 0, false);
    loop {
        if let Some(r) = rest.strip_prefix(['T', 't']).filter(|_| !time) {
            // `T` is followed by a component: `rest` cannot be empty.
            (rest, time) = (r, true);
        } else if rest.is_empty() {
            break;
        }
        let (minus, r) = rest.strip_prefix('-').map_or((false, rest), |r| (true, r));
        let n = r.bytes().take_while(u8::is_ascii_digit).count();
        // No digits is not a number, so an empty `r` ends here too.
        let mut whole: i128 = r[..n].parse().ok()?;
        let mut r = &r[n..];
        let mut part = 0;
        if let Some(f) = r.strip_prefix(['.', ',']) {
            let n = f.bytes().take_while(u8::is_ascii_digit).count();
            part = i128::from(billionths(&f[..n])?);
            r = &f[n..];
            last = true;
        }
        let unit = r.as_bytes().first()?.to_ascii_uppercase();
        let i = next
            + COMPONENTS[next..]
                .iter()
                .position(|(u, t, _)| (*u, *t) == (unit, time))?;
        // The designator is one ASCII letter.
        rest = &r[1..];
        next = i + 1;
        if last && (!time || !rest.is_empty()) {
            return None;
        }
        let size = COMPONENTS[i].2;
        let sum = if i < 2 {
            &mut months
        } else {
            whole = whole.checked_mul(1_000_000_000)?.checked_add(part)?;
            &mut nanos
        };
        let amount = whole.checked_mul(if minus { -size } else { size })?;
        *sum = Some(sum.unwrap_or(0).checked_add(amount)?);
    }
    let sign = if text.starts_with('-') { -1 } else { 1 };
    match (months, nanos) {
        (None, None) => None,
        (Some(m), None | Some(0)) if m != 0 || nanos.is_none() => {
            i64::try_from(sign * m).ok().map(Value::YearToMonth)
        }
        (None | Some(0), Some(n)) => {
            let n = sign * n;
            let seconds = i64::try_from(n.div_euclid(1_000_000_000)).ok()?;
            let d = DayToSecond::new(seconds, n.rem_euclid(1_000_000_000) as i64)?;
            Some(Value::DayToSecond(d))
        }
        _ => None,
    }
}

/// Parses the lexical form of a value of the same kind as `like` (TS-21).
/// `None` if `text` is not one, or states a value of another kind: a text
/// with an offset is not a local value (rmp #436).
pub(crate) fn parse(like: &Value, text: &str) -> Option<Value> {
    let v = match like {
        Value::Date(_) => Value::Date(parse_date(text)?),
        Value::LocalTime(_) | Value::ZonedTime(_) => parse_time(text)?,
        Value::LocalDateTime(_) | Value::ZonedDateTime(_) => parse_datetime(text)?,
        Value::YearToMonth(_) | Value::DayToSecond(_) => parse_duration(text)?,
        _ => return None,
    };
    (std::mem::discriminant(&v) == std::mem::discriminant(like)).then_some(v)
}

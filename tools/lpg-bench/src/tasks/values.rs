//! Property values of every type lpg stores, for `UpdateProps` (TS-30
//! Tasks: Ingestion; rmp #207).
//!
//! The property value types are those lpg's `SET` accepts (lpg
//! `src/query/exec/write.rs` `property_value`, IV011): boolean, INT64,
//! FLOAT64, string, byte string, date, local time, local date-time, zoned
//! time, zoned date-time, `DURATION(YEAR TO MONTH)`, `DURATION(DAY TO
//! SECOND)`, point, and a list whose items are all of one of these types.
//! Each value is drawn from a 64-bit hash, so that the same hash gives the
//! same value in every process (TS-30 Seeds); values are passed to lpg as
//! typed parameters, never as text, so no parse runs inside the measured
//! interval. The three types whose fields are private to lpg are built
//! through `lpg::bench::values`.

use std::sync::Arc;

use lpg::Value;

use crate::seeds::fmix64;

/// A scalar property value type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scalar {
    /// BOOLEAN.
    Bool,
    /// INT64, `0..2^63`.
    Int,
    /// FLOAT64 in `[0, 1)`.
    Float,
    /// A 17-character string.
    String,
    /// An 8-byte byte string.
    Bytes,
    /// A date from 1970-01-01 to 2069.
    Date,
    /// A local time.
    LocalTime,
    /// A local date-time.
    LocalDateTime,
    /// A zoned time, offset a multiple of 30 minutes within ±14 h.
    ZonedTime,
    /// An offset-only zoned date-time, offset within ±14 h.
    ZonedDateTime,
    /// A duration of 0 to 1 199 months.
    YearToMonth,
    /// A duration of seconds, up to 100 days of them.
    DayToSecond,
    /// A cartesian 2D point with coordinates in `[0, 1)`.
    Point,
}

/// A property value type: a scalar, or a list of `len` scalars.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PropType {
    /// One scalar.
    Scalar(Scalar),
    /// A list of `len` items of one scalar type.
    List(Scalar, usize),
}

const NAMES: &[(&str, Scalar)] = &[
    ("bool", Scalar::Bool),
    ("int", Scalar::Int),
    ("float", Scalar::Float),
    ("string", Scalar::String),
    ("bytes", Scalar::Bytes),
    ("date", Scalar::Date),
    ("local_time", Scalar::LocalTime),
    ("local_datetime", Scalar::LocalDateTime),
    ("zoned_time", Scalar::ZonedTime),
    ("zoned_datetime", Scalar::ZonedDateTime),
    ("year_to_month", Scalar::YearToMonth),
    ("day_to_second", Scalar::DayToSecond),
    ("point", Scalar::Point),
];

impl PropType {
    /// The type named `name`: a scalar name (`int`, `float`, `bool`,
    /// `string`, `bytes`, `date`, `local_time`, `local_datetime`,
    /// `zoned_time`, `zoned_datetime`, `year_to_month`, `day_to_second`,
    /// `point`) or `list_<scalar>`, a list of `len` items.
    ///
    /// # Errors
    ///
    /// An unknown name, or a list of length 0.
    pub fn parse(name: &str, len: usize) -> Result<PropType, String> {
        let (base, list) = match name.strip_prefix("list_") {
            Some(b) => (b, true),
            None => (name, false),
        };
        let s = NAMES
            .iter()
            .find(|(n, _)| *n == base)
            .map(|(_, s)| *s)
            .ok_or_else(|| {
                format!(
                    "type {name:?} is not a property value type; types: {} and list_<type>",
                    NAMES.iter().map(|(n, _)| *n).collect::<Vec<_>>().join(", ")
                )
            })?;
        if list {
            if len == 0 {
                return Err("len must be at least 1".to_owned());
            }
            Ok(PropType::List(s, len))
        } else {
            Ok(PropType::Scalar(s))
        }
    }

    /// The value of this type for hash `h`.
    ///
    /// # Errors
    ///
    /// A value outside lpg's or `jiff`'s range (not expected for the
    /// ranges above; reported, never replaced).
    pub fn value(self, h: u64) -> Result<Value, String> {
        match self {
            PropType::Scalar(s) => scalar(s, h),
            PropType::List(s, n) => {
                let items = (0..n as u64)
                    .map(|i| scalar(s, fmix64(h ^ i.wrapping_mul(0x9e37_79b9_7f4a_7c15))))
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(Value::List(Arc::from(items)))
            }
        }
    }
}

fn bad(what: &str, e: impl std::fmt::Display) -> String {
    format!("cannot build a {what} value: {e}")
}

#[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
fn scalar(s: Scalar, h: u64) -> Result<Value, String> {
    let date = |h: u64| {
        jiff::civil::date(1970, 1, 1)
            .checked_add(jiff::Span::new().days((h % 36_525) as i64))
            .map_err(|e| bad("date", e))
    };
    let time = |h: u64| {
        jiff::civil::Time::new(
            ((h >> 8) % 24) as i8,
            ((h >> 16) % 60) as i8,
            ((h >> 24) % 60) as i8,
            ((h >> 32) % 1_000_000_000) as i32,
        )
        .map_err(|e| bad("time", e))
    };
    // A multiple of 30 minutes in −14 h ..= +14 h.
    let offset = |h: u64| (((h >> 40) % 57) as i32 - 28) * 1800;
    Ok(match s {
        Scalar::Bool => Value::Bool(h & 1 == 1),
        Scalar::Int => Value::Int((h >> 1) as i64),
        #[allow(clippy::cast_precision_loss)]
        Scalar::Float => Value::Float((h >> 11) as f64 / (1u64 << 53) as f64),
        Scalar::String => Value::string(&format!("s{h:016x}")),
        Scalar::Bytes => Value::Bytes(Arc::from(h.to_le_bytes().as_slice())),
        Scalar::Date => Value::Date(date(h)?),
        Scalar::LocalTime => Value::LocalTime(time(h)?),
        Scalar::LocalDateTime => Value::LocalDateTime(date(h)?.to_datetime(time(h)?)),
        Scalar::ZonedTime => lpg::bench::values::zoned_time(time(h)?, offset(h))
            .ok_or_else(|| bad("zoned time", "offset out of range"))?,
        Scalar::ZonedDateTime => {
            // Seconds from 1970 to 2069.
            let ts = jiff::Timestamp::from_second((h % 3_155_760_000) as i64)
                .map_err(|e| bad("zoned date-time", e))?;
            let off =
                jiff::tz::Offset::from_seconds(offset(h)).map_err(|e| bad("zoned date-time", e))?;
            lpg::bench::values::zoned_datetime(ts, off)
        }
        Scalar::YearToMonth => lpg::IsoDuration::new((h % 1200) as i64, 0, 0, 0)
            .ok_or_else(|| bad("duration of months", "out of range"))?
            .into(),
        Scalar::DayToSecond => lpg::IsoDuration::new(
            0,
            0,
            (h % 8_640_000) as i64,
            ((h >> 32) % 1_000_000_000) as i64,
        )
        .ok_or_else(|| bad("duration of seconds", "out of range"))?
        .into(),
        #[allow(clippy::cast_precision_loss)]
        Scalar::Point => {
            let x = (h >> 40) as f64 / (1u64 << 24) as f64;
            let y = (h & 0xff_ffff) as f64 / (1u64 << 24) as f64;
            Value::Point(Box::new(
                lpg::Point::new(lpg::Srid::Cartesian2D, &[x, y])
                    .ok_or_else(|| bad("point", "wrong dimensions"))?,
            ))
        }
    })
}

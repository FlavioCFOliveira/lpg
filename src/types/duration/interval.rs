//! The SQL form of a duration (GL12): `INTERVAL '3 04:05:06.5' DAY TO
//! SECOND`, whose qualifier names the fields that the string writes.
//!
//! Ported from zu @ `a821319` (<https://github.com/tamnd/zu>, Apache-2.0,
//! see `LICENSE-APACHE`), `crates/zu-common/src/temporal.rs`
//! (`parse_sql_interval`, `IntervalField`, `IntervalQualifier`). Adapted:
//! the value is an [`IsoDuration`], whose days are apart from its seconds,
//! and a field above its range is told from a text of another form.

use super::{IsoDuration, SECOND_NANOS};

/// A field of an interval, the largest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum IntervalField {
    Year,
    Month,
    Day,
    Hour,
    Minute,
    Second,
}

/// The fields in the order a text writes them.
const FIELDS: [IntervalField; 6] = [
    IntervalField::Year,
    IntervalField::Month,
    IntervalField::Day,
    IntervalField::Hour,
    IntervalField::Minute,
    IntervalField::Second,
];

/// `YEAR TO MONTH`, `DAY(3) TO SECOND(2)`, `SECOND(3, 6)`: the fields of an
/// interval text, from `start` to `end`, which is `start` for one field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct IntervalQualifier {
    pub(crate) start: IntervalField,
    pub(crate) end: IntervalField,
    /// The most digits of the first field.
    pub(crate) leading: Option<u8>,
    /// The most digits of the fraction of a second.
    pub(crate) fraction: Option<u8>,
}

impl IntervalQualifier {
    /// Whether an interval can have these fields: years do not mix with days.
    pub(crate) fn is_valid(&self) -> bool {
        self.start == self.end
            || self.start < self.end
                && (self.start >= IntervalField::Day || self.end == IntervalField::Month)
    }
}

/// Why a text is no interval of a qualifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Refused {
    /// The text does not have the form (22G0H).
    Format,
    /// A field is above its range or its precision (22015).
    Overflow,
}

/// The number of a field; `most` bounds one that follows another.
fn field(text: &str, most: Option<i64>) -> Result<i64, Refused> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Refused::Format);
    }
    match text.parse() {
        Ok(n) if most.is_none_or(|most| n <= most) => Ok(n),
        _ => Err(Refused::Overflow),
    }
}

/// The interval that `text` writes with the fields of `q`, negated if
/// `negative` holds; a sign may also stand in the text. The first field has
/// any size, and each other one the range it has in a date or a time.
///
/// # Errors
///
/// [`Refused`].
pub(crate) fn parse(
    text: &str,
    q: &IntervalQualifier,
    negative: bool,
) -> Result<IsoDuration, Refused> {
    use IntervalField as F;
    let text = text.trim_matches(' ');
    let (minus, mut rest) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    let (mut months, mut days, mut seconds, mut nanos) = (0i64, 0i64, 0i64, 0i64);
    let add = |sum: i64, n: i64, unit: i64| {
        n.checked_mul(unit)
            .and_then(|n| sum.checked_add(n))
            .ok_or(Refused::Overflow)
    };
    let mut fields = FIELDS.iter().filter(|f| (q.start..=q.end).contains(f));
    while let Some(f) = fields.next() {
        let part = if *f == q.end {
            std::mem::take(&mut rest)
        } else {
            let separator = match f {
                F::Year => '-',
                F::Day => ' ',
                _ => ':',
            };
            let (part, tail) = rest.split_once(separator).ok_or(Refused::Format)?;
            rest = tail;
            part
        };
        let (whole, fraction) = match part.split_once('.') {
            Some((whole, fraction)) if *f == F::Second => (whole, Some(fraction)),
            _ => (part, None),
        };
        let first = *f == q.start;
        let bound = |most| (!first).then_some(most);
        let n = match f {
            F::Year | F::Day => field(whole, None)?,
            F::Month => field(whole, bound(11))?,
            F::Hour => field(whole, bound(23))?,
            F::Minute | F::Second => field(whole, bound(59))?,
        };
        if first
            && q.leading
                .is_some_and(|most| whole.len() > usize::from(most))
        {
            return Err(Refused::Overflow);
        }
        match f {
            F::Year => months = add(months, n, 12)?,
            F::Month => months = add(months, n, 1)?,
            F::Day => days = n,
            F::Hour => seconds = add(seconds, n, 3600)?,
            F::Minute => seconds = add(seconds, n, 60)?,
            F::Second => seconds = add(seconds, n, 1)?,
        }
        if let Some(fraction) = fraction {
            if fraction.is_empty() || !fraction.bytes().all(|b| b.is_ascii_digit()) {
                return Err(Refused::Format);
            }
            if fraction.len() > usize::from(q.fraction.unwrap_or(9)) {
                return Err(Refused::Overflow);
            }
            let digits = fraction.parse::<i64>().map_err(|_| Refused::Overflow)?;
            nanos = digits * (SECOND_NANOS / 10i64.pow(fraction.len() as u32));
        }
    }
    let d = IsoDuration::new(months, days, seconds, nanos).ok_or(Refused::Overflow)?;
    if minus == negative {
        Ok(d)
    } else {
        d.checked_neg().ok_or(Refused::Overflow)
    }
}
